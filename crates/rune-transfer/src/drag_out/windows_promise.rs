//! Lazy OLE virtual-file `IDataObject` wrapper (`CFSTR_FILEDESCRIPTORW` + `CFSTR_FILECONTENTS` +
//! `IDataObjectAsyncCapability`) for [`PromisedFile`] items on Windows.
//!
//! Hover queries (`EnumFormatEtc`, `QueryGetData`, `GetData(FileGroupDescriptorW)`) return only
//! sanitized filenames and optional size hints without invoking any promise writer. A promise's
//! writer executes lazily at most once when the drop target requests `FileContents` (`IStream`)
//! for its item index. Advertising `IDataObjectAsyncCapability` lets Explorer perform the transfer
//! off the UI thread so the app stays responsive during slow downloads.

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{
    DV_E_DVASPECT, DV_E_LINDEX, DV_E_TYMED, E_FAIL, E_INVALIDARG, HGLOBAL, S_OK,
};
use windows::Win32::System::Com::{
    DATADIR_GET, DVASPECT_CONTENT, FORMATETC, IAdviseSink, IBindCtx, IDataObject, IDataObject_Impl,
    IEnumFORMATETC, IEnumSTATDATA, IStream, STGM_READ, STGM_SHARE_DENY_WRITE, STGMEDIUM,
    STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTREAM,
};
use windows::Win32::UI::Shell::{
    FD_ATTRIBUTES, FD_FILESIZE, FD_PROGRESSUI, FD_UNICODE, FILEDESCRIPTORW,
    IDataObjectAsyncCapability, IDataObjectAsyncCapability_Impl, SHCreateStdEnumFmtEtc,
    SHCreateStreamOnFileEx,
};
use windows::core::{BOOL, HRESULT, PCWSTR, Ref, implement};

use super::promise::{PromisedFile, create_staging_dir, unique_promise_names};

const FILE_ATTR_NORMAL: u32 = windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;

pub fn file_descriptor_format() -> u16 {
    static FMT: OnceLock<u16> = OnceLock::new();
    // SAFETY: `wide(...)` returns a NUL-terminated UTF-16 string.
    *FMT.get_or_init(|| unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(
            super::windows::wide("FileGroupDescriptorW").as_ptr(),
        ) as u16
    })
}

pub fn file_contents_format() -> u16 {
    static FMT: OnceLock<u16> = OnceLock::new();
    // SAFETY: `wide(...)` returns a NUL-terminated UTF-16 string.
    *FMT.get_or_init(|| unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(
            super::windows::wide("FileContents").as_ptr(),
        ) as u16
    })
}

/// Private clipboard format advertised only by Rune's `PromiseDataObject` wrapper so Rune's Win32
/// drop target can distinguish mixed `CF_HDROP` + promised-file drags from Windows Shell
/// `IDataObject`s that redundantly synthesize `FileGroupDescriptorW` / `FileContents` alongside
/// `CF_HDROP` for ordinary files on disk.
pub fn rune_promise_marker_format() -> u16 {
    static FMT: OnceLock<u16> = OnceLock::new();
    // SAFETY: `wide(...)` returns a NUL-terminated UTF-16 string.
    *FMT.get_or_init(|| unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(
            super::windows::wide("Rune.PromisedFiles").as_ptr(),
        ) as u16
    })
}

/// Wraps an eager shell `IDataObject` with lazy virtual-file descriptors and streams for
/// `promises`, delegating all other formats (drag image bits, drop descriptions, PNG, text,
/// custom MIME types, and existing local files) to `inner`.
pub(super) fn wrap_with_promises(inner: IDataObject, promises: Vec<PromisedFile>) -> IDataObject {
    let names = unique_promise_names(&promises);
    PromiseDataObject {
        inner,
        promises,
        names,
        staging_dir: Mutex::new(None),
        async_mode: AtomicBool::new(true),
        in_operation: AtomicBool::new(false),
    }
    .into()
}

fn resolve_content_index(lindex: i32, len: usize) -> Result<usize, HRESULT> {
    if lindex == -1 && len == 1 {
        Ok(0)
    } else if lindex >= 0 && (lindex as usize) < len {
        Ok(lindex as usize)
    } else {
        Err(DV_E_LINDEX)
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
        let mut flags = (FD_ATTRIBUTES.0 | FD_PROGRESSUI.0 | FD_UNICODE.0) as u32;
        fd.dwFileAttributes = FILE_ATTR_NORMAL;
        if let Some(size) = promise.size() {
            flags |= FD_FILESIZE.0 as u32;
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

#[implement(IDataObject, IDataObjectAsyncCapability)]
struct PromiseDataObject {
    inner: IDataObject,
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
}

impl Drop for PromiseDataObject {
    fn drop(&mut self) {
        if let Some(dir) = self.staging_dir.get_mut().unwrap_or_else(|e| e.into_inner()).take() {
            std::fs::remove_dir_all(&dir).ok();
        }
    }
}

impl IDataObject_Impl for PromiseDataObject_Impl {
    fn GetData(&self, pformatetcin: *const FORMATETC) -> windows::core::Result<STGMEDIUM> {
        if pformatetcin.is_null() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: caller passed a non-null `FORMATETC` per COM `IDataObject::GetData` contract.
        let fmt = unsafe { &*pformatetcin };
        let desc_fmt = file_descriptor_format();
        let contents_fmt = file_contents_format();
        let marker_fmt = rune_promise_marker_format();

        if marker_fmt != 0 && !self.promises.is_empty() && fmt.cfFormat == marker_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return Err(DV_E_DVASPECT.into());
            }
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if fmt.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(DV_E_TYMED.into());
            }
            let h = super::windows::hglobal(&[])
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            return Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }

        if desc_fmt != 0 && fmt.cfFormat == desc_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return Err(DV_E_DVASPECT.into());
            }
            if fmt.lindex != -1 {
                return Err(DV_E_LINDEX.into());
            }
            if fmt.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return Err(DV_E_TYMED.into());
            }
            let h = build_file_group_descriptor(&self.promises, &self.names)
                .ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            return Ok(STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }

        if contents_fmt != 0 && fmt.cfFormat == contents_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return Err(DV_E_DVASPECT.into());
            }
            if fmt.tymed & (TYMED_ISTREAM.0 as u32) == 0 {
                return Err(DV_E_TYMED.into());
            }
            let idx = resolve_content_index(fmt.lindex, self.promises.len())
                .map_err(windows::core::Error::from)?;
            let path = self
                .materialize_index(idx)
                .map_err(|_| windows::core::Error::from(E_FAIL))?;
            let wide_path = super::windows::wide(&path.to_string_lossy());
            // SAFETY: `wide_path` is a NUL-terminated UTF-16 path to the staged file.
            let stream = unsafe {
                SHCreateStreamOnFileEx(
                    PCWSTR(wide_path.as_ptr()),
                    STGM_READ.0 | STGM_SHARE_DENY_WRITE.0,
                    FILE_ATTR_NORMAL,
                    false,
                    None::<&IStream>,
                )
            }
            .map_err(|_| windows::core::Error::from(E_FAIL))?;
            return Ok(STGMEDIUM {
                tymed: TYMED_ISTREAM.0 as u32,
                u: STGMEDIUM_0 { pstm: ManuallyDrop::new(Some(stream)) },
                pUnkForRelease: ManuallyDrop::new(None),
            });
        }

        // SAFETY: forwarding the validated pointer to the owned shell `IDataObject`.
        unsafe { self.inner.GetData(pformatetcin) }
    }

    fn GetDataHere(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> windows::core::Result<()> {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.GetDataHere(pformatetc, pmedium) }
    }

    fn QueryGetData(&self, pformatetc: *const FORMATETC) -> HRESULT {
        if pformatetc.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: caller passed a non-null `FORMATETC` per COM `IDataObject::QueryGetData`.
        let fmt = unsafe { &*pformatetc };
        let marker_fmt = rune_promise_marker_format();
        if marker_fmt != 0 && !self.promises.is_empty() && fmt.cfFormat == marker_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return DV_E_DVASPECT;
            }
            if fmt.lindex != -1 {
                return DV_E_LINDEX;
            }
            if fmt.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }
        let desc_fmt = file_descriptor_format();
        if desc_fmt != 0 && fmt.cfFormat == desc_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return DV_E_DVASPECT;
            }
            if fmt.lindex != -1 {
                return DV_E_LINDEX;
            }
            if fmt.tymed & (TYMED_HGLOBAL.0 as u32) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }
        let contents_fmt = file_contents_format();
        if contents_fmt != 0 && fmt.cfFormat == contents_fmt {
            if fmt.dwAspect != DVASPECT_CONTENT.0 {
                return DV_E_DVASPECT;
            }
            let valid_index = fmt.lindex == -1
                || (fmt.lindex >= 0 && (fmt.lindex as usize) < self.promises.len());
            if !valid_index {
                return DV_E_LINDEX;
            }
            if fmt.tymed & (TYMED_ISTREAM.0 as u32) == 0 {
                return DV_E_TYMED;
            }
            return S_OK;
        }
        // SAFETY: forwarding the validated pointer to the owned shell `IDataObject`.
        unsafe { self.inner.QueryGetData(pformatetc) }
    }

    fn GetCanonicalFormatEtc(
        &self,
        pformatectin: *const FORMATETC,
        pformatetcout: *mut FORMATETC,
    ) -> HRESULT {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.GetCanonicalFormatEtc(pformatectin, pformatetcout) }
    }

    fn SetData(
        &self,
        pformatetc: *const FORMATETC,
        pmedium: *const STGMEDIUM,
        frelease: BOOL,
    ) -> windows::core::Result<()> {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.SetData(pformatetc, pmedium, frelease.as_bool()) }
    }

    fn EnumFormatEtc(&self, dwdirection: u32) -> windows::core::Result<IEnumFORMATETC> {
        if dwdirection != DATADIR_GET.0 as u32 {
            // SAFETY: forwarding non-GET directions to the owned shell `IDataObject`.
            return unsafe { self.inner.EnumFormatEtc(dwdirection) };
        }
        let desc_fmt = file_descriptor_format();
        let contents_fmt = file_contents_format();
        let marker_fmt = rune_promise_marker_format();
        let mut formats = vec![
            FORMATETC {
                cfFormat: desc_fmt,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            },
            FORMATETC {
                cfFormat: contents_fmt,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_ISTREAM.0 as u32,
            },
        ];
        // SAFETY: enumerating the owned shell `IDataObject` formats to merge them cleanly.
        if let Ok(inner_enum) = unsafe { self.inner.EnumFormatEtc(dwdirection) } {
            let mut slot = [FORMATETC::default(); 1];
            let mut fetched = 0u32;
            // SAFETY: `slot` is valid for 1 entry and `fetched` is a live local `u32`.
            while unsafe { inner_enum.Next(&mut slot, Some(&mut fetched)) } == S_OK && fetched == 1 {
                if slot[0].cfFormat != desc_fmt
                    && slot[0].cfFormat != contents_fmt
                    && (marker_fmt == 0 || slot[0].cfFormat != marker_fmt)
                {
                    formats.push(slot[0]);
                }
            }
        }
        // SAFETY: `formats` is a valid slice of `FORMATETC` values copied by the shell helper.
        unsafe { SHCreateStdEnumFmtEtc(&formats) }
    }

    fn DAdvise(
        &self,
        pformatetc: *const FORMATETC,
        advf: u32,
        padvsink: Ref<IAdviseSink>,
    ) -> windows::core::Result<u32> {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.DAdvise(pformatetc, advf, padvsink.as_ref()) }
    }

    fn DUnadvise(&self, dwconnection: u32) -> windows::core::Result<()> {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.DUnadvise(dwconnection) }
    }

    fn EnumDAdvise(&self) -> windows::core::Result<IEnumSTATDATA> {
        // SAFETY: forwarding directly to the owned shell `IDataObject`.
        unsafe { self.inner.EnumDAdvise() }
    }
}

impl IDataObjectAsyncCapability_Impl for PromiseDataObject_Impl {
    fn SetAsyncMode(&self, fdoopasync: BOOL) -> windows::core::Result<()> {
        self.async_mode.store(fdoopasync.as_bool(), Ordering::Release);
        Ok(())
    }

    fn GetAsyncMode(&self) -> windows::core::Result<BOOL> {
        Ok(BOOL::from(self.async_mode.load(Ordering::Acquire)))
    }

    fn StartOperation(&self, _pbcreserved: Ref<IBindCtx>) -> windows::core::Result<()> {
        self.in_operation.store(true, Ordering::Release);
        Ok(())
    }

    fn InOperation(&self) -> windows::core::Result<BOOL> {
        Ok(BOOL::from(self.in_operation.load(Ordering::Acquire)))
    }

    fn EndOperation(
        &self,
        _hresult: HRESULT,
        _pbcreserved: Ref<IBindCtx>,
        _dweffects: u32,
    ) -> windows::core::Result<()> {
        self.in_operation.store(false, Ordering::Release);
        self.cleanup_staging();
        Ok(())
    }
}

#[cfg(test)]
#[path = "windows_promise_tests.rs"]
mod tests;
