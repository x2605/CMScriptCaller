//! Custom actions that the installer calls directly in this DLL (it carries a copy of the DLL
//! for that purpose; see `installer/Package.wxs`). They cover what a setup command of the host exe
//! cannot do: read and write installer properties, and run after the program files are gone.
//!
//! | action             | when                                  | does                                   |
//! |--------------------|---------------------------------------|----------------------------------------|
//! | `CmscPrepare`      | start of the installation             | fills in the options from what the     |
//! |                    |                                       | user and the machine already have      |
//! | `CmscLanguage`     | "OK" on the language page             | restarts Setup in the chosen language  |
//! | `CmscBrowse`       | "Browse..." on the options page       | lets the user pick the script folder   |
//! | `CmscCheckOptions` | "Next" on the options page            | validates the script folder            |
//! | `CmscFarewell`     | end of an uninstall with a visible UI | shows the user the folder that is kept |
//!
//! Installer properties used:
//! - `SCRIPTFOLDER`: the script folder for the installing user (empty = the default one)
//! - `EXAMPLES`: set = give the example scripts to users who have no settings yet
//! - `CMSCSCRIPTFOLDERARG`: `SCRIPTFOLDER` as a quoted command line argument for `--register`
//! - `CMSC_HASCONFIG`: set when the installing user already has a config file (the page then
//!   shows the script folder of that file, read-only)
//! - `CMSC_SIGNER`, `CMSC_THUMBPRINT`: the certificate this build is signed with, for the page
//!   that asks whether to trust it
//! - `CMSC_NEEDTRUST`: set when that certificate has to be added to the trust store. Not set (and
//!   the page skipped) when a certificate authority issued it, or when it is trusted already.
//! - `CMSC_LANGUAGE`: the language (LCID) selected on the language page; preset to the one
//!   closest to the display language of Windows
//! - `CMSC_RESTARTED`: set when `CmscLanguage` started Setup again, so that this instance ends
//! - `CMSC_TEXT_...`: the texts shown from in here, in the language of the installer
//! - `CMSC_OPTIONS_VALID`: `1` when `CmscCheckOptions` accepted the page
//! - `CMSC_BROWSED`: the folder picked with `CmscBrowse` (empty when the picker was cancelled)

use std::path::{Path, PathBuf};

use windows::core::{s, w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, MessageBoxW, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
};

use crate::config::Config;
use crate::{exec, setup};

const ERROR_SUCCESS: u32 = 0;
const ERROR_MORE_DATA: u32 = 234;
const TITLE: PCWSTR = w!("CMScriptCaller");

/// The two functions of msi.dll that are needed, looked up at run time. Importing them the
/// regular way would make every Explorer surrogate load msi.dll along with this DLL.
struct Session {
    handle: u32,
    get: unsafe extern "system" fn(u32, PCWSTR, PWSTR, *mut u32) -> u32,
    set: unsafe extern "system" fn(u32, PCWSTR, PCWSTR) -> u32,
}

impl Session {
    fn open(handle: u32) -> Option<Self> {
        unsafe {
            // Already loaded: custom actions run inside a Windows Installer process
            let msi = LoadLibraryW(w!("msi.dll")).ok()?;
            let get = GetProcAddress(msi, s!("MsiGetPropertyW"))?;
            let set = GetProcAddress(msi, s!("MsiSetPropertyW"))?;
            Some(Self { handle, get: std::mem::transmute(get), set: std::mem::transmute(set) })
        }
    }

    /// The value of a property; empty when it is not set.
    fn property(&self, name: &str) -> String {
        let name = HSTRING::from(name);
        let mut buffer = vec![0u16; 512];
        loop {
            let mut length = buffer.len() as u32;
            let status = unsafe { (self.get)(self.handle, PCWSTR(name.as_ptr()), PWSTR(buffer.as_mut_ptr()), &mut length) };
            match status {
                ERROR_SUCCESS => return String::from_utf16_lossy(&buffer[..length as usize]),
                // `length` now holds the needed size, without the terminator
                ERROR_MORE_DATA => buffer = vec![0u16; length as usize + 1],
                _ => return String::new(),
            }
        }
    }

    /// Sets a property; an empty value removes it.
    fn set_property(&self, name: &str, value: &str) {
        let (name, value) = (HSTRING::from(name), HSTRING::from(value));
        unsafe {
            (self.set)(self.handle, PCWSTR(name.as_ptr()), PCWSTR(value.as_ptr()));
        }
    }

    /// A text in the language of the installer, or `fallback` when the installer has none.
    fn text(&self, name: &str, fallback: &str) -> String {
        Some(self.property(name)).filter(|text| !text.is_empty()).unwrap_or_else(|| fallback.to_string())
    }

    fn set_script_folder(&self, folder: &str) {
        self.set_property("SCRIPTFOLDER", folder);
        self.set_property("CMSCSCRIPTFOLDERARG", &quote_argument(folder));
    }
}

/// Fills in the installer's options before the pages are shown (or, in a silent installation,
/// before the files are installed).
#[no_mangle]
pub extern "system" fn CmscPrepare(handle: u32) -> u32 {
    let Some(session) = Session::open(handle) else {
        return ERROR_SUCCESS;
    };

    // The certificate that the user is asked to trust. The installed files carry the same
    // signature as this copy of the DLL, which is the one file at hand before anything is installed.
    match crate::popup::module_file().and_then(|file| setup::signer_info(&file)) {
        Some(signer) => {
            session.set_property("CMSC_SIGNER", &signer.subject);
            session.set_property("CMSC_THUMBPRINT", &signer.thumbprint);
            let needed = signer.self_signed && !signer.trusted;
            session.set_property("CMSC_NEEDTRUST", if needed { "1" } else { "" });
        }
        None => {
            let unsigned = session.text("CMSC_TEXT_UNSIGNED", "(this build is not signed, so Windows will refuse it)");
            session.set_property("CMSC_SIGNER", &unsigned);
            session.set_property("CMSC_THUMBPRINT", "-");
            session.set_property("CMSC_NEEDTRUST", "1");
        }
    }

    // The language offered first: the one closest to what Windows is displayed in
    let display = unsafe { GetUserDefaultUILanguage() };
    session.set_property("CMSC_LANGUAGE", &closest_language(display).to_string());

    // The script folder: a user who has a config file keeps the folder written in there
    let existing = Config::path().and_then(|path| std::fs::read(path).ok());
    match existing {
        Some(bytes) => {
            session.set_property("CMSC_HASCONFIG", "1");
            session.set_property("SCRIPTFOLDER", &Config::parse(&bytes).script_folder.to_string_lossy());
            // Nothing to pass on: an existing config file is never rewritten
            session.set_property("CMSCSCRIPTFOLDERARG", &quote_argument(""));
        }
        // Given on the command line (SCRIPTFOLDER=...), or not at all
        None => session.set_script_folder(&normalize_folder(&session.property("SCRIPTFOLDER")).unwrap_or_default()),
    }

    // The examples: on, unless turned off on the command line (EXAMPLES=0) or by the previous
    // installation. A check box is checked when its property is set to anything at all, so
    // "off" has to become "not set".
    let wanted = match session.property("EXAMPLES").trim() {
        "" => setup::machine_wants_examples(),
        given => !["0", "no", "false"].iter().any(|off| given.eq_ignore_ascii_case(off)),
    };
    session.set_property("EXAMPLES", if wanted { "1" } else { "" });
    ERROR_SUCCESS
}

/// The language page was confirmed. English is what is running already; for any other language,
/// Setup is started again with the language transform that the package carries for it, and
/// `CMSC_RESTARTED` tells the page to end this instance.
#[no_mangle]
pub extern "system" fn CmscLanguage(handle: u32) -> u32 {
    let Some(session) = Session::open(handle) else {
        return ERROR_SUCCESS;
    };
    session.set_property("CMSC_RESTARTED", "");
    let chosen = session.property("CMSC_LANGUAGE");
    if chosen == session.property("ProductLanguage") || !LANGUAGES.iter().any(|lcid| lcid.to_string() == chosen) {
        return ERROR_SUCCESS;
    }
    let package = session.property("OriginalDatabase");
    let system = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    let started = std::process::Command::new(system.join("System32").join("msiexec.exe"))
        .arg("/i")
        .arg(&package)
        // ":<name>" is a transform stored inside the package
        .arg(format!("TRANSFORMS=:{chosen}"))
        .arg("CMSCLANGUAGECHOSEN=1")
        .spawn();
    // If it did not start, Setup simply goes on in English
    if started.is_ok() {
        session.set_property("CMSC_RESTARTED", "1");
    }
    ERROR_SUCCESS
}

/// The languages of the installer, as LCIDs. The first one is what the package is without a
/// transform. (The same list as the language page in `installer/Package.wxs` and the cultures
/// in `build.ps1`.)
const LANGUAGES: [u32; 9] = [1033, 1042, 1041, 2052, 1028, 3082, 1031, 1036, 1046];

/// The installer language closest to a Windows display language (a LANGID).
fn closest_language(display: u16) -> u32 {
    // The low 10 bits name the language, the rest its regional variant
    match display & 0x3ff {
        0x12 => 1042, // Korean
        0x11 => 1041, // Japanese
        // Chinese: Taiwan, Hong Kong, Macao and "Traditional" itself read Traditional
        0x04 => match display {
            0x0404 | 0x0c04 | 0x1404 | 0x7c04 => 1028,
            _ => 2052,
        },
        0x0a => 3082, // Spanish
        0x07 => 1031, // German
        0x0c => 1036, // French
        0x16 => 1046, // Portuguese
        _ => 1033,
    }
}

/// Shows a folder picker for the script folder and puts the choice into `CMSC_BROWSED`.
///
/// Not into `SCRIPTFOLDER` directly: an edit field does not notice a property that a custom
/// action changed. The page copies `CMSC_BROWSED` over with an event of its own, which the
/// field does notice.
#[no_mangle]
pub extern "system" fn CmscBrowse(handle: u32) -> u32 {
    let Some(session) = Session::open(handle) else {
        return ERROR_SUCCESS;
    };
    let start = normalize_folder(&session.property("SCRIPTFOLDER")).unwrap_or_default();
    let picked = unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let picked = pick_folder(Path::new(&start), &session.text("CMSC_TEXT_PICKTITLE", "Choose the script folder"));
        if com.is_ok() {
            CoUninitialize();
        }
        picked
    };
    session.set_property("CMSC_BROWSED", &picked.map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default());
    ERROR_SUCCESS
}

/// The folder the user picks, starting at `start` when that exists. `None` when cancelled.
unsafe fn pick_folder(start: &Path, title: &str) -> Option<PathBuf> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
    let options = dialog.GetOptions().ok()?;
    dialog.SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM).ok()?;
    let _ = dialog.SetTitle(&HSTRING::from(title));
    if start.is_dir() {
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None) {
            let _ = dialog.SetFolder(&item);
        }
    }
    // Owned by the installer window, so that it stays in front of it. Fails when cancelled.
    dialog.Show(Some(GetForegroundWindow())).ok()?;
    let name = dialog.GetResult().ok()?.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let folder = name.to_string().ok().map(PathBuf::from);
    CoTaskMemFree(Some(name.0 as *const _));
    folder
}

/// Checks the options page. Sets `CMSC_OPTIONS_VALID` to `1` when the installation can go on;
/// otherwise tells the user what is wrong.
#[no_mangle]
pub extern "system" fn CmscCheckOptions(handle: u32) -> u32 {
    let Some(session) = Session::open(handle) else {
        return ERROR_SUCCESS;
    };
    if !session.property("CMSC_HASCONFIG").is_empty() {
        session.set_property("CMSC_OPTIONS_VALID", "1");
        return ERROR_SUCCESS;
    }
    match normalize_folder(&session.property("SCRIPTFOLDER")) {
        Ok(folder) => {
            session.set_script_folder(&folder);
            session.set_property("CMSC_OPTIONS_VALID", "1");
        }
        Err(problem) => {
            session.set_property("CMSC_OPTIONS_VALID", "0");
            let problem = match problem {
                Problem::BadCharacter => session
                    .text("CMSC_TEXT_BADCHARACTER", "The script folder contains a character that a path cannot have."),
                Problem::NotFullPath => session.text("CMSC_TEXT_NOTFULLPATH", "The script folder is not a full path."),
            };
            let hint = session.text(
                "CMSC_TEXT_FOLDERHINT",
                "Enter a full path such as D:\\Scripts, or leave the field empty to use the default folder.",
            );
            let text = HSTRING::from(format!("{problem}\n\n{hint}"));
            unsafe {
                MessageBoxW(Some(GetForegroundWindow()), &text, TITLE, MB_OK | MB_ICONWARNING);
            }
        }
    }
    ERROR_SUCCESS
}

/// After an uninstall: opens the folder with the user's settings and scripts, which the
/// uninstall keeps, and says that deleting it is up to the user.
#[no_mangle]
pub extern "system" fn CmscFarewell(handle: u32) -> u32 {
    let Some(dir) = Config::dir().filter(|dir| dir.is_dir()) else {
        return ERROR_SUCCESS;
    };
    let text = |name: &str, fallback: &str| match Session::open(handle) {
        Some(session) => session.text(name, fallback),
        None => fallback.to_string(),
    };
    unsafe {
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = exec::execute(&dir, None, &[]);
        if com.is_ok() {
            CoUninitialize();
        }
        let text = HSTRING::from(format!(
            "{}\n\n{}\n{}\n\n{}",
            text("CMSC_TEXT_REMOVED", "CMScriptCaller has been removed from this computer."),
            text("CMSC_TEXT_KEPT", "Your settings and scripts were kept:"),
            dir.display(),
            text("CMSC_TEXT_DELETE", "That folder is open now. Delete it yourself if you no longer need it."),
        ));
        // Top-most: the Explorer window that just opened would cover it otherwise
        MessageBoxW(None, &text, TITLE, MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND | MB_TOPMOST);
    }
    ERROR_SUCCESS
}

/// Tidies a script folder as typed by the user: surrounding spaces and quotes go, and so does a
/// trailing separator. Empty means "the default folder". Anything else must be a full path.
fn normalize_folder(typed: &str) -> Result<String, Problem> {
    let text = typed.trim().trim_matches('"').trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    if text.contains(['"', '<', '>', '|', '?', '*']) {
        return Err(Problem::BadCharacter);
    }
    let path = Path::new(text);
    // `has_root` rules out "D:folder", which is relative to the current folder of drive D
    if !path.is_absolute() || !path.has_root() {
        return Err(Problem::NotFullPath);
    }
    // Collecting the components drops repeated and trailing separators, and keeps "D:\" whole
    Ok(path.components().collect::<PathBuf>().to_string_lossy().into_owned())
}

/// What is wrong with a script folder as typed.
#[derive(Debug, PartialEq, Eq)]
enum Problem {
    BadCharacter,
    NotFullPath,
}

/// `text` as one command line argument, by the rules that Windows programs parse it back with.
fn quote_argument(text: &str) -> String {
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
    for character in text.chars() {
        match character {
            '\\' => backslashes += 1,
            '"' => {
                // The backslashes before a quote, and the quote itself, each need escaping
                quoted.extend(std::iter::repeat('\\').take(backslashes + 1));
                backslashes = 0;
            }
            _ => backslashes = 0,
        }
        quoted.push(character);
    }
    // Backslashes at the very end would escape the closing quote
    quoted.extend(std::iter::repeat('\\').take(backslashes));
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    #[test]
    fn normalize_folder_tidies_what_was_typed() {
        assert_eq!(normalize_folder(""), Ok(String::new()));
        assert_eq!(normalize_folder("   "), Ok(String::new()));
        assert_eq!(normalize_folder(" \"D:\\My Scripts\\\" "), Ok("D:\\My Scripts".to_string()));
        assert_eq!(normalize_folder("D:\\a\\\\b\\"), Ok("D:\\a\\b".to_string()));
        assert_eq!(normalize_folder("D:\\"), Ok("D:\\".to_string()));
        assert_eq!(normalize_folder("\\\\server\\share\\스크립트"), Ok("\\\\server\\share\\스크립트".to_string()));
    }

    #[test]
    fn normalize_folder_rejects_what_is_not_a_full_path() {
        for typed in ["Scripts", "..\\Scripts", "D:Scripts", "\\Scripts", "D:\\a\"b", "D:\\what?"] {
            assert!(normalize_folder(typed).is_err(), "{typed}");
        }
    }

    #[test]
    fn closest_language_goes_by_the_language_not_the_region() {
        assert_eq!(closest_language(0x0412), 1042); // ko-KR
        assert_eq!(closest_language(0x080a), 3082); // es-MX
        assert_eq!(closest_language(0x0816), 1046); // pt-PT
        assert_eq!(closest_language(0x0c0c), 1036); // fr-CA
        assert_eq!(closest_language(0x0c07), 1031); // de-AT
        assert_eq!(closest_language(0x0804), 2052); // zh-CN
        assert_eq!(closest_language(0x1004), 2052); // zh-SG
        assert_eq!(closest_language(0x0c04), 1028); // zh-HK
        assert_eq!(closest_language(0x0404), 1028); // zh-TW
        assert_eq!(closest_language(0x0809), 1033); // en-GB
        assert_eq!(closest_language(0x0419), 1033); // ru-RU: not offered
        for lcid in [0x0412u16, 0x0411, 0x0804, 0x0404, 0x0c0a, 0x0407, 0x040c, 0x0416, 0x0409] {
            assert!(LANGUAGES.contains(&closest_language(lcid)));
        }
    }

    /// What a program started with `command_line` receives as its arguments.
    fn parsed(command_line: &str) -> Vec<String> {
        unsafe {
            let mut count = 0;
            let arguments = CommandLineToArgvW(&HSTRING::from(command_line), &mut count);
            let list = (0..count as usize).map(|at| (*arguments.add(at)).to_string().unwrap()).collect();
            let _ = LocalFree(Some(HLOCAL(arguments as *mut _)));
            list
        }
    }

    #[test]
    fn quote_argument_survives_the_command_line() {
        for text in ["", "D:\\", "D:\\My Scripts", "\\\\server\\share\\", "a\\\"b\\\\\"c\\\\", "한글 폴더\\"] {
            let line = format!("host.exe --register --script-folder {} --examples \"1\"", quote_argument(text));
            assert_eq!(parsed(&line), ["host.exe", "--register", "--script-folder", text, "--examples", "1"], "{line}");
        }
    }
}
