use super::*;

fn os_vec(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

#[test]
fn parse_handoff_fd_and_env_key_handle_edge_cases() {
    assert_eq!(parse_handoff_fd(None), None);
    for bad in ["", "-1", "0", "1", "2", "abc", "3x"] {
        assert_eq!(parse_handoff_fd(Some(OsStr::new(bad))), None, "bad={bad:?}");
    }
    assert_eq!(parse_handoff_fd(Some(OsStr::new("3"))), Some(3));
    assert_eq!(parse_handoff_fd(Some(OsStr::new("42"))), Some(42));
    assert_eq!(env_key("RUNE_UPDATE", "READY_FD"), "RUNE_UPDATE_READY_FD");
    assert_eq!(
        env_key("OPENCODE_UPDATE", "WAIT_FD"),
        "OPENCODE_UPDATE_WAIT_FD"
    );
    assert_eq!(
        env_key("OPENCODE_UPDATE_", "WARMED"),
        "OPENCODE_UPDATE_WARMED"
    );
}

#[test]
fn strip_pca_compat_layers_only_drops_assistant_shims() {
    let cases = [
        ("", None),
        ("WIN8RTM", None),
        ("WIN8RTM RunAsInvoker", None),
        ("CustomInstaller MyDetectorsAppHealth", None),
        ("DetectorsAppHealth", Some("")),
        ("Installer", Some("")),
        ("DetectorsAppHealth Installer", Some("")),
        (
            "  DetectorsAppHealth   WIN8RTM   Installer  RunAsInvoker ",
            Some("WIN8RTM RunAsInvoker"),
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(
            strip_pca_compat_layers(input).as_deref(),
            expected,
            "input={input:?}"
        );
    }
}

#[test]
fn is_inside_install_dir_is_component_wise_and_case_insensitive() {
    let cases = [
        ("/opt/App", "/opt/App", true),
        ("/opt/App/", "/opt/App", true),
        ("/opt/app/bin/tool", "/opt/App", true),
        ("/opt/App/./sub", "/opt/App", true),
        ("/opt/AppData", "/opt/App", false),
        ("/opt/AppData/sub", "/opt/App", false),
        ("/opt/App/../AppData", "/opt/App", false),
        ("/opt", "/opt/App", false),
        ("/opt/App", "", false),
        ("/opt/App", ".", false),
    ];
    for (cand, dir, want) in cases {
        assert_eq!(
            is_inside_install_dir(Path::new(cand), Path::new(dir)),
            want,
            "{cand} vs {dir}"
        );
    }
    #[cfg(target_os = "windows")]
    for (cand, dir, want) in [
        (r"C:\App\bin", r"c:\app", true),
        (r"\\?\C:\App\bin", r"C:\App", true),
        (r"C:\AppData", r"C:\App", false),
        (r"C:\App\..\AppData", r"C:\App", false),
    ] {
        assert_eq!(
            is_inside_install_dir(Path::new(cand), Path::new(dir)),
            want,
            "{cand} vs {dir}"
        );
    }
}

#[test]
fn without_relaunch_drops_strips_input_drivers_and_preserves_order() {
    assert_eq!(RELAUNCH_DROPS, &["--window-script", "--inspect-socket"]);
    let kept = without_relaunch_drops(os_vec(&[
        "--dirs-root",
        "/tmp/isolated",
        "--window-script",
        "drive.txt",
        "--inspect-socket=/tmp/sock",
        "--inspect-background",
        "--trace",
        "out.json",
        "--window-script=inline.txt",
        "--inspect-socket",
        "other.sock",
        "--",
        "file.rs",
    ]));
    assert_eq!(
        kept,
        os_vec(&[
            "--dirs-root",
            "/tmp/isolated",
            "--trace",
            "out.json",
            "--",
            "file.rs"
        ])
    );
}

#[test]
fn ready_receipt_formats_sanitizes_and_writes_atomically() {
    let receipt = ReadyReceipt::new(42, "com.example/app\\main", 123, "0.1.0");
    assert_eq!(receipt.file_name(), "com.example_app_main.42");
    assert_eq!(
        receipt.to_json(),
        r#"{"pid":42,"bundle_id":"com.example/app\\main","ready_ms":123,"rune":"0.1.0"}"#
    );
    assert!(receipt.write_in(None).is_none());
    assert!(receipt.write_in(Some(OsStr::new(""))).is_none());

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let nanos = crate::time::system_now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("rune-core-receipt-{}-{nanos}", std::process::id()));
        let dir = root.join("ready");
        let path = receipt.write_in(Some(dir.as_os_str())).unwrap().unwrap();
        assert_eq!(path, dir.join("com.example_app_main.42"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.ends_with('\n') && text.lines().count() == 1);
        let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["pid"], 42);
        assert_eq!(parsed["bundle_id"], "com.example/app\\main");
        assert_eq!(parsed["ready_ms"], 123);
        assert_eq!(parsed["rune"], "0.1.0");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn assert_single_test_thread() {
    // `libtest` always spawns one worker thread for each test body even under `--test-threads=1`
    // while parking its main thread until the test finishes, so a fresh `--exact --test-threads=1`
    // subprocess has at most 2 OS threads (parked harness main + this test thread) and zero
    // concurrent threads reading or writing `environ`.
    #[cfg(target_os = "linux")]
    {
        let count = std::fs::read_dir("/proc/self/task")
            .map(Iterator::count)
            .expect("read /proc/self/task");
        assert!(
            count <= 2,
            "expected at most 2 OS threads (parked libtest main + 1 test thread), got {count}"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix_subprocess_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const CHILD_MODE: &str = "RUNE_HANDOFF_TEST_CHILD";

    #[allow(unsafe_code)]
    fn make_pipe() -> (i32, i32) {
        let mut fds = [-1i32; 2];
        // SAFETY: `fds` is a 2-element output buffer for `libc::pipe`.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        for fd in fds {
            // SAFETY: marks both ends `FD_CLOEXEC` by default so parallel tests never inherit them.
            unsafe {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        (fds[0], fds[1])
    }

    #[allow(unsafe_code)]
    fn close_raw(fd: i32) {
        // SAFETY: closes a valid pipe descriptor owned by this test.
        unsafe {
            let _ = libc::close(fd);
        }
    }

    #[allow(unsafe_code)]
    fn fd_flags(fd: i32) -> (i32, i32) {
        // SAFETY: queries `F_GETFD` and `F_GETFL` on a live descriptor in this process.
        unsafe {
            (
                libc::fcntl(fd, libc::F_GETFD),
                libc::fcntl(fd, libc::F_GETFL),
            )
        }
    }

    #[allow(unsafe_code)]
    fn spawn_child(
        test_name: &str,
        mode: &str,
        envs: &[(&str, String)],
        inherit_fds: &[i32],
        pipe_stderr: bool,
    ) -> std::process::Child {
        let exe = std::env::current_exe().expect("current test exe");
        let mut cmd = Command::new(exe);
        cmd.arg("--exact")
            .arg(test_name)
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(CHILD_MODE, mode)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(if pipe_stderr {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        for prefix in ["RUNE_UPDATE", "OPENCODE_UPDATE"] {
            for suffix in ["READY_FD", "WAIT_FD", "PREV_PID", "WARMED", "STDERR_PIPE"] {
                cmd.env_remove(format!("{prefix}_{suffix}"));
            }
        }
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let inherit = inherit_fds.to_vec();
        // SAFETY: async-signal-safe `fcntl(fd, F_SETFD, 0)` clears `FD_CLOEXEC` only for the
        // explicitly passed pipe descriptors right before `exec`.
        unsafe {
            cmd.pre_exec(move || {
                for &fd in &inherit {
                    if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        cmd.spawn().expect("spawn handoff test child")
    }

    #[allow(unsafe_code)]
    fn file_from_raw(fd: i32) -> std::fs::File {
        // SAFETY: takes sole ownership of an open pipe descriptor created by `make_pipe`.
        unsafe { std::fs::File::from_raw_fd(fd) }
    }

    fn scratch_path(tag: &str) -> PathBuf {
        let nanos = crate::time::system_now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("rune-handoff-{tag}-{}-{nanos}", std::process::id()))
    }

    #[allow(unsafe_code)]
    #[test]
    fn pipe_m_r_eof_flags_dual_prefix_precedence_and_scrub() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("m_r_dual") {
            let expected_fd: i32 = crate::env::var("TEST_EXPECTED_FD")
                .unwrap()
                .parse()
                .unwrap();
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(Some("OPENCODE_UPDATE")) };
            // Both prefixes must be scrubbed.
            for p in ["RUNE_UPDATE", "OPENCODE_UPDATE"] {
                for s in ["READY_FD", "PREV_PID", "WARMED"] {
                    let k = format!("{p}_{s}");
                    assert!(crate::env::var_os(&k).is_none(), "{k} was not scrubbed");
                }
            }
            assert_eq!(
                peek_prev_pid(),
                7777,
                "RUNE_UPDATE_PREV_PID takes precedence"
            );
            assert_eq!(take_prev_pid(), 7777);
            assert_eq!(take_prev_pid(), 0);
            assert!(is_update_warmed());

            let (fd_fl, status_fl) = fd_flags(expected_fd);
            assert_ne!(fd_fl & libc::FD_CLOEXEC, 0, "FD_CLOEXEC must be set");
            assert_ne!(status_fl & libc::O_NONBLOCK, 0, "O_NONBLOCK must be set");

            // Idempotent re-entry must do nothing.
            enter_if_not_yet();
            signal_ready();
            // Second signal_ready is an idempotent no-op.
            signal_ready();
            return;
        }

        let (r_primary, w_primary) = make_pipe();
        let (r_legacy, w_legacy) = make_pipe();
        let mut child = spawn_child(
            "handoff::tests::unix_subprocess_tests::pipe_m_r_eof_flags_dual_prefix_precedence_and_scrub",
            "m_r_dual",
            &[
                ("TEST_EXPECTED_FD", w_primary.to_string()),
                ("RUNE_UPDATE_READY_FD", w_primary.to_string()),
                ("OPENCODE_UPDATE_READY_FD", w_legacy.to_string()),
                ("RUNE_UPDATE_PREV_PID", "7777".to_owned()),
                ("OPENCODE_UPDATE_PREV_PID", "1111".to_owned()),
                ("OPENCODE_UPDATE_WARMED", "1".to_owned()),
            ],
            &[w_primary, w_legacy],
            false,
        );
        close_raw(w_primary);
        close_raw(w_legacy);

        let mut primary_bytes = Vec::new();
        file_from_raw(r_primary)
            .read_to_end(&mut primary_bytes)
            .unwrap();
        let mut legacy_bytes = Vec::new();
        file_from_raw(r_legacy)
            .read_to_end(&mut legacy_bytes)
            .unwrap();
        let status = child.wait().unwrap();
        assert!(status.success(), "child failed: {status}");
        assert_eq!(primary_bytes, b"MR");
        assert!(
            legacy_bytes.is_empty(),
            "legacy fd must not be written when RUNE_UPDATE_READY_FD is set"
        );
    }

    #[allow(unsafe_code)]
    #[test]
    fn legacy_only_fallback_and_unscrubbed_enter_if_not_yet() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("legacy_only") {
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(Some("OPENCODE_UPDATE")) };
            assert!(crate::env::var_os("OPENCODE_UPDATE_READY_FD").is_none());
            assert!(crate::env::var_os("OPENCODE_UPDATE_PREV_PID").is_none());
            assert!(crate::env::var_os("OPENCODE_UPDATE_WARMED").is_none());
            assert_eq!(take_prev_pid(), 4321);
            assert!(is_update_warmed());
            signal_ready();
            return;
        }
        if crate::env::var(CHILD_MODE).as_deref() == Some("lazy_no_scrub") {
            enter_if_not_yet();
            assert!(
                crate::env::var_os("RUNE_UPDATE_READY_FD").is_some(),
                "scrub_env=false must keep env intact"
            );
            assert_eq!(peek_prev_pid(), 9999);
            signal_ready();
            return;
        }

        let (r_leg, w_leg) = make_pipe();
        let mut child1 = spawn_child(
            "handoff::tests::unix_subprocess_tests::legacy_only_fallback_and_unscrubbed_enter_if_not_yet",
            "legacy_only",
            &[
                ("OPENCODE_UPDATE_READY_FD", w_leg.to_string()),
                ("OPENCODE_UPDATE_PREV_PID", "4321".to_owned()),
                ("OPENCODE_UPDATE_WARMED", "1".to_owned()),
            ],
            &[w_leg],
            false,
        );
        close_raw(w_leg);
        let mut leg_bytes = Vec::new();
        file_from_raw(r_leg).read_to_end(&mut leg_bytes).unwrap();
        assert!(child1.wait().unwrap().success());
        assert_eq!(leg_bytes, b"MR");

        let (r_lazy, w_lazy) = make_pipe();
        let mut child2 = spawn_child(
            "handoff::tests::unix_subprocess_tests::legacy_only_fallback_and_unscrubbed_enter_if_not_yet",
            "lazy_no_scrub",
            &[
                ("RUNE_UPDATE_READY_FD", w_lazy.to_string()),
                ("RUNE_UPDATE_PREV_PID", "9999".to_owned()),
            ],
            &[w_lazy],
            false,
        );
        close_raw(w_lazy);
        let mut lazy_bytes = Vec::new();
        file_from_raw(r_lazy).read_to_end(&mut lazy_bytes).unwrap();
        assert!(child2.wait().unwrap().success());
        assert_eq!(lazy_bytes, b"MR");
    }

    #[allow(unsafe_code)]
    #[test]
    fn stdio_fd_rejection_leaves_stderr_intact() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("stdio_reject") {
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(None) };
            assert!(crate::env::var_os("RUNE_UPDATE_READY_FD").is_none());
            signal_ready();
            writeln!(io::stderr(), "STDERR_ALIVE").ok();
            return;
        }

        let child = spawn_child(
            "handoff::tests::unix_subprocess_tests::stdio_fd_rejection_leaves_stderr_intact",
            "stdio_reject",
            &[("RUNE_UPDATE_READY_FD", "2".to_owned())],
            &[],
            true,
        );
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("STDERR_ALIVE"), "stderr={stderr:?}");
        assert!(
            !stderr.starts_with('M'),
            "fd 2 must never receive 'M': {stderr:?}"
        );
    }

    #[allow(unsafe_code)]
    #[test]
    fn cloexec_prevents_grandchild_from_inheriting_ready_fd() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("cloexec_grandchild") {
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(None) };
            let mut grand = Command::new("/bin/sh")
                .args(["-c", "sleep 0.4"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn grandchild");
            // Signal ready and close READY_FD while grandchild is still sleeping.
            signal_ready();
            grand.wait().ok();
            return;
        }

        let (r_ready, w_ready) = make_pipe();
        let mut child = spawn_child(
            "handoff::tests::unix_subprocess_tests::cloexec_prevents_grandchild_from_inheriting_ready_fd",
            "cloexec_grandchild",
            &[("RUNE_UPDATE_READY_FD", w_ready.to_string())],
            &[w_ready],
            false,
        );
        close_raw(w_ready);

        let started = crate::time::now();
        let mut bytes = Vec::new();
        file_from_raw(r_ready).read_to_end(&mut bytes).unwrap();
        let eof_elapsed = started.elapsed();
        assert_eq!(bytes, b"MR");
        assert!(
            eof_elapsed < Duration::from_millis(300),
            "READY_FD should hit EOF before grandchild's 400 ms sleep finishes (took {eof_elapsed:?})"
        );
        assert!(child.wait().unwrap().success());
    }

    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    #[test]
    fn linux_m_wait_g_stderr_devnull_and_r_handshake() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("linux_m_g_r") {
            let sentinel = PathBuf::from(crate::env::var("TEST_SENTINEL").unwrap());
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(None) };
            // Post-'G': stderr must now point to /dev/null and marker file can be created.
            std::fs::write(&sentinel, b"woke").unwrap();
            writeln!(io::stderr(), "POST_G_MUST_NOT_REACH_PARENT").ok();
            signal_ready();
            return;
        }

        let sentinel = scratch_path("m-g-r");
        let (r_ready, w_ready) = make_pipe();
        let (r_wait, w_wait) = make_pipe();
        let child = spawn_child(
            "handoff::tests::unix_subprocess_tests::linux_m_wait_g_stderr_devnull_and_r_handshake",
            "linux_m_g_r",
            &[
                ("TEST_SENTINEL", sentinel.to_string_lossy().into_owned()),
                ("RUNE_UPDATE_READY_FD", w_ready.to_string()),
                ("RUNE_UPDATE_WAIT_FD", r_wait.to_string()),
                ("RUNE_UPDATE_STDERR_PIPE", "1".to_owned()),
            ],
            &[w_ready, r_wait],
            true,
        );
        close_raw(w_ready);
        close_raw(r_wait);

        let mut ready_reader = file_from_raw(r_ready);
        let mut wait_writer = file_from_raw(w_wait);

        let mut b = [0u8; 1];
        ready_reader.read_exact(&mut b).unwrap();
        assert_eq!(b[0], b'M');
        std::thread::sleep(Duration::from_millis(30));
        assert!(!sentinel.exists(), "child must remain parked until 'G'");

        wait_writer.write_all(b"G").unwrap();
        drop(wait_writer);

        let mut rest = Vec::new();
        ready_reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"R");

        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert!(sentinel.exists(), "child should have woken after 'G'");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("POST_G_MUST_NOT_REACH_PARENT"),
            "stderr was not redirected to /dev/null: {stderr:?}"
        );
        std::fs::remove_file(&sentinel).ok();
    }

    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    #[test]
    fn linux_post_g_stderr_redirect_clears_cloexec_for_children() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("linux_stderr_no_cloexec") {
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(None) };
            let (fd_fl, _) = fd_flags(2);
            assert!(fd_fl >= 0, "fcntl(2, F_GETFD) failed");
            assert_eq!(
                fd_fl & libc::FD_CLOEXEC,
                0,
                "fd 2 must NOT have FD_CLOEXEC after post-'G' redirect"
            );
            let status = Command::new("/bin/sh")
                .args(["-c", "test -w /dev/fd/2 && echo CHILD_STDERR >&2"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .status()
                .expect("spawn child shell");
            assert!(
                status.success(),
                "child shell must inherit an open fd 2 across execve: {status}"
            );
            signal_ready();
            return;
        }

        let (r_ready, w_ready) = make_pipe();
        let (r_wait, w_wait) = make_pipe();
        let child = spawn_child(
            "handoff::tests::unix_subprocess_tests::linux_post_g_stderr_redirect_clears_cloexec_for_children",
            "linux_stderr_no_cloexec",
            &[
                ("RUNE_UPDATE_READY_FD", w_ready.to_string()),
                ("RUNE_UPDATE_WAIT_FD", r_wait.to_string()),
                ("RUNE_UPDATE_STDERR_PIPE", "1".to_owned()),
            ],
            &[w_ready, r_wait],
            true,
        );
        close_raw(w_ready);
        close_raw(r_wait);

        let mut ready_reader = file_from_raw(r_ready);
        let mut wait_writer = file_from_raw(w_wait);
        let mut b = [0u8; 1];
        ready_reader.read_exact(&mut b).unwrap();
        assert_eq!(b[0], b'M');
        wait_writer.write_all(b"G").unwrap();
        drop(wait_writer);

        let mut rest = Vec::new();
        ready_reader.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"R");

        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "child failed: {:?}", out.status);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            !stderr.contains("CHILD_STDERR"),
            "grandchild stderr should go to /dev/null, not parent pipe: {stderr:?}"
        );
    }

    #[cfg(target_os = "linux")]
    #[allow(unsafe_code)]
    #[test]
    fn linux_wait_gate_eof_and_invalid_byte_exit_without_atexit() {
        static ATEXIT_PATH: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        extern "C" fn write_atexit_sentinel() {
            if let Ok(guard) = ATEXIT_PATH.lock()
                && let Some(path) = guard.as_ref()
            {
                std::fs::write(path, b"atexit").ok();
            }
        }

        if crate::env::var(CHILD_MODE).as_deref() == Some("linux_abort") {
            let sentinel = PathBuf::from(crate::env::var("TEST_SENTINEL").unwrap());
            *ATEXIT_PATH.lock().unwrap() = Some(sentinel.clone());
            // SAFETY: registers a plain `extern "C"` function with no captured state.
            unsafe {
                libc::atexit(write_atexit_sentinel);
            }
            assert_single_test_thread();
            // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread is
            // parked waiting for this single test thread, so nothing else reads/writes `environ`.
            unsafe { enter_main(None) };
            // Must never be reached when supervisor closes or sends an invalid byte.
            std::fs::write(&sentinel, b"continued").ok();
            return;
        }

        const TEST: &str = "handoff::tests::unix_subprocess_tests::linux_wait_gate_eof_and_invalid_byte_exit_without_atexit";
        for (tag, valid_ready, token) in [
            ("wait-no-ready", false, None),
            ("eof", true, None),
            ("badbyte", true, Some(b'X')),
        ] {
            let sentinel = scratch_path(tag);
            let (r_ready, w_ready) = make_pipe();
            let (r_wait, w_wait) = make_pipe();
            let (ready_val, inherit): (String, Vec<i32>) = if valid_ready {
                (w_ready.to_string(), vec![w_ready, r_wait])
            } else {
                ("2".to_owned(), vec![r_wait])
            };
            let mut child = spawn_child(
                TEST,
                "linux_abort",
                &[
                    ("TEST_SENTINEL", sentinel.to_string_lossy().into_owned()),
                    ("RUNE_UPDATE_READY_FD", ready_val),
                    ("RUNE_UPDATE_WAIT_FD", r_wait.to_string()),
                ],
                &inherit,
                false,
            );
            close_raw(w_ready);
            close_raw(r_wait);
            let mut ready_reader = file_from_raw(r_ready);
            let mut wait_writer = file_from_raw(w_wait);
            if valid_ready {
                let mut b = [0u8; 1];
                ready_reader.read_exact(&mut b).unwrap();
                assert_eq!(b[0], b'M');
                if let Some(byte) = token {
                    wait_writer.write_all(&[byte]).unwrap();
                }
            }
            drop(wait_writer);
            let mut rest = Vec::new();
            ready_reader.read_to_end(&mut rest).unwrap();
            assert!(rest.is_empty(), "{tag}: aborted child must not write 'R'");
            assert_eq!(
                child.wait().unwrap().code(),
                Some(0),
                "{tag}: must _exit(0)"
            );
            assert!(
                !sentinel.exists(),
                "{tag}: _exit(0) must skip atexit and never continue"
            );
        }
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod ready_dir_subprocess_tests {
    use super::*;
    use std::process::{Command, Stdio};

    const CHILD_MODE: &str = "RUNE_READY_DIR_TEST_CHILD";
    const EXPECTED_DIR: &str = "RUNE_READY_DIR_EXPECTED";

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = crate::time::system_now()
            .duration_since(crate::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rune-ready-dir-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    fn run_child(test_name: &str, mode: &str, dir: &Path) {
        let exe = std::env::current_exe().expect("current test exe");
        let out = Command::new(exe)
            .arg("--exact")
            .arg(test_name)
            .arg("--nocapture")
            .arg("--test-threads=1")
            .env(CHILD_MODE, mode)
            .env(EXPECTED_DIR, dir)
            .env(READY_DIR_ENV, dir)
            .env_remove("RUNE_UPDATE_READY_FD")
            .env_remove("RUNE_UPDATE_WAIT_FD")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run ready-dir child");
        assert!(
            out.status.success(),
            "mode={mode} failed: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[allow(unsafe_code)]
    #[test]
    fn enter_main_scrubs_ready_dir_while_caching_it_for_receipts() {
        if let Some(mode) = crate::env::var(CHILD_MODE) {
            let expected = PathBuf::from(crate::env::var_os(EXPECTED_DIR).unwrap());
            match mode.as_str() {
                "scrub" => {
                    assert_single_test_thread();
                    // SAFETY: fresh `--exact --test-threads=1` subprocess where libtest's main thread
                    // is parked waiting for this single test thread (no concurrent `environ` access).
                    unsafe { enter_main(None) };
                    assert!(
                        crate::env::var_os(READY_DIR_ENV).is_none(),
                        "enter_main must scrub RUNE_READY_DIR so children never inherit it"
                    );
                    assert_eq!(ready_dir_cached(), Some(expected.as_path()));
                    assert_eq!(resolve_ready_dir().as_deref(), Some(expected.as_path()));
                    let receipt =
                        ReadyReceipt::new(std::process::id(), "com.example.scrub", 9, "0.1.0");
                    let written = receipt.write_from_env().expect("cached dir").unwrap();
                    assert!(written.starts_with(&expected));
                    assert!(written.is_file());
                }
                "fallback" => {
                    assert!(ready_dir_cached().is_none());
                    assert_eq!(resolve_ready_dir().as_deref(), Some(expected.as_path()));
                    let receipt =
                        ReadyReceipt::new(std::process::id(), "com.example.fallback", 9, "0.1.0");
                    let written = receipt.write_from_env().expect("env fallback").unwrap();
                    assert!(written.starts_with(&expected));
                    assert!(written.is_file());
                }
                "lazy_no_scrub" => {
                    enter_if_not_yet();
                    assert!(
                        crate::env::var_os(READY_DIR_ENV).is_some(),
                        "enter_if_not_yet must keep RUNE_READY_DIR intact"
                    );
                    assert_eq!(ready_dir_cached(), Some(expected.as_path()));
                }
                other => panic!("unexpected mode {other}"),
            }
            return;
        }

        const TEST: &str = "handoff::tests::ready_dir_subprocess_tests::enter_main_scrubs_ready_dir_while_caching_it_for_receipts";
        for mode in ["scrub", "fallback", "lazy_no_scrub"] {
            let dir = scratch_dir(mode);
            run_child(TEST, mode, &dir);
            std::fs::remove_dir_all(&dir).ok();
        }
    }
}
