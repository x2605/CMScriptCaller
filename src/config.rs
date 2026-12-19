//! Reads `%APPDATA%\CMScriptCaller\config.json` and scans the script folder.

use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// Maximum depth of subfolders that are listed (a folder directly inside the script folder is 1).
/// A limit against endless recursion through a junction / symlink that points back at itself.
pub const MAX_DEPTH: usize = 8;

const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;

/// One menu entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// A script file to run. `title` is the name shown in the menu; for a file in a subfolder it
    /// is the path relative to the script folder, like `folder\inner\file`.
    Script { path: PathBuf, title: String },
    /// A subfolder (only with [`FolderMode::Popup`]). Clicking it shows its content as a popup menu.
    /// `title` is `folder\`.
    Folder { path: PathBuf, title: String },
    /// The line between groups
    Separator,
}

/// How subfolders appear in the menu (the config's `folderMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FolderMode {
    /// Scripts of subfolders are spread into the same list as `folder\file`
    Flat,
    /// A subfolder is one entry; clicking it shows a nested popup menu at the cursor (default)
    Popup,
}

impl FolderMode {
    /// The value written in the config file.
    pub fn name(self) -> &'static str {
        match self {
            FolderMode::Flat => "flat",
            FolderMode::Popup => "popup",
        }
    }
}

/// Content of one folder (used to build the popup menu). Subfolders without any script are left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub path: PathBuf,
    pub folders: Vec<Node>,
    pub scripts: Vec<PathBuf>,
}

impl Node {
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.scripts.is_empty()
    }
}

impl Entry {
    /// The name shown in the menu. Empty for a separator.
    pub fn title(&self) -> &str {
        match self {
            Entry::Script { title, .. } | Entry::Folder { title, .. } => title,
            Entry::Separator => "",
        }
    }
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn sort_by_name(paths: &mut [PathBuf]) {
    paths.sort_by_cached_key(|path| {
        path.file_name()
            .map(|name| name.encode_wide().collect::<Vec<u16>>())
            .unwrap_or_default()
    });
}

/// Used only when `%APPDATA%` is not set, which does not happen in a normal user session.
const FALLBACK_SCRIPT_FOLDER: &str = "C:\\Scripts";
const DEFAULT_MENU_TITLE: &str = "Run script";
const DEFAULT_EXTENSIONS: [&str; 4] = ["bat", "cmd", "ps1", "exe"];
/// JSON has no comments, so the initial config file explains `folderMode` in a key of its own.
/// Nothing reads that key.
const FOLDER_MODE_NOTE_KEY: &str = "// folderMode";
const FOLDER_MODE_NOTE: &str =
    "popup: a subfolder opens as its own menu. flat: scripts of subfolders are listed in the same menu.";

#[derive(Clone, Debug)]
pub struct Config {
    pub script_folder: PathBuf,
    pub menu_title: String,
    /// Lowercase, without the leading '.'
    pub extensions: Vec<String>,
    pub folder_mode: FolderMode,
    /// When true, the popup's activity is appended to `%APPDATA%\CMScriptCaller\popup.log`
    pub debug_log: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            script_folder: Self::dir()
                .map(|dir| dir.join("scripts"))
                .unwrap_or_else(|| PathBuf::from(FALLBACK_SCRIPT_FOLDER)),
            menu_title: DEFAULT_MENU_TITLE.to_string(),
            extensions: DEFAULT_EXTENSIONS.iter().map(|s| s.to_string()).collect(),
            folder_mode: FolderMode::Popup,
            debug_log: false,
        }
    }
}

impl Config {
    /// The per-user folder holding the config file, the logs and (by default) the scripts:
    /// `%APPDATA%\CMScriptCaller`.
    pub fn dir() -> Option<PathBuf> {
        let appdata = std::env::var_os("APPDATA").filter(|value| !value.is_empty())?;
        Some(Path::new(&appdata).join("CMScriptCaller"))
    }

    pub fn path() -> Option<PathBuf> {
        Some(Self::dir()?.join("config.json"))
    }

    /// A missing file is created with the default values. A key that cannot be read or parsed
    /// keeps its default value. An existing file is never written to, so that a file the user is
    /// editing is not overwritten.
    ///
    /// A missing file means that this user opens the menu for the first time: someone else
    /// installed the program. So the first-run setup is done here, without asking anything;
    /// besides the file it also provides the example scripts.
    pub fn load() -> Self {
        match Self::path() {
            Some(path) => {
                if !path.exists() {
                    if let Some(install_dir) = crate::popup::module_dir() {
                        crate::setup::first_run(&install_dir);
                    }
                }
                Self::load_from(&path)
            }
            None => Self::default(),
        }
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read(path) {
            Ok(bytes) => Self::parse(&bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let config = Self::default();
                config.write_default(path);
                config
            }
            Err(_) => Self::default(),
        }
    }

    pub fn parse(bytes: &[u8]) -> Self {
        let mut config = Self::default();
        // Strip the UTF-8 BOM that Notepad and others prepend
        let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return config;
        };
        if let Some(s) = value.get("scriptFolder").and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                config.script_folder = PathBuf::from(s);
            }
        }
        if let Some(s) = value.get("menuTitle").and_then(|v| v.as_str()) {
            if !s.trim().is_empty() {
                config.menu_title = s.to_string();
            }
        }
        if let Some(list) = value.get("supportedExtensions").and_then(|v| v.as_array()) {
            config.extensions = list
                .iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(s) = value.get("folderMode").and_then(|v| v.as_str()) {
            // An unknown value keeps the default
            let name = s.trim();
            for mode in [FolderMode::Flat, FolderMode::Popup] {
                if name.eq_ignore_ascii_case(mode.name()) {
                    config.folder_mode = mode;
                }
            }
        }
        if let Some(flag) = value.get("debugLog").and_then(|v| v.as_bool()) {
            config.debug_log = flag;
        }
        config
    }

    /// Writes this config to `path` as the initial config file. Failures are ignored: the menu
    /// still works from the in-memory default values.
    pub(crate) fn write_default(&self, path: &Path) {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::write(path, self.default_text());
    }

    /// The text of the initial config file. Written line by line rather than through a JSON
    /// map, so that the keys keep this order and the note sits right below the key it explains.
    fn default_text(&self) -> String {
        let text = |value: &str| serde_json::Value::from(value).to_string();
        let extensions: Vec<String> = self.extensions.iter().map(|extension| text(extension)).collect();
        [
            "{".to_string(),
            format!("  \"menuTitle\": {},", text(&self.menu_title)),
            format!("  \"scriptFolder\": {},", text(&self.script_folder.to_string_lossy())),
            format!("  \"supportedExtensions\": [{}],", extensions.join(", ")),
            format!("  \"folderMode\": {},", text(self.folder_mode.name())),
            format!("  {}: {}", text(FOLDER_MODE_NOTE_KEY), text(FOLDER_MODE_NOTE)),
            "}".to_string(),
            String::new(),
        ]
        .join("\r\n")
    }

    /// The list of menu entries: [`Self::scan_flat`] or [`Self::scan_popup`], depending on `folder_mode`.
    pub fn scan(&self) -> Vec<Entry> {
        match self.folder_mode {
            FolderMode::Flat => self.scan_flat(),
            FolderMode::Popup => self.scan_popup(),
        }
    }

    /// Entries for popup mode: the subfolder entries -> a separator -> the files directly inside
    /// the script folder. The content of the folders is not part of this; it is read again with
    /// [`Self::tree`] when a folder entry is clicked.
    pub fn scan_popup(&self) -> Vec<Entry> {
        let root = self.tree(&self.script_folder, 0);
        let mut entries: Vec<Entry> = root
            .folders
            .into_iter()
            .map(|node| Entry::Folder { title: format!("{}\\", node.name), path: node.path })
            .collect();
        if !entries.is_empty() && !root.scripts.is_empty() {
            entries.push(Entry::Separator);
        }
        entries.extend(
            root.scripts
                .into_iter()
                .map(|path| Entry::Script { title: file_name_of(&path), path }),
        );
        entries
    }

    /// Reads the content of folder `dir` at depth `depth`, subfolders included (sorted by name).
    /// Subfolders without any script, excluded folders and folders beyond [`MAX_DEPTH`] are left out.
    pub fn tree(&self, dir: &Path, depth: usize) -> Node {
        let (mut folders, mut scripts) = self.list(dir);
        sort_by_name(&mut folders);
        sort_by_name(&mut scripts);
        let folders = if depth >= MAX_DEPTH {
            Vec::new()
        } else {
            folders
                .iter()
                .map(|folder| self.tree(folder, depth + 1))
                .filter(|node| !node.is_empty())
                .collect()
        };
        Node { name: file_name_of(dir), path: dir.to_path_buf(), folders, scripts }
    }

    /// Entries for flat mode. The Windows 11 context menu expands only one level of submenu, so
    /// the scripts of subfolders all go into one list, told apart by a `folder\` prefix.
    ///
    /// Order: the files directly inside the script folder -> one group per subfolder (folders by
    /// name; the files of a folder come before its inner folders). A separator goes between
    /// groups. Files are sorted by name.
    ///
    /// Excluded folders: those whose name starts with '.' or that have the hidden attribute
    /// (`.git` etc.), and those deeper than [`MAX_DEPTH`]. A folder without any file of a
    /// supported extension produces no group at all.
    pub fn scan_flat(&self) -> Vec<Entry> {
        let mut groups = Vec::new();
        self.collect_groups(&self.script_folder, 0, "", &mut groups);

        let mut entries = Vec::new();
        for group in groups {
            if !entries.is_empty() {
                entries.push(Entry::Separator);
            }
            entries.extend(group);
        }
        entries
    }

    /// Collects the scripts of folder `dir` at depth `depth` and of its subfolders, one group per
    /// folder. `prefix` is the relative path of `dir` plus `\` (empty for the script folder itself).
    fn collect_groups(&self, dir: &Path, depth: usize, prefix: &str, groups: &mut Vec<Vec<Entry>>) {
        let (mut folders, mut scripts) = self.list(dir);
        sort_by_name(&mut folders);
        sort_by_name(&mut scripts);

        if !scripts.is_empty() {
            groups.push(
                scripts
                    .into_iter()
                    .map(|path| Entry::Script { title: format!("{prefix}{}", file_name_of(&path)), path })
                    .collect(),
            );
        }
        if depth >= MAX_DEPTH {
            return;
        }
        for folder in folders {
            let child_prefix = format!("{prefix}{}\\", file_name_of(&folder));
            self.collect_groups(&folder, depth + 1, &child_prefix, groups);
        }
    }

    /// The (candidate subfolders, files of a supported extension) directly inside `dir`, unsorted.
    fn list(&self, dir: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let mut folders = Vec::new();
        let mut scripts = Vec::new();
        let Ok(entries) = fs::read_dir(dir) else {
            return (folders, scripts);
        };
        for path in entries.filter_map(|entry| entry.ok()).map(|entry| entry.path()) {
            // fs::metadata follows symlinks, so linked scripts and folders are included too
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                let dotted = file_name_of(&path).starts_with('.');
                let hidden = meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
                if !dotted && !hidden {
                    folders.push(path);
                }
            } else if meta.is_file() && self.is_supported(&path) {
                scripts.push(path);
            }
        }
        (folders, scripts)
    }

    fn is_supported(&self, path: &Path) -> bool {
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        let ext = ext.to_lowercase();
        self.extensions.iter().any(|supported| *supported == ext)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_all_keys() {
        let json = r#"{"menuTitle":"실행","scriptFolder":"D:\\S","supportedExtensions":[".PS1","bat"]}"#;
        let config = Config::parse(json.as_bytes());
        assert_eq!(config.menu_title, "실행");
        assert_eq!(config.script_folder, PathBuf::from("D:\\S"));
        assert_eq!(config.extensions, vec!["ps1", "bat"]);
    }

    #[test]
    fn parse_tolerates_bom_and_garbage() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(br#"{"menuTitle":"T"}"#);
        let config = Config::parse(&bytes);
        assert_eq!(config.menu_title, "T");
        assert_eq!(config.script_folder, Config::default().script_folder);

        let config = Config::parse(b"not json");
        assert_eq!(config.menu_title, DEFAULT_MENU_TITLE);
        assert_eq!(config.extensions.len(), 4);
    }

    #[test]
    fn default_script_folder_sits_next_to_the_config_file() {
        let config = Config::default();
        match Config::path() {
            Some(path) => assert_eq!(config.script_folder, path.with_file_name("scripts")),
            None => assert_eq!(config.script_folder, PathBuf::from(FALLBACK_SCRIPT_FOLDER)),
        }
    }

    fn titles(config: &Config) -> Vec<String> {
        config.scan().iter().map(|entry| entry.title().to_string()).collect()
    }

    #[test]
    fn scan_filters_and_sorts() {
        let dir = std::env::temp_dir().join(format!("cmsc_scan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub.ps1")).unwrap(); // a folder is not an entry even if it is named like a script
        for name in ["b.ps1", "a.BAT", "c.txt", "noext"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let config = Config { script_folder: dir.clone(), ..Config::default() };
        assert_eq!(titles(&config), vec!["a.BAT", "b.ps1"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_flattens_folders_with_prefix_and_separators() {
        let dir = std::env::temp_dir().join(format!("cmsc_flat_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zeta")).unwrap();
        fs::create_dir_all(dir.join("alpha").join("inner")).unwrap();
        fs::create_dir_all(dir.join("empty").join("still_empty")).unwrap();
        fs::create_dir_all(dir.join("only_text")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join("top.ps1"), b"").unwrap();
        fs::write(dir.join("zeta").join("z2.bat"), b"").unwrap();
        fs::write(dir.join("zeta").join("z1.bat"), b"").unwrap();
        fs::write(dir.join("alpha").join("a.ps1"), b"").unwrap();
        fs::write(dir.join("alpha").join("inner").join("deep.cmd"), b"").unwrap();
        fs::write(dir.join("only_text").join("readme.txt"), b"").unwrap();
        fs::write(dir.join(".git").join("hook.ps1"), b"").unwrap();

        let config = Config { script_folder: dir.clone(), folder_mode: FolderMode::Flat, ..Config::default() };
        // an empty title = a separator
        assert_eq!(
            titles(&config),
            vec!["top.ps1", "", "alpha\\a.ps1", "", "alpha\\inner\\deep.cmd", "", "zeta\\z1.bat", "zeta\\z2.bat"]
        );
        assert_eq!(
            config.scan()[4],
            Entry::Script {
                path: dir.join("alpha").join("inner").join("deep.cmd"),
                title: "alpha\\inner\\deep.cmd".to_string(),
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_has_no_leading_separator_without_top_level_scripts() {
        let dir = std::env::temp_dir().join(format!("cmsc_lead_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // The middle folder (mid) holds no script of its own -> it must not produce a group, and
        // separators must not pile up
        fs::create_dir_all(dir.join("mid").join("leaf")).unwrap();
        fs::create_dir_all(dir.join("other")).unwrap();
        fs::write(dir.join("mid").join("leaf").join("x.ps1"), b"").unwrap();
        fs::write(dir.join("other").join("y.ps1"), b"").unwrap();
        let config = Config { script_folder: dir.clone(), folder_mode: FolderMode::Flat, ..Config::default() };
        assert_eq!(titles(&config), vec!["mid\\leaf\\x.ps1", "", "other\\y.ps1"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_stops_at_max_depth() {
        let dir = std::env::temp_dir().join(format!("cmsc_depth_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut deepest = dir.clone();
        for level in 0..=MAX_DEPTH {
            deepest = deepest.join(format!("d{level}"));
        }
        // The only script sits in a folder at depth MAX_DEPTH + 1 -> it must not be listed
        fs::create_dir_all(&deepest).unwrap();
        fs::write(deepest.join("x.ps1"), b"").unwrap();
        let config = Config { script_folder: dir.clone(), folder_mode: FolderMode::Flat, ..Config::default() };
        assert!(config.scan().is_empty());

        // A file one level up (depth MAX_DEPTH) is included
        fs::write(deepest.parent().unwrap().join("y.ps1"), b"").unwrap();
        let found = titles(&config);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("\\y.ps1") && found[0].starts_with("d0\\d1\\"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_reads_folder_mode_and_debug_log() {
        let config = Config::parse(br#"{"folderMode":"Popup","debugLog":true}"#);
        assert_eq!(config.folder_mode, FolderMode::Popup);
        assert!(config.debug_log);

        let config = Config::parse(br#"{"folderMode":" FLAT "}"#);
        assert_eq!(config.folder_mode, FolderMode::Flat);

        // An unknown value and a missing key both give the default
        let config = Config::parse(br#"{"folderMode":"something"}"#);
        assert_eq!(config.folder_mode, FolderMode::Popup);
        assert!(!config.debug_log);
        assert_eq!(Config::parse(b"{}").folder_mode, FolderMode::Popup);
    }

    #[test]
    fn default_text_is_json_that_reads_back_the_same() {
        let config = Config {
            script_folder: PathBuf::from("C:\\Users\\\"한글\" 폴더\\scripts"),
            menu_title: "Run \"it\"".to_string(),
            ..Config::default()
        };
        let text = config.default_text();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["folderMode"], "popup");
        assert!(value[FOLDER_MODE_NOTE_KEY].as_str().unwrap().contains("flat"));
        // The note directly follows the key it explains
        let lines: Vec<&str> = text.lines().collect();
        let at = lines.iter().position(|line| line.contains("\"folderMode\"")).unwrap();
        assert!(lines[at + 1].contains(FOLDER_MODE_NOTE_KEY));

        let read = Config::parse(text.as_bytes());
        assert_eq!(read.script_folder, config.script_folder);
        assert_eq!(read.menu_title, config.menu_title);
        assert_eq!(read.extensions, config.extensions);
        assert_eq!(read.folder_mode, FolderMode::Popup);
    }

    #[test]
    fn popup_mode_lists_folders_then_scripts_and_builds_tree() {
        let dir = std::env::temp_dir().join(format!("cmsc_popup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("alpha").join("inner")).unwrap();
        fs::create_dir_all(dir.join("alpha").join("hollow")).unwrap();
        fs::create_dir_all(dir.join("empty")).unwrap();
        fs::write(dir.join("top.ps1"), b"").unwrap();
        fs::write(dir.join("alpha").join("a.ps1"), b"").unwrap();
        fs::write(dir.join("alpha").join("inner").join("deep.cmd"), b"").unwrap();

        let config = Config { script_folder: dir.clone(), folder_mode: FolderMode::Popup, ..Config::default() };
        assert_eq!(
            config.scan(),
            vec![
                Entry::Folder { path: dir.join("alpha"), title: "alpha\\".to_string() },
                Entry::Separator,
                Entry::Script { path: dir.join("top.ps1"), title: "top.ps1".to_string() },
            ]
        );

        let alpha = config.tree(&dir.join("alpha"), 1);
        assert_eq!(alpha.name, "alpha");
        assert_eq!(alpha.scripts, vec![dir.join("alpha").join("a.ps1")]);
        // The empty folder (hollow) is left out and only inner remains
        assert_eq!(alpha.folders.len(), 1);
        assert_eq!(alpha.folders[0].name, "inner");
        assert_eq!(alpha.folders[0].scripts, vec![dir.join("alpha").join("inner").join("deep.cmd")]);
        let _ = fs::remove_dir_all(&dir);
    }
}
