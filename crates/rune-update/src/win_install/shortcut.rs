//! Windows shell shortcuts (`.lnk`) carrying `PKEY_AppUserModel_ID` and
//! `PKEY_AppUserModel_ToastActivatorCLSID` via COM `IShellLinkW`.

use core::ffi::c_void;
use core::marker::PhantomData;
use core::mem::{offset_of, size_of};
use core::ptr;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use rune_core::com::{
    ComInterface, ComPtr, ComResult, Guid, HResult, IUnknownVtbl, PropVariant, co_create,
};
use rune_win32::Win32::Foundation::PROPERTYKEY;
use rune_win32::Win32::System::Com::StructuredStorage::PROPVARIANT;
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSIDFromString, COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    STGM_READ, STGM_READWRITE,
};
use rune_win32::core::{BOOL, GUID, PCWSTR, PWSTR};

const CLSID_SHELL_LINK: Guid = Guid::from_u128(0x00021401_0000_0000_c000_000000000046);
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
const PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 26,
};

#[repr(C)]
#[allow(non_snake_case)]
struct IShellLinkWVtbl {
    base: IUnknownVtbl,
    GetPath: unsafe extern "system" fn(*mut c_void, PWSTR, i32, *mut c_void, u32) -> HResult,
    _get_id_list: usize,
    _set_id_list: usize,
    _get_description: usize,
    SetDescription: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    _get_working_directory: usize,
    SetWorkingDirectory: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    GetArguments: unsafe extern "system" fn(*mut c_void, PWSTR, i32) -> HResult,
    SetArguments: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    _get_hotkey: usize,
    _set_hotkey: usize,
    _get_show_cmd: usize,
    _set_show_cmd: usize,
    _get_icon_location: usize,
    SetIconLocation: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HResult,
    _set_relative_path: usize,
    _resolve: usize,
    SetPath: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
}

struct IShellLinkW;

#[allow(unsafe_code)]
// SAFETY: `IShellLinkWVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IShellLinkW` in `windows v0.62.2`.
unsafe impl ComInterface for IShellLinkW {
    type Vtbl = IShellLinkWVtbl;
    const IID: Guid = Guid::from_u128(0x000214f9_0000_0000_c000_000000000046);
}

#[repr(C)]
struct IPersistVtbl {
    base: IUnknownVtbl,
    _get_class_id: usize,
}

#[repr(C)]
#[allow(non_snake_case)]
struct IPersistFileVtbl {
    base: IPersistVtbl,
    _is_dirty: usize,
    Load: unsafe extern "system" fn(*mut c_void, PCWSTR, u32) -> HResult,
    Save: unsafe extern "system" fn(*mut c_void, PCWSTR, BOOL) -> HResult,
    _save_completed: usize,
    _get_cur_file: usize,
}

struct IPersistFile;

#[allow(unsafe_code)]
// SAFETY: `IPersistFileVtbl` embeds `IPersistVtbl`/`IUnknownVtbl` at offset 0 and matches `IPersistFile` in `windows v0.62.2`.
unsafe impl ComInterface for IPersistFile {
    type Vtbl = IPersistFileVtbl;
    const IID: Guid = Guid::from_u128(0x0000010b_0000_0000_c000_000000000046);
}

#[repr(C)]
#[allow(non_snake_case)]
struct IPropertyStoreVtbl {
    base: IUnknownVtbl,
    _get_count: usize,
    _get_at: usize,
    GetValue:
        unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *mut PROPVARIANT) -> HResult,
    SetValue:
        unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *const PROPVARIANT) -> HResult,
    Commit: unsafe extern "system" fn(*mut c_void) -> HResult,
}

struct IPropertyStore;

#[allow(unsafe_code)]
// SAFETY: `IPropertyStoreVtbl` embeds `IUnknownVtbl` at offset 0 and matches `IPropertyStore` in `windows v0.62.2`.
unsafe impl ComInterface for IPropertyStore {
    type Vtbl = IPropertyStoreVtbl;
    const IID: Guid = Guid::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
}

const _: () = {
    const PTR: usize = size_of::<usize>();
    assert!(size_of::<IShellLinkWVtbl>() == 21 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, GetPath) == 3 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, SetDescription) == 7 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, SetWorkingDirectory) == 9 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, GetArguments) == 10 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, SetArguments) == 11 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, SetIconLocation) == 17 * PTR);
    assert!(offset_of!(IShellLinkWVtbl, SetPath) == 20 * PTR);
    assert!(size_of::<IPersistVtbl>() == 4 * PTR);
    assert!(size_of::<IPersistFileVtbl>() == 9 * PTR);
    assert!(offset_of!(IPersistFileVtbl, Load) == 5 * PTR);
    assert!(offset_of!(IPersistFileVtbl, Save) == 6 * PTR);
    assert!(size_of::<IPropertyStoreVtbl>() == 8 * PTR);
    assert!(offset_of!(IPropertyStoreVtbl, GetValue) == 5 * PTR);
    assert!(offset_of!(IPropertyStoreVtbl, SetValue) == 6 * PTR);
    assert!(offset_of!(IPropertyStoreVtbl, Commit) == 7 * PTR);
};

fn wide_nul(s: &OsStr) -> ComResult<Vec<u16>> {
    let mut wide = Vec::with_capacity(s.len() + 1);
    for unit in s.encode_wide() {
        if unit == 0 {
            return Err(HResult::E_INVALIDARG);
        }
        wide.push(unit);
    }
    wide.push(0);
    Ok(wide)
}

struct CoGuard {
    needs_uninit: bool,
    _not_send_sync: PhantomData<*const ()>,
}

impl CoGuard {
    #[allow(unsafe_code)]
    fn init() -> ComResult<Self> {
        // SAFETY: initializes COM on the current thread; `RPC_E_CHANGED_MODE` means another
        // apartment model is already active (shell links still work and we must not call
        // `CoUninitialize` on drop).
        match HResult(unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) }) {
            HResult::S_OK | HResult::S_FALSE => Ok(Self {
                needs_uninit: true,
                _not_send_sync: PhantomData,
            }),
            HResult::RPC_E_CHANGED_MODE => Ok(Self {
                needs_uninit: false,
                _not_send_sync: PhantomData,
            }),
            err => Err(err),
        }
    }
}

#[allow(unsafe_code)]
impl Drop for CoGuard {
    fn drop(&mut self) {
        if self.needs_uninit {
            // SAFETY: `CoGuard` is `!Send + !Sync` and `needs_uninit` is set only after a matching
            // `S_OK` or `S_FALSE` `CoInitializeEx` on this exact thread.
            unsafe { CoUninitialize() };
        }
    }
}

#[allow(unsafe_code)]
fn set_toast_activator(store: &ComPtr<IPropertyStore>, clsid: &str) -> ComResult<()> {
    let clsid_w = wide_nul(OsStr::new(clsid))?;
    let mut guid = GUID::from_u128(0);
    // SAFETY: `clsid_w` is NUL-terminated UTF-16 and `guid` is writable.
    unsafe { HResult(CLSIDFromString(clsid_w.as_ptr(), &raw mut guid)).ok()? };
    let activator = PropVariant::from_clsid(&Guid::from_sys(guid))?;
    // SAFETY: `store` is live and `activator` is a valid `VT_CLSID` cleared on drop.
    unsafe {
        (store.vtbl().SetValue)(
            store.as_raw(),
            &PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID,
            activator.as_raw_ptr(),
        )
        .ok()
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
    let err =
        |what: &'static str| move |e: HResult| format!("shortcut {}: {what}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let target_w = wide_nul(target.as_os_str()).map_err(err("target"))?;
    let workdir_w = wide_nul(workdir.as_os_str()).map_err(err("working folder"))?;
    let desc_w = wide_nul(OsStr::new(description)).map_err(err("description"))?;
    let path_w = wide_nul(path.as_os_str()).map_err(err("save"))?;
    if app_id.contains('\0') {
        return Err(err("app id")(HResult::E_INVALIDARG));
    }
    let _com = CoGuard::init().map_err(err("com"))?;
    let value = PropVariant::from_wide(app_id).map_err(err("app id"))?;
    // SAFETY: COM calls on an `IShellLinkW` instance created by this function; all wide buffers
    // outlive their calls and every `PropVariant` clears itself via `PropVariantClear` on drop.
    unsafe {
        let link: ComPtr<IShellLinkW> =
            co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        (link.vtbl().SetPath)(link.as_raw(), target_w.as_ptr())
            .ok()
            .map_err(err("target"))?;
        (link.vtbl().SetWorkingDirectory)(link.as_raw(), workdir_w.as_ptr())
            .ok()
            .map_err(err("working folder"))?;
        (link.vtbl().SetIconLocation)(link.as_raw(), target_w.as_ptr(), 0)
            .ok()
            .map_err(err("icon"))?;
        (link.vtbl().SetDescription)(link.as_raw(), desc_w.as_ptr())
            .ok()
            .map_err(err("description"))?;
        let store: ComPtr<IPropertyStore> = link.cast().map_err(err("properties"))?;
        (store.vtbl().SetValue)(store.as_raw(), &PKEY_APP_USER_MODEL_ID, value.as_raw_ptr())
            .ok()
            .map_err(err("app id"))?;
        if let Some(clsid) = toast_clsid {
            set_toast_activator(&store, clsid).map_err(err("toast activator"))?;
        }
        (store.vtbl().Commit)(store.as_raw())
            .ok()
            .map_err(err("app id"))?;
        let file: ComPtr<IPersistFile> = link.cast().map_err(err("file"))?;
        (file.vtbl().Save)(file.as_raw(), path_w.as_ptr(), 1)
            .ok()
            .map_err(err("save"))?;
    }
    Ok(())
}

/// Stamps `PKEY_AppUserModel_ToastActivatorCLSID` in place on an existing `.lnk` shortcut.
#[allow(unsafe_code)]
pub fn stamp_toast_clsid(path: &Path, toast_clsid: &str) -> Result<(), String> {
    let err =
        |what: &'static str| move |e: HResult| format!("shortcut {}: {what}: {e}", path.display());
    let path_w = wide_nul(path.as_os_str()).map_err(err("load"))?;
    let _com = CoGuard::init().map_err(err("com"))?;
    // SAFETY: COM calls on an `IShellLinkW` instance created here; `Save(NULL, 1)` saves back
    // to the loaded path in place.
    unsafe {
        let link: ComPtr<IShellLinkW> =
            co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        let file: ComPtr<IPersistFile> = link.cast().map_err(err("file"))?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READWRITE)
            .ok()
            .map_err(err("load"))?;
        let store: ComPtr<IPropertyStore> = link.cast().map_err(err("properties"))?;
        set_toast_activator(&store, toast_clsid).map_err(err("toast activator"))?;
        (store.vtbl().Commit)(store.as_raw())
            .ok()
            .map_err(err("toast activator"))?;
        (file.vtbl().Save)(file.as_raw(), ptr::null(), 1)
            .ok()
            .map_err(err("save"))?;
    }
    Ok(())
}

/// Reads the executable target path stored in a `.lnk` shortcut.
#[allow(unsafe_code)]
pub fn target_of(path: &Path) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let path_w = wide_nul(path.as_os_str()).ok()?;
    let _com = CoGuard::init().ok()?;
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `buf` outlives `GetPath`.
    unsafe {
        let link: ComPtr<IShellLinkW> = co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).ok()?;
        let file: ComPtr<IPersistFile> = link.cast().ok()?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READ)
            .ok()
            .ok()?;
        let mut buf = [0u16; 1024];
        (link.vtbl().GetPath)(
            link.as_raw(),
            buf.as_mut_ptr(),
            buf.len() as i32,
            ptr::null_mut(),
            0,
        )
        .ok()
        .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
    }
}

#[cfg(feature = "runtime")]
pub(crate) struct ShortcutRepair {
    pub(crate) modified: bool,
    pub(crate) preserved_app_id: Option<String>,
}

#[cfg(feature = "runtime")]
fn has_uninstall_arg(args: &str) -> bool {
    args.split_whitespace()
        .any(|tok| tok.trim_matches('"').eq_ignore_ascii_case("--uninstall"))
}

/// Repairs an existing `.lnk` shortcut in place during foreign-install adoption, retargeting
/// launcher stubs (such as Velopack/Squirrel `Update.exe --processStart ...`) to `new_target`
/// while preserving any existing non-empty `PKEY_AppUserModel_ID`.
///
/// Returns `Ok(None)` for shortcuts whose arguments invoke `--uninstall` on a different target so
/// an uninstaller shortcut is never turned into an app launcher.
#[cfg(feature = "runtime")]
#[allow(unsafe_code)]
pub(crate) fn repair_for_adopt(
    path: &Path,
    new_target: &Path,
    workdir: &Path,
    default_app_id: &str,
    toast_clsid: &str,
) -> Result<Option<ShortcutRepair>, String> {
    let err =
        |what: &'static str| move |e: HResult| format!("shortcut {}: {what}: {e}", path.display());
    let path_w = wide_nul(path.as_os_str()).map_err(err("load"))?;
    let target_w = wide_nul(new_target.as_os_str()).map_err(err("target"))?;
    let workdir_w = wide_nul(workdir.as_os_str()).map_err(err("working folder"))?;
    let empty_w = [0u16];
    if default_app_id.contains('\0') {
        return Err(err("app id")(HResult::E_INVALIDARG));
    }
    let _com = CoGuard::init().map_err(err("com"))?;
    // SAFETY: COM calls on an owned `IShellLinkW` created on this thread; all wide buffers outlive
    // their calls and every `PropVariant` clears itself on drop.
    unsafe {
        let link: ComPtr<IShellLinkW> =
            co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        let file: ComPtr<IPersistFile> = link.cast().map_err(err("file"))?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READWRITE)
            .ok()
            .map_err(err("load"))?;

        let mut cur_buf = [0u16; 1024];
        (link.vtbl().GetPath)(
            link.as_raw(),
            cur_buf.as_mut_ptr(),
            cur_buf.len() as i32,
            ptr::null_mut(),
            0,
        )
        .ok()
        .map_err(err("get target"))?;
        let cur_len = cur_buf.iter().position(|&c| c == 0).unwrap_or(cur_buf.len());
        let cur_target = PathBuf::from(String::from_utf16_lossy(&cur_buf[..cur_len]));
        let retarget = !super::scheme::same_path(&cur_target, new_target);

        let mut arg_buf = [0u16; 1024];
        (link.vtbl().GetArguments)(link.as_raw(), arg_buf.as_mut_ptr(), arg_buf.len() as i32)
            .ok()
            .map_err(err("get arguments"))?;
        let arg_len = arg_buf.iter().position(|&c| c == 0).unwrap_or(arg_buf.len());
        let cur_args = String::from_utf16_lossy(&arg_buf[..arg_len]);
        if retarget && has_uninstall_arg(&cur_args) {
            return Ok(None);
        }

        // Read the existing `PKEY_AppUserModel_ID` before `SetPath` so we preserve it even if the
        // shell link implementation resets properties while retargeting.
        let store: ComPtr<IPropertyStore> = link.cast().map_err(err("properties"))?;
        let mut existing_pv = PropVariant::empty();
        (store.vtbl().GetValue)(
            store.as_raw(),
            &PKEY_APP_USER_MODEL_ID,
            existing_pv.out_ptr(),
        )
        .ok()
        .map_err(err("read app id"))?;
        let existing_id = existing_pv
            .as_wide_string()
            .filter(|s| !s.trim().is_empty());

        let mut modified = false;
        if retarget {
            (link.vtbl().SetPath)(link.as_raw(), target_w.as_ptr())
                .ok()
                .map_err(err("target"))?;
            (link.vtbl().SetArguments)(link.as_raw(), empty_w.as_ptr())
                .ok()
                .map_err(err("arguments"))?;
            (link.vtbl().SetWorkingDirectory)(link.as_raw(), workdir_w.as_ptr())
                .ok()
                .map_err(err("working folder"))?;
            (link.vtbl().SetIconLocation)(link.as_raw(), target_w.as_ptr(), 0)
                .ok()
                .map_err(err("icon"))?;
            modified = true;
        }

        let (preserved_app_id, matches_default) = match existing_id {
            Some(id) => {
                if retarget {
                    let mut after_pv = PropVariant::empty();
                    (store.vtbl().GetValue)(
                        store.as_raw(),
                        &PKEY_APP_USER_MODEL_ID,
                        after_pv.out_ptr(),
                    )
                    .ok()
                    .map_err(err("read app id"))?;
                    if after_pv
                        .as_wide_string()
                        .filter(|s| !s.trim().is_empty())
                        .is_none()
                    {
                        (store.vtbl().SetValue)(
                            store.as_raw(),
                            &PKEY_APP_USER_MODEL_ID,
                            existing_pv.as_raw_ptr(),
                        )
                        .ok()
                        .map_err(err("restore app id"))?;
                    }
                }
                let is_default = id == default_app_id;
                (Some(id), is_default)
            }
            None => {
                let value = PropVariant::from_wide(default_app_id).map_err(err("app id"))?;
                (store.vtbl().SetValue)(
                    store.as_raw(),
                    &PKEY_APP_USER_MODEL_ID,
                    value.as_raw_ptr(),
                )
                .ok()
                .map_err(err("app id"))?;
                modified = true;
                (None, true)
            }
        };

        if matches_default {
            set_toast_activator(&store, toast_clsid).map_err(err("toast activator"))?;
            modified = true;
        }

        if modified {
            (store.vtbl().Commit)(store.as_raw())
                .ok()
                .map_err(err("commit"))?;
            (file.vtbl().Save)(file.as_raw(), ptr::null(), 1)
                .ok()
                .map_err(err("save"))?;
        }
        Ok(Some(ShortcutRepair {
            modified,
            preserved_app_id,
        }))
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) fn set_arguments_for_test(path: &Path, args: &str) -> Result<(), String> {
    let path_w = wide_nul(path.as_os_str()).map_err(|e| e.to_string())?;
    let args_w = wide_nul(OsStr::new(args)).map_err(|e| e.to_string())?;
    let _com = CoGuard::init().map_err(|e| e.to_string())?;
    // SAFETY: COM calls on an owned `IShellLinkW` instance with NUL-terminated wide buffers.
    unsafe {
        let link: ComPtr<IShellLinkW> =
            co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let file: ComPtr<IPersistFile> = link.cast().map_err(|e| e.to_string())?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READWRITE)
            .ok()
            .map_err(|e| e.to_string())?;
        (link.vtbl().SetArguments)(link.as_raw(), args_w.as_ptr())
            .ok()
            .map_err(|e| e.to_string())?;
        (file.vtbl().Save)(file.as_raw(), ptr::null(), 1)
            .ok()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) fn arguments_of_for_test(path: &Path) -> Option<String> {
    let path_w = wide_nul(path.as_os_str()).ok()?;
    let _com = CoGuard::init().ok()?;
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `buf` outlives `GetArguments`.
    unsafe {
        let link: ComPtr<IShellLinkW> = co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).ok()?;
        let file: ComPtr<IPersistFile> = link.cast().ok()?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READ)
            .ok()
            .ok()?;
        let mut buf = [0u16; 1024];
        (link.vtbl().GetArguments)(link.as_raw(), buf.as_mut_ptr(), buf.len() as i32)
            .ok()
            .ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

/// Reads the non-empty `PKEY_AppUserModel_ID` stored in a `.lnk` shortcut (including
/// `VT_VECTOR | VT_LPWSTR` values written by installers such as Velopack).
#[allow(unsafe_code)]
pub(crate) fn app_id_of(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    let path_w = wide_nul(path.as_os_str()).ok()?;
    let _com = CoGuard::init().ok()?;
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `pv` clears itself on drop.
    unsafe {
        let link: ComPtr<IShellLinkW> = co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).ok()?;
        let file: ComPtr<IPersistFile> = link.cast().ok()?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READ)
            .ok()
            .ok()?;
        let store: ComPtr<IPropertyStore> = link.cast().ok()?;
        let mut pv = PropVariant::empty();
        (store.vtbl().GetValue)(store.as_raw(), &PKEY_APP_USER_MODEL_ID, pv.out_ptr())
            .ok()
            .ok()?;
        pv.as_wide_string().filter(|s| !s.trim().is_empty())
    }
}

#[cfg(test)]
pub(crate) fn app_id_of_for_test(path: &Path) -> Option<String> {
    app_id_of(path)
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) fn set_app_id_vector_for_test(path: &Path, values: &[&str]) -> Result<(), String> {
    use rune_win32::Win32::System::Com::StructuredStorage::CALPWSTR;
    use rune_win32::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree};
    use rune_win32::Win32::System::Variant::{VT_LPWSTR, VT_VECTOR};

    let path_w = wide_nul(path.as_os_str()).map_err(|e| e.to_string())?;
    let _com = CoGuard::init().map_err(|e| e.to_string())?;
    // SAFETY: Allocates a `CALPWSTR` and its NUL-terminated UTF-16 elements with `CoTaskMemAlloc`,
    // matching `InitPropVariantFromStringVector`; `PropVariant` frees them via `PropVariantClear`
    // on drop.
    unsafe {
        let elems = if values.is_empty() {
            ptr::null_mut()
        } else {
            let buf = CoTaskMemAlloc(values.len() * size_of::<PWSTR>()).cast::<PWSTR>();
            if buf.is_null() {
                return Err("CoTaskMemAlloc failed".to_owned());
            }
            for (i, s) in values.iter().enumerate() {
                let wide = match wide_nul(OsStr::new(s)) {
                    Ok(w) => w,
                    Err(e) => {
                        for j in 0..i {
                            CoTaskMemFree((*buf.add(j)).cast());
                        }
                        CoTaskMemFree(buf.cast());
                        return Err(e.to_string());
                    }
                };
                let str_buf = CoTaskMemAlloc(wide.len() * size_of::<u16>()).cast::<u16>();
                if str_buf.is_null() {
                    for j in 0..i {
                        CoTaskMemFree((*buf.add(j)).cast());
                    }
                    CoTaskMemFree(buf.cast());
                    return Err("CoTaskMemAlloc failed".to_owned());
                }
                ptr::copy_nonoverlapping(wide.as_ptr(), str_buf, wide.len());
                buf.add(i).write(str_buf);
            }
            buf
        };
        let mut raw = PROPVARIANT::default();
        raw.Anonymous.Anonymous.vt = VT_VECTOR | VT_LPWSTR;
        raw.Anonymous.Anonymous.Anonymous.calpwstr = CALPWSTR {
            cElems: u32::try_from(values.len()).map_err(|e| e.to_string())?,
            pElems: elems,
        };
        let pv = PropVariant::from_raw(raw);

        let link: ComPtr<IShellLinkW> =
            co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let file: ComPtr<IPersistFile> = link.cast().map_err(|e| e.to_string())?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READWRITE)
            .ok()
            .map_err(|e| e.to_string())?;
        let store: ComPtr<IPropertyStore> = link.cast().map_err(|e| e.to_string())?;
        (store.vtbl().SetValue)(store.as_raw(), &PKEY_APP_USER_MODEL_ID, pv.as_raw_ptr())
            .ok()
            .map_err(|e| e.to_string())?;
        (store.vtbl().Commit)(store.as_raw())
            .ok()
            .map_err(|e| e.to_string())?;
        (file.vtbl().Save)(file.as_raw(), ptr::null(), 1)
            .ok()
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) fn app_id_vt_for_test(path: &Path) -> Option<rune_win32::Win32::System::Variant::VARENUM> {
    let path_w = wide_nul(path.as_os_str()).ok()?;
    let _com = CoGuard::init().ok()?;
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `pv` clears itself on drop.
    unsafe {
        let link: ComPtr<IShellLinkW> = co_create(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER).ok()?;
        let file: ComPtr<IPersistFile> = link.cast().ok()?;
        (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READ)
            .ok()
            .ok()?;
        let store: ComPtr<IPropertyStore> = link.cast().ok()?;
        let mut pv = PropVariant::empty();
        (store.vtbl().GetValue)(store.as_raw(), &PKEY_APP_USER_MODEL_ID, pv.out_ptr())
            .ok()
            .ok()?;
        Some(pv.vt())
    }
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(crate) fn has_toast_clsid_for_test(path: &Path) -> bool {
    use rune_win32::Win32::System::Variant::VT_CLSID;

    let Ok(path_w) = wide_nul(path.as_os_str()) else {
        return false;
    };
    let Ok(_com) = CoGuard::init() else {
        return false;
    };
    // SAFETY: COM calls on an owned `IShellLinkW` instance; `pv` clears itself on drop.
    unsafe {
        let Ok(link) = co_create::<IShellLinkW>(&CLSID_SHELL_LINK, CLSCTX_INPROC_SERVER) else {
            return false;
        };
        let Ok(file) = link.cast::<IPersistFile>() else {
            return false;
        };
        if (file.vtbl().Load)(file.as_raw(), path_w.as_ptr(), STGM_READ)
            .ok()
            .is_err()
        {
            return false;
        }
        let Ok(store) = link.cast::<IPropertyStore>() else {
            return false;
        };
        let mut pv = PropVariant::empty();
        if (store.vtbl().GetValue)(
            store.as_raw(),
            &PKEY_APP_USER_MODEL_TOAST_ACTIVATOR_CLSID,
            pv.out_ptr(),
        )
        .ok()
        .is_err()
        {
            return false;
        }
        pv.vt() == VT_CLSID
    }
}
