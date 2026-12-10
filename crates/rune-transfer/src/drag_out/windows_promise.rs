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
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use windows::Win32::System::Ole::{OleInitialize, ReleaseStgMedium};
    use windows::Win32::UI::Shell::SHCreateDataObject;
    use windows::core::Interface;

    fn read_stream(stream: &IStream) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let mut read = 0u32;
            // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
            let hr = unsafe { stream.Read(buf.as_mut_ptr().cast(), buf.len() as u32, Some(&mut read)) };
            assert!(hr.is_ok(), "IStream::Read failed: {hr:?}");
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        out
    }

    #[test]
    fn promised_data_object_advertises_descriptors_lazily_and_skips_writer_on_cancel() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = Arc::clone(&calls);
        let p1 = PromisedFile::bytes("../../report.pdf", move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(b"pdf-bytes".to_vec())
        })
        .size_hint(9);
        let p2 = PromisedFile::bytes("report.pdf", || Ok(b"second".to_vec()));

        // SAFETY: in-process COM/OLE data object test (no window or clipboard interaction).
        unsafe {
            OleInitialize(None).ok();
            let inner: IDataObject = SHCreateDataObject(None, None, None).expect("inner");
            let data = wrap_with_promises(inner, vec![p1, p2]);

            let desc_query = FORMATETC {
                cfFormat: file_descriptor_format(),
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            assert_eq!(data.QueryGetData(&desc_query), S_OK);

            let enumerator = data.EnumFormatEtc(DATADIR_GET.0 as u32).expect("enum");
            let mut fmts = Vec::new();
            let mut slot = [FORMATETC::default(); 1];
            let mut fetched = 0u32;
            while enumerator.Next(&mut slot, Some(&mut fetched)) == S_OK && fetched == 1 {
                fmts.push(slot[0].cfFormat);
            }
            assert!(fmts.contains(&file_descriptor_format()));
            assert!(fmts.contains(&file_contents_format()));
            let marker_fmt = rune_promise_marker_format();
            assert_ne!(marker_fmt, 0);
            assert!(!fmts.contains(&marker_fmt));

            let marker_query = FORMATETC {
                cfFormat: marker_fmt,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            assert_eq!(data.QueryGetData(&marker_query), S_OK);
            assert_eq!(
                data.QueryGetData(&FORMATETC { lindex: 0, ..marker_query }),
                DV_E_LINDEX
            );
            assert_eq!(
                data.QueryGetData(&FORMATETC { tymed: TYMED_ISTREAM.0 as u32, ..marker_query }),
                DV_E_TYMED
            );
            let mut marker_stg = data.GetData(&marker_query).expect("marker GetData");
            assert_eq!(marker_stg.tymed, TYMED_HGLOBAL.0 as u32);
            ReleaseStgMedium(&mut marker_stg);

            let plain_shell: IDataObject = SHCreateDataObject(None, None, None).expect("plain");
            assert_ne!(plain_shell.QueryGetData(&marker_query), S_OK);

            let mut stg = data.GetData(&desc_query).expect("FileGroupDescriptorW");
            let h = stg.u.hGlobal.0;
            let ptr = windows_sys::Win32::System::Memory::GlobalLock(h).cast::<u8>();
            assert!(!ptr.is_null());
            let count = u32::from_le_bytes(*(ptr.cast::<[u8; 4]>()));
            assert_eq!(count, 2);
            let mut fd0 = FILEDESCRIPTORW::default();
            let mut fd1 = FILEDESCRIPTORW::default();
            std::ptr::copy_nonoverlapping(
                ptr.add(4),
                (&raw mut fd0).cast::<u8>(),
                size_of::<FILEDESCRIPTORW>(),
            );
            std::ptr::copy_nonoverlapping(
                ptr.add(4 + size_of::<FILEDESCRIPTORW>()),
                (&raw mut fd1).cast::<u8>(),
                size_of::<FILEDESCRIPTORW>(),
            );
            windows_sys::Win32::System::Memory::GlobalUnlock(h);
            ReleaseStgMedium(&mut stg);

            let flags0 = { fd0.dwFlags };
            let size0 = { fd0.nFileSizeLow };
            assert_ne!(flags0 & (FD_FILESIZE.0 as u32), 0);
            assert_eq!(size0, 9);
            let name0_buf = { fd0.cFileName };
            let name1_buf = { fd1.cFileName };
            let n0_len = name0_buf.iter().position(|&u| u == 0).unwrap_or(260);
            let n1_len = name1_buf.iter().position(|&u| u == 0).unwrap_or(260);
            assert_eq!(String::from_utf16_lossy(&name0_buf[..n0_len]), "report.pdf");
            assert_eq!(String::from_utf16_lossy(&name1_buf[..n1_len]), "report (2).pdf");

            drop(data);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0, "hover/cancel must never invoke writer");
    }

    #[test]
    fn promised_data_object_streams_contents_once_and_reports_errors_and_async_state() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_c = Arc::clone(&calls);
        let staged_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
        let path_sink = Arc::clone(&staged_path);
        let ok = PromisedFile::new("hello.txt", move |dest| {
            calls_c.fetch_add(1, Ordering::SeqCst);
            *path_sink.lock().unwrap() = Some(dest.to_path_buf());
            std::fs::write(dest, b"hello windows")
        });
        let err_count = Arc::new(AtomicUsize::new(0));
        let err_count_c = Arc::clone(&err_count);
        let bad = PromisedFile::new("bad.txt", |_| {
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"))
        })
        .on_error(move |_| {
            err_count_c.fetch_add(1, Ordering::SeqCst);
        });

        // SAFETY: in-process COM/OLE data object test.
        unsafe {
            OleInitialize(None).ok();
            let inner: IDataObject = SHCreateDataObject(None, None, None).expect("inner");
            let data = wrap_with_promises(inner, vec![ok, bad]);

            let async_cap: IDataObjectAsyncCapability = data.cast().expect("async capability");
            assert!(async_cap.GetAsyncMode().expect("GetAsyncMode").as_bool());
            assert!(!async_cap.InOperation().expect("InOperation").as_bool());
            async_cap.StartOperation(None).expect("StartOperation");
            assert!(async_cap.InOperation().expect("InOperation").as_bool());

            let q0 = FORMATETC {
                cfFormat: file_contents_format(),
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: 0,
                tymed: TYMED_ISTREAM.0 as u32,
            };
            let mut stg = data.GetData(&q0).expect("GetData lindex 0");
            let stream = stg.u.pstm.as_ref().expect("IStream");
            assert_eq!(read_stream(stream), b"hello windows");
            ReleaseStgMedium(&mut stg);

            // Second GetData reuses the staged file without re-running the writer; keep stg2 open
            // across EndOperation below to verify sharing-violation retry on Drop.
            let mut stg2 = data.GetData(&q0).expect("GetData lindex 0 repeat");
            let stream2 = stg2.u.pstm.as_ref().expect("IStream repeat");
            assert_eq!(read_stream(stream2), b"hello windows");
            assert_eq!(calls.load(Ordering::SeqCst), 1);

            // Failing item returns E_FAIL and invokes on_error once.
            let q1 = FORMATETC { lindex: 1, ..q0 };
            let err = match data.GetData(&q1) {
                Err(err) => err,
                Ok(mut stg) => {
                    ReleaseStgMedium(&mut stg);
                    panic!("failing promise must error");
                }
            };
            assert_eq!(err.code(), E_FAIL);
            assert_eq!(err_count.load(Ordering::SeqCst), 1);

            // Out-of-range lindex returns DV_E_LINDEX.
            let q_oob = FORMATETC { lindex: 2, ..q0 };
            let err_oob = match data.GetData(&q_oob) {
                Err(err) => err,
                Ok(mut stg) => {
                    ReleaseStgMedium(&mut stg);
                    panic!("oob lindex must error");
                }
            };
            assert_eq!(err_oob.code(), DV_E_LINDEX);

            // EndOperation runs while stg2 still holds SHCreateStreamOnFileEx open without
            // FILE_SHARE_DELETE; Drop must retry after ReleaseStgMedium and remove the directory.
            async_cap.EndOperation(S_OK, None, 0).expect("EndOperation");
            assert!(!async_cap.InOperation().expect("InOperation after end").as_bool());
            ReleaseStgMedium(&mut stg2);
            drop(async_cap);
            drop(data);
        }
        let file = staged_path.lock().unwrap().clone().expect("writer recorded staged file");
        assert!(!file.parent().expect("staging dir").exists(), "Drop must remove staging directory");
    }
}