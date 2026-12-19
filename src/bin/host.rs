//! The executable that the sparse package's `Application` element requires. It has two more jobs:
//! showing the popup menu of `folderMode: "popup"`, and running the setup commands.
//!
//! The shell extension (`cmscript_caller.dll`) runs inside a COM surrogate (`dllhost.exe`), which
//! exits a few seconds after Explorer releases its objects; a popup shown from in there would
//! vanish while still open. So the DLL only writes the request to a file and starts this exe, and
//! the popup is shown from here.
//!
//! Arguments:
//! - `<request file>`: show the popup for that request (written by the DLL)
//! - `--<command>`   : run a setup command (see `cmscript_caller::setup`)
//! - nothing         : exit without doing anything
#![windows_subsystem = "windows"]

use std::path::PathBuf;

fn main() {
    let Some(argument) = std::env::args_os().nth(1) else {
        return;
    };
    // A request file is always passed as an absolute path, so it never starts with "--"
    if let Some(command) = argument.to_str().filter(|text| text.starts_with("--")) {
        // An unknown command is an error rather than something to look up as a request file
        std::process::exit(cmscript_caller::setup::run(command).unwrap_or(2));
    }
    cmscript_caller::popup::run_host(&PathBuf::from(argument));
}
