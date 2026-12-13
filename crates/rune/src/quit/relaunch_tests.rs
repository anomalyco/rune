use std::ffi::OsString;

use super::super::{QuitReason, ScopedQuit, spawn_relaunch, with_scoped_quit};
use super::{
    AFTER, allows_relaunch, spawn, start, strip_macos_psn_args, with_launch_attempt_probe,
};

#[test]
fn allows_relaunch_blocks_only_session_end() {
    assert!(allows_relaunch(None));
    assert!(allows_relaunch(Some(QuitReason::User)));
    assert!(allows_relaunch(Some(QuitReason::Update)));
    assert!(allows_relaunch(Some(QuitReason::Unknown)));
    assert!(!allows_relaunch(Some(QuitReason::SessionEnd)));
}

#[test]
fn session_end_short_circuits_spawn_helpers_without_launching() {
    let (_, quitting_attempts) = with_launch_attempt_probe(|| {
        with_scoped_quit(ScopedQuit::Quitting(QuitReason::SessionEnd), || {
            assert!(
                start(vec![OsString::from("--never-spawned")], None, AFTER, None).is_ok(),
                "start must return Ok(()) immediately without spawning during SessionEnd",
            );
            spawn();
            spawn_relaunch();
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            super::spawn_with(vec![OsString::from("--never-spawned")], None, None);
        });
    });
    assert_eq!(
        quitting_attempts, 0,
        "SessionEnd quitting scope must record zero launch attempts across all relaunch entry points",
    );

    let (_, request_attempts) = with_launch_attempt_probe(|| {
        with_scoped_quit(ScopedQuit::Request(QuitReason::SessionEnd), || {
            assert!(
                start(vec![OsString::from("--never-spawned")], None, AFTER, None).is_ok(),
                "start must also stay blocked during SessionEnd request scope",
            );
            spawn();
            spawn_relaunch();
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            super::spawn_with(vec![OsString::from("--never-spawned")], None, None);
        });
    });
    assert_eq!(
        request_attempts, 0,
        "SessionEnd request scope must record zero launch attempts",
    );

    // Positive control: non-SessionEnd calls must actually reach the spawn seam.
    let (_, user_attempts) = with_launch_attempt_probe(|| {
        with_scoped_quit(ScopedQuit::Quitting(QuitReason::User), || {
            assert!(start(vec![OsString::from("--allowed")], None, AFTER, None).is_ok());
            spawn();
            spawn_relaunch();
            #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
            super::spawn_with(vec![OsString::from("--allowed")], None, None);
        });
    });
    #[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
    let expected_user_attempts = 4;
    #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
    let expected_user_attempts = 3;
    assert_eq!(
        user_attempts, expected_user_attempts,
        "non-SessionEnd quit must reach the launch seam for every relaunch entry point",
    );

    let (_, update_attempts) = with_launch_attempt_probe(|| {
        with_scoped_quit(ScopedQuit::Quitting(QuitReason::Update), spawn_relaunch);
    });
    assert_eq!(update_attempts, 1, "Update quit must reach the launch seam");
}

#[test]
fn strip_macos_psn_args_removes_psn_prefix_and_preserves_other_flags_and_non_utf8() {
    assert!(strip_macos_psn_args(Vec::new()).is_empty());

    let mut input: Vec<OsString> = vec![
        OsString::from("-psn_0_12345"),
        OsString::from("--project"),
        OsString::from("my spaced workspace"),
        OsString::from("-psn_"),
        OsString::from("-psn"),
        OsString::from("--psn_0_99"),
        OsString::from("value-psn_0_1"),
        OsString::from(""),
        OsString::from("-psn_0_987654321"),
        OsString::from("--flag=a b"),
    ];
    let mut expected: Vec<OsString> = vec![
        OsString::from("--project"),
        OsString::from("my spaced workspace"),
        OsString::from("-psn"),
        OsString::from("--psn_0_99"),
        OsString::from("value-psn_0_1"),
        OsString::from(""),
        OsString::from("--flag=a b"),
    ];

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        input.push(OsString::from_vec(b"-psn_\xff\xfe".to_vec()));
        let non_utf8_flag = OsString::from_vec(b"--path=\xff\xfe".to_vec());
        input.push(non_utf8_flag.clone());
        expected.push(non_utf8_flag);
    }

    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        input.push(OsString::from_wide(&[
            b'-' as u16,
            b'p' as u16,
            b's' as u16,
            b'n' as u16,
            b'_' as u16,
            0xD800,
        ]));
        let non_utf8_flag = OsString::from_wide(&[b'-' as u16, b'-' as u16, 0xD800]);
        input.push(non_utf8_flag.clone());
        expected.push(non_utf8_flag);
    }

    assert_eq!(strip_macos_psn_args(input), expected);
}

#[cfg(target_os = "macos")]
mod macos_tests {
    use std::ffi::{OsStr, OsString};
    use std::io::{Read, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::super::{
        AFTER, HANDED, MACOS_BUNDLE_RELAUNCH_SCRIPT, build_macos_bundle_relaunch_command,
        spawn_macos_bundle_relaunch, wait_for_relaunch_parent,
    };

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    fn sh_single_quote(s: &str) -> String {
        format!("'{}'", s.replace('\'', "'\\''"))
    }

    fn spawn_ready_cat() -> (Child, ChildStdin) {
        let mut child = Command::new("/bin/cat")
            .arg("-u")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /bin/cat -u");
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        stdin.write_all(b"r").expect("write readiness byte");
        stdin.flush().expect("flush readiness byte");
        let mut byte = [0u8; 1];
        stdout.read_exact(&mut byte).expect("read readiness byte");
        assert_eq!(byte, *b"r");
        (child, stdin)
    }

    fn create_scratch_bundle(root: &Path, name: &str, bundle_id: &str, out_path: &Path) -> PathBuf {
        let bundle = root.join(format!("{name}.app"));
        let contents = bundle.join("Contents");
        let macos = contents.join("MacOS");
        std::fs::create_dir_all(&macos).expect("create Contents/MacOS");

        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\"><dict>\
<key>CFBundleIdentifier</key><string>{bundle_id}</string>\
<key>CFBundleName</key><string>{name}</string>\
<key>CFBundleExecutable</key><string>relaunch-probe</string>\
<key>CFBundleShortVersionString</key><string>1.0</string>\
<key>CFBundleVersion</key><string>1</string>\
<key>CFBundlePackageType</key><string>APPL</string>\
<key>LSUIElement</key><true/>\
<key>LSBackgroundOnly</key><true/>\
</dict></plist>\n"
        );
        std::fs::write(contents.join("Info.plist"), plist).expect("write Info.plist");

        let tmp_path = out_path.with_extension("tmp");
        let exe_path = macos.join("relaunch-probe");
        let script = format!(
            "#!/bin/sh\n\
tmp={}\n\
out={}\n\
{{\n\
  printf 'AFTER=%s\\n' \"${{RUNE_RELAUNCH_AFTER:-}}\"\n\
  printf 'HANDED=%s\\n' \"${{RUNE_INSTANCE_HANDED:-}}\"\n\
  printf 'INSPECT_SOCKET=%s\\n' \"${{RUNE_INSPECT_SOCKET:-}}\"\n\
  printf 'INSPECT_BG=%s\\n' \"${{RUNE_INSPECT_BACKGROUND:-}}\"\n\
  for arg in \"$@\"; do\n\
    printf 'ARG=%s\\n' \"$arg\"\n\
  done\n\
}} > \"$tmp\"\n\
mv \"$tmp\" \"$out\"\n",
            sh_single_quote(&tmp_path.to_string_lossy()),
            sh_single_quote(&out_path.to_string_lossy()),
        );
        std::fs::write(&exe_path, script).expect("write probe script");
        std::fs::set_permissions(&exe_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod 0755 probe script");
        bundle
    }

    fn wait_for_file(path: &Path, timeout: Duration) -> String {
        let deadline = crate::time::now() + timeout;
        while crate::time::now() < deadline {
            if let Ok(content) = std::fs::read_to_string(path) {
                return content;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for probe output at {}", path.display());
    }

    #[test]
    fn kqueue_wait_wakes_promptly_on_child_exit() {
        // Launch `/bin/cat -u` (unbuffered) and complete a 1-byte roundtrip so fork/exec and
        // dyld startup finish before the timed 10 ms exit window begins.
        let (mut child, stdin) = spawn_ready_cat();
        let pid = child.id();

        let (exit_tx, exit_rx) = mpsc::channel();
        let started = crate::time::now();
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let closed_at = crate::time::now();
            drop(stdin);
            exit_tx.send(closed_at).expect("send child close timestamp");
        });

        wait_for_relaunch_parent(pid, Duration::from_millis(500));
        let woke_at = crate::time::now();

        closer.join().expect("closer thread");
        let closed_at = exit_rx.recv().expect("receive child close timestamp");
        let status = child.wait().expect("reap /bin/cat -u");
        assert!(status.success(), "/bin/cat -u should exit cleanly on EOF: {status}");

        let total = woke_at.saturating_duration_since(started);
        let wake_latency = woke_at.saturating_duration_since(closed_at);
        assert!(
            total >= Duration::from_millis(8),
            "wait_for_relaunch_parent returned before the 10 ms child exited: {total:?}",
        );
        assert!(
            wake_latency < Duration::from_millis(100),
            "kqueue EVFILT_PROC should wake promptly after child exit (well ahead of 500 ms deadline), got wake_latency={wake_latency:?}, total={total:?}",
        );
    }

    #[test]
    fn kqueue_wait_returns_immediately_for_exited_process_and_respects_timeout() {
        let mut exited = Command::new("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn /usr/bin/true");
        let exited_pid = exited.id();
        let exited_status = exited.wait().expect("reap /usr/bin/true");
        assert!(exited_status.success(), "/usr/bin/true should succeed: {exited_status}");

        let t0 = crate::time::now();
        wait_for_relaunch_parent(exited_pid, Duration::from_millis(500));
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "already-exited process should return immediately, got {:?}",
            t0.elapsed(),
        );

        let mut live = Command::new("/bin/cat")
            .arg("-u")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn live /bin/cat -u");
        let live_pid = live.id();
        let stdin = live.stdin.take();
        let t1 = crate::time::now();
        wait_for_relaunch_parent(live_pid, Duration::from_millis(20));
        let waited = t1.elapsed();
        drop(stdin);
        let live_status = live.wait().expect("reap live /bin/cat -u");
        assert!(live_status.success(), "live /bin/cat -u should exit cleanly on EOF: {live_status}");
        assert!(
            waited >= Duration::from_millis(15) && waited < Duration::from_millis(250),
            "bounded timeout should return near 20 ms, got {waited:?}",
        );
    }

    #[test]
    fn macos_bundle_relaunch_command_scrubs_env_and_uses_positional_args_without_dash_n() {
        let cmd = build_macos_bundle_relaunch_command(
            4242,
            Path::new("/Applications/My App.app"),
            AFTER,
            vec![
                OsString::from("-psn_0_12345"),
                OsString::from("--project"),
                OsString::from("a b; rm -rf /"),
            ],
        );

        assert_eq!(cmd.get_program(), OsStr::new("/bin/sh"));
        assert_eq!(cmd.get_current_dir(), Some(Path::new("/")));
        assert!(
            !MACOS_BUNDLE_RELAUNCH_SCRIPT.contains("open -n"),
            "bundle relaunch script must not pass -n to /usr/bin/open",
        );
        assert!(
            MACOS_BUNDLE_RELAUNCH_SCRIPT.contains(
                r#"if [ "$i" -ge 1500 ]; then
        exit 1
    fi"#,
            ),
            "bundle relaunch script must exit 1 on PID wait timeout rather than falling through to open",
        );
        assert!(
            MACOS_BUNDLE_RELAUNCH_SCRIPT.contains(
                r#"if kill -0 "$pid" 2>/dev/null; then
    exit 1
fi"#,
            ),
            "bundle relaunch script must confirm $pid is still dead after lsappinfo before running open",
        );

        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("-c"),
                OsStr::new(MACOS_BUNDLE_RELAUNCH_SCRIPT),
                OsStr::new("rune-relaunch"),
                OsStr::new("4242"),
                OsStr::new("/Applications/My App.app"),
                OsStr::new("RUNE_RELAUNCH_AFTER=4242"),
                OsStr::new("--project"),
                OsStr::new("a b; rm -rf /"),
            ],
        );

        let envs: Vec<(&OsStr, Option<&OsStr>)> = cmd.get_envs().collect();
        for scrubbed in [AFTER, HANDED, "RUNE_INSPECT_SOCKET", "RUNE_INSPECT_BACKGROUND"] {
            assert!(
                envs.iter().any(|(k, v)| *k == OsStr::new(scrubbed) && v.is_none()),
                "relaunch helper command must explicitly scrub {scrubbed}",
            );
        }
    }

    #[test]
    fn macos_scratch_bundle_relaunch_waits_for_exit_delivers_env_and_forwards_args() {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let run_id = SEQ.fetch_add(1, Ordering::Relaxed);
        let raw_dir = std::env::temp_dir()
            .join(format!("rune-relaunch-bundle-test-{}-{run_id}", std::process::id()));
        std::fs::create_dir_all(&raw_dir).expect("create temp test dir");
        let root = std::fs::canonicalize(&raw_dir).unwrap_or(raw_dir);
        let _guard = TempDirGuard(root.clone());

        // 1. AFTER relaunch: waits until old_pid exits, delivers RUNE_RELAUNCH_AFTER=<old_pid>,
        //    forwards spaced/metacharacter args intact, strips -psn_*, and scrubs RUNE_INSPECT_*.
        let out_after = root.join("after.out");
        let bundle_after = create_scratch_bundle(
            &root,
            "RuneRelaunchAfter",
            &format!("com.anomalyco.rune.test.relaunch.after.{}.{run_id}", std::process::id()),
            &out_after,
        );
        let (mut old_after, stdin_after) = spawn_ready_cat();
        let old_after_pid = old_after.id();

        spawn_macos_bundle_relaunch(
            old_after_pid,
            &bundle_after,
            AFTER,
            vec![
                OsString::from("-psn_0_99999999"),
                OsString::from("--project"),
                OsString::from("hello world"),
                OsString::from("--quote"),
                OsString::from("a'b\"c$d"),
            ],
        )
        .expect("spawn AFTER bundle relaunch helper");

        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !out_after.exists(),
            "relaunch helper must wait for old_pid ({old_after_pid}) to exit before running /usr/bin/open",
        );

        drop(stdin_after);
        let status_after = old_after.wait().expect("reap AFTER dummy parent");
        assert!(status_after.success(), "dummy parent should exit cleanly: {status_after}");

        let output_after = wait_for_file(&out_after, Duration::from_secs(10));
        let lines_after: Vec<&str> = output_after.lines().collect();
        assert!(
            lines_after.contains(&format!("AFTER={old_after_pid}").as_str()),
            "expected RUNE_RELAUNCH_AFTER={old_after_pid}, got:\n{output_after}",
        );
        assert!(
            lines_after.contains(&"HANDED="),
            "expected empty RUNE_INSTANCE_HANDED, got:\n{output_after}",
        );
        assert!(
            lines_after.contains(&"INSPECT_SOCKET="),
            "expected scrubbed RUNE_INSPECT_SOCKET, got:\n{output_after}",
        );
        assert!(
            lines_after.contains(&"INSPECT_BG="),
            "expected scrubbed RUNE_INSPECT_BACKGROUND, got:\n{output_after}",
        );
        let received_args: Vec<&str> = lines_after
            .iter()
            .filter_map(|line| line.strip_prefix("ARG="))
            .collect();
        assert!(
            !received_args.contains(&"-psn_0_99999999"),
            "input -psn_* argument must be stripped, got: {received_args:?}",
        );
        let non_psn_args: Vec<&str> = received_args
            .into_iter()
            .filter(|arg| !arg.starts_with("-psn_"))
            .collect();
        assert_eq!(
            non_psn_args,
            vec!["--project", "hello world", "--quote", "a'b\"c$d"],
            "spaced and shell-metacharacter args must be forwarded verbatim",
        );

        // 2. HANDED relaunch with only a -psn_* arg (exercises the zero-arg `/usr/bin/open` branch
        //    without `--args` and verifies RUNE_INSTANCE_HANDED=<old_pid>).
        let out_handed = root.join("handed.out");
        let bundle_handed = create_scratch_bundle(
            &root,
            "RuneRelaunchHanded",
            &format!("com.anomalyco.rune.test.relaunch.handed.{}.{run_id}", std::process::id()),
            &out_handed,
        );
        let (mut old_handed, stdin_handed) = spawn_ready_cat();
        let old_handed_pid = old_handed.id();

        spawn_macos_bundle_relaunch(
            old_handed_pid,
            &bundle_handed,
            HANDED,
            vec![OsString::from("-psn_0_77777777")],
        )
        .expect("spawn HANDED bundle relaunch helper");

        drop(stdin_handed);
        let status_handed = old_handed.wait().expect("reap HANDED dummy parent");
        assert!(status_handed.success(), "dummy parent should exit cleanly: {status_handed}");

        let output_handed = wait_for_file(&out_handed, Duration::from_secs(10));
        let lines_handed: Vec<&str> = output_handed.lines().collect();
        assert!(
            lines_handed.contains(&"AFTER="),
            "expected empty RUNE_RELAUNCH_AFTER for HANDED launch, got:\n{output_handed}",
        );
        assert!(
            lines_handed.contains(&format!("HANDED={old_handed_pid}").as_str()),
            "expected RUNE_INSTANCE_HANDED={old_handed_pid}, got:\n{output_handed}",
        );
        assert!(
            lines_handed.contains(&"INSPECT_SOCKET="),
            "expected scrubbed RUNE_INSPECT_SOCKET, got:\n{output_handed}",
        );
        assert!(
            lines_handed.contains(&"INSPECT_BG="),
            "expected scrubbed RUNE_INSPECT_BACKGROUND, got:\n{output_handed}",
        );
        let handed_non_psn_args: Vec<&str> = lines_handed
            .iter()
            .filter_map(|line| line.strip_prefix("ARG="))
            .filter(|arg| !arg.starts_with("-psn_"))
            .collect();
        assert!(
            handed_non_psn_args.is_empty(),
            "zero-arg HANDED launch should forward no extra args, got: {handed_non_psn_args:?}",
        );
    }
}
