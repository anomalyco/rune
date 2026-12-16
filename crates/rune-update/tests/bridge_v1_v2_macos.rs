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
        ..Default::default()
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
        channel: None,
        exe_dev: 0,
        exe_ino: 0,
        exe_size: 0,
        exe_ctime_nsec: 0,
        app_dev: 0,
        app_ino: 0,
    };

    std::fs::remove_dir_all(&sb).ok();
}

#[test]
fn v1_to_v2_supervisor_options_merge_env_preserves_compiled_defaults_and_launch_mode_env() {
    use std::collections::HashMap;

    use rune_update::macos::spawn::{ENV_EXCLUDED_SIBLINGS, ENV_LAUNCH_MODE, ENV_LEGACY_PREFIX};
    use rune_update::macos::warm::ENV_WARM_DISABLE_ENV_VARS;
    use rune_update::macos::{SupervisorOptions, WarmConfig};

    let compiled = SupervisorOptions {
        legacy_env_prefix: Some("HOST_UPDATE".into()),
        gui_exe_names: vec!["host-gui".into()],
        excluded_sibling_binaries: vec!["host-cli".into(), "host-pty".into()],
        warm: WarmConfig {
            mac_dylib_prefix: Some("libhost_".into()),
            mac_bundle_fonts: vec!["Inter.ttf".into()],
            data_files: vec!["state.sqlite".into()],
            disable_env_vars: vec!["HOST_IMAGE_PAGES".into()],
        },
        launch_mode_env: Some("HOST_RUNE_UPDATE_LAUNCH".into()),
        force_nsworkspace: false,
        ..SupervisorOptions::default()
    };

    // 1. Unset (None) AND empty-string (Some("")) RUNE_UPDATE_* vars preserve 100% compiled-in defaults.
    for empty_val in [None, Some(OsString::new())] {
        let v1 = compiled.merge_env_with(|_| empty_val.clone());
        assert_eq!(v1.legacy_env_prefix.as_deref(), Some("HOST_UPDATE"));
        assert_eq!(v1.gui_exe_names, ["host-gui"]);
        assert_eq!(v1.excluded_sibling_binaries, ["host-cli", "host-pty"]);
        assert_eq!(v1.warm, compiled.warm);
        assert_eq!(
            v1.launch_mode_env.as_deref(),
            Some("HOST_RUNE_UPDATE_LAUNCH")
        );
        assert!(!v1.force_nsworkspace && !v1.warm.is_disabled_with(|_| empty_val.clone()));
    }
    for val in ["off", "helper-off"] {
        assert!(
            compiled
                .warm
                .is_disabled_with(|k| (k == "HOST_IMAGE_PAGES").then(|| val.into()))
        );
    }
    let ns =
        compiled.merge_env_with(|k| (k == "HOST_RUNE_UPDATE_LAUNCH").then(|| "nsworkspace".into()));
    assert!(ns.force_nsworkspace && ns.legacy_env_prefix.as_deref() == Some("HOST_UPDATE"));
    assert_eq!(ns.warm.disable_env_vars, ["HOST_IMAGE_PAGES"]);

    // 3. Explicit RUNE_UPDATE_* + ENV_WARM_DISABLE_ENV_VARS override only targeted fields.
    let ov: HashMap<&str, &str> = HashMap::from([
        (ENV_LEGACY_PREFIX, "CUSTOM_UPD"),
        (ENV_EXCLUDED_SIBLINGS, "alt-cli:alt-helper"),
        (ENV_LAUNCH_MODE, "nsworkspace"),
        (ENV_WARM_DISABLE_ENV_VARS, "ALT_PAGES_A:ALT_PAGES_B"),
    ]);
    let v2 = compiled.merge_env_with(|k| ov.get(k).map(OsString::from));
    assert_eq!(v2.legacy_env_prefix.as_deref(), Some("CUSTOM_UPD"));
    assert_eq!(v2.excluded_sibling_binaries, ["alt-cli", "alt-helper"]);
    assert_eq!(v2.gui_exe_names, ["host-gui"]);
    assert_eq!(v2.warm.disable_env_vars, ["ALT_PAGES_A", "ALT_PAGES_B"]);
    assert!(
        v2.warm
            .is_disabled_with(|k| (k == "ALT_PAGES_B").then(|| "off".into()))
    );
    assert!(v2.force_nsworkspace);
}

#[cfg(all(
    feature = "tar-zst",
    feature = "delta",
    feature = "packaging",
    feature = "test-hooks"
))]
#[test]
fn macos_dogfood_parity_streaming_delta_chain_zip_fallback_locks_and_policies() {
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use rune_update::{
        config::UpdaterConfig,
        delta::{DiffOptions, create_patch},
        engine::UpdateEngine,
        feed::AnomalyFeed,
        hooks::{ExternalOpen, UpdateHooks},
        machine::Target,
        macos::{MacPlatform, MacUpdateConfig, bundle::bundle_info},
        model::{BuildChannel, PatchFormat},
        packaging::manifest::{
            DeltaArtifactInput, ManifestBuildInput, TargetArtifactInput, build_and_sign_manifest,
            generate_keypair, sha256_checksum,
        },
        platform::{Platform as _, StageStep},
        store::{MemoryUpdateStore, UpdateStore as _},
        tar_zst::{PackOptions, pack_dir_to_writer},
        transport::{HttpRequest, HttpResponse, Transport, TransportError},
        trust::{MacTeamPolicy, SignatureMode, TrustPolicy},
        tx::{BundleTx, InstallLock, macos::DestDirLock},
    };

    struct MapTransport {
        routes: Mutex<HashMap<String, Vec<u8>>>,
        hits: Mutex<Vec<String>>,
    }
    impl MapTransport {
        fn insert(&self, url: impl Into<String>, body: Vec<u8>) {
            self.routes.lock().unwrap().insert(url.into(), body);
        }
        fn take_hits(&self) -> Vec<String> {
            std::mem::take(&mut *self.hits.lock().unwrap())
        }
    }
    impl Transport for MapTransport {
        fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.hits.lock().unwrap().push(req.url.clone());
            let (status, body) = match self.routes.lock().unwrap().get(&req.url).cloned() {
                Some(b) => (200, b),
                None => (404, Vec::new()),
            };
            let headers = if status == 200 {
                vec![("content-length".into(), body.len().to_string())]
            } else {
                Vec::new()
            };
            Ok(HttpResponse {
                status,
                headers,
                body: Box::new(Cursor::new(body)),
            })
        }
    }

    struct RecordingHooks {
        external_result: Mutex<Result<ExternalOpen, String>>,
        preflights: AtomicUsize,
        opens: AtomicUsize,
    }
    impl UpdateHooks for RecordingHooks {
        fn preflight_external_url(&self, url: &str) -> Result<(), String> {
            self.preflights.fetch_add(1, Ordering::SeqCst);
            rune_update::feed::allowed_update_url(url)
                .then_some(())
                .ok_or_else(|| format!("refusing URL {url}"))
        }
        fn open_external_url(&self, _url: &str) -> Result<ExternalOpen, String> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.external_result.lock().unwrap().clone()
        }
        fn format_error(&self, err: &str) -> String {
            format!("[formatted] {err}")
        }
    }

    struct RestoreModeGuard(PathBuf, u32);
    impl Drop for RestoreModeGuard {
        fn drop(&mut self) {
            std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(self.1)).ok();
        }
    }

    let sb = support::unique_sandbox("mac-dogfood-parity");
    let (apps_dir, updates_dir, build_root) = (
        sb.join("Applications"),
        sb.join("updates"),
        sb.join("builds"),
    );
    std::fs::create_dir_all(&apps_dir).unwrap();
    std::fs::create_dir_all(&updates_dir).unwrap();

    let (bundle_id, exe_name) = ("app.dogfood.stable", "dogfood-gui");
    let probe_bin = Path::new(env!("CARGO_BIN_EXE_rune-update-probe"));
    let build_bundle = |parent: &Path, bid: &str, ver: &str, fw_payload: &[u8]| -> PathBuf {
        let app = parent.join("Dogfood.app");
        let (macos, fw) = (
            app.join("Contents/MacOS"),
            app.join("Contents/Frameworks/Foo.framework"),
        );
        let fw_res = fw.join("Versions/A/Resources");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::create_dir_all(&fw_res).unwrap();
        std::fs::write(fw_res.join("data.bin"), fw_payload).unwrap();
        let plist = |id: &str, name: &str, pkg: &str, extra: &str| {
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>{id}</string><key>CFBundleName</key><string>{name}</string><key>CFBundleExecutable</key><string>{name}</string><key>CFBundleShortVersionString</key><string>{ver}</string><key>CFBundleVersion</key><string>{ver}</string><key>CFBundlePackageType</key><string>{pkg}</string>{extra}</dict></plist>\n"
            )
        };
        std::fs::write(
            fw_res.join("Info.plist"),
            plist(&format!("{bid}.foo"), "Foo", "FMWK", ""),
        )
        .unwrap();
        std::fs::copy(probe_bin, fw.join("Versions/A/Foo")).unwrap();
        symlink("A", fw.join("Versions/Current")).unwrap();
        symlink("Versions/Current/Foo", fw.join("Foo")).unwrap();
        symlink("Versions/Current/Resources", fw.join("Resources")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            plist(bid, exe_name, "APPL", "<key>LSUIElement</key><true/>"),
        )
        .unwrap();
        support::probe_builder::stamp_probe_binary(
            probe_bin,
            &macos.join(exe_name),
            &support::probe_builder::ProbeSpec {
                app: "dogfood",
                version: ver,
                channel: "dev",
                mode: "happy",
                extra_u64: 0,
            },
        )
        .unwrap();
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--force", "--deep", "--sign", "-"])
                .arg(&app)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        app
    };

    let pack_zst = |dir: &Path| -> Vec<u8> {
        let mut out = Vec::new();
        pack_dir_to_writer(
            dir,
            &mut out,
            &PackOptions {
                zstd_level: 1,
                symlinks: true,
                portable_names: false,
                ..PackOptions::default()
            },
        )
        .unwrap();
        out
    };
    let pack_zip = |app_dir: &Path, out_zip: &Path| -> Vec<u8> {
        assert!(
            Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--keepParent"])
                .arg(app_dir)
                .arg(out_zip)
                .status()
                .unwrap()
                .success()
        );
        std::fs::read(out_zip).unwrap()
    };

    let live_app = build_bundle(&apps_dir, bundle_id, "1.0.0", b"fw-v1-bytes");
    let live_exe = live_app.join("Contents/MacOS").join(exe_name);
    let (v2_p, v3_p, v4_p) = (
        build_root.join("v2"),
        build_root.join("v3"),
        build_root.join("v4"),
    );
    let v2_app = build_bundle(&v2_p, bundle_id, "2.0.0", b"fw-v2-bytes-updated");
    let v3_app = build_bundle(&v3_p, bundle_id, "3.0.0", b"fw-v3-bytes-chained");
    let v4_app = build_bundle(&v4_p, bundle_id, "4.0.0", b"fw-v4-zip-fallback");

    let (v2_zst, v3_zst) = (pack_zst(&v2_p), pack_zst(&v3_p));
    let (v2_sha, v3_sha) = (sha256_checksum(&v2_zst), sha256_checksum(&v3_zst));
    let v2_to_v3_path = build_root.join("v2-to-v3.ocpatch");
    create_patch(
        &v2_app,
        &v3_app,
        &v2_to_v3_path,
        &DiffOptions {
            from_sha256: Some(v2_sha.to_hex()),
            to_sha256: Some(v3_sha.to_hex()),
            zstd_level: 1,
            ..DiffOptions::ocpatch_v1()
        },
    )
    .unwrap();
    let v2_to_v3_bytes = std::fs::read(&v2_to_v3_path).unwrap();
    assert!((v2_to_v3_bytes.len() as u64) < (v3_zst.len() as u64));
    let v4_zip = pack_zip(&v4_app, &build_root.join("v4.zip"));
    let v4_bad_zst = b"CORRUPT_NOT_ZSTD_BYTES_FOR_FALLBACK_TEST".to_vec();

    let (zst_key, zip_key, dmg_key) = if cfg!(target_arch = "aarch64") {
        ("macos-arm64-zst", "macos-arm64", "macos-arm64-dmg")
    } else {
        ("macos-x64-zst", "macos-x64", "macos-x64-dmg")
    };

    let kp = generate_keypair().unwrap();
    let base_url = "https://updates.example.test/release";
    let manifest_url = format!("{base_url}/dogfood/desktop/dev.json");
    let transport = Arc::new(MapTransport {
        routes: Mutex::new(HashMap::new()),
        hits: Mutex::new(Vec::new()),
    });
    let store = Arc::new(MemoryUpdateStore::default());
    let feed = Arc::new(AnomalyFeed::new(base_url, "dogfood", "desktop", "dev"));

    let make_cfg = |ver: &str, upd: &Path| {
        let mut c = UpdaterConfig::new("Dogfood", ver)
            .with_channels(BuildChannel::Dev, "dev")
            .with_updates_dir(upd)
            .with_trust(TrustPolicy {
                signature_mode: SignatureMode::Required,
                ed25519_public_keys: vec![kp.public_key],
                mac_team: MacTeamPolicy::Disabled,
                enforce_monotonic_sequence: true,
                ..TrustPolicy::default()
            });
        c.bundle_id = bundle_id.to_owned();
        c.prewarm = false;
        c
    };
    let engine = Arc::new(UpdateEngine::new(
        make_cfg("1.0.0", &updates_dir),
        feed,
        transport.clone(),
        store.clone(),
    ));
    let hooks = Arc::new(RecordingHooks {
        external_result: Mutex::new(Ok(ExternalOpen::Handled)),
        preflights: AtomicUsize::new(0),
        opens: AtomicUsize::new(0),
    });
    let make_plat = |exe: &Path, ver: &str, mac_cfg: MacUpdateConfig| {
        MacPlatform::with_engine(
            exe,
            make_cfg(ver, &updates_dir),
            mac_cfg,
            engine.clone(),
            hooks.clone(),
        )
    };
    let no_gk = || MacUpdateConfig {
        require_gatekeeper: Some(false),
        ..MacUpdateConfig::default()
    };
    let make_v3 = || {
        make_plat(
            &live_exe,
            "3.0.0",
            MacUpdateConfig {
                allow_any_bundle_id: true,
                ..no_gk()
            },
        )
        .unwrap()
    };

    // allowed_bundle_ids accepts configured sibling beta bundle ID while rejecting unrelated dev ID.
    let beta_app = build_bundle(&build_root.join("beta"), "app.dogfood.beta", "1.0.0", b"b");
    let dev_app = build_bundle(&build_root.join("dev"), "app.dogfood.dev", "1.0.0", b"d");
    let beta_cfg = MacUpdateConfig {
        allowed_bundle_ids: vec!["app.dogfood.beta".into()],
        ..no_gk()
    };
    assert!(
        make_plat(
            &beta_app.join("Contents/MacOS").join(exe_name),
            "1.0.0",
            beta_cfg.clone()
        )
        .is_some()
    );
    assert!(
        make_plat(
            &dev_app.join("Contents/MacOS").join(exe_name),
            "1.0.0",
            beta_cfg
        )
        .is_none()
    );

    let plat = make_plat(&live_exe, "1.0.0", no_gk()).expect("MacPlatform::with_engine");
    let target_in = |key: &str, url: &str, bytes: &[u8], patches: Vec<DeltaArtifactInput>| {
        TargetArtifactInput {
            target_key: key.into(),
            url: url.into(),
            size: bytes.len() as u64,
            checksum: sha256_checksum(bytes),
            patches,
        }
    };
    let sign_manifest = |seq: u64, ver: &str, targets: Vec<TargetArtifactInput>| -> Vec<u8> {
        build_and_sign_manifest(
            &ManifestBuildInput {
                app: "dogfood".into(),
                artifact: "desktop".into(),
                channel: "dev".into(),
                sequence: seq,
                version: ver.into(),
                rollout_percent: 100,
                required: false,
                notes: None,
                targets,
            },
            Some(kp.secret_key()),
        )
        .unwrap()
        .into_bytes()
    };

    // 1. NoTarget => Err (never silently Ok(None)).
    transport.insert(
        &manifest_url,
        sign_manifest(
            1,
            "2.0.0",
            vec![target_in(
                "windows-x64-zst",
                "files/win.tar.zst",
                b"win1",
                vec![],
            )],
        ),
    );
    assert!(plat.check().is_err());

    // 2. v1 -> v2 streaming .tar.zst with nested Framework symlinks + AnomalyFeed macos-*-zst key.
    let v2_url = format!("{base_url}/dogfood/desktop/files/v2.tar.zst");
    transport.insert(
        &manifest_url,
        sign_manifest(
            2,
            "2.0.0",
            vec![target_in(zst_key, "files/v2.tar.zst", &v2_zst, vec![])],
        ),
    );
    transport.insert(&v2_url, v2_zst);
    assert_eq!(plat.check().unwrap(), Some(Target::Restart("2.0.0".into())));
    let steps_v2 = Mutex::new(Vec::new());
    plat.stage(&|step, _, _| steps_v2.lock().unwrap().push(step))
        .expect("stage v2");
    let s2 = steps_v2.into_inner().unwrap();
    assert!(
        s2.contains(&StageStep::Downloading { delta: false })
            && s2.contains(&StageStep::Unpacking)
            && s2.contains(&StageStep::Verifying)
    );
    let _ = transport.take_hits();

    // 3. v2 -> v3 delta-chained after reconstructing a FRESH MacPlatform (persisted staged-bundle.json).
    let (v3_url, v3_patch_url) = (
        format!("{base_url}/dogfood/desktop/files/v3.tar.zst"),
        format!("{base_url}/dogfood/desktop/files/v2-v3.ocpatch"),
    );
    transport.insert(
        &manifest_url,
        sign_manifest(
            3,
            "3.0.0",
            vec![target_in(
                zst_key,
                "files/v3.tar.zst",
                &v3_zst,
                vec![DeltaArtifactInput {
                    format: PatchFormat::OcPatchV1,
                    url: "files/v2-v3.ocpatch".into(),
                    size: v2_to_v3_bytes.len() as u64,
                    checksum: sha256_checksum(&v2_to_v3_bytes),
                    from_sha256: v2_sha.to_hex(),
                    to_sha256: Some(v3_sha.to_hex()),
                }],
            )],
        ),
    );
    transport.insert(&v3_patch_url, v2_to_v3_bytes);
    let fresh_plat = make_plat(&live_exe, "1.0.0", no_gk()).expect("fresh MacPlatform");
    assert_eq!(
        fresh_plat.check().unwrap(),
        Some(Target::Restart("3.0.0".into()))
    );
    let steps_v3 = Mutex::new(Vec::new());
    fresh_plat
        .stage(&|step, _, _| steps_v3.lock().unwrap().push(step))
        .expect("stage v3 chained delta");
    let hits_v3 = transport.take_hits();
    assert!(hits_v3.contains(&v3_patch_url) && !hits_v3.contains(&v3_url));
    let s3 = steps_v3.into_inner().unwrap();
    assert!(
        s3.contains(&StageStep::Downloading { delta: true }) && s3.contains(&StageStep::Patching)
    );

    // Multi-admin / BundleTx destination-directory lock contention with ZERO dotfiles in apps_dir.
    {
        let _admin_b_lock = DestDirLock::acquire(&live_app, false).unwrap();
        assert!(fresh_plat.apply_sync().is_err());
        let mut tx = BundleTx::new(&live_app);
        assert!(tx.acquire_lock(false).is_err());
    }
    fresh_plat.apply_sync().expect("apply_sync v3");
    assert_eq!(bundle_info(&live_app).unwrap().version, "3.0.0");
    assert_eq!(
        std::fs::read_link(live_app.join("Contents/Frameworks/Foo.framework/Versions/Current"))
            .unwrap(),
        PathBuf::from("A")
    );
    assert_eq!(
        std::fs::read(
            live_app.join("Contents/Frameworks/Foo.framework/Versions/Current/Resources/data.bin")
        )
        .unwrap(),
        b"fw-v3-bytes-chained"
    );
    let persisted = store
        .load()
        .unwrap()
        .installed_release
        .expect("shared store");
    assert_eq!(
        (persisted.version.as_str(), persisted.sha256.as_str()),
        ("3.0.0", v3_sha.to_hex().as_str())
    );
    assert!(
        !InstallLock::lock_path_for(&live_app).unwrap().exists()
            && !updates_dir.join("install.lock").exists()
    );

    // 4. Corrupt .tar.zst -> Ed25519-verified .zip (ditto) fallback + <target>-dmg external URL.
    let (v4_zst_url, v4_zip_url) = (
        format!("{base_url}/dogfood/desktop/files/v4-bad.tar.zst"),
        format!("{base_url}/dogfood/desktop/files/v4.zip"),
    );
    let v4_manifest = sign_manifest(
        4,
        "4.0.0",
        vec![
            target_in(zst_key, "files/v4-bad.tar.zst", &v4_bad_zst, vec![]),
            target_in(zip_key, "files/v4.zip", &v4_zip, vec![]),
        ],
    );
    transport.insert(&manifest_url, v4_manifest.clone());
    transport.insert(&v4_zst_url, v4_bad_zst);
    transport.insert(&v4_zip_url, v4_zip);
    {
        let _restore = RestoreModeGuard(apps_dir.clone(), 0o755);
        std::fs::set_permissions(&apps_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let ro_plat = make_v3();
        let expected_dmg = format!("{base_url}/dogfood/desktop/dev/{dmg_key}");
        assert_eq!(
            ro_plat.check().unwrap(),
            Some(Target::External {
                version: "4.0.0".into(),
                url: expected_dmg.clone()
            })
        );
        assert_eq!(ro_plat.fallback_download_url(), Some(expected_dmg));
    }
    let plat_v3 = make_v3();
    assert_eq!(
        plat_v3.check().unwrap(),
        Some(Target::Restart("4.0.0".into()))
    );
    let _ = transport.take_hits();
    plat_v3
        .stage(&|_, _, _| {})
        .expect("corrupt .tar.zst falls back to verified .zip");
    let hits_v4 = transport.take_hits();
    let zst_pos = hits_v4
        .iter()
        .position(|u| u == &v4_zst_url)
        .expect("primary .tar.zst");
    let zip_pos = hits_v4
        .iter()
        .position(|u| u == &v4_zip_url)
        .expect("fallback .zip");
    assert!(zst_pos < zip_pos);

    // 5. Cached fallback adoption MUST reject an unsigned fallback (in-memory AND persisted).
    let mut unsigned_doc: serde_json::Value = serde_json::from_slice(&v4_manifest).unwrap();
    unsigned_doc["release"]["targets"][zip_key]
        .as_object_mut()
        .unwrap()
        .remove("signature");
    transport.insert(&manifest_url, serde_json::to_vec(&unsigned_doc).unwrap());
    assert_eq!(
        plat_v3.check().unwrap(),
        Some(Target::Restart("4.0.0".into()))
    );
    assert!(plat_v3.stage(&|_, _, _| {}).is_err());
    let fresh_v3 = make_v3();
    assert_eq!(
        fresh_v3.check().unwrap(),
        Some(Target::Restart("4.0.0".into()))
    );
    assert!(fresh_v3.stage(&|_, _, _| {}).is_err());

    plat_v3.apply_sync().expect("apply_sync v4 zip fallback");
    assert_eq!(bundle_info(&live_app).unwrap().version, "4.0.0");

    // 6. ExternalOpen::Handled and Err never fall through to /usr/bin/open; format_error wired.
    let dmg_u = "https://updates.example.test/app.dmg";
    let counts = || {
        (
            hooks.preflights.load(Ordering::SeqCst),
            hooks.opens.load(Ordering::SeqCst),
        )
    };
    assert!(plat_v3.external_install(dmg_u).is_ok());
    assert_eq!(counts(), (1, 1));
    *hooks.external_result.lock().unwrap() = Err("hook refused open".into());
    assert_eq!(
        plat_v3.external_install(dmg_u),
        Err("hook refused open".into())
    );
    assert_eq!(counts(), (2, 2));
    rune_update::macos::receipt::record_apply_failure(&updates_dir, "4.1.0", "disk full");
    assert_eq!(
        plat_v3.take_last_error().as_deref(),
        Some("[formatted] Could not install 4.1.0: disk full")
    );
    assert_eq!(plat_v3.take_last_error(), None);

    std::fs::remove_dir_all(&sb).ok();
}
