//! Setup commands of the host exe (`cmscript_caller_host.exe --<command>`), used by the installer
//! and by the Start menu shortcut.
//!
//! The context menu entry comes from a sparse package (an MSIX holding only the manifest, with the
//! binaries in an "external location", which is the install folder). Windows registers such a
//! package per user, and accepts it only when its signer is trusted machine-wide. That splits the
//! setup work in two:
//!
//! | command               | runs as                    | does                                               |
//! |-----------------------|----------------------------|----------------------------------------------------|
//! | `--machine-install`   | administrator (installer)  | trusts the package signer, arranges for the other  |
//! |                       |                            | users to get registered at their next sign-in      |
//! |                       |                            | (`--examples <1 or 0>`: whether they get examples) |
//! | `--register`          | each user                  | registers the package for that user and creates    |
//! |                       |                            | the user's config and example scripts              |
//! |                       |                            | (`--script-folder <path>`, `--examples <1 or 0>`)  |
//! | `--unregister`        | each user                  | removes the package for that user                  |
//! | `--machine-uninstall` | administrator (installer)  | removes the package for all users and undoes       |
//! |                       |                            | `--machine-install`                                |
//! | `--edit-config`       | each user (Start menu)     | opens the user's config file in its editor         |
//!
//! Everything a command does is printed to standard output, which the installer captures into the
//! MSI log. The per-user commands also append to `%APPDATA%\CMScriptCaller\setup.log`, because
//! they run unattended at sign-in for users other than the one who installed.

use std::ffi::{c_void, OsString};
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, HRESULT, HSTRING, PCWSTR};
use windows::ApplicationModel::Package;
use windows::Foundation::Uri;
use windows::Management::Deployment::{
    AddPackageOptions, DeploymentProgress, DeploymentResult, PackageManager, RemovalOptions,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_BAD_LENGTH, ERROR_FILE_NOT_FOUND, ERROR_INSTALL_PACKAGE_DOWNGRADE, ERROR_PACKAGES_IN_USE,
    ERROR_PACKAGE_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, WIN32_ERROR,
};
use windows::Win32::Security::{
    GetTokenInformation, IsWellKnownSid, TokenUser, WinLocalSystemSid, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Security::Cryptography::{
    CertAddCertificateContextToStore, CertCloseStore, CertCompareCertificateName, CertDeleteCertificateFromStore,
    CertFindCertificateInStore, CertFreeCertificateContext, CertGetCertificateContextProperty, CertGetNameStringW,
    CertOpenStore, CERT_NAME_RDN_TYPE, CERT_X500_NAME_STR,
    CryptMsgClose, CryptMsgGetParam, CryptQueryObject, CERT_CONTEXT, CERT_FIND_SHA1_HASH, CERT_FIND_SUBJECT_CERT,
    CERT_OPEN_STORE_FLAGS, CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED, CERT_QUERY_ENCODING_TYPE,
    CERT_QUERY_FORMAT_FLAG_BINARY, CERT_QUERY_OBJECT_FILE, CERT_SHA1_HASH_PROP_ID, CERT_STORE_ADD_USE_EXISTING,
    CERT_STORE_PROV_SYSTEM_W, CERT_STORE_READONLY_FLAG, CERT_SYSTEM_STORE_LOCAL_MACHINE, CMSG_SIGNER_CERT_INFO_PARAM, CRYPT_INTEGER_BLOB,
    HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE,
    KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW, MODULEENTRY32W,
    PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};
use windows_future::IAsyncOperationWithProgress;

use crate::config::Config;
use crate::exec;

/// The `Identity Name` of `package/AppxManifest.xml`.
pub const PACKAGE_NAME: &str = "x2605.CMScriptCaller";

const MSIX_FILE: &str = "CMScriptCaller.msix";
const DLL_FILE: &str = "cmscript_caller.dll";
const HOST_FILE: &str = "cmscript_caller_host.exe";
const EXAMPLES_FOLDER: &str = "examples";

/// Machine-wide state of this program (HKLM).
const MACHINE_KEY: &str = "SOFTWARE\\x2605\\CMScriptCaller";
const MACHINE_KEY_PARENT: &str = "SOFTWARE\\x2605";
/// SHA-1 thumbprint (hex) of the signer certificate that `--machine-install` added to the trust
/// store. Present only when it was added by us, so that `--machine-uninstall` removes exactly
/// what was added and never a certificate that had been trusted before.
const TRUSTED_SIGNER_VALUE: &str = "TrustedSigner";
/// Where the program is installed. The installer reads it to offer the same folder on an upgrade.
const INSTALL_DIR_VALUE: &str = "InstallDir";
/// `"1"` or `"0"`: whether a user who has no settings yet gets the example scripts.
const EXAMPLES_VALUE: &str = "Examples";

/// Active Setup: Windows runs `StubPath` once per user at sign-in, whenever the `Version` here is
/// higher than the one it remembered for that user. This is what registers the package for the
/// users other than the one who ran the installer.
const ACTIVE_SETUP_KEY: &str =
    "SOFTWARE\\Microsoft\\Active Setup\\Installed Components\\{0024ECF2-BCB3-4FA5-9307-AAF3967D2538}";

/// The Start menu group of the publisher, relative to `%ProgramData%` (the Start menu of all
/// users) or to a user's `AppData\Roaming`, and the shortcuts in it that belong to this program
/// (the names given in `installer/Package.wxs`). Anything else in such a group means that
/// another program of the same publisher is installed.
const MENU_GROUP: &str = "Microsoft\\Windows\\Start Menu\\Programs\\x2605";
/// Holds `ProfilesDirectory`, the folder that the user profiles are in.
const PROFILE_LIST_KEY: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList";
const OWN_SHORTCUTS: [&str; 2] = ["CMScriptCaller Settings.lnk", "Uninstall CMScriptCaller.lnk"];

/// How long `--machine-uninstall` waits for the COM surrogate to let go of the DLL.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(20);

type Outcome<T> = std::result::Result<T, String>;

/// Adds what was being done to an error.
trait Context<T> {
    fn context(self, what: &str) -> Outcome<T>;
}

impl<T, E: std::fmt::Display> Context<T> for std::result::Result<T, E> {
    fn context(self, what: &str) -> Outcome<T> {
        self.map_err(|error| format!("{what}: {error}"))
    }
}

/// What the installer's options page chose, passed along as options of a setup command.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Options {
    /// The script folder for a user who has no config file yet. `None` = the default folder.
    script_folder: Option<PathBuf>,
    /// Whether users without settings get the example scripts. `None` = as the machine was set up.
    examples: Option<bool>,
}

impl Options {
    /// Reads `--script-folder <path>` and `--examples <1 or 0>`. An empty value is the same as
    /// leaving the option out; anything unknown is ignored.
    fn parse(arguments: &[OsString]) -> Self {
        let mut options = Self::default();
        let mut rest = arguments.iter();
        while let Some(name) = rest.next() {
            match name.to_str() {
                Some("--script-folder") => {
                    options.script_folder = rest.next().filter(|value| !value.is_empty()).map(PathBuf::from);
                }
                Some("--examples") => {
                    options.examples = rest.next().map(|value| !value.is_empty() && value != "0");
                }
                _ => {}
            }
        }
        options
    }
}

/// Whether a user who has no settings yet gets the example scripts, as chosen when the program
/// was installed. Yes, unless it was turned off.
pub(crate) fn machine_wants_examples() -> bool {
    read_string(MACHINE_KEY, EXAMPLES_VALUE).as_deref() != Some("0")
}

/// Sets up the config file and the script folder of a user who has neither: the user opened the
/// menu without ever having run `--register` with options (someone else installed the program).
/// Does nothing when the config file exists.
pub(crate) fn first_run(install_dir: &Path) {
    log_to_user_file();
    ensure_user_data(install_dir, &Options::default());
}

/// Runs the setup command `command`. Returns the process exit code, or `None` when `command` is
/// not a setup command.
pub fn run(command: &str, arguments: &[OsString]) -> Option<i32> {
    let options = Options::parse(arguments);
    let Some(install_dir) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf))
    else {
        say("cannot find the folder of this executable");
        return Some(1);
    };

    let outcome = match command {
        "--register" => {
            log_to_user_file();
            register(&install_dir, &options)
        }
        "--unregister" => {
            log_to_user_file();
            unregister()
        }
        "--edit-config" => {
            log_to_user_file();
            edit_config(&install_dir)
        }
        "--machine-install" => machine_install(&install_dir, &options),
        "--machine-uninstall" => {
            machine_uninstall(&install_dir);
            Ok(())
        }
        _ => return None,
    };
    Some(match outcome {
        Ok(()) => 0,
        Err(message) => {
            say(&format!("{command} failed: {message}"));
            1
        }
    })
}

// ---------------------------------------------------------------------------
// per-user commands
// ---------------------------------------------------------------------------

/// Registers the package for the current user, with `install_dir` as its external location, and
/// makes sure the user has a config file. Does nothing when that is already the case, so it is
/// safe (and cheap) to run again.
fn register(install_dir: &Path, options: &Options) -> Outcome<()> {
    if is_local_system() {
        // An unattended deployment runs the installer as the system account, which is nobody's
        // desktop session. The real users are registered when they sign in.
        say("running as the system account -> nothing to register; users are registered at sign-in");
        return Ok(());
    }
    let registered = register_package(install_dir);
    // The config and the examples do not depend on the registration having worked
    ensure_user_data(install_dir, options);
    registered
}

/// Whether this process runs as the local system account.
fn is_local_system() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        // A TOKEN_USER is a small header followed by the SID it points to (at most 68 bytes).
        // (u64 elements: the buffer is read as a struct holding a pointer, so it must be aligned)
        let mut buffer = [0u64; 32];
        let mut size = 0u32;
        let read = GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut c_void),
            std::mem::size_of_val(&buffer) as u32,
            &mut size,
        );
        let _ = CloseHandle(token);
        if read.is_err() {
            return false;
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        IsWellKnownSid(user.User.Sid, WinLocalSystemSid).as_bool()
    }
}

fn register_package(install_dir: &Path) -> Outcome<()> {
    let msix = install_dir.join(MSIX_FILE);
    if !msix.is_file() {
        return Err(format!("{} is missing", msix.display()));
    }
    let install_dir = install_dir.to_path_buf();
    in_mta(move || {
        let manager = PackageManager::new().context("cannot reach the package manager")?;
        let registered_here = |manager: &PackageManager| -> Outcome<bool> {
            Ok(own_packages(manager, Scope::CurrentUser)?
                .iter()
                .any(|package| is_current(package, &install_dir)))
        };
        let extension = install_dir.join(DLL_FILE);
        if registered_here(&manager)? {
            say("already registered");
            end_surrogates(Some(&extension));
            return Ok(());
        }
        if !own_packages(&manager, Scope::CurrentUser)?.is_empty() {
            // Windows refuses to replace a package while one of its processes is running
            end_surrogates(None);
        }

        // First attempt: on top of whatever is registered. This is the normal path, both for a
        // first registration and for an upgrade, and it leaves an existing registration alone
        // when it fails (an unsigned or untrusted package, a policy that blocks sideloading...).
        match add_package(&manager, &msix, &install_dir) {
            Ok(()) if registered_here(&manager)? => {
                say(&format!("registered for the current user, external location {}", install_dir.display()));
                end_surrogates(Some(&extension));
                return Ok(());
            }
            // Accepted without taking effect: the same package was registered already, pointing
            // at another folder
            Ok(()) => say("the registration did not take effect"),
            Err(failure) if failure.is_conflict() => say(&failure.message),
            Err(failure) => return Err(failure.message),
        }

        // Second attempt: the previous registration itself is what is in the way (the same
        // version with other content or another location), so it has to go first.
        for package in own_packages(&manager, Scope::CurrentUser)? {
            let full_name = full_name_of(&package)?;
            say(&format!("removing the previous registration: {full_name}"));
            let removal = manager
                .RemovePackageAsync(&HSTRING::from(&full_name))
                .context("cannot start the removal")?;
            finish(removal, "removing the previous registration").map_err(|failure| failure.message)?;
        }
        end_surrogates(None);
        add_package(&manager, &msix, &install_dir).map_err(|failure| failure.message)?;
        say(&format!("registered for the current user, external location {}", install_dir.display()));
        end_surrogates(Some(&extension));
        Ok(())
    })
}

fn add_package(manager: &PackageManager, msix: &Path, install_dir: &Path) -> std::result::Result<(), Failure> {
    let start = || -> Outcome<_> {
        let options = AddPackageOptions::new().context("cannot create the registration options")?;
        options
            .SetExternalLocationUri(&uri_of(install_dir)?)
            .context("cannot set the external location")?;
        // Lets an older build replace a newer one (reinstalling a previous release)
        options.SetForceUpdateFromAnyVersion(true).context("cannot set the registration options")?;
        // Lets Windows close what still runs from the package that is being replaced
        options.SetForceTargetAppShutdown(true).context("cannot set the registration options")?;
        manager
            .AddPackageByUriAsync(&uri_of(msix)?, &options)
            .context("cannot start the registration")
    };
    let addition = start().map_err(Failure::plain)?;
    finish(addition, "registering the package")
}

/// Removes the package for the current user.
fn unregister() -> Outcome<()> {
    in_mta(|| {
        let manager = PackageManager::new().context("cannot reach the package manager")?;
        for package in own_packages(&manager, Scope::CurrentUser)? {
            let full_name = full_name_of(&package)?;
            let removal = manager
                .RemovePackageAsync(&HSTRING::from(&full_name))
                .context("cannot start the removal")?;
            finish(removal, "removing the package").map_err(|failure| failure.message)?;
            say(&format!("removed for the current user: {full_name}"));
        }
        end_surrogates(None);
        Ok(())
    })
}

/// Opens the user's config file in the program associated with it (Notepad when there is none).
///
/// Also repairs what a user may be missing: the registration (for example when the program was
/// reinstalled while this user had no sign-in in between) and the config file itself.
fn edit_config(install_dir: &Path) -> Outcome<()> {
    if let Err(message) = register_package(install_dir) {
        // Not fatal here: the config can be edited regardless
        say(&format!("could not make sure the package is registered: {message}"));
    }
    ensure_user_data(install_dir, &Options::default());

    let path = Config::path().ok_or("%APPDATA% is not set")?;
    // Creates the file when ensure_user_data could not (it only acts on a first run)
    Config::load_from(&path);

    unsafe {
        // The shell wants a single-threaded apartment for launching
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let opened = exec::execute(&path, None, &[]).or_else(|_| {
            say("no program is associated with .json files -> opening in Notepad");
            exec::execute(Path::new("notepad.exe"), None, std::slice::from_ref(&path))
        });
        if com.is_ok() {
            CoUninitialize();
        }
        opened.context("cannot open the config file")
    }
}

/// On a user's first run, creates the config file and the script folder, and puts the example
/// scripts into it (unless they were turned off), so that the menu shows something right away.
///
/// "First run" means that there is no config file yet. An existing config is never touched, and
/// neither is an `examples` folder that the script folder already has.
fn ensure_user_data(install_dir: &Path, options: &Options) {
    let Some(config_path) = Config::path() else {
        return;
    };
    ensure_user_data_at(&config_path, install_dir, options);
}

fn ensure_user_data_at(config_path: &Path, install_dir: &Path, options: &Options) {
    if config_path.exists() {
        return;
    }
    let mut config = Config::default();
    if let Some(folder) = &options.script_folder {
        config.script_folder = folder.clone();
    }
    let folder = &config.script_folder;
    match std::fs::create_dir_all(folder) {
        Ok(()) => {
            let (from, to) = (install_dir.join(EXAMPLES_FOLDER), folder.join(EXAMPLES_FOLDER));
            if options.examples.unwrap_or_else(machine_wants_examples) && from.is_dir() && !to.exists() {
                match copy_tree(&from, &to) {
                    Ok(()) => say(&format!("put the example scripts into {}", to.display())),
                    Err(error) => say(&format!("could not copy the example scripts to {}: {error}", to.display())),
                }
            }
        }
        // The config is written all the same: the user can see and correct the folder in there
        Err(error) => say(&format!("could not create the script folder {}: {error}", folder.display())),
    }
    // Written last: if anything above was cut short, the next run starts over
    config.write_default(config_path);
    say(&format!("created {}", config_path.display()));
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// machine-wide commands (need administrator rights)
// ---------------------------------------------------------------------------

fn machine_install(install_dir: &Path, options: &Options) -> Outcome<()> {
    trust_signer(&install_dir.join(MSIX_FILE))?;

    write_string(MACHINE_KEY, INSTALL_DIR_VALUE, &install_dir.to_string_lossy())?;
    let examples = options.examples.unwrap_or_else(machine_wants_examples);
    write_string(MACHINE_KEY, EXAMPLES_VALUE, if examples { "1" } else { "0" })?;

    // Registered for the other users at their next sign-in (see ACTIVE_SETUP_KEY)
    let stub = format!("\"{}\" --register", install_dir.join(HOST_FILE).display());
    let version = active_setup_version(SystemTime::now());
    write_string(ACTIVE_SETUP_KEY, "", "CMScriptCaller")?;
    write_string(ACTIVE_SETUP_KEY, "StubPath", &stub)?;
    write_string(ACTIVE_SETUP_KEY, "Version", &version)?;
    write_dword(ACTIVE_SETUP_KEY, "IsInstalled", 1)?;
    say(&format!("sign-in registration set up, version {version}"));
    Ok(())
}

/// Undoes `machine_install` and removes the package for every user. Never fails: an uninstall
/// that stops halfway would leave the machine in a worse state than one that carries on.
fn machine_uninstall(install_dir: &Path) {
    let registered_from = install_dir.to_path_buf();
    let removed = in_mta(move || {
        let manager = PackageManager::new().context("cannot reach the package manager")?;
        for package in own_packages(&manager, Scope::AllUsers)? {
            let full_name = full_name_of(&package)?;
            // Only what was registered from this installation. A registration that points at
            // another folder (a developer's own build, say) is not ours to remove. When the
            // location cannot be read, assume it is ours: an uninstall should not leave a
            // registration behind that points at deleted files.
            let ours = package
                .EffectiveExternalPath()
                .map_or(true, |location| same_path(Path::new(&location.to_string()), &registered_from));
            if !ours {
                say(&format!("left alone, registered from another folder: {full_name}"));
                continue;
            }
            let removal = manager
                .RemovePackageWithOptionsAsync(&HSTRING::from(&full_name), RemovalOptions::RemoveForAllUsers)
                .context("cannot start the removal")?;
            finish(removal, "removing the package for all users").map_err(|failure| failure.message)?;
            say(&format!("removed for all users: {full_name}"));
        }
        Ok(())
    });
    if let Err(message) = removed {
        say(&format!("could not remove the package for all users: {message}"));
    }

    delete_key(ACTIVE_SETUP_KEY);

    // The certificate goes only when this program added it, and when no other program of the
    // same publisher is installed: such a program is signed with the same certificate.
    let others: Vec<String> = menu_groups().iter().flat_map(|group| other_programs_in(group)).collect();
    let mut kept = false;
    match read_string(MACHINE_KEY, TRUSTED_SIGNER_VALUE) {
        Some(thumbprint) if !others.is_empty() => {
            kept = true;
            say(&format!(
                "kept the signer certificate {thumbprint}: the publisher's Start menu group still holds {}",
                others.join(", ")
            ));
        }
        Some(thumbprint) => match untrust_signer(&thumbprint) {
            Ok(()) => say(&format!("removed the signer certificate {thumbprint} from the trust store")),
            Err(message) => say(&format!("could not remove the signer certificate {thumbprint}: {message}")),
        },
        None => say("the signer certificate was not added by this program -> left alone"),
    }
    if kept {
        // The record of having added the certificate stays with it: a later installation finds
        // the certificate trusted already, and its uninstall still knows to remove it
        say(&format!("kept HKLM\\{MACHINE_KEY}, which records that"));
    } else {
        delete_key(MACHINE_KEY);
        // Only goes away when nothing else of the same vendor is left under it
        delete_key(MACHINE_KEY_PARENT);
    }

    // A surrogate process still has the DLL loaded. Ending it lets the installer delete the file
    // instead of scheduling it for the next restart.
    end_surrogates(None);
    let dll = install_dir.join(DLL_FILE);
    if !wait_until_unlocked(&dll, UNLOCK_TIMEOUT) {
        say(&format!("{} is still in use; the installer may ask for a restart", dll.display()));
    }
}

/// Every place the publisher's Start menu group can be: the Start menu of all users, and that
/// of each user profile. (This runs as the system account, so "the current user" is nobody.)
fn menu_groups() -> Vec<PathBuf> {
    let mut groups = Vec::new();
    if let Some(data) = std::env::var_os("ProgramData") {
        groups.push(Path::new(&data).join(MENU_GROUP));
    }
    let profiles = read_string(PROFILE_LIST_KEY, "ProfilesDirectory")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("PUBLIC").and_then(|public| Path::new(&public).parent().map(Path::to_path_buf)));
    if let Some(entries) = profiles.and_then(|profiles| std::fs::read_dir(profiles).ok()) {
        groups.extend(
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path().join("AppData").join("Roaming").join(MENU_GROUP)),
        );
    }
    groups
}

/// What the publisher's Start menu group holds besides the shortcuts of this program.
fn other_programs_in(menu_group: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(menu_group) else {
        return Vec::new();
    };
    let mut others: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        // desktop.ini only describes the folder itself
        .filter(|name| !name.eq_ignore_ascii_case("desktop.ini"))
        .filter(|name| !OWN_SHORTCUTS.iter().any(|own| name.eq_ignore_ascii_case(own)))
        .collect();
    others.sort();
    others
}

/// The 4-part version for Active Setup: the program version, then the day of installation.
///
/// Windows reruns the sign-in registration for a user only when this is *higher* than what it
/// remembered for that user. The day part makes a reinstall of the same program version count as
/// higher, for the users whose registration the uninstall in between removed. (Two installs of
/// the same version on one day stay equal; `--edit-config` covers that case.)
fn active_setup_version(now: SystemTime) -> String {
    // 2026-01-01T00:00:00Z
    const EPOCH_SECONDS: u64 = 1_767_225_600;
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs());
    // Each part of an Active Setup version has to fit in 16 bits
    let day = (seconds.saturating_sub(EPOCH_SECONDS) / 86_400).min(u16::MAX as u64);
    let (major, minor, patch) = program_version();
    format!("{major},{minor},{patch},{day}")
}

/// The version of this build. `build.ps1` stamps the same numbers into the package manifest
/// (as `major.minor.patch.0`) and into the installer.
fn program_version() -> (u16, u16, u16) {
    let part = |text: &str| text.parse::<u16>().unwrap_or(0);
    (
        part(env!("CARGO_PKG_VERSION_MAJOR")),
        part(env!("CARGO_PKG_VERSION_MINOR")),
        part(env!("CARGO_PKG_VERSION_PATCH")),
    )
}

/// Waits until nobody has `file` open any more (or it does not exist). Returns false on timeout.
fn wait_until_unlocked(file: &Path, timeout: Duration) -> bool {
    let started = Instant::now();
    loop {
        // share_mode(0) = exclusive: succeeds only when no other handle to the file is open
        match std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(file) {
            Ok(_) => return true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) if started.elapsed() >= timeout => return false,
            Err(_) => std::thread::sleep(Duration::from_millis(250)),
        }
    }
}

// ---------------------------------------------------------------------------
// surrogate processes
// ---------------------------------------------------------------------------

/// Ends the COM surrogate processes (`dllhost.exe`) that have the shell extension loaded, except
/// those that loaded it from `keep`. Returns how many were ended.
///
/// Explorer starts a surrogate on demand and can keep it alive for a long time. A surrogate left
/// over from an earlier registration does harm in two ways (both observed):
/// - while it runs, Windows refuses to replace the package it belongs to ("the following apps
///   need to be closed")
/// - once its package is gone, it blocks the surrogate of the new registration from starting, so
///   the menu entry never shows up although the package is registered correctly
///
/// Ending one is safe: it holds no state, and Explorer starts a new one the next time the menu opens.
/// Processes of other users can only be ended with administrator rights; those that cannot be
/// opened are skipped.
fn end_surrogates(keep: Option<&Path>) -> usize {
    let mut ended = 0;
    unsafe {
        let Ok(processes) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return 0;
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(processes, &mut entry).is_ok();
        while more {
            if wide_text(&entry.szExeFile).eq_ignore_ascii_case("dllhost.exe") {
                if let Some(loaded_from) = module_path(entry.th32ProcessID, DLL_FILE) {
                    let kept = keep.is_some_and(|keep| same_path(&loaded_from, keep));
                    if !kept && end_process(entry.th32ProcessID) {
                        say(&format!("ended the surrogate process {} ({})", entry.th32ProcessID, loaded_from.display()));
                        ended += 1;
                    }
                }
            }
            more = Process32NextW(processes, &mut entry).is_ok();
        }
        let _ = CloseHandle(processes);
    }
    ended
}

/// The full path of the module named `name` in process `process_id`, if it has such a module
/// loaded (and the process can be inspected).
fn module_path(process_id: u32, name: &str) -> Option<PathBuf> {
    unsafe {
        // Taking this snapshot fails with ERROR_BAD_LENGTH while the process is loading or
        // unloading a module; the documented remedy is to try again
        let mut attempts = 0;
        let modules = loop {
            match CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, process_id) {
                Ok(snapshot) => break snapshot,
                Err(error) if error.code() == ERROR_BAD_LENGTH.to_hresult() && attempts < 10 => {
                    attempts += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => return None,
            }
        };
        let mut entry = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut more = Module32FirstW(modules, &mut entry).is_ok();
        while more {
            if wide_text(&entry.szModule).eq_ignore_ascii_case(name) {
                found = Some(PathBuf::from(wide_text(&entry.szExePath)));
                break;
            }
            more = Module32NextW(modules, &mut entry).is_ok();
        }
        let _ = CloseHandle(modules);
        found
    }
}

/// Ends a process and waits (briefly) until it is really gone, so that the files it had loaded
/// are free again. Returns false when the process could not be ended.
fn end_process(process_id: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, process_id) else {
            return false;
        };
        let ended = TerminateProcess(process, 0).is_ok();
        if ended {
            WaitForSingleObject(process, 5000);
        }
        let _ = CloseHandle(process);
        ended
    }
}

/// A NUL-terminated UTF-16 buffer as text.
fn wide_text(buffer: &[u16]) -> String {
    let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

// ---------------------------------------------------------------------------
// package manager
// ---------------------------------------------------------------------------

enum Scope {
    CurrentUser,
    /// Needs administrator rights
    AllUsers,
}

/// Runs `work` on a thread of its own inside a multi-threaded apartment. Waiting for the result
/// of a package operation would not be allowed on a single-threaded apartment thread, and the
/// caller's thread may need to be one (for the shell).
fn in_mta<T: Send + 'static>(work: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    std::thread::spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let outcome = work();
        if com.is_ok() {
            CoUninitialize();
        }
        outcome
    })
    .join()
    .unwrap_or_else(|_| Err("the package operation panicked".to_string()))
}

/// The registered packages of this program. Normally none or one.
fn own_packages(manager: &PackageManager, scope: Scope) -> Outcome<Vec<Package>> {
    // Looked up by name alone. The lookups that take a publisher or a family name would tie this
    // code to one particular signing certificate.
    let all = match scope {
        // An empty security id means the current user
        Scope::CurrentUser => manager.FindPackagesByUserSecurityId(&HSTRING::new()),
        Scope::AllUsers => manager.FindPackages(),
    }
    .context("cannot list the installed packages")?;

    let mut found = Vec::new();
    for package in all {
        let name = package.Id().and_then(|id| id.Name());
        if name.is_ok_and(|name| name == PACKAGE_NAME) {
            found.push(package);
        }
    }
    Ok(found)
}

fn full_name_of(package: &Package) -> Outcome<String> {
    package
        .Id()
        .and_then(|id| id.FullName())
        .map(|name| name.to_string())
        .context("cannot read the package name")
}

/// Whether `package` is this build, registered with `install_dir` as its external location.
fn is_current(package: &Package, install_dir: &Path) -> bool {
    let Ok(version) = package.Id().and_then(|id| id.Version()) else {
        return false;
    };
    let (major, minor, patch) = program_version();
    let same_version = (version.Major, version.Minor, version.Build, version.Revision) == (major, minor, patch, 0);
    let same_location = package
        .EffectiveExternalPath()
        .is_ok_and(|location| same_path(Path::new(&location.to_string()), install_dir));
    same_version && same_location
}

fn same_path(a: &Path, b: &Path) -> bool {
    let key = |path: &Path| path.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
    key(a) == key(b)
}

/// Why a package operation failed.
struct Failure {
    message: String,
    /// The error codes Windows reported (the operation's own and the more specific "extended" one)
    codes: Vec<HRESULT>,
}

impl Failure {
    fn plain(message: String) -> Self {
        Self { message, codes: Vec::new() }
    }

    /// Whether the registration was refused because of the package that is registered already:
    /// the same version with other content, a newer version, or one that is still running.
    /// Removing that one first helps here, and only here.
    fn is_conflict(&self) -> bool {
        let conflicts = [
            ERROR_PACKAGE_ALREADY_EXISTS.to_hresult(),
            ERROR_INSTALL_PACKAGE_DOWNGRADE.to_hresult(),
            ERROR_PACKAGES_IN_USE.to_hresult(),
        ];
        // Windows often reports only a generic code and names the real one in the explanation
        // ("error 0x800B0100: ..."), so the text is searched as well.
        let message = self.message.to_uppercase();
        conflicts
            .iter()
            .any(|conflict| self.codes.contains(conflict) || message.contains(&format!("0X{:08X}", conflict.0)))
    }
}

/// Waits for a package operation to end. A failure carries the explanation Windows gives for it.
fn finish(
    operation: IAsyncOperationWithProgress<DeploymentResult, DeploymentProgress>,
    what: &str,
) -> std::result::Result<(), Failure> {
    let explain = |result: &DeploymentResult| result.ErrorText().map(|text| text.to_string()).unwrap_or_default();
    match operation.join() {
        Ok(result) => match result.ExtendedErrorCode() {
            Ok(code) if code.is_err() => {
                Err(Failure { message: format!("{what}: {code:?} {}", explain(&result)), codes: vec![code] })
            }
            _ => Ok(()),
        },
        Err(error) => {
            // A failed operation still hands out a result object carrying the details
            let result = operation.GetResults().ok();
            let detail = result.as_ref().map(explain).unwrap_or_default();
            let mut codes = vec![error.code()];
            codes.extend(result.and_then(|result| result.ExtendedErrorCode().ok()));
            Err(Failure { message: format!("{what}: {error} {detail}").trim_end().to_string(), codes })
        }
    }
}

/// `path` as a URI for the package manager.
///
/// The path is handed over as it is: Windows turns a plain path into a correct `file:` URI by
/// itself, escaping '#', '%' and the like and keeping non-ASCII characters intact. A URI
/// percent-encoded by hand is *not* equivalent: Windows reads its escaped UTF-8 bytes back as
/// Latin-1, which silently points a non-ASCII path somewhere else.
fn uri_of(path: &Path) -> Outcome<Uri> {
    Uri::CreateUri(&HSTRING::from(path.as_os_str())).context("cannot make a URI of the path")
}

// ---------------------------------------------------------------------------
// signer certificate
// ---------------------------------------------------------------------------

const ENCODING: CERT_QUERY_ENCODING_TYPE = CERT_QUERY_ENCODING_TYPE(X509_ASN_ENCODING.0 | PKCS_7_ASN_ENCODING.0);

/// The certificate that signed a file.
struct Signer {
    context: *const CERT_CONTEXT,
}

impl Drop for Signer {
    fn drop(&mut self) {
        unsafe {
            let _ = CertFreeCertificateContext(Some(self.context));
        }
    }
}

impl Signer {
    /// Reads the signer certificate out of the signature embedded in `file`.
    fn of(file: &Path) -> Outcome<Self> {
        let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            let mut store = HCERTSTORE::default();
            let mut message: *mut c_void = std::ptr::null_mut();
            CryptQueryObject(
                CERT_QUERY_OBJECT_FILE,
                wide.as_ptr() as *const c_void,
                CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
                CERT_QUERY_FORMAT_FLAG_BINARY,
                0,
                None,
                None,
                None,
                Some(&mut store),
                Some(&mut message),
                None,
            )
            .map_err(|error| format!("{} is not signed ({error})", file.display()))?;

            let context = Self::find_signer(store, message);
            let _ = CryptMsgClose(Some(message));
            // A certificate context keeps its store alive, so the handle can be closed here
            let _ = CertCloseStore(Some(store), 0);
            context.map(|context| Self { context })
        }
    }

    unsafe fn find_signer(store: HCERTSTORE, message: *const c_void) -> Outcome<*const CERT_CONTEXT> {
        // The message describes its signer as a CERT_INFO (issuer + serial number) ...
        let mut size = 0u32;
        CryptMsgGetParam(message, CMSG_SIGNER_CERT_INFO_PARAM, 0, None, &mut size)
            .context("cannot read the signer of the signature")?;
        // (u64 elements: the buffer is read as a struct holding pointers, so it must be aligned)
        let mut info = vec![0u64; (size as usize).div_ceil(8).max(1)];
        CryptMsgGetParam(message, CMSG_SIGNER_CERT_INFO_PARAM, 0, Some(info.as_mut_ptr() as *mut c_void), &mut size)
            .context("cannot read the signer of the signature")?;

        // ... which identifies one of the certificates that came along with the signature
        let context = CertFindCertificateInStore(
            store,
            ENCODING,
            0,
            CERT_FIND_SUBJECT_CERT,
            Some(info.as_ptr() as *const c_void),
            None,
        );
        if context.is_null() {
            return Err("the signature does not carry its signer certificate".to_string());
        }
        Ok(context as *const CERT_CONTEXT)
    }

    /// The subject of the certificate, like `CN=Name, C=KR`.
    fn subject(&self) -> String {
        let format = CERT_X500_NAME_STR.0;
        let mut buffer = [0u16; 512];
        let length = unsafe {
            CertGetNameStringW(
                self.context,
                CERT_NAME_RDN_TYPE,
                0,
                Some(&format as *const u32 as *const c_void),
                Some(&mut buffer),
            )
        } as usize;
        // The length counts the terminator
        String::from_utf16_lossy(&buffer[..length.saturating_sub(1)])
    }

    /// Whether the certificate was issued by itself, that is, not by a certificate authority.
    fn is_self_signed(&self) -> bool {
        unsafe {
            let info = &*(*self.context).pCertInfo;
            CertCompareCertificateName(X509_ASN_ENCODING, &info.Subject, &info.Issuer).as_bool()
        }
    }

    fn thumbprint(&self) -> Outcome<[u8; 20]> {
        let mut hash = [0u8; 20];
        let mut size = hash.len() as u32;
        unsafe {
            CertGetCertificateContextProperty(
                self.context,
                CERT_SHA1_HASH_PROP_ID,
                Some(hash.as_mut_ptr() as *mut c_void),
                &mut size,
            )
            .context("cannot compute the certificate thumbprint")?;
        }
        Ok(hash)
    }
}

/// The machine-wide "Trusted People" store. A certificate in it is trusted as a package signer,
/// and for nothing beyond what that exact certificate signed (unlike a root certificate, it
/// cannot vouch for other certificates).
struct TrustStore(HCERTSTORE);

enum Access {
    Read,
    Write,
}

impl Drop for TrustStore {
    fn drop(&mut self) {
        unsafe {
            let _ = CertCloseStore(Some(self.0), 0);
        }
    }
}

impl TrustStore {
    /// Opening for writing needs administrator rights; reading does not.
    fn open(access: Access) -> Outcome<Self> {
        let access_flag = match access {
            Access::Read => CERT_STORE_READONLY_FLAG.0,
            Access::Write => 0,
        };
        unsafe {
            CertOpenStore(
                CERT_STORE_PROV_SYSTEM_W,
                CERT_QUERY_ENCODING_TYPE(0),
                None,
                CERT_OPEN_STORE_FLAGS(CERT_SYSTEM_STORE_LOCAL_MACHINE | access_flag),
                Some(w!("TrustedPeople").as_ptr() as *const c_void),
            )
            .map(Self)
            .context("cannot open the machine's Trusted People certificate store")
        }
    }

    /// The certificate with this thumbprint, or null. The caller owns the returned context.
    fn find(&self, thumbprint: &[u8; 20]) -> *const CERT_CONTEXT {
        let blob = CRYPT_INTEGER_BLOB { cbData: thumbprint.len() as u32, pbData: thumbprint.as_ptr() as *mut u8 };
        unsafe {
            CertFindCertificateInStore(
                self.0,
                ENCODING,
                0,
                CERT_FIND_SHA1_HASH,
                Some(&blob as *const CRYPT_INTEGER_BLOB as *const c_void),
                None,
            )
        }
    }

    fn contains(&self, thumbprint: &[u8; 20]) -> bool {
        let found = self.find(thumbprint);
        if found.is_null() {
            return false;
        }
        unsafe {
            let _ = CertFreeCertificateContext(Some(found));
        }
        true
    }
}

/// The signer of a file, as the installer shows it to the user before it is trusted.
pub(crate) struct SignerInfo {
    pub subject: String,
    /// SHA-1, upper-case hex
    pub thumbprint: String,
    /// Not issued by a certificate authority, so Windows trusts it only once it is added to the
    /// trust store
    pub self_signed: bool,
    /// In the machine's trust store already
    pub trusted: bool,
}

/// `None` when the file is not signed.
pub(crate) fn signer_info(file: &Path) -> Option<SignerInfo> {
    let signer = Signer::of(file).ok()?;
    let thumbprint = signer.thumbprint().ok()?;
    Some(SignerInfo {
        subject: signer.subject(),
        thumbprint: hex(&thumbprint).to_uppercase(),
        self_signed: signer.is_self_signed(),
        trusted: TrustStore::open(Access::Read).is_ok_and(|store| store.contains(&thumbprint)),
    })
}

/// Makes Windows accept the package: a self-signed signer certificate is added to the machine's
/// Trusted People store, unless it is there already. A certificate issued by a certificate
/// authority needs no such step and is left alone.
fn trust_signer(msix: &Path) -> Outcome<()> {
    let signer = Signer::of(msix)?;
    let thumbprint = signer.thumbprint()?;
    let name = hex(&thumbprint);
    if !signer.is_self_signed() {
        say(&format!("the package signer {name} was issued by a certificate authority -> nothing to trust"));
        return Ok(());
    }
    // Looking needs no write access, so a machine that trusts the signer already is left untouched
    if TrustStore::open(Access::Read)?.contains(&thumbprint) {
        say(&format!("the package signer {name} is trusted already"));
        return Ok(());
    }
    let store = TrustStore::open(Access::Write)?;
    unsafe {
        CertAddCertificateContextToStore(Some(store.0), signer.context, CERT_STORE_ADD_USE_EXISTING, None)
            .context("cannot add the package signer to the Trusted People store")?;
    }
    // Remember that it was us, for the uninstall
    write_string(MACHINE_KEY, TRUSTED_SIGNER_VALUE, &name)?;
    say(&format!("added the package signer {name} to the machine's Trusted People store"));
    Ok(())
}

fn untrust_signer(thumbprint_hex: &str) -> Outcome<()> {
    let thumbprint = unhex(thumbprint_hex).ok_or("the recorded thumbprint is malformed")?;
    let store = TrustStore::open(Access::Write)?;
    let found = store.find(&thumbprint);
    if found.is_null() {
        // Removed by someone else in the meantime: the goal is reached either way
        return Ok(());
    }
    // Frees the context as well, whether or not the deletion works
    unsafe { CertDeleteCertificateFromStore(found).context("cannot delete the certificate") }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02X}")).collect()
}

fn unhex(text: &str) -> Option<[u8; 20]> {
    let text = text.trim();
    if text.len() != 40 || !text.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 20];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

// ---------------------------------------------------------------------------
// registry (HKLM)
// ---------------------------------------------------------------------------

fn check(status: WIN32_ERROR, what: &str) -> Outcome<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("{what}: {}", windows::core::Error::from(status)))
    }
}

fn write_value(key: &str, name: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> Outcome<()> {
    let what = format!("cannot write HKLM\\{key}");
    unsafe {
        let mut handle = HKEY::default();
        let created = RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut handle,
            None,
        );
        check(created, &what)?;
        let written = RegSetValueExW(handle, &HSTRING::from(name), None, kind, Some(data));
        let _ = RegCloseKey(handle);
        check(written, &what)
    }
}

/// An empty `name` writes the key's default value.
fn write_string(key: &str, name: &str, value: &str) -> Outcome<()> {
    let data: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    write_value(key, name, REG_SZ, &data)
}

fn write_dword(key: &str, name: &str, value: u32) -> Outcome<()> {
    write_value(key, name, REG_DWORD, &value.to_le_bytes())
}

fn read_string(key: &str, name: &str) -> Option<String> {
    let (key, name) = (HSTRING::from(key), HSTRING::from(name));
    unsafe {
        let mut size = 0u32;
        let sized = RegGetValueW(HKEY_LOCAL_MACHINE, &key, &name, RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ, None, None, Some(&mut size));
        if sized != ERROR_SUCCESS {
            return None;
        }
        // The size is in bytes and includes the terminating NUL
        let mut buffer = vec![0u16; (size as usize).div_ceil(2).max(1)];
        let read = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            &name,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if read != ERROR_SUCCESS {
            return None;
        }
        let length = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..length]))
    }
}

/// Deletes a key together with its values. A key that still has subkeys is kept (and reported),
/// a key that does not exist is fine.
fn delete_key(key: &str) {
    let status = unsafe { RegDeleteKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(key), 0, None) };
    if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
        say(&format!("kept HKLM\\{key}: {}", windows::core::Error::from(status)));
    }
}

// ---------------------------------------------------------------------------
// reporting
// ---------------------------------------------------------------------------

static USER_LOG: AtomicBool = AtomicBool::new(false);

/// From now on, `say` also appends to the current user's `setup.log`.
fn log_to_user_file() {
    USER_LOG.store(true, Ordering::Relaxed);
}

/// Reports one line: to standard output (which ends up in the MSI log when the installer runs the
/// command) and, for the per-user commands, to `%APPDATA%\CMScriptCaller\setup.log`.
/// Reporting never fails the command.
fn say(text: &str) {
    println!("CMScriptCaller: {text}");
    if !USER_LOG.load(Ordering::Relaxed) {
        return;
    }
    let Some(dir) = Config::dir() else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let now = unsafe { GetLocalTime() };
    let stamp = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    );
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("setup.log")) {
        let _ = writeln!(file, "{stamp} {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_of_keeps_awkward_paths_intact() {
        let uri = uri_of(Path::new("D:\\a#b\\100% 한\\x y.msix")).unwrap();
        assert_eq!(uri.SchemeName().unwrap(), "file");
        // No part of the path was taken for a fragment or a query, and the non-ASCII character survived
        assert_eq!(uri.Fragment().unwrap(), "");
        assert_eq!(uri.Query().unwrap(), "");
        assert_eq!(uri.AbsoluteUri().unwrap(), "file:///D:/a%23b/100%25%20한/x%20y.msix");

        let uri = uri_of(Path::new("C:\\Program Files\\CMScriptCaller")).unwrap();
        assert_eq!(uri.AbsoluteUri().unwrap(), "file:///C:/Program%20Files/CMScriptCaller");
    }

    /// Read-only: lists whatever registration the current user has, changing nothing.
    #[test]
    fn own_packages_can_be_listed_for_the_current_user() {
        let found = in_mta(|| {
            let manager = PackageManager::new().context("package manager")?;
            let mut lines = Vec::new();
            for package in own_packages(&manager, Scope::CurrentUser)? {
                let location = package.EffectiveExternalPath().map(|path| path.to_string());
                lines.push(format!("{} external={location:?}", full_name_of(&package)?));
            }
            Ok(lines)
        })
        .unwrap();
        println!("registered for this user: {found:#?}");
        assert!(found.iter().all(|line| line.starts_with(PACKAGE_NAME)));
    }

    #[test]
    fn only_a_clash_with_the_registered_package_counts_as_conflict() {
        let failure = |codes: &[u32]| Failure {
            message: String::new(),
            codes: codes.iter().map(|code| HRESULT(*code as i32)).collect(),
        };
        // "already installed, reinstallation blocked" / "a higher version is already installed"
        assert!(failure(&[0x80073CF9, 0x80073CFB]).is_conflict());
        assert!(failure(&[0x80073D06]).is_conflict());
        // "the following apps need to be closed"
        assert!(failure(&[0x80073D02]).is_conflict());
        // not signed / signer not trusted: removing the old registration would not help
        assert!(!failure(&[0x800B0100]).is_conflict());
        assert!(!failure(&[0x80073CF3, 0x800B0109]).is_conflict());
        assert!(!Failure::plain("x".to_string()).is_conflict());

        // The real code may appear only in the explanation, next to a generic code
        let explained = |text: &str| Failure { message: text.to_string(), codes: vec![HRESULT(0x87EA0003u32 as i32)] };
        assert!(explained("registering the package: HRESULT(0x87EA0003) error 0x80073cfb: already installed").is_conflict());
        assert!(explained("registering the package: HRESULT(0x87EA0003) error 0x80073D06: higher version").is_conflict());
        assert!(!explained("registering the package: HRESULT(0x87EA0003) error 0x800B0100: must be signed").is_conflict());
    }

    #[test]
    fn module_path_finds_a_loaded_module_by_name() {
        let own = std::process::id();
        let kernel = module_path(own, "KERNEL32.DLL").unwrap();
        assert!(kernel.to_string_lossy().to_lowercase().ends_with("\\kernel32.dll"));
        assert_eq!(module_path(own, "no_such_module.dll"), None);
        // This test binary is not a surrogate, and no process id 0 can be inspected
        assert_eq!(module_path(0, DLL_FILE).filter(|_| false), None);
    }

    /// Ends real surrogate processes, so it runs only on request: set `CMSC_TEST_END_SURROGATES`
    /// to `all`, or to the path of a DLL whose surrogates are to be kept.
    #[test]
    fn end_surrogates_on_request() {
        let Ok(request) = std::env::var("CMSC_TEST_END_SURROGATES") else {
            return;
        };
        let keep = (request != "all").then(|| PathBuf::from(&request));
        println!("ended {} surrogate(s)", end_surrogates(keep.as_deref()));
    }

    #[test]
    fn wide_text_stops_at_the_terminator() {
        assert_eq!(wide_text(&[b'a' as u16, b'b' as u16, 0, b'c' as u16]), "ab");
        assert_eq!(wide_text(&[b'a' as u16]), "a");
    }

    #[test]
    fn tests_do_not_run_as_the_system_account() {
        assert!(!is_local_system());
    }

    #[test]
    fn same_path_ignores_case_and_trailing_separator() {
        assert!(same_path(Path::new("C:\\Program Files\\App\\"), Path::new("c:\\program files\\app")));
        assert!(!same_path(Path::new("C:\\Program Files\\App"), Path::new("C:\\Program Files\\App2")));
    }

    #[test]
    fn active_setup_version_grows_with_the_install_day() {
        let (major, minor, patch) = program_version();
        let at = |seconds: u64| active_setup_version(UNIX_EPOCH + Duration::from_secs(seconds));
        // Before the epoch (a wrong clock) the day part stays at 0 instead of wrapping
        assert_eq!(at(0), format!("{major},{minor},{patch},0"));
        assert_eq!(at(1_767_225_600), format!("{major},{minor},{patch},0"));
        assert_eq!(at(1_767_225_600 + 86_400 * 3 + 5), format!("{major},{minor},{patch},3"));
        // Far in the future the day part stops at the 16-bit limit
        assert_eq!(at(1_767_225_600 + 86_400 * 100_000), format!("{major},{minor},{patch},65535"));
    }

    #[test]
    fn thumbprint_survives_hex_round_trip() {
        let bytes: [u8; 20] = std::array::from_fn(|index| (index * 13) as u8);
        assert_eq!(unhex(&hex(&bytes)), Some(bytes));
        assert_eq!(hex(&bytes).len(), 40);
        assert_eq!(unhex("12"), None);
        assert_eq!(unhex(&"zz".repeat(20)), None);
    }

    #[test]
    fn wait_until_unlocked_sees_open_handles() {
        let file = std::env::temp_dir().join(format!("cmsc_lock_{}", std::process::id()));
        assert!(wait_until_unlocked(&file, Duration::ZERO)); // does not exist
        let handle = std::fs::File::create(&file).unwrap();
        assert!(!wait_until_unlocked(&file, Duration::from_millis(300)));
        drop(handle);
        assert!(wait_until_unlocked(&file, Duration::ZERO));
        let _ = std::fs::remove_file(&file);
    }

    fn arguments(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn options_are_read_from_the_arguments() {
        assert_eq!(Options::parse(&[]), Options::default());
        assert_eq!(
            Options::parse(&arguments(&["--script-folder", "D:\\My Scripts", "--examples", "1"])),
            Options { script_folder: Some(PathBuf::from("D:\\My Scripts")), examples: Some(true) }
        );
        // What the installer passes when the field is empty and the box is not checked
        assert_eq!(
            Options::parse(&arguments(&["--script-folder", "", "--examples", ""])),
            Options { script_folder: None, examples: Some(false) }
        );
        assert_eq!(Options::parse(&arguments(&["--examples", "0", "--unknown"])).examples, Some(false));
    }

    #[test]
    fn first_run_data_follows_the_options() {
        let root = std::env::temp_dir().join(format!("cmsc_data_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let install = root.join("install");
        std::fs::create_dir_all(install.join(EXAMPLES_FOLDER).join("sub")).unwrap();
        std::fs::write(install.join(EXAMPLES_FOLDER).join("sub").join("x.ps1"), b"x").unwrap();
        let read = |config: &Path| Config::parse(&std::fs::read(config).unwrap()).script_folder;

        // A chosen folder that already holds scripts: they stay, the examples are added
        let (config, chosen) = (root.join("a").join("config.json"), root.join("my scripts"));
        std::fs::create_dir_all(&chosen).unwrap();
        std::fs::write(chosen.join("own.ps1"), b"own").unwrap();
        let options = Options { script_folder: Some(chosen.clone()), examples: Some(true) };
        ensure_user_data_at(&config, &install, &options);
        assert_eq!(read(&config), chosen);
        assert_eq!(std::fs::read(chosen.join("own.ps1")).unwrap(), b"own");
        assert!(chosen.join(EXAMPLES_FOLDER).join("sub").join("x.ps1").is_file());

        // Examples turned off: the folder is created empty
        let (config, chosen) = (root.join("b").join("config.json"), root.join("empty"));
        let options = Options { script_folder: Some(chosen.clone()), examples: Some(false) };
        ensure_user_data_at(&config, &install, &options);
        assert_eq!(read(&config), chosen);
        assert_eq!(std::fs::read_dir(&chosen).unwrap().count(), 0);

        // An existing config: nothing happens, whatever the options say
        std::fs::write(&config, br#"{"scriptFolder":"D:\\Kept"}"#).unwrap();
        let options = Options { script_folder: Some(root.join("other")), examples: Some(true) };
        ensure_user_data_at(&config, &install, &options);
        assert_eq!(read(&config), PathBuf::from("D:\\Kept"));
        assert!(!root.join("other").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn read_string_expands_environment_variables() {
        // Stored as "%SystemDrive%\\Users"
        let profiles = read_string(PROFILE_LIST_KEY, "ProfilesDirectory").unwrap();
        assert!(!profiles.contains('%') && Path::new(&profiles).is_dir(), "{profiles}");
    }

    #[test]
    fn menu_groups_cover_all_users_and_each_profile() {
        let groups = menu_groups();
        let data = PathBuf::from(std::env::var_os("ProgramData").unwrap());
        assert!(groups.contains(&data.join(MENU_GROUP)));
        // The profile of whoever runs the tests is one of them
        let own = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        let own_group = own.join("AppData").join("Roaming").join(MENU_GROUP);
        assert!(groups.iter().any(|group| same_path(group, &own_group)), "{groups:?}");
    }

    #[test]
    fn other_programs_are_what_is_not_ours() {
        let group = std::env::temp_dir().join(format!("cmsc_group_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&group);
        assert!(other_programs_in(&group).is_empty(), "a missing group holds nothing");
        std::fs::create_dir_all(&group).unwrap();
        for name in ["cmscriptcaller settings.lnk", "Uninstall CMScriptCaller.lnk", "desktop.ini"] {
            std::fs::write(group.join(name), b"").unwrap();
        }
        assert!(other_programs_in(&group).is_empty());
        std::fs::write(group.join("Other Tool.lnk"), b"").unwrap();
        std::fs::create_dir_all(group.join("Suite")).unwrap();
        assert_eq!(other_programs_in(&group), ["Other Tool.lnk", "Suite"]);
        let _ = std::fs::remove_dir_all(&group);
    }

    #[test]
    fn copy_tree_copies_nested_folders() {
        let base = std::env::temp_dir().join(format!("cmsc_copy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("from").join("inner")).unwrap();
        std::fs::write(base.join("from").join("a.ps1"), b"a").unwrap();
        std::fs::write(base.join("from").join("inner").join("b.cmd"), b"b").unwrap();
        copy_tree(&base.join("from"), &base.join("to").join("examples")).unwrap();
        assert_eq!(std::fs::read(base.join("to").join("examples").join("a.ps1")).unwrap(), b"a");
        assert_eq!(std::fs::read(base.join("to").join("examples").join("inner").join("b.cmd")).unwrap(), b"b");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn unsigned_file_has_no_signer() {
        let file = std::env::temp_dir().join(format!("cmsc_unsigned_{}", std::process::id()));
        std::fs::write(&file, b"plain text").unwrap();
        assert!(Signer::of(&file).is_err());
        let _ = std::fs::remove_file(&file);
    }

    /// Reads the signer of a real signed file. Runs only when `CMSC_TEST_SIGNED_FILE` names one
    /// (a signed .msix, .exe or .dll), and expects `CMSC_TEST_SIGNED_THUMBPRINT` to match if given.
    #[test]
    fn signer_of_a_signed_file() {
        let Some(file) = std::env::var_os("CMSC_TEST_SIGNED_FILE") else {
            return;
        };
        let signer = Signer::of(Path::new(&file)).unwrap();
        assert!(signer.subject().contains('='), "{}", signer.subject());
        println!("subject: {}", signer.subject());
        let thumbprint = hex(&signer.thumbprint().unwrap());
        println!("signer {thumbprint} self_signed={}", signer.is_self_signed());
        if let Ok(expected) = std::env::var("CMSC_TEST_SIGNED_THUMBPRINT") {
            assert!(thumbprint.eq_ignore_ascii_case(expected.trim()));
        }
        let store = TrustStore::open(Access::Read).unwrap();
        println!("trusted on this machine: {}", store.contains(&signer.thumbprint().unwrap()));
    }
}
