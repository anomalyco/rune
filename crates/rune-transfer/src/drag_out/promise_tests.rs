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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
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
fn folder_promise_runs_writer_once_and_deep_copies_to_second_destination() {
    let dir = temp_test_dir("folder-copy");
    let first = dir.join("photos");
    let second = dir.join("photos-copy");
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);

    let promise = PromisedFile::new("photos", move |dest| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        std::fs::create_dir_all(dest.join("nested"))?;
        std::fs::write(dest.join("root.txt"), b"top")?;
        std::fs::write(dest.join("nested").join("leaf.txt"), b"deep")?;
        std::fs::create_dir(dest.join("empty"))
    })
    .mime(PromisedFile::FOLDER_MIME);
    assert_eq!(promise.mime_type(), Some("inode/directory"));

    promise.fulfill_to(&first).expect("first folder fulfill");
    promise.fulfill_to(&first).expect("same-dest folder fulfill");
    promise.fulfill_to(&second).expect("second folder fulfill");

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(second.join("root.txt")).unwrap(), b"top");
    assert_eq!(std::fs::read(second.join("nested").join("leaf.txt")).unwrap(), b"deep");
    assert!(second.join("empty").is_dir());

    #[cfg(unix)]
    {
        let link_src = dir.join("with-link");
        let link_dst = dir.join("with-link-copy");
        let outside = dir.join("outside.txt");
        std::fs::write(&outside, b"secret").unwrap();
        let linked = PromisedFile::new("with-link", move |dest| {
            std::fs::create_dir(dest)?;
            std::os::unix::fs::symlink(&outside, dest.join("escape.txt"))
        })
        .mime(PromisedFile::FOLDER_MIME);
        linked.fulfill_to(&link_src).expect("initial fulfill");
        let err = linked.fulfill_to(&link_dst).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!link_dst.join("escape.txt").exists());
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn stage_promises_removes_partial_directory_from_failed_folder_writer() {
    let dir = temp_test_dir("folder-partial");
    let promises = vec![
        PromisedFile::new("good", |dest| {
            std::fs::create_dir(dest)?;
            std::fs::write(dest.join("ok.txt"), b"ok")
        })
        .mime(PromisedFile::FOLDER_MIME),
        PromisedFile::new("broken", |dest| {
            std::fs::create_dir_all(dest.join("sub"))?;
            std::fs::write(dest.join("sub").join("half.bin"), b"part")?;
            Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
        })
        .mime(PromisedFile::FOLDER_MIME),
    ];

    let staged = super::promise::stage_promises_in(&dir, &promises);
    assert_eq!(staged, [dir.join("good")]);
    assert_eq!(std::fs::read(dir.join("good").join("ok.txt")).unwrap(), b"ok");
    assert!(
        std::fs::symlink_metadata(dir.join("broken")).is_err(),
        "partial directory from failed writer must be removed"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn folder_promise_rejects_nested_self_copy_without_creating_dest() {
    let dir = temp_test_dir("folder-nested");
    let src = dir.join("photos");
    let promise = PromisedFile::new("photos", |dest| {
        std::fs::create_dir(dest)?;
        std::fs::write(dest.join("a.txt"), b"ok")
    })
    .mime(PromisedFile::FOLDER_MIME);
    promise.fulfill_to(&src).expect("initial folder fulfill");

    let nested = src.join("sub");
    assert_eq!(promise.fulfill_to(&nested).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(&nested).is_err());

    let deep = src.join("missing").join("leaf");
    assert_eq!(promise.fulfill_to(&deep).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(src.join("missing")).is_err());

    let alias = src.join("..").join("photos");
    assert_eq!(promise.fulfill_to(&alias).unwrap_err().kind(), io::ErrorKind::InvalidInput);

    let sibling = dir.join("photos-copy");
    promise.fulfill_to(&sibling).expect("sibling prefix allowed");
    assert_eq!(std::fs::read(sibling.join("a.txt")).unwrap(), b"ok");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn stage_promises_preserves_preexisting_directory_and_file_on_failure() {
    let dir = temp_test_dir("folder-preserve");
    let existing_dir = dir.join("keep");
    std::fs::create_dir(&existing_dir).unwrap();
    std::fs::write(existing_dir.join("note.txt"), b"keep-me").unwrap();
    let existing_file = dir.join("keep.txt");
    std::fs::write(&existing_file, b"stay").unwrap();

    let promises = vec![
        PromisedFile::new("keep", |dest| std::fs::create_dir(dest))
            .mime(PromisedFile::FOLDER_MIME),
        PromisedFile::new("keep.txt", |_| Err(io::Error::other("boom"))),
    ];
    let staged = super::promise::stage_promises_in(&dir, &promises);
    assert!(staged.is_empty());
    assert_eq!(std::fs::read(existing_dir.join("note.txt")).unwrap(), b"keep-me");
    assert_eq!(std::fs::read(&existing_file).unwrap(), b"stay");

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn promise_copy_rejects_source_root_and_destination_symlinks() {
    use std::os::unix::fs::symlink;

    let dir = temp_test_dir("symlink-reject");
    let outside_file = dir.join("outside.txt");
    let outside_dir = dir.join("outside-dir");
    let outside_sub = dir.join("outside-sub");
    std::fs::write(&outside_file, b"secret").unwrap();
    std::fs::create_dir(&outside_dir).unwrap();
    std::fs::create_dir(&outside_sub).unwrap();

    let target_file = outside_file.clone();
    let src_file_link = PromisedFile::new("f.txt", move |dest| symlink(&target_file, dest));
    src_file_link.fulfill_to(&dir.join("src-f-link")).unwrap();
    let copied_file = dir.join("copied-file.txt");
    assert_eq!(src_file_link.fulfill_to(&copied_file).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(&copied_file).is_err());

    let target_dir = outside_dir.clone();
    let src_dir_link = PromisedFile::new("d", move |dest| symlink(&target_dir, dest))
        .mime(PromisedFile::FOLDER_MIME);
    src_dir_link.fulfill_to(&dir.join("src-d-link")).unwrap();
    let copied_dir = dir.join("copied-dir");
    assert_eq!(src_dir_link.fulfill_to(&copied_dir).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(&copied_dir).is_err());

    let real_file = PromisedFile::bytes("real.txt", || Ok(b"new".to_vec()));
    real_file.fulfill_to(&dir.join("real.txt")).unwrap();
    let dst_file_link = dir.join("dst-file-link");
    symlink(&outside_file, &dst_file_link).unwrap();
    assert_eq!(real_file.fulfill_to(&dst_file_link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(std::fs::read(&outside_file).unwrap(), b"secret");

    let real_dir_path = dir.join("real-dir");
    let real_dir = PromisedFile::new("real-dir", |dest| {
        std::fs::create_dir_all(dest.join("nested"))?;
        std::fs::write(dest.join("top.txt"), b"top")?;
        std::fs::write(dest.join("nested").join("leaf.txt"), b"leaf")
    })
    .mime(PromisedFile::FOLDER_MIME);
    real_dir.fulfill_to(&real_dir_path).unwrap();

    let dst_dir_link = dir.join("dst-dir-link");
    symlink(&outside_dir, &dst_dir_link).unwrap();
    assert_eq!(real_dir.fulfill_to(&dst_dir_link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(!outside_dir.join("top.txt").exists());

    let dangling = dir.join("dangling");
    symlink(dir.join("nowhere"), &dangling).unwrap();
    assert_eq!(real_dir.fulfill_to(&dangling).unwrap_err().kind(), io::ErrorKind::InvalidInput);

    let dst_sub_link = dir.join("dst-sub-link");
    std::fs::create_dir(&dst_sub_link).unwrap();
    symlink(&outside_sub, dst_sub_link.join("nested")).unwrap();
    assert_eq!(real_dir.fulfill_to(&dst_sub_link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(!outside_sub.join("leaf.txt").exists());

    let dst_leaf_link = dir.join("dst-leaf-link");
    std::fs::create_dir(&dst_leaf_link).unwrap();
    symlink(&outside_file, dst_leaf_link.join("top.txt")).unwrap();
    assert_eq!(real_dir.fulfill_to(&dst_leaf_link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert_eq!(std::fs::read(&outside_file).unwrap(), b"secret");

    let link_to_src = dir.join("link-to-src");
    symlink(&real_dir_path, &link_to_src).unwrap();
    let via_link = link_to_src.join("inside");
    assert_eq!(real_dir.fulfill_to(&via_link).unwrap_err().kind(), io::ErrorKind::InvalidInput);
    assert!(std::fs::symlink_metadata(real_dir_path.join("inside")).is_err());

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn initial_fulfill_and_staging_reject_symlinks_and_metadata_errors() {
    use std::os::unix::fs::symlink;

    let dir = temp_test_dir("initial-symlink-reject");
    let target_file = dir.join("target.txt");
    let target_dir = dir.join("target-dir");
    std::fs::write(&target_file, b"untouched").unwrap();
    std::fs::create_dir(&target_dir).unwrap();

    let file_link = dir.join("file-link.txt");
    let dir_link = dir.join("dir-link");
    let dangling = dir.join("dangling-link");
    symlink(&target_file, &file_link).unwrap();
    symlink(&target_dir, &dir_link).unwrap();
    symlink(dir.join("nowhere"), &dangling).unwrap();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let promise = PromisedFile::new("payload.txt", move |dest| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        std::fs::write(dest, b"written")
    });

    for bad in [&file_link, &dir_link, &dangling] {
        let err = promise.fulfill_to(bad).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }
    let mut raw = dir_link.clone().into_os_string();
    raw.push("/");
    let dir_link_slash = PathBuf::from(raw);
    assert_eq!(
        promise.fulfill_to(&dir_link_slash).unwrap_err().kind(),
        io::ErrorKind::InvalidInput,
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&target_file).unwrap(), b"untouched");

    let valid = dir.join("after-reject.txt");
    promise.fulfill_to(&valid).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(&valid).unwrap(), b"written");

    let stage_calls = Arc::new(AtomicUsize::new(0));
    let sc1 = Arc::clone(&stage_calls);
    let sc2 = Arc::clone(&stage_calls);
    let sc3 = Arc::clone(&stage_calls);
    let staged = super::promise::stage_promises_in(
        &dir,
        &[
            PromisedFile::new("file-link.txt", move |dest| {
                sc1.fetch_add(1, Ordering::SeqCst);
                std::fs::write(dest, b"overwrite")
            }),
            PromisedFile::new("dangling-link", move |dest| {
                sc2.fetch_add(1, Ordering::SeqCst);
                std::fs::write(dest, b"create")
            }),
            PromisedFile::new("fresh.txt", move |dest| {
                sc3.fetch_add(1, Ordering::SeqCst);
                std::fs::write(dest, b"ok")
            }),
        ],
    );
    assert_eq!(staged, [dir.join("fresh.txt")]);
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);
    assert!(std::fs::symlink_metadata(&file_link).unwrap().file_type().is_symlink());
    assert!(std::fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&target_file).unwrap(), b"untouched");
    assert_eq!(std::fs::read(dir.join("fresh.txt")).unwrap(), b"ok");

    // Non-NotFound symlink_metadata errors (ENOTDIR when staging root is a file) skip without
    // running the writer or deleting anything.
    let err_calls = Arc::new(AtomicUsize::new(0));
    let ec = Arc::clone(&err_calls);
    let blocked = super::promise::stage_promises_in(
        &target_file,
        &[PromisedFile::new("child.txt", move |dest| {
            ec.fetch_add(1, Ordering::SeqCst);
            std::fs::write(dest, b"nope")
        })],
    );
    assert!(blocked.is_empty());
    assert_eq!(err_calls.load(Ordering::SeqCst), 0);
    assert_eq!(std::fs::read(&target_file).unwrap(), b"untouched");

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn sweep_stale_staging_dirs_refuses_symlink_and_non_private_roots() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let base = temp_test_dir("sweep-hijack");
    let victim = base.join("victim");
    let precious = victim.join("important");
    std::fs::create_dir_all(&precious).unwrap();
    std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(precious.join("data.txt"), b"keep").unwrap();
    let modified = std::fs::metadata(&precious).unwrap().modified().unwrap();
    let future = modified + Duration::from_secs(60);

    // Symlinked staging root pointing at a private victim directory must never be swept.
    let link_root = base.join("rune-drag-promises");
    symlink(&victim, &link_root).unwrap();
    super::promise::sweep_stale_staging_dirs_in(&link_root, future, Duration::ZERO);
    assert_eq!(std::fs::read(precious.join("data.txt")).unwrap(), b"keep");

    // Group/other-accessible staging root must never be swept.
    let open_root = base.join("open-root");
    let open_sub = open_root.join("old-drop");
    std::fs::create_dir_all(&open_sub).unwrap();
    std::fs::set_permissions(&open_root, std::fs::Permissions::from_mode(0o755)).unwrap();
    let open_mod = std::fs::metadata(&open_sub).unwrap().modified().unwrap();
    super::promise::sweep_stale_staging_dirs_in(
        &open_root,
        open_mod + Duration::from_secs(60),
        Duration::ZERO,
    );
    assert!(open_sub.exists());

    // Symlinked child inside a private staging root must be skipped without following it.
    let private_root = base.join("private-root");
    std::fs::create_dir(&private_root).unwrap();
    std::fs::set_permissions(&private_root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let child_link = private_root.join("link-sub");
    symlink(&precious, &child_link).unwrap();
    super::promise::sweep_stale_staging_dirs_in(&private_root, future, Duration::ZERO);
    assert!(std::fs::symlink_metadata(&child_link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(precious.join("data.txt")).unwrap(), b"keep");

    std::fs::remove_dir_all(&base).ok();
}

#[cfg(unix)]
#[test]
fn create_staging_dir_is_private_and_owned_by_current_user() {
    use std::os::unix::fs::MetadataExt as _;

    let dir = super::promise::create_staging_dir().expect("create private staging dir");
    let root = dir.parent().expect("staging root parent");
    let uid = super::effective_uid();
    for path in [root, dir.as_path()] {
        let meta = std::fs::symlink_metadata(path).unwrap();
        assert!(!meta.file_type().is_symlink());
        assert!(meta.is_dir());
        assert_eq!(meta.uid(), uid);
        assert_eq!(meta.mode() & 0o077, 0);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(unix)]
#[test]
fn folder_promise_copy_rejects_excessive_nesting_depth() {
    let dir = temp_test_dir("folder-depth");
    let first = dir.join("src");
    let second = dir.join("dst");
    let promise = PromisedFile::new("src", |dest| {
        let mut cur = dest.to_path_buf();
        for _ in 0..66 {
            cur.push("a");
        }
        std::fs::create_dir_all(&cur)
    })
    .mime(PromisedFile::FOLDER_MIME);

    promise.fulfill_to(&first).expect("initial deep folder");
    let err = promise.fulfill_to(&second).expect_err("deep copy must be rejected");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    std::fs::remove_dir_all(&dir).ok();
}
