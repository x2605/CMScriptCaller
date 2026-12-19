//! Exercises the whole COM path (class factory -> root command -> sub command enumeration)
//! without registering the package.
//!
//! `%APPDATA%` is pointed at a temporary folder first, so the test neither reads nor creates the
//! real user's config. No script is run (`Invoke` is never called).

use std::ffi::c_void;
use std::fs;

use cmscript_caller::config::{Config, Entry};
use cmscript_caller::{DllCanUnloadNow, DllGetClassObject, CLSID_BACKGROUND, CLSID_ITEMS};
use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, S_FALSE, S_OK};
use windows::Win32::System::Com::{CoTaskMemFree, IClassFactory};
use windows::Win32::UI::Shell::{IExplorerCommand, ECF_HASSUBCOMMANDS, ECF_ISSEPARATOR};

unsafe fn take(text: PWSTR) -> String {
    let value = text.to_string().unwrap();
    CoTaskMemFree(Some(text.0 as *const c_void));
    value
}

unsafe fn create_root(clsid: &GUID) -> IExplorerCommand {
    let mut raw = std::ptr::null_mut();
    DllGetClassObject(clsid, &IClassFactory::IID, &mut raw).ok().unwrap();
    let factory = IClassFactory::from_raw(raw);
    factory.CreateInstance(None).unwrap()
}

/// Titles and flags of every sub command of `root`, in order.
unsafe fn list(root: &IExplorerCommand) -> Vec<(String, u32)> {
    let commands = root.EnumSubCommands().unwrap();
    let mut listed = Vec::new();
    loop {
        let mut slot = [None];
        let mut fetched = 0u32;
        let hr = commands.Next(&mut slot, Some(&mut fetched));
        if fetched == 0 {
            assert_eq!(hr, S_FALSE);
            break;
        }
        assert_eq!(hr, S_OK);
        let command = slot[0].take().unwrap();
        listed.push((take(command.GetTitle(None).unwrap()), command.GetFlags().unwrap()));
    }

    // After Reset, asking for everything at once matches the number left exactly -> S_OK
    commands.Reset().unwrap();
    if !listed.is_empty() {
        let mut all = vec![None; listed.len()];
        let mut fetched = 0u32;
        assert_eq!(commands.Next(&mut all, Some(&mut fetched)), S_OK);
        assert_eq!(fetched as usize, listed.len());
    }
    listed
}

#[test]
fn com_surface_lists_scripts_from_config() {
    let appdata = std::env::temp_dir().join(format!("cmsc_smoke_{}", std::process::id()));
    let _ = fs::remove_dir_all(&appdata);
    // Nothing else in this test binary reads the environment, so changing it here is safe
    std::env::set_var("APPDATA", &appdata);

    let scripts = appdata.join("my scripts");
    fs::create_dir_all(scripts.join("tools")).unwrap();
    fs::write(scripts.join("top.ps1"), b"").unwrap();
    fs::write(scripts.join("tools").join("inner.cmd"), b"").unwrap();
    fs::write(scripts.join("notes.txt"), b"").unwrap();

    let write_config = |folder_mode: &str| {
        let json = serde_json::json!({
            "menuTitle": "Smoke test",
            "scriptFolder": scripts.to_string_lossy(),
            "folderMode": folder_mode,
        });
        let path = Config::path().unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, json.to_string()).unwrap();
    };

    let separator = ECF_ISSEPARATOR.0 as u32;
    let expectations: [(&str, Vec<(&str, u32)>); 2] = [
        ("flat", vec![("top.ps1", 0), ("", separator), ("tools\\inner.cmd", 0)]),
        ("popup", vec![("tools\\", 0), ("", separator), ("top.ps1", 0)]),
    ];

    unsafe {
        for (folder_mode, expected) in &expectations {
            write_config(folder_mode);
            // What the library itself reports for this config must agree with the COM surface
            let entries = Config::load().scan();
            assert_eq!(entries.len(), expected.len());
            assert_eq!(entries.iter().filter(|entry| **entry == Entry::Separator).count(), 1);

            for clsid in [&CLSID_ITEMS, &CLSID_BACKGROUND] {
                // A new root command each time: it caches the config for a moment
                let root = create_root(clsid);
                assert_eq!(take(root.GetTitle(None).unwrap()), "Smoke test");
                assert_eq!(root.GetFlags().unwrap(), ECF_HASSUBCOMMANDS.0 as u32);

                let listed = list(&root);
                let listed: Vec<(&str, u32)> = listed.iter().map(|(title, flags)| (title.as_str(), *flags)).collect();
                assert_eq!(&listed, expected, "folderMode {folder_mode}, class {clsid:?}");
            }
        }

        // Every object created above has been released, so the DLL must report it can unload
        assert_eq!(DllCanUnloadNow(), S_OK);
    }
    let _ = fs::remove_dir_all(&appdata);
}

#[test]
fn unknown_clsid_is_rejected() {
    unsafe {
        let mut raw = std::ptr::null_mut();
        let hr = DllGetClassObject(&GUID::from_u128(1), &IClassFactory::IID, &mut raw);
        assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
        assert!(raw.is_null());
    }
}
