//! Windows shell shortcuts (`.lnk`) carrying `PKEY_AppUserModel_ID` and
//! `PKEY_AppUserModel_ToastActivatorCLSID` via COM `IShellLinkW`.

use std::path::{Path, PathBuf};

use windows::Win32::Storage::EnhancedStorage::{
    PKEY_AppUserModel_ID, PKEY_AppUserModel_ToastActivatorCLSID,
};
use windows::Win32::System::Com::StructuredStorage::{
    InitPropVariantFromCLSID, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
    PropVariantClear,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, IPersistFile, STGM_READ, STGM_READWRITE,
};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SHStrDupW, ShellLink};
use windows::core::{HSTRING, Interface as _, PCWSTR};

#[allow(unsafe_code)]
fn com() {
    // SAFETY: initializes COM on the current thread; if already initialized in another apartment
    // model the error is ignored because shell links work in both models.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }
        .ok()
        .ok();
}

#[allow(unsafe_code)]
fn set_toast_activator(store: &IPropertyStore, clsid: &str) -> windows::core::Result<()> {
    // SAFETY: `clsid` converts to a NUL-terminated `HSTRING`; `InitPropVariantFromCLSID` allocates
    // a `VT_CLSID` variant cleared immediately via `PropVariantClear`.
    unsafe {
        let guid = CLSIDFromString(&HSTRING::from(clsid))?;
        let mut activator = InitPropVariantFromCLSID(std::ptr::from_ref(&guid))?;
        let set = store.SetValue(&PKEY_AppUserModel_ToastActivatorCLSID, &activator);
        PropVariantClear(&raw mut activator).ok();
        set
    }
}

/// Creates a `.lnk` shortcut at `path` targeting `target` in `workdir` with `app_id` and optional
/// `toast_clsid`.
#[allow(unsafe_code)]
pub fn create(
    path: &Path,
    target: &Path,
    app_id: &str,
    toast_clsid: Option<&str>,
    description: &str,
    workdir: &Path,
) -> Result<(), String> {
    com();
    let err = |what: &'static str| {
        move |e: windows::core::Error| format!("shortcut {}: {what}: {e}", path.display())
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // SAFETY: COM calls on an `IShellLinkW` instance created by this function; all `HSTRING`s
    // outlive their calls and every allocated `PROPVARIANT` is freed via `PropVariantClear`.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        link.SetPath(&HSTRING::from(target.as_os_str()))
            .map_err(err("target"))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str()))
            .map_err(err("working folder"))?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0)
            .map_err(err("icon"))?;
        link.SetDescription(&HSTRING::from(description))
            .map_err(err("description"))?;
        let store: IPropertyStore = link.cast().map_err(err("properties"))?;
        let id = SHStrDupW(&HSTRING::from(app_id)).map_err(err("app id"))?;
        let string = PROPVARIANT_0_0 {
            vt: VT_LPWSTR,
            Anonymous: PROPVARIANT_0_0_0 { pwszVal: id },
            ..Default::default()
        };
        let mut value = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(string),
            },
        };
        let set = store.SetValue(&PKEY_AppUserModel_ID, &value);
        PropVariantClear(&raw mut value).ok();
        set.map_err(err("app id"))?;
        if let Some(clsid) = toast_clsid {
            set_toast_activator(&store, clsid).map_err(err("toast activator"))?;
        }
        store.Commit().map_err(err("app id"))?;
        let file: IPersistFile = link.cast().map_err(err("file"))?;
        file.Save(&HSTRING::from(path.as_os_str()), true)
            .map_err(err("save"))?;
    }
    Ok(())
}

/// Stamps `PKEY_AppUserModel_ToastActivatorCLSID` in place on an existing `.lnk` shortcut.
#[allow(unsafe_code)]
pub fn stamp_toast_clsid(path: &Path, toast_clsid: &str) -> Result<(), String> {
    com();
    let err = |what: &'static str| {
        move |e: windows::core::Error| format!("shortcut {}: {what}: {e}", path.display())
    };
    // SAFETY: COM calls on an `IShellLinkW` instance created here; `Save(NULL, true)` saves back
    // to the loaded path in place.
    unsafe {
        let link: IShellLinkW =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        let file: IPersistFile = link.cast().map_err(err("file"))?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READWRITE)
            .map_err(err("load"))?;
        let store: IPropertyStore = link.cast().map_err(err("properties"))?;
        set_toast_activator(&store, toast_clsid).map_err(err("toast activator"))?;
        store.Commit().map_err(err("toast activator"))?;
        file.Save(PCWSTR::null(), true).map_err(err("save"))?;
    }
    Ok(())
}

/// Reads the executable target path stored in a `.lnk` shortcut.
#[allow(unsafe_code)]
pub fn target_of(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    com();
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `buf` outlives `GetPath`.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}
