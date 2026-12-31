//! Windows unit tests for `TYMED_ISTORAGE` promised-file drops (e.g. Classic Outlook `.msg` items).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use rune_core::com::ole::{IDataObject, IDataObjectVtbl, IStorage, IStorageVtbl, IStream};
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, iunknown_vtbl_for_slot,
};
use rune_win32::Win32::Foundation::{
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, FILETIME, GlobalFree, HGLOBAL, HWND,
    LPARAM, LRESULT, POINTL, WPARAM,
};
use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use rune_win32::Win32::System::Com::StructuredStorage::{StgCreateDocfile, StgOpenStorage};
use rune_win32::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, STATSTG, STGC_DEFAULT, STGM, STGM_FAILIFTHERE, STGM_READ,
    STGM_READWRITE, STGM_SHARE_EXCLUSIVE, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTORAGE,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use rune_win32::Win32::System::Ole::{
    CF_UNICODETEXT, DROPEFFECT_COPY, OleInitialize,
};
use rune_win32::Win32::UI::Shell::{FD_ATTRIBUTES, FILEDESCRIPTORW};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WNDCLASSW,
};
use rune_win32::core::{BOOL, PCWSTR};

use super::super::imp::{Target, install_hwnd, take_hwnd};
use super::{
    DROP_STAGING_ROOT_NAME, copy_storage_to_path, file_contents_format, file_descriptor_format,
};
use crate::platform::win32::win_com::shell::{DropTargetTestExt, IDropTarget, stream_read};
use crate::window::FileStep;

const CFBF_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

fn wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn path_wide_nul(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: default window procedure for a hidden test message-only window.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> Self {
        let class = wide_nul("RunePromiseStorageDropTest");
        // SAFETY: creates a hidden message-only window owned by this test thread.
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                instance,
                ptr::null(),
            );
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            Self(hwnd)
        }
    }

    fn hwnd(&self) -> HWND {
        self.0
    }

    fn key(&self) -> isize {
        self.0 as isize
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: destroys the message-only window created by `MessageWindow::new`.
        unsafe { DestroyWindow(self.0) };
    }
}

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-win32-istorage-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn build_descriptors(names: &[&str]) -> Vec<u8> {
    let mut out = (names.len() as u32).to_le_bytes().to_vec();
    for name in names {
        let mut fd = FILEDESCRIPTORW::default();
        fd.dwFlags = FD_ATTRIBUTES as u32;
        fd.dwFileAttributes = FILE_ATTRIBUTE_NORMAL;
        let mut name_buf = [0u16; 260];
        for (dst, unit) in name_buf.iter_mut().zip(name.encode_utf16()) {
            *dst = unit;
        }
        fd.cFileName = name_buf;
        let start = out.len();
        out.resize(start + size_of::<FILEDESCRIPTORW>(), 0);
        // SAFETY: `FILEDESCRIPTORW` is a packed POD struct copied into freshly sized `out`.
        unsafe {
            ptr::copy_nonoverlapping(
                (&raw const fd).cast::<u8>(),
                out.as_mut_ptr().add(start),
                size_of::<FILEDESCRIPTORW>(),
            );
        }
    }
    out
}

fn alloc_hglobal(bytes: &[u8]) -> Option<HGLOBAL> {
    // SAFETY: allocates a movable zero-initialized `HGLOBAL` and copies `bytes` into it.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        if h.is_null() {
            return None;
        }
        if !bytes.is_empty() {
            let dst = GlobalLock(h);
            if dst.is_null() {
                GlobalFree(h);
                return None;
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
            GlobalUnlock(h);
        }
        Some(h)
    }
}

fn create_sample_docfile(path: &Path, subject: &[u8], attachment: &[u8]) -> ComPtr<IStorage> {
    let wide_path = path_wide_nul(path);
    let mut raw_stg = ptr::null_mut();
    // SAFETY: creates a new OLE2 compound file at `path` for this test.
    let hr = HResult(unsafe {
        StgCreateDocfile(
            wide_path.as_ptr(),
            STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE,
            0,
            &mut raw_stg,
        )
    });
    assert!(hr.is_ok(), "StgCreateDocfile failed: {hr:?}");
    // SAFETY: `StgCreateDocfile` succeeded and returned an owned `IStorage`.
    let stg = unsafe { ComPtr::<IStorage>::from_raw(raw_stg) }.expect("non-null IStorage");

    write_storage_stream(&stg, "__substg1.0_0037001F", subject);

    let sub_name = wide_nul("__attach_version1.0_#00000000");
    let mut raw_sub = ptr::null_mut();
    // SAFETY: creates a nested substorage inside the live `stg`.
    let sub_hr = unsafe {
        (stg.vtbl().CreateStorage)(
            stg.as_raw(),
            sub_name.as_ptr(),
            STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE,
            0,
            0,
            &mut raw_sub,
        )
    };
    assert!(sub_hr.is_ok(), "CreateStorage failed: {sub_hr:?}");
    // SAFETY: `CreateStorage` succeeded and returned an owned `IStorage`.
    let sub = unsafe { ComPtr::<IStorage>::from_raw(raw_sub) }.expect("non-null substorage");
    write_storage_stream(&sub, "payload", attachment);
    // SAFETY: commits the live substorage.
    assert!(unsafe { (sub.vtbl().Commit)(sub.as_raw(), STGC_DEFAULT as u32) }.is_ok());
    drop(sub);

    // SAFETY: commits the live root storage.
    assert!(unsafe { (stg.vtbl().Commit)(stg.as_raw(), STGC_DEFAULT as u32) }.is_ok());
    stg
}

fn write_storage_stream(stg: &ComPtr<IStorage>, name: &str, data: &[u8]) {
    let wide = wide_nul(name);
    let mut raw_stm = ptr::null_mut();
    // SAFETY: creates a new stream inside the live `stg`.
    let hr = unsafe {
        (stg.vtbl().CreateStream)(
            stg.as_raw(),
            wide.as_ptr(),
            STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE,
            0,
            0,
            &mut raw_stm,
        )
    };
    assert!(hr.is_ok(), "CreateStream({name}) failed: {hr:?}");
    // SAFETY: `CreateStream` succeeded and returned an owned `IStream`.
    let stm = unsafe { ComPtr::<IStream>::from_raw(raw_stm) }.expect("non-null IStream");
    let mut written = 0u32;
    // SAFETY: writes `data` into the live `IStream`.
    let whr = unsafe {
        (stm.vtbl().base.Write)(
            stm.as_raw(),
            data.as_ptr().cast(),
            data.len() as u32,
            &mut written,
        )
    };
    assert!(whr.is_ok() && written as usize == data.len(), "IStream::Write failed: {whr:?}");
}

fn read_storage_stream(stg: &ComPtr<IStorage>, name: &str) -> Vec<u8> {
    let wide = wide_nul(name);
    let mut raw_stm = ptr::null_mut();
    // SAFETY: opens an existing stream for reading inside the live `stg`.
    let hr = unsafe {
        (stg.vtbl().OpenStream)(
            stg.as_raw(),
            wide.as_ptr(),
            ptr::null_mut(),
            STGM_READ | STGM_SHARE_EXCLUSIVE,
            0,
            &mut raw_stm,
        )
    };
    assert!(hr.is_ok(), "OpenStream({name}) failed: {hr:?}");
    // SAFETY: `OpenStream` succeeded and returned an owned `IStream`.
    let stm = unsafe { ComPtr::<IStream>::from_raw(raw_stm) }.expect("non-null IStream");
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        // SAFETY: `buf` is valid for writes and `stm` is live.
        let (rhr, n) = unsafe { stream_read(&stm, &mut buf) };
        assert!(rhr.is_ok(), "IStream::Read failed: {rhr:?}");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if rhr == HResult::S_FALSE {
            break;
        }
    }
    out
}

fn open_docfile_readonly(path: &Path) -> ComPtr<IStorage> {
    let wide = path_wide_nul(path);
    let mut raw = ptr::null_mut();
    // SAFETY: opens an existing OLE2 compound file read-only for verification.
    let hr = HResult(unsafe {
        StgOpenStorage(
            wide.as_ptr(),
            ptr::null_mut(),
            STGM_READ | STGM_SHARE_EXCLUSIVE,
            ptr::null(),
            0,
            &mut raw,
        )
    });
    assert!(hr.is_ok(), "StgOpenStorage failed: {hr:?}");
    // SAFETY: `StgOpenStorage` succeeded and returned an owned `IStorage`.
    unsafe { ComPtr::<IStorage>::from_raw(raw) }.expect("non-null IStorage")
}

fn rune_drops_has_file_named(name: &str) -> bool {
    let root = std::env::temp_dir().join(DROP_STAGING_ROOT_NAME);
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| entry.path().join(name).exists())
}

fn cleanup_parent_dir(paths: &[PathBuf]) {
    if let Some(parent) = paths.first().and_then(|p| p.parent()) {
        std::fs::remove_dir_all(parent).ok();
    }
}

/// Minimal `IStorage` whose `CopyTo` always fails with `E_FAIL`, tracking `Drop` to verify
/// `ReleaseStgMedium` releases the medium on error paths.
#[repr(C)]
struct FailingStorage {
    vtbl: *const IStorageVtbl,
    refs: AtomicU32,
    dropped: Arc<AtomicBool>,
}

impl Drop for FailingStorage {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::SeqCst);
    }
}

// SAFETY: `#[repr(C)]` with slot-0 `IStorageVtbl` pointer and atomic refcount initialized to 1.
unsafe impl ComServer for FailingStorage {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IStorage::IID).then(|| this.cast())
    }
}

impl FailingStorage {
    const VTBL: IStorageVtbl = IStorageVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        CreateStream: Self::create_stream,
        OpenStream: Self::open_stream,
        CreateStorage: Self::create_storage,
        OpenStorage: Self::open_storage,
        CopyTo: Self::copy_to,
        MoveElementTo: Self::move_element_to,
        Commit: Self::commit,
        Revert: Self::revert,
        EnumElements: Self::enum_elements,
        DestroyElement: Self::destroy_element,
        RenameElement: Self::rename_element,
        SetElementTimes: Self::set_element_times,
        SetClass: Self::set_class,
        SetStateBits: Self::set_state_bits,
        Stat: Self::stat,
    };

    fn new(dropped: Arc<AtomicBool>) -> ComPtr<IStorage> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            dropped,
        }))
        .cast::<c_void>();
        // SAFETY: freshly allocated `FailingStorage` with refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn create_stream(
        _: *mut c_void, _: PCWSTR, _: STGM, _: u32, _: u32, _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn open_stream(
        _: *mut c_void, _: PCWSTR, _: *mut c_void, _: STGM, _: u32, _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn create_storage(
        _: *mut c_void, _: PCWSTR, _: STGM, _: u32, _: u32, _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn open_storage(
        _: *mut c_void, _: PCWSTR, _: *mut c_void, _: STGM, _: *const *const u16, _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn copy_to(
        _: *mut c_void, _: u32, _: *const Guid, _: *const *const u16, _: *mut c_void,
    ) -> HResult {
        HResult::E_FAIL
    }
    unsafe extern "system" fn move_element_to(
        _: *mut c_void, _: PCWSTR, _: *mut c_void, _: PCWSTR, _: u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn commit(_: *mut c_void, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn revert(_: *mut c_void) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn enum_elements(
        _: *mut c_void, _: u32, _: *mut c_void, _: u32, _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn destroy_element(_: *mut c_void, _: PCWSTR) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn rename_element(_: *mut c_void, _: PCWSTR, _: PCWSTR) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn set_element_times(
        _: *mut c_void, _: PCWSTR, _: *const FILETIME, _: *const FILETIME, _: *const FILETIME,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn set_class(_: *mut c_void, _: *const Guid) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn set_state_bits(_: *mut c_void, _: u32, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stat(_: *mut c_void, _: *mut STATSTG, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
}

enum StorageItem {
    /// Transfers its sole `IStorage` reference to `STGMEDIUM` on `GetData` so tests can verify
    /// `ReleaseStgMedium` closes the underlying docfile immediately, even if the shell's
    /// `IDropTargetHelper` retains a reference to the `IDataObject`.
    Real(Cell<Option<ComPtr<IStorage>>>),
    Null,
    FailingCopyTo(Arc<AtomicBool>),
}

/// Minimal `IDataObject` mimicking Classic Outlook `.msg` drags: `FileGroupDescriptorW`,
/// `TYMED_ISTORAGE`-only `FileContents`, and optional `CF_UNICODETEXT` row text.
#[repr(C)]
struct StorageDataObject {
    vtbl: *const IDataObjectVtbl,
    refs: AtomicU32,
    descriptor: Vec<u8>,
    items: Vec<StorageItem>,
    text_utf16: Option<Vec<u8>>,
    get_contents_calls: Arc<AtomicUsize>,
}

// SAFETY: `#[repr(C)]` with slot-0 `IDataObjectVtbl` pointer and atomic refcount initialized to 1.
unsafe impl ComServer for StorageDataObject {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IDataObject::IID).then(|| this.cast())
    }
}

impl StorageDataObject {
    const VTBL: IDataObjectVtbl = IDataObjectVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        GetData: Self::get_data,
        GetDataHere: Self::get_data_here,
        QueryGetData: Self::query_get_data,
        GetCanonicalFormatEtc: Self::get_canonical,
        SetData: Self::set_data,
        EnumFormatEtc: Self::enum_format_etc,
        DAdvise: Self::d_advise,
        DUnadvise: Self::d_unadvise,
        EnumDAdvise: Self::enum_d_advise,
    };

    fn new(
        names: &[&str],
        items: Vec<StorageItem>,
        text: Option<&str>,
        get_contents_calls: Arc<AtomicUsize>,
    ) -> ComPtr<IDataObject> {
        assert_eq!(names.len(), items.len());
        let text_utf16 = text.map(|t| {
            wide_nul(t).into_iter().flat_map(u16::to_le_bytes).collect()
        });
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            descriptor: build_descriptors(names),
            items,
            text_utf16,
            get_contents_calls,
        }))
        .cast::<c_void>();
        // SAFETY: freshly allocated `StorageDataObject` with refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    fn check_format(&self, fmt: &FORMATETC) -> HResult {
        if fmt.dwAspect != DVASPECT_CONTENT {
            return HResult(DV_E_DVASPECT);
        }
        if fmt.cfFormat == file_descriptor_format() {
            return if fmt.tymed & (TYMED_HGLOBAL as u32) != 0 {
                HResult::S_OK
            } else {
                HResult(DV_E_TYMED)
            };
        }
        if fmt.cfFormat == CF_UNICODETEXT && self.text_utf16.is_some() {
            return if fmt.tymed & (TYMED_HGLOBAL as u32) != 0 {
                HResult::S_OK
            } else {
                HResult(DV_E_TYMED)
            };
        }
        if fmt.cfFormat == file_contents_format() {
            if fmt.tymed & (TYMED_ISTORAGE as u32) == 0 {
                return HResult(DV_E_TYMED);
            }
            if fmt.lindex < 0 || (fmt.lindex as usize) >= self.items.len() {
                return HResult(DV_E_LINDEX);
            }
            return HResult::S_OK;
        }
        HResult(DV_E_FORMATETC)
    }

    unsafe extern "system" fn query_get_data(this: *mut c_void, fmt: *const FORMATETC) -> HResult {
        if this.is_null() || fmt.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `this` is a live `StorageDataObject` and `fmt` is non-null.
        let obj = unsafe { &*base_from_slot::<Self, 0>(this) };
        // SAFETY: `fmt` was checked non-null.
        obj.check_format(unsafe { &*fmt })
    }

    unsafe extern "system" fn get_data(
        this: *mut c_void,
        fmt: *const FORMATETC,
        out: *mut STGMEDIUM,
    ) -> HResult {
        if this.is_null() || fmt.is_null() || out.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `out` is a valid writable `STGMEDIUM` out-pointer.
        unsafe { *out = STGMEDIUM::default() };
        // SAFETY: `this` is a live `StorageDataObject` and `fmt` is non-null.
        let obj = unsafe { &*base_from_slot::<Self, 0>(this) };
        // SAFETY: `fmt` was checked non-null.
        let fmt = unsafe { &*fmt };
        let check = obj.check_format(fmt);
        if check.is_err() {
            return check;
        }
        if fmt.cfFormat == file_descriptor_format() {
            let Some(h) = alloc_hglobal(&obj.descriptor) else {
                return HResult::E_FAIL;
            };
            // SAFETY: `out` is valid and writable.
            unsafe {
                *out = STGMEDIUM {
                    tymed: TYMED_HGLOBAL as u32,
                    u: STGMEDIUM_0 { hGlobal: h },
                    pUnkForRelease: ptr::null_mut(),
                };
            }
            return HResult::S_OK;
        }
        if fmt.cfFormat == CF_UNICODETEXT
            && let Some(bytes) = &obj.text_utf16
        {
            let Some(h) = alloc_hglobal(bytes) else {
                return HResult::E_FAIL;
            };
            // SAFETY: `out` is valid and writable.
            unsafe {
                *out = STGMEDIUM {
                    tymed: TYMED_HGLOBAL as u32,
                    u: STGMEDIUM_0 { hGlobal: h },
                    pUnkForRelease: ptr::null_mut(),
                };
            }
            return HResult::S_OK;
        }
        obj.get_contents_calls.fetch_add(1, Ordering::SeqCst);
        let pstg = match &obj.items[fmt.lindex as usize] {
            StorageItem::Real(slot) => match slot.take() {
                Some(stg) => stg.into_raw(),
                None => return HResult::E_FAIL,
            },
            StorageItem::Null => ptr::null_mut(),
            StorageItem::FailingCopyTo(dropped) => {
                FailingStorage::new(Arc::clone(dropped)).into_raw()
            }
        };
        // SAFETY: `out` is valid and writable; `pstg` is either null or an owned `IStorage` ref.
        unsafe {
            *out = STGMEDIUM {
                tymed: TYMED_ISTORAGE as u32,
                u: STGMEDIUM_0 { pstg },
                pUnkForRelease: ptr::null_mut(),
            };
        }
        HResult::S_OK
    }

    unsafe extern "system" fn get_data_here(
        _: *mut c_void, _: *const FORMATETC, _: *mut STGMEDIUM,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn get_canonical(
        _: *mut c_void, _: *const FORMATETC, _: *mut FORMATETC,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn set_data(
        _: *mut c_void, _: *const FORMATETC, _: *const STGMEDIUM, _: BOOL,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn enum_format_etc(
        _: *mut c_void, _: u32, _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn d_advise(
        _: *mut c_void, _: *const FORMATETC, _: u32, _: *mut c_void, _: *mut u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn d_unadvise(_: *mut c_void, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn enum_d_advise(_: *mut c_void, _: *mut *mut c_void) -> HResult {
        HResult::E_NOTIMPL
    }
}

#[test]
fn istorage_hover_and_cancel_stay_lazy() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let calls = Arc::new(AtomicUsize::new(0));
    let data = StorageDataObject::new(
        &["hello.msg"],
        vec![StorageItem::Null],
        Some("From\tSubject"),
        Arc::clone(&calls),
    );

    // SAFETY: in-process STA COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let mut eff = DROPEFFECT_COPY;
        target.DragEnter(&data, 0, POINTL { x: 4, y: 4 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::EnterFilesAndTextWith { paths, .. }] if paths == &[PathBuf::from("hello.msg")]
        ));

        let mut eff = DROPEFFECT_COPY;
        target.DragOver(0, POINTL { x: 8, y: 8 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        let _ = take_hwnd(win.key());

        target.DragLeave().unwrap();
        assert!(matches!(take_hwnd(win.key()).as_slice(), [FileStep::Leave]));
    }

    assert_eq!(calls.load(Ordering::SeqCst), 0, "hover/cancel must not call GetData(FileContents)");
    drop(guard);
}

#[test]
fn istorage_drop_materializes_compound_file_and_sanitizes_name() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let tmp = TempTestDir::new("roundtrip");
    let src_path = tmp.0.join("source.msg");
    let subject: Vec<u8> = "Quarterly report".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let attachment = b"attachment-payload-bytes";
    let calls = Arc::new(AtomicUsize::new(0));

    // SAFETY: in-process STA COM calls on live `IStorage`, `IDataObject`, and `IDropTarget`.
    let dropped = unsafe {
        let _ = OleInitialize(ptr::null());
        let src_stg = create_sample_docfile(&src_path, &subject, attachment);
        let data = StorageDataObject::new(
            &["..\\..\\report.msg"],
            vec![StorageItem::Real(Cell::new(Some(src_stg)))],
            Some("Alice\tQuarterly report"),
            Arc::clone(&calls),
        );

        let mut eff = DROPEFFECT_COPY;
        target.DragEnter(&data, 0, POINTL { x: 6, y: 6 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let _ = take_hwnd(win.key());

        let mut eff = DROPEFFECT_COPY;
        target.Drop(&data, 0, POINTL { x: 6, y: 6 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        drop(data);

        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropFilesAndTextWith { paths, text, .. }] => {
                assert_eq!(text, "Alice\tQuarterly report");
                paths.clone()
            }
            other => panic!("expected DropFilesAndTextWith, got {other:?}"),
        }
    };

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(dropped.len(), 1);
    let out_path = &dropped[0];
    assert_eq!(out_path.file_name().and_then(|n| n.to_str()), Some("report.msg"));
    assert!(
        out_path.components().any(|c| c.as_os_str() == DROP_STAGING_ROOT_NAME),
        "materialized file must stay inside {DROP_STAGING_ROOT_NAME}: {out_path:?}"
    );

    let raw_bytes = std::fs::read(out_path).expect("read materialized .msg");
    assert!(raw_bytes.starts_with(&CFBF_MAGIC), "expected OLE2 CFBF header");

    let reopened = open_docfile_readonly(out_path);
    assert_eq!(read_storage_stream(&reopened, "__substg1.0_0037001F"), subject);
    let sub_name = wide_nul("__attach_version1.0_#00000000");
    let mut raw_sub = ptr::null_mut();
    // SAFETY: opens the copied nested substorage read-only.
    let sub_hr = unsafe {
        (reopened.vtbl().OpenStorage)(
            reopened.as_raw(),
            sub_name.as_ptr(),
            ptr::null_mut(),
            STGM_READ | STGM_SHARE_EXCLUSIVE,
            ptr::null(),
            0,
            &mut raw_sub,
        )
    };
    assert!(sub_hr.is_ok(), "OpenStorage failed: {sub_hr:?}");
    // SAFETY: `OpenStorage` succeeded and returned an owned `IStorage`.
    let sub = unsafe { ComPtr::<IStorage>::from_raw(raw_sub) }.expect("non-null substorage");
    assert_eq!(read_storage_stream(&sub, "payload"), attachment);
    drop(sub);
    drop(reopened);

    // Source IStorage was opened STGM_SHARE_EXCLUSIVE and moved into STGMEDIUM on GetData;
    // deleting it proves ReleaseStgMedium released the medium immediately after Drop.
    std::fs::remove_file(&src_path).expect("source docfile handle must be released after drop");

    cleanup_parent_dir(&dropped);
    drop(guard);
}

#[test]
fn istorage_null_and_failing_copy_to_clean_up_and_fall_back_to_text() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let pid = std::process::id();
    let null_name = format!("null-istorage-{pid}.msg");
    let fail_name = format!("fail-istorage-{pid}.msg");
    let released = Arc::new(AtomicBool::new(false));

    // SAFETY: in-process STA COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        let _ = OleInitialize(ptr::null());

        // 1. Null `pstg` falls back to `DropTextWith` with no lingering file.
        let null_data = StorageDataObject::new(
            &[&null_name],
            vec![StorageItem::Null],
            Some("fallback-null"),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut eff = DROPEFFECT_COPY;
        target.Drop(&null_data, 0, POINTL { x: 2, y: 2 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::DropTextWith { text, .. }] if text == "fallback-null"
        ));
        assert!(!rune_drops_has_file_named(&null_name));

        // 2. Failing `IStorage::CopyTo` releases both storages, removes partial docfile, and falls back.
        let fail_data = StorageDataObject::new(
            &[&fail_name],
            vec![StorageItem::FailingCopyTo(Arc::clone(&released))],
            Some("fallback-copy"),
            Arc::new(AtomicUsize::new(0)),
        );
        let mut eff = DROPEFFECT_COPY;
        target.Drop(&fail_data, 0, POINTL { x: 3, y: 3 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::DropTextWith { text, .. }] if text == "fallback-copy"
        ));
        assert!(released.load(Ordering::SeqCst), "ReleaseStgMedium must release failing IStorage");
        assert!(!rune_drops_has_file_named(&fail_name), "partial docfile must be deleted");

        // 3. Partial batch failure keeps the valid `.msg` and deletes the failed sibling.
        let tmp = TempTestDir::new("partial");
        let src_stg = create_sample_docfile(&tmp.0.join("ok.msg"), b"ok", b"data");
        let partial_released = Arc::new(AtomicBool::new(false));
        let partial_data = StorageDataObject::new(
            &["good.msg", "bad.msg"],
            vec![StorageItem::Real(Cell::new(Some(src_stg))), StorageItem::FailingCopyTo(Arc::clone(&partial_released))],
            None,
            Arc::new(AtomicUsize::new(0)),
        );
        let mut eff = DROPEFFECT_COPY;
        target.Drop(&partial_data, 0, POINTL { x: 5, y: 5 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        let dropped = match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. }] => paths.clone(),
            other => panic!("expected DropWith for partial batch, got {other:?}"),
        };
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].file_name().and_then(|n| n.to_str()), Some("good.msg"));
        assert!(!dropped[0].parent().unwrap().join("bad.msg").exists());
        assert!(partial_released.load(Ordering::SeqCst));
        cleanup_parent_dir(&dropped);

        // 4. `copy_storage_to_path` refuses to overwrite an existing file (`STGM_FAILIFTHERE`).
        let existing = tmp.0.join("existing.msg");
        std::fs::write(&existing, b"keep-me").expect("write sentinel");
        let src2 = create_sample_docfile(&tmp.0.join("src2.msg"), b"new", b"new");
        assert!(copy_storage_to_path(&src2, &existing).is_err());
        assert_eq!(std::fs::read(&existing).expect("read sentinel"), b"keep-me");
    }

    drop(guard);
}
