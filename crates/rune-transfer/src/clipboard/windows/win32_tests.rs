use std::sync::{Arc, Barrier, Mutex, MutexGuard};

use windows_sys::Win32::System::DataExchange::{
    GetClipboardOwner, GetClipboardSequenceNumber, GetOpenClipboardWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetWindowThreadProcessId, IsWindow,
};

use super::*;

static WIN32_CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

struct ClipboardRestore {
    _lock: MutexGuard<'static, ()>,
    previous_text: Option<Zeroizing<String>>,
}

impl ClipboardRestore {
    fn lock() -> Self {
        let lock = rune_core::sync::lock_unpoisoned(&WIN32_CLIPBOARD_LOCK);
        let previous_text = read_text();
        Self {
            _lock: lock,
            previous_text,
        }
    }
}

impl Drop for ClipboardRestore {
    fn drop(&mut self) {
        if let Some(prev) = &self.previous_text {
            write_text(prev.as_str(), false).ok();
        } else {
            clear().ok();
        }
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

    let written = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let written_worker = Arc::clone(&written);
    let release_worker = Arc::clone(&release);

    let parked_worker = std::thread::spawn(move || {
        write_text("from-parked-worker", false)
            .expect("write_text on non-pumping worker thread should succeed");
        written_worker.wait();
        // Stay parked without a Win32 message loop while another thread overwrites and clears.
        release_worker.wait();
    });

    written.wait();
    let seen_worker = read_text();
    let overwrite_res = write_text("overwritten-without-deadlock", false);
    let seen_overwritten = read_text();
    let clear_res = clear();
    let seen_after_clear = read_text();

    release.wait();
    parked_worker.join().expect("parked worker thread should exit cleanly");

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
        let dib = {
            let _guard = OpenClipboard::acquire().expect("acquire for CF_DIBV5 check");
            read_format_bytes(CF_DIBV5, MAX_DIB_BYTES).expect("CF_DIBV5 must be present")
        };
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
