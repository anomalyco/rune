//! Regression tests for `UpdateEngine::stage_candidate`, zero-temp streaming delta/archive
//! staging, non-UTF-8 `apply` argv parsing, and Unix `InstallLock` hardening.

#![forbid(unsafe_code)]

use std::ffi::OsString;
use std::path::PathBuf;
#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
use std::sync::Arc;
#[cfg(any(
    all(feature = "tar-zst", feature = "delta", feature = "packaging"),
    all(unix, feature = "local-tx"),
    all(windows, feature = "win-install")
))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
use rune_sha::Sha256;

use crate::apply::{
    LinuxApplyArgs, MacosApplyArgs, WindowsApplyArgs, build_linux_apply_argv,
    build_macos_apply_argv, build_windows_apply_argv, parse_linux_apply_argv,
    parse_macos_apply_argv, parse_windows_apply_argv,
};
#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
use crate::model::Checksum;

#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
fn sha256_of(bytes: &[u8]) -> Checksum {
    let digest: [u8; 32] = Sha256::digest(bytes);
    Checksum::Sha256(digest)
}

#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
fn linux_platform() -> crate::model::TargetPlatform {
    crate::model::TargetPlatform {
        os: crate::model::TargetOs::Linux,
        arch: crate::model::TargetArch::X86_64,
        install: crate::model::InstallKind::Linux(crate::model::LinuxPkgKind::Unpacked),
    }
}

#[cfg(any(
    all(feature = "tar-zst", feature = "delta", feature = "packaging"),
    all(unix, feature = "local-tx"),
    all(windows, feature = "win-install")
))]
fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-engine-stage-{tag}-{}-{id}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[cfg(all(feature = "tar-zst", feature = "delta", feature = "packaging"))]
#[test]
fn engine_stage_candidate_chaining_from_version_streaming_and_verified_fallback() {
    use std::sync::Mutex;

    use super::loopback_server::{FaultBehavior, LoopbackFaultServer};
    use crate::config::UpdaterConfig;
    use crate::engine::DeltaBase;
    use crate::engine::UpdateEngine;
    use crate::feed::FeedCandidate;
    use crate::feed::{AnomalyFeed, FeedOutcome};
    use crate::model::{PatchFormat, PayloadFormat};
    use crate::model::{UpdateError, UpdateErrorKind};
    use crate::packaging::manifest::{
        DeltaArtifactInput, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest,
        generate_keypair,
    };
    use crate::platform::StageStep;
    use crate::store::MemoryUpdateStore;
    use crate::tar_zst::{PackOptions, Policy, pack_dir_to_writer};
    use crate::transport::UreqTransport;
    use crate::trust::{SignatureMode, TrustPolicy};
    use crate::win_install::ProductSpec;

    let dir = temp_dir("engine-stage");
    let v1_dir = dir.join("v1");
    let v2_dir = dir.join("v2");
    let v3_dir = dir.join("v3");
    for (d, body) in [
        (&v1_dir, b"binary-v1-".repeat(256)),
        (&v2_dir, b"binary-v2-".repeat(256)),
        (&v3_dir, b"binary-v3-".repeat(256)),
    ] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("app.bin"), &body).unwrap();
    }

    // Include a shared incompressible blob across v1/v2/v3 so delta patches are strictly smaller
    // than the full v3 .tar.zst archive.
    let big: Vec<u8> = (0..8192u32)
        .map(|i| ((i.wrapping_mul(2654435761)) >> 24) as u8)
        .collect();
    for d in [&v1_dir, &v2_dir, &v3_dir] {
        std::fs::write(d.join("shared.bin"), &big).unwrap();
    }

    let mut padded_v3_zst = Vec::new();
    pack_dir_to_writer(
        &v3_dir,
        &mut padded_v3_zst,
        &PackOptions {
            root_prefix: None,
            zstd_level: 1,
            window_log: crate::tar_zst::MAX_WINDOW_LOG,
            symlinks: false,
            portable_names: true,
        },
    )
    .unwrap();
    let v1_sha = sha256_of(b"v1-archive").to_hex();
    let v2_sha = sha256_of(b"v2-archive").to_hex();
    let patch_v2_v3_path = dir.join("v2_to_v3.rnpatch");
    let patch_v1_v3_path = dir.join("v1_to_v3.ocpatch");
    assert_eq!(
        crate::delta::DiffOptions::ocpatch_v1().format,
        PatchFormat::OcPatchV1
    );
    let fake_zip_bytes = vec![b'P', b'K', 3, 4, 0, 0, 1, 2, 3, 4];
    let fake_zip_cs = sha256_of(&fake_zip_bytes);
    let v3_cs = sha256_of(&padded_v3_zst);
    let v3_hex = v3_cs.to_hex();

    // Regenerate both patches against final v3_hex so from/to hashes match strictly.
    let opts_v2 = crate::delta::DiffOptions {
        zstd_level: 1,
        from_sha256: Some(v2_sha.clone()),
        to_sha256: Some(v3_hex.clone()),
        ..crate::delta::DiffOptions::default()
    };
    crate::delta::create_patch(&v2_dir, &v3_dir, &patch_v2_v3_path, &opts_v2).unwrap();
    let patch_v2_v3_bytes = std::fs::read(&patch_v2_v3_path).unwrap();
    let patch_v2_v3_cs = sha256_of(&patch_v2_v3_bytes);

    let opts_v1 = crate::delta::DiffOptions {
        zstd_level: 1,
        from_sha256: Some(v1_sha.clone()),
        to_sha256: Some(v3_hex.clone()),
        ..crate::delta::DiffOptions::ocpatch_v1()
    };
    crate::delta::create_patch(&v1_dir, &v3_dir, &patch_v1_v3_path, &opts_v1).unwrap();
    let patch_v1_v3_bytes = std::fs::read(&patch_v1_v3_path).unwrap();
    let patch_v1_v3_cs = sha256_of(&patch_v1_v3_bytes);
    assert!((patch_v2_v3_bytes.len() as u64) < (padded_v3_zst.len() as u64));
    assert!((patch_v1_v3_bytes.len() as u64) < (padded_v3_zst.len() as u64));

    let srv = LoopbackFaultServer::start();
    srv.route(
        "/files/v2-v3.rnpatch",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: patch_v2_v3_bytes.clone(),
        },
    );
    srv.route(
        "/files/v1-v3.ocpatch",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: patch_v1_v3_bytes.clone(),
        },
    );
    srv.route(
        "/files/v3.tar.zst",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: padded_v3_zst.clone(),
        },
    );
    srv.route(
        "/files/v3.zip",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: fake_zip_bytes.clone(),
        },
    );

    let key = generate_keypair().unwrap();
    let manifest_json = build_and_sign_manifest(
        &ManifestBuildInput {
            app: "acme".to_owned(),
            artifact: "desktop".to_owned(),
            channel: "stable".to_owned(),
            sequence: 3,
            version: "3.0.0".to_owned(),
            rollout_percent: 100,
            required: false,
            notes: None,
            targets: vec![
                TargetArtifactInput {
                    target_key: "linux-x64-zst".to_owned(),
                    url: "/files/v3.tar.zst".to_owned(),
                    size: padded_v3_zst.len() as u64,
                    checksum: v3_cs,
                    patches: vec![
                        DeltaArtifactInput {
                            format: PatchFormat::RunePatchV1,
                            url: "/files/v2-v3.rnpatch".to_owned(),
                            size: patch_v2_v3_bytes.len() as u64,
                            checksum: patch_v2_v3_cs,
                            from_sha256: v2_sha.clone(),
                            to_sha256: None,
                        },
                        DeltaArtifactInput {
                            format: PatchFormat::OcPatchV1,
                            url: "/files/v1-v3.ocpatch".to_owned(),
                            size: patch_v1_v3_bytes.len() as u64,
                            checksum: patch_v1_v3_cs,
                            from_sha256: v1_sha.clone(),
                            to_sha256: None,
                        },
                    ],
                },
                TargetArtifactInput {
                    target_key: "linux-x64".to_owned(),
                    url: "/files/v3.zip".to_owned(),
                    size: fake_zip_bytes.len() as u64,
                    checksum: fake_zip_cs,
                    patches: Vec::new(),
                },
            ],
        },
        Some(key.secret_key()),
    )
    .unwrap();

    // Inject `from_version: "1.0.0"` on the second patch to test from_version fallback matching.
    let mut doc: rune_json::Value = rune_json::parse_owned(&manifest_json).unwrap();
    doc["release"]["targets"]["linux-x64-zst"]["patches"][1]["from_version"] =
        rune_json::Value::from("1.0.0");
    srv.route(
        "/release/acme/desktop/stable.json",
        FaultBehavior::Normal {
            status: 200,
            headers: Vec::new(),
            body: rune_json::to_vec(&doc).unwrap(),
        },
    );

    let cfg = UpdaterConfig::new("acme", "1.0.0").with_trust(TrustPolicy {
        ed25519_public_keys: vec![key.public_key],
        signature_mode: SignatureMode::Required,
        enforce_monotonic_sequence: true,
        ..TrustPolicy::default()
    });
    let store = Arc::new(MemoryUpdateStore::default());
    let engine = UpdateEngine::new(
        cfg,
        Arc::new(AnomalyFeed::new(
            srv.url("/release"),
            "acme",
            "desktop",
            "stable",
        )),
        Arc::new(UreqTransport::new()),
        store,
    );

    let FeedOutcome::Available(cand) = engine.check_feed_required(linux_platform(), &[]).unwrap()
    else {
        panic!("expected signed candidate");
    };

    // A) DeltaBase chaining (v2 -> v3) streams directly via stream_and_apply_delta with zero temp files.
    let out_chain = dir.join("out-chain");
    let steps = Mutex::new(Vec::new());
    let used_chain = engine
        .stage_candidate(
            &cand,
            Some(&v1_dir),
            Some(DeltaBase {
                sha256: &v2_sha,
                version: "2.0.0",
                root: &v2_dir,
            }),
            |_payload, delta_opt| {
                let (patch, base) = delta_opt.expect("expected DeltaBase chained patch");
                assert_eq!(base, v2_dir.as_path());
                engine.stream_and_apply_delta(base, patch, &out_chain, None, &|st, _, _| {
                    steps.lock().unwrap().push(st);
                })?;
                Ok("chained")
            },
        )
        .unwrap();
    assert_eq!(used_chain, "chained");
    assert_eq!(
        std::fs::read(out_chain.join("app.bin")).unwrap(),
        b"binary-v3-".repeat(256)
    );
    let recorded_steps = steps.lock().unwrap();
    assert!(recorded_steps.contains(&StageStep::Downloading { delta: true }));
    assert!(recorded_steps.contains(&StageStep::Patching));

    // B) Running-install `from_version` fallback (store has NO installed_release SHA!) selects v1->v3 patch.
    let out_from_ver = dir.join("out-from-ver");
    let used_ver = engine
        .stage_candidate(&cand, Some(&v1_dir), None, |_payload, delta_opt| {
            let (patch, base) = delta_opt.expect("expected from_version delta patch");
            assert_eq!(patch.from_version.as_deref(), Some("1.0.0"));
            assert_eq!(base, v1_dir.as_path());
            engine.stream_and_apply_delta(base, patch, &out_from_ver, None, &|_, _, _| {})?;
            Ok("from-version")
        })
        .unwrap();
    assert_eq!(used_ver, "from-version");
    assert_eq!(
        std::fs::read(out_from_ver.join("app.bin")).unwrap(),
        b"binary-v3-".repeat(256)
    );

    // C) Live zero-temp streaming `.tar.zst` unpack via stream_or_unpack_archive.
    let out_zst = dir.join("out-zst");
    let zst_steps = Mutex::new(Vec::new());
    engine
        .stream_or_unpack_archive(
            cand.offer.payload.as_ref().unwrap(),
            &out_zst,
            Policy::default(),
            |_, _| panic!("zip unpack must not run for tar.zst"),
            &|st, _, _| zst_steps.lock().unwrap().push(st),
        )
        .unwrap();
    assert_eq!(
        std::fs::read(out_zst.join("app.bin")).unwrap(),
        b"binary-v3-".repeat(256)
    );
    let zst_recorded = zst_steps.lock().unwrap();
    assert!(zst_recorded.contains(&StageStep::Downloading { delta: false }));
    assert!(
        zst_recorded.contains(&StageStep::Unpacking),
        "streaming .tar.zst must emit StageStep::Unpacking: {zst_recorded:?}"
    );
    drop(zst_recorded);

    // C2) .zip streaming downloads to a unique temp file and removes it via RAII even when unpack_zip fails!
    let zip_parent = dir.join("zip-raii-parent");
    let zip_out = zip_parent.join("out");
    let fb_payload = cand.fallback.as_ref().expect("zip fallback payload");
    let zip_err = engine
        .stream_or_unpack_archive(
            fb_payload,
            &zip_out,
            Policy::default(),
            |zip_path, _| {
                assert!(zip_path.is_file(), "temp zip must exist during unpack_zip");
                Err(UpdateError::io("simulated zip extract failure"))
            },
            &|_, _, _| {},
        )
        .expect_err("unpack_zip failure must propagate");
    assert!(matches!(zip_err.kind(), UpdateErrorKind::Io(_)));
    let leftover_tmps: Vec<_> = std::fs::read_dir(&zip_parent)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(
        leftover_tmps.is_empty(),
        "RAII TempFileGuard must clean up temp zip on error, found {leftover_tmps:?}"
    );

    // D) `.tar.zst` failure -> Ed25519-verified `.zip` fallback succeeds.
    let mut attempts = Vec::new();
    let fb_res = engine
        .stage_candidate(&cand, Some(&v1_dir), None, |payload, delta_opt| {
            attempts.push((payload.format, delta_opt.is_some()));
            if payload.format == PayloadFormat::TarZst {
                return Err(UpdateError::io("simulated zst failure"));
            }
            assert_eq!(payload.format, PayloadFormat::Zip);
            Ok("verified-zip-fallback")
        })
        .unwrap();
    assert_eq!(fb_res, "verified-zip-fallback");
    assert_eq!(
        attempts,
        vec![
            (PayloadFormat::TarZst, true),
            (PayloadFormat::TarZst, false),
            (PayloadFormat::Zip, false),
        ]
    );

    // E) Tampered / unsigned `.zip` fallback MUST fail closed under SignatureMode::Required!
    let mut forged: FeedCandidate = (*cand).clone();
    if let Some(ref mut fb) = forged.fallback {
        fb.signature = None;
    }
    let forged_err = engine
        .stage_candidate(&forged, None, None, |payload, _| {
            if payload.format == PayloadFormat::TarZst {
                return Err(UpdateError::io("force fallback"));
            }
            Ok(())
        })
        .expect_err("unsigned fallback must fail closed");
    assert!(matches!(
        forged_err.kind(),
        UpdateErrorKind::Verification(_)
    ));

    // Cross-OS ProductSpec fields compile and round-trip on every native OS.
    let spec = ProductSpec::new("Acme", "com.acme.app", "acme.exe", "3.0.0")
        .with_accepted_artifacts(vec!["desktop-v1".to_owned()])
        .with_allowed_existing_exes(vec!["acme-cli.exe".to_owned()])
        .with_protected_data_dirs(vec![dir.join("data")]);
    assert_eq!(spec.accepted_artifacts, vec!["desktop-v1"]);
    assert_eq!(spec.allowed_existing_exes, vec!["acme-cli.exe"]);
    assert_eq!(spec.protected_data_dirs, vec![dir.join("data")]);

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn apply_argv_skips_non_utf8_unknown_flag_values() {
    #[cfg(unix)]
    let non_utf8: OsString = {
        use std::os::unix::ffi::OsStringExt as _;
        OsString::from_vec(vec![0xFF, 0xFE, b'v', b'a', b'l'])
    };
    #[cfg(windows)]
    let non_utf8: OsString = {
        use std::os::windows::ffi::OsStringExt as _;
        OsString::from_wide(&[0xD800, b'v' as u16, b'a' as u16])
    };

    let inject = |mut argv: Vec<OsString>| {
        let sep = argv.iter().position(|a| a == "--").unwrap();
        argv.insert(sep, OsString::from("--future-flag"));
        argv.insert(sep + 1, non_utf8.clone());
        argv
    };

    let win = WindowsApplyArgs {
        wait: 42,
        root: PathBuf::from("/opt/root"),
        staged: PathBuf::from("/opt/staged"),
        exe: "app.exe".to_owned(),
        version: "2.0.0".to_owned(),
        sha256: "a".repeat(64),
        updates: PathBuf::from("/opt/updates"),
        cwd: PathBuf::from("/opt/cwd"),
        relaunch: true,
        rest: vec![OsString::from("--user-arg")],
    };
    assert_eq!(
        parse_windows_apply_argv(&inject(build_windows_apply_argv(&win))),
        Some(win)
    );

    let mac = MacosApplyArgs {
        wait: 42,
        dest: PathBuf::from("/Applications/App.app"),
        staged: PathBuf::from("/tmp/staged.app"),
        ready_dir: PathBuf::from("/tmp/ready"),
        exe_rel: PathBuf::from("Contents/MacOS/App"),
        version: "2.0.0".to_owned(),
        sha256: "b".repeat(64),
        updates: PathBuf::from("/tmp/updates"),
        relaunch: true,
        no_activate: false,
        rest: vec![OsString::from("--user-arg")],
    };
    assert_eq!(
        parse_macos_apply_argv(&inject(build_macos_apply_argv(&mac))),
        Some(mac)
    );

    let lin = LinuxApplyArgs {
        wait: 42,
        dest: PathBuf::from("/opt/app"),
        ready_dir: PathBuf::from("/tmp/ready"),
        staged_name: ".staged".to_owned(),
        parent_dev: 1,
        parent_ino: 2,
        staged_dev: 1,
        staged_ino: 3,
        staged_size: 4096,
        staged_ctime: 100,
        version: "2.0.0".to_owned(),
        sha256: "c".repeat(64),
        updates: PathBuf::from("/tmp/updates"),
        cwd: PathBuf::from("/tmp"),
        ctrl_fd: 7,
        relaunch: true,
        extract_and_run: false,
        unpacked: true,
        bin_name: "app".to_owned(),
        rest: vec![OsString::from("--user-arg")],
    };
    assert_eq!(
        parse_linux_apply_argv(&inject(build_linux_apply_argv(&lin))),
        Some(lin)
    );
}

#[cfg(all(unix, feature = "local-tx"))]
#[test]
fn unix_install_lock_0644_readonly_fallback_acquire_at_and_acquire_in_dir() {
    use std::ffi::CString;
    use std::fs::{File, Permissions};
    use std::os::unix::fs::PermissionsExt as _;

    use crate::tx::InstallLock;

    let dir = temp_dir("unix-lock");
    let updates_dir = dir.join("updates");

    // 1. acquire_in_dir creates `updates/install.lock` with non-0600 mode (0644 masked by umask).
    let lock = InstallLock::acquire_in_dir(&updates_dir, "install.lock", false).unwrap();
    assert_eq!(lock.path(), updates_dir.join("install.lock"));
    let mode = std::fs::metadata(lock.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode & 0o111,
        0,
        "lock file must not be executable: {mode:#o}"
    );
    assert_eq!(
        mode & 0o022,
        0,
        "lock file must not be group/world-writable: {mode:#o}"
    );
    assert!(
        InstallLock::acquire_in_dir(&updates_dir, "install.lock", false).is_err(),
        "second non-blocking lock must fail while held"
    );
    let lock_path = lock.path().to_path_buf();
    drop(lock);

    // 2. Make existing lock file read-only (`0444`, simulating another admin's `0644` file):
    //    `open(O_RDWR)` fails with EACCES, and `InstallLock` falls back to `O_RDONLY` + `flock`.
    std::fs::set_permissions(&lock_path, Permissions::from_mode(0o444)).unwrap();
    let ro_lock = InstallLock::acquire_in_dir(&updates_dir, "install.lock", false)
        .expect("O_RDONLY flock fallback must succeed on 0444 lock file");
    assert!(
        InstallLock::acquire_in_dir(&updates_dir, "install.lock", false).is_err(),
        "O_RDONLY flock must still enforce mutual exclusion"
    );
    drop(ro_lock);

    // 3. `acquire_at` relative to pinned dir fd + symlink refusal.
    let dir_fd = File::open(&dir).expect("open dir fd");
    let cname = CString::new(".pinned.install.lock").unwrap();
    let at_lock = InstallLock::acquire_at(&dir_fd, &cname, false).expect("acquire_at");
    assert!(
        InstallLock::acquire_at(&dir_fd, &cname, false).is_err(),
        "second acquire_at must fail while held"
    );
    drop(at_lock);

    let sym_name = CString::new(".symlink.install.lock").unwrap();
    std::os::unix::fs::symlink(dir.join("target"), dir.join(".symlink.install.lock")).unwrap();
    assert!(
        InstallLock::acquire_at(&dir_fd, &sym_name, false).is_err(),
        "acquire_at must refuse symlink lock entry"
    );

    // Restore writable permissions so cleanup succeeds everywhere.
    std::fs::set_permissions(&lock_path, Permissions::from_mode(0o644)).ok();
    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(all(windows, feature = "win-install"))]
#[test]
fn win_install_checked_path_for_accepted_artifacts_and_allowed_existing_exes() {
    use crate::win_install::{
        ProductSpec, checked_path, checked_path_for, has_receipt, location::check_install_contents,
    };

    let dir = temp_dir("win-install-policy");
    let protected_data = dir.join("user-data");
    std::fs::create_dir_all(&protected_data).unwrap();

    let spec = ProductSpec::new("Acme", "com.acme.app", "acme.exe", "3.0.0")
        .with_app_artifact("acme", "desktop-v2")
        .with_channels("beta", "dev")
        .with_accepted_artifacts(vec!["desktop-v1".to_owned()])
        .with_allowed_existing_exes(vec!["acme-legacy.exe".to_owned()])
        .with_protected_data_dirs(vec![protected_data.clone()]);

    // 1. checked_path rejects protected ancestors (`C:\Users`, `%USERPROFILE%`, `%LOCALAPPDATA%`).
    assert!(checked_path(std::path::Path::new(r"C:\Users")).is_err());
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(&profile);
        assert!(checked_path(&p).is_err(), "must reject USERPROFILE");
        assert!(
            checked_path(&p.join("AppData")).is_err(),
            "must reject USERPROFILE\\AppData"
        );
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        assert!(
            checked_path(&PathBuf::from(local)).is_err(),
            "must reject LOCALAPPDATA"
        );
    }

    // 2. checked_path_for rejects `%APPDATA%\<app_id>`, `protected_data_dirs`, and its parent/child,
    //    while allowing an unrelated clean directory.
    if let Some(roaming) = std::env::var_os("APPDATA") {
        let app_data = PathBuf::from(roaming).join(&spec.app_id);
        assert!(
            checked_path_for(&spec, &app_data).is_err(),
            "must reject %APPDATA%\\<app_id>"
        );
        assert!(
            checked_path_for(&spec, &app_data.join("sub")).is_err(),
            "must reject child of %APPDATA%\\<app_id>"
        );
    }
    assert!(checked_path_for(&spec, &protected_data).is_err());
    assert!(checked_path_for(&spec, &protected_data.join("nested")).is_err());
    assert!(
        checked_path_for(&spec, &dir).is_err(),
        "must reject parent directory containing protected_data_dirs"
    );
    let clean_install = dir.join("install-root");
    std::fs::create_dir_all(&clean_install).unwrap();
    // Use a spec whose protected_data_dir is sibling, not inside clean_install.
    assert!(checked_path_for(&spec, &clean_install).is_ok());

    // 3. has_receipt accepts legacy artifact listed in `spec.accepted_artifacts` and rejects unknown.
    let receipt_v1 = rune_json::json!({
        "app": "acme",
        "artifact": "desktop-v1",
        "channel": "beta",
        "method": "direct",
        "root": clean_install.to_string_lossy().into_owned(),
    });
    std::fs::write(clean_install.join("install.json"), rune_json::to_vec(&receipt_v1).unwrap()).unwrap();
    assert!(
        has_receipt(&spec, &clean_install),
        "accepted_artifacts entry must validate"
    );
    let receipt_bad = rune_json::json!({
        "app": "acme",
        "artifact": "other-artifact",
        "channel": "beta",
        "method": "direct",
        "root": clean_install.to_string_lossy().into_owned(),
    });
    std::fs::write(clean_install.join("install.json"), rune_json::to_vec(&receipt_bad).unwrap()).unwrap();
    assert!(!has_receipt(&spec, &clean_install));

    // 4. check_install_contents allows non-empty directory containing an `allowed_existing_exes` entry.
    let legacy_dir = dir.join("legacy-install");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("random.txt"), b"x").unwrap();
    assert!(
        check_install_contents(&spec, &legacy_dir).is_err(),
        "non-empty unrelated dir must be rejected"
    );
    std::fs::write(legacy_dir.join("acme-legacy.exe"), b"MZ").unwrap();
    assert!(
        check_install_contents(&spec, &legacy_dir).is_ok(),
        "dir containing allowed_existing_exes entry must be accepted"
    );

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn parse_optional_u64_env_handles_absent_zero_and_valid_values() {
    use std::ffi::OsStr;

    use crate::apply::parse_optional_u64_env;

    assert_eq!(parse_optional_u64_env(None, true), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("")), false), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("   ")), true), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("abc")), false), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("-1")), false), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("0")), true), None);
    assert_eq!(parse_optional_u64_env(Some(OsStr::new("0")), false), Some(0));
    assert_eq!(
        parse_optional_u64_env(Some(OsStr::new(" 1700000000123456 ")), true),
        Some(1_700_000_000_123_456)
    );
}

#[test]
fn resolve_click_epoch_us_consumes_env_override_once() {
    use std::sync::atomic::AtomicBool;

    use crate::apply::resolve_click_epoch_us_with;

    let consumed = AtomicBool::new(false);
    let mut env_reads = 0usize;
    let first = resolve_click_epoch_us_with(
        &consumed,
        || {
            env_reads += 1;
            Some(1_700_000_000_111_222)
        },
        || 2_000_000_000_000_000,
    );
    let second = resolve_click_epoch_us_with(
        &consumed,
        || {
            env_reads += 1;
            Some(1_700_000_000_111_222)
        },
        || 2_000_000_000_000_000,
    );
    assert_eq!(first, Some(1_700_000_000_111_222));
    assert_eq!(second, Some(2_000_000_000_000_000));
    assert_eq!(env_reads, 1);

    assert_eq!(
        resolve_click_epoch_us_with(&AtomicBool::new(false), || None, || 42),
        Some(42)
    );
    assert_eq!(
        resolve_click_epoch_us_with(&AtomicBool::new(false), || None, || 0),
        None
    );
}
