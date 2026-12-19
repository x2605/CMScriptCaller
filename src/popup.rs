//! The Win32 popup menu shown at the cursor when a subfolder entry is clicked (`folderMode: "popup"`).
//!
//! The Windows 11 context menu expands only one level of submenu, so the content of a folder is
//! shown separately as a classic popup menu. Windows drives that menu itself, which gives:
//! - subfolders nest as submenus, to any depth
//! - the popup shows the whole script folder (the top-level list) and starts with the submenu of
//!   the clicked folder already open -> the Left key goes back to the top-level list, to pick
//!   another folder or a top-level script
//! - arrow keys to move, Enter to run, Esc to close
//! - a letter / digit key jumps to the entry starting with it, and runs it right away when it is
//!   the only such entry
//!
//! The work is split between two processes:
//! - the DLL (inside the COM surrogate): [`launch_host`] writes the request to a file, starts
//!   `cmscript_caller_host.exe` and returns at once
//! - the host exe: [`run_host`] reads the request file, shows the popup and runs the chosen script
//!
//! The popup is not shown from inside the surrogate because the surrogate exits a few seconds
//! after Explorer releases its objects, taking a popup that is still open with it (observed).
//!
//! Key input needs the menu's owner window to be the foreground window, which is not guaranteed.
//! [`force_foreground`] therefore tries several ways in turn and logs which one worked.

use std::ffi::c_void;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{s, w, Result, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, SetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, VIRTUAL_KEY,
    VK_DOWN, VK_MENU, VK_RIGHT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BringWindowToTop, CreatePopupMenu, CreateWindowExW, DestroyMenu, DestroyWindow, GetCursorPos,
    GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, SetForegroundWindow, TrackPopupMenuEx, HMENU,
    MF_POPUP, MF_SEPARATOR, MF_STRING, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN, TPM_VERTICAL, TPMPARAMS,
    WM_KEYDOWN, WM_NULL, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{Config, Node};
use crate::exec;

const HOST_EXE: &str = "cmscript_caller_host.exe";

/// The request the DLL hands to the host exe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The folder the user clicked (a folder directly inside the script folder). The popup starts
    /// with this folder's submenu open
    pub folder: PathBuf,
    pub working_dir: Option<PathBuf>,
    pub args: Vec<PathBuf>,
}

impl Request {
    pub fn to_json(&self) -> String {
        let text = |path: &PathBuf| path.to_string_lossy().into_owned();
        serde_json::json!({
            "folder": text(&self.folder),
            "workingDir": self.working_dir.as_ref().map(text),
            "args": self.args.iter().map(text).collect::<Vec<_>>(),
        })
        .to_string()
    }

    pub fn from_json(bytes: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        Some(Self {
            folder: PathBuf::from(value.get("folder")?.as_str()?),
            working_dir: value.get("workingDir").and_then(|v| v.as_str()).map(PathBuf::from),
            args: value
                .get("args")?
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str())
                .map(PathBuf::from)
                .collect(),
        })
    }
}

/// (DLL side) Writes the request to a temporary file and starts the host exe. Returns at once,
/// without waiting for the popup to close.
///
/// A large selection could exceed the command line length limit, so the request travels in a
/// file instead of in the arguments.
pub fn launch_host(request: &Request) -> Result<()> {
    let host = module_dir()
        .map(|dir| dir.join(HOST_EXE))
        .filter(|path| path.is_file())
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::ERROR_FILE_NOT_FOUND))?;
    let request_file = write_request_file(request).map_err(windows::core::Error::from)?;

    let launched = exec::execute(&host, None, std::slice::from_ref(&request_file));
    if launched.is_err() {
        // If the host did not start, nobody else would delete the request file
        let _ = std::fs::remove_file(&request_file);
    }
    launched
}

fn write_request_file(request: &Request) -> std::io::Result<PathBuf> {
    static SEQUENCE: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join("CMScriptCaller");
    std::fs::create_dir_all(&dir)?;
    // Process id + sequence number, so that files made in a row by one process do not collide
    let name = format!("request-{}-{}.json", std::process::id(), SEQUENCE.fetch_add(1, Ordering::Relaxed));
    let path = dir.join(name);
    std::fs::write(&path, request.to_json())?;
    Ok(path)
}

/// The folder of the module containing this code (the DLL when loaded as a DLL, the exe when
/// linked into an exe).
pub(crate) fn module_dir() -> Option<PathBuf> {
    module_file()?.parent().map(Path::to_path_buf)
}

/// The file of the module containing this code.
pub(crate) fn module_file() -> Option<PathBuf> {
    unsafe {
        let mut module = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(module_file as *const () as *const u16),
            &mut module,
        )
        .ok()?;
        let mut buffer = vec![0u16; 32768];
        let length = GetModuleFileNameW(Some(module), &mut buffer) as usize;
        if length == 0 || length >= buffer.len() {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buffer[..length])))
    }
}

/// (host exe side) Reads the request file, shows the popup and runs the chosen script. Does not
/// return until the popup has closed.
pub fn run_host(request_file: &Path) {
    let bytes = std::fs::read(request_file);
    // The request file is single-use, so delete it as soon as it has been read
    let _ = std::fs::remove_file(request_file);

    let config = Config::load();
    let log = Log { enabled: config.debug_log };
    let Some(request) = bytes.ok().and_then(|bytes| Request::from_json(&bytes)) else {
        log.line(&format!("cannot read the request file: {request_file:?}"));
        return;
    };
    log.line(&format!("host started folder={:?} args={}", request.folder, request.args.len()));

    // Built from the content at click time (changes made after the menu opened are included).
    // The whole script folder is shown, not just the clicked folder, so that the Left key can go
    // back to the top-level list
    let root = config.tree(&config.script_folder, 0);
    if root.is_empty() {
        log.line("the script folder has no script");
        return;
    }
    let open_folder = folder_index(&root, &request.folder);
    if open_folder.is_none() {
        log.line("the clicked folder is not listed (deleted or emptied meanwhile) -> showing the top-level list only");
    }
    unsafe { show(&root, open_folder, &request, &log) };
}

/// The index of `folder` among the subfolders of `root`. Equal to its position in the menu, where
/// the folder entries come first, in order.
fn folder_index(root: &Node, folder: &Path) -> Option<usize> {
    let key = |path: &Path| path.to_string_lossy().to_lowercase();
    let wanted = key(folder);
    root.folders.iter().position(|node| key(&node.path) == wanted)
}

/// The key input queued for the moment the menu appears: move down to folder entry `open_folder`,
/// then open its submenu with the Right key (which selects the submenu's first entry). Without a
/// folder to open, only the first entry of the top-level list gets selected.
fn initial_keys(open_folder: Option<usize>) -> Vec<VIRTUAL_KEY> {
    match open_folder {
        // The first Down selects entry 0, so press it index + 1 times
        Some(index) => std::iter::repeat(VK_DOWN).take(index + 1).chain([VK_RIGHT]).collect(),
        None => vec![VK_DOWN],
    }
}

unsafe fn show(node: &Node, open_folder: Option<usize>, request: &Request, log: &Log) {
    // Keeps the menu from being scaled up blurry on high-DPI screens (must be set before any window is created)
    let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    let dark = allow_dark_menus();
    // ShellExecuteEx uses COM, so initialize it
    let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

    let mut cursor = POINT::default();
    let _ = GetCursorPos(&mut cursor);

    let mut targets = Vec::new();
    let menu = match build_menu(node, &mut targets) {
        Ok(menu) => menu,
        Err(error) => {
            log.line(&format!("cannot create the menu: {error}"));
            return;
        }
    };

    // An invisible window to own the menu (a stock class, so no window class has to be registered)
    let owner = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        w!("STATIC"),
        PCWSTR::null(),
        WS_POPUP,
        cursor.x,
        cursor.y,
        0,
        0,
        None,
        None,
        None,
        None,
    );
    let owner = match owner {
        Ok(owner) => owner,
        Err(error) => {
            log.line(&format!("cannot create the owner window: {error}"));
            let _ = DestroyMenu(menu);
            return;
        }
    };

    let foreground = force_foreground(owner);
    log.line(&format!(
        "popup shown items={} open_folder={open_folder:?} foreground={foreground} dark_api={dark}",
        targets.len()
    ));
    // A menu processes the key input already queued on its owner window as it appears, so the
    // starting state is prepared as queued key input
    for key in initial_keys(open_folder) {
        let _ = PostMessageW(Some(owner), WM_KEYDOWN, WPARAM(key.0 as usize), LPARAM(0));
    }

    // The menu must not cover the cursor: the mouse would then rest on a non-entry spot or on
    // another entry inside the menu window, Windows would take that as pointing with the mouse,
    // and a moment later it would close the submenu opened by key and clear the selection
    // (observed). Declaring the area around the cursor as "do not cover" makes Windows keep the
    // menu out of it even when the menu gets shifted at a screen edge. The menu appears right
    // below that area (or above it when there is no room).
    let exclude = cursor_exclusion(cursor);
    let placement = TPMPARAMS { cbSize: std::mem::size_of::<TPMPARAMS>() as u32, rcExclude: exclude };
    let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_VERTICAL;
    let picked =
        TrackPopupMenuEx(menu, flags.0, exclude.left, exclude.bottom, owner, Some(&placement)).0 as usize;
    // The customary nudge that makes the owner window reliably leave the menu state after the menu closed
    let _ = PostMessageW(Some(owner), WM_NULL, WPARAM(0), LPARAM(0));
    let _ = DestroyMenu(menu);
    let _ = DestroyWindow(owner);

    let target = picked.checked_sub(1).and_then(|index| targets.get(index));
    log.line(&format!(
        "popup closed picked={}",
        target.map_or("(none)".to_string(), |path| format!("{path:?}")),
    ));

    if let Some(script) = target {
        if let Err(error) = exec::execute(script, request.working_dir.as_deref(), &request.args) {
            log.line(&format!("cannot run the script: {error}"));
        }
    }
    if com.is_ok() {
        CoUninitialize();
    }
}

/// Makes the popup menu follow the Windows app color setting (dark / light). Returns whether it worked.
///
/// There is no public API for this, so it uses undocumented functions of `uxtheme.dll` (ordinal
/// 135 `SetPreferredAppMode` and 136 `FlushMenuThemes`, Windows 10 1903 and later). Many programs
/// do the same, but it may stop working when Windows changes, so a missing function is skipped
/// silently (the menu is then light).
unsafe fn allow_dark_menus() -> bool {
    const ALLOW_DARK: i32 = 1;
    let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) else {
        return false;
    };
    // The functions have no name, so they are looked up by ordinal. Also check for a well-known
    // named function, to be sure this really is uxtheme
    if GetProcAddress(uxtheme, s!("OpenThemeData")).is_none() {
        return false;
    }
    let by_ordinal = |ordinal: usize| GetProcAddress(uxtheme, PCSTR(ordinal as *const u8));
    let (Some(set_mode), Some(flush)) = (by_ordinal(135), by_ordinal(136)) else {
        return false;
    };
    let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode as *const c_void);
    let flush: unsafe extern "system" fn() = std::mem::transmute(flush as *const c_void);
    set_mode(ALLOW_DARK);
    flush();
    true
}

/// A small area around the cursor. The menu is placed so that it does not overlap it.
fn cursor_exclusion(cursor: POINT) -> RECT {
    const MARGIN: i32 = 3;
    RECT {
        left: cursor.x - MARGIN,
        top: cursor.y - MARGIN,
        // right / bottom of a RECT are exclusive bounds, hence the + 1
        right: cursor.x + MARGIN + 1,
        bottom: cursor.y + MARGIN + 1,
    }
}

/// Builds a popup menu from the content of `node`: subfolders (submenus) -> a separator -> script files.
/// The command id of a script entry is its index in `targets` + 1.
pub(crate) unsafe fn build_menu(node: &Node, targets: &mut Vec<PathBuf>) -> Result<HMENU> {
    let menu = CreatePopupMenu()?;
    match fill_menu(menu, node, targets) {
        Ok(()) => Ok(menu),
        Err(error) => {
            // This also frees the submenus already attached
            let _ = DestroyMenu(menu);
            Err(error)
        }
    }
}

unsafe fn fill_menu(menu: HMENU, node: &Node, targets: &mut Vec<PathBuf>) -> Result<()> {
    for folder in &node.folders {
        let submenu = build_menu(folder, targets)?;
        let appended = AppendMenuW(menu, MF_POPUP, submenu.0 as usize, &HSTRING::from(menu_text(&folder.name)));
        if let Err(error) = appended {
            // A submenu that could not be attached is not freed by the parent, so free it here
            let _ = DestroyMenu(submenu);
            return Err(error);
        }
    }
    if !node.folders.is_empty() && !node.scripts.is_empty() {
        AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
    }
    for script in &node.scripts {
        let name = script
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        targets.push(script.clone());
        AppendMenuW(menu, MF_STRING, targets.len(), &HSTRING::from(menu_text(&name)))?;
    }
    Ok(())
}

/// In a menu string '&' marks the next character as the access key, so an '&' in a name is doubled
/// to show up literally. Without an explicit access key, Windows uses the first character of the entry.
fn menu_text(name: &str) -> String {
    name.replace('&', "&&")
}

/// Makes `window` the foreground window and returns the name of the way that worked.
/// When it is not the foreground window, the menu still appears but gets no key input and does
/// not close on a click outside.
unsafe fn force_foreground(window: HWND) -> &'static str {
    let is_foreground = || GetForegroundWindow() == window;

    // 1. Just ask (works right away when Explorer passed the foreground right to this process)
    let _ = SetForegroundWindow(window);
    if is_foreground() {
        return "direct";
    }

    // 2. Briefly attach to the input state of the current foreground window's thread and ask with
    //    that thread's rights
    let current = GetForegroundWindow();
    let this_thread = GetCurrentThreadId();
    let other_thread = if current.is_invalid() { 0 } else { GetWindowThreadProcessId(current, None) };
    if other_thread != 0 && other_thread != this_thread && AttachThreadInput(this_thread, other_thread, true).as_bool() {
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        let _ = SetFocus(Some(window));
        let _ = AttachThreadInput(this_thread, other_thread, false);
        if is_foreground() {
            return "attach-thread-input";
        }
    }

    // 3. Inject an Alt key press and release: a process that has just received input is allowed to
    //    take the foreground
    let alt = |flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: VK_MENU, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    };
    SendInput(&[alt(KEYBD_EVENT_FLAGS(0)), alt(KEYEVENTF_KEYUP)], std::mem::size_of::<INPUT>() as i32);
    let _ = SetForegroundWindow(window);
    if is_foreground() {
        return "alt-key";
    }

    "FAILED"
}

struct Log {
    enabled: bool,
}

impl Log {
    /// Appends one line to `%APPDATA%\CMScriptCaller\popup.log`. A failure to log is ignored:
    /// logging must never get in the way.
    fn line(&self, text: &str) {
        if !self.enabled {
            return;
        }
        let Some(path) = Config::path().map(|config| config.with_file_name("popup.log")) else {
            return;
        };
        let now = unsafe { GetLocalTime() };
        let stamp = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond, now.wMilliseconds
        );
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{stamp} {text}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID, GetSubMenu};

    #[test]
    fn request_survives_json_round_trip() {
        let request = Request {
            folder: PathBuf::from("D:\\스크립트\\새 폴더"),
            working_dir: Some(PathBuf::from("C:\\it's \"here\"")),
            args: vec![PathBuf::from("C:\\a b\\한글.txt"), PathBuf::from("C:\\x")],
        };
        assert_eq!(Request::from_json(request.to_json().as_bytes()), Some(request));

        let no_dir = Request { folder: PathBuf::from("D:\\s"), working_dir: None, args: Vec::new() };
        assert_eq!(Request::from_json(no_dir.to_json().as_bytes()), Some(no_dir));
        assert_eq!(Request::from_json(b"{}"), None);
    }

    #[test]
    fn module_dir_points_at_the_running_binary() {
        let expected = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        assert_eq!(module_dir().map(|dir| dir.canonicalize().unwrap()), Some(expected.canonicalize().unwrap()));
    }

    #[test]
    fn initial_keys_open_the_clicked_folder() {
        assert_eq!(initial_keys(None), vec![VK_DOWN]);
        assert_eq!(initial_keys(Some(0)), vec![VK_DOWN, VK_RIGHT]);
        assert_eq!(initial_keys(Some(2)), vec![VK_DOWN, VK_DOWN, VK_DOWN, VK_RIGHT]);
    }

    #[test]
    fn folder_index_ignores_case() {
        let folder = |name: &str| Node {
            name: name.to_string(),
            path: PathBuf::from(format!("D:\\s\\{name}")),
            folders: Vec::new(),
            scripts: vec![PathBuf::from(format!("D:\\s\\{name}\\x.ps1"))],
        };
        let root = Node {
            name: "s".to_string(),
            path: PathBuf::from("D:\\s"),
            folders: vec![folder("alpha"), folder("Beta")],
            scripts: Vec::new(),
        };
        assert_eq!(folder_index(&root, Path::new("d:\\S\\beta")), Some(1));
        assert_eq!(folder_index(&root, Path::new("D:\\s\\gone")), None);
    }

    #[test]
    fn cursor_exclusion_contains_the_cursor() {
        let cursor = POINT { x: 100, y: -20 };
        let area = cursor_exclusion(cursor);
        assert!(area.left < cursor.x && cursor.x < area.right - 1);
        assert!(area.top < cursor.y && cursor.y < area.bottom - 1);
    }

    #[test]
    fn menu_text_escapes_ampersand() {
        assert_eq!(menu_text("a&b.ps1"), "a&&b.ps1");
        assert_eq!(menu_text("plain.ps1"), "plain.ps1");
    }

    #[test]
    fn build_menu_nests_folders_and_numbers_scripts() {
        let leaf = Node {
            name: "inner".to_string(),
            path: PathBuf::from("D:\\s\\sub\\inner"),
            folders: Vec::new(),
            scripts: vec![PathBuf::from("D:\\s\\sub\\inner\\x.ps1"), PathBuf::from("D:\\s\\sub\\inner\\y.ps1")],
        };
        let node = Node {
            name: "sub".to_string(),
            path: PathBuf::from("D:\\s\\sub"),
            folders: vec![leaf],
            scripts: vec![PathBuf::from("D:\\s\\sub\\a.bat")],
        };
        unsafe {
            let mut targets = Vec::new();
            let menu = build_menu(&node, &mut targets).unwrap();
            // 1 folder + 1 separator + 1 script
            assert_eq!(GetMenuItemCount(Some(menu)), 3);
            let submenu = GetSubMenu(menu, 0);
            assert_eq!(GetMenuItemCount(Some(submenu)), 2);
            // command id - 1 = index in targets
            assert_eq!(targets[GetMenuItemID(submenu, 1) as usize - 1], PathBuf::from("D:\\s\\sub\\inner\\y.ps1"));
            assert_eq!(targets[GetMenuItemID(menu, 2) as usize - 1], PathBuf::from("D:\\s\\sub\\a.bat"));
            assert_eq!(targets.len(), 3);
            DestroyMenu(menu).unwrap();
        }
    }
}
