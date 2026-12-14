use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};

use windows_sys::Win32::Foundation::{GetLastError, SetLastError};
use windows_sys::Win32::System::DataExchange::{
    GetClipboardOwner, GetClipboardSequenceNumber, GetOpenClipboardWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, IsWindow,
};

use super::*;

static WIN32_CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

fn is_restorable_hglobal_format(fmt: u32, has_unicode_text: bool, has_dibv5: bool) -> bool {
    match fmt {
        // Skip synthesized companion formats when the richer canonical format is also captured.
        1 | 7 | 16 if has_unicode_text => false,
        CF_DIB if has_dibv5 => false,
        // Safe HGLOBAL-backed predefined Win32 formats (CF_TEXT, CF_SYLK..=CF_DIB,
        // CF_PENDATA..=CF_UNICODETEXT, CF_HDROP, CF_LOCALE, CF_DIBV5).
        1 | 4..=8 | 10..=13 | 15..=17 => true,
        // Registered clipboard formats (CF_HTML, PNG, RTF, UniformResourceLocator*,
        // ExcludeClipboardContentFromMonitorProcessing, CanIncludeInClipboardHistory,
        // custom MIME types).
        0xC000..=0xFFFF => true,
        // Skip non-HGLOBAL / GDI / owner-display / private handles (CF_BITMAP, CF_METAFILEPICT,
        // CF_PALETTE, CF_ENHMETAFILE, CF_OWNERDISPLAY, CF_DSP*, CF_PRIVATE*, CF_GDIOBJ*).
        _ => false,
    }
}

fn snapshot_clipboard() -> Result<Vec<(u32, Zeroizing<Vec<u8>>)>, String> {
    let Some(_guard) = OpenClipboard::acquire() else {
        return Err("OpenClipboard failed while snapshotting clipboard".into());
    };
    let mut formats = Vec::new();
    let mut fmt = 0u32;
    // SAFETY: `_guard` holds the clipboard open on this thread for enumeration; clearing and
    // checking thread-local last error distinguishes end-of-enumeration from an API failure.
    unsafe {
        loop {
            SetLastError(0);
            fmt = EnumClipboardFormats(fmt);
            if fmt == 0 {
                let err = GetLastError();
                if err != 0 {
                    return Err(format!(
                        "EnumClipboardFormats failed during snapshot (GetLastError={err})"
                    ));
                }
                break;
            }
            formats.push(fmt);
        }
    }
    let has_unicode_text = formats.contains(&CF_UNICODETEXT);
    let has_dibv5 = formats.contains(&CF_DIBV5);
    let mut saved = Vec::new();
    for &fmt in &formats {
        if !is_restorable_hglobal_format(fmt, has_unicode_text, has_dibv5) {
            continue;
        }
        let max_bytes = if matches!(fmt, CF_DIB | CF_DIBV5) {
            MAX_DIB_BYTES
        } else {
            MAX_FORMAT_BYTES
        };
        let Some(bytes) = read_format_bytes(fmt, max_bytes) else {
            return Err(format!(
                "failed to snapshot restorable clipboard format {fmt:#x} before test mutation"
            ));
        };
        saved.push((fmt, Zeroizing::new(bytes)));
    }
    if !formats.is_empty() && saved.is_empty() {
        return Err("clipboard contains only non-restorable formats".into());
    }
    Ok(saved)
}

struct ClipboardRestore {
    _lock: MutexGuard<'static, ()>,
    captured: Option<Vec<(u32, Zeroizing<Vec<u8>>)>>,
}

impl ClipboardRestore {
    fn lock() -> Self {
        let lock = rune_core::sync::lock_unpoisoned(&WIN32_CLIPBOARD_LOCK);
        let mut guard = Self {
            _lock: lock,
            captured: None,
        };
        let snapshot = snapshot_clipboard()
            .expect("failed to snapshot existing Win32 clipboard before test mutation");
        guard.captured = Some(snapshot);
        guard
    }
}

impl Drop for ClipboardRestore {
    fn drop(&mut self) {
        let Some(previous_formats) = &self.captured else {
            return;
        };
        if previous_formats.is_empty() {
            clear().ok();
            return;
        }
        let mut handles = Handles::new();
        for (fmt, bytes) in previous_formats {
            if handles.push(*fmt, bytes.as_slice()).is_err() {
                clear().ok();
                return;
            }
        }
        commit_handles(handles, true, "restore clipboard failed").ok();
    }
}

#[derive(Default)]
struct ParkedWorkerState {
    written: bool,
    exited: bool,
    release: bool,
}

struct NotifyOnDrop(Arc<(Mutex<ParkedWorkerState>, Condvar)>);

impl Drop for NotifyOnDrop {
    fn drop(&mut self) {
        let (lock, cv) = &*self.0;
        let mut st = rune_core::sync::lock_unpoisoned(lock);
        st.exited = true;
        cv.notify_all();
    }
}

fn thread_has_message_owner_window(tid: u32) -> bool {
    let mut cur: HWND = core::ptr::null_mut();
    for _ in 0..4096 {
        // SAFETY: `HWND_MESSAGE` enumerates message-only windows and `OWNER_CLASS` is a
        // NUL-terminated UTF-16 class name.
        let next = unsafe {
            FindWindowExW(HWND_MESSAGE, cur, OWNER_CLASS.as_ptr(), core::ptr::null())
        };
        if next.is_null() {
            return false;
        }
        // SAFETY: `next` is a non-null HWND returned by `FindWindowExW`; passing null for
        // `lpdwprocessid` queries only the owning thread ID.
        let owner_tid = unsafe { GetWindowThreadProcessId(next, core::ptr::null_mut()) };
        if owner_tid == tid {
            return true;
        }
        cur = next;
    }
    false
}

#[test]
fn owner_window_contract_sets_owner_preserves_data_and_destroys_hwnd_on_drop() {
    let _restore = ClipboardRestore::lock();

    let hwnd = {
        let guard = OpenClipboard::acquire().expect("OpenClipboard::acquire should succeed");
        let hwnd = guard.hwnd();
        assert!(!hwnd.is_null(), "owner window HWND must be non-null");

        // SAFETY: `guard` keeps `hwnd` alive and the clipboard open on this thread for the
        // duration of this block; `EmptyClipboard` assigns `hwnd` as owner before `hand_over`.
        unsafe {
            assert_ne!(IsWindow(hwnd), 0, "owner HWND must be live while clipboard is open");
            assert_eq!(
                GetOpenClipboardWindow(),
                hwnd,
                "OpenClipboard must associate the clipboard with the temporary owner HWND"
            );
            assert_ne!(EmptyClipboard(), 0, "EmptyClipboard must succeed");
            assert_eq!(
                GetClipboardOwner(),
                hwnd,
                "EmptyClipboard must assign the temporary HWND as clipboard owner"
            );
        }

        let mut handles = Handles::new();
        handles
            .push(CF_UNICODETEXT, &encode_utf16_nul("owner-contract-ok"))
            .expect("alloc_global for text should succeed");
        assert_eq!(
            handles.hand_over(),
            1,
            "SetClipboardData must accept CF_UNICODETEXT with a non-null owner HWND"
        );
        hwnd
    };

    // SAFETY: `guard` has dropped (`CloseClipboard` then `DestroyWindow`), so these queries only
    // inspect Win32 clipboard and window state without dereferencing `hwnd`.
    unsafe {
        assert!(
            GetOpenClipboardWindow().is_null(),
            "Drop must close the clipboard before returning"
        );
        assert_eq!(
            IsWindow(hwnd),
            0,
            "Drop must destroy the temporary owner HWND after CloseClipboard"
        );
        assert!(
            GetClipboardOwner().is_null(),
            "Destroying the temporary owner HWND must disown the clipboard cleanly"
        );
    }

    assert_eq!(
        read_text().as_deref().map(String::as_str),
        Some("owner-contract-ok"),
        "eager clipboard data must survive CloseClipboard + DestroyWindow"
    );
}

#[test]
fn contended_acquire_destroys_temp_hwnd_and_parked_writer_never_deadlocks_overwrite() {
    let _restore = ClipboardRestore::lock();

    let holder = OpenClipboard::acquire().expect("holder acquire should succeed");
    let holder_hwnd = holder.hwnd();

    let contender = std::thread::spawn(|| {
        let probe = create_owner_window().expect("probe window creation should succeed");
        // SAFETY: `probe` is a live window just created on this thread; we read its thread ID
        // and immediately destroy it before exercising contended `acquire_with_retries`.
        let tid = unsafe {
            let tid = GetWindowThreadProcessId(probe, core::ptr::null_mut());
            let _ = DestroyWindow(probe);
            tid
        };
        assert_ne!(tid, 0, "probe window must report a non-zero owning thread ID");
        assert!(
            OpenClipboard::acquire_with_retries(1).is_none(),
            "contended OpenClipboard::acquire_with_retries must return None"
        );
        assert!(
            !thread_has_message_owner_window(tid),
            "failed contended acquire must destroy its temporary owner HWND"
        );
    });
    contender.join().expect("contender thread should exit cleanly");

    // SAFETY: `holder` still owns the open clipboard and live `holder_hwnd` on this thread.
    unsafe {
        assert_eq!(
            GetOpenClipboardWindow(),
            holder_hwnd,
            "failed contended acquire must not close the holder's clipboard"
        );
        assert_ne!(IsWindow(holder_hwnd), 0, "holder HWND must remain live");
    }
    drop(holder);

    // SAFETY: `holder` has dropped (`CloseClipboard` then `DestroyWindow`).
    unsafe {
        assert!(GetOpenClipboardWindow().is_null());
        assert_eq!(IsWindow(holder_hwnd), 0);
    }

    const OVERWRITE_BOUND: Duration = Duration::from_secs(2);
    const WORKER_SAFETY_NET: Duration = Duration::from_secs(10);
    let sync = Arc::new((Mutex::new(ParkedWorkerState::default()), Condvar::new()));
    let worker_sync = Arc::clone(&sync);

    let parked_worker = std::thread::spawn(move || {
        let _notify = NotifyOnDrop(Arc::clone(&worker_sync));
        let write_res = write_text("from-parked-worker", false);
        let (lock, cv) = &*worker_sync;
        let mut st = rune_core::sync::lock_unpoisoned(lock);
        st.written = true;
        cv.notify_all();
        // Stay parked without a Win32 message loop while another thread overwrites and clears.
        let (st, _) = cv
            .wait_timeout_while(st, WORKER_SAFETY_NET, |s| !s.release)
            .unwrap_or_else(|e| e.into_inner());
        let released_explicitly = st.release;
        drop(st);
        (write_res, released_explicitly)
    });

    let written = {
        let (lock, cv) = &*sync;
        let st = rune_core::sync::lock_unpoisoned(lock);
        let (st, _) = cv
            .wait_timeout_while(st, OVERWRITE_BOUND, |s| !s.written && !s.exited)
            .unwrap_or_else(|e| e.into_inner());
        st.written
    };
    if !written {
        let (lock, cv) = &*sync;
        rune_core::sync::lock_unpoisoned(lock).release = true;
        cv.notify_all();
        panic!("parked worker thread failed or timed out before writing clipboard");
    }

    let (tx, rx) = mpsc::channel();
    let overwriter = std::thread::spawn(move || {
        let seen_worker = read_text();
        let overwrite_res = write_text("overwritten-without-deadlock", false);
        let seen_overwritten = read_text();
        let clear_res = clear();
        let seen_after_clear = read_text();
        tx.send((
            seen_worker,
            overwrite_res,
            seen_overwritten,
            clear_res,
            seen_after_clear,
        ))
        .ok();
    });

    let outcome = rx.recv_timeout(OVERWRITE_BOUND);
    {
        let (lock, cv) = &*sync;
        rune_core::sync::lock_unpoisoned(lock).release = true;
        cv.notify_all();
    }

    let (seen_worker, overwrite_res, seen_overwritten, clear_res, seen_after_clear) = outcome
        .expect(
            "overwriting/clearing clipboard while previous writer is parked timed out \
             (possible WM_DESTROYCLIPBOARD deadlock)",
        );
    overwriter.join().expect("overwriter thread should exit cleanly");
    let (worker_write_res, released_explicitly) = parked_worker
        .join()
        .expect("parked worker thread should exit cleanly");

    assert!(
        released_explicitly,
        "parked writer timed out before explicit release — possible deadlock"
    );
    assert_eq!(worker_write_res, Ok(()));
    assert_eq!(seen_worker.as_deref().map(String::as_str), Some("from-parked-worker"));
    assert_eq!(overwrite_res, Ok(()));
    assert_eq!(
        seen_overwritten.as_deref().map(String::as_str),
        Some("overwritten-without-deadlock")
    );
    assert_eq!(clear_res, Ok(()));
    assert!(seen_after_clear.is_none());
}

#[test]
fn win32_round_trips_text_secret_html_image_files_offer_and_clear() {
    let _restore = ClipboardRestore::lock();

    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
    let seq0 = unsafe { GetClipboardSequenceNumber() };
    write_text("hello rune", false).expect("plain text write should succeed");
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
    let seq1 = unsafe { GetClipboardSequenceNumber() };
    assert_ne!(seq1, seq0, "plain text write must advance clipboard sequence number");
    assert_eq!(read_text().as_deref().map(String::as_str), Some("hello rune"));

    write_text("café 日本語 🚀", false).expect("Unicode text write should succeed");
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
    let seq2 = unsafe { GetClipboardSequenceNumber() };
    assert_ne!(seq2, seq1, "Unicode text write must advance clipboard sequence number");
    assert_eq!(read_text().as_deref().map(String::as_str), Some("café 日本語 🚀"));

    write_text("", false).expect("empty text write should succeed");
    // SAFETY: `GetClipboardSequenceNumber` takes no pointers and is safe on any thread.
    let seq3 = unsafe { GetClipboardSequenceNumber() };
    assert_ne!(seq3, seq2, "empty text write must advance clipboard sequence number");
    assert_eq!(read_text().as_deref().map(String::as_str), Some(""));

    write_text("s3cr3t-token", true).expect("secret text write should succeed");
    assert_eq!(read_text().as_deref().map(String::as_str), Some("s3cr3t-token"));
    for marker in [
        "ExcludeClipboardContentFromMonitorProcessing",
        "CanIncludeInClipboardHistory",
    ] {
        let bytes = read_format(marker).expect("secret write must attach exclusion marker");
        assert!(
            bytes.len() >= 4 && bytes[..4] == 0u32.to_le_bytes(),
            "exclusion marker {marker} must carry DWORD 0"
        );
    }
    assert!(
        write_text("bad\0secret", true).is_err(),
        "secret text containing NUL must fail closed"
    );
    assert_eq!(
        read_text().as_deref().map(String::as_str),
        Some("s3cr3t-token"),
        "rejected secret write must preserve existing clipboard contents"
    );

    write_html("<b>Hello</b> <i>Rune</i>", "Hello Rune").expect("HTML write should succeed");
    assert_eq!(read_html().as_deref(), Some("<b>Hello</b> <i>Rune</i>"));
    assert_eq!(read_text().as_deref().map(String::as_str), Some("Hello Rune"));

    #[cfg(feature = "png")]
    {
        let rgba: [u8; 16] = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 128,
        ];
        let img = ClipboardImage::from_rgba(2, 2, &rgba).expect("encode 2x2 PNG");
        write_image(img.png(), 2, 2, &rgba).expect("image write should succeed");
        match read_image() {
            ImageRead::Image(got) => {
                assert_eq!(got.size(), (2, 2));
                let decoded = got.to_rgba().expect("decode round-tripped PNG");
                assert_eq!(decoded.as_raw(), rgba.as_slice());
            }
            ImageRead::None => panic!("read_image must read back written PNG/DIBV5 image"),
        }
        let png_fmt = register_format(WIN_FORMAT_PNG);
        assert_ne!(png_fmt, 0, "RegisterClipboardFormatW(PNG) must succeed");
        let (png_raw, dib) = {
            let _guard = OpenClipboard::acquire().expect("acquire for PNG/CF_DIBV5 check");
            let png_raw = read_format_bytes(png_fmt, MAX_IMAGE_BYTES)
                .expect("registered PNG format must be present on clipboard");
            let dib = read_format_bytes(CF_DIBV5, MAX_DIB_BYTES)
                .expect("CF_DIBV5 must be present on clipboard");
            (png_raw, dib)
        };
        assert!(
            png_raw.starts_with(b"\x89PNG\r\n\x1a\n"),
            "registered PNG clipboard payload must start with PNG magic signature"
        );
        let (w, h, dib_rgba) = unpack_dib(&dib).expect("CF_DIBV5 must unpack cleanly");
        assert_eq!((w, h), (2, 2));
        assert_eq!(dib_rgba.as_slice(), rgba.as_slice());
    }

    let files = vec![
        PathBuf::from(r"C:\Temp\alpha.txt"),
        PathBuf::from(r"C:\Temp\café_日本語.rs"),
    ];
    write_files(&files).expect("file list write should succeed");
    assert_eq!(read_files(), files);

    let offer = ClipboardOffer::new()
        .text("offer text")
        .html("<em>offer</em>")
        .mime("application/x-rune-test", b"payload-42".to_vec());
    write_offer(&offer, false).expect("multi-format offer write should succeed");
    assert_eq!(read_text().as_deref().map(String::as_str), Some("offer text"));
    assert_eq!(read_html().as_deref(), Some("<em>offer</em>"));
    assert_eq!(
        read_format("application/x-rune-test").as_deref(),
        Some(&b"payload-42"[..])
    );
    let formats = available_formats();
    assert!(
        formats.iter().any(|f| f == MIME_TEXT_UTF8),
        "available_formats should advertise plain text: {formats:?}"
    );
    assert!(
        formats.iter().any(|f| f == "text/html"),
        "available_formats should advertise HTML: {formats:?}"
    );
    assert!(
        formats.iter().any(|f| f == "application/x-rune-test"),
        "available_formats should advertise custom MIME format: {formats:?}"
    );

    clear().expect("clear should succeed");
    assert!(read_text().is_none(), "clear must remove text");
    assert!(read_html().is_none(), "clear must remove HTML");
    assert!(read_files().is_empty(), "clear must remove files");
    assert!(available_formats().is_empty(), "clear must remove all formats");
}
