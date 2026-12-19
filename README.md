# CMScriptCaller

Run your own scripts from the Windows 11 right-click menu.

CMScriptCaller adds one entry, **Run script**, to the Explorer context menu. Its submenu lists
the scripts in a folder of your choice. Pick one, and it runs with the files you had selected as
its arguments.

- Shows up in the Windows 11 context menu itself, not under "Show more options".
- The list is read from the folder every time the menu opens. Drop a script into the folder and
  it is there; no restart, no registration.
- Works on selected files and folders, and on the empty background of a folder.
- Subfolders of the script folder are supported, either inline or as a nested popup menu.

Requires Windows 11 (64-bit).

## Install

Download `CMScriptCaller-<version>-x64.msi` from the
[Releases](https://github.com/x2605/CMScriptCaller/releases) page and run it. Windows asks for
administrator approval once.

The installer asks three things:

- **Where to install.** `C:\Program Files\CMScriptCaller` unless you change it.
- **Your script folder.** If you already keep your scripts somewhere, enter that folder. Left
  empty, you get a new folder, `%APPDATA%\CMScriptCaller\scripts`. If you have used
  CMScriptCaller before, your existing settings are kept and this cannot be changed here.
- **Whether to add the example scripts.** They go into an `examples` folder inside the script
  folder.

What the installer does:

- Puts the program into the chosen folder, for all users of the computer.
- Adds the publisher's certificate to the computer's **Trusted People** certificate store.
  Windows only accepts a context menu extension of this kind from a signer it trusts. A
  certificate in that store is trusted for what it signed itself and cannot vouch for anything
  else. The uninstaller removes it again.
- Registers the menu entry for you right away, and for every other user of the computer the next
  time they sign in.
- Creates your configuration file and your script folder. Every other user gets theirs, with
  the default script folder, the first time they open the menu.
- Adds a Start menu group **x2605** with two shortcuts: **CMScriptCaller Settings** and
  **Uninstall CMScriptCaller**.

Then right-click any file or folder and look for **Run script**. If the entry does not appear,
restart Explorer or sign out and in once.

For an unattended installation, the same choices are properties:

```
msiexec /i CMScriptCaller-<version>-x64.msi /qn INSTALLFOLDER="D:\Tools\CMScriptCaller" SCRIPTFOLDER="D:\Scripts" EXAMPLES=0
```

## What a script receives

| You right-click on | Arguments | Working directory |
|---|---|---|
| one or more selected files / folders | the full path of every selected item | the folder containing the first selected item |
| the empty background of a folder | none | that folder |

How a script is started depends on its extension:

| Extension | Started as |
|---|---|
| `.ps1` | `powershell.exe -ExecutionPolicy Bypass -Command "& 'script.ps1' 'arg1' 'arg2' ..."` (Windows PowerShell) |
| `.bat`, `.cmd` | the batch file with the paths as `%1 %2 ...`, quoted where needed |
| `.exe` | the program with the paths as its command line arguments |
| anything else you allow | opened with the program associated with that extension |

Scripts run with your own user rights, exactly as if you had started them yourself. Only keep
scripts in the folder that you trust.

## Writing your own scripts

A PowerShell script gets the paths in `$args`:

```powershell
foreach ($path in $args) {
    Write-Host "Got: $path"
}
Read-Host 'Press Enter to close'
```

A batch file gets them as `%1`, `%2` and so on:

```bat
@echo off
:next
if "%~1"=="" goto done
echo Got: "%~1"
shift
goto next
:done
pause
```

Things worth knowing:

- The console window closes as soon as the script ends. Pause at the end if there is output to read.
- With no arguments, the script was started from a folder background. Most scripts then work on
  the whole working directory.
- In PowerShell, use `-LiteralPath` for the paths you receive. With `-Path`, characters such as
  `[` and `]` in a file name are read as wildcards.
- Windows PowerShell reads a script without a byte order mark as ANSI. Keep scripts ASCII-only,
  or save them as "UTF-8 with BOM".

The installer puts these examples into `examples` inside your script folder. They are ordinary
scripts: edit them, move them, or delete the folder.

| Script | What it shows / does |
|---|---|
| `show_arguments.ps1`, `show_arguments.cmd` | Prints the working directory and every argument. Start here. |
| `open_cmd_here.cmd` | Opens a command prompt in the folder. |
| `rename\add_prefix.ps1`, `rename\add_suffix.ps1` | Asks for a text and adds it to the names. |
| `rename\trim_name_left.ps1`, `rename\trim_name_right.ps1` | Asks for a number and cuts that many characters off the names. |
| `files\sha256.ps1`, `files\md5.ps1` | Prints the SHA-256 / MD5 hash of the selected files. |
| `files\folder_tree.ps1` | Writes the folder structure to `FOLDER_TREE.txt`, honoring `.gitignore`. |
| `files\collect_files.ps1` | Copies files from a folder tree into one flat folder, honoring `.gitignore`. |

## Configuration

Open **CMScriptCaller Settings** from the Start menu. It opens your configuration file,
`%APPDATA%\CMScriptCaller\config.json`:

```json
{
  "menuTitle": "Run script",
  "scriptFolder": "C:\\Users\\you\\AppData\\Roaming\\CMScriptCaller\\scripts",
  "supportedExtensions": ["bat", "cmd", "ps1", "exe"],
  "folderMode": "popup",
  "// folderMode": "popup: a subfolder opens as its own menu. flat: scripts of subfolders are listed in the same menu."
}
```

| Key | Meaning |
|---|---|
| `menuTitle` | The text of the context menu entry. |
| `scriptFolder` | The folder whose scripts are listed. Backslashes are written twice in JSON. |
| `supportedExtensions` | Which files of that folder count as scripts. |
| `folderMode` | How subfolders are shown: `"flat"` or `"popup"`, see below. |
| `debugLog` | `true` writes a log of the popup menu to `%APPDATA%\CMScriptCaller\popup.log`. |

A change takes effect the next time the menu opens. A key that is missing or malformed falls
back to its default. JSON has no comments; the `// folderMode` line is a note, and keys that are
not in the table are ignored. The settings are per user: every user of the computer has their own file
and their own script folder.

### Subfolders

The Windows 11 context menu can only open one level of submenu, so there are two ways to show
subfolders of the script folder:

- **`"popup"`** (default): each subfolder is a single entry. Clicking it opens a classic popup
  menu at the mouse pointer, in which folders nest to any depth. It can be driven by keyboard:
  arrow keys, Enter, Esc, and the first letter of an entry.
- **`"flat"`**: scripts in subfolders are listed in the same menu, named `folder\script.ps1`,
  with a separator line between folders.

In both modes, folders whose name starts with a dot and hidden folders are skipped (so a `.git`
folder does no harm), folders without any script are not shown, and nesting stops at 8 levels.
When there is no script at all, the **Run script** entry is hidden.

## Uninstall

Use **Uninstall CMScriptCaller** in the Start menu, or *Settings > Apps > Installed apps*. This
removes the program, the menu entry for all users and the certificate.

Your configuration and scripts in `%APPDATA%\CMScriptCaller` are kept. The uninstaller opens
that folder when it is done; delete it yourself if you no longer want it. (A script folder that
you chose elsewhere is not touched either.)

## Troubleshooting

- **The menu entry is missing.** Open **CMScriptCaller Settings** once: besides opening the
  configuration, it registers the menu entry again if it is missing for your account. Then
  restart Explorer. Also check that `scriptFolder` exists and contains a script: the entry is
  hidden when there is nothing to list.
- **A script does nothing.** Put `Read-Host` (or `pause` in a batch file) at its end to keep the
  window open and read the error.
- **Logs.** Registration is logged to `%APPDATA%\CMScriptCaller\setup.log`. For a failing
  installation, run `msiexec /i CMScriptCaller-<version>-x64.msi /l*v install.log` and look for
  the lines starting with `CMScriptCaller:`.

## Building from source

You need the [Rust toolchain](https://rustup.rs/) (MSVC), the Windows SDK and the
[WiX toolset](https://wixtoolset.org/) (`dotnet tool install --global wix`).

```powershell
cargo test                       # unit tests and a COM smoke test
.\build.ps1                      # builds everything into .\dist, including the installer
.\scripts\dev-register.ps1       # registers the build for your account (needs Developer Mode)
.\scripts\dev-register.ps1 -Remove
```

`dev-register.ps1` registers the build straight from its manifest, which Windows allows without
a signature when Developer Mode is on. It is the way to try your own changes.

### How it works

- `cmscript_caller.dll` implements `IExplorerCommand`. Explorer loads it into a COM surrogate
  process (`dllhost.exe`) and asks it for the submenu each time the menu opens.
- Windows 11 only shows such an extension in the new context menu when it belongs to a package
  with an identity. CMScriptCaller uses a *sparse package*: a small `.msix` that holds only the
  manifest, while the binaries stay in the install folder.
- `cmscript_caller_host.exe` shows the popup menu of `"popup"` mode (the surrogate process is
  too short-lived for that) and carries the setup commands that the installer runs.

See [CONTRIBUTING.md](CONTRIBUTING.md) for the branch layout.

## License

[MIT](LICENSE)
