use std::path::Path;

use rune_json::{Value, json};

use super::MAX_INPUT_EVENTS;
use super::protocol::{ERR_INVALID_PARAMS, Method, ParseOutcome, parse_line};
use super::recording::{RecordFormat, ffmpeg_args_for_recording};

#[test]
fn snap_and_capture_save_parse_rejects_traversal_bad_ext_devices_and_urls() {
    // Valid snap paths require .png.
    for ok in [
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"shot.png"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"snap","params":{"path":"nested/shot.PNG"}}"#,
    ] {
        let ParseOutcome::Request(req) = parse_line(ok) else {
            panic!("expected valid snap for {ok}");
        };
        assert!(matches!(req.method, Method::Snap(_)));
    }

    // Invalid snap paths: non-.png, traversal, control chars, device/UNC paths, URL schemes.
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"shot.jpg"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"shot.txt"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"shot"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":".png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"../escape.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"dir/../../escape.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"dir\\..\\escape.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"bad\nname.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"out/dir/"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"CON.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"NUL.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"\\\\.\\pipe\\x.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"\\\\server\\share\\x.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"file:/tmp/out.png"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"snap","params":{"path":"http://evil.example/out.png"}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for snap {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // Invalid capture.save paths: traversal, device/UNC paths, URL schemes.
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"../escape.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"dir\\..\\escape.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"bad\tname.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"NUL.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"\\\\server\\share\\a.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"file:/tmp/a.runecap"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"capture.save","params":{"path":"http://evil.example/a.runecap"}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for capture.save {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}

#[test]
fn record_start_rejects_url_schemes_and_ffmpeg_args_escape_schemes_and_dashes() {
    for bad in [
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"file:/tmp/out.mp4"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"http://evil.example/out.webm"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"https://evil.example/out.gif"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"tcp://127.0.0.1:9999/out.mp4"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"pipe:1.mp4"}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"record.start","params":{"path":"CON.mp4"}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params for record.start {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }

    // Even if passed directly to ffmpeg argument builders, relative scheme:/dash paths are
    // prefixed with `./` so ffmpeg can never interpret them as a URL protocol or CLI option.
    for (raw, fmt, expected_last) in [
        ("file:/etc/out.mp4", RecordFormat::Mp4, "./file:/etc/out.mp4"),
        (
            "http://evil.example/out.webm",
            RecordFormat::Webm,
            "./http://evil.example/out.webm",
        ),
        (
            "http://evil.example/out.gif",
            RecordFormat::Gif,
            "./http://evil.example/out.gif",
        ),
        ("-leading-dash.mp4", RecordFormat::Mp4, "./-leading-dash.mp4"),
        ("plain.mp4", RecordFormat::Mp4, "plain.mp4"),
    ] {
        let args = ffmpeg_args_for_recording(Path::new(raw), fmt, (320, 200), 15.0, false)
            .unwrap_or_else(|err| panic!("{raw}: {err}"));
        assert_eq!(
            args.last().map(String::as_str),
            Some(expected_last),
            "raw={raw} args={args:?}"
        );
    }

    // Core record::ffmpeg_args also escapes URL schemes while preserving ordinary relative paths.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let url_args =
            crate::tooling::record::ffmpeg_args(Path::new("file:/tmp/out.mp4"), (64, 64), 30.0, false)
                .expect("ffmpeg_args");
        assert_eq!(
            url_args.last().map(String::as_str),
            Some("./file:/tmp/out.mp4")
        );
        let plain_args =
            crate::tooling::record::ffmpeg_args(Path::new("out.mp4"), (64, 64), 30.0, false)
                .expect("ffmpeg_args");
        assert_eq!(plain_args.last().map(String::as_str), Some("out.mp4"));
    }
}

#[test]
fn input_parsing_bounds_expansion_before_allocation_and_forbids_paste_file_io() {
    // 200 long gestures would expand to >14,000,000 events if expanded before checking the cap.
    let gestures: Vec<Value> = (0..200)
        .map(|i| match i % 3 {
            0 => json!({ "type": "drag", "x": 0, "y": 0, "dx": 50, "dy": 0, "dur": 600 }),
            1 => json!({ "type": "scroll", "x": 10, "y": 10, "dx": 0, "dy": 100, "dur": 600 }),
            _ => json!({ "type": "resize", "dw": 100, "dh": 100, "dur": 600 }),
        })
        .collect();
    let req = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "input",
        "params": { "events": gestures },
    })
    .to_string();
    let start = crate::time::now();
    let ParseOutcome::Error(Some(resp)) = parse_line(&req) else {
        panic!("expected input cap error for long gestures");
    };
    assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
    assert!(
        resp["error"]["message"]
            .as_str()
            .unwrap()
            .contains(&MAX_INPUT_EVENTS.to_string()),
        "unexpected error: {resp}"
    );
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "bounded expansion check must fail immediately without huge allocation"
    );

    // `paste` with a `png` path must be refused during parsing without reading any file.
    for paste_req in [
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"type":"paste","png":"/dev/zero"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"paste":{"png":"/nonexistent/secret.png"}}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(paste_req) else {
            panic!("expected paste png rejection for {paste_req}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS);
        assert!(
            resp["error"]["message"]
                .as_str()
                .unwrap()
                .contains("png"),
            "unexpected paste error: {resp}"
        );
    }

    // Plain text paste without `png` continues to parse normally.
    let ParseOutcome::Request(ok_paste) = parse_line(
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"paste","text":"hello"}}"#,
    ) else {
        panic!("expected text paste to parse");
    };
    assert!(matches!(ok_paste.method, Method::Input(_)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn guarded_file_writes_refuse_existing_symlinks_and_outside_paths() {
    use std::path::PathBuf;
    use super::recording::{prepare_guarded_output_path, write_guarded_file};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    let root = std::env::temp_dir().join(format!("rune-inspect-guard-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("create temp root");
    let _cleanup = Cleanup(root.clone());

    // 1. Fresh nested PNG succeeds and writes exact bytes.
    let nested = root.join("nested/sub/fresh.png");
    write_guarded_file(&nested, b"\x89PNG-test", "snap").expect("fresh nested snap");
    assert_eq!(std::fs::read(&nested).expect("read fresh"), b"\x89PNG-test");

    // 2. Existing file is refused and contents remain untouched.
    let existing = root.join("existing.png");
    std::fs::write(&existing, b"original-data").expect("seed existing");
    let err = write_guarded_file(&existing, b"overwrite", "snap")
        .expect_err("existing snap target must fail");
    assert!(err.contains("existing file"), "unexpected err: {err}");
    assert_eq!(std::fs::read(&existing).unwrap(), b"original-data");

    // 3. Path outside both cwd and temp_dir is refused.
    #[cfg(unix)]
    let outside = Path::new("/usr/rune-inspect-snap-outside.png");
    #[cfg(windows)]
    let outside = Path::new(r"C:\Windows\rune-inspect-snap-outside.png");
    #[cfg(any(unix, windows))]
    {
        let err = write_guarded_file(outside, b"nope", "snap")
            .expect_err("outside path must be refused");
        assert!(
            err.contains("current working directory or temp directory"),
            "unexpected outside err: {err}"
        );
    }

    // 4. Symlinked parent directory and symlinked leaf are refused.
    let real_dir = root.join("real_dir");
    std::fs::create_dir_all(&real_dir).expect("create real_dir");
    let sym_dir = root.join("sym_dir");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&real_dir, &sym_dir).expect("symlink dir");
        let err = write_guarded_file(&sym_dir.join("out.png"), b"x", "snap")
            .expect_err("symlinked parent must fail");
        assert!(err.contains("symlink"), "unexpected err: {err}");

        let dangling = root.join("dangling.png");
        std::os::unix::fs::symlink(root.join("missing.png"), &dangling).expect("dangling symlink");
        let err2 = write_guarded_file(&dangling, b"x", "snap")
            .expect_err("dangling leaf symlink must fail");
        assert!(err2.contains("symlink"), "unexpected err: {err2}");
        std::fs::remove_file(&dangling).ok();
        std::fs::remove_file(&sym_dir).ok();
    }
    #[cfg(windows)]
    {
        let linked = std::os::windows::fs::symlink_dir(&real_dir, &sym_dir).is_ok()
            || std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&sym_dir)
                .arg(&real_dir)
                .status()
                .is_ok_and(|s| s.success());
        assert!(linked, "create Windows symlink/junction for test");
        let err = write_guarded_file(&sym_dir.join("out.png"), b"x", "snap")
            .expect_err("junction parent must fail");
        assert!(err.contains("symlink"), "unexpected err: {err}");
        std::fs::remove_dir(&sym_dir).ok();
    }

    // 5. prepare_guarded_output_path resolves to a canonical absolute path.
    let prepared = prepare_guarded_output_path(&root.join("prep/out.mp4"), "record.start")
        .expect("prepare guarded path");
    assert!(prepared.is_absolute(), "prepared path must be absolute: {}", prepared.display());
}

#[cfg(unix)]
#[test]
fn unix_shutdown_returns_promptly_when_socket_removed_or_replaced() {
    use std::sync::Arc;
    use std::time::Duration;

    use super::transport::InspectServer;

    let root = std::env::temp_dir().join(format!("rune-insp-unlinked-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("create root");

    // Case 1: socket file deleted while server is running.
    let sock1 = root.join("removed.sock");
    let server1 = InspectServer::bind(&sock1, true, Arc::new(|| {})).expect("bind sock1");
    std::fs::remove_file(&sock1).expect("unlink live socket");
    let t0 = crate::time::now();
    drop(server1);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "shutdown hung after socket file was removed"
    );

    // Case 2: socket file replaced with an unrelated regular file while server is running.
    let sock2 = root.join("replaced.sock");
    let server2 = InspectServer::bind(&sock2, true, Arc::new(|| {})).expect("bind sock2");
    std::fs::remove_file(&sock2).expect("unlink sock2");
    std::fs::write(&sock2, b"keep-me").expect("write regular replacement file");
    let t1 = crate::time::now();
    drop(server2);
    assert!(
        t1.elapsed() < Duration::from_secs(2),
        "shutdown hung after socket path was replaced"
    );
    assert_eq!(
        std::fs::read(&sock2).expect("replacement file must remain intact"),
        b"keep-me"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn server_shutdown_does_not_hang_when_snap_writer_clone_is_still_held() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::protocol::{ERR_CAPTURE, ERR_SHUTDOWN};
    use super::transport::{InspectServer, ReplyHandle, SnapWriteJob};
    use crate::frame::capture::FramePixels;

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let sock_path = {
        #[cfg(unix)]
        {
            std::env::temp_dir().join(format!("rune-insp-wshut-{}-{n}.sock", std::process::id()))
        }
        #[cfg(windows)]
        {
            std::path::PathBuf::from(format!(
                r"\\.\pipe\rune-insp-wshut-{}-{n}",
                std::process::id()
            ))
        }
    };

    let server = InspectServer::bind(&sock_path, true, Arc::new(|| {})).expect("bind");
    let stray_writer = server.snap_writer().expect("snap_writer");

    // Verify writer rejects overwriting an existing file before shutdown.
    let existing = std::env::temp_dir().join(format!(
        "rune-insp-snap-exist-{}-{n}.png",
        std::process::id()
    ));
    std::fs::write(&existing, b"untouched").expect("seed existing png");
    let (tx1, rx1) = std::sync::mpsc::sync_channel(1);
    stray_writer.submit(SnapWriteJob {
        window: "main".into(),
        frame: 1,
        path: existing.clone(),
        pixels: FramePixels {
            width: 2,
            height: 2,
            scale: 1.0,
            rgba: Arc::from([255u8; 16]),
        },
        reply: ReplyHandle::new(Some(json!(1)), tx1),
    });
    let resp1 = rx1
        .recv_timeout(Duration::from_secs(3))
        .expect("existing snap error reply");
    assert_eq!(resp1["error"]["code"], ERR_CAPTURE);
    assert_eq!(std::fs::read(&existing).unwrap(), b"untouched");
    std::fs::remove_file(&existing).ok();

    // Drop server WHILE `stray_writer` is still alive (simulating a parked capture callback).
    let t0 = crate::time::now();
    drop(server);
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "InspectServer::drop deadlocked with a live SnapWriter clone"
    );

    // Submitting to the stray writer after shutdown fails immediately with ERR_SHUTDOWN.
    let (tx2, rx2) = std::sync::mpsc::sync_channel(1);
    stray_writer.submit(SnapWriteJob {
        window: "main".into(),
        frame: 2,
        path: std::env::temp_dir().join(format!("rune-insp-after-{}-{n}.png", std::process::id())),
        pixels: FramePixels {
            width: 2,
            height: 2,
            scale: 1.0,
            rgba: Arc::from([255u8; 16]),
        },
        reply: ReplyHandle::new(Some(json!(2)), tx2),
    });
    let resp2 = rx2
        .recv_timeout(Duration::from_secs(2))
        .expect("post-shutdown error reply");
    assert_eq!(resp2["error"]["code"], ERR_SHUTDOWN);
    drop(stray_writer);
    #[cfg(unix)]
    std::fs::remove_file(&sock_path).ok();
}

#[cfg(any(unix, windows))]
#[test]
fn client_notification_flood_is_bounded_and_overflow_gets_overloaded() {
    use std::io::{BufRead, BufReader, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::MAX_INFLIGHT_PER_CLIENT;
    use super::protocol::{ERR_OVERLOADED, Method};
    use super::transport::InspectServer;

    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let sock_path = {
        #[cfg(unix)]
        {
            std::env::temp_dir().join(format!("rune-insp-flood-{}-{n}.sock", std::process::id()))
        }
        #[cfg(windows)]
        {
            std::path::PathBuf::from(format!(
                r"\\.\pipe\rune-insp-flood-{}-{n}",
                std::process::id()
            ))
        }
    };

    let server = InspectServer::bind(&sock_path, true, Arc::new(|| {})).expect("bind");
    let (overloaded_tx, overloaded_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);

    let client_path = sock_path.clone();
    let client_thread = std::thread::spawn(move || {
        #[cfg(unix)]
        let mut writer = {
            let s = std::os::unix::net::UnixStream::connect(&client_path).expect("connect");
            s.set_read_timeout(Some(Duration::from_secs(5))).ok();
            s.set_write_timeout(Some(Duration::from_secs(5))).ok();
            s
        };
        #[cfg(windows)]
        let mut writer = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&client_path)
            .expect("open pipe");
        let mut reader = BufReader::new(writer.try_clone().expect("clone client"));

        // Phase 1: flood 200 wait notifications (no id) followed by hello(id=1).
        for _ in 0..200 {
            writer
                .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"wait\",\"params\":{\"frame\":999999}}\n")
                .expect("write wait notif");
        }
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"hello\"}\n")
            .expect("write hello 1");
        writer.flush().ok();
        let mut line = String::new();
        reader.read_line(&mut line).expect("read hello 1");
        let r1: Value = rune_json::parse_owned(&line).expect("json 1");
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"]["ok"], true);

        // Phase 2: flood MAX_INFLIGHT_PER_CLIENT + 16 snap notifications (no id), then hello(id=2).
        for i in 0..(MAX_INFLIGHT_PER_CLIENT + 16) {
            let msg = format!(
                "{{\"jsonrpc\":\"2.0\",\"method\":\"snap\",\"params\":{{\"path\":\"flood-{i}.png\"}}}}\n"
            );
            writer.write_all(msg.as_bytes()).expect("write snap notif");
        }
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"hello\"}\n")
            .expect("write hello 2");
        writer.flush().ok();
        line.clear();
        reader.read_line(&mut line).expect("read overload");
        let r2: Value = rune_json::parse_owned(&line).expect("json 2");
        assert_eq!(r2["id"], 2);
        assert_eq!(r2["error"]["code"], ERR_OVERLOADED);

        // Notify main thread that overflow was observed, then wait for permits to be released.
        overloaded_tx.send(()).expect("signal overloaded");
        release_rx.recv_timeout(Duration::from_secs(5)).expect("wait release");

        // Phase 3: after permits are freed, hello(id=3) succeeds cleanly.
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"hello\"}\n")
            .expect("write hello 3");
        writer.flush().ok();
        line.clear();
        reader.read_line(&mut line).expect("read hello 3");
        let r3: Value = rune_json::parse_owned(&line).expect("json 3");
        assert_eq!(r3["id"], 3);
        assert_eq!(r3["result"]["ok"], true);
    });

    // Wait for Phase 1 `hello` (proves 0 wait notifications were enqueued).
    let deadline = crate::time::now() + Duration::from_secs(5);
    let first = loop {
        if let Some(req) = server.try_recv() {
            break req;
        }
        assert!(crate::time::now() < deadline, "timed out waiting for hello 1");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(
        matches!(first.request.method, Method::Hello),
        "expected hello directly after wait-notification flood, got {:?}",
        first.request.method
    );
    first.reply.send_ok(json!({ "ok": true }));

    // Wait until client observed ERR_OVERLOADED in Phase 2.
    overloaded_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("client must observe ERR_OVERLOADED");

    // Drain everything queued from Phase 2: must be strictly capped at MAX_INFLIGHT_PER_CLIENT.
    let mut held = Vec::new();
    while let Some(req) = server.try_recv() {
        assert!(
            matches!(req.request.method, Method::Snap(_)),
            "expected queued snap notification, got {:?}",
            req.request.method
        );
        held.push(req);
    }
    assert_eq!(
        held.len(),
        MAX_INFLIGHT_PER_CLIENT,
        "client must not enqueue more than MAX_INFLIGHT_PER_CLIENT requests"
    );

    // Release permits and allow Phase 3 to proceed.
    drop(held);
    release_tx.send(()).expect("signal release");

    let deadline3 = crate::time::now() + Duration::from_secs(5);
    let third = loop {
        if let Some(req) = server.try_recv() {
            break req;
        }
        assert!(crate::time::now() < deadline3, "timed out waiting for hello 3");
        std::thread::sleep(Duration::from_millis(2));
    };
    assert!(matches!(third.request.method, Method::Hello));
    third.reply.send_ok(json!({ "ok": true }));

    client_thread.join().expect("client thread finished cleanly");
    drop(server);
    #[cfg(unix)]
    std::fs::remove_file(&sock_path).ok();
}

#[cfg(all(unix, not(target_arch = "wasm32")))]
#[test]
fn allowed_root_symlink_alias_permits_children_but_refuses_symlinks_inside_root() {
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;

    use super::recording::check_output_target_with_roots_for_test;

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if std::fs::symlink_metadata(&self.0)
                .is_ok_and(|m| m.file_type().is_symlink() || !m.is_dir())
            {
                std::fs::remove_file(&self.0).ok();
            } else {
                std::fs::remove_dir_all(&self.0).ok();
            }
        }
    }

    let base = std::env::temp_dir().join(format!("rune-root-alias-{}", std::process::id()));
    std::fs::remove_dir_all(&base).ok();
    let real_root = base.join("private_root");
    let alias_root = base.join("alias_root");
    let outside = base.join("outside");
    std::fs::create_dir_all(&real_root).expect("create real root");
    std::fs::create_dir_all(&outside).expect("create outside");
    symlink(&real_root, &alias_root).expect("create root alias symlink");
    let _cleanup = Cleanup(base);

    let canon_real = std::fs::canonicalize(&real_root).expect("canon real root");
    let roots = vec![
        (canon_real.clone(), canon_real.clone()),
        (alias_root.clone(), canon_real.clone()),
    ];

    // 1. Fresh nested file under the symlinked allowed-root alias (like macOS /var -> /private/var
    // or /tmp -> /private/tmp) succeeds and resolves under the canonical root.
    let ok_path = alias_root.join("nested/shot.png");
    let resolved = check_output_target_with_roots_for_test(&ok_path, "snap", &roots)
        .expect("path under allowed-root alias must succeed");
    assert_eq!(resolved, canon_real.join("nested/shot.png"));

    // 2. A symlink component strictly BELOW the allowed-root alias MUST still be refused.
    let inner_link_dir = real_root.join("escape_dir");
    symlink(&outside, &inner_link_dir).expect("create inner symlink dir");
    let err_dir = check_output_target_with_roots_for_test(
        &alias_root.join("escape_dir/shot.png"),
        "snap",
        &roots,
    )
    .expect_err("symlink directory inside allowed root must be refused");
    assert!(
        err_dir.contains("symlink"),
        "expected symlink error, got: {err_dir}"
    );

    // 3. A symlink leaf file strictly BELOW the allowed-root alias MUST still be refused.
    let inner_link_file = real_root.join("escape.png");
    symlink(outside.join("target.png"), &inner_link_file).expect("create inner symlink file");
    let err_file = check_output_target_with_roots_for_test(
        &alias_root.join("escape.png"),
        "snap",
        &roots,
    )
    .expect_err("symlink leaf inside allowed root must be refused");
    assert!(
        err_file.contains("symlink"),
        "expected symlink error, got: {err_file}"
    );

    // 4. On macOS, `/tmp` (symlink -> `/private/tmp`) is accepted as an OS temp root while
    // symlinks inside `/tmp` remain strictly refused.
    #[cfg(target_os = "macos")]
    {
        use super::recording::check_output_target_for;

        let mac_ok = PathBuf::from(format!("/tmp/rune-mac-alias-ok-{}.png", std::process::id()));
        std::fs::remove_file(&mac_ok).ok();
        check_output_target_for(&mac_ok, "snap")
            .expect("macOS /tmp alias must be accepted for fresh files");

        let mac_link = PathBuf::from(format!("/tmp/rune-mac-alias-link-{}", std::process::id()));
        std::fs::remove_file(&mac_link).ok();
        symlink(&outside, &mac_link).expect("create /tmp inner symlink");
        let _clean_link = Cleanup(mac_link.clone());
        let mac_err = check_output_target_for(&mac_link.join("out.png"), "snap")
            .expect_err("symlink inside macOS /tmp must still be refused");
        assert!(
            mac_err.contains("symlink"),
            "expected symlink error under /tmp, got: {mac_err}"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn record_reservation_and_private_staging_dir_prevent_toctou_and_cleanup() {
    use std::io::Write;
    use std::path::PathBuf;

    use super::recording::{PrivateStagingDir, open_new_guarded_file};

    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    let root = std::env::temp_dir().join(format!("rune-rec-stage-{}", std::process::id()));
    std::fs::remove_dir_all(&root).ok();
    std::fs::create_dir_all(&root).expect("create temp root");
    let _cleanup = Cleanup(root.clone());

    // 1. `open_new_guarded_file` atomically reserves a fresh path and refuses a second open.
    let target = root.join("clip.mp4");
    let (resolved, mut file) =
        open_new_guarded_file(&target, "record.start").expect("reserve destination");
    let err = open_new_guarded_file(&target, "record.start")
        .expect_err("second reservation on same path must be refused");
    assert!(
        err.contains("overwrite"),
        "expected overwrite refusal, got: {err}"
    );
    file.write_all(b"staged-mp4-bytes").expect("write reserved file");
    drop(file);
    assert_eq!(std::fs::read(&resolved).unwrap(), b"staged-mp4-bytes");

    // 2. `PrivateStagingDir` creates a unique owner-only (0o700 on Unix) directory and deletes
    // it recursively on drop.
    let staged_dir_path;
    {
        let stage_a = PrivateStagingDir::create("rune-rec-test").expect("stage A");
        let stage_b = PrivateStagingDir::create("rune-rec-test").expect("stage B");
        assert_ne!(stage_a.path(), stage_b.path(), "staging dirs must be unique");
        staged_dir_path = stage_a.path().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::symlink_metadata(&staged_dir_path)
                .expect("stat staging dir")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700, "staging dir must be 0700, got {mode:o}");
        }
        std::fs::write(stage_a.path().join("out.mp4"), b"dummy").expect("write staged file");
    }
    assert!(
        !staged_dir_path.exists(),
        "staging dir must be removed on drop"
    );
}

#[cfg(unix)]
#[test]
fn snap_writer_encodes_png_off_ui_thread() {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use super::transport::{InspectServer, ReplyHandle, SnapWriteJob};
    use crate::frame::capture::FramePixels;

    struct CleanPath(PathBuf);
    impl Drop for CleanPath {
        fn drop(&mut self) {
            std::fs::remove_file(&self.0).ok();
        }
    }

    let pid = std::process::id();
    let path = PathBuf::from(format!("/tmp/rune-insp-snap-{pid}.sock"));
    let png_path = PathBuf::from(format!("/tmp/rune-insp-shot-{pid}.png"));
    let _clean_sock = CleanPath(path.clone());
    let _clean_png = CleanPath(png_path.clone());
    std::fs::remove_file(&png_path).ok();

    let server = InspectServer::bind(&path, true, Arc::new(|| {})).unwrap();
    let writer = server.snap_writer().expect("snap writer active");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let reply = ReplyHandle::new(Some(json!(5)), tx);
    let pixels = FramePixels {
        width: 2,
        height: 2,
        scale: 2.0,
        rgba: Arc::from([255u8; 16]),
    };
    writer.submit(SnapWriteJob {
        window: "main".into(),
        frame: 11,
        path: png_path.clone(),
        pixels,
        reply,
    });
    let resp = rx.recv_timeout(Duration::from_secs(3)).expect("snap reply");
    assert_eq!(resp["id"], 5);
    assert_eq!(resp["result"]["frame"], 11);
    assert_eq!(resp["result"]["width"], 2);
    assert_eq!(resp["result"]["height"], 2);
    let bytes = std::fs::read(&png_path).expect("png written");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
}

#[test]
fn inspect_input_clipboard_and_custom_paste_formats_enforce_hardening() {
    // Valid clipboard and custom-format paste payloads parse over --inspect-socket.
    for ok in [
        r#"{"jsonrpc":"2.0","id":1,"method":"input","params":{"clipboard":{"text":"hi","formats":{"application/x-app":"v1","application/octet-stream":[0,255]}}}}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"input","params":{"type":"clipboard","text":"t","formats":{"text/csv":{"text":"a,b"}}}}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"input","params":{"type":"paste","text":"p","formats":{"application/x-bin":{"bytes":[1,2,3]}}}}"#,
    ] {
        let ParseOutcome::Request(req) = parse_line(ok) else {
            panic!("expected valid input request for {ok}");
        };
        assert!(matches!(req.method, Method::Input(_)));
    }

    // Invalid MIME keys, out-of-range byte entries, and filesystem "png" paths must be rejected.
    for bad in [
        r#"{"jsonrpc":"2.0","id":10,"method":"input","params":{"clipboard":{"png":"/etc/passwd"}}}"#,
        r#"{"jsonrpc":"2.0","id":11,"method":"input","params":{"type":"clipboard","png":"secret.png"}}"#,
        r#"{"jsonrpc":"2.0","id":12,"method":"input","params":{"paste":{"png":"secret.png"}}}"#,
        r#"{"jsonrpc":"2.0","id":13,"method":"input","params":{"paste":{"formats":{"bad mime":"x"}}}}"#,
        r#"{"jsonrpc":"2.0","id":14,"method":"input","params":{"clipboard":{"formats":{"application/x-bad":[256]}}}}"#,
        r#"{"jsonrpc":"2.0","id":15,"method":"input","params":{"clipboard":{"formats":{"application/x-bad":{"text":"a","bytes":[1]}}}}}"#,
    ] {
        let ParseOutcome::Error(Some(resp)) = parse_line(bad) else {
            panic!("expected invalid params error for {bad}");
        };
        assert_eq!(resp["error"]["code"], ERR_INVALID_PARAMS, "bad={bad}");
    }
}
