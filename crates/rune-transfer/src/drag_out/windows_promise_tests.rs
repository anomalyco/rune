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
