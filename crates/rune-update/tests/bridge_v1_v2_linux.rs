//! Linux `v1 <-> v2` mixed-version compatibility bridge tests (`R-01`, `R-02`, `R-05`, `R-12`, `R-14`):
//! - `v1_supervisor_to_v2_child`: only `OPENCODE_UPDATE_*` set -> `'M'` -> `'G'` -> `'R'` AND
//!   abort-EOF `_exit(0)` zero-side-effect exit.
//! - `v2_supervisor_to_v1_child`: mock `v1` child reading ONLY `OPENCODE_UPDATE_*` driven by the
//!   real `v2` supervisor -> full `'M'`/`'G'`/`'R'` overlapped swap with zero rollback.
//! - Frozen `v1` `staged-linux.json`, `installed-appimage.json`, `X-OpenCode-Managed=true`, and
//!   `.opencode-rune.updates-<uid>` stage-root adoption.

#![cfg(all(target_os = "linux", feature = "in-app"))]
#![allow(unsafe_code)]

mod support;

use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
#[cfg(feature = "test-hooks")]
use std::path::PathBuf;
use std::time::Duration;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_update::apply::{LinuxApplyArgs, build_linux_apply_argv};
use rune_update::config::UpdaterConfig;
use rune_update::engine::UpdateEngine;
use rune_update::feed::AnomalyFeed;
use rune_update::hooks::{DefaultHooks, ExternalOpen, UpdateHooks};
use rune_update::linux::dirfd;
use rune_update::linux::receipt::{
    self, LEGACY_INSTALLED_RECEIPT, StagedKind, choose_stage_root, read_installed_receipt,
    read_staged_receipt, stat_staged_payload, sync_installed_receipt, write_installed_receipt,
};
use rune_update::linux::unpacked::{
    INSTALL_SCHEMA, InstallReceipt, install_linux_in, uninstall_linux_in, write_install_receipt,
};
use rune_update::linux::xdg::{
    XdgPaths, desktop_entry_content, desktop_owned_by_prefix, refresh_xdg_registration_in,
};
use rune_update::linux::{Linux, LinuxUpdateConfig, detect, supervisor};
use rune_update::machine::Target;
use rune_update::model::BuildChannel;
use rune_update::platform::Platform as _;
use rune_update::store::{InstalledRelease, MemoryUpdateStore, StoreData, UpdateStore as _};
use rune_update::transport::{HttpRequest, HttpResponse, Transport, TransportError};
use rune_update::trust::{SignatureMode, TrustPolicy};

#[cfg(feature = "test-hooks")]
use rune_update::fault::{FaultPlan, Timeouts, with_fault_plan};
#[cfg(feature = "test-hooks")]
use rune_update::linux::spawn::spawn_supervisor_with_exe;
#[cfg(feature = "test-hooks")]
use std::os::unix::process::CommandExt as _;
#[cfg(feature = "test-hooks")]
use std::process::{Command, Stdio};

#[cfg(feature = "test-hooks")]
fn wait_timing_ok(updates: &std::path::Path) {
    let t0 = rune_core::time::now();
    while rune_core::time::now().saturating_duration_since(t0) < Duration::from_secs(4) {
        if let Ok(txt) = fs::read_to_string(updates.join("apply-timing.json"))
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
        {
            assert_eq!(v["ok"], true, "timing: {v}");
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("apply-timing.json not written");
}

#[cfg(feature = "test-hooks")]
fn probe_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_rune-update-probe"))
}

#[cfg(feature = "test-hooks")]
fn pipe_pair() -> (libc::c_int, libc::c_int) {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: valid 2-element array for pipe2.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    (fds[0], fds[1])
}

#[cfg(feature = "test-hooks")]
fn read_byte_timeout(fd: libc::c_int, timeout_ms: libc::c_int) -> Option<u8> {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: valid single pollfd struct.
    let n = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if n <= 0 {
        return None;
    }
    let mut b = [0u8; 1];
    // SAFETY: reading 1 byte from open pipe read end.
    let r = unsafe { libc::read(fd, b.as_mut_ptr().cast(), 1) };
    (r == 1).then_some(b[0])
}

/// Proves a frozen `v1` supervisor (emitting ONLY `OPENCODE_UPDATE_*`, zero `RUNE_UPDATE_*`)
/// cleanly drives a `v2` child through `'M'` -> `'G'` -> `'R'` AND cleanly aborts on wait-pipe
/// EOF (`_exit(0)` with zero `$RUNE_READY_DIR` receipt written).
#[cfg(feature = "test-hooks")]
#[test]
fn v1_supervisor_to_v2_child_overlapped_and_abort_eof() {
    let sb = support::unique_sandbox("bridge-v1-to-v2");
    let child_bin = sb.join("v2-child");
    support::probe_builder::stamp_probe_binary(
        &probe_bin(),
        &child_bin,
        &support::probe_builder::ProbeSpec {
            app: "opencode-rune",
            version: "2.0.0",
            channel: "dev",
            mode: "happy",
            extra_u64: 0,
        },
    )
    .unwrap();

    // Case 1: Full v1 ('M' -> 'G' -> 'R') happy path using ONLY OPENCODE_UPDATE_* env vars!
    let ready_dir_ok = sb.join("ready-ok");
    let (ready_r, ready_w) = pipe_pair();
    let (wait_r, wait_w) = pipe_pair();
    let mut cmd = Command::new(&child_bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("RUNE_UPDATE_READY_FD")
        .env_remove("RUNE_UPDATE_WAIT_FD")
        .env_remove("RUNE_UPDATE_WARMED")
        .env_remove("RUNE_UPDATE_STDERR_PIPE")
        .env("OPENCODE_UPDATE_READY_FD", "3")
        .env("OPENCODE_UPDATE_WAIT_FD", "4")
        .env("OPENCODE_UPDATE_WARMED", "1")
        .env("OPENCODE_UPDATE_STDERR_PIPE", "1")
        .env("RUNE_READY_DIR", &ready_dir_ok);
    // SAFETY: async-signal-safe dup2 in pre_exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::dup2(ready_w, 3) < 0 || libc::dup2(wait_r, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn().expect("spawn v2 child");
    // SAFETY: closing child's ends in parent.
    unsafe {
        libc::close(ready_w);
        libc::close(wait_r);
    }
    assert_eq!(
        read_byte_timeout(ready_r, 3000),
        Some(b'M'),
        "expected 'M' from v2 child"
    );
    // Child must remain parked until 'G'.
    assert!(child.try_wait().unwrap().is_none());
    // SAFETY: writing single 'G' byte to open wait_w pipe.
    assert_eq!(unsafe { libc::write(wait_w, b"G".as_ptr().cast(), 1) }, 1);
    // SAFETY: closing wait_w after sending 'G'.
    unsafe { libc::close(wait_w) };
    assert_eq!(
        read_byte_timeout(ready_r, 3000),
        Some(b'R'),
        "expected 'R' from v2 child"
    );
    // SAFETY: closing ready_r after receiving 'R'.
    unsafe { libc::close(ready_r) };
    let st = support::proc_inspect::wait_child_timeout(&mut child, Duration::from_secs(3))
        .unwrap()
        .expect("v2 child exited");
    assert!(st.success());
    assert!(
        ready_dir_ok
            .join(format!("app.opencode-rune.{}", child.id()))
            .is_file()
    );

    // Case 2: Wait-pipe EOF before 'G' -> v2 child exits immediately via _exit(0) without writing receipt!
    let ready_dir_eof = sb.join("ready-eof");
    let (ready_r2, ready_w2) = pipe_pair();
    let (wait_r2, wait_w2) = pipe_pair();
    let mut cmd2 = Command::new(&child_bin);
    cmd2.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("RUNE_UPDATE_READY_FD")
        .env_remove("RUNE_UPDATE_WAIT_FD")
        .env("OPENCODE_UPDATE_READY_FD", "3")
        .env("OPENCODE_UPDATE_WAIT_FD", "4")
        .env("RUNE_READY_DIR", &ready_dir_eof);
    // SAFETY: async-signal-safe dup2 in pre_exec.
    unsafe {
        cmd2.pre_exec(move || {
            if libc::dup2(ready_w2, 3) < 0 || libc::dup2(wait_r2, 4) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child2 = cmd2.spawn().expect("spawn v2 child eof");
    // SAFETY: closing unused ends in parent.
    unsafe {
        libc::close(ready_w2);
        libc::close(wait_r2);
    }
    assert_eq!(read_byte_timeout(ready_r2, 3000), Some(b'M'));
    // Drop wait_w2 without sending 'G' -> EOF -> immediate _exit(0)!
    // SAFETY: closing wait_w2 sends EOF to parked child.
    unsafe { libc::close(wait_w2) };
    let st2 = support::proc_inspect::wait_child_timeout(&mut child2, Duration::from_secs(3))
        .unwrap()
        .expect("v2 child exited on EOF");
    // SAFETY: closing ready_r2.
    unsafe { libc::close(ready_r2) };
    assert_eq!(st2.code(), Some(0), "aborted child must call _exit(0)");
    assert!(
        !ready_dir_eof.exists(),
        "aborted child must not write readiness receipt"
    );
    fs::remove_dir_all(&sb).ok();
}

/// Proves the real `v2` `--apply-update` supervisor (configured with `legacy_env_prefix =
/// Some("OPENCODE_UPDATE")`) dual-emits `OPENCODE_UPDATE_*` alongside `RUNE_UPDATE_*` so a mock
/// `v1` child reading ONLY `OPENCODE_UPDATE_*` completes `'M'`/`'G'`/`'R'` with zero rollback!
#[cfg(feature = "test-hooks")]
#[test]
fn v2_supervisor_to_v1_child_dual_emit_overlapped() {
    let sb = support::unique_sandbox("bridge-v2-to-v1");
    let updates = sb.join("updates");
    fs::create_dir_all(&updates).unwrap();
    fs::set_permissions(&updates, Permissions::from_mode(0o700)).unwrap();

    let dest = sb.join("OpenCode.AppImage");
    fs::write(&dest, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&dest, Permissions::from_mode(0o755)).unwrap();

    let sha = "e".repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    fs::create_dir_all(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, Permissions::from_mode(0o700)).unwrap();
    let staged = ready_dir.join("update.AppImage");
    let marker = sb.join("v1-child-saw-opencode-env.txt");
    // Mock v1 child reads ONLY OPENCODE_UPDATE_* env vars and speaks 'M' -> 'G' -> 'R'!
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         RFD=\"$OPENCODE_UPDATE_READY_FD\"\n\
         WFD=\"$OPENCODE_UPDATE_WAIT_FD\"\n\
         [ \"$OPENCODE_UPDATE_WARMED\" = \"1\" ]\n\
         [ \"$OPENCODE_UPDATE_STDERR_PIPE\" = \"1\" ]\n\
         [ -n \"$OPENCODE_UPDATE_PREV_PID\" ]\n\
         printf 'M' >&\"$RFD\"\n\
         TOK=$(dd bs=1 count=1 <&\"$WFD\" 2>/dev/null)\n\
         [ \"$TOK\" = \"G\" ]\n\
         printf 'ok:%s' \"$OPENCODE_UPDATE_PREV_PID\" > '{}'\n\
         printf 'R' >&\"$RFD\"\n",
        marker.display()
    );
    fs::write(&staged, script).unwrap();
    fs::set_permissions(&staged, Permissions::from_mode(0o755)).unwrap();

    let meta = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();
    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();

    let u = UpdaterConfig::new("OpenCode (Rune)", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    let cfg = LinuxUpdateConfig::from_updater(&u);

    let mut old_p = Command::new(probe_bin())
        .args(["--grandchild-sleep", "5000"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let plan = FaultPlan {
        timeouts: Timeouts {
            exit_wait_ms: 2000,
            main_timeout_ms: 2000,
            first_frame_ms: 2000,
            fallback_survival_ms: 200,
        },
        ..FaultPlan::default()
    };
    let res = with_fault_plan(plan, || {
        spawn_supervisor_with_exe(
            &probe_bin(),
            old_p.id(),
            &dest,
            &staged,
            &ready_dir,
            parent_id,
            meta,
            "2.0.0",
            &sha,
            &updates,
            true,
            false,
            None,
            &[],
            &cfg,
        )
    });
    support::proc_inspect::kill_and_reap(&mut old_p);
    assert!(
        res.is_ok(),
        "v2 supervisor -> v1 child handoff failed: {res:?}"
    );

    wait_timing_ok(&updates);
    assert!(fs::read_to_string(&marker).unwrap().starts_with("ok:"));
    assert_eq!(read_installed_receipt(&updates).unwrap().version, "2.0.0");
    fs::remove_dir_all(&sb).ok();
}

/// Proves frozen `v1` receipts (`staged-linux.json`, legacy `installed-appimage.json`), legacy
/// `.opencode-rune.updates-<uid>` stage root adoption, and `X-OpenCode-Managed=true` desktop
/// ownership compatibility (`R-12`, `R-14`).
#[test]
fn frozen_v1_receipts_desktop_and_stage_root_adoption() {
    let sb = support::unique_sandbox("bridge-v1-receipts");
    let uid = dirfd::effective_uid();
    let updates = sb.join("updates");
    fs::create_dir_all(&updates).unwrap();
    fs::set_permissions(&updates, Permissions::from_mode(0o700)).unwrap();

    let u = UpdaterConfig::new("OpenCode (Rune)", "1.5.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("opencode-rune")
        .with_wm_class("opencode-rune")
        .with_stage_root_prefix("rune-custom")
        .with_legacy_stage_root_prefix("opencode-rune")
        .with_legacy_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_prefix_key("X-OpenCode-Prefix")
        .with_legacy_stage_warm_env("OPENCODE_STAGE_WARM");

    // 1. Frozen v1 `.opencode-rune.updates-<uid>` root + frozen v1 `staged-linux.json`.
    let dest_parent = sb.join("install-parent");
    fs::create_dir_all(&dest_parent).unwrap();
    let legacy_root = dest_parent.join(format!(".opencode-rune.updates-{uid}"));
    fs::create_dir_all(&legacy_root).unwrap();
    fs::set_permissions(&legacy_root, Permissions::from_mode(0o700)).unwrap();

    let sha = "f".repeat(64);
    let ready_name = format!("ready-{sha}-{}-1", std::process::id());
    let ready_dir = legacy_root.join(&ready_name);
    fs::create_dir_all(&ready_dir).unwrap();
    fs::set_permissions(&ready_dir, Permissions::from_mode(0o700)).unwrap();
    fs::write(ready_dir.join("update.AppImage"), b"frozen-v1-appimage").unwrap();
    let st = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();

    let frozen_staged_json = serde_json::json!({
        "kind": "appimage",
        "version": "1.6.0",
        "sha256": sha,
        "dir": ready_name,
        "payload": "update.AppImage",
        "root": legacy_root.to_str().unwrap(),
        "dev": st.dev,
        "ino": st.ino,
        "size": st.size,
        "ctime_nsec": st.ctime_nsec,
        "needs_extract_and_run": false
    });
    fs::write(
        updates.join(receipt::STAGED_RECEIPT),
        serde_json::to_vec(&frozen_staged_json).unwrap(),
    )
    .unwrap();
    let parsed = read_staged_receipt(&updates).expect("parse frozen v1 staged-linux.json");
    assert_eq!(parsed.kind, StagedKind::AppImage);
    assert_eq!(parsed.ready_dir(&updates), Some(ready_dir));

    // When updates_dir is unreadable/different, choose_stage_root adopts existing `.opencode-rune.updates-<uid>`.
    let parent_id = dirfd::check_parent_dir(&dest_parent, uid).unwrap();
    let fake_bad_updates = sb.join("symlink-updates");
    std::os::unix::fs::symlink(&dest_parent, &fake_bad_updates).unwrap();
    let chosen = choose_stage_root(&fake_bad_updates, &dest_parent, parent_id, uid, &cfg).unwrap();
    assert_eq!(
        chosen, legacy_root,
        "must adopt existing legacy .opencode-rune.updates-<uid>"
    );

    // 2. Frozen v1 `installed-appimage.json` fallback -> promoted into store, then superseded by installed-linux.json.
    let bin = dest_parent.join("OpenCode.AppImage");
    fs::write(&bin, b"running-appimage").unwrap();
    let meta = fs::symlink_metadata(&bin).unwrap();
    let legacy_installed = serde_json::json!({
        "version": "1.5.0",
        "sha256": "1".repeat(64),
        "dev": meta.dev(),
        "ino": meta.ino(),
    });
    fs::write(
        updates.join(LEGACY_INSTALLED_RECEIPT),
        serde_json::to_vec(&legacy_installed).unwrap(),
    )
    .unwrap();
    let inst = read_installed_receipt(&updates).expect("fallback to installed-appimage.json");
    assert_eq!(inst.version, "1.5.0");
    let store = MemoryUpdateStore::default();
    sync_installed_receipt(&updates, &bin, "1.5.0", &store);
    assert_eq!(
        store
            .load()
            .unwrap()
            .installed_release
            .as_ref()
            .map(|r| r.sha256.as_str()),
        Some("1".repeat(64).as_str())
    );
    write_installed_receipt(&updates, &bin, "1.6.0", &"2".repeat(64));
    assert!(!updates.join(LEGACY_INSTALLED_RECEIPT).exists());
    assert_eq!(read_installed_receipt(&updates).unwrap().version, "1.6.0");

    // 3. Frozen v1 `X-OpenCode-Managed=true` desktop entry recognized and upgraded to
    // `X-Rune-Managed=true` strictly inside an isolated sandbox XDG root (zero real $HOME writes).
    let prefix = dest_parent.join("opencode-app");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    let xdg = XdgPaths::from_root(&sb);
    let apps_dir = xdg.data_home.join("applications");
    fs::create_dir_all(&apps_dir).unwrap();
    let desktop = apps_dir.join("opencode-rune.desktop");
    fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nType=Application\nName=OpenCode\nExec={}/bin/opencode-rune %U\nX-OpenCode-Managed=true\nX-OpenCode-Prefix={}\n",
            prefix.display(),
            prefix.display()
        ),
    )
    .unwrap();
    assert!(desktop_owned_by_prefix(&desktop, &prefix, &cfg, uid));
    let out = refresh_xdg_registration_in(
        &prefix,
        &[],
        &cfg,
        &xdg.data_home,
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(out.xdg_registered);
    let upgraded = fs::read_to_string(&desktop).unwrap();
    assert!(upgraded.contains("X-Rune-Managed=true"));

    fs::remove_dir_all(&sb).ok();
}

#[derive(Clone)]
struct MapTransport {
    routes: Arc<Mutex<std::collections::HashMap<String, Vec<u8>>>>,
    seen: Arc<Mutex<Vec<HttpRequest>>>,
}

impl MapTransport {
    fn new() -> Self {
        Self {
            routes: Arc::new(Mutex::new(std::collections::HashMap::new())),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn insert(&self, url: &str, body: Vec<u8>) {
        self.routes.lock().unwrap().insert(url.to_owned(), body);
    }
    #[allow(dead_code)]
    fn requests(&self) -> Vec<HttpRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for MapTransport {
    fn get(&self, req: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.seen.lock().unwrap().push(req.clone());
        let (status, bytes) = self
            .routes
            .lock()
            .unwrap()
            .get(&req.url)
            .cloned()
            .map_or((404, Vec::new()), |b| (200, b));
        Ok(HttpResponse {
            status,
            headers: Vec::new(),
            body: Box::new(std::io::Cursor::new(bytes)),
        })
    }
}

fn host_prefix() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "linux-arm64"
    } else {
        "linux-x64"
    }
}

fn write_receipt_min(root: &std::path::Path) {
    let r = InstallReceipt {
        schema: INSTALL_SCHEMA,
        channel: "dev".into(),
        installed_at: 1,
        xdg_registered: false,
        installed_icons: Vec::new(),
    };
    write_install_receipt(root, &r).unwrap();
}

fn dev_trust() -> TrustPolicy {
    TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        ..TrustPolicy::default()
    }
}

fn anomaly_manifest(ver: &str, seq: u64, targets: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 1, "app": "acme", "artifact": "desktop", "channel": "dev", "sequence": seq,
        "release": { "version": ver, "rollout_percent": 100, "targets": targets },
    }))
    .unwrap()
}

/// Proves `linux-x64-zst`/`linux-arm64-zst` resolution, `NoTarget => Err`, `BuildChannel::Local`
/// gating, `Linux::with_engine` store sharing, aligned external/fallback URLs, and stale
/// `installed_release` cleanup on external upgrade/downgrade.
#[test]
fn linux_target_resolution_no_target_error_local_gate_and_external_url() {
    let sb = support::unique_sandbox("linux-targets");
    let (root, updates) = (sb.join("install"), sb.join("updates"));
    fs::create_dir_all(root.join("bin")).unwrap();
    let exe = root.join("bin/acme-app");
    fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&exe, Permissions::from_mode(0o755)).unwrap();
    write_receipt_min(&root);

    let local_u = UpdaterConfig::new("Acme App", "1.0.0")
        .with_channels(BuildChannel::Local, "dev")
        .with_updates_dir(&updates)
        .with_trust(dev_trust());
    assert!(rune_update::linux::platform(&exe, &local_u).is_none());

    let lcfg = LinuxUpdateConfig::from_updater(&local_u).with_package_name("acme-app");
    let tx = Arc::new(MapTransport::new());
    let feed = Arc::new(AnomalyFeed::new(
        "https://release.example.test",
        "acme",
        "desktop",
        "dev",
    ));
    let stale = InstalledRelease {
        version: "0.9.0".into(),
        sha256: "a".repeat(64),
        sequence: None,
    };
    let store = Arc::new(MemoryUpdateStore::new(StoreData {
        installed_release: Some(stale),
        ..StoreData::default()
    }));
    let leng = Arc::new(UpdateEngine::new(
        local_u,
        feed.clone(),
        tx.clone(),
        store.clone(),
    ));
    assert!(Linux::with_engine(&exe, lcfg.clone(), leng.clone(), Arc::new(DefaultHooks)).is_none());
    assert!(
        Linux::with_engine(
            &exe,
            lcfg.with_allow_local_channel(true),
            leng,
            Arc::new(DefaultHooks)
        )
        .is_some()
    );
    assert!(store.load().unwrap().installed_release.is_none());

    let (zk, ak) = (
        format!("{}-zst", host_prefix()),
        format!("{}-appimage", host_prefix()),
    );
    let m_url = "https://release.example.test/acme/desktop/dev.json";
    let t_ok = serde_json::json!({
        zk.clone(): { "url": "https://cdn.example.test/a.tar.zst", "size": 1024, "sha256": "1".repeat(64) },
        ak.clone(): { "url": "https://cdn.example.test/a.AppImage", "size": 2048, "sha256": "2".repeat(64) },
    });
    tx.insert(m_url, anomaly_manifest("2.0.0", 2, t_ok));
    let dev_u = UpdaterConfig::new("Acme App", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_updates_dir(&updates)
        .with_trust(dev_trust());
    let dcfg = LinuxUpdateConfig::from_updater(&dev_u).with_package_name("acme-app");
    let eng = Arc::new(UpdateEngine::new(dev_u, feed, tx.clone(), store));
    let backend = Linux::with_engine(&exe, dcfg, eng, Arc::new(DefaultHooks)).unwrap();
    assert_eq!(
        backend.check().unwrap(),
        Some(Target::Restart("2.0.0".into()))
    );
    let want_fb = format!("https://release.example.test/acme/desktop/dev/{ak}");
    assert_eq!(
        backend.fallback_download_url().as_deref(),
        Some(want_fb.as_str())
    );

    let t_mac = serde_json::json!({
        "macos-arm64-zst": { "url": "https://cdn.example.test/m.tar.zst", "size": 1024, "sha256": "3".repeat(64) }
    });
    tx.insert(m_url, anomaly_manifest("2.1.0", 3, t_mac));
    let err = backend.check().unwrap_err();
    assert!(err.contains("no target") && err.contains(&zk), "got: {err}");
    fs::remove_dir_all(&sb).ok();
}

/// Proves `ExternalOpen::Handled` zero-`xdg-open` dispatch, fail-closed `Err`, dual-emitted
/// `X-OpenCode-Managed=true`/`X-OpenCode-Prefix=` `v2 -> v1` ownership, XDG/`forbidden_data_dirs`
/// prefix refusal, auto-derived `OPENCODE_STAGE_WARM`, and `merge_supervisor_env` host retention.
#[test]
fn linux_external_open_desktop_v2_v1_forbidden_prefixes_and_env_merge() {
    struct Hooks(AtomicUsize, AtomicUsize, Result<ExternalOpen, &'static str>);
    impl UpdateHooks for Hooks {
        fn preflight_external_url(&self, _: &str) -> Result<(), String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }
        fn open_external_url(&self, _: &str) -> Result<ExternalOpen, String> {
            self.1.fetch_add(1, Ordering::Relaxed);
            self.2.map_err(str::to_owned)
        }
    }

    let ok_h = Hooks(
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        Ok(ExternalOpen::Handled),
    );
    detect::open_external_url("https://example.test/a.AppImage", &ok_h).unwrap();
    assert_eq!(
        (
            ok_h.0.load(Ordering::Relaxed),
            ok_h.1.load(Ordering::Relaxed)
        ),
        (1, 1)
    );
    let err_h = Hooks(
        AtomicUsize::new(0),
        AtomicUsize::new(0),
        Err("hook refused"),
    );
    let e = detect::open_external_url("https://example.test/a.AppImage", &err_h).unwrap_err();
    assert!(
        e.contains("hook refused")
            && err_h.0.load(Ordering::Relaxed) == 1
            && err_h.1.load(Ordering::Relaxed) == 1
    );

    let sb = support::unique_sandbox("linux-xdg-forbidden");
    let xdg = XdgPaths {
        home: sb.clone(),
        data_home: sb.join("xdg-data"),
        local_bin: sb.join(".local/bin"),
    };
    let custom = sb.join("protected-data");
    fs::create_dir_all(&custom).unwrap();
    let mut u = UpdaterConfig::new("OpenCode (Rune)", "2.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    u.excluded_sibling_binaries = vec!["acme-cli".into()];
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("opencode-rune")
        .with_wm_class("opencode-rune")
        .with_legacy_desktop_marker("X-OpenCode-Managed=true")
        .with_legacy_desktop_prefix_key("X-OpenCode-Prefix")
        .with_prewarm_data_files(vec!["state.db".into()])
        .with_forbidden_data_dirs(vec![
            custom.to_string_lossy().into_owned(),
            "rel-data".into(),
        ]);

    assert_eq!(
        cfg.effective_legacy_stage_warm_env().as_deref(),
        Some("OPENCODE_STAGE_WARM")
    );
    let mut merged = cfg.clone();
    merged.merge_supervisor_env("");
    assert_eq!(merged.package_name, "opencode-rune");
    assert_eq!(merged.prewarm_data_files, vec!["state.db"]);
    assert_eq!(merged.updater.excluded_sibling_binaries, vec!["acme-cli"]);

    let prefix = sb.join(".local/lib/opencode-rune");
    let body = desktop_entry_content(&prefix, &cfg).unwrap();
    let pstr = prefix.display().to_string();
    for line in [
        "X-Rune-Managed=true".into(),
        format!("X-Rune-Prefix={pstr}"),
        "X-OpenCode-Managed=true".into(),
        format!("X-OpenCode-Prefix={pstr}"),
    ] {
        assert!(body.lines().any(|l| l.trim() == line), "missing {line}");
    }

    let dummy = sb.join("dummy");
    fs::write(&dummy, b"x").unwrap();
    let bad_dirs = [
        xdg.data_home.join("app"),
        xdg.data_home.clone(),
        xdg.home.join(".config/app"),
        xdg.home.join(".local/state/app"),
        xdg.home.join(".cache/app"),
        custom.clone(),
        custom.join("nested"),
        xdg.home.join("rel-data"),
    ];
    for bad in &bad_dirs {
        assert!(install_linux_in(&cfg, Some(bad), Some(&dummy), false, Some(&xdg)).is_err());
        assert!(uninstall_linux_in(&cfg, Some(bad), Some(&xdg)).is_err());
    }
    fs::remove_dir_all(&sb).ok();
}

/// Proves symlink-replaced `dest_parent` is refused inside `VerifiedDir::open_pinned` strictly
/// BEFORE any `.install.lock` file is created in the symlink target directory.
#[test]
fn linux_symlink_replaced_dest_parent_toctou_refuses_before_lock_file_creation() {
    let sb = support::unique_sandbox("linux-toctou-lock");
    let uid = dirfd::effective_uid();
    let (updates, dest_p, attacker) = (sb.join("updates"), sb.join("dest-p"), sb.join("attacker"));
    for d in [&updates, &dest_p, &attacker] {
        fs::create_dir_all(d).unwrap();
        fs::set_permissions(d, Permissions::from_mode(0o700)).unwrap();
    }
    let orig_id = dirfd::check_parent_dir(&dest_p, uid).unwrap();
    let sha = "c".repeat(64);
    let rdir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    fs::create_dir_all(&rdir).unwrap();
    fs::set_permissions(&rdir, Permissions::from_mode(0o700)).unwrap();
    fs::write(rdir.join("update.AppImage"), b"staged-bytes").unwrap();
    let meta = stat_staged_payload(&rdir, "update.AppImage").unwrap();

    fs::remove_dir_all(&dest_p).unwrap();
    std::os::unix::fs::symlink(&attacker, &dest_p).unwrap();

    let args = LinuxApplyArgs {
        dest: dest_p.join("App.AppImage"),
        ready_dir: rdir.clone(),
        staged_name: "update.AppImage".into(),
        parent_dev: orig_id.0,
        parent_ino: orig_id.1,
        staged_dev: meta.dev,
        staged_ino: meta.ino,
        staged_size: meta.size,
        staged_ctime: meta.ctime_nsec,
        version: "2.0.0".into(),
        sha256: sha,
        updates,
        cwd: sb.clone(),
        ctrl_fd: -1,
        ..LinuxApplyArgs::default()
    };
    let argv = build_linux_apply_argv(&args);
    let cfg = LinuxUpdateConfig::from_updater(&UpdaterConfig::new("Acme App", "1.0.0"));
    assert_ne!(supervisor::run_with_argv(&argv, None, Some(&cfg)), 0);
    assert!(
        fs::read_dir(&attacker).unwrap().next().is_none(),
        "no .install.lock allowed"
    );
    assert!(rdir.exists(), "pin refusal must preserve stage");
    fs::remove_dir_all(&sb).ok();
}

/// Proves unpacked `.tar.zst` with relative `libfoo.so.1 -> libfoo.so.1.2.3` symlinks streams cleanly,
/// delta staging emits `StageStep::Downloading { delta: true }` before `Patching`/`Verifying` with
/// download timeout + `User-Agent`, and overlapped `'M'`/`'G'`/`'R'` swap preserves the symlink live.
#[cfg(all(
    feature = "test-hooks",
    feature = "tar-zst",
    feature = "delta",
    feature = "diff",
    feature = "packaging"
))]
#[test]
fn linux_unpacked_tar_zst_relative_symlinks_delta_progress_and_overlapped_swap() {
    use rune_update::delta::{DiffOptions, create_patch};
    use rune_update::linux::delta;
    use rune_update::platform::StageStep;
    use rune_update::tar_zst::{PackOptions, pack_dir};

    let sb = support::unique_sandbox("linux-zst-symlink-delta");
    let (updates, live, v2_src, v3_src) =
        (sb.join("u"), sb.join("inst"), sb.join("v2"), sb.join("v3"));
    let build_tree = |root: &std::path::Path, ver: &str, lib_ver: &str| {
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("lib")).unwrap();
        let sp = support::probe_builder::ProbeSpec {
            app: "acme-app",
            version: ver,
            channel: "dev",
            mode: "happy",
            extra_u64: 0,
        };
        support::probe_builder::stamp_probe_binary(&probe_bin(), &root.join("bin/acme-app"), &sp)
            .unwrap();
        let target = format!("libfoo.so.{lib_ver}");
        fs::write(root.join("lib").join(&target), format!("lib-{ver}")).unwrap();
        std::os::unix::fs::symlink(&target, root.join("lib/libfoo.so.1")).unwrap();
    };
    build_tree(&live, "1.0.0", "1.0.0");
    write_receipt_min(&live);
    build_tree(&v2_src, "2.0.0", "1.2.3");
    build_tree(&v3_src, "3.0.0", "1.2.4");

    let popts = PackOptions {
        zstd_level: 1,
        symlinks: true,
        portable_names: false,
        ..PackOptions::default()
    };
    let (v2_z, v3_z, patch_p) = (
        sb.join("v2.tar.zst"),
        sb.join("v3.tar.zst"),
        sb.join("v1-v3.rnpatch"),
    );
    pack_dir(&v2_src, &v2_z, &popts).unwrap();
    pack_dir(&v3_src, &v3_z, &popts).unwrap();
    let (v2_b, (_, v2_sha)) = (
        fs::read(&v2_z).unwrap(),
        delta::sha256_regular_file(&v2_z).unwrap(),
    );
    let (v3_b, (_, v3_sha)) = (
        fs::read(&v3_z).unwrap(),
        delta::sha256_regular_file(&v3_z).unwrap(),
    );
    let dopts = DiffOptions {
        zstd_level: 1,
        from_sha256: Some("0".repeat(64)),
        to_sha256: Some(v3_sha.clone()),
        ..DiffOptions::default()
    };
    let diff = create_patch(&live, &v3_src, &patch_p, &dopts).unwrap();
    let patch_b = fs::read(&patch_p).unwrap();
    assert!((patch_b.len() as u64) < (v3_b.len() as u64));

    let tx = Arc::new(MapTransport::new());
    let zk = format!("{}-zst", host_prefix());
    let m_url = "https://release.example.test/acme/desktop/dev.json";
    tx.insert("https://cdn.example.test/v2.tar.zst", v2_b.clone());
    tx.insert("https://cdn.example.test/v3.tar.zst", v3_b.clone());
    tx.insert("https://cdn.example.test/v1-v3.rnpatch", patch_b.clone());

    let mut u = UpdaterConfig::new("Acme App", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_updates_dir(&updates)
        .with_trust(dev_trust());
    u.prewarm = false;
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("acme-app")
        .with_version_banner_prefix("acme-app");
    let feed = Arc::new(AnomalyFeed::new(
        "https://release.example.test",
        "acme",
        "desktop",
        "dev",
    ));
    let eng = Arc::new(UpdateEngine::new(
        u,
        feed,
        tx.clone(),
        Arc::new(MemoryUpdateStore::default()),
    ));
    let backend = Linux::with_engine(
        &live.join("bin/acme-app"),
        cfg.clone(),
        eng,
        Arc::new(DefaultHooks),
    )
    .unwrap()
    .with_helper_exe(probe_bin());

    let t2 = serde_json::json!({ zk.clone(): { "url": "https://cdn.example.test/v2.tar.zst", "size": v2_b.len(), "sha256": v2_sha } });
    tx.insert(m_url, anomaly_manifest("2.0.0", 2, t2));
    assert!(backend.check().unwrap().is_some());
    let sf = Arc::new(Mutex::new(Vec::new()));
    let sf2 = sf.clone();
    backend
        .stage(&move |step, _, _| sf2.lock().unwrap().push(step))
        .unwrap();
    assert!(
        sf.lock()
            .unwrap()
            .contains(&StageStep::Downloading { delta: false })
    );
    assert!(sf.lock().unwrap().contains(&StageStep::Unpacking));
    let r2 = read_staged_receipt(&updates).unwrap();
    let l2 = r2
        .ready_dir(&updates)
        .unwrap()
        .join(&r2.payload)
        .join("lib/libfoo.so.1");
    assert_eq!(fs::read_link(l2).unwrap(), PathBuf::from("libfoo.so.1.2.3"));

    let t3 = serde_json::json!({
        zk: {
            "url": "https://cdn.example.test/v3.tar.zst", "size": v3_b.len(), "sha256": v3_sha,
            "patches": [{ "format": "rnpatch-v1", "url": "https://cdn.example.test/v1-v3.rnpatch",
                "size": patch_b.len(), "sha256": diff.patch_sha256, "from_sha256": "0".repeat(64),
                "to_sha256": v3_sha, "from_version": "1.0.0" }]
        }
    });
    tx.insert(m_url, anomaly_manifest("3.0.0", 3, t3));
    assert!(backend.check().unwrap().is_some());
    let sd = Arc::new(Mutex::new(Vec::new()));
    let sd2 = sd.clone();
    backend
        .stage(&move |step, _, _| sd2.lock().unwrap().push(step))
        .unwrap();
    let sdv = sd.lock().unwrap();
    let dl_i = sdv
        .iter()
        .position(|s| *s == StageStep::Downloading { delta: true })
        .unwrap();
    let pa_i = sdv.iter().position(|s| *s == StageStep::Patching).unwrap();
    let ve_i = sdv.iter().position(|s| *s == StageStep::Verifying).unwrap();
    assert!(dl_i < pa_i && pa_i < ve_i, "steps={sdv:?}");
    let preq = tx
        .requests()
        .into_iter()
        .find(|r| r.url.ends_with("v1-v3.rnpatch"))
        .unwrap();
    assert!(
        preq.timeout.is_some()
            && preq
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("user-agent") && !v.is_empty())
    );

    let r3 = read_staged_receipt(&updates).unwrap();
    let r3_dir = r3.ready_dir(&updates).unwrap();
    let pid_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();
    let mut old_p = Command::new(probe_bin())
        .args(["--grandchild-sleep", "5000"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let plan = FaultPlan {
        timeouts: Timeouts {
            exit_wait_ms: 2000,
            main_timeout_ms: 2000,
            first_frame_ms: 2000,
            fallback_survival_ms: 200,
        },
        ..FaultPlan::default()
    };
    let res = with_fault_plan(plan, || {
        spawn_supervisor_with_exe(
            &probe_bin(),
            old_p.id(),
            &live,
            &r3_dir.join(&r3.payload),
            &r3_dir,
            pid_id,
            r3.meta(),
            "3.0.0",
            &r3.sha256,
            &updates,
            true,
            false,
            Some("acme-app"),
            &[],
            &cfg,
        )
    });
    support::proc_inspect::kill_and_reap(&mut old_p);
    assert!(res.is_ok(), "overlapped swap failed: {res:?}");
    wait_timing_ok(&updates);
    assert_eq!(
        fs::read_link(live.join("lib/libfoo.so.1")).unwrap(),
        PathBuf::from("libfoo.so.1.2.4")
    );
    let out = Command::new(live.join("bin/acme-app"))
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "acme-app 3.0.0 (dev)"
    );
    fs::remove_dir_all(&sb).ok();
}
