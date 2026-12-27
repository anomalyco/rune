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
        "--rune-window-script",
        "prefixed.txt",
        "--rune-inspect-socket=/tmp/prefixed.sock",
        "--rune-inspect-background",
        "--",
        "--window-script",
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
            "--window-script",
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
    let mut with_src = Vec::new();
    receipt
        .write_json_with_source(&mut with_src, Some("presented"))
        .unwrap();
    assert_eq!(
        String::from_utf8(with_src).unwrap(),
        r#"{"pid":42,"bundle_id":"com.example/app\\main","ready_ms":123,"rune":"0.1.0","source":"presented"}"#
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
        #[cfg(feature = "json")]
        {
            let parsed = rune_json::parse_owned(&text).unwrap();
            assert_eq!(parsed["pid"], rune_json::Value::Int(42));
            assert_eq!(parsed["bundle_id"], rune_json::Value::from("com.example/app\\main"));
            assert_eq!(parsed["ready_ms"], rune_json::Value::Int(123));
            assert_eq!(parsed["rune"], rune_json::Value::from("0.1.0"));
        }
        assert_eq!(
            text.trim_end(),
            r#"{"pid":42,"bundle_id":"com.example/app\\main","ready_ms":123,"rune":"0.1.0"}"#
        );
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod unix_non_scrub_subprocess_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::io::FromRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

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
    fn file_from_raw(fd: i32) -> std::fs::File {
        // SAFETY: takes sole ownership of an open pipe descriptor created by `make_pipe`.
        unsafe { std::fs::File::from_raw_fd(fd) }
    }

    #[allow(unsafe_code)]
    fn spawn_child(
        test_name: &str,
        mode: &str,
        envs: &[(&str, String)],
        inherit_fds: &[i32],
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
            .stderr(Stdio::null());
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

    #[test]
    fn unscrubbed_enter_if_not_yet_and_legacy_fallback_keep_env_intact() {
        if crate::env::var(CHILD_MODE).as_deref() == Some("lazy_no_scrub") {
            enter_if_not_yet();
            assert!(
                crate::env::var_os("RUNE_UPDATE_READY_FD").is_some(),
                "enter_if_not_yet must keep env intact"
            );
            assert_eq!(peek_prev_pid(), 9999);
            signal_ready();
            return;
        }
        if crate::env::var(CHILD_MODE).as_deref() == Some("lazy_legacy_no_scrub") {
            enter_if_not_yet_with_legacy(Some("OPENCODE_UPDATE"));
            assert!(
                crate::env::var_os("OPENCODE_UPDATE_READY_FD").is_some(),
                "enter_if_not_yet_with_legacy must keep env intact"
            );
            assert_eq!(take_prev_pid(), 4321);
            assert!(is_update_warmed());
            signal_ready();
            return;
        }

        const TEST: &str = "handoff::tests::unix_non_scrub_subprocess_tests::unscrubbed_enter_if_not_yet_and_legacy_fallback_keep_env_intact";
        let (r_lazy, w_lazy) = make_pipe();
        let mut child1 = spawn_child(
            TEST,
            "lazy_no_scrub",
            &[
                ("RUNE_UPDATE_READY_FD", w_lazy.to_string()),
                ("RUNE_UPDATE_PREV_PID", "9999".to_owned()),
            ],
            &[w_lazy],
        );
        close_raw(w_lazy);
        let mut lazy_bytes = Vec::new();
        file_from_raw(r_lazy).read_to_end(&mut lazy_bytes).unwrap();
        assert!(child1.wait().unwrap().success());
        assert_eq!(lazy_bytes, b"MR");

        let (r_leg, w_leg) = make_pipe();
        let mut child2 = spawn_child(
            TEST,
            "lazy_legacy_no_scrub",
            &[
                ("OPENCODE_UPDATE_READY_FD", w_leg.to_string()),
                ("OPENCODE_UPDATE_PREV_PID", "4321".to_owned()),
                ("OPENCODE_UPDATE_WARMED", "1".to_owned()),
            ],
            &[w_leg],
        );
        close_raw(w_leg);
        let mut leg_bytes = Vec::new();
        file_from_raw(r_leg).read_to_end(&mut leg_bytes).unwrap();
        assert!(child2.wait().unwrap().success());
        assert_eq!(leg_bytes, b"MR");
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod ready_dir_non_scrub_subprocess_tests {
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

    #[test]
    fn ready_dir_fallback_and_unscrubbed_enter_if_not_yet() {
        if let Some(mode) = crate::env::var(CHILD_MODE) {
            let expected = PathBuf::from(crate::env::var_os(EXPECTED_DIR).unwrap());
            match mode.as_str() {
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

        const TEST: &str = "handoff::tests::ready_dir_non_scrub_subprocess_tests::ready_dir_fallback_and_unscrubbed_enter_if_not_yet";
        for mode in ["fallback", "lazy_no_scrub"] {
            let dir = scratch_dir(mode);
            run_child(TEST, mode, &dir);
            std::fs::remove_dir_all(&dir).ok();
        }
    }
}
