//! Lazy OLE virtual-file `IDataObject` wrapper (`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS` +
//! `IDataObjectAsyncCapability`) for [`PromisedFile`] items on Windows.
//!
//! Hover queries (`EnumFormatEtc`, `QueryGetData`, `GetData(FileGroupDescriptorW)`) return only
//! sanitized filenames and optional size hints without invoking any promise writer. A promise's
//! writer executes lazily at most once when the drop target requests `FileContents` (`IStream`)
//! for its item index. Advertising `IDataObjectAsyncCapability` lets Explorer perform the transfer
//! off the UI thread so the app stays responsive during slow downloads.

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use rune_core::com::ole::{IDataObject, IDataObjectVtbl, IEnumFORMATETC, IStream};
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, ffi_guard_or,
    iunknown_vtbl_for_slot,
};
use windows_sys::Win32::Foundation::{
    DV_E_DVASPECT, DV_E_LINDEX, DV_E_TYMED, FALSE, HGLOBAL,
};
use windows_sys::Win32::System::Com::{
    CoTaskMemFree, DATADIR_GET, DVASPECT_CONTENT, FORMATETC, STGM_READ, STGM_SHARE_DENY_WRITE,
    STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows_sys::Win32::UI::Shell::{
    FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW, SHCreateStdEnumFmtEtc,
    SHCreateStreamOnFileEx,
};
use windows_sys::core::BOOL;

use super::ole_com::{IDataObjectAsyncCapability, IDataObjectAsyncCapabilityVtbl, ffi_guard_hr};
use super::promise::{PromisedFile, create_staging_dir, unique_promise_names};

const FILE_ATTR_NORMAL: u32 = windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;

pub fn file_descriptor_format() -> u16 {
    crate::clipboard::windows::formats::file_descriptor_format()
}

pub fn file_contents_format() -> u16 {
    crate::clipboard::windows::formats::file_contents_format()
}

/// Private clipboard format advertised only by Rune's `PromiseDataObject` wrapper so Rune's Win32
/// drop target can distinguish mixed `CF_HDROP` + promised-file drags from Windows Shell
/// `IDataObject`s that redundantly synthesize `FileGroupDescriptorW` / `FileContents` alongside
/// `CF_HDROP` for ordinary files on disk.
pub fn rune_promise_marker_format() -> u16 {
    crate::clipboard::windows::formats::rune_promise_marker_format()
}

/// Wraps an eager shell `IDataObject` with lazy virtual-file descriptors and streams for
/// `promises`, delegating all other formats (drag image bits, drop descriptions, PNG, text,
/// custom MIME types, and existing local files) to `inner`.
pub(super) fn wrap_with_promises(
    inner: ComPtr<IDataObject>,
    promises: Vec<PromisedFile>,
) -> ComPtr<IDataObject> {
    let names = unique_promise_names(&promises);
    PromiseDataObjectCom::create(PromiseDataObject {
        inner,
        promises,
        names,
        staging_dir: Mutex::new(None),
        async_mode: AtomicBool::new(true),
        in_operation: AtomicBool::new(false),
    })
}

fn resolve_content_index(lindex: i32, len: usize) -> Result<usize, HResult> {
    if lindex == -1 && len == 1 {
        Ok(0)
    } else if lindex >= 0 && (lindex as usize) < len {
        Ok(lindex as usize)
    } else {
        Err(HResult(DV_E_LINDEX))
    }
}

fn validate_hglobal_query(fmt: &FORMATETC) -> HResult {
    if fmt.dwAspect != DVASPECT_CONTENT {
        return HResult(DV_E_DVASPECT);
    }
    if fmt.lindex != -1 {
        return HResult(DV_E_LINDEX);
    }
    if fmt.tymed & (TYMED_HGLOBAL as u32) == 0 {
        return HResult(DV_E_TYMED);
    }
    HResult::S_OK
}

unsafe fn write_hglobal_medium(pmedium: *mut STGMEDIUM, h: HGLOBAL) {
    // SAFETY: Caller guarantees `pmedium` is a valid writable `STGMEDIUM` out-pointer.
    unsafe {
        *pmedium = STGMEDIUM {
            tymed: TYMED_HGLOBAL as u32,
            u: STGMEDIUM_0 { hGlobal: h },
            pUnkForRelease: ptr::null_mut(),
        };
    }
}

/// Serializes a packed `FILEGROUPDESCRIPTORW` (`cItems: u32` followed by `FILEDESCRIPTORW` items)
/// into a movable `HGLOBAL` without taking unaligned references to packed struct fields.
fn build_file_group_descriptor(promises: &[PromisedFile], names: &[String]) -> Option<HGLOBAL> {
    let count = u32::try_from(promises.len()).ok()?;
    let item_size = size_of::<FILEDESCRIPTORW>();
    let total = 4usize.checked_add(promises.len().checked_mul(item_size)?)?;
    let mut bytes = Vec::with_capacity(total);
    bytes.extend_from_slice(&count.to_le_bytes());

    for (promise, name) in promises.iter().zip(names.iter()) {
        let mut fd = FILEDESCRIPTORW::default();
        let mut flags = (FD_ATTRIBUTES | FD_PROGRESSUI | FD_UNICODE) as u32;
        fd.dwFileAttributes = FILE_ATTR_NORMAL;
        if let Some(size) = promise.size() {
            flags |= FD_FILESIZE as u32;
            fd.nFileSizeHigh = (size >> 32) as u32;
            fd.nFileSizeLow = size as u32;
        }
        fd.dwFlags = flags;

        let mut fname = [0u16; 260];
        for (dst, unit) in fname.iter_mut().take(259).zip(name.encode_utf16()) {
            *dst = unit;
        }
        fd.cFileName = fname;

        // SAFETY: `FILEDESCRIPTORW` is a `#[repr(C, packed(1))]` POD struct initialized via
        // `zeroed()` (`Default`), so all `item_size` bytes are initialized with no padding trap.
        let raw = unsafe { std::slice::from_raw_parts((&raw const fd).cast::<u8>(), item_size) };
        bytes.extend_from_slice(raw);
    }

    super::windows::hglobal(&bytes)
}

struct PromiseDataObject {
    inner: ComPtr<IDataObject>,
    promises: Vec<PromisedFile>,
    names: Vec<String>,
    staging_dir: Mutex<Option<PathBuf>>,
    async_mode: AtomicBool,
    in_operation: AtomicBool,
}

impl PromiseDataObject {
    fn ensure_staging_dir(&self) -> std::io::Result<PathBuf> {
        let existing = self.staging_dir.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(dir) = existing {
            return Ok(dir);
        }
        let fresh = create_staging_dir()?;
        let mut guard = self.staging_dir.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            let winner = existing.clone();
            drop(guard);
            std::fs::remove_dir_all(&fresh).ok();
            return Ok(winner);
        }
        *guard = Some(fresh.clone());
        drop(guard);
        Ok(fresh)
    }

    fn materialize_index(&self, idx: usize) -> std::io::Result<PathBuf> {
        let dir = self.ensure_staging_dir()?;
        let dest = dir.join(&self.names[idx]);
        if let Err(err) = self.promises[idx].fulfill_to(&dest) {
            std::fs::remove_file(&dest).ok();
            return Err(err);
        }
        Ok(dest)
    }

    fn cleanup_staging(&self) {
        let dir = self.staging_dir.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(dir) = dir else { return };
        if let Err(err) = std::fs::remove_dir_all(&dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            let mut guard = self.staging_dir.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                *guard = Some(dir);
            }
        }
    }

    unsafe fn get_data(&self, pformatetcin: *const FORMATETC, pmedium: *mut STGMEDIUM) -> HResult {
        if pformatetcin.is_null() {
            return HResult::E_INVALIDARG;
        }
        // SAFETY: caller passed a non-null `FORMATETC` per COM `IDataObject::GetData` contract.
        let fmt = unsafe { &*pformatetcin };
        let desc_fmt = file_descriptor_format();
        let contents_fmt = file_contents_format();
        let marker_fmt = rune_promise_marker_format();

        if marker_fmt != 0 && !self.promises.is_empty() && fmt.cfFormat == marker_fmt {
            let check = validate_hglobal_query(fmt);
            if check.is_err() {
                return check;
            }
            let Some(h) = super::windows::hglobal(&[]) else {
                return HResult::E_FAIL;
            };
            // SAFETY: caller thunk verified `pmedium` is a valid writable `STGMEDIUM` out-pointer.
            unsafe { write_hglobal_medium(pmedium, h) };
            return HResult::S_OK;
        }

        if desc_fmt != 0 && fmt.cfFormat == desc_fmt {
            let check = validate_hglobal_query(fmt);
            if check.is_err() {
                return check;
            }
            let Some(h) = build_file_group_descriptor(&self.promises, &self.names) else {
                return HResult::E_FAIL;
            };
            // SAFETY: caller thunk verified `pmedium` is a valid writable `STGMEDIUM` out-pointer.
            unsafe { write_hglobal_medium(pmedium, h) };
            return HResult::S_OK;
        }

        if contents_fmt != 0 && fmt.cfFormat == contents_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT {
                return HResult(DV_E_DVASPECT);
            }
            if fmt.tymed & (TYMED_ISTREAM as u32) == 0 {
                return HResult(DV_E_TYMED);
            }
            let idx = match resolve_content_index(fmt.lindex, self.promises.len()) {
                Ok(idx) => idx,
                Err(hr) => return hr,
            };
            let Ok(path) = self.materialize_index(idx) else {
                return HResult::E_FAIL;
            };
            let wide_path = super::windows::wide(&path.to_string_lossy());
            let mut stream: *mut c_void = ptr::null_mut();
            // SAFETY: `wide_path` is a NUL-terminated UTF-16 path to the staged file.
            let hr = HResult(unsafe {
                SHCreateStreamOnFileEx(
                    wide_path.as_ptr(),
                    STGM_READ | STGM_SHARE_DENY_WRITE,
                    FILE_ATTR_NORMAL,
                    FALSE,
                    ptr::null_mut(),
                    &mut stream,
                )
            });
            if hr.is_err() || stream.is_null() {
                if !stream.is_null() {
                    // SAFETY: release any stream populated despite a failing `HRESULT`.
                    drop(unsafe { ComPtr::<IStream>::from_raw(stream) });
                }
                return HResult::E_FAIL;
            }
            // SAFETY: caller thunk verified `pmedium` is a valid writable `STGMEDIUM` out-pointer.
            unsafe {
                *pmedium = STGMEDIUM {
                    tymed: TYMED_ISTREAM as u32,
                    u: STGMEDIUM_0 { pstm: stream },
                    pUnkForRelease: ptr::null_mut(),
                };
            }
            return HResult::S_OK;
        }

        // SAFETY: forwarding the validated pointers to the owned shell `IDataObject`.
        unsafe { (self.inner.vtbl().GetData)(self.inner.as_raw(), pformatetcin, pmedium) }
    }

    unsafe fn query_get_data(&self, pformatetc: *const FORMATETC) -> HResult {
        if pformatetc.is_null() {
            return HResult::E_INVALIDARG;
        }
        // SAFETY: caller passed a non-null `FORMATETC` per COM `IDataObject::QueryGetData`.
        let fmt = unsafe { &*pformatetc };
        let marker_fmt = rune_promise_marker_format();
        if marker_fmt != 0 && !self.promises.is_empty() && fmt.cfFormat == marker_fmt {
            return validate_hglobal_query(fmt);
        }
        let desc_fmt = file_descriptor_format();
        if desc_fmt != 0 && fmt.cfFormat == desc_fmt {
            return validate_hglobal_query(fmt);
        }
        let contents_fmt = file_contents_format();
        if contents_fmt != 0 && fmt.cfFormat == contents_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT {
                return HResult(DV_E_DVASPECT);
            }
            let valid_index = fmt.lindex == -1
                || (fmt.lindex >= 0 && (fmt.lindex as usize) < self.promises.len());
            if !valid_index {
                return HResult(DV_E_LINDEX);
            }
            if fmt.tymed & (TYMED_ISTREAM as u32) == 0 {
                return HResult(DV_E_TYMED);
            }
            return HResult::S_OK;
        }
        // SAFETY: forwarding the validated pointer to the owned shell `IDataObject`.
        unsafe { (self.inner.vtbl().QueryGetData)(self.inner.as_raw(), pformatetc) }
    }

    unsafe fn enum_format_etc(
        &self,
        dwdirection: u32,
        ppenumformatetc: *mut *mut c_void,
    ) -> HResult {
        if dwdirection != DATADIR_GET as u32 {
            // SAFETY: forwarding non-GET directions to the owned shell `IDataObject`.
            return unsafe {
                (self.inner.vtbl().EnumFormatEtc)(self.inner.as_raw(), dwdirection, ppenumformatetc)
            };
        }
        let desc_fmt = file_descriptor_format();
        let contents_fmt = file_contents_format();
        let marker_fmt = rune_promise_marker_format();
        /// Frees any COM-task-allocated `FORMATETC.ptd` target-device blocks returned by
        /// `IEnumFORMATETC::Next` once `SHCreateStdEnumFmtEtc` has copied them (or on early return).
        struct OwnedFormatEtcList(Vec<FORMATETC>);
        impl Drop for OwnedFormatEtcList {
            fn drop(&mut self) {
                for fmt in &mut self.0 {
                    if !fmt.ptd.is_null() {
                        // SAFETY: `fmt.ptd` was allocated by the enumerator via `CoTaskMemAlloc`.
                        unsafe { CoTaskMemFree(fmt.ptd.cast()) };
                        fmt.ptd = ptr::null_mut();
                    }
                }
            }
        }

        let mut formats = OwnedFormatEtcList(vec![
            FORMATETC {
                cfFormat: desc_fmt,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT,
                lindex: -1,
                tymed: TYMED_HGLOBAL as u32,
            },
            FORMATETC {
                cfFormat: contents_fmt,
                ptd: ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT,
                lindex: -1,
                tymed: TYMED_ISTREAM as u32,
            },
        ]);
        let mut inner_raw: *mut c_void = ptr::null_mut();
        // SAFETY: enumerating the owned shell `IDataObject` formats to merge them cleanly.
        let hr = unsafe {
            (self.inner.vtbl().EnumFormatEtc)(self.inner.as_raw(), dwdirection, &mut inner_raw)
        };
        if hr.is_ok()
            // SAFETY: `EnumFormatEtc` succeeded and transferred one owned reference to `inner_raw`.
            && let Some(inner_enum) = unsafe { ComPtr::<IEnumFORMATETC>::from_raw(inner_raw) }
        {
            let mut slot = FORMATETC::default();
            let mut fetched = 0u32;
            // SAFETY: `slot` and `fetched` are valid writable locals.
            while unsafe {
                (inner_enum.vtbl().Next)(inner_enum.as_raw(), 1, &mut slot, &mut fetched)
            } == HResult::S_OK
                && fetched == 1
            {
                if slot.cfFormat != desc_fmt
                    && slot.cfFormat != contents_fmt
                    && (marker_fmt == 0 || slot.cfFormat != marker_fmt)
                {
                    formats.0.push(slot);
                } else if !slot.ptd.is_null() {
                    // SAFETY: `slot.ptd` was allocated by `IEnumFORMATETC::Next` via `CoTaskMemAlloc`.
                    unsafe { CoTaskMemFree(slot.ptd.cast()) };
                }
                fetched = 0;
                slot = FORMATETC::default();
            }
        }
        let Ok(count) = u32::try_from(formats.0.len()) else {
            return HResult::E_FAIL;
        };
        // SAFETY: `formats.0` is a valid slice of `FORMATETC` values copied by the shell helper;
        // `OwnedFormatEtcList::drop` frees any non-null `ptd` blocks after this call returns.
        HResult(unsafe { SHCreateStdEnumFmtEtc(count, formats.0.as_ptr(), ppenumformatetc) })
    }
}

impl Drop for PromiseDataObject {
    fn drop(&mut self) {
        if let Some(dir) = self.staging_dir.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            std::fs::remove_dir_all(&dir).ok();
        }
    }
}

/// 2-vtable COM server implementing `IDataObject` (slot 0) and `IDataObjectAsyncCapability`
/// (slot 1).
#[repr(C)]
struct PromiseDataObjectCom {
    vtbl_data: *const IDataObjectVtbl,
    vtbl_async: *const IDataObjectAsyncCapabilityVtbl,
    refs: AtomicU32,
    inner: PromiseDataObject,
}

const _: () = {
    assert!(std::mem::offset_of!(PromiseDataObjectCom, vtbl_data) == 0);
    assert!(std::mem::offset_of!(PromiseDataObjectCom, vtbl_async) == size_of::<usize>());
};

// SAFETY: `PromiseDataObjectCom` is `#[repr(C)]` with contiguous vtable pointers at slots 0 and 1,
// heap-allocated via `Box::into_raw` with initial refcount 1, and `query_interface` returns exact
// sub-vtable pointers inside `this` without calling `AddRef`. `IUnknown::IID` is answered with the
// canonical slot-0 pointer by `iunknown_vtbl_for_slot`.
unsafe impl ComServer for PromiseDataObjectCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IDataObject::IID {
            // SAFETY: `this` is a valid non-null pointer to a live `PromiseDataObjectCom`.
            Some(unsafe { (&raw mut (*this).vtbl_data).cast::<c_void>() })
        } else if *iid == IDataObjectAsyncCapability::IID {
            // SAFETY: `this` is a valid non-null pointer to a live `PromiseDataObjectCom`.
            Some(unsafe { (&raw mut (*this).vtbl_async).cast::<c_void>() })
        } else {
            None
        }
    }
}

impl PromiseDataObjectCom {
    const VTBL_DATA: IDataObjectVtbl = IDataObjectVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        GetData: Self::get_data,
        GetDataHere: Self::get_data_here,
        QueryGetData: Self::query_get_data,
        GetCanonicalFormatEtc: Self::get_canonical_format_etc,
        SetData: Self::set_data,
        EnumFormatEtc: Self::enum_format_etc,
        DAdvise: Self::d_advise,
        DUnadvise: Self::d_unadvise,
        EnumDAdvise: Self::enum_d_advise,
    };

    const VTBL_ASYNC: IDataObjectAsyncCapabilityVtbl = IDataObjectAsyncCapabilityVtbl {
        base: iunknown_vtbl_for_slot::<Self, 1>(),
        SetAsyncMode: Self::set_async_mode,
        GetAsyncMode: Self::get_async_mode,
        StartOperation: Self::start_operation,
        InOperation: Self::in_operation,
        EndOperation: Self::end_operation,
    };

    fn create(inner: PromiseDataObject) -> ComPtr<IDataObject> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl_data: &Self::VTBL_DATA,
            vtbl_async: &Self::VTBL_ASYNC,
            refs: AtomicU32::new(1),
            inner,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `PromiseDataObjectCom` with `IDataObjectVtbl` at slot 0 and
        // initial refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn get_data(
        this: *mut c_void,
        pformatetcin: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> HResult {
        if this.is_null() || pmedium.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `pmedium` was checked non-null; initialize out-parameter to `TYMED_NULL`.
        unsafe { *pmedium = STGMEDIUM::default() };
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: pointers were checked above and follow the `IDataObject::GetData` contract.
            unsafe { base.inner.get_data(pformatetcin, pmedium) }
        })
    }

    unsafe extern "system" fn get_data_here(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe {
                (base.inner.inner.vtbl().GetDataHere)(
                    base.inner.inner.as_raw(),
                    pformatetc,
                    pmedium,
                )
            }
        })
    }

    unsafe extern "system" fn query_get_data(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: pointer follows the `IDataObject::QueryGetData` contract.
            unsafe { base.inner.query_get_data(pformatetc) }
        })
    }

    unsafe extern "system" fn get_canonical_format_etc(
        this: *mut c_void,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe {
                (base.inner.inner.vtbl().GetCanonicalFormatEtc)(
                    base.inner.inner.as_raw(),
                    pformatectin,
                    pformatetcout,
                )
            }
        })
    }

    unsafe extern "system" fn set_data(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe {
                (base.inner.inner.vtbl().SetData)(
                    base.inner.inner.as_raw(),
                    pformatetc,
                    pmedium,
                    frelease,
                )
            }
        })
    }

    unsafe extern "system" fn enum_format_etc(
        this: *mut c_void,
        dwdirection: u32,
        ppenumformatetc: *mut *mut c_void,
    ) -> HResult {
        if this.is_null() || ppenumformatetc.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `ppenumformatetc` was checked non-null; zero out-pointer before returning error.
        unsafe { *ppenumformatetc = ptr::null_mut() };
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `ppenumformatetc` was validated non-null above.
            unsafe { base.inner.enum_format_etc(dwdirection, ppenumformatetc) }
        })
    }

    unsafe extern "system" fn d_advise(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
        advf: u32,
        padvsink: *mut c_void,
        pdwconnection: *mut u32,
    ) -> HResult {
        if this.is_null() || pdwconnection.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `pdwconnection` was checked non-null; zero out-parameter before forwarding.
        unsafe { *pdwconnection = 0 };
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe {
                (base.inner.inner.vtbl().DAdvise)(
                    base.inner.inner.as_raw(),
                    pformatetc,
                    advf,
                    padvsink,
                    pdwconnection,
                )
            }
        })
    }

    unsafe extern "system" fn d_unadvise(this: *mut c_void, dwconnection: u32) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe { (base.inner.inner.vtbl().DUnadvise)(base.inner.inner.as_raw(), dwconnection) }
        })
    }

    unsafe extern "system" fn enum_d_advise(
        this: *mut c_void,
        ppenumadvise: *mut *mut c_void,
    ) -> HResult {
        if this.is_null() || ppenumadvise.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `ppenumadvise` was checked non-null; zero out-parameter before forwarding.
        unsafe { *ppenumadvise = ptr::null_mut() };
        ffi_guard_hr(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 0 of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: forwarding directly to the owned shell `IDataObject`.
            unsafe {
                (base.inner.inner.vtbl().EnumDAdvise)(base.inner.inner.as_raw(), ppenumadvise)
            }
        })
    }

    unsafe extern "system" fn set_async_mode(this: *mut c_void, fdoopasync: BOOL) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 1 (`IDataObjectAsyncCapability`) of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            base.inner.async_mode.store(fdoopasync != 0, Ordering::Release);
            Ok(())
        })
    }

    unsafe extern "system" fn get_async_mode(this: *mut c_void, pfisopasync: *mut BOOL) -> HResult {
        if this.is_null() || pfisopasync.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 1 (`IDataObjectAsyncCapability`) of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            let enabled = i32::from(base.inner.async_mode.load(Ordering::Acquire));
            // SAFETY: `pfisopasync` was checked non-null.
            unsafe { *pfisopasync = enabled };
            Ok(())
        })
    }

    unsafe extern "system" fn start_operation(
        this: *mut c_void,
        _pbcreserved: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 1 (`IDataObjectAsyncCapability`) of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            base.inner.in_operation.store(true, Ordering::Release);
            Ok(())
        })
    }

    unsafe extern "system" fn in_operation(this: *mut c_void, pfinasyncop: *mut BOOL) -> HResult {
        if this.is_null() || pfinasyncop.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 1 (`IDataObjectAsyncCapability`) of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            let active = i32::from(base.inner.in_operation.load(Ordering::Acquire));
            // SAFETY: `pfinasyncop` was checked non-null.
            unsafe { *pfinasyncop = active };
            Ok(())
        })
    }

    unsafe extern "system" fn end_operation(
        this: *mut c_void,
        _hresult: HResult,
        _pbcreserved: *mut c_void,
        _dweffects: u32,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_or(HResult::E_FAIL, || {
            // SAFETY: `this` is slot 1 (`IDataObjectAsyncCapability`) of a live `PromiseDataObjectCom`.
            let base = unsafe { &*base_from_slot::<Self, 1>(this) };
            base.inner.in_operation.store(false, Ordering::Release);
            base.inner.cleanup_staging();
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "windows_promise_tests.rs"]
mod tests;
