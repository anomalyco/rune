//! Single-threaded subprocess integration tests for `unsafe fn rune_core::handoff::enter_main`.
//!
//! Built with `harness = false` so child processes run directly on `fn main()` with zero `libtest`
//! worker threads (asserted via `/proc/self/task == 1` on Linux before every `enter_main` call).

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod native {
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use rune_core::handoff::{
        READY_DIR_ENV, ReadyReceipt, enter_main, ready_dir_cached, resolve_ready_dir,
    };

    const CHILD_MODE: &str = "RUNE_HANDOFF_SCRUB_CHILD";
    const EXPECTED_DIR: &str = "RUNE_READY_DIR_EXPECTED";

    pub(super) fn assert_single_threaded() {
        #[cfg(target_os = "linux")]
        assert_eq!(
            std::fs::read_dir("/proc/self/task")
                .map(Iterator::count)
                .ok(),
            Some(1),
            "harness=false child must have exactly 1 OS thread before calling unsafe enter_main"
        );
    }

    fn scratch_dir(tag: &str) -> PathBuf {
        let nanos = rune_core::time::system_now()
            .duration_since(rune_core::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rune-handoff-scrub-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[allow(unsafe_code)]
    fn run_ready_dir_scrub_child() {
        let expected = PathBuf::from(rune_core::env::var_os(EXPECTED_DIR).unwrap());
        assert_single_threaded();
        // SAFETY: `harness = false` process on `fn main()` with zero other threads spawned.
        unsafe { enter_main(None) };
        assert!(
            rune_core::env::var_os(READY_DIR_ENV).is_none(),
            "enter_main must scrub RUNE_READY_DIR so children never inherit it"
        );
        assert_eq!(ready_dir_cached(), Some(expected.as_path()));
        assert_eq!(resolve_ready_dir().as_deref(), Some(expected.as_path()));
        let receipt = ReadyReceipt::new(std::process::id(), "com.example.scrub", 9, "0.1.0");
        let written = receipt.write_from_env().expect("cached dir").unwrap();
        assert!(written.starts_with(&expected));
        assert!(written.is_file());
    }

    fn test_enter_main_scrubs_ready_dir_while_caching_it_for_receipts() {
        let dir = scratch_dir("ready-dir");
        let exe = std::env::current_exe().expect("current test exe");
        let out = Command::new(exe)
            .env(CHILD_MODE, "ready_dir_scrub")
            .env(EXPECTED_DIR, &dir)
            .env(READY_DIR_ENV, &dir)
            .env_remove("RUNE_UPDATE_READY_FD")
            .env_remove("RUNE_UPDATE_WAIT_FD")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run ready-dir scrub child");
        assert!(
            out.status.success(),
            "ready_dir_scrub failed: status={} stderr={}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod unix {
        use std::io::{self, Read, Write};
        use std::os::unix::io::FromRawFd;
        use std::os::unix::process::CommandExt;
        #[cfg(target_os = "linux")]
        use std::path::PathBuf;
        use std::process::{Command, Stdio};
        use std::time::Duration;

        use rune_core::handoff::{
            enter_if_not_yet, enter_main, is_update_warmed, peek_prev_pid, signal_ready,
            take_prev_pid,
        };

        #[cfg(target_os = "linux")]
        use super::scratch_dir;
        use super::{CHILD_MODE, assert_single_threaded};

        #[allow(unsafe_code)]
        fn make_pipe() -> (i32, i32) {
            let mut fds = [-1i32; 2];
            // SAFETY: `fds` is a 2-element output buffer for `libc::pipe`.
            assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
            for fd in fds {
                // SAFETY: marks both ends `FD_CLOEXEC` by default so child processes never inherit them.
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
        fn file_from_raw(fd: i32) -> std::fs::File {
            // SAFETY: takes sole ownership of an open pipe descriptor created by `make_pipe`.
            unsafe { std::fs::File::from_raw_fd(fd) }
        }

        #[allow(unsafe_code)]
        fn spawn_child(
            mode: &str,
            envs: &[(&str, String)],
            inherit_fds: &[i32],
            pipe_stderr: bool,
        ) -> std::process::Child {
            let exe = std::env::current_exe().expect("current test exe");
            let mut cmd = Command::new(exe);
            cmd.env(CHILD_MODE, mode)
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
            cmd.spawn().expect("spawn handoff scrub child")
        }

        #[allow(unsafe_code)]
        pub(super) fn dispatch_child(mode: &str) -> bool {
            match mode {
                "m_r_dual" => {
                    let expected_fd: i32 = rune_core::env::var("TEST_EXPECTED_FD")
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(Some("OPENCODE_UPDATE")) };
                    for p in ["RUNE_UPDATE", "OPENCODE_UPDATE"] {
                        for s in ["READY_FD", "PREV_PID", "WARMED"] {
                            let k = format!("{p}_{s}");
                            assert!(rune_core::env::var_os(&k).is_none(), "{k} was not scrubbed");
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

                    enter_if_not_yet();
                    signal_ready();
                    signal_ready();
                    true
                }
                "legacy_only" => {
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(Some("OPENCODE_UPDATE")) };
                    assert!(rune_core::env::var_os("OPENCODE_UPDATE_READY_FD").is_none());
                    assert!(rune_core::env::var_os("OPENCODE_UPDATE_PREV_PID").is_none());
                    assert!(rune_core::env::var_os("OPENCODE_UPDATE_WARMED").is_none());
                    assert_eq!(take_prev_pid(), 4321);
                    assert!(is_update_warmed());
                    signal_ready();
                    true
                }
                "stdio_reject" => {
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(None) };
                    assert!(rune_core::env::var_os("RUNE_UPDATE_READY_FD").is_none());
                    signal_ready();
                    writeln!(io::stderr(), "STDERR_ALIVE").ok();
                    true
                }
                "cloexec_grandchild" => {
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(None) };
                    let mut grand = Command::new("/bin/sh")
                        .args(["-c", "sleep 0.4"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                        .expect("spawn grandchild");
                    signal_ready();
                    grand.wait().ok();
                    true
                }
                #[cfg(target_os = "linux")]
                "linux_m_g_r" => {
                    let sentinel = PathBuf::from(rune_core::env::var("TEST_SENTINEL").unwrap());
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(None) };
                    std::fs::write(&sentinel, b"woke").unwrap();
                    writeln!(io::stderr(), "POST_G_MUST_NOT_REACH_PARENT").ok();
                    signal_ready();
                    true
                }
                #[cfg(target_os = "linux")]
                "linux_stderr_no_cloexec" => {
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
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
                    true
                }
                #[cfg(target_os = "linux")]
                "linux_abort" => {
                    static ATEXIT_PATH: std::sync::Mutex<Option<PathBuf>> =
                        std::sync::Mutex::new(None);
                    extern "C" fn write_atexit_sentinel() {
                        if let Ok(guard) = ATEXIT_PATH.lock()
                            && let Some(path) = guard.as_ref()
                        {
                            std::fs::write(path, b"atexit").ok();
                        }
                    }

                    let sentinel = PathBuf::from(rune_core::env::var("TEST_SENTINEL").unwrap());
                    *ATEXIT_PATH.lock().unwrap() = Some(sentinel.clone());
                    // SAFETY: registers a plain `extern "C"` function with no captured state.
                    unsafe {
                        libc::atexit(write_atexit_sentinel);
                    }
                    assert_single_threaded();
                    // SAFETY: `harness = false` process on `fn main()` with 1 OS thread.
                    unsafe { enter_main(None) };
                    std::fs::write(&sentinel, b"continued").ok();
                    true
                }
                _ => false,
            }
        }

        fn test_pipe_m_r_eof_flags_dual_prefix_precedence_and_scrub() {
            let (r_primary, w_primary) = make_pipe();
            let (r_legacy, w_legacy) = make_pipe();
            let mut child = spawn_child(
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

        fn test_legacy_only_fallback_and_scrub() {
            let (r_leg, w_leg) = make_pipe();
            let mut child = spawn_child(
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
            assert!(child.wait().unwrap().success());
            assert_eq!(leg_bytes, b"MR");
        }

        fn test_stdio_fd_rejection_leaves_stderr_intact() {
            let child = spawn_child(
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

        fn test_cloexec_prevents_grandchild_from_inheriting_ready_fd() {
            let (r_ready, w_ready) = make_pipe();
            let mut child = spawn_child(
                "cloexec_grandchild",
                &[("RUNE_UPDATE_READY_FD", w_ready.to_string())],
                &[w_ready],
                false,
            );
            close_raw(w_ready);

            let started = rune_core::time::now();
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
        fn test_linux_m_wait_g_stderr_devnull_and_r_handshake() {
            let sentinel = scratch_dir("m-g-r");
            let (r_ready, w_ready) = make_pipe();
            let (r_wait, w_wait) = make_pipe();
            let child = spawn_child(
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
        fn test_linux_post_g_stderr_redirect_clears_cloexec_for_children() {
            let (r_ready, w_ready) = make_pipe();
            let (r_wait, w_wait) = make_pipe();
            let child = spawn_child(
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
        fn test_linux_wait_gate_eof_and_invalid_byte_exit_without_atexit() {
            for (tag, valid_ready, token) in [
                ("wait-no-ready", false, None),
                ("eof", true, None),
                ("badbyte", true, Some(b'X')),
            ] {
                let sentinel = scratch_dir(tag);
                let (r_ready, w_ready) = make_pipe();
                let (r_wait, w_wait) = make_pipe();
                let (ready_val, inherit): (String, Vec<i32>) = if valid_ready {
                    (w_ready.to_string(), vec![w_ready, r_wait])
                } else {
                    ("2".to_owned(), vec![r_wait])
                };
                let mut child = spawn_child(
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

        pub(super) fn run_all() {
            test_pipe_m_r_eof_flags_dual_prefix_precedence_and_scrub();
            test_legacy_only_fallback_and_scrub();
            test_stdio_fd_rejection_leaves_stderr_intact();
            test_cloexec_prevents_grandchild_from_inheriting_ready_fd();
            #[cfg(target_os = "linux")]
            {
                test_linux_m_wait_g_stderr_devnull_and_r_handshake();
                test_linux_post_g_stderr_redirect_clears_cloexec_for_children();
                test_linux_wait_gate_eof_and_invalid_byte_exit_without_atexit();
            }
        }
    }

    #[derive(Default)]
    struct Cli {
        list: bool,
        exact: bool,
        ignored_only: bool,
        include_ignored: bool,
        filters: Vec<String>,
        skips: Vec<String>,
    }

    fn parse_cli<I: IntoIterator<Item = String>>(args: I) -> Cli {
        let mut cli = Cli::default();
        let mut iter = args.into_iter();
        let mut positional_only = false;
        while let Some(arg) = iter.next() {
            if positional_only {
                cli.filters.push(arg);
                continue;
            }
            match arg.as_str() {
                "--" => positional_only = true,
                "--list" => cli.list = true,
                "--exact" => cli.exact = true,
                "--ignored" => cli.ignored_only = true,
                "--include-ignored" => cli.include_ignored = true,
                "--skip" => {
                    if let Some(pat) = iter.next() {
                        cli.skips.push(pat);
                    }
                }
                "--color" | "--format" | "--test-threads" | "--logfile" | "--shuffle-seed"
                | "-Z" => {
                    let _ = iter.next();
                }
                "--nocapture"
                | "--show-output"
                | "-q"
                | "--quiet"
                | "--report-time"
                | "--ensure-time"
                | "--shuffle"
                | "--test"
                | "--bench"
                | "--force-run-in-process"
                | "--exclude-should-panic" => {}
                other => {
                    if let Some(pat) = other.strip_prefix("--skip=") {
                        cli.skips.push(pat.to_owned());
                    } else if !other.starts_with('-') {
                        cli.filters.push(arg);
                    }
                }
            }
        }
        cli
    }

    fn matches_pattern(name: &str, pat: &str, exact: bool) -> bool {
        if exact { name == pat } else { name.contains(pat) }
    }

    fn should_run_test(test_name: &str) -> bool {
        let cli = parse_cli(std::env::args().skip(1));
        let selected = (!cli.ignored_only || cli.include_ignored)
            && (cli.filters.is_empty()
                || cli
                    .filters
                    .iter()
                    .any(|f| matches_pattern(test_name, f, cli.exact)))
            && !cli
                .skips
                .iter()
                .any(|sk| matches_pattern(test_name, sk, cli.exact));

        if cli.list {
            if selected {
                println!("{test_name}: test");
            }
            return false;
        }

        selected
    }

    pub(super) fn run() {
        if let Some(mode) = rune_core::env::var(CHILD_MODE) {
            if mode == "ready_dir_scrub" {
                run_ready_dir_scrub_child();
                return;
            }
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            if unix::dispatch_child(&mode) {
                return;
            }
            panic!("unexpected {CHILD_MODE}={mode:?}");
        }

        if !should_run_test("handoff_scrub") {
            return;
        }

        test_enter_main_scrubs_ready_dir_while_caching_it_for_receipts();
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        unix::run_all();
    }
}

fn main() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    native::run();
}
