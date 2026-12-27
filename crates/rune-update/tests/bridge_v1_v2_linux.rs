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
use rune_update::linux::{Linux, LinuxUpdateConfig, detect, install_cli, supervisor};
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

fn mk700(p: &std::path::Path) {
    fs::create_dir_all(p).unwrap();
    fs::set_permissions(p, Permissions::from_mode(0o700)).unwrap();
}

fn write_exec(p: &std::path::Path, body: impl AsRef<[u8]>) {
    fs::write(p, body).unwrap();
    fs::set_permissions(p, Permissions::from_mode(0o755)).unwrap();
}

#[cfg(feature = "test-hooks")]
fn wait_timing_ok(updates: &std::path::Path) {
    let t0 = rune_core::time::now();
    while rune_core::time::now().saturating_duration_since(t0) < Duration::from_secs(4) {
        if let Ok(txt) = fs::read_to_string(updates.join("apply-timing.json"))
            && let Ok(v) = rune_json::parse_owned(&txt)
        {
            assert_eq!(v["ok"].as_bool(), Some(true), "timing: {v:?}");
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("apply-timing.json not written");
}

#[cfg(feature = "test-hooks")]
#[allow(clippy::too_many_arguments)]
fn run_overlapped_swap(
    dest: &std::path::Path,
    staged: &std::path::Path,
    ready_dir: &std::path::Path,
    parent_id: (u64, u64),
    meta: receipt::StagedMeta,
    ver: &str,
    sha: &str,
    updates: &std::path::Path,
    bin_name: Option<&str>,
    cfg: &LinuxUpdateConfig,
) {
    let pb = probe_bin();
    let mut old_cmd = Command::new(&pb);
    old_cmd.args(["--grandchild-sleep", "5000"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut old_p = support::retry_on_text_busy(|| old_cmd.spawn()).unwrap();
    let timeouts = Timeouts {
        exit_wait_ms: 2000,
        main_timeout_ms: 2000,
        first_frame_ms: 2000,
        fallback_survival_ms: 200,
    };
    let res = with_fault_plan(
        FaultPlan {
            timeouts,
            ..FaultPlan::default()
        },
        || {
            spawn_supervisor_with_exe(
                &pb,
                old_p.id(),
                dest,
                staged,
                ready_dir,
                parent_id,
                meta,
                ver,
                sha,
                updates,
                true,
                false,
                bin_name,
                &[],
                cfg,
            )
        },
    );
    support::proc_inspect::kill_and_reap(&mut old_p);
    assert!(res.is_ok(), "overlapped swap failed: {res:?}");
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

    let spawn_v2 = |rdir: &std::path::Path| {
        let ((rr, rw), (wr, ww)) = (pipe_pair(), pipe_pair());
        let mut cmd = Command::new(&child_bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for k in [
            "RUNE_UPDATE_READY_FD",
            "RUNE_UPDATE_WAIT_FD",
            "RUNE_UPDATE_WARMED",
            "RUNE_UPDATE_STDERR_PIPE",
        ] {
            cmd.env_remove(k);
        }
        cmd.env("OPENCODE_UPDATE_READY_FD", "3")
            .env("OPENCODE_UPDATE_WAIT_FD", "4")
            .env("OPENCODE_UPDATE_WARMED", "1")
            .env("OPENCODE_UPDATE_STDERR_PIPE", "1")
            .env("RUNE_READY_DIR", rdir);
        // SAFETY: async-signal-safe dup2 in pre_exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::dup2(rw, 3) < 0 || libc::dup2(wr, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = support::retry_on_text_busy(|| cmd.spawn()).expect("spawn v2 child");
        // SAFETY: closing child's ends in parent.
        unsafe {
            libc::close(rw);
            libc::close(wr);
        }
        (child, rr, ww)
    };

    // Case 1: Full v1 ('M' -> 'G' -> 'R') happy path using ONLY OPENCODE_UPDATE_* env vars.
    let ready_dir_ok = sb.join("ready-ok");
    let (mut child, ready_r, wait_w) = spawn_v2(&ready_dir_ok);
    assert_eq!(read_byte_timeout(ready_r, 3000), Some(b'M'));
    assert!(child.try_wait().unwrap().is_none());
    // SAFETY: writing single 'G' byte to open wait_w pipe, then closing wait_w.
    unsafe {
        assert_eq!(libc::write(wait_w, b"G".as_ptr().cast(), 1), 1);
        libc::close(wait_w);
    }
    assert_eq!(read_byte_timeout(ready_r, 3000), Some(b'R'));
    // SAFETY: closing ready_r after receiving 'R'.
    unsafe { libc::close(ready_r) };
    let st = support::proc_inspect::wait_child_timeout(&mut child, Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert!(
        st.success()
            && ready_dir_ok
                .join(format!("app.opencode-rune.{}", child.id()))
                .is_file()
    );

    // Case 2: Wait-pipe EOF before 'G' -> v2 child exits via _exit(0) without writing receipt.
    let ready_dir_eof = sb.join("ready-eof");
    let (mut child2, ready_r2, wait_w2) = spawn_v2(&ready_dir_eof);
    assert_eq!(read_byte_timeout(ready_r2, 3000), Some(b'M'));
    // SAFETY: closing wait_w2 sends EOF to the parked child.
    unsafe { libc::close(wait_w2) };
    let st2 = support::proc_inspect::wait_child_timeout(&mut child2, Duration::from_secs(3))
        .unwrap()
        .unwrap();
    // SAFETY: closing ready_r2 cleans up the test read pipe.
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
    mk700(&updates);
    let dest = sb.join("OpenCode.AppImage");
    write_exec(&dest, "#!/bin/sh\nexit 0\n");
    let sha = "e".repeat(64);
    let ready_dir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    mk700(&ready_dir);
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
    write_exec(&staged, script);

    let meta = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();
    let parent_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();

    let u = UpdaterConfig::new("OpenCode (Rune)", "1.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("OPENCODE_UPDATE");
    let cfg = LinuxUpdateConfig::from_updater(&u);

    run_overlapped_swap(
        &dest, &staged, &ready_dir, parent_id, meta, "2.0.0", &sha, &updates, None, &cfg,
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
    mk700(&updates);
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
    let legacy_root = dest_parent.join(format!(".opencode-rune.updates-{uid}"));
    let sha = "f".repeat(64);
    let ready_name = format!("ready-{sha}-{}-1", std::process::id());
    let ready_dir = legacy_root.join(&ready_name);
    mk700(&legacy_root);
    mk700(&ready_dir);
    fs::write(ready_dir.join("update.AppImage"), b"frozen-v1-appimage").unwrap();
    let st = stat_staged_payload(&ready_dir, "update.AppImage").unwrap();

    let frozen_staged_json = rune_json::json!({
        "kind": "appimage", "version": "1.6.0", "sha256": sha.as_str(), "dir": ready_name.as_str(),
        "payload": "update.AppImage", "root": legacy_root.to_str().unwrap(),
        "dev": st.dev, "ino": st.ino, "size": st.size, "ctime_nsec": st.ctime_nsec,
        "needs_extract_and_run": false
    });
    fs::write(
        updates.join(receipt::STAGED_RECEIPT),
        rune_json::to_vec(&frozen_staged_json).unwrap(),
    )
    .unwrap();
    let parsed = read_staged_receipt(&updates).unwrap();
    assert_eq!(
        (parsed.kind, parsed.ready_dir(&updates)),
        (StagedKind::AppImage, Some(ready_dir))
    );

    let parent_id = dirfd::check_parent_dir(&dest_parent, uid).unwrap();
    let bad_u = sb.join("symlink-updates");
    std::os::unix::fs::symlink(&dest_parent, &bad_u).unwrap();
    assert_eq!(
        choose_stage_root(&bad_u, &dest_parent, parent_id, uid, &cfg).unwrap(),
        legacy_root
    );

    // 2. Frozen v1 `installed-appimage.json` fallback -> promoted into store, then superseded.
    let bin = dest_parent.join("OpenCode.AppImage");
    fs::write(&bin, b"running-appimage").unwrap();
    let meta = fs::symlink_metadata(&bin).unwrap();
    let leg = rune_json::json!({ "version": "1.5.0", "sha256": "1".repeat(64), "dev": meta.dev(), "ino": meta.ino() });
    fs::write(
        updates.join(LEGACY_INSTALLED_RECEIPT),
        rune_json::to_vec(&leg).unwrap(),
    )
    .unwrap();
    assert_eq!(read_installed_receipt(&updates).unwrap().version, "1.5.0");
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

    // 3. Frozen v1 `X-OpenCode-Managed=true` desktop entry recognized and upgraded in sandbox XDG.
    let prefix = dest_parent.join("opencode-app");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    let xdg = XdgPaths::from_root(&sb);
    let apps_dir = xdg.data_home.join("applications");
    fs::create_dir_all(&apps_dir).unwrap();
    let desktop = apps_dir.join("opencode-rune.desktop");
    let pdisp = prefix.display();
    fs::write(&desktop, format!("[Desktop Entry]\nType=Application\nName=OpenCode\nExec={pdisp}/bin/opencode-rune %U\nX-OpenCode-Managed=true\nX-OpenCode-Prefix={pdisp}\n")).unwrap();
    assert!(desktop_owned_by_prefix(&desktop, &prefix, &cfg, uid));
    let out = refresh_xdg_registration_in(
        &prefix,
        &[],
        &cfg,
        &xdg.data_home,
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(
        out.xdg_registered
            && fs::read_to_string(&desktop)
                .unwrap()
                .contains("X-Rune-Managed=true")
    );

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
            routes: Arc::default(),
            seen: Arc::default(),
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
        let found = self.routes.lock().unwrap().get(&req.url).cloned();
        let (status, bytes) = found.map_or((404, Vec::new()), |b| (200, b));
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

fn test_feed() -> Arc<AnomalyFeed> {
    Arc::new(AnomalyFeed::new(
        "https://release.example.test",
        "acme",
        "desktop",
        "dev",
    ))
}

fn make_u(ch: BuildChannel, ver: &str, updates: &std::path::Path) -> UpdaterConfig {
    let trust = TrustPolicy {
        signature_mode: SignatureMode::Disabled,
        ..TrustPolicy::default()
    };
    UpdaterConfig::new("Acme App", ver)
        .with_channels(ch, "dev")
        .with_updates_dir(updates)
        .with_trust(trust)
}

fn anomaly_manifest(ver: &str, seq: u64, targets: rune_json::Value) -> Vec<u8> {
    let j = rune_json::json!({
        "schema": 1, "app": "acme", "artifact": "desktop", "channel": "dev", "sequence": seq,
        "release": { "version": ver, "rollout_percent": 100, "targets": targets },
    });
    rune_json::to_vec(&j).unwrap()
}

/// Proves `linux-{x64,arm64}-zst`, `NoTarget => Err`, `BuildChannel::Local`, authoritative
/// `engine.config()`, aligned external/fallback URLs, and stale `installed_release` cleanup.
#[test]
fn linux_target_resolution_no_target_error_local_gate_and_external_url() {
    let sb = support::unique_sandbox("linux-targets");
    let (root, updates) = (sb.join("install"), sb.join("updates"));
    fs::create_dir_all(root.join("bin")).unwrap();
    let exe = root.join("bin/acme-app");
    write_exec(&exe, b"#!/bin/sh\nexit 0\n");
    write_receipt_min(&root);

    let local_u = make_u(BuildChannel::Local, "1.0.0", &updates);
    assert!(rune_update::linux::platform(&exe, &local_u).is_none());

    // `engine.config()` (`Local`/`1.0.0`) wins over mismatched `cfg.updater`.
    let mcfg = LinuxUpdateConfig::from_updater(&make_u(BuildChannel::Dev, "9.9.9", &updates))
        .with_package_name("acme-app");
    let tx = Arc::new(MapTransport::new());
    let feed = test_feed();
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
    let hooks = Arc::new(DefaultHooks);
    assert!(Linux::with_engine(&exe, mcfg.clone(), leng.clone(), hooks.clone()).is_none());
    let lbe = Linux::with_engine(
        &exe,
        mcfg.with_allow_local_channel(true),
        leng,
        hooks.clone(),
    )
    .unwrap();
    assert_eq!(lbe.version(), "1.0.0");
    assert!(store.load().unwrap().installed_release.is_none());

    let (zk, ak) = (
        format!("{}-zst", host_prefix()),
        format!("{}-appimage", host_prefix()),
    );
    let m_url = "https://release.example.test/acme/desktop/dev.json";
    let t_ok = rune_json::json!({
        zk.clone(): { "url": "https://cdn.example.test/a.tar.zst", "size": 1024, "sha256": "1".repeat(64) },
        ak.clone(): { "url": "https://cdn.example.test/a.AppImage", "size": 2048, "sha256": "2".repeat(64) },
    });
    tx.insert(m_url, anomaly_manifest("2.0.0", 2, t_ok));
    let dev_u = make_u(BuildChannel::Dev, "1.0.0", &updates);
    let dcfg = LinuxUpdateConfig::from_updater(&dev_u).with_package_name("acme-app");
    let eng = Arc::new(UpdateEngine::new(dev_u, feed, tx.clone(), store));
    let backend = Linux::with_engine(&exe, dcfg, eng, hooks).unwrap();
    assert_eq!(
        backend.check().unwrap(),
        Some(Target::Restart("2.0.0".into()))
    );
    let fb = format!("https://release.example.test/acme/desktop/dev/{ak}");
    assert_eq!(
        backend.fallback_download_url().as_deref(),
        Some(fb.as_str())
    );

    let t_mac = rune_json::json!({ "macos-arm64-zst": { "url": "https://cdn.example.test/m.tar.zst", "size": 1024, "sha256": "3".repeat(64) } });
    tx.insert(m_url, anomaly_manifest("2.1.0", 3, t_mac));
    let err = backend.check().unwrap_err();
    assert!(err.contains("no target") && err.contains(&zk), "got: {err}");
    fs::remove_dir_all(&sb).ok();
}

/// Proves `open_external_url_with` spy counts, dual-emitted `.desktop` markers, canonicalized
/// symlink/ancestor/descendant/XDG prefix refusal, and lazy `*_STAGE_WARM` re-derivation.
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
    for (mode, ok, want_os) in [
        (Ok(ExternalOpen::Handled), true, 0),
        (Err("hook refused"), false, 0),
        (Ok(ExternalOpen::UseSystemDefault), true, 1),
    ] {
        let h = Hooks(AtomicUsize::new(0), AtomicUsize::new(0), mode);
        let os = AtomicUsize::new(0);
        let r = detect::open_external_url_with("https://example.test/a.AppImage", &h, |_| {
            os.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
        let got = (
            r.is_ok(),
            h.0.load(Ordering::Relaxed),
            h.1.load(Ordering::Relaxed),
            os.load(Ordering::Relaxed),
        );
        assert_eq!(got, (ok, 1, 1, want_os));
    }

    let sb = support::unique_sandbox("linux-xdg-forbidden");
    let xdg = XdgPaths {
        home: sb.clone(),
        data_home: sb.join("xdg-data"),
        local_bin: sb.join(".local/bin"),
    };
    let (wrap, alias_xdg, alias_custom) = (sb.join("w"), sb.join("ax"), sb.join("ac1"));
    let custom = wrap.join("protected-data");
    fs::create_dir_all(&xdg.data_home).unwrap();
    fs::create_dir_all(&custom).unwrap();
    std::os::unix::fs::symlink(&xdg.data_home, &alias_xdg).unwrap();
    std::os::unix::fs::symlink(&custom, &alias_custom).unwrap();

    let mut u = UpdaterConfig::new("Acme App", "2.0.0")
        .with_channels(BuildChannel::Dev, "dev")
        .with_legacy_env_prefix("ACME_UPDATE");
    u.excluded_sibling_binaries = vec!["acme-cli".into()];
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("acme-app")
        .with_wm_class("acme-app")
        .with_legacy_desktop_marker("X-Legacy-Managed=true")
        .with_legacy_desktop_prefix_key("X-Legacy-Prefix")
        .with_prewarm_data_files(vec!["state.db".into()])
        .with_forbidden_data_dirs(vec![
            custom.to_string_lossy().into_owned(),
            "rel-data".into(),
        ]);

    assert!(cfg.legacy_stage_warm_env.is_none());
    assert_eq!(
        cfg.effective_legacy_stage_warm_env().as_deref(),
        Some("ACME_STAGE_WARM")
    );
    let mut merged = cfg.clone();
    merged.merge_supervisor_env_with("", |k| {
        (k == "RUNE_UPDATE_LEGACY_PREFIX").then(|| "BETA_UPDATE".into())
    });
    assert_eq!(
        merged.effective_legacy_stage_warm_env().as_deref(),
        Some("BETA_STAGE_WARM")
    );
    assert_eq!(merged.package_name, "acme-app");
    assert_eq!(merged.prewarm_data_files, vec!["state.db"]);
    assert_eq!(merged.updater.excluded_sibling_binaries, vec!["acme-cli"]);

    let prefix = sb.join(".local/lib/acme-app");
    let body = desktop_entry_content(&prefix, &cfg).unwrap();
    let pstr = prefix.display().to_string();
    for line in [
        "X-Rune-Managed=true".into(),
        format!("X-Rune-Prefix={pstr}"),
        "X-Legacy-Managed=true".into(),
        format!("X-Legacy-Prefix={pstr}"),
    ] {
        assert!(body.lines().any(|l| l.trim() == line), "missing {line}");
    }

    let valid_exe = std::env::current_exe().unwrap();
    assert_eq!(
        install_linux_in(&cfg, None, Some(&valid_exe), false, Some(&xdg)).unwrap(),
        prefix
    );
    uninstall_linux_in(&cfg, None, Some(&xdg)).unwrap();

    fs::create_dir_all(custom.join("bin")).unwrap();
    write_receipt_min(&custom);
    // Symlink-before-`..`: `asub -> custom/sub`, then `asub/..`, `asub/../new_leaf`, and
    // symlink-target `aup -> asub/..` (no `..` in prefix itself).
    let (csub, asub, aup) = (custom.join("sub"), sb.join("asub"), sb.join("aup"));
    fs::create_dir_all(&csub).unwrap();
    std::os::unix::fs::symlink(&csub, &asub).unwrap();
    std::os::unix::fs::symlink(asub.join(".."), &aup).unwrap();
    for bad in [
        xdg.data_home.join("app"),
        alias_xdg.join("app"),
        custom.join("nested"),
        alias_custom.join("nested"),
        wrap.clone(),
        sb.join(".local"),
        xdg.home.join(".config/app"),
        xdg.home.join(".local/state/app"),
        xdg.home.join(".cache/app"),
        xdg.home.join("rel-data"),
        asub.join(".."),
        asub.join("../new_leaf"),
        aup.join("new_leaf"),
    ] {
        let e1 =
            install_linux_in(&cfg, Some(&bad), Some(&valid_exe), false, Some(&xdg)).unwrap_err();
        let e2 = uninstall_linux_in(&cfg, Some(&bad), Some(&xdg)).unwrap_err();
        let want = "refusing unsafe or reserved install prefix";
        assert!(e1.contains(want) && e2.contains(want), "{e1} | {e2}");
    }
    let no_create = [
        xdg.data_home.join("app"),
        custom.join("nested"),
        custom.join("new_leaf"),
    ];
    assert!(no_create.iter().all(|p| !p.exists()));
    let (ed, ec, links) = (sb.join("ed"), sb.join("ec"), sb.join("links"));
    let ac = links.join("ac");
    fs::create_dir_all(ec.join("sub")).unwrap();
    fs::create_dir_all(&links).unwrap();
    std::os::unix::fs::symlink(ec.join("sub"), &ac).unwrap();
    let get_env = |k: &str| match k {
        "XDG_DATA_HOME" => Some(ed.clone().into_os_string()),
        "XDG_CONFIG_HOME" => Some(ac.join("..").into_os_string()),
        _ => None,
    };
    let is_forb =
        |p: &std::path::Path| install_cli::is_forbidden_prefix_with_env(p, &cfg, None, get_env);
    assert!(is_forb(&ed.join("app")) && is_forb(&ec.join("x")) && !is_forb(&sb.join("clean_ok")));
    fs::remove_dir_all(&sb).ok();
}

/// Proves symlink-replaced `dest_parent` fails inside `VerifiedDir::open_pinned` before any lock
/// file is created, and post-`'G'` rollback writes `apply-error.json` before relaunching `v1`.
#[test]
fn linux_toctou_pin_refusal_before_lock_and_error_receipt_before_relaunch() {
    let sb = support::unique_sandbox("linux-toctou-lock");
    let uid = dirfd::effective_uid();
    let (updates, dest_p, attacker) = (sb.join("updates"), sb.join("dest-p"), sb.join("attacker"));
    for d in [&updates, &dest_p, &attacker] {
        mk700(d);
    }
    let orig_id = dirfd::check_parent_dir(&dest_p, uid).unwrap();
    let sha = "c".repeat(64);
    let rdir = updates.join(format!("ready-{sha}-{}-1", std::process::id()));
    mk700(&rdir);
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
    let cfg = LinuxUpdateConfig::from_updater(&UpdaterConfig::new("Acme App", "1.0.0"));
    let argv = build_linux_apply_argv(&args);
    assert_ne!(supervisor::run_with_argv(&argv, None, Some(&cfg)), 0);
    assert!(fs::read_dir(&attacker).unwrap().next().is_none() && rdir.exists());

    #[cfg(feature = "test-hooks")]
    {
        let (rb_dir, rb_u) = (sb.join("rb-order"), sb.join("rb-order/updates"));
        mk700(&rb_u);
        let (seen, dest) = (
            rb_dir.join("seen-on-relaunch.json"),
            rb_dir.join("App.AppImage"),
        );
        let err_p = rb_u.join(receipt::APPLY_ERROR_RECEIPT);
        let (ed, sd) = (err_p.display(), seen.display());
        write_exec(
            &dest,
            format!("#!/bin/sh\ncp '{ed}' '{sd}' 2>/dev/null || printf MISSING > '{sd}'\n"),
        );
        let rsha = "d".repeat(64);
        let rready = rb_u.join(format!("ready-{rsha}-{}-1", std::process::id()));
        mk700(&rready);
        let v2_st = rready.join("update.AppImage");
        write_exec(
            &v2_st,
            "#!/bin/sh\nprintf M >&\"$RUNE_UPDATE_READY_FD\"\ndd bs=1 count=1 <&\"$RUNE_UPDATE_WAIT_FD\" >/dev/null 2>&1\nexit 1\n",
        );
        let rmeta = stat_staged_payload(&rready, "update.AppImage").unwrap();
        let pid_id = dirfd::check_parent_dir(&rb_dir, uid).unwrap();
        run_overlapped_swap(
            &dest, &v2_st, &rready, pid_id, rmeta, "2.0.0", &rsha, &rb_u, None, &cfg,
        );
        let t0 = rune_core::time::now();
        while !seen.is_file()
            && rune_core::time::now().saturating_duration_since(t0) < Duration::from_secs(4)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let txt = fs::read_to_string(&seen).expect("restored v1 wrote seen-on-relaunch.json");
        assert!(
            txt.contains("\"version\":\"2.0.0\""),
            "missing apply-error.json: {txt}"
        );
    }
    fs::remove_dir_all(&sb).ok();
}

/// Proves `.tar.zst` relative symlink streaming, delta `Downloading { delta: true }` -> `Patching`
/// -> `Verifying` with timeout + `User-Agent`, and overlapped `'M'`/`'G'`/`'R'` live swap.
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

    let pack = |src: &std::path::Path, name: &str| {
        let z = sb.join(name);
        let popts = PackOptions {
            zstd_level: 1,
            symlinks: true,
            portable_names: false,
            ..PackOptions::default()
        };
        pack_dir(src, &z, &popts).unwrap();
        (
            fs::read(&z).unwrap(),
            delta::sha256_regular_file(&z).unwrap().1,
        )
    };
    let ((v2_b, v2_sha), (v3_b, v3_sha)) =
        (pack(&v2_src, "v2.tar.zst"), pack(&v3_src, "v3.tar.zst"));
    let patch_p = sb.join("v1-v3.rnpatch");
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

    let mut u = make_u(BuildChannel::Dev, "1.0.0", &updates);
    u.prewarm = false;
    let cfg = LinuxUpdateConfig::from_updater(&u)
        .with_package_name("acme-app")
        .with_version_banner_prefix("acme-app");
    let eng = Arc::new(UpdateEngine::new(
        u,
        test_feed(),
        tx.clone(),
        Arc::new(MemoryUpdateStore::default()),
    ));
    let bin = live.join("bin/acme-app");
    let backend = Linux::with_engine(&bin, cfg.clone(), eng, Arc::new(DefaultHooks))
        .unwrap()
        .with_helper_exe(probe_bin());
    let stage_steps = || {
        let log = Arc::new(Mutex::new(Vec::new()));
        let l2 = log.clone();
        backend
            .stage(&move |step, _, _| l2.lock().unwrap().push(step))
            .unwrap();
        let steps = log.lock().unwrap().clone();
        drop(log);
        steps
    };

    let t2 = rune_json::json!({ zk.clone(): { "url": "https://cdn.example.test/v2.tar.zst", "size": v2_b.len(), "sha256": v2_sha.as_str() } });
    tx.insert(m_url, anomaly_manifest("2.0.0", 2, t2));
    assert!(backend.check().unwrap().is_some());
    let sf = stage_steps();
    assert!(
        sf.contains(&StageStep::Downloading { delta: false }) && sf.contains(&StageStep::Unpacking)
    );
    let r2 = read_staged_receipt(&updates).unwrap();
    let link2 = r2
        .ready_dir(&updates)
        .unwrap()
        .join(&r2.payload)
        .join("lib/libfoo.so.1");
    assert_eq!(
        fs::read_link(link2).unwrap(),
        PathBuf::from("libfoo.so.1.2.3")
    );

    let t3 = rune_json::json!({
        zk.as_str(): {
            "url": "https://cdn.example.test/v3.tar.zst", "size": v3_b.len(), "sha256": v3_sha.as_str(),
            "patches": [{ "format": "rnpatch-v1", "url": "https://cdn.example.test/v1-v3.rnpatch",
                "size": patch_b.len(), "sha256": diff.patch_sha256.as_str(), "from_sha256": "0".repeat(64),
                "to_sha256": v3_sha.as_str(), "from_version": "1.0.0" }]
        }
    });
    tx.insert(m_url, anomaly_manifest("3.0.0", 3, t3));
    assert!(backend.check().unwrap().is_some());
    let sd = stage_steps();
    let pos = |want| sd.iter().position(|s| *s == want).unwrap();
    assert!(
        pos(StageStep::Downloading { delta: true }) < pos(StageStep::Patching)
            && pos(StageStep::Patching) < pos(StageStep::Verifying)
    );
    let preq = tx
        .requests()
        .into_iter()
        .find(|r| r.url.ends_with("v1-v3.rnpatch"))
        .unwrap();
    let has_ua = preq
        .headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("user-agent") && !v.is_empty());
    assert!(preq.timeout.is_some() && has_ua);

    let r3 = read_staged_receipt(&updates).unwrap();
    let r3_dir = r3.ready_dir(&updates).unwrap();
    let pid_id = dirfd::check_parent_dir(&sb, dirfd::effective_uid()).unwrap();
    let staged_p = r3_dir.join(&r3.payload);
    run_overlapped_swap(
        &live,
        &staged_p,
        &r3_dir,
        pid_id,
        r3.meta(),
        "3.0.0",
        &r3.sha256,
        &updates,
        Some("acme-app"),
        &cfg,
    );
    wait_timing_ok(&updates);
    assert_eq!(
        fs::read_link(live.join("lib/libfoo.so.1")).unwrap(),
        PathBuf::from("libfoo.so.1.2.4")
    );
    let out = support::retry_on_text_busy(|| Command::new(live.join("bin/acme-app")).arg("--version").output()).unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "acme-app 3.0.0 (dev)"
    );
    fs::remove_dir_all(&sb).ok();
}
