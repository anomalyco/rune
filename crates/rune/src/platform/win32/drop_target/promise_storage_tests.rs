#![allow(unsafe_code)]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use rune_core::com::ole::{IDataObject, IDataObjectVtbl, IStorage, IStorageVtbl, IStream};
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, ffi_guard,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::Foundation::{
    DV_E_DVASPECT, DV_E_FORMATETC, DV_E_LINDEX, DV_E_TYMED, FILETIME, HGLOBAL, POINTL,
};
use rune_win32::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use rune_win32::Win32::System::Com::StructuredStorage::{StgCreateDocfile, StgOpenStorage};
use rune_win32::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, STATSTG, STGC_DEFAULT, STGM, STGM_FAILIFTHERE, STGM_READ,
    STGM_READWRITE, STGM_SHARE_EXCLUSIVE, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL, TYMED_ISTORAGE,
};
use rune_win32::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use rune_win32::Win32::System::Ole::{
    CF_UNICODETEXT, DROPEFFECT_COPY, OleInitialize,
};
use rune_win32::core::{BOOL, PCWSTR};

use crate::platform::win32::win_com::shell::{DropTargetTestExt, IDropTarget, stream_read};
use crate::window::FileStep;
use rune_transfer::drag_out::windows_promise::{file_contents_format, file_descriptor_format};

use super::{
    MessageWindow, Target, TempTestDir, cleanup_parent_dir, install_hwnd, push_descriptor,
    rune_drops_has_file_named, take_hwnd,
};

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const OUTLOOK_ROW_TEXT: &str = "Von\tBetreff\tErhalten\tGröße\tKategorien";

enum StorageSource {
    Real(ComPtr<IStorage>),
    Null,
    FailingCopyTo,
}

#[repr(C)]
struct StorageDataObject {
    vtbl: *const IDataObjectVtbl,
    refs: AtomicU32,
    desc_bytes: Vec<u8>,
    text_utf16_bytes: Vec<u8>,
    source: StorageSource,
    contents_get_data_calls: Arc<AtomicUsize>,
}

// SAFETY: `#[repr(C)]` with slot-0 `IDataObjectVtbl`, heap-boxed with refcount 1 (STA test only).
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
        GetCanonicalFormatEtc: Self::get_canonical_format_etc,
        SetData: Self::set_data,
        EnumFormatEtc: Self::enum_format_etc,
        DAdvise: Self::dadvise,
        DUnadvise: Self::dunadvise,
        EnumDAdvise: Self::enum_dadvise,
    };

    fn create(
        file_name: &str,
        text: &str,
        source: StorageSource,
        contents_get_data_calls: Arc<AtomicUsize>,
    ) -> ComPtr<IDataObject> {
        let mut desc_bytes = 1u32.to_le_bytes().to_vec();
        push_descriptor(&mut desc_bytes, file_name, FILE_ATTRIBUTE_NORMAL, None);
        let text_utf16_bytes: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            desc_bytes,
            text_utf16_bytes,
            source,
            contents_get_data_calls,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null boxed `StorageDataObject` with slot-0 `IDataObjectVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    fn validate_format(fmt: &FORMATETC) -> Result<FormatKind, HResult> {
        if fmt.dwAspect != DVASPECT_CONTENT {
            return Err(HResult(DV_E_DVASPECT));
        }
        if fmt.cfFormat == file_descriptor_format() {
            if fmt.lindex != -1 {
                return Err(HResult(DV_E_LINDEX));
            }
            if fmt.tymed & (TYMED_HGLOBAL as u32) == 0 {
                return Err(HResult(DV_E_TYMED));
            }
            Ok(FormatKind::Descriptor)
        } else if fmt.cfFormat == file_contents_format() {
            if fmt.lindex != 0 && fmt.lindex != -1 {
                return Err(HResult(DV_E_LINDEX));
            }
            if fmt.tymed & (TYMED_ISTORAGE as u32) == 0 {
                return Err(HResult(DV_E_TYMED));
            }
            Ok(FormatKind::Contents)
        } else if fmt.cfFormat == CF_UNICODETEXT {
            if fmt.lindex != -1 {
                return Err(HResult(DV_E_LINDEX));
            }
            if fmt.tymed & (TYMED_HGLOBAL as u32) == 0 {
                return Err(HResult(DV_E_TYMED));
            }
            Ok(FormatKind::UnicodeText)
        } else {
            Err(HResult(DV_E_FORMATETC))
        }
    }

    unsafe extern "system" fn query_get_data(
        this: *mut c_void,
        pformatetc: *const FORMATETC,
    ) -> HResult {
        if this.is_null() || pformatetc.is_null() {
            return HResult::E_POINTER;
        }
        // SAFETY: `pformatetc` is non-null and valid for this COM call.
        let fmt = unsafe { &*pformatetc };
        match Self::validate_format(fmt) {
            Ok(_) => HResult::S_OK,
            Err(hr) => hr,
        }
    }

    unsafe extern "system" fn get_data(
        this: *mut c_void,
        pformatetcin: *const FORMATETC,
        pmedium: *mut STGMEDIUM,
    ) -> HResult {
        if this.is_null() || pformatetcin.is_null() || pmedium.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            // SAFETY: `this` is slot 0 of a live `StorageDataObject`; pointers are non-null.
            let me = unsafe { &*base_from_slot::<Self, 0>(this) };
            // SAFETY: `pformatetcin` is valid for this COM call.
            let fmt = unsafe { &*pformatetcin };
            let kind = Self::validate_format(fmt)?;
            let medium = match kind {
                FormatKind::Descriptor => STGMEDIUM {
                    tymed: TYMED_HGLOBAL as u32,
                    u: STGMEDIUM_0 { hGlobal: alloc_hglobal(&me.desc_bytes) },
                    pUnkForRelease: ptr::null_mut(),
                },
                FormatKind::UnicodeText => STGMEDIUM {
                    tymed: TYMED_HGLOBAL as u32,
                    u: STGMEDIUM_0 { hGlobal: alloc_hglobal(&me.text_utf16_bytes) },
                    pUnkForRelease: ptr::null_mut(),
                },
                FormatKind::Contents => {
                    me.contents_get_data_calls.fetch_add(1, Ordering::SeqCst);
                    let pstg = match &me.source {
                        StorageSource::Real(stg) => stg.clone().into_raw(),
                        StorageSource::Null => ptr::null_mut(),
                        StorageSource::FailingCopyTo => FailingStorage::create().into_raw(),
                    };
                    STGMEDIUM {
                        tymed: TYMED_ISTORAGE as u32,
                        u: STGMEDIUM_0 { pstg },
                        pUnkForRelease: ptr::null_mut(),
                    }
                }
            };
            // SAFETY: `pmedium` is caller-owned writable out storage.
            unsafe { pmedium.write(medium) };
            Ok(())
        })
    }

    unsafe extern "system" fn get_data_here(
        _: *mut c_void,
        _: *const FORMATETC,
        _: *mut STGMEDIUM,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn get_canonical_format_etc(
        _: *mut c_void,
        _: *const FORMATETC,
        _: *mut FORMATETC,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn set_data(
        _: *mut c_void,
        _: *const FORMATETC,
        _: *const STGMEDIUM,
        _: BOOL,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn enum_format_etc(
        _: *mut c_void,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn dadvise(
        _: *mut c_void,
        _: *const FORMATETC,
        _: u32,
        _: *mut c_void,
        _: *mut u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn dunadvise(_: *mut c_void, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn enum_dadvise(_: *mut c_void, _: *mut *mut c_void) -> HResult {
        HResult::E_NOTIMPL
    }
}

enum FormatKind {
    Descriptor,
    Contents,
    UnicodeText,
}

#[repr(C)]
struct FailingStorage {
    vtbl: *const IStorageVtbl,
    refs: AtomicU32,
}

// SAFETY: `#[repr(C)]` with slot-0 `IStorageVtbl`, heap-boxed with refcount 1 (STA test only).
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
        CreateStream: Self::stub_create_stream,
        OpenStream: Self::stub_open_stream,
        CreateStorage: Self::stub_create_storage,
        OpenStorage: Self::stub_open_storage,
        CopyTo: Self::copy_to,
        MoveElementTo: Self::stub_move_element_to,
        Commit: Self::stub_commit,
        Revert: Self::stub_revert,
        EnumElements: Self::stub_enum_elements,
        DestroyElement: Self::stub_destroy_element,
        RenameElement: Self::stub_rename_element,
        SetElementTimes: Self::stub_set_element_times,
        SetClass: Self::stub_set_class,
        SetStateBits: Self::stub_set_state_bits,
        Stat: Self::stub_stat,
    };

    fn create() -> ComPtr<IStorage> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
        }))
        .cast::<c_void>();
        // SAFETY: Non-null boxed `FailingStorage` with slot-0 `IStorageVtbl` and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn copy_to(
        _: *mut c_void,
        _: u32,
        _: *const Guid,
        _: *const *const u16,
        _: *mut c_void,
    ) -> HResult {
        HResult::E_FAIL
    }

    unsafe extern "system" fn stub_create_stream(
        _: *mut c_void,
        _: PCWSTR,
        _: STGM,
        _: u32,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_open_stream(
        _: *mut c_void,
        _: PCWSTR,
        _: *mut c_void,
        _: STGM,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_create_storage(
        _: *mut c_void,
        _: PCWSTR,
        _: STGM,
        _: u32,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_open_storage(
        _: *mut c_void,
        _: PCWSTR,
        _: *mut c_void,
        _: STGM,
        _: *const *const u16,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_move_element_to(
        _: *mut c_void,
        _: PCWSTR,
        _: *mut c_void,
        _: PCWSTR,
        _: u32,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_commit(_: *mut c_void, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_revert(_: *mut c_void) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_enum_elements(
        _: *mut c_void,
        _: u32,
        _: *mut c_void,
        _: u32,
        _: *mut *mut c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_destroy_element(_: *mut c_void, _: PCWSTR) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_rename_element(
        _: *mut c_void,
        _: PCWSTR,
        _: PCWSTR,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_set_element_times(
        _: *mut c_void,
        _: PCWSTR,
        _: *const FILETIME,
        _: *const FILETIME,
        _: *const FILETIME,
    ) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_set_class(_: *mut c_void, _: *const Guid) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_set_state_bits(_: *mut c_void, _: u32, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
    unsafe extern "system" fn stub_stat(_: *mut c_void, _: *mut STATSTG, _: u32) -> HResult {
        HResult::E_NOTIMPL
    }
}

fn alloc_hglobal(bytes: &[u8]) -> HGLOBAL {
    // SAFETY: allocates a movable HGLOBAL and initializes it with `bytes`.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        assert!(!h.is_null(), "GlobalAlloc failed");
        let ptr = GlobalLock(h);
        assert!(!ptr.is_null(), "GlobalLock failed");
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
        }
        GlobalUnlock(h);
        h
    }
}

fn create_sample_ole2_storage(path: &Path, stream_name: &str, payload: &[u8]) -> ComPtr<IStorage> {
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let wide_stream: Vec<u16> = stream_name.encode_utf16().chain([0]).collect();
    let mode = STGM_FAILIFTHERE | STGM_READWRITE | STGM_SHARE_EXCLUSIVE;
    // SAFETY: creates a compound docfile at `path` and writes one named stream into it.
    unsafe {
        let mut raw_stg = ptr::null_mut();
        let hr = HResult(StgCreateDocfile(wide_path.as_ptr(), mode, 0, &mut raw_stg));
        assert!(hr.is_ok(), "StgCreateDocfile failed: {hr:?}");
        let stg = ComPtr::<IStorage>::from_raw(raw_stg).expect("non-null IStorage");

        let mut raw_stm = ptr::null_mut();
        let hr = (stg.vtbl().CreateStream)(
            stg.as_raw(),
            wide_stream.as_ptr(),
            mode,
            0,
            0,
            &mut raw_stm,
        );
        assert!(hr.is_ok(), "IStorage::CreateStream failed: {hr:?}");
        let stm = ComPtr::<IStream>::from_raw(raw_stm).expect("non-null IStream");

        let mut written = 0u32;
        let hr = (stm.vtbl().base.Write)(
            stm.as_raw(),
            payload.as_ptr().cast(),
            payload.len() as u32,
            &mut written,
        );
        assert!(hr.is_ok(), "IStream::Write failed: {hr:?}");
        assert_eq!(written as usize, payload.len());
        drop(stm);

        let hr = (stg.vtbl().Commit)(stg.as_raw(), STGC_DEFAULT as u32);
        assert!(hr.is_ok(), "IStorage::Commit failed: {hr:?}");
        stg
    }
}

fn read_ole2_stream(path: &Path, stream_name: &str) -> Vec<u8> {
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let wide_stream: Vec<u16> = stream_name.encode_utf16().chain([0]).collect();
    let mode = STGM_READ | STGM_SHARE_EXCLUSIVE;
    // SAFETY: opens the materialized compound docfile read-only and drains `stream_name`.
    unsafe {
        let mut raw_stg = ptr::null_mut();
        let hr = HResult(StgOpenStorage(
            wide_path.as_ptr(),
            ptr::null_mut(),
            mode,
            ptr::null(),
            0,
            &mut raw_stg,
        ));
        assert!(hr.is_ok(), "StgOpenStorage failed: {hr:?}");
        let stg = ComPtr::<IStorage>::from_raw(raw_stg).expect("non-null IStorage");

        let mut raw_stm = ptr::null_mut();
        let hr = (stg.vtbl().OpenStream)(
            stg.as_raw(),
            wide_stream.as_ptr(),
            ptr::null_mut(),
            mode,
            0,
            &mut raw_stm,
        );
        assert!(hr.is_ok(), "IStorage::OpenStream failed: {hr:?}");
        let stm = ComPtr::<IStream>::from_raw(raw_stm).expect("non-null IStream");

        let mut out = Vec::new();
        let mut chunk = [0u8; 256];
        loop {
            let (hr, n) = stream_read(&stm, &mut chunk);
            assert!(hr.is_ok(), "IStream::Read failed: {hr:?}");
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n as usize]);
            if hr == HResult::S_FALSE {
                break;
            }
        }
        out
    }
}

#[test]
fn tymed_istorage_hover_and_cancel_stay_lazy_without_get_data() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let calls = Arc::new(AtomicUsize::new(0));
    let data = StorageDataObject::create(
        "Quarterly Update.msg",
        OUTLOOK_ROW_TEXT,
        StorageSource::Null,
        Arc::clone(&calls),
    );

    // SAFETY: in-process STA COM calls on live test `IDataObject` and `IDropTarget`.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, 0, POINTL { x: 10, y: 12 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "DragEnter must not call GetData(FileContents)");
        match take_hwnd(win.key()).as_slice() {
            [FileStep::EnterFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 1);
                assert_eq!(paths[0].to_string_lossy(), "Quarterly Update.msg");
            }
            other => panic!("expected EnterFilesAndTextWith for TYMED_ISTORAGE hover, got {other:?}"),
        }

        let mut eff = DROPEFFECT_COPY;
        target
            .DragOver(0, POINTL { x: 14, y: 18 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 0, "DragOver must not call GetData(FileContents)");

        target.DragLeave().unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 0, "DragLeave must not call GetData(FileContents)");
        assert!(matches!(take_hwnd(win.key()).last(), Some(FileStep::Leave)));
    }

    drop(guard);
}

#[test]
fn tymed_istorage_drop_materializes_ole2_msg_and_emits_drop_files_and_text() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let tmp = TempTestDir::new("istorage-msg");
    let src_path = tmp.0.join("source.msg");
    let stream_name = "__substg1.0_0037001F";
    let payload = b"Classic Outlook subject payload";
    let src_stg = create_sample_ole2_storage(&src_path, stream_name, payload);

    let calls = Arc::new(AtomicUsize::new(0));
    let data = StorageDataObject::create(
        "Re: Launch.msg",
        OUTLOOK_ROW_TEXT,
        StorageSource::Real(src_stg),
        Arc::clone(&calls),
    );

    // SAFETY: in-process STA COM calls on live test `IDataObject` and `IDropTarget`.
    let (dropped_paths, dropped_text) = unsafe {
        let _ = OleInitialize(ptr::null());
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, 0, POINTL { x: 20, y: 24 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let _ = take_hwnd(win.key());

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, 0, POINTL { x: 20, y: 24 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "Drop must fetch FileContents exactly once");
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropFilesAndTextWith { paths, text, .. }] => (paths.clone(), text.clone()),
            other => panic!("expected DropFilesAndTextWith for TYMED_ISTORAGE drop, got {other:?}"),
        }
    };

    assert_eq!(dropped_text, OUTLOOK_ROW_TEXT);
    assert_eq!(dropped_paths.len(), 1);
    assert!(
        dropped_paths[0]
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("msg")),
        "expected .msg extension, got {:?}",
        dropped_paths[0]
    );
    let raw_bytes = std::fs::read(&dropped_paths[0]).expect("read materialized .msg");
    assert!(
        raw_bytes.starts_with(&OLE2_MAGIC),
        "materialized .msg must be a valid OLE2 compound file"
    );
    assert_eq!(read_ole2_stream(&dropped_paths[0], stream_name), payload);

    cleanup_parent_dir(&dropped_paths);
    drop(data);
    drop(guard);
}

#[test]
fn tymed_istorage_null_pointer_falls_back_to_text_without_leaving_files() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let msg_name = format!("null-storage-{}.msg", std::process::id());
    let calls = Arc::new(AtomicUsize::new(0));
    let data = StorageDataObject::create(
        &msg_name,
        OUTLOOK_ROW_TEXT,
        StorageSource::Null,
        Arc::clone(&calls),
    );

    // SAFETY: in-process STA COM calls on live test `IDataObject` and `IDropTarget`.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, 0, POINTL { x: 5, y: 6 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropTextWith { text, .. }] => assert_eq!(text, OUTLOOK_ROW_TEXT),
            other => panic!("expected DropTextWith fallback on null IStorage, got {other:?}"),
        }
    }

    assert!(!rune_drops_has_file_named(&msg_name));
    drop(guard);
}

#[test]
fn tymed_istorage_copy_to_failure_cleans_up_partial_file_and_falls_back_to_text() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: win.key(), token: guard.token }.into_com();
    let msg_name = format!("failing-copyto-{}.msg", std::process::id());
    let calls = Arc::new(AtomicUsize::new(0));
    let data = StorageDataObject::create(
        &msg_name,
        OUTLOOK_ROW_TEXT,
        StorageSource::FailingCopyTo,
        Arc::clone(&calls),
    );

    // SAFETY: in-process STA COM calls on live test `IDataObject` and `IDropTarget`.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, 0, POINTL { x: 7, y: 8 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropTextWith { text, .. }] => assert_eq!(text, OUTLOOK_ROW_TEXT),
            other => panic!("expected DropTextWith fallback on failing CopyTo, got {other:?}"),
        }
    }

    assert!(
        !rune_drops_has_file_named(&msg_name),
        "partial .msg file must be closed and removed when IStorage::CopyTo fails"
    );
    drop(guard);
}
