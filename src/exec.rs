//! Runs the chosen script with its arguments.
//! A ps1 runs as `powershell.exe -Command "& 'script' 'arg'..."`; everything else (bat, cmd, exe
//! and so on) goes to the shell's "open" verb together with an argument string.

use std::path::{Path, PathBuf};

use windows::core::{w, Result, HSTRING, PCWSTR};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

/// The file and the argument string to hand to `ShellExecuteExW`.
#[derive(Debug, PartialEq, Eq)]
pub struct Launch {
    pub file: String,
    pub params: String,
}

pub fn plan(script: &Path, args: &[PathBuf]) -> Launch {
    let ext = script
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_lowercase())
        .unwrap_or_default();
    let script_text = script.to_string_lossy();

    match ext.as_str() {
        "ps1" => {
            let mut command = format!("& {}", ps_single_quote(&script_text));
            for arg in args {
                command.push(' ');
                command.push_str(&ps_single_quote(&arg.to_string_lossy()));
            }
            Launch {
                file: "powershell.exe".to_string(),
                // A file path cannot contain '"', so the outer double quotes are never closed early
                params: format!("-ExecutionPolicy Bypass -Command \"{command}\""),
            }
        }
        "bat" | "cmd" => Launch {
            file: script_text.into_owned(),
            params: join_args(args, quote_for_cmd),
        },
        _ => Launch {
            file: script_text.into_owned(),
            params: join_args(args, quote_for_exe),
        },
    }
}

pub fn execute(script: &Path, working_dir: Option<&Path>, args: &[PathBuf]) -> Result<()> {
    let launch = plan(script, args);
    let file = HSTRING::from(launch.file.as_str());
    let params = HSTRING::from(launch.params.as_str());
    // Passing a path that is gone or is not a folder makes the launch itself fail, so leave it out then
    let directory = working_dir.filter(|dir| dir.is_dir()).map(|dir| HSTRING::from(dir.as_os_str()));

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // The calling thread (COM surrogate) may go away soon, so return only after the launch is fully under way
        fMask: SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if launch.params.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) },
        lpDirectory: directory.as_ref().map_or(PCWSTR::null(), |dir| PCWSTR(dir.as_ptr())),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // On failure (missing file, no associated program etc.) the shell shows the error dialog itself
    unsafe { ShellExecuteExW(&mut info) }
}

fn join_args(args: &[PathBuf], quote: fn(&str) -> String) -> String {
    args.iter()
        .map(|arg| quote(&arg.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A PowerShell single-quoted string. A single quote inside is escaped by doubling it.
/// PowerShell also treats the Unicode curly single quotes (U+2018 to U+201B) as quotes, so they
/// get the same treatment.
fn ps_single_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if matches!(ch, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(ch);
        }
        out.push(ch);
    }
    out.push('\'');
    out
}

/// For batch files. Wraps the text in double quotes when it has a character that cmd reads as a
/// delimiter or an operator. (A plain path is passed without quotes, so that `%1` holds the bare path.)
fn quote_for_cmd(text: &str) -> String {
    const SPECIAL: &str = " \t&()[]{}^=;!'+,`~<>|";
    if text.is_empty() || text.chars().any(|ch| SPECIAL.contains(ch)) {
        format!("\"{text}\"")
    } else {
        text.to_string()
    }
}

/// For an exe (the argv rules of the C runtime). When quoting, trailing backslashes must be
/// doubled, or they would escape the closing quote.
fn quote_for_exe(text: &str) -> String {
    if !text.is_empty() && !text.chars().any(|ch| ch == ' ' || ch == '\t') {
        return text.to_string();
    }
    let trailing = text.chars().rev().take_while(|ch| *ch == '\\').count();
    format!("\"{}{}\"", text, "\\".repeat(trailing))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn ps1_command_format() {
        let launch = plan(Path::new("D:\\S\\a b.ps1"), &paths(&["C:\\x y\\f.txt", "C:\\z"]));
        assert_eq!(launch.file, "powershell.exe");
        assert_eq!(
            launch.params,
            "-ExecutionPolicy Bypass -Command \"& 'D:\\S\\a b.ps1' 'C:\\x y\\f.txt' 'C:\\z'\""
        );
    }

    #[test]
    fn ps1_escapes_quotes() {
        let launch = plan(Path::new("D:\\S\\a.ps1"), &paths(&["C:\\it's", "C:\\a\u{2019}b"]));
        assert!(launch.params.contains("'C:\\it''s'"));
        assert!(launch.params.contains("'C:\\a\u{2019}\u{2019}b'"));
    }

    #[test]
    fn ps1_without_args() {
        let launch = plan(Path::new("D:\\S\\a.PS1"), &[]);
        assert_eq!(launch.params, "-ExecutionPolicy Bypass -Command \"& 'D:\\S\\a.PS1'\"");
    }

    #[test]
    fn batch_quotes_only_when_needed() {
        let launch = plan(Path::new("D:\\S\\a.bat"), &paths(&["C:\\plain.txt", "C:\\a b.txt", "C:\\a&b.txt"]));
        assert_eq!(launch.file, "D:\\S\\a.bat");
        assert_eq!(launch.params, "C:\\plain.txt \"C:\\a b.txt\" \"C:\\a&b.txt\"");
    }

    #[test]
    fn exe_doubles_trailing_backslash_inside_quotes() {
        let launch = plan(Path::new("D:\\S\\a.exe"), &paths(&["C:\\a b\\", "C:\\plain\\"]));
        assert_eq!(launch.params, "\"C:\\a b\\\\\" C:\\plain\\");
    }
}
