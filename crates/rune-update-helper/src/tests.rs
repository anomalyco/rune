//! Unit, state-machine, journal, and (on macOS) hostile-client + real `renamex_np(RENAME_SWAP)`
//! integration tests for `rune-update-helper`. Never invokes `sudo`, never registers any
//! `SMAppService` daemon, and never touches `/Applications`.

use std::path::PathBuf;

use crate::journal::{Journal, JournalPhase};
use crate::state::{Effect, Event, FileId, State, step};
use crate::{
    HelperConfig, HelperErrorCode, MacCertificate, MacTeamPolicy, TxToken,
    build_privileged_requirement, render_launch_daemon_plist, validate_bundle_program,
    validate_mac_identifier, validate_mac_team_id,
};

fn tok(b: u8) -> TxToken {
    TxToken::from_bytes([b; 16])
}

#[test]
fn requirement_and_config_validation_rejects_injection_and_weak_policies() {
    for bad_id in [
        "",
        ".",
        "..",
        ".com.example",
        "com.example.",
        "com..example",
        "com.example\" or always",
        "com.example\\app",
        "com.example/app",
        "com.example app",
        "com.example\0app",
    ] {
        assert!(validate_mac_identifier(bad_id).is_err(), "accepted {bad_id:?}");
    }
    assert!(validate_mac_identifier("com.example.app-1").is_ok());

    for bad_team in ["", "ABCDE1234", "ABCDE123456", "abcde12345", "ABCDE 1234", "ABCDE\"1234"] {
        assert!(validate_mac_team_id(bad_team).is_err(), "accepted {bad_team:?}");
    }
    assert!(validate_mac_team_id("ABCDE12345").is_ok());

    assert!(validate_bundle_program("Contents/MacOS/app-updater").is_ok());
    assert!(validate_bundle_program("Contents/Library/LaunchServices/app-updater").is_ok());
    for bad_prog in [
        "app-updater",
        "/Contents/MacOS/app-updater",
        "Contents/MacOS/../evil",
        "Contents/MacOS/sub/evil",
        "Contents/MacOS/.hidden",
        "Contents/Resources/evil",
    ] {
        assert!(validate_bundle_program(bad_prog).is_err(), "accepted {bad_prog:?}");
    }

    let req = build_privileged_requirement(
        "com.example.app",
        &MacTeamPolicy::TeamId("ABCDE12345".into()),
        true,
    )
    .unwrap();
    assert!(req.contains("identifier \"com.example.app\""));
    assert!(req.contains("certificate leaf[subject.OU] = \"ABCDE12345\""));
    assert!(req.ends_with(" and notarized"));

    for weak in [
        MacTeamPolicy::Disabled,
        MacTeamPolicy::apple_development("ABCDE12345"),
        MacTeamPolicy::with_certificate(["ABCDE12345"], MacCertificate::AnyApple),
        MacTeamPolicy::requirement(["ABCDE12345"], "anchor apple generic"),
        MacTeamPolicy::AnyOf(vec![]),
    ] {
        let cfg = HelperConfig::new(
            "com.example.app",
            "com.example.app.updater",
            "Contents/MacOS/app-updater",
            weak,
            "1.0.0",
        );
        assert!(cfg.validate_and_resolve().is_err());
    }

    if !cfg!(feature = "test-hooks") {
        let mut cfg = HelperConfig::new(
            "com.example.app",
            "com.example.app.updater",
            "Contents/MacOS/app-updater",
            MacTeamPolicy::TeamId("ABCDE12345".into()),
            "1.0.0",
        );
        cfg.require_gatekeeper = false;
        assert_eq!(
            cfg.validate_and_resolve().unwrap_err().code,
            HelperErrorCode::Unauthorized
        );
    }
}

#[test]
fn launch_daemon_plist_is_strictly_on_demand() {
    let xml = render_launch_daemon_plist(
        "com.example.app.updater",
        "Contents/MacOS/app-updater",
    )
    .unwrap();
    assert!(xml.contains("<key>Label</key>\n  <string>com.example.app.updater</string>"));
    assert!(xml.contains("<key>BundleProgram</key>\n  <string>Contents/MacOS/app-updater</string>"));
    assert!(xml.contains("<key>MachServices</key>"));
    assert!(!xml.contains("RunAtLoad"));
    assert!(!xml.contains("KeepAlive"));
}

#[test]
fn token_constant_time_eq_and_redacted_debug() {
    assert_eq!(tok(1), tok(1));
    assert_ne!(tok(1), tok(2));
    assert_eq!(format!("{:?}", tok(0xab)), "TxToken(<redacted>)");
}

#[test]
fn state_machine_lifecycle_disconnect_and_orphan_recovery() {
    let mut st = State::Idle;
    let old_id = FileId { dev: 1, ino: 10 };
    let new_id = FileId { dev: 1, ino: 20 };

    step(&mut st, Event::BeginPrepare { attempt: 1, conn_id: 7, deadline_ns: 100 }).unwrap();
    // Different caller cannot interrupt.
    assert_eq!(
        step(&mut st, Event::BeginPrepare { attempt: 2, conn_id: 8, deadline_ns: 100 })
            .unwrap_err()
            .code,
        HelperErrorCode::Busy
    );
    step(
        &mut st,
        Event::PrepareSucceeded {
            attempt: 1,
            token: tok(1),
            version: "2.0.0".into(),
            stage_dir: PathBuf::from("/s/tx1"),
            staged_app: PathBuf::from("/s/tx1/App.app"),
            new_exe_id: new_id,
            deadline_ns: 200,
        },
    )
    .unwrap();

    // Same caller replacing Prepared cleans old stage_dir.
    let eff = step(&mut st, Event::BeginPrepare { attempt: 2, conn_id: 7, deadline_ns: 300 }).unwrap();
    assert_eq!(eff, vec![Effect::RemoveDir(PathBuf::from("/s/tx1"))]);
    step(
        &mut st,
        Event::PrepareSucceeded {
            attempt: 2,
            token: tok(2),
            version: "2.0.0".into(),
            stage_dir: PathBuf::from("/s/tx2"),
            staged_app: PathBuf::from("/s/tx2/App.app"),
            new_exe_id: new_id,
            deadline_ns: 400,
        },
    )
    .unwrap();

    // Wrong token rejected; expired cancel leaves state intact for Tick cleanup.
    assert_eq!(
        step(&mut st, Event::Cancel { token: tok(9), now_ns: 100 }).unwrap_err().code,
        HelperErrorCode::InvalidToken
    );
    assert_eq!(
        step(&mut st, Event::Cancel { token: tok(2), now_ns: 500 }).unwrap_err().code,
        HelperErrorCode::InvalidToken
    );
    assert!(matches!(st, State::Prepared { .. }));

    // Swap and disconnect while new binary IS running -> orphan Swapped.
    step(
        &mut st,
        Event::SwapSucceeded {
            token: tok(2),
            old_version: "1.0.0".into(),
            backup_dir: PathBuf::from("/s/tx2/App.app"),
            old_exe_id: old_id,
            deadline_ns: 1000,
        },
    )
    .unwrap();
    assert!(step(&mut st, Event::Cancel { token: tok(2), now_ns: 500 }).is_err());
    let eff = step(&mut st, Event::Disconnect { conn_id: 7, new_exe_running: true }).unwrap();
    assert!(eff.is_empty());
    // Old token no longer works.
    assert_eq!(
        step(&mut st, Event::Commit { token: tok(2), now_ns: 600 }).unwrap_err().code,
        HelperErrorCode::InvalidToken
    );
    // commit_pending rejects wrong inode and wrong version.
    assert_eq!(
        step(&mut st, Event::CommitPending { version: "2.0.0".into(), caller_exe_id: Some(old_id), now_ns: 600 })
            .unwrap_err()
            .code,
        HelperErrorCode::Unauthorized
    );
    assert_eq!(
        step(&mut st, Event::CommitPending { version: "2.0.1".into(), caller_exe_id: Some(new_id), now_ns: 600 })
            .unwrap_err()
            .code,
        HelperErrorCode::Unauthorized
    );
    // Matching inode + version commits cleanly.
    let eff = step(
        &mut st,
        Event::CommitPending { version: "2.0.0".into(), caller_exe_id: Some(new_id), now_ns: 600 },
    )
    .unwrap();
    assert!(eff.contains(&Effect::ClearJournal));
    assert!(eff.contains(&Effect::ReleaseLock));
    assert_eq!(st, State::Idle);
}

#[test]
fn journal_json_roundtrip_and_strict_rejection() {
    let j = Journal {
        phase: JournalPhase::Swapped,
        dest: PathBuf::from("/Applications/Example.app"),
        old_version: "1.0.0".into(),
        new_version: "2.0.0".into(),
        stage_dir: PathBuf::from("/Applications/.com.example.updater.staging/tx-1"),
        backup_dir: PathBuf::from("/Applications/.com.example.updater.staging/tx-1/Example.app"),
        old_exe_id: FileId { dev: 42, ino: 100 },
        new_exe_id: FileId { dev: 42, ino: 200 },
        created_at: 1_700_000_000,
    };
    let bytes = j.to_json_bytes().unwrap();
    assert_eq!(Journal::from_json_bytes(&bytes).unwrap(), j);

    let mut s = String::from_utf8(bytes).unwrap();
    s.pop();
    s.push_str(",\"extra\":1}");
    assert!(Journal::from_json_bytes(s.as_bytes()).is_err());
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code, clippy::undocumented_unsafe_blocks)]
mod macos {
    use std::ffi::CString;
    use std::fs::{self, File};
    use std::io::{Seek as _, SeekFrom, Write as _};
    use std::os::fd::{FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use rune_sha::Sha256;
    use rune_update::model::Checksum;
    use rune_update::privileged::plist_read::read_plist_identity_with_key;
    use rune_update::trust::{TargetSigningMeta, public_key_from_secret, sign_target};

    use crate::journal::{self, JournalPhase};
    use crate::paths::{
        DestParentLock, OwnerPolicy, check_root_dir_mode, derive_dest_from_exe, monotonic_now_ns,
        resolve_bundle_exe, validate_dest_security,
    };
    use crate::proc_scan::{LiveProcessInspector, ProcessInspector, self_exe_path};
    use crate::service::{CallerInfo, HelperService};
    use crate::state::{FileId, State};
    use crate::verify::{BundleVerifier, LiveBundleVerifier, compile_sec_requirement};
    use crate::{
        Ed25519ArchiveSig, HelperConfig, HelperError, HelperErrorCode, MacTeamPolicy, Reply,
        Request, TxToken,
    };

    static SEQ: AtomicU64 = AtomicU64::new(1);

    struct Sandbox {
        root: PathBuf,
        apps: PathBuf,
        app: PathBuf,
        state: PathBuf,
        uid: u32,
    }

    impl Sandbox {
        fn new(version: &str) -> Self {
            let base = fs::canonicalize(std::env::temp_dir()).unwrap();
            let root = base.join(format!(
                "rune-helper-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let apps = root.join("Applications");
            let state = root.join("state");
            fs::create_dir_all(&apps).unwrap();
            fs::set_permissions(&apps, fs::Permissions::from_mode(0o755)).unwrap();
            let app = apps.join("Demo.app");
            write_app_dir(&app, "com.example.demo", version, b"old-binary-v1");
            let uid = unsafe { libc::geteuid() };
            Self { root, apps, app, state, uid }
        }

        fn config(&self) -> HelperConfig {
            HelperConfig::new(
                "com.example.demo",
                "com.example.demo.updater",
                "Contents/MacOS/demo-updater",
                MacTeamPolicy::TeamId("ABCDE12345".into()),
                "0.1.0",
            )
        }

        fn write_archive(&self, name: &str, bytes: &[u8]) -> OwnedFd {
            let p = self.root.join(name);
            let mut f = fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&p)
                .unwrap();
            f.write_all(bytes).unwrap();
            // Seek to EOF to prove `PreadBoundedReader` reads from offset 0 via `pread`.
            f.seek(SeekFrom::End(0)).unwrap();
            OwnedFd::from(f)
        }

        fn installed_version(&self) -> String {
            read_plist_identity_with_key(&self.app, "CFBundleShortVersionString")
                .unwrap()
                .1
        }

        fn installed_exe_bytes(&self) -> Vec<u8> {
            fs::read(self.app.join("Contents/MacOS/Demo")).unwrap()
        }
    }

    impl Drop for Sandbox {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.root).ok();
        }
    }

    fn info_plist(bundle_id: &str, version: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<plist version=\"1.0\"><dict>\n\
<key>CFBundleIdentifier</key><string>{bundle_id}</string>\n\
<key>CFBundleShortVersionString</key><string>{version}</string>\n\
<key>CFBundleExecutable</key><string>Demo</string>\n\
</dict></plist>\n"
        )
    }

    fn write_app_dir(app: &Path, bundle_id: &str, version: &str, exe_bytes: &[u8]) {
        let macos = app.join("Contents/MacOS");
        fs::create_dir_all(&macos).unwrap();
        fs::set_permissions(app, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(app.join("Contents/Info.plist"), info_plist(bundle_id, version)).unwrap();
        let exe = macos.join("Demo");
        fs::write(&exe, exe_bytes).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn tar_header(name: &str, mode: u32, size: usize, typeflag: u8, linkname: &str) -> [u8; 512] {
        let mut h = [0u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let mode_s = format!("{mode:07o}\0");
        h[100..108].copy_from_slice(mode_s.as_bytes());
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        let size_s = format!("{size:011o}\0");
        h[124..136].copy_from_slice(size_s.as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[148..156].copy_from_slice(b"        ");
        h[156] = typeflag;
        h[157..157 + linkname.len()].copy_from_slice(linkname.as_bytes());
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        let cksum = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(cksum.as_bytes());
        h
    }

    fn push_tar_entry(out: &mut Vec<u8>, name: &str, mode: u32, typeflag: u8, link: &str, data: &[u8]) {
        out.extend_from_slice(&tar_header(name, mode, data.len(), typeflag, link));
        out.extend_from_slice(data);
        let pad = (512 - (data.len() % 512)) % 512;
        out.resize(out.len() + pad, 0);
    }

    fn build_app_tar_zst(
        root: &str,
        bundle_id: &str,
        version: &str,
        exe_bytes: &[u8],
        exe_mode: u32,
        extra: Option<(&str, u32, u8, &str, &[u8])>,
    ) -> Vec<u8> {
        let mut tar = Vec::new();
        push_tar_entry(&mut tar, &format!("{root}/"), 0o755, b'5', "", &[]);
        push_tar_entry(&mut tar, &format!("{root}/Contents/"), 0o755, b'5', "", &[]);
        push_tar_entry(&mut tar, &format!("{root}/Contents/MacOS/"), 0o755, b'5', "", &[]);
        let plist = info_plist(bundle_id, version);
        push_tar_entry(&mut tar, &format!("{root}/Contents/Info.plist"), 0o644, b'0', "", plist.as_bytes());
        push_tar_entry(&mut tar, &format!("{root}/Contents/MacOS/Demo"), exe_mode, b'0', "", exe_bytes);
        if let Some((n, m, tf, lnk, d)) = extra {
            push_tar_entry(&mut tar, n, m, tf, lnk, d);
        }
        tar.resize(tar.len() + 1024, 0);
        rune_zstd::compress(&tar, 1)
    }

    #[derive(Clone)]
    struct FakeVerifier {
        allow: Arc<AtomicBool>,
    }

    impl FakeVerifier {
        fn allow() -> Self { Self { allow: Arc::new(AtomicBool::new(true)) } }
    }

    impl BundleVerifier for FakeVerifier {
        fn verify_bundle(
            &self,
            _app: &Path,
            _expected_bundle_id: &str,
            _allowed_teams: &[String],
            _requirement: &str,
            _require_gatekeeper: bool,
        ) -> Result<(), HelperError> {
            if self.allow.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(HelperError::verification("rejected by FakeVerifier"))
            }
        }
    }

    #[derive(Clone, Default)]
    struct FakeProcs {
        other_uid: Arc<AtomicBool>,
        running: Arc<Mutex<Vec<FileId>>>,
        caller_exe: Arc<Mutex<Option<FileId>>>,
    }

    impl ProcessInspector for FakeProcs {
        fn pid_exe_id(&self, _pid: i32) -> Option<FileId> {
            *self.caller_exe.lock().unwrap()
        }
        fn is_exe_id_running(&self, target: FileId, _exclude_pid: i32) -> bool {
            self.running.lock().unwrap().contains(&target)
        }
        fn has_other_uid_in_bundle(&self, _dest: &Path, _caller_euid: u32, _exclude_pid: i32) -> Result<bool, HelperError> {
            Ok(self.other_uid.load(Ordering::Acquire))
        }
    }

    fn make_svc(
        sb: &Sandbox,
        cfg: HelperConfig,
        v: FakeVerifier,
        p: FakeProcs,
    ) -> HelperService<FakeVerifier, FakeProcs> {
        let dest = validate_dest_security(&sb.app, OwnerPolicy::TestUid(sb.uid)).unwrap();
        HelperService::new(cfg, dest, sb.state.clone(), OwnerPolicy::TestUid(sb.uid), v, p).unwrap()
    }

    fn staging_is_empty(root: &Path) -> bool {
        fs::read_dir(root).unwrap().count() == 0
    }

    #[test]
    fn prepare_swap_commit_and_rollback_with_real_renamex_swap() {
        let sb = Sandbox::new("1.0.0");
        let mut svc = make_svc(&sb, sb.config(), FakeVerifier::allow(), FakeProcs::default());
        let conn = svc.on_connect().unwrap();
        let caller = CallerInfo { conn_id: conn, euid: sb.uid, pid: 1234 };

        // Archive includes a valid intra-bundle relative symlink (framework-style) and a setuid
        // bit on the executable (must be stripped to 0o755 by tar_zst + audited).
        let arc_v2 = build_app_tar_zst(
            "Demo.app",
            "com.example.demo",
            "2.0.0",
            b"new-binary-v2",
            0o4755,
            Some(("Demo.app/Contents/MacOS/DemoLink", 0o755, b'2', "Demo", &[])),
        );
        let fd = sb.write_archive("v2.tar.zst", &arc_v2);
        let Reply::Prepared { token } = svc.handle_request(
            caller,
            Request::Prepare { version: "2.0.0".into(), ed25519: None },
            Some(fd),
        ) else {
            panic!("expected Prepared");
        };

        // Swap -> rollback restores v1.
        assert_eq!(svc.handle_request(caller, Request::Swap { token }, None), Reply::Ok);
        assert_eq!(sb.installed_version(), "2.0.0");
        assert_eq!(sb.installed_exe_bytes(), b"new-binary-v2");
        let mode = fs::symlink_metadata(sb.app.join("Contents/MacOS/Demo")).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o755);
        assert_eq!(
            journal::read_optional(&sb.state).unwrap().unwrap().phase,
            JournalPhase::Swapped
        );

        assert_eq!(svc.handle_request(caller, Request::Rollback { token }, None), Reply::Ok);
        assert_eq!(sb.installed_version(), "1.0.0");
        assert_eq!(sb.installed_exe_bytes(), b"old-binary-v1");
        assert!(journal::read_optional(&sb.state).unwrap().is_none());
        assert!(staging_is_empty(svc.staging_root()));

        // Reused token rejected.
        assert!(matches!(
            svc.handle_request(caller, Request::Commit { token }, None),
            Reply::Error(_)
        ));

        // Prepare -> swap -> commit leaves v2 installed and cleans staging + journal.
        let fd2 = sb.write_archive("v2b.tar.zst", &arc_v2);
        let Reply::Prepared { token: t2 } = svc.handle_request(
            caller,
            Request::Prepare { version: "2.0.0".into(), ed25519: None },
            Some(fd2),
        ) else {
            panic!("expected Prepared");
        };
        assert_eq!(svc.handle_request(caller, Request::Swap { token: t2 }, None), Reply::Ok);
        assert_eq!(svc.handle_request(caller, Request::Commit { token: t2 }, None), Reply::Ok);
        assert_eq!(sb.installed_version(), "2.0.0");
        assert!(journal::read_optional(&sb.state).unwrap().is_none());
        assert!(staging_is_empty(svc.staging_root()));
    }

    #[test]
    fn hostile_client_inputs_fail_closed_and_clean_staging() {
        let sb = Sandbox::new("2.0.0");
        let mut cfg = sb.config();
        cfg.limits.max_archive_bytes = 64 * 1024;
        let verifier = FakeVerifier::allow();
        let procs = FakeProcs::default();
        let mut svc = make_svc(&sb, cfg, verifier.clone(), procs.clone());
        let c1 = CallerInfo { conn_id: svc.on_connect().unwrap(), euid: sb.uid, pid: 100 };

        // 1. Directory fd rejected.
        let dir_fd = OwnedFd::from(File::open(&sb.apps).unwrap());
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(dir_fd))),
            HelperErrorCode::InvalidRequest
        );

        // 2. FIFO fd rejected.
        let fifo = sb.root.join("evil.fifo");
        let c_fifo = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let raw_fifo = unsafe { libc::open(c_fifo.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        assert!(raw_fifo >= 0);
        let fifo_fd = unsafe { OwnedFd::from_raw_fd(raw_fifo) };
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(fifo_fd))),
            HelperErrorCode::InvalidRequest
        );

        // 3. Oversized archive rejected.
        let big = sb.write_archive("big.tar.zst", &vec![0u8; 64 * 1024 + 1]);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(big))),
            HelperErrorCode::InvalidRequest
        );

        // 4. Escaping symlink rejected.
        let esc = build_app_tar_zst(
            "Demo.app", "com.example.demo", "3.0.0", b"v3", 0o755,
            Some(("Demo.app/Contents/evil", 0o755, b'2', "../../../etc/passwd", &[])),
        );
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(sb.write_archive("esc.tz", &esc)))),
            HelperErrorCode::VerificationFailed
        );

        // 5. Hardlink rejected.
        let hl = build_app_tar_zst(
            "Demo.app", "com.example.demo", "3.0.0", b"v3", 0o755,
            Some(("Demo.app/Contents/hl", 0o644, b'1', "Demo.app/Contents/Info.plist", &[])),
        );
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(sb.write_archive("hl.tz", &hl)))),
            HelperErrorCode::VerificationFailed
        );

        // 6. Wrong root directory rejected.
        let wrong_root = build_app_tar_zst("Other.app", "com.example.demo", "3.0.0", b"v3", 0o755, None);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(sb.write_archive("wr.tz", &wrong_root)))),
            HelperErrorCode::VerificationFailed
        );

        // 7. Wrong bundle ID rejected.
        let wrong_id = build_app_tar_zst("Demo.app", "com.evil.other", "3.0.0", b"v3", 0o755, None);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(sb.write_archive("wi.tz", &wrong_id)))),
            HelperErrorCode::VerificationFailed
        );

        // 8. Equal, older, and unparseable versions rejected (strict anti-downgrade).
        for bad_ver in ["2.0.0", "1.9.9", "not-semver"] {
            let a = build_app_tar_zst("Demo.app", "com.example.demo", bad_ver, b"vx", 0o755, None);
            assert_eq!(
                expect_err(svc.handle_request(c1, Request::Prepare { version: bad_ver.into(), ed25519: None }, Some(sb.write_archive("bv.tz", &a)))),
                HelperErrorCode::DowngradeRejected,
                "version {bad_ver}"
            );
        }

        // 9. Requested version mismatch rejected.
        let v3 = build_app_tar_zst("Demo.app", "com.example.demo", "3.0.0", b"v3", 0o755, None);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "4.0.0".into(), ed25519: None }, Some(sb.write_archive("mm.tz", &v3)))),
            HelperErrorCode::VerificationFailed
        );

        // 10. Code-signature verifier rejection cleans staging.
        verifier.allow.store(false, Ordering::Release);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Prepare { version: "3.0.0".into(), ed25519: None }, Some(sb.write_archive("cs.tz", &v3)))),
            HelperErrorCode::VerificationFailed
        );
        verifier.allow.store(true, Ordering::Release);
        assert!(staging_is_empty(svc.staging_root()));

        // 11. Multi-user Busy check leaves disk untouched.
        let Reply::Prepared { token } = svc.handle_request(
            c1,
            Request::Prepare { version: "3.0.0".into(), ed25519: None },
            Some(sb.write_archive("ok.tz", &v3)),
        ) else {
            panic!("expected Prepared");
        };
        procs.other_uid.store(true, Ordering::Release);
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Swap { token }, None)),
            HelperErrorCode::Busy
        );
        assert_eq!(sb.installed_version(), "2.0.0");

        // 12. Bad token rejected; disconnect during Prepared cleans staging.
        assert_eq!(
            expect_err(svc.handle_request(c1, Request::Swap { token: TxToken::from_bytes([0xff; 16]) }, None)),
            HelperErrorCode::InvalidToken
        );
        svc.on_disconnect(c1.conn_id);
        assert!(staging_is_empty(svc.staging_root()));
        assert_eq!(*svc.state(), State::Idle);
    }

    #[test]
    fn ed25519_archive_pinning_verifies_exact_compressed_bytes() {
        let sb = Sandbox::new("1.0.0");
        let secret = [0x42u8; 32];
        let pubkey = public_key_from_secret(&secret);
        let mut cfg = sb.config();
        cfg.ed25519_public_keys = vec![pubkey];
        let mut svc = make_svc(&sb, cfg, FakeVerifier::allow(), FakeProcs::default());
        let caller = CallerInfo { conn_id: svc.on_connect().unwrap(), euid: sb.uid, pid: 1 };

        let arc = build_app_tar_zst("Demo.app", "com.example.demo", "2.0.0", b"v2", 0o755, None);
        let mut h = Sha256::new();
        h.update(&arc);
        let digest = h.finalize();
        let sig_b64 = sign_target(
            &secret,
            TargetSigningMeta {
                app: "demo",
                artifact: "desktop",
                channel: "stable",
                sequence: 7,
                version: "2.0.0",
                target_key: "macos-arm64",
                size: arc.len() as u64,
                checksum: Checksum::Sha256(digest),
            },
        )
        .unwrap();
        let sig = Ed25519ArchiveSig {
            app: "demo".into(),
            artifact: "desktop".into(),
            channel: "stable".into(),
            sequence: 7,
            target_key: "macos-arm64".into(),
            signature_b64: sig_b64,
        };

        // Missing signature rejected.
        assert_eq!(
            expect_err(svc.handle_request(caller, Request::Prepare { version: "2.0.0".into(), ed25519: None }, Some(sb.write_archive("a1.tz", &arc)))),
            HelperErrorCode::VerificationFailed
        );
        // Wrong sequence rejected.
        let mut bad = sig.clone();
        bad.sequence = 8;
        assert_eq!(
            expect_err(svc.handle_request(caller, Request::Prepare { version: "2.0.0".into(), ed25519: Some(bad) }, Some(sb.write_archive("a2.tz", &arc)))),
            HelperErrorCode::VerificationFailed
        );
        // Valid signature accepted.
        let Reply::Prepared { token } = svc.handle_request(
            caller,
            Request::Prepare { version: "2.0.0".into(), ed25519: Some(sig) },
            Some(sb.write_archive("a3.tz", &arc)),
        ) else {
            panic!("expected Prepared with valid Ed25519 signature");
        };
        assert_eq!(svc.handle_request(caller, Request::Cancel { token }, None), Reply::Ok);
        assert!(staging_is_empty(svc.staging_root()));
    }

    #[test]
    fn crash_recovery_and_orphaned_swap_commit_pending_and_exit_rollback() {
        // Case A: helper restarts while Swapped and new binary is NOT running -> auto rollback.
        let sb = Sandbox::new("1.0.0");
        let arc = build_app_tar_zst("Demo.app", "com.example.demo", "2.0.0", b"v2", 0o755, None);
        {
            let mut svc = make_svc(&sb, sb.config(), FakeVerifier::allow(), FakeProcs::default());
            let c = CallerInfo { conn_id: svc.on_connect().unwrap(), euid: sb.uid, pid: 1 };
            let Reply::Prepared { token } = svc.handle_request(
                c,
                Request::Prepare { version: "2.0.0".into(), ed25519: None },
                Some(sb.write_archive("v2.tz", &arc)),
            ) else {
                panic!("expected Prepared");
            };
            assert_eq!(svc.handle_request(c, Request::Swap { token }, None), Reply::Ok);
            // Drop without commit/disconnect to simulate helper crash.
        }
        assert_eq!(sb.installed_version(), "2.0.0");
        let svc_recovered = make_svc(&sb, sb.config(), FakeVerifier::allow(), FakeProcs::default());
        assert_eq!(sb.installed_version(), "1.0.0");
        assert_eq!(*svc_recovered.state(), State::Idle);
        assert!(journal::read_optional(&sb.state).unwrap().is_none());
        drop(svc_recovered);

        // Case B: helper restarts while Swapped and new binary IS running -> stays Swapped,
        // then rolls back on tick once the new binary exits without calling commit_pending.
        let procs = FakeProcs::default();
        let new_exe_id;
        {
            let mut svc = make_svc(&sb, sb.config(), FakeVerifier::allow(), procs.clone());
            let c = CallerInfo { conn_id: svc.on_connect().unwrap(), euid: sb.uid, pid: 1 };
            let Reply::Prepared { token } = svc.handle_request(
                c,
                Request::Prepare { version: "2.0.0".into(), ed25519: None },
                Some(sb.write_archive("v2b.tz", &arc)),
            ) else {
                panic!("expected Prepared");
            };
            assert_eq!(svc.handle_request(c, Request::Swap { token }, None), Reply::Ok);
            new_exe_id = resolve_bundle_exe(&sb.app).unwrap().1;
        }
        procs.running.lock().unwrap().push(new_exe_id);
        let mut cfg = sb.config();
        cfg.timeouts.idle_exit_timeout = Duration::from_secs(1);
        let mut svc2 = make_svc(&sb, cfg, FakeVerifier::allow(), procs.clone());
        assert!(matches!(svc2.state(), State::Swapped { token: None, .. }));
        assert_eq!(sb.installed_version(), "2.0.0");

        // New binary exits without calling commit_pending -> watchdog tick rolls back!
        procs.running.lock().unwrap().clear();
        let _ = svc2.on_tick_at(monotonic_now_ns());
        assert_eq!(sb.installed_version(), "1.0.0");
        assert_eq!(*svc2.state(), State::Idle);
        assert!(journal::read_optional(&sb.state).unwrap().is_none());
    }

    #[test]
    fn path_security_lock_and_live_sec_static_code_checks() {
        assert_eq!(
            derive_dest_from_exe(
                Path::new("/Applications/Demo.app/Contents/MacOS/demo-updater"),
                "Contents/MacOS/demo-updater",
            )
            .unwrap(),
            PathBuf::from("/Applications/Demo.app")
        );
        assert!(derive_dest_from_exe(Path::new("/tmp/demo-updater"), "Contents/MacOS/demo-updater").is_err());
        assert!(check_root_dir_mode(Path::new("/Applications"), 0, 80, 0o40775).is_ok());
        assert!(check_root_dir_mode(Path::new("/Applications"), 501, 20, 0o40755).is_err());
        assert!(check_root_dir_mode(Path::new("/Applications"), 0, 20, 0o40775).is_err());
        assert!(check_root_dir_mode(Path::new("/Applications"), 0, 0, 0o40777).is_err());

        let sb = Sandbox::new("1.0.0");
        // Symlinked .app rejected.
        let link = sb.apps.join("Link.app");
        std::os::unix::fs::symlink(&sb.app, &link).unwrap();
        assert!(validate_dest_security(&link, OwnerPolicy::TestUid(sb.uid)).is_err());
        // Translocated path rejected.
        let trans = sb.root.join("AppTranslocation/Demo.app");
        assert!(validate_dest_security(&trans, OwnerPolicy::TestUid(sb.uid)).is_err());
        // RootOnly rejects user-owned sandbox.
        if sb.uid != 0 {
            assert!(validate_dest_security(&sb.app, OwnerPolicy::RootOnly).is_err());
            assert_eq!(crate::run_daemon(sb.config()).unwrap_err().code, HelperErrorCode::Unauthorized);
        }

        // DestParentLock is mutually exclusive without touching /tmp.
        let dest = validate_dest_security(&sb.app, OwnerPolicy::TestUid(sb.uid)).unwrap();
        let l1 = DestParentLock::acquire(&dest.parent, dest.parent_id, OwnerPolicy::TestUid(sb.uid)).unwrap();
        assert_eq!(
            DestParentLock::acquire(&dest.parent, dest.parent_id, OwnerPolicy::TestUid(sb.uid))
                .unwrap_err()
                .code,
            HelperErrorCode::Busy
        );
        drop(l1);

        // Live SecRequirement compilation & LiveBundleVerifier rejecting unsigned bundle.
        let (teams, bundle_req, _) = sb.config().validate_and_resolve().unwrap();
        compile_sec_requirement(&bundle_req).unwrap();
        let err = LiveBundleVerifier
            .verify_bundle(&sb.app, "com.example.demo", &teams, &bundle_req, true)
            .unwrap_err();
        assert_eq!(err.code, HelperErrorCode::VerificationFailed);

        // LiveProcessInspector sees self.
        let self_path = self_exe_path().unwrap();
        assert!(self_path.is_absolute());
        let self_pid = std::process::id() as i32;
        let self_id = LiveProcessInspector.pid_exe_id(self_pid).unwrap();
        assert!(LiveProcessInspector.is_exe_id_running(self_id, -1));
    }

    fn expect_err(reply: Reply) -> HelperErrorCode {
        match reply {
            Reply::Error(e) => e.code,
            other => panic!("expected error reply, got {other:?}"),
        }
    }
}
