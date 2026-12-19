//! CMScriptCaller: an `IExplorerCommand` shell extension for the Windows 11 context menu.
//!
//! Right-click -> "Run script" (the config's `menuTitle`) -> the files of the script folder.
//! The list is rebuilt from the folder every time the menu opens (`EnumSubCommands`).
//! The Windows 11 context menu expands only one level of submenu, so a subfolder is a single
//! entry, and clicking it shows its content as a nested popup menu at the cursor (the `popup`
//! module). With `folderMode` set to `"flat"`, scripts in subfolders go into the same list
//! instead, under a `folder\file` title, with a separator between folder groups
//! (`config::Config::scan`).
//!
//! There are two classes sharing one implementation; only the mode differs:
//! - [`CLSID_ITEMS`]      : right-click on selected files / folders. The whole selection becomes
//!   the arguments, and the working directory is the parent of the first item.
//! - [`CLSID_BACKGROUND`] : right-click on the empty area of a folder. No arguments, and the
//!   working directory is that folder.
//!
//! On a background click the shell passes the folder itself as the "selection", so the two cases
//! cannot be told apart by looking at the selection. The manifest therefore binds them to
//! separate CLSIDs.

#![allow(non_snake_case)]

pub mod config;
pub mod exec;
pub mod popup;
pub mod installer;
pub mod setup;

use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use windows::core::{implement, IUnknown, Interface, Ref, Result, BOOL, GUID, HRESULT, HSTRING, PWSTR};
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_FAIL, E_NOTIMPL, E_POINTER, S_FALSE, S_OK,
};
use windows::Win32::System::Com::{CoTaskMemFree, IBindCtx, IClassFactory, IClassFactory_Impl};
use windows::Win32::System::Ole::{IObjectWithSite, IObjectWithSite_Impl};
use windows::Win32::UI::Shell::{
    IEnumExplorerCommand, IEnumExplorerCommand_Impl, IExplorerCommand, IExplorerCommand_Impl, IFolderView,
    IPersistFolder2, IShellBrowser, IShellItemArray, IUnknown_QueryService, SHGetNameFromIDList, SHStrDupW,
    ECF_DEFAULT, ECF_HASSUBCOMMANDS, ECF_ISSEPARATOR, ECS_ENABLED, ECS_HIDDEN, SIGDN_FILESYSPATH,
};

use config::{Config, Entry};

/// Class for file / folder items. Must match the value in `package/AppxManifest.xml`.
pub const CLSID_ITEMS: GUID = GUID::from_u128(0x27a2eb3c_a7f0_4789_81b5_88baacfc2d91);
/// Class for the folder background. Must match the value in `package/AppxManifest.xml`.
pub const CLSID_BACKGROUND: GUID = GUID::from_u128(0xb8f4846d_c740_4605_8935_d2170e7b7cbc);

/// `SID_STopLevelBrowser`
const SID_TOP_LEVEL_BROWSER: GUID = GUID::from_u128(0x4c96be40_915c_11cf_99d3_00aa004ae837);

/// GetTitle, GetState and EnumSubCommands are called in a row while one menu is being shown, so
/// the config and the folder are not read again in between. Kept short enough that reopening the
/// menu reads them anew.
const SNAPSHOT_TTL: Duration = Duration::from_millis(500);

/// Number of live COM objects plus `LockServer` calls. The DLL may unload when it is 0.
static LIVE_OBJECTS: AtomicIsize = AtomicIsize::new(0);

struct Alive;

impl Alive {
    fn new() -> Self {
        LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        Alive
    }
}

impl Drop for Alive {
    fn drop(&mut self) {
        LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Items,
    Background,
}

/// The site the shell handed over through `SetSite`. Shared by the root command and its sub
/// commands (some shell code paths never give a site to the sub commands).
type SharedSite = Rc<RefCell<Option<IUnknown>>>;

struct Snapshot {
    taken_at: Instant,
    title: String,
    entries: Vec<Entry>,
}

// ---------------------------------------------------------------------------
// root command: the "Run script" entry
// ---------------------------------------------------------------------------

#[implement(IExplorerCommand, IObjectWithSite)]
struct RootCommand {
    mode: Mode,
    site: SharedSite,
    snapshot: RefCell<Option<Snapshot>>,
    _alive: Alive,
}

impl RootCommand {
    fn new(mode: Mode) -> Self {
        Self {
            mode,
            site: Rc::new(RefCell::new(None)),
            snapshot: RefCell::new(None),
            _alive: Alive::new(),
        }
    }

    fn with_snapshot<T>(&self, read: impl FnOnce(&Snapshot) -> T) -> T {
        let mut slot = self.snapshot.borrow_mut();
        let fresh = slot.as_ref().is_some_and(|s| s.taken_at.elapsed() < SNAPSHOT_TTL);
        if !fresh {
            let config = Config::load();
            *slot = Some(Snapshot {
                taken_at: Instant::now(),
                entries: config.scan(),
                title: config.menu_title,
            });
        }
        read(slot.as_ref().expect("the snapshot was filled in just above"))
    }
}

impl IExplorerCommand_Impl for RootCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        let title = self.with_snapshot(|s| s.title.clone());
        alloc_pwstr(&title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }

    fn GetState(&self, _items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        // With no script at all, hide the entry instead of showing an empty submenu
        let empty = self.with_snapshot(|s| s.entries.is_empty());
        Ok(if empty { ECS_HIDDEN.0 as u32 } else { ECS_ENABLED.0 as u32 })
    }

    fn Invoke(&self, _items: Ref<IShellItemArray>, _bind_ctx: Ref<IBindCtx>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_HASSUBCOMMANDS.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        let entries = self.with_snapshot(|s| s.entries.clone());
        let commands: Vec<IExplorerCommand> = entries
            .into_iter()
            .map(|entry| match entry {
                Entry::Script { path, title } => SubCommand::new(path, title, self.mode, self.site.clone()).into(),
                Entry::Folder { path, title } => FolderCommand {
                    folder: path,
                    title,
                    mode: self.mode,
                    site: self.site.clone(),
                    _alive: Alive::new(),
                }
                .into(),
                Entry::Separator => SeparatorCommand { _alive: Alive::new() }.into(),
            })
            .collect();
        Ok(EnumCommands::new(Rc::new(commands), 0).into())
    }
}

impl IObjectWithSite_Impl for RootCommand_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        store_site(&self.site, site)
    }

    fn GetSite(&self, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        query_site(&self.site, riid, out)
    }
}

// ---------------------------------------------------------------------------
// folder command: one subfolder (`folderMode: "popup"`). Clicking it shows its content as a popup menu
// ---------------------------------------------------------------------------

#[implement(IExplorerCommand)]
struct FolderCommand {
    folder: PathBuf,
    /// `folder\`
    title: String,
    mode: Mode,
    /// The root command's site
    site: SharedSite,
    _alive: Alive,
}

impl IExplorerCommand_Impl for FolderCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr(&self.title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        // The stock Windows folder icon
        match std::env::var("SystemRoot") {
            Ok(root) if !root.contains(',') => alloc_pwstr(&format!("{root}\\System32\\imageres.dll,-3")),
            _ => Err(E_NOTIMPL.into()),
        }
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }

    fn GetState(&self, _items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind_ctx: Ref<IBindCtx>) -> Result<()> {
        // The selection and the working directory need COM calls, so settle them here (on the
        // thread that received the call)
        let selected = collect_paths(items.as_ref());
        let site = self.site.borrow().clone();
        let (working_dir, args) =
            resolve_target(self.mode, selected, || site.as_ref().and_then(folder_from_site));

        // The host exe shows the popup (this process may exit soon; see the popup module)
        popup::launch_host(&popup::Request { folder: self.folder.clone(), working_dir, args })
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

// ---------------------------------------------------------------------------
// separator command: the line between folder groups
// ---------------------------------------------------------------------------

#[implement(IExplorerCommand)]
struct SeparatorCommand {
    _alive: Alive,
}

impl IExplorerCommand_Impl for SeparatorCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr("")
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }

    fn GetState(&self, _items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, _items: Ref<IShellItemArray>, _bind_ctx: Ref<IBindCtx>) -> Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_ISSEPARATOR.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

// ---------------------------------------------------------------------------
// sub command: one script file
// ---------------------------------------------------------------------------

#[implement(IExplorerCommand, IObjectWithSite)]
struct SubCommand {
    script: PathBuf,
    /// The name shown in the menu (`folder\file` for a file in a subfolder)
    title: String,
    mode: Mode,
    parent_site: SharedSite,
    own_site: SharedSite,
    _alive: Alive,
}

impl SubCommand {
    fn new(script: PathBuf, title: String, mode: Mode, parent_site: SharedSite) -> Self {
        Self {
            script,
            title,
            mode,
            parent_site,
            own_site: Rc::new(RefCell::new(None)),
            _alive: Alive::new(),
        }
    }

    /// Asks the sites for the folder being viewed. A fallback for when the selection arrives empty.
    fn folder_from_sites(&self) -> Option<PathBuf> {
        // SetSite can be called reentrantly during a COM call, so call out with copies instead of
        // while holding a RefCell borrow
        let own = self.own_site.borrow().clone();
        let parent = self.parent_site.borrow().clone();
        own.as_ref()
            .and_then(folder_from_site)
            .or_else(|| parent.as_ref().and_then(folder_from_site))
    }
}

impl IExplorerCommand_Impl for SubCommand_Impl {
    fn GetTitle(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        alloc_pwstr(&self.title)
    }

    fn GetIcon(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        match icon_location(&self.script) {
            Some(location) => alloc_pwstr(&location),
            None => Err(E_NOTIMPL.into()),
        }
    }

    fn GetToolTip(&self, _items: Ref<IShellItemArray>) -> Result<PWSTR> {
        Err(E_NOTIMPL.into())
    }

    fn GetCanonicalName(&self) -> Result<GUID> {
        Err(E_NOTIMPL.into())
    }

    fn GetState(&self, _items: Ref<IShellItemArray>, _ok_to_be_slow: BOOL) -> Result<u32> {
        Ok(ECS_ENABLED.0 as u32)
    }

    fn Invoke(&self, items: Ref<IShellItemArray>, _bind_ctx: Ref<IBindCtx>) -> Result<()> {
        let selected = collect_paths(items.as_ref());
        let (working_dir, args) = resolve_target(self.mode, selected, || self.folder_from_sites());
        exec::execute(&self.script, working_dir.as_deref(), &args)
    }

    fn GetFlags(&self) -> Result<u32> {
        Ok(ECF_DEFAULT.0 as u32)
    }

    fn EnumSubCommands(&self) -> Result<IEnumExplorerCommand> {
        Err(E_NOTIMPL.into())
    }
}

impl IObjectWithSite_Impl for SubCommand_Impl {
    fn SetSite(&self, site: Ref<IUnknown>) -> Result<()> {
        store_site(&self.own_site, site)
    }

    fn GetSite(&self, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        query_site(&self.own_site, riid, out)
    }
}

/// Decides the working directory and the argument list of a run.
///
/// - `Items`      : arguments = the whole selection, working directory = parent of the first item
/// - `Background` : no arguments, working directory = the folder the shell passed
///
/// When the selection yields no working directory, `site_folder` (the folder being viewed) is
/// used instead.
pub fn resolve_target(
    mode: Mode,
    selected: Vec<PathBuf>,
    site_folder: impl FnOnce() -> Option<PathBuf>,
) -> (Option<PathBuf>, Vec<PathBuf>) {
    match mode {
        Mode::Background => {
            let folder = selected.into_iter().next().or_else(site_folder);
            (folder, Vec::new())
        }
        Mode::Items => {
            let parent = selected
                .first()
                .and_then(|first| first.parent())
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .or_else(site_folder);
            (parent, selected)
        }
    }
}

/// Icon of a menu entry: an exe shows its own icon, a script shows the icon of the program that runs it.
fn icon_location(script: &Path) -> Option<String> {
    let ext = script.extension()?.to_str()?.to_lowercase();
    let system_root = || std::env::var("SystemRoot").ok();
    let file = match ext.as_str() {
        "exe" => script.to_str()?.to_string(),
        "bat" | "cmd" => format!("{}\\System32\\cmd.exe", system_root()?),
        "ps1" => format!("{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe", system_root()?),
        _ => return None,
    };
    // The format is "path,index", so a ',' in the path would be misread -> show no icon
    if file.contains(',') {
        return None;
    }
    Some(format!("{file},0"))
}

// ---------------------------------------------------------------------------
// sub command enumerator
// ---------------------------------------------------------------------------

#[implement(IEnumExplorerCommand)]
struct EnumCommands {
    commands: Rc<Vec<IExplorerCommand>>,
    position: Cell<usize>,
    _alive: Alive,
}

impl EnumCommands {
    fn new(commands: Rc<Vec<IExplorerCommand>>, position: usize) -> Self {
        Self { commands, position: Cell::new(position), _alive: Alive::new() }
    }
}

impl IEnumExplorerCommand_Impl for EnumCommands_Impl {
    fn Next(&self, count: u32, out: *mut Option<IExplorerCommand>, fetched: *mut u32) -> HRESULT {
        if out.is_null() {
            return E_POINTER;
        }
        let mut written = 0u32;
        while written < count {
            let Some(command) = self.commands.get(self.position.get()) else {
                break;
            };
            // The caller's buffer may be uninitialized, so use a write that does not drop the old value
            unsafe { out.add(written as usize).write(Some(command.clone())) };
            self.position.set(self.position.get() + 1);
            written += 1;
        }
        if !fetched.is_null() {
            unsafe { fetched.write(written) };
        }
        if written == count {
            S_OK
        } else {
            S_FALSE
        }
    }

    fn Skip(&self, count: u32) -> Result<()> {
        let target = self.position.get().saturating_add(count as usize);
        self.position.set(target.min(self.commands.len()));
        if target > self.commands.len() {
            // COM convention for skipping more than what is left (S_FALSE)
            return Err(S_FALSE.into());
        }
        Ok(())
    }

    fn Reset(&self) -> Result<()> {
        self.position.set(0);
        Ok(())
    }

    fn Clone(&self) -> Result<IEnumExplorerCommand> {
        Ok(EnumCommands::new(self.commands.clone(), self.position.get()).into())
    }
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

fn alloc_pwstr(text: &str) -> Result<PWSTR> {
    // The caller (the shell) frees the returned string with CoTaskMemFree
    unsafe { SHStrDupW(&HSTRING::from(text)) }
}

/// Moves a string the shell allocated with CoTaskMemAlloc into a path and frees it.
unsafe fn take_path(text: PWSTR) -> Option<PathBuf> {
    if text.is_null() {
        return None;
    }
    let path = PathBuf::from(OsString::from_wide(text.as_wide()));
    CoTaskMemFree(Some(text.0 as *const c_void));
    Some(path).filter(|p| !p.as_os_str().is_empty())
}

/// File system paths of the selected items. Virtual items without a path (Control Panel etc.) are skipped.
fn collect_paths(items: Option<&IShellItemArray>) -> Vec<PathBuf> {
    let Some(items) = items else {
        return Vec::new();
    };
    unsafe {
        let count = items.GetCount().unwrap_or(0);
        (0..count)
            .filter_map(|index| items.GetItemAt(index).ok())
            .filter_map(|item| item.GetDisplayName(SIGDN_FILESYSPATH).ok())
            .filter_map(|name| take_path(name))
            .collect()
    }
}

/// Gets the path of the current folder from the site (the Explorer window).
fn folder_from_site(site: &IUnknown) -> Option<PathBuf> {
    unsafe {
        // SID_SFolderView has the same value as IID_IFolderView
        let view: IFolderView = IUnknown_QueryService(site, &IFolderView::IID).ok().or_else(|| {
            let browser: IShellBrowser = IUnknown_QueryService(site, &SID_TOP_LEVEL_BROWSER).ok()?;
            browser.QueryActiveShellView().ok()?.cast().ok()
        })?;
        let folder: IPersistFolder2 = view.GetFolder().ok()?;
        let pidl = folder.GetCurFolder().ok()?;
        let name = SHGetNameFromIDList(pidl, SIGDN_FILESYSPATH);
        CoTaskMemFree(Some(pidl as *const c_void));
        take_path(name.ok()?)
    }
}

fn store_site(slot: &SharedSite, site: Ref<IUnknown>) -> Result<()> {
    // Take the previous site out first and drop it afterwards, so that the RefCell is not
    // borrowed if its Release causes reentrancy
    let previous = slot.replace(site.as_ref().cloned());
    drop(previous);
    Ok(())
}

fn query_site(slot: &SharedSite, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
    if riid.is_null() || out.is_null() {
        return Err(E_POINTER.into());
    }
    let site = slot.borrow().clone();
    match site {
        Some(site) => unsafe { site.query(riid, out).ok() },
        None => {
            unsafe { out.write(std::ptr::null_mut()) };
            Err(E_FAIL.into())
        }
    }
}

// ---------------------------------------------------------------------------
// class factory + DLL exports
// ---------------------------------------------------------------------------

#[implement(IClassFactory)]
struct ClassFactory {
    mode: Mode,
}

impl IClassFactory_Impl for ClassFactory_Impl {
    fn CreateInstance(&self, outer: Ref<IUnknown>, riid: *const GUID, out: *mut *mut c_void) -> Result<()> {
        if riid.is_null() || out.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { out.write(std::ptr::null_mut()) };
        if outer.as_ref().is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let command: IExplorerCommand = RootCommand::new(self.mode).into();
        unsafe { command.query(riid, out).ok() }
    }

    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LIVE_OBJECTS.fetch_add(1, Ordering::SeqCst);
        } else {
            LIVE_OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// # Safety
/// A standard export called by COM. The pointers must be valid as the COM contract requires.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    if rclsid.is_null() || riid.is_null() || out.is_null() {
        return E_POINTER;
    }
    out.write(std::ptr::null_mut());
    let mode = match *rclsid {
        CLSID_ITEMS => Mode::Items,
        CLSID_BACKGROUND => Mode::Background,
        _ => return CLASS_E_CLASSNOTAVAILABLE,
    };
    let factory: IClassFactory = ClassFactory { mode }.into();
    factory.query(riid, out)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if LIVE_OBJECTS.load(Ordering::SeqCst) <= 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn items_mode_passes_selection_and_uses_parent_as_working_dir() {
        let (dir, args) = resolve_target(Mode::Items, paths(&["D:\\a\\x.txt", "D:\\a\\y"]), || None);
        assert_eq!(dir, Some(PathBuf::from("D:\\a")));
        assert_eq!(args, paths(&["D:\\a\\x.txt", "D:\\a\\y"]));
    }

    #[test]
    fn items_mode_falls_back_to_site_folder() {
        let (dir, args) = resolve_target(Mode::Items, Vec::new(), || Some(PathBuf::from("D:\\site")));
        assert_eq!(dir, Some(PathBuf::from("D:\\site")));
        assert!(args.is_empty());
    }

    #[test]
    fn background_mode_has_no_args() {
        let (dir, args) = resolve_target(Mode::Background, paths(&["D:\\a"]), || None);
        assert_eq!(dir, Some(PathBuf::from("D:\\a")));
        assert!(args.is_empty());

        let (dir, args) = resolve_target(Mode::Background, Vec::new(), || Some(PathBuf::from("D:\\site")));
        assert_eq!(dir, Some(PathBuf::from("D:\\site")));
        assert!(args.is_empty());
    }

    #[test]
    fn icon_location_by_type() {
        assert_eq!(icon_location(Path::new("D:\\s\\tool.exe")), Some("D:\\s\\tool.exe,0".to_string()));
        assert!(icon_location(Path::new("D:\\s\\a.ps1")).unwrap().ends_with("powershell.exe,0"));
        assert!(icon_location(Path::new("D:\\s\\a.BAT")).unwrap().ends_with("cmd.exe,0"));
        assert_eq!(icon_location(Path::new("D:\\s\\a,b.exe")), None);
        assert_eq!(icon_location(Path::new("D:\\s\\a.txt")), None);
    }
}
