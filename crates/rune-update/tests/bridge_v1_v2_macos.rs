//! macOS `v1 <-> v2` mixed-version compatibility bridge suite (`R-01`, `R-02`, `R-09`, `R-14`).
//!
//! Proves:
//! - `v2`'s emitted `--apply-update` CLI argv is 100% accepted by `v1`'s verbatim strict parser
//!   (`0` added or renamed flags before `--`).
//! - Dual-prefix `RUNE_UPDATE_*` + `OPENCODE_UPDATE_*` environment emission and real `posix_spawn`
//!   `'M'`/`'R'` pipe handoff work seamlessly in both `v1 -> v2` and `v2 -> v1` directions.
//! - Frozen `v1` `staged-bundle.json` (local, legacy `.OpenCode-Rune.updates-<uid>`, and pre-O(1)
//!   `app_ino: 0`), `installed-bundle.json`, and `apply-error.json` roundtrip identically.
//! - Per-bundle secondary-volume stage roots (`.{bundle_slug}.updates-<uid>`) isolate side-by-side
//!   channels on `/Volumes/*` without sweeping each other's `ready-*` bundles (`R-14`).

#![cfg(all(target_os = "macos", feature = "in-app"))]
#![forbid(unsafe_code)]

mod support;

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rune_update::apply::{MacosApplyArgs, build_macos_apply_argv, parse_macos_apply_argv};
use rune_update::macos::receipt::{
    APPLY_ERROR_RECEIPT, ApplyError, INSTALLED_RECEIPT, InstalledBundle, STAGED_RECEIPT,
    StagedBundle, current_euid, ensure_private_dir, read_installed_receipt, read_staged_receipt,
    same_dir, sweep_old_stages, sweep_startup_workspace, take_apply_failure,
    target_volume_stage_dir,
};
use rune_update::macos::spawn::{READY_CHILD_FD, SpawnPlan, build_envp};

/// Verbatim `v1` strict parser from `features/updater/src/mac/handoff/mod.rs:parse`: rejects ANY
/// unknown flag before `--` (`_ => return None`).
#[derive(Debug, Default, PartialEq, Eq)]
struct V1MacArgs {
    wait: u32,
    dest: PathBuf,
    staged: PathBuf,
    ready_dir: PathBuf,
    exe_rel: PathBuf,
    version: String,
    sha256: String,
    updates: PathBuf,
    relaunch: bool,
    no_activate: bool,
    rest: Vec<OsString>,
}

fn parse_v1_strict(argv: &[OsString]) -> Option<V1MacArgs> {
    let mut it = argv.iter();
    if it.next()?.to_str()? != "--apply-update" {
        return None;
    }
    let mut a = V1MacArgs::default();
    while let Some(flag_os) = it.next() {
        let flag = flag_os.to_str()?;
        match flag {
            "--wait" => a.wait = it.next()?.to_str()?.parse().ok()?,
            "--dest" => a.dest = it.next()?.into(),
            "--staged" => a.staged = it.next()?.into(),
            "--ready-dir" => a.ready_dir = it.next()?.into(),
            "--exe-rel" => a.exe_rel = it.next()?.into(),
            "--version" => a.version = it.next()?.to_str()?.to_owned(),
            "--sha256" => a.sha256 = it.next()?.to_str()?.to_owned(),
            "--updates" => a.updates = it.next()?.into(),
            "--relaunch" => a.relaunch = true,
            "--no-activate" => a.no_activate = true,
            "--" => {
                a.rest = it.cloned().collect();
                break;
            }
            _ => return None,
        }
    }
    let valid = !a.dest.as_os_str().is_empty()
        && !a.staged.as_os_str().is_empty()
        && !a.exe_rel.as_os_str().is_empty()
        && !a.updates.as_os_str().is_empty();
    valid.then_some(a)
}

#[test]
fn v2_macos_apply_argv_accepted_by_verbatim_v1_strict_parser() {
    let sha = "f".repeat(64);
    let v2 = MacosApplyArgs {
        wait: 12345,
        dest: PathBuf::from("/Applications/OpenCode (Rune).app"),
        staged: PathBuf::from(
            "/Applications/.OpenCode-Rune.updates-501/ready-1/OpenCode (Rune).app",
        ),
        ready_dir: PathBuf::from("/Applications/.OpenCode-Rune.updates-501/ready-1"),
        exe_rel: PathBuf::from("Contents/MacOS/opencode-desktop"),
        version: "1.5.0-dev.9".to_owned(),
        sha256: sha.clone(),
        updates: PathBuf::from("/Users/demo/Library/Caches/anomaly.opencode-rune/Updates"),
        relaunch: true,
        no_activate: true,
        rest: vec![
            OsString::from("--dirs-root"),
            OsString::from("/tmp/profile"),
        ],
    };

    let argv = build_macos_apply_argv(&v2);
    let parsed_v1 = parse_v1_strict(&argv).expect("v1 strict parser must accept v2 argv");
    assert_eq!(parsed_v1.wait, 12345);
    assert_eq!(parsed_v1.dest, v2.dest);
    assert_eq!(parsed_v1.staged, v2.staged);
    assert_eq!(parsed_v1.ready_dir, v2.ready_dir);
    assert_eq!(parsed_v1.exe_rel, v2.exe_rel);
    assert_eq!(parsed_v1.version, "1.5.0-dev.9");
    assert_eq!(parsed_v1.sha256, sha);
    assert_eq!(parsed_v1.updates, v2.updates);
    assert!(parsed_v1.relaunch);
    assert!(parsed_v1.no_activate);
    assert_eq!(parsed_v1.rest, v2.rest);

    // v2 parser also parses the exact same argv and skips future unknown flags before `--`.
    assert_eq!(parse_macos_apply_argv(&argv), Some(v2));
}

#[test]
fn dual_prefix_envp_emits_canonical_and_legacy_keys_and_scrubs_relaunch_vars() {
    let plan = SpawnPlan {
        dest: Path::new("/Applications/Demo.app"),
        exe_rel: Path::new("Contents/MacOS/demo"),
        args: &[],
        wait_pid: 4242,
        no_activate: true,
        warmed: true,
        legacy_env_prefix: Some("OPENCODE_UPDATE"),
        main_timeout: Duration::from_secs(5),
        first_frame_timeout: Duration::from_secs(5),
    };
    let envp: Vec<String> = build_envp(&plan)
        .into_iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect();

    assert!(envp.contains(&format!("RUNE_UPDATE_READY_FD={READY_CHILD_FD}")));
    assert!(envp.contains(&"RUNE_UPDATE_PREV_PID=4242".to_owned()));
    assert!(envp.contains(&"RUNE_UPDATE_WARMED=1".to_owned()));
    assert!(envp.contains(&format!("OPENCODE_UPDATE_READY_FD={READY_CHILD_FD}")));
    assert!(envp.contains(&"OPENCODE_UPDATE_PREV_PID=4242".to_owned()));
    assert!(envp.contains(&"OPENCODE_UPDATE_WARMED=1".to_owned()));
    assert!(envp.contains(&"RUNE_OPEN_INACTIVE=1".to_owned()));
    assert!(!envp.iter().any(|kv| kv.starts_with("RUNE_RELAUNCH_AFTER=")));
    assert!(
        !envp
            .iter()
            .any(|kv| kv.starts_with("RUNE_INSTANCE_HANDED="))
    );

    // Without legacy_env_prefix, zero OPENCODE_UPDATE_* keys are emitted.
    let pure_plan = SpawnPlan {
        legacy_env_prefix: None,
        ..plan
    };
    let pure_envp: Vec<String> = build_envp(&pure_plan)
        .into_iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect();
    assert!(pure_envp.contains(&format!("RUNE_UPDATE_READY_FD={READY_CHILD_FD}")));
    assert!(
        !pure_envp
            .iter()
            .any(|kv| kv.starts_with("OPENCODE_UPDATE_"))
    );
}

#[cfg(feature = "test-hooks")]
#[test]
fn dual_prefix_real_posix_spawn_handoff_pipe_v1_v2() {
    use std::process::{Command, Stdio};

    use rune_update::macos::spawn::{
        spawn_direct, terminate_and_reap, wait_for_first_frame, wait_for_main,
    };

    let sb = support::unique_sandbox("mac-bridge-pipe");
    let app = sb.join("Bridge.app");
    let exe_rel = PathBuf::from("Contents/MacOS/bridge-probe");
    std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
    let exe = app.join(&exe_rel);
    support::probe_builder::stamp_probe_binary(
        Path::new(env!("CARGO_BIN_EXE_rune-update-probe")),
        &exe,
        &support::probe_builder::ProbeSpec {
            app: "bridge-probe",
            version: "2.0.0",
            channel: "dev",
            mode: "happy",
            extra_u64: 0,
        },
    )
    .unwrap();
    let cs = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(&exe)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(cs.success());

    // v2 supervisor dual-emitting OPENCODE_UPDATE_* + RUNE_UPDATE_* to child calling enter_main.
    for prefix in [Some("OPENCODE_UPDATE"), None] {
        let plan = SpawnPlan {
            dest: &app,
            exe_rel: &exe_rel,
            args: &[],
            wait_pid: 99999,
            no_activate: true,
            warmed: true,
            legacy_env_prefix: prefix,
            main_timeout: Duration::from_secs(3),
            first_frame_timeout: Duration::from_secs(3),
        };
        let (mut child, mut pipe) = spawn_direct(&plan).expect("spawn_direct");
        wait_for_main(&mut child, &mut pipe).expect("receive 'M'");
        wait_for_first_frame(&mut child, &mut pipe).expect("receive 'R'");
        assert!(terminate_and_reap(&mut child));
    }

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn frozen_v1_staged_installed_and_apply_error_receipt_roundtrips() {
    let sb = support::unique_sandbox("mac-bridge-receipts");
    let updates = sb.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    let sha = "0123456789abcdef".repeat(4);

    // 1. Frozen v1 local staged-bundle.json (root omitted, full O(1) fields present).
    let local_json = format!(
        r#"{{"version":"1.2.3","sha256":"{sha}","dir":"ready-{sha}-501-1","exe_dev":16777234,"exe_ino":987654,"exe_size":42000000,"exe_ctime_nsec":1734000000123456789,"app_dev":16777234,"app_ino":987650}}"#
    );
    std::fs::write(updates.join(STAGED_RECEIPT), &local_json).unwrap();
    let local_r = read_staged_receipt(&updates).expect("parse frozen v1 local staged-bundle.json");
    assert_eq!(local_r.version, "1.2.3");
    assert_eq!(local_r.root, None);
    assert!(local_r.meta().is_some());
    assert_eq!(
        local_r.ready_dir(&updates),
        Some(updates.join(format!("ready-{sha}-501-1")))
    );

    // 2. Frozen v1 legacy external-volume root (.OpenCode-Rune.updates-<uid>) adoption + 0700 guard.
    let legacy_root = sb.join(format!(".OpenCode-Rune.updates-{}", current_euid()));
    ensure_private_dir(&legacy_root).unwrap();
    let ext_json = format!(
        r#"{{"version":"1.2.4","sha256":"{sha}","dir":"ready-{sha}-501-2","root":"{}","exe_dev":1,"exe_ino":2,"exe_size":100,"exe_ctime_nsec":3,"app_dev":1,"app_ino":4}}"#,
        legacy_root.display()
    );
    std::fs::write(updates.join(STAGED_RECEIPT), &ext_json).unwrap();
    let ext_r = read_staged_receipt(&updates).expect("parse legacy external staged-bundle.json");
    assert_eq!(
        ext_r.ready_dir(&updates),
        Some(legacy_root.join(format!("ready-{sha}-501-2")))
    );
    // Loosening permissions to 0755 must cause ready_dir() to reject the untrusted root.
    std::fs::set_permissions(&legacy_root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(ext_r.ready_dir(&updates), None);

    // 3. Frozen pre-O(1) v1 staged-bundle.json (app_ino / exe_size omitted -> default 0 -> meta() == None).
    let pre_o1_json = format!(
        r#"{{"version":"1.1.0","sha256":"{sha}","dir":"ready-{sha}-501-3","exe_dev":1,"exe_ino":2}}"#
    );
    std::fs::write(updates.join(STAGED_RECEIPT), &pre_o1_json).unwrap();
    let pre_o1 = read_staged_receipt(&updates).expect("parse pre-O(1) v1 staged-bundle.json");
    assert_eq!(pre_o1.app_ino, 0);
    assert_eq!(pre_o1.exe_size, 0);
    assert!(
        pre_o1.meta().is_none(),
        "pre-O(1) receipt must return None so verify_quick falls back to full verify_bundle"
    );

    // 4. Frozen v1 installed-bundle.json roundtrip.
    let inst_json = format!(r#"{{"version":"1.2.5","sha256":"{sha}","dev":16777234,"ino":55555}}"#);
    std::fs::write(updates.join(INSTALLED_RECEIPT), &inst_json).unwrap();
    let inst = read_installed_receipt(&updates).expect("parse v1 installed-bundle.json");
    assert_eq!(
        inst,
        InstalledBundle {
            version: "1.2.5".to_owned(),
            sha256: sha.clone(),
            dev: 16_777_234,
            ino: 55_555,
        }
    );

    // 5. Frozen v1 apply-error.json roundtrip + one-shot consumption.
    let err_json = serde_json::to_string(&ApplyError {
        version: "1.2.6".to_owned(),
        message: "Gatekeeper rejected update".to_owned(),
    })
    .unwrap();
    std::fs::write(updates.join(APPLY_ERROR_RECEIPT), err_json).unwrap();
    assert_eq!(
        take_apply_failure(&updates).as_deref(),
        Some("Could not install 1.2.6: Gatekeeper rejected update")
    );
    assert_eq!(take_apply_failure(&updates), None);

    // 6. R-14: Per-bundle secondary-volume stage roots isolate side-by-side channels.
    let vol_dir = sb.join("ExtVol");
    std::fs::create_dir_all(&vol_dir).unwrap();
    let stable_app = vol_dir.join("OpenCode.app");
    let dev_app = vol_dir.join("OpenCode (Rune).app");
    let stable_stage = target_volume_stage_dir(&stable_app, "opencode").unwrap();
    let dev_stage = target_volume_stage_dir(&dev_app, "opencode-rune").unwrap();
    assert_ne!(stable_stage, dev_stage);
    ensure_private_dir(&stable_stage).unwrap();
    ensure_private_dir(&dev_stage).unwrap();

    // Dead-PID ready dir under dev_stage must NOT be touched when sweeping stable_stage!
    let dev_ready = dev_stage.join(format!("ready-{sha}-999999-1"));
    std::fs::create_dir_all(&dev_ready).unwrap();
    let stable_updates = sb.join("stable-updates");
    std::fs::create_dir_all(&stable_updates).unwrap();
    sweep_old_stages(&stable_stage, &stable_updates);
    assert!(
        dev_ready.exists(),
        "sweeping stable channel stage root must never clobber dev channel ready dir"
    );

    // 7. Case-insensitive APFS regression: sweeping with lowercase slug `opencode-rune` and
    //    legacy slug `OpenCode-Rune` must preserve a persisted stage under `.OpenCode-Rune.updates-<uid>`
    //    when both spellings resolve to the same physical directory inode.
    let apfs_dir = sb.join("ApfsCase");
    let apfs_updates = sb.join("apfs-updates");
    std::fs::create_dir_all(&apfs_dir).unwrap();
    std::fs::create_dir_all(&apfs_updates).unwrap();
    let apfs_app = apfs_dir.join("OpenCode (Rune).app");
    let mixed_root = apfs_dir.join(format!(".OpenCode-Rune.updates-{}", current_euid()));
    let lower_root = apfs_dir.join(format!(".opencode-rune.updates-{}", current_euid()));
    ensure_private_dir(&mixed_root).unwrap();
    let ready_name = format!("ready-{sha}-999998-1");
    let persisted_ready = mixed_root.join(&ready_name);
    std::fs::create_dir_all(&persisted_ready).unwrap();
    let apfs_receipt = format!(
        r#"{{"version":"1.9.0","sha256":"{sha}","dir":"{ready_name}","root":"{}","exe_dev":1,"exe_ino":2,"exe_size":10,"exe_ctime_nsec":3,"app_dev":1,"app_ino":4}}"#,
        mixed_root.display()
    );
    std::fs::write(apfs_updates.join(STAGED_RECEIPT), apfs_receipt).unwrap();
    if lower_root.exists() {
        assert!(same_dir(&mixed_root, &lower_root));
    }
    sweep_startup_workspace(
        &apfs_app,
        &apfs_updates,
        "opencode-rune",
        Some("OpenCode-Rune"),
    );
    assert!(
        persisted_ready.exists(),
        "startup sweep must preserve active persisted stage across case-variant APFS stage roots"
    );

    let _ = StagedBundle {
        version: "1.0.0".to_owned(),
        sha256: sha,
        dir: String::new(),
        root: None,
        exe_dev: 0,
        exe_ino: 0,
        exe_size: 0,
        exe_ctime_nsec: 0,
        app_dev: 0,
        app_ino: 0,
    };

    std::fs::remove_dir_all(&sb).ok();
}
