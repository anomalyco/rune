use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::Duration;

use super::promise::{sanitize_promise_name, unique_promise_names};
use super::{DragItem, PromisedFile};

fn temp_test_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-promise-test-{tag}-{}-{n}",
        std::process::id(),
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn assert_safe_leaf(name: &str) {
    assert!(!name.is_empty(), "sanitized name must never be empty");
    assert!(!name.contains('/'), "must not contain '/': {name:?}");
    assert!(!name.contains('\\'), "must not contain '\\\\': {name:?}");
    assert!(!name.contains('\0'), "must not contain NUL: {name:?}");
    assert_ne!(name, ".");
    assert_ne!(name, "..");
    assert!(name.len() <= 255, "UTF-8 length {} > 255 for {name:?}", name.len());
    assert!(
        name.encode_utf16().count() <= 255,
        "UTF-16 length > 255 for {name:?}",
    );
    let mut comps = Path::new(name).components();
    assert!(
        matches!((comps.next(), comps.next()), (Some(Component::Normal(_)), None)),
        "must be a single normal path component: {name:?}",
    );
}

#[test]
fn sanitize_strips_traversal_separators_nul_control_bidi_and_reserved_names() {
    assert_eq!(sanitize_promise_name("report.pdf"), "report.pdf");
    assert_eq!(sanitize_promise_name("../../etc/passwd"), "passwd");
    assert_eq!(sanitize_promise_name("..\\..\\Windows\\win.ini"), "win.ini");
    assert_eq!(sanitize_promise_name("C:\\Users\\alice\\notes.txt"), "notes.txt");
    assert_eq!(sanitize_promise_name("dir/sub/report.pdf/"), "report.pdf");
    assert_eq!(sanitize_promise_name("dir/sub/report.pdf\\\\"), "report.pdf");
    assert_eq!(sanitize_promise_name(".."), "file");
    assert_eq!(sanitize_promise_name("."), "file");
    assert_eq!(sanitize_promise_name("..."), "file");
    assert_eq!(sanitize_promise_name("a/b/.."), "file");
    assert_eq!(sanitize_promise_name("a/b/."), "file");
    assert_eq!(sanitize_promise_name("/"), "file");
    assert_eq!(sanitize_promise_name("\\"), "file");
    assert_eq!(sanitize_promise_name(""), "file");
    assert_eq!(sanitize_promise_name("   \t\r\n  "), "file");

    // NUL and control chars stripped BEFORE traversal check.
    assert_eq!(sanitize_promise_name("foo\0bar.txt"), "foobar.txt");
    assert_eq!(sanitize_promise_name(".\0."), "file");
    assert_eq!(sanitize_promise_name("a/\x01b\x1f.log\x7f"), "b.log");

    // Unicode bidi override spoofing stripped.
    assert_eq!(sanitize_promise_name("invoice\u{202E}fdp.exe"), "invoicefdp.exe");

    // Windows-illegal characters replaced; trailing spaces/dots trimmed.
    assert_eq!(sanitize_promise_name("a<b>c:d\"e|f?g*h.txt"), "a_b_c_d_e_f_g_h.txt");
    assert_eq!(sanitize_promise_name("  draft.txt. . "), "draft.txt");
    assert_eq!(sanitize_promise_name(".gitignore"), ".gitignore");

    // Windows reserved DOS device names prefixed with `_`.
    assert_eq!(sanitize_promise_name("CON"), "_CON");
    assert_eq!(sanitize_promise_name("con.pdf"), "_con.pdf");
    assert_eq!(sanitize_promise_name("NUL.tar.gz"), "_NUL.tar.gz");
    assert_eq!(sanitize_promise_name("prn .txt"), "_prn .txt");
    assert_eq!(sanitize_promise_name("COM1"), "_COM1");
    assert_eq!(sanitize_promise_name("lpt9.log"), "_lpt9.log");
    assert_eq!(sanitize_promise_name("AUX"), "_AUX");
    assert_eq!(sanitize_promise_name("console.log"), "console.log");

    for sample in [
        "", " ", ".", "..", "...", "/", "\\", "../../etc/passwd", "a/b/..",
        "foo\0bar", ".\0.", "C:", "CON", "NUL.txt", "invoice\u{202E}fdp.exe",
        "...", "trailing...", ".env", "a:b*c?d",
    ] {
        assert_safe_leaf(&sanitize_promise_name(sample));
    }
}

#[test]
fn sanitize_truncates_long_ascii_and_multibyte_names_preserving_extension() {
    let long_ascii = format!("{}.pdf", "a".repeat(300));
    let clean_ascii = sanitize_promise_name(&long_ascii);
    assert_safe_leaf(&clean_ascii);
    assert!(clean_ascii.ends_with(".pdf"), "extension preserved: {clean_ascii}");
    assert_eq!(clean_ascii.len(), 255);

    let long_emoji = format!("{}.png", "😀".repeat(200));
    let clean_emoji = sanitize_promise_name(&long_emoji);
    assert_safe_leaf(&clean_emoji);
    assert!(clean_emoji.ends_with(".png"), "extension preserved: {clean_emoji}");
}

#[test]
fn unique_promise_names_deduplicates_case_insensitively_and_bounds_length() {
    let items = vec![
        PromisedFile::bytes("report.pdf", || Ok(Vec::new())),
        PromisedFile::bytes("report.pdf", || Ok(Vec::new())),
        PromisedFile::bytes("REPORT.PDF", || Ok(Vec::new())),
        PromisedFile::bytes("README", || Ok(Vec::new())),
        PromisedFile::bytes("README", || Ok(Vec::new())),
        PromisedFile::bytes(".env", || Ok(Vec::new())),
        PromisedFile::bytes(".env", || Ok(Vec::new())),
    ];
    let names = unique_promise_names(&items);
    assert_eq!(
        names,
        [
            "report.pdf",
            "report (2).pdf",
            "REPORT (3).PDF",
            "README",
            "README (2)",
            ".env",
            ".env (2)",
        ],
    );

    let max_name = format!("{}.txt", "x".repeat(251));
    let pair = vec![
        PromisedFile::bytes(&max_name, || Ok(Vec::new())),
        PromisedFile::bytes(&max_name, || Ok(Vec::new())),
    ];
    let dedup = unique_promise_names(&pair);
    assert_ne!(dedup[0], dedup[1]);
    assert_safe_leaf(&dedup[0]);
    assert_safe_leaf(&dedup[1]);
    assert!(dedup[1].ends_with(".txt"));
}

#[test]
fn cancelled_promise_never_invokes_writer_or_error_callback() {
    let writes = Arc::new(AtomicUsize::new(0));
    let errors = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&writes);
    let e = Arc::clone(&errors);

    let item = DragItem::new().promised_file(
        PromisedFile::new("remote.zip", move |dest| {
            w.fetch_add(1, Ordering::SeqCst);
            std::fs::write(dest, b"data")
        })
        .mime("application/zip")
        .size_hint(4)
        .on_error(move |_| {
            e.fetch_add(1, Ordering::SeqCst);
        }),
    );
    assert!(!item.is_empty());
    assert_eq!(item.promises().len(), 1);
    assert_eq!(item.promises()[0].name(), "remote.zip");
    assert_eq!(item.promises()[0].mime_type(), Some("application/zip"));
    assert_eq!(item.promises()[0].size(), Some(4));

    let cloned = item.clone();
    assert_eq!(item, cloned);
    drop(cloned);
    drop(item);

    assert_eq!(writes.load(Ordering::SeqCst), 0);
    assert_eq!(errors.load(Ordering::SeqCst), 0);
}

#[test]
fn promise_writer_invoked_exactly_once_even_across_clones_and_threads() {
    let dir = temp_test_dir("once");
    let dest = dir.join("payload.bin");
    let alt = dir.join("payload-copy.bin");
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);

    let promise = PromisedFile::new("payload.bin", move |path| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        std::fs::write(path, b"exactly-once")
    });

    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = promise.clone();
            let d = dest.clone();
            let b = Arc::clone(&barrier);
            std::thread::spawn(move || {
                b.wait();
                p.fulfill_to(&d)
            })
        })
        .collect();
    for h in handles {
        h.join().expect("thread join").expect("fulfill ok");
    }

    // Requesting a different path copies from the already-written file without re-running writer.
    promise.fulfill_to(&alt).expect("copy to alt");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&dest).unwrap(), b"exactly-once");
    assert_eq!(std::fs::read(&alt).unwrap(), b"exactly-once");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn promise_error_and_panic_propagate_and_fire_on_error_once() {
    let dir = temp_test_dir("errors");
    let err_msgs: Arc<Mutex<Vec<(io::ErrorKind, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&err_msgs);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);

    let failing = PromisedFile::new("missing.pdf", move |_| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Err(io::Error::new(io::ErrorKind::TimedOut, "sftp timeout"))
    })
    .on_error(move |err| {
        sink.lock().unwrap().push((err.kind(), err.to_string()));
    });

    let e1 = failing.fulfill_to(&dir.join("missing.pdf")).unwrap_err();
    let e2 = failing.fulfill_to(&dir.join("missing.pdf")).unwrap_err();
    assert_eq!(e1.kind(), io::ErrorKind::TimedOut);
    assert_eq!(e2.kind(), io::ErrorKind::TimedOut);
    assert!(e1.to_string().contains("sftp timeout"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(err_msgs.lock().unwrap().len(), 1);

    // Panicking writer and panicking on_error are both contained without unwinding or deadlock.
    let panicking = PromisedFile::new("boom.txt", |_| -> io::Result<()> {
        panic!("writer exploded");
    })
    .on_error(|_| {
        panic!("error handler exploded");
    });
    let ep = panicking.fulfill_to(&dir.join("boom.txt")).unwrap_err();
    assert!(ep.to_string().contains("panicked"));
    let ep2 = panicking.fulfill_to(&dir.join("boom.txt")).unwrap_err();
    assert!(ep2.to_string().contains("panicked"));

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn invalid_mime_hints_are_ignored() {
    let ok = PromisedFile::bytes("a.txt", || Ok(Vec::new())).mime("text/plain");
    assert_eq!(ok.mime_type(), Some("text/plain"));

    for bad in ["", " text/plain", "text/plain ", "text/\0plain", "text/plain\n", &"a".repeat(256)] {
        let p = PromisedFile::bytes("a.txt", || Ok(Vec::new())).mime(bad);
        assert_eq!(p.mime_type(), None, "bad MIME should be rejected: {bad:?}");
    }
}

#[test]
fn multi_file_staging_preserves_order_cleans_partials_and_drops_empty_dir_on_all_fail() {
    let dir = temp_test_dir("multi");
    let promises = vec![
        PromisedFile::bytes("first.txt", || Ok(b"one".to_vec())),
        PromisedFile::new("broken.txt", |dest| {
            std::fs::write(dest, b"partial")?;
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
        }),
        PromisedFile::bytes("first.txt", || Ok(b"two".to_vec())),
    ];
    let staged = super::promise::stage_promises_in(&dir, &promises);
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[0].file_name().unwrap(), "first.txt");
    assert_eq!(staged[1].file_name().unwrap(), "first (2).txt");
    assert_eq!(std::fs::read(&staged[0]).unwrap(), b"one");
    assert_eq!(std::fs::read(&staged[1]).unwrap(), b"two");
    assert!(!dir.join("broken.txt").exists(), "partial file from failed writer must be removed");
    std::fs::remove_dir_all(&dir).ok();

    let all_fail = vec![PromisedFile::bytes("x.bin", || Err(io::Error::other("offline")))];
    assert!(super::promise::stage_for_uri_list(&[], &all_fail).is_none());
}

#[test]
fn sweep_stale_staging_dirs_only_removes_expired_directories() {
    let root = temp_test_dir("sweep");
    let sub = root.join("old-drop");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("a.txt"), b"x").unwrap();

    let modified = std::fs::metadata(&sub).unwrap().modified().unwrap();
    // Not expired yet when `now` is 10s after modification and `max_age` is 60s.
    super::promise::sweep_stale_staging_dirs_in(
        &root,
        modified + Duration::from_secs(10),
        Duration::from_secs(60),
    );
    assert!(sub.exists());

    // Expired when `now` is 120s after modification and `max_age` is 60s.
    super::promise::sweep_stale_staging_dirs_in(
        &root,
        modified + Duration::from_secs(120),
        Duration::from_secs(60),
    );
    assert!(!sub.exists());
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn wayland_and_x11_offer_promised_files_lazily_without_invoking_writers() {
    use crate::platform::wayland::drag_source::mime::{MIME_URI_LIST, offers_from_item};
    use crate::platform::x11::drag_source::protocol::{
        TARGET_XDS, parse_xds_destination, x11_offers_from_item,
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let single = DragItem::new().promise_bytes("../invoice.pdf", move || {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Ok(b"%PDF".to_vec())
    });

    // Wayland offers text/uri-list lazily; writer stays uncalled until resolve().
    let wl = offers_from_item(&single);
    assert_eq!(wl.len(), 1);
    assert_eq!(wl[0].mime, MIME_URI_LIST);
    assert!(wl[0].lazy.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // X11 offers XdndDirectSave0 ahead of lazy text/uri-list for a single promised file.
    let x11_single = x11_offers_from_item(&single);
    let mimes: Vec<&str> = x11_single.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(mimes, [TARGET_XDS, MIME_URI_LIST]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Resolving the Wayland lazy offer invokes the writer once and produces a valid file:// URI.
    let resolved = wl[0].to_payload().resolve().expect("uri-list bytes");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let resolved_again = wl[0].to_payload().resolve().expect("cached uri-list bytes");
    assert_eq!(resolved, resolved_again);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let parsed = crate::clipboard::uri_list::parse(&resolved);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].file_name().unwrap(), "invoice.pdf");
    assert_eq!(std::fs::read(&parsed[0]).unwrap(), b"%PDF");
    if let Some(parent) = parsed[0].parent() {
        std::fs::remove_dir_all(parent).ok();
    }

    // Multi-file promise drags omit XDS and offer lazy text/uri-list only.
    let multi = DragItem::new()
        .promise_bytes("a.txt", || Ok(b"a".to_vec()))
        .promise_bytes("b.txt", || Ok(b"b".to_vec()));
    let x11_multi_offers = x11_offers_from_item(&multi);
    let x11_multi: Vec<&str> = x11_multi_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(x11_multi, [MIME_URI_LIST]);

    // Explicit custom text/uri-list takes precedence over the built-in lazy offer.
    let overridden = DragItem::new()
        .data(MIME_URI_LIST, "sftp://host/file.pdf\r\n")
        .promise_bytes("file.pdf", || Ok(b"x".to_vec()));
    let wl_over = offers_from_item(&overridden);
    assert_eq!(wl_over.len(), 1);
    assert!(wl_over[0].lazy.is_none());
    assert_eq!(wl_over[0].bytes.as_ref(), b"sftp://host/file.pdf\r\n");

    // XDS destination URI validation.
    assert_eq!(
        parse_xds_destination(b"file:///tmp/out%20file.pdf"),
        Some(PathBuf::from("/tmp/out file.pdf")),
    );
    assert_eq!(
        parse_xds_destination(b"file://localhost/tmp/report.pdf\r\n"),
        Some(PathBuf::from("/tmp/report.pdf")),
    );
    for bad in [
        b"".as_slice(),
        b"file:///tmp/dir/",
        b"file://other-host/tmp/report.pdf",
        b"file:///tmp/../etc/passwd",
        b"https://example.com/report.pdf",
        b"file:///tmp/a.pdf\nfile:///tmp/b.pdf",
        b"file:///tmp/a.pdf?query=1",
        b"file:///tmp/a\0b.pdf",
    ] {
        assert_eq!(parse_xds_destination(bad), None, "expected None for {:?}", String::from_utf8_lossy(bad));
    }
}