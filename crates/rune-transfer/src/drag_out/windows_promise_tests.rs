use super::*;
use super::super::ole_com::{IDropSource, create_shell_data_object};
use rune_core::com::IUnknown;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use rune_win32::Win32::Foundation::TRUE;
use rune_win32::Win32::System::Ole::{OleInitialize, ReleaseStgMedium};

fn read_stream(stream: &ComPtr<IStream>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let mut read = 0u32;
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
        let hr = unsafe {
            (stream.vtbl().base.Read)(
                stream.as_raw(),
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut read,
            )
        };
        assert!(hr.is_ok(), "IStream::Read failed: {hr:?}");
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
    }
    out
}

unsafe fn get_data(data: &ComPtr<IDataObject>, fmt: &FORMATETC) -> Result<STGMEDIUM, HResult> {
    let mut stg = STGMEDIUM::default();
    // SAFETY: caller ensures `data` is a live `IDataObject`.
    let hr = unsafe { (data.vtbl().GetData)(data.as_raw(), fmt, &mut stg) };
    if hr.is_ok() { Ok(stg) } else { Err(hr) }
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
        let _ = OleInitialize(ptr::null());
        let inner = create_shell_data_object(ptr::null(), &[]).expect("inner");
        let data = wrap_with_promises(inner, vec![p1, p2]);

        let desc_query = FORMATETC {
            cfFormat: file_descriptor_format(),
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        };
        assert_eq!((data.vtbl().QueryGetData)(data.as_raw(), &desc_query), HResult::S_OK);

        let mut enum_raw: *mut c_void = ptr::null_mut();
        assert_eq!(
            (data.vtbl().EnumFormatEtc)(data.as_raw(), DATADIR_GET as u32, &mut enum_raw),
            HResult::S_OK,
        );
        let enumerator = ComPtr::<IEnumFORMATETC>::from_raw(enum_raw).expect("enum");
        let mut fmts = Vec::new();
        let mut slot = FORMATETC::default();
        let mut fetched = 0u32;
        while (enumerator.vtbl().Next)(enumerator.as_raw(), 1, &mut slot, &mut fetched)
            == HResult::S_OK
            && fetched == 1
        {
            fmts.push(slot.cfFormat);
            fetched = 0;
        }
        assert!(fmts.contains(&file_descriptor_format()));
        assert!(fmts.contains(&file_contents_format()));
        let marker_fmt = rune_promise_marker_format();
        assert_ne!(marker_fmt, 0);
        assert!(!fmts.contains(&marker_fmt));

        let marker_query = FORMATETC {
            cfFormat: marker_fmt,
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        };
        assert_eq!((data.vtbl().QueryGetData)(data.as_raw(), &marker_query), HResult::S_OK);
        assert_eq!(
            (data.vtbl().QueryGetData)(data.as_raw(), &FORMATETC { lindex: 0, ..marker_query }),
            HResult(DV_E_LINDEX),
        );
        assert_eq!(
            (data.vtbl().QueryGetData)(
                data.as_raw(),
                &FORMATETC { tymed: TYMED_ISTREAM as u32, ..marker_query },
            ),
            HResult(DV_E_TYMED),
        );
        let mut marker_stg = get_data(&data, &marker_query).expect("marker GetData");
        assert_eq!(marker_stg.tymed, TYMED_HGLOBAL as u32);
        ReleaseStgMedium(&mut marker_stg);

        let plain_shell = create_shell_data_object(ptr::null(), &[]).expect("plain");
        assert_ne!((plain_shell.vtbl().QueryGetData)(plain_shell.as_raw(), &marker_query), HResult::S_OK);

        let mut stg = get_data(&data, &desc_query).expect("FileGroupDescriptorW");
        let h = stg.u.hGlobal;
        let ptr = rune_win32::Win32::System::Memory::GlobalLock(h).cast::<u8>();
        assert!(!ptr.is_null());
        let count = u32::from_le_bytes(*(ptr.cast::<[u8; 4]>()));
        assert_eq!(count, 2);
        let mut fd0 = FILEDESCRIPTORW::default();
        let mut fd1 = FILEDESCRIPTORW::default();
        ptr::copy_nonoverlapping(
            ptr.add(4),
            (&raw mut fd0).cast::<u8>(),
            size_of::<FILEDESCRIPTORW>(),
        );
        ptr::copy_nonoverlapping(
            ptr.add(4 + size_of::<FILEDESCRIPTORW>()),
            (&raw mut fd1).cast::<u8>(),
            size_of::<FILEDESCRIPTORW>(),
        );
        rune_win32::Win32::System::Memory::GlobalUnlock(h);
        ReleaseStgMedium(&mut stg);

        let flags0 = { fd0.dwFlags };
        let size0 = { fd0.nFileSizeLow };
        assert_ne!(flags0 & (FD_FILESIZE as u32), 0);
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
        let _ = OleInitialize(ptr::null());
        let inner = create_shell_data_object(ptr::null(), &[]).expect("inner");
        let data = wrap_with_promises(inner, vec![ok, bad]);

        let async_cap = data.cast::<IDataObjectAsyncCapability>().expect("async capability");
        let mut is_async: BOOL = FALSE;
        assert_eq!((async_cap.vtbl().GetAsyncMode)(async_cap.as_raw(), &mut is_async), HResult::S_OK);
        assert_ne!(is_async, 0);
        let mut in_op: BOOL = TRUE;
        assert_eq!((async_cap.vtbl().InOperation)(async_cap.as_raw(), &mut in_op), HResult::S_OK);
        assert_eq!(in_op, 0);
        assert_eq!((async_cap.vtbl().StartOperation)(async_cap.as_raw(), ptr::null_mut()), HResult::S_OK);
        assert_eq!((async_cap.vtbl().InOperation)(async_cap.as_raw(), &mut in_op), HResult::S_OK);
        assert_ne!(in_op, 0);

        let q0 = FORMATETC {
            cfFormat: file_contents_format(),
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: 0,
            tymed: TYMED_ISTREAM as u32,
        };
        let mut stg = get_data(&data, &q0).expect("GetData lindex 0");
        assert_eq!(stg.tymed, TYMED_ISTREAM as u32);
        let stream = ComPtr::<IStream>::from_raw_add_ref(stg.u.pstm).expect("IStream");
        assert_eq!(read_stream(&stream), b"hello windows");
        drop(stream);
        ReleaseStgMedium(&mut stg);

        // Second GetData reuses the staged file without re-running the writer; keep stg2 open
        // across EndOperation below to verify sharing-violation retry on Drop.
        let mut stg2 = get_data(&data, &q0).expect("GetData lindex 0 repeat");
        let stream2 = ComPtr::<IStream>::from_raw_add_ref(stg2.u.pstm).expect("IStream repeat");
        assert_eq!(read_stream(&stream2), b"hello windows");
        drop(stream2);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Failing item returns E_FAIL and invokes on_error once.
        let q1 = FORMATETC { lindex: 1, ..q0 };
        let err = match get_data(&data, &q1) {
            Err(err) => err,
            Ok(mut stg) => {
                ReleaseStgMedium(&mut stg);
                panic!("failing promise must error");
            }
        };
        assert_eq!(err, HResult::E_FAIL);
        assert_eq!(err_count.load(Ordering::SeqCst), 1);

        // Out-of-range lindex returns DV_E_LINDEX.
        let q_oob = FORMATETC { lindex: 2, ..q0 };
        let err_oob = match get_data(&data, &q_oob) {
            Err(err) => err,
            Ok(mut stg) => {
                ReleaseStgMedium(&mut stg);
                panic!("oob lindex must error");
            }
        };
        assert_eq!(err_oob, HResult(DV_E_LINDEX));

        // EndOperation runs while stg2 still holds SHCreateStreamOnFileEx open without
        // FILE_SHARE_DELETE; Drop must retry after ReleaseStgMedium and remove the directory.
        assert_eq!(
            (async_cap.vtbl().EndOperation)(async_cap.as_raw(), HResult::S_OK, ptr::null_mut(), 0),
            HResult::S_OK,
        );
        assert_eq!((async_cap.vtbl().InOperation)(async_cap.as_raw(), &mut in_op), HResult::S_OK);
        assert_eq!(in_op, 0);
        ReleaseStgMedium(&mut stg2);
        drop(async_cap);
        drop(data);
    }
    let file = staged_path.lock().unwrap().clone().expect("writer recorded staged file");
    assert!(!file.parent().expect("staging dir").exists(), "Drop must remove staging directory");
}

#[test]
fn promise_data_object_com_identity_refcount_and_null_pointer_guards() {
    let probe = Arc::new(());
    let probe_c = Arc::clone(&probe);
    let promised = PromisedFile::bytes("keep.txt", move || {
        let _ = &probe_c;
        Ok(b"ok".to_vec())
    });

    // SAFETY: in-process COM/OLE test exercising both vtable slots on `PromiseDataObjectCom`.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let inner = create_shell_data_object(ptr::null(), &[]).expect("inner");
        let data = wrap_with_promises(inner, vec![promised]);
        assert_eq!(Arc::strong_count(&probe), 2);

        let async_cap = data
            .query_interface::<IDataObjectAsyncCapability>()
            .expect("QI IDataObjectAsyncCapability");
        assert_ne!(
            async_cap.as_raw(),
            data.as_raw(),
            "secondary interface must use its distinct slot-1 vtable pointer",
        );
        assert_eq!(async_cap.as_raw().addr() - data.as_raw().addr(), size_of::<usize>());

        // COM Identity Law: QI(IUnknown) from either slot returns the canonical slot-0 pointer.
        let unk0 = data.query_interface::<IUnknown>().expect("QI IUnknown from slot 0");
        let unk1 = async_cap.query_interface::<IUnknown>().expect("QI IUnknown from slot 1");
        assert_eq!(unk0.as_raw(), data.as_raw());
        assert_eq!(unk1.as_raw(), data.as_raw());

        // Symmetry: QI(IDataObject) from slot 1 returns slot 0.
        let data_back = async_cap.query_interface::<IDataObject>().expect("QI IDataObject from slot 1");
        assert_eq!(data_back.as_raw(), data.as_raw());

        // Unsupported interface returns E_NOINTERFACE and zeroes *ppv.
        assert_eq!(data.query_interface::<IDropSource>().unwrap_err(), HResult::E_NOINTERFACE);
        assert_eq!(async_cap.query_interface::<IDropSource>().unwrap_err(), HResult::E_NOINTERFACE);
        let mut out = ptr::without_provenance_mut::<c_void>(1);
        let bogus = Guid::from_u128(0xdeadbeef_0000_0000_0000_000000000002);
        assert_eq!(
            (async_cap.vtbl().base.QueryInterface)(async_cap.as_raw(), &bogus, &mut out),
            HResult::E_NOINTERFACE,
        );
        assert!(out.is_null());
        assert_eq!(
            (data.vtbl().base.QueryInterface)(data.as_raw(), &IUnknown::IID, ptr::null_mut()),
            HResult::E_POINTER,
        );

        // SetAsyncMode round-trips through slot 1.
        assert_eq!((async_cap.vtbl().SetAsyncMode)(async_cap.as_raw(), FALSE), HResult::S_OK);
        let mut mode: BOOL = TRUE;
        assert_eq!((async_cap.vtbl().GetAsyncMode)(async_cap.as_raw(), &mut mode), HResult::S_OK);
        assert_eq!(mode, FALSE);
        assert_eq!((async_cap.vtbl().SetAsyncMode)(async_cap.as_raw(), TRUE), HResult::S_OK);
        assert_eq!((async_cap.vtbl().GetAsyncMode)(async_cap.as_raw(), &mut mode), HResult::S_OK);
        assert_eq!(mode, TRUE);

        // Null pointer guards on both vtables.
        let mut stg = STGMEDIUM::default();
        assert_eq!((data.vtbl().GetData)(data.as_raw(), ptr::null(), &mut stg), HResult::E_INVALIDARG);
        assert_eq!((data.vtbl().GetData)(data.as_raw(), ptr::null(), ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((data.vtbl().QueryGetData)(data.as_raw(), ptr::null()), HResult::E_INVALIDARG);
        assert_eq!((data.vtbl().EnumFormatEtc)(data.as_raw(), DATADIR_GET as u32, ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((data.vtbl().DAdvise)(data.as_raw(), ptr::null(), 0, ptr::null_mut(), ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((data.vtbl().EnumDAdvise)(data.as_raw(), ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((async_cap.vtbl().GetAsyncMode)(async_cap.as_raw(), ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((async_cap.vtbl().InOperation)(async_cap.as_raw(), ptr::null_mut()), HResult::E_POINTER);
        assert_eq!((async_cap.vtbl().SetAsyncMode)(ptr::null_mut(), TRUE), HResult::E_POINTER);

        // Shared atomic refcount across slot 0 and slot 1 (currently 5 live pointers).
        assert_eq!((async_cap.vtbl().base.AddRef)(async_cap.as_raw()), 6);
        assert_eq!((data.vtbl().base.Release)(data.as_raw()), 5);

        // Dropping slot 0 and extras while slot 1 stays alive must keep the object alive.
        drop(data_back);
        drop(unk1);
        drop(unk0);
        drop(data);
        assert_eq!(Arc::strong_count(&probe), 2, "slot-1 reference must keep PromiseDataObjectCom alive");
        drop(async_cap);
    }
    assert_eq!(Arc::strong_count(&probe), 1, "final Release from slot 1 must drop PromiseDataObjectCom");
}

#[test]
fn releasing_data_object_before_stgmedium_still_cleans_up_staging_dir() {
    let staged_path: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let path_sink = Arc::clone(&staged_path);
    let promised = PromisedFile::new("late.txt", move |dest| {
        *path_sink.lock().unwrap() = Some(dest.to_path_buf());
        std::fs::write(dest, b"late payload")
    });

    // SAFETY: in-process COM/OLE data object test (no window or clipboard interaction).
    unsafe {
        let _ = OleInitialize(ptr::null());
        let inner = create_shell_data_object(ptr::null(), &[]).expect("inner");
        let data = wrap_with_promises(inner, vec![promised]);
        let q0 = FORMATETC {
            cfFormat: file_contents_format(),
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: 0,
            tymed: TYMED_ISTREAM as u32,
        };
        let mut stg = get_data(&data, &q0).expect("GetData lindex 0");
        assert_eq!(stg.tymed, TYMED_ISTREAM as u32);
        assert!(!stg.pUnkForRelease.is_null(), "stream STGMEDIUM must supply pUnkForRelease");

        let rel = ComPtr::<IUnknown>::from_raw_add_ref(stg.pUnkForRelease).expect("releaser");
        assert_eq!(rel.query_interface::<IUnknown>().expect("QI IUnknown").as_raw(), stg.pUnkForRelease);
        assert_eq!(rel.query_interface::<IDataObject>().unwrap_err(), HResult::E_NOINTERFACE);
        drop(rel);

        let file = staged_path.lock().unwrap().clone().expect("writer recorded staged file");
        let dir = file.parent().expect("staging dir").to_path_buf();
        assert!(dir.exists());

        // Drop the `IDataObject` while the stream `STGMEDIUM` is still open.
        drop(data);
        assert!(file.exists(), "staged file must stay alive until STGMEDIUM is released");

        let stream = ComPtr::<IStream>::from_raw_add_ref(stg.u.pstm).expect("IStream");
        assert_eq!(read_stream(&stream), b"late payload");
        // `TYMED_ISTREAM` requires independent refs for `STGMEDIUM.u.pstm` and `pUnkForRelease`,
        // plus `stream` above -> refcount 3 before dropping `stream`.
        assert_eq!((stream.vtbl().base.base.AddRef)(stream.as_raw()), 4);
        assert_eq!((stream.vtbl().base.base.Release)(stream.as_raw()), 3);
        drop(stream);

        ReleaseStgMedium(&mut stg);
        assert_eq!(stg.tymed, 0);
        assert!(stg.pUnkForRelease.is_null());
        assert!(!dir.exists(), "ReleaseStgMedium must close the stream and remove the staging dir");
    }
}

#[test]
fn end_operation_with_open_stream_preserves_sibling_files_until_all_streams_close() {
    let path0: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let path1: Arc<Mutex<Option<PathBuf>>> = Arc::new(Mutex::new(None));
    let sink0 = Arc::clone(&path0);
    let sink1 = Arc::clone(&path1);
    let p0 = PromisedFile::new("first.txt", move |dest| {
        *sink0.lock().unwrap() = Some(dest.to_path_buf());
        std::fs::write(dest, b"one")
    });
    let p1 = PromisedFile::new("second.txt", move |dest| {
        *sink1.lock().unwrap() = Some(dest.to_path_buf());
        std::fs::write(dest, b"two")
    });

    // SAFETY: in-process COM/OLE data object test (no window or clipboard interaction).
    unsafe {
        let _ = OleInitialize(ptr::null());
        let inner = create_shell_data_object(ptr::null(), &[]).expect("inner");
        let data = wrap_with_promises(inner, vec![p0, p1]);
        let async_cap = data.cast::<IDataObjectAsyncCapability>().expect("async capability");
        assert_eq!((async_cap.vtbl().StartOperation)(async_cap.as_raw(), ptr::null_mut()), HResult::S_OK);

        let q0 = FORMATETC {
            cfFormat: file_contents_format(),
            ptd: ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: 0,
            tymed: TYMED_ISTREAM as u32,
        };
        let q1 = FORMATETC { lindex: 1, ..q0 };
        let mut stg0 = get_data(&data, &q0).expect("GetData lindex 0");
        let mut stg1 = get_data(&data, &q1).expect("GetData lindex 1");
        let file0 = path0.lock().unwrap().clone().expect("file0 path");
        let file1 = path1.lock().unwrap().clone().expect("file1 path");
        let dir = file0.parent().expect("staging dir").to_path_buf();
        assert_eq!(file1.parent(), Some(dir.as_path()));

        // Close `stg1` while keeping `stg0` open, then end the async operation.
        ReleaseStgMedium(&mut stg1);
        assert_eq!(
            (async_cap.vtbl().EndOperation)(async_cap.as_raw(), HResult::S_OK, ptr::null_mut(), 0),
            HResult::S_OK,
        );
        assert!(file0.exists(), "open file must remain while its stream is alive");
        assert!(file1.exists(), "EndOperation must not remove sibling files while another stream is open");

        // Re-opening the sibling while `stg0` is still held must succeed and defer cleanup again.
        let mut stg1_again = get_data(&data, &q1).expect("GetData lindex 1 after deferred EndOperation");
        ReleaseStgMedium(&mut stg0);
        assert!(dir.exists(), "staging dir must remain until every open stream closes");

        let stream1 = ComPtr::<IStream>::from_raw_add_ref(stg1_again.u.pstm).expect("IStream 1");
        assert_eq!(read_stream(&stream1), b"two");
        drop(stream1);

        ReleaseStgMedium(&mut stg1_again);
        assert!(!dir.exists(), "closing the final stream must remove the staging dir");

        drop(async_cap);
        drop(data);
    }
}

#[test]
fn failed_cleanup_retires_old_staging_dir_without_clobbering_new_dir() {
    use std::os::windows::fs::OpenOptionsExt;

    let staging = PromiseStaging::new();
    let lease0 = staging.begin_stream();
    let old_dir = staging.ensure_dir(create_staging_dir).expect("old staging dir");
    let lock_file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(0)
        .open(old_dir.join("locked.txt"))
        .expect("lock file");
    drop(lease0);

    // Fails with a sharing violation because `lock_file` disallows delete sharing; `old_dir`
    // must move to `retired_dirs` rather than blocking or being lost behind a new active dir.
    staging.request_cleanup();
    assert!(old_dir.exists());

    let lease1 = staging.begin_stream();
    let new_dir = staging.ensure_dir(create_staging_dir).expect("new staging dir");
    assert_ne!(new_dir, old_dir);
    assert!(new_dir.exists());

    // Once `lock_file` closes and the active stream drops to zero, `old_dir` is retried and
    // removed while `new_dir` remains intact until cleanup is requested for it.
    drop(lock_file);
    drop(lease1);
    assert!(!old_dir.exists(), "retired staging dir must be removed once unlocked and idle");
    assert!(new_dir.exists(), "retiring an old dir must not drop or remove the active staging dir");

    staging.request_cleanup();
    assert!(!new_dir.exists());
}
