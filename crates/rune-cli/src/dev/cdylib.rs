//! Cross-platform opt-in native `cdylib` hot-reload loop for `rune dev`.
//!
//! Activated explicitly via `rune dev --cdylib`, `rune dev --mode cdylib`, or
//! `[package.metadata.rune] hot = "cdylib"` in `Cargo.toml`. Compiles the app crate's `cdylib`
//! library target directly from the workspace with fast incremental flags (`--profile dev`,
//! `debug = 0`, `codegen-units = 16`) — no private mirror copy, no full-crate `syn` re-parsing,
//! and no `dx` (`dioxus-cli`) prerequisite on Windows, macOS, or Linux.
//!
//! Each rebuild is shadow-copied into a staging directory as monotonically numbered
//! `gen-<N>.{dll,dylib,so}` (keeping the latest 2 generations on disk) so Windows never
//! encounters DLL/PDB file locks during rebuilds, and a lightweight loopback notification wakes
//! connected host processes without holding the client-list mutex during socket I/O.

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use toml_edit::{DocumentMut, Item};

use crate::CliError;
use crate::args::error_fmt;
use crate::config::ResolvedDevConfig;
use crate::dev::fingerprint::is_manifest_change;
use crate::dev::mirror::{atomic_write, default_target_dir_for, discover_layout};
use crate::dev::proc::ChildGuard;
use crate::dev::state::DevStateHandoff;
use crate::watch::{
    FileCache, FileWatcher, IDLE_LIVENESS_INTERVAL, SETTLE_WINDOW, WatchWait, diff_snapshots,
    scan_sources,
};

/// Environment variable naming the staging directory where shadow-copied `cdylib` generations
/// (`gen-<N>.{dll,dylib,so}` and `current.json`) are published.
pub const CDYLIB_DIR_ENV: &str = "RUNE_HOT_CDYLIB_DIR";

/// Environment variable naming the loopback `127.0.0.1:<port>` notification listener that pushes
/// `RELOAD <generation> <path>\n` lines to connected host processes.
pub const CDYLIB_CONTROL_ENV: &str = "RUNE_HOT_CDYLIB_CONTROL";

/// Number of most recent shadow-copied generations retained in the staging directory.
pub const KEEP_GENERATIONS: usize = 2;

const FAST_DEV_CONFIG_FLAGS: &[&str] = &[
    "profile.dev.debug=0",
    "profile.dev.codegen-units=16",
    "profile.dev.incremental=true",
];

struct ChangedPreview<'a>(&'a [String]);

impl fmt::Display for ChangedPreview<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shown = self.0.len().min(3);
        for (i, item) in self.0[..shown].iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            f.write_str(item)?;
        }
        if self.0.len() > 3 {
            write!(f, " (+{} more)", self.0.len() - 3)?;
        }
        Ok(())
    }
}

/// Returns the `(prefix, extension)` pair for a platform's `cdylib` artifacts.
pub const fn dylib_prefix_and_ext(is_windows: bool, is_macos: bool) -> (&'static str, &'static str) {
    if is_windows {
        ("", "dll")
    } else if is_macos {
        ("lib", "dylib")
    } else {
        ("lib", "so")
    }
}

/// Returns `(prefix, extension)` for the current host OS.
pub const fn host_dylib_prefix_and_ext() -> (&'static str, &'static str) {
    dylib_prefix_and_ext(cfg!(windows), cfg!(target_os = "macos"))
}

/// Formats a shadow-copied library filename (`gen-<N>.{dll,dylib,so}`).
pub fn shadow_filename(generation: u64, ext: &str) -> String {
    format!("gen-{generation}.{ext}")
}

/// Parses the generation number from a shadow-copied filename (`gen-<N>.{dll,dylib,so}`).
pub fn parse_shadow_generation(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("gen-")?;
    let (digits, ext) = rest.split_once('.')?;
    if !matches!(ext, "dll" | "dylib" | "so") || digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

/// Scans `staging_dir` for any existing `gen-<N>.{dll,dylib,so}` files and returns
/// `max_existing + 1` (or `1` when none exist), preventing reused staging directories from
/// colliding with or pruning freshly staged libraries.
pub fn next_generation_in_dir(staging_dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return 1;
    };
    let mut max_existing = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(generation) = parse_shadow_generation(name)
        {
            max_existing = max_existing.max(generation);
        }
    }
    max_existing.saturating_add(1)
}

/// Returns the path where Cargo writes a `cdylib` build output for `lib_name`.
pub fn built_cdylib_path(
    target_dir: &Path,
    profile_dir: &str,
    lib_name: &str,
    is_windows: bool,
    is_macos: bool,
) -> PathBuf {
    let (prefix, ext) = dylib_prefix_and_ext(is_windows, is_macos);
    let normalized = lib_name.replace('-', "_");
    target_dir
        .join(profile_dir)
        .join(format!("{prefix}{normalized}.{ext}"))
}

/// Inspects a `Cargo.toml` string and returns the normalized library name if `[lib]` declares
/// `"cdylib"` in `crate-type`.
pub fn detect_cdylib_in_manifest_str(toml_text: &str) -> Option<String> {
    let doc = toml_text.parse::<DocumentMut>().ok()?;
    let lib = doc.get("lib").and_then(Item::as_table_like)?;
    let crate_types = lib
        .get("crate-type")
        .or_else(|| lib.get("crate_type"))
        .and_then(Item::as_array)?;
    let has_cdylib = crate_types
        .iter()
        .any(|val| val.as_str() == Some("cdylib"));
    if !has_cdylib {
        return None;
    }
    let raw_name = lib
        .get("name")
        .and_then(Item::as_str)
        .or_else(|| {
            doc.get("package")
                .and_then(Item::as_table_like)
                .and_then(|pkg| pkg.get("name"))
                .and_then(Item::as_str)
        })?;
    let normalized = raw_name.replace('-', "_");
    (!normalized.is_empty()).then_some(normalized)
}

/// Returns `true` when a `Cargo.toml` string explicitly opts into `cdylib` hot reload via
/// `[package.metadata.rune] hot = "cdylib"`.
pub fn has_cdylib_opt_in_in_manifest_str(toml_text: &str) -> bool {
    let Ok(doc) = toml_text.parse::<DocumentMut>() else {
        return false;
    };
    doc.get("package")
        .and_then(Item::as_table_like)
        .and_then(|pkg| pkg.get("metadata"))
        .and_then(Item::as_table_like)
        .and_then(|meta| meta.get("rune"))
        .and_then(Item::as_table_like)
        .and_then(|rune| rune.get("hot"))
        .and_then(Item::as_str)
        == Some("cdylib")
}

fn read_package_manifest_text(manifest_path: &Path, package: &str) -> Option<String> {
    let text = fs::read_to_string(manifest_path).ok()?;
    let doc = text.parse::<DocumentMut>().ok()?;
    let pkg_name = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("name"))
        .and_then(Item::as_str);
    if pkg_name == Some(package) {
        return Some(text);
    }

    // If `-p <package>` targets a sibling workspace member, look up that member's manifest.
    let crate_dir = manifest_path.parent()?;
    let ws_root = crate::config::find_workspace_root(crate_dir).ok()?;
    let ws_text = fs::read_to_string(ws_root.join("Cargo.toml")).ok()?;
    let ws_doc = ws_text.parse::<DocumentMut>().ok()?;
    let members = ws_doc
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|w| w.get("members"))
        .and_then(Item::as_array)?;
    for member in members.iter().filter_map(|v| v.as_str()) {
        if member.contains('*') {
            continue;
        }
        let candidate = ws_root.join(member).join("Cargo.toml");
        if let Ok(member_text) = fs::read_to_string(&candidate)
            && let Ok(member_doc) = member_text.parse::<DocumentMut>()
            && member_doc
                .get("package")
                .and_then(Item::as_table_like)
                .and_then(|p| p.get("name"))
                .and_then(Item::as_str)
                == Some(package)
        {
            return Some(member_text);
        }
    }
    None
}

/// Detects whether `package` (starting from `manifest_path`) exposes a `cdylib` library target.
pub fn detect_cdylib_target(manifest_path: &Path, package: &str) -> Option<String> {
    let text = read_package_manifest_text(manifest_path, package)?;
    detect_cdylib_in_manifest_str(&text)
}

/// Returns `true` when `package` explicitly opts into `cdylib` hot reload in `Cargo.toml` via
/// `[package.metadata.rune] hot = "cdylib"`.
pub fn has_cdylib_opt_in(manifest_path: &Path, package: &str) -> bool {
    read_package_manifest_text(manifest_path, package)
        .is_some_and(|text| has_cdylib_opt_in_in_manifest_str(&text))
}

/// Removes stale `gen-<N>.{dll,dylib,so}` shadow copies in `staging_dir`, keeping the newest
/// `keep_latest` generations. Locked or already-deleted files are skipped safely.
pub fn cleanup_stale_generations(staging_dir: &Path, keep_latest: usize) -> usize {
    let Ok(entries) = fs::read_dir(staging_dir) else {
        return 0;
    };
    let mut gens: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && let Some(generation) = parse_shadow_generation(name)
        {
            gens.push((generation, path));
        }
    }
    if gens.len() <= keep_latest {
        return 0;
    }
    gens.sort_by_key(|(generation, _)| *generation);
    let remove_count = gens.len() - keep_latest;
    let mut removed = 0usize;
    for (_, path) in gens.into_iter().take(remove_count) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Shadow-copies `built_lib` into `staging_dir/gen-<generation>.<ext>` via a temporary file
/// rename, updates `staging_dir/current.json` atomically, and prunes stale generations keeping
/// the last [`KEEP_GENERATIONS`].
pub fn stage_shadow_copy(
    built_lib: &Path,
    staging_dir: &Path,
    generation: u64,
    ext: &str,
) -> Result<PathBuf, CliError> {
    fs::create_dir_all(staging_dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to create cdylib staging dir {}: {err}",
            staging_dir.display()
        ))
    })?;
    let dest = staging_dir.join(shadow_filename(generation, ext));
    let temp = staging_dir.join(format!(".gen-{generation}.tmp"));
    fs::copy(built_lib, &temp).map_err(|err| {
        error_fmt(format_args!(
            "failed to shadow-copy {} to {}: {err}",
            built_lib.display(),
            temp.display()
        ))
    })?;
    if let Err(err) = fs::rename(&temp, &dest) {
        fs::remove_file(&dest).ok();
        fs::rename(&temp, &dest).map_err(|err2| {
            fs::remove_file(&temp).ok();
            error_fmt(format_args!(
                "failed to finalize shadow copy {} ({err}; retry: {err2})",
                dest.display()
            ))
        })?;
    }
    let manifest = serde_json::json!({
        "generation": generation,
        "path": dest.to_string_lossy(),
    });
    let manifest_bytes = serde_json::to_vec(&manifest)
        .map_err(|err| error_fmt(format_args!("failed to serialize cdylib manifest: {err}")))?;
    atomic_write(&staging_dir.join("current.json"), &manifest_bytes)?;
    let _ = cleanup_stale_generations(staging_dir, KEEP_GENERATIONS);
    Ok(dest)
}

fn collected_features(cfg: &ResolvedDevConfig) -> Vec<&str> {
    let mut features: Vec<&str> = Vec::with_capacity(cfg.features.len() + 1);
    if cfg.meta.has_hot_feature {
        features.push("hot");
    }
    for f in &cfg.features {
        let s = f.as_str();
        if !features.contains(&s) {
            features.push(s);
        }
    }
    features
}

/// Builds fast incremental `cargo build --lib` arguments for rebuilding the `cdylib` target.
pub fn build_cdylib_cargo_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    let mut args = Vec::with_capacity(16);
    args.extend([
        "build".to_string(),
        "--manifest-path".to_string(),
        cfg.meta.manifest_path.to_string_lossy().into_owned(),
        "--package".to_string(),
        cfg.package.clone(),
        "--lib".to_string(),
        "--profile".to_string(),
        "dev".to_string(),
    ]);
    for flag in FAST_DEV_CONFIG_FLAGS {
        args.push("--config".to_string());
        args.push((*flag).to_string());
    }
    let features = collected_features(cfg);
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(","));
    }
    args
}

/// Builds `cargo run` arguments for launching the host process in `cdylib` hot-reload mode.
pub fn build_host_run_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    let mut args = Vec::with_capacity(18 + cfg.app_args.len());
    args.extend([
        "run".to_string(),
        "--manifest-path".to_string(),
        cfg.meta.manifest_path.to_string_lossy().into_owned(),
        "--package".to_string(),
        cfg.package.clone(),
        "--profile".to_string(),
        "dev".to_string(),
    ]);
    for flag in FAST_DEV_CONFIG_FLAGS {
        args.push("--config".to_string());
        args.push((*flag).to_string());
    }
    if let Some(bin) = &cfg.bin {
        args.push("--bin".to_string());
        args.push(bin.clone());
    }
    let features = collected_features(cfg);
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(","));
    }
    if !cfg.app_args.is_empty() {
        args.push("--".to_string());
        args.extend_from_slice(&cfg.app_args);
    }
    args
}

struct ControlInner {
    clients: Mutex<Vec<(u64, TcpStream)>>,
    next_id: AtomicU64,
    closed: AtomicBool,
}

/// Manages a per-session `cdylib` staging directory and loopback notification server.
pub struct CdylibControl {
    staging_dir: PathBuf,
    owned_dir: Option<PathBuf>,
    control_addr: SocketAddr,
    inner: Arc<ControlInner>,
}

impl CdylibControl {
    /// Creates a new staging session, honoring an existing `RUNE_HOT_CDYLIB_DIR` when set.
    pub fn from_env() -> io::Result<Self> {
        let preset = std::env::var_os(CDYLIB_DIR_ENV)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Self::new(preset)
    }

    /// Creates a staging session backed by `preset` (if `Some`) or a fresh owned temp directory.
    pub fn new(preset: Option<PathBuf>) -> io::Result<Self> {
        let (staging_dir, owned_dir) = match preset {
            Some(dir) => {
                fs::create_dir_all(&dir)?;
                (dir, None)
            }
            None => {
                let dir = create_staging_dir()?;
                (dir.clone(), Some(dir))
            }
        };

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let control_addr = listener.local_addr()?;
        let inner = Arc::new(ControlInner {
            clients: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });
        let accept_inner = Arc::clone(&inner);
        thread::Builder::new()
            .name("rune-cli-cdylib-control".into())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if accept_inner.closed.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        break;
                    };
                    stream.set_nodelay(true).ok();
                    let id = accept_inner.next_id.fetch_add(1, Ordering::Relaxed);
                    let rejected = {
                        let Ok(mut guard) = accept_inner.clients.lock() else {
                            continue;
                        };
                        if accept_inner.closed.load(Ordering::Acquire) {
                            Some(stream)
                        } else {
                            guard.push((id, stream));
                            None
                        }
                    };
                    if rejected.is_some() {
                        break;
                    }
                }
            })
            .ok();

        Ok(Self {
            staging_dir,
            owned_dir,
            control_addr,
            inner,
        })
    }

    pub fn staging_dir(&self) -> &Path {
        &self.staging_dir
    }

    pub fn control_addr(&self) -> SocketAddr {
        self.control_addr
    }

    /// Exports `RUNE_HOT_CDYLIB_DIR`, `RUNE_HOT_CDYLIB_CONTROL`, `RUNE_DEV_GUARDED=1`, and
    /// `RUNE_HOT=1` onto `cmd`.
    pub fn apply_env(&self, cmd: &mut Command) {
        cmd.env(CDYLIB_DIR_ENV, &self.staging_dir)
            .env(CDYLIB_CONTROL_ENV, self.control_addr.to_string())
            .env("RUNE_DEV_GUARDED", "1")
            .env("RUNE_HOT", "1");
    }

    /// Snapshots connected client sockets out of the mutex before performing blocking TCP writes,
    /// pushes `RELOAD <generation> <path>\n` to each client, and prunes disconnected clients.
    pub fn notify_reload(&self, generation: u64, staged_path: &Path) -> usize {
        let payload = format!("RELOAD {generation} {}\n", staged_path.display());
        let snapshot: Vec<(u64, Option<TcpStream>)> = {
            let Ok(guard) = self.inner.clients.lock() else {
                return 0;
            };
            guard
                .iter()
                .map(|(id, stream)| (*id, stream.try_clone().ok()))
                .collect()
        };

        let mut notified = 0usize;
        let mut dead_ids: Vec<u64> = Vec::new();
        for (id, maybe_stream) in snapshot {
            let Some(mut stream) = maybe_stream else {
                dead_ids.push(id);
                continue;
            };
            stream
                .set_write_timeout(Some(Duration::from_millis(250)))
                .ok();
            let ok = stream.write_all(payload.as_bytes()).is_ok() && stream.flush().is_ok();
            if ok {
                notified += 1;
            } else {
                dead_ids.push(id);
            }
        }

        if !dead_ids.is_empty()
            && let Ok(mut guard) = self.inner.clients.lock()
        {
            guard.retain(|(id, _)| !dead_ids.contains(id));
        }
        notified
    }
}

impl Drop for CdylibControl {
    fn drop(&mut self) {
        self.inner.closed.store(true, Ordering::Release);
        if let Ok(mut guard) = self.inner.clients.lock() {
            guard.clear();
        }
        TcpStream::connect_timeout(&self.control_addr, Duration::from_millis(50)).ok();
        if let Some(dir) = self.owned_dir.take() {
            fs::remove_dir_all(dir).ok();
        }
    }
}

fn create_staging_dir() -> io::Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let base = std::env::temp_dir();
    for _ in 0..32 {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("rune-hot-cdylib-{}-{seq}", std::process::id()));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create unique rune-hot-cdylib directory",
    ))
}

fn rebuild_and_stage(
    cfg: &ResolvedDevConfig,
    target_dir: &Path,
    lib_name: &str,
    control: &CdylibControl,
    generation: u64,
) -> Result<PathBuf, CliError> {
    let cargo = crate::cargo_program();
    let cargo_args = build_cdylib_cargo_args(cfg);
    let mut build_cmd = Command::new(&cargo);
    build_cmd
        .args(&cargo_args)
        .current_dir(&cfg.meta.crate_dir)
        .env("CARGO_INCREMENTAL", "1")
        .env("CARGO_BUILD_JOBS", cfg.jobs.to_string())
        .env("CARGO_TARGET_DIR", target_dir);
    let status = build_cmd
        .status()
        .map_err(|err| error_fmt(format_args!("failed to invoke cargo build --lib: {err}")))?;
    if !status.success() {
        let code = status.code().unwrap_or(1);
        return Err(CliError::with_code(
            format!("cdylib rebuild failed (status {code})"),
            code,
        ));
    }

    let (_, ext) = host_dylib_prefix_and_ext();
    let built = built_cdylib_path(
        target_dir,
        "debug",
        lib_name,
        cfg!(windows),
        cfg!(target_os = "macos"),
    );
    stage_shadow_copy(&built, control.staging_dir(), generation, ext)
}

/// Runs native `cdylib` hot reload with a fixed config.
pub fn run_cdylib(cfg: &ResolvedDevConfig, lib_name: &str) -> Result<(), CliError> {
    let initial = cfg.clone();
    run_cdylib_with_reloader(initial, lib_name, || Ok(cfg.clone()))
}

/// Runs opt-in native `cdylib` hot reload across Windows, macOS, and Linux without `dx`,
/// reloading config when manifests change.
pub fn run_cdylib_with_reloader<F>(
    mut cfg: ResolvedDevConfig,
    lib_name: &str,
    mut reload_cfg: F,
) -> Result<(), CliError>
where
    F: FnMut() -> Result<ResolvedDevConfig, CliError>,
{
    println!(
        "rune dev: native cdylib hot reload for `{}` (lib `{lib_name}`, zero dx dependency)",
        cfg.package
    );

    let control = CdylibControl::from_env().map_err(|err| {
        error_fmt(format_args!(
            "failed to initialize cdylib staging session: {err}"
        ))
    })?;
    let handoff = DevStateHandoff::from_env().ok();
    let mut cache = FileCache::default();
    let mut next_generation = next_generation_in_dir(control.staging_dir());
    let mut first_run = true;

    loop {
        if !first_run {
            match reload_cfg() {
                Ok(updated) => cfg = updated,
                Err(err) => {
                    eprintln!(
                        "rune dev: keeping previous config after reload error: {}",
                        err.message
                    );
                }
            }
        }
        first_run = false;

        let target_dir = cfg
            .target_dir
            .clone()
            .unwrap_or_else(|| default_target_dir_for(&cfg.meta.manifest_path));
        let layout = discover_layout(&cfg.meta.manifest_path)?;
        // Register the OS file watcher BEFORE capturing the baseline snapshot so edits made
        // during initial scanning, building, or host startup are never lost.
        let (rec_roots, top_roots) = layout.watch_roots();
        let watcher = FileWatcher::from_roots(&rec_roots, &top_roots);

        let sources = layout.source_entries();
        let mut baseline = scan_sources(&mut cache, &sources)
            .map_err(|err| error_fmt(format_args!("failed to scan project files: {err}")))?;

        let generation = next_generation;
        next_generation = next_generation.saturating_add(1);
        if let Err(err) = rebuild_and_stage(&cfg, &target_dir, lib_name, &control, generation) {
            eprintln!("rune dev: initial cdylib build failed: {}", err.message);
        }

        let cargo = crate::cargo_program();
        let run_args = build_host_run_args(&cfg);
        let mut cmd = Command::new(&cargo);
        cmd.args(&run_args)
            .current_dir(&cfg.meta.crate_dir)
            .env("CARGO_INCREMENTAL", "1")
            .env("CARGO_BUILD_JOBS", cfg.jobs.to_string())
            .env("CARGO_TARGET_DIR", &target_dir);
        control.apply_env(&mut cmd);
        if let Some(h) = &handoff {
            h.apply_env(&mut cmd);
        }

        let mut child = ChildGuard::spawn(&mut cmd)
            .map_err(|err| error_fmt(format_args!("failed to invoke cargo run: {err}")))?;

        let mut waiting_after_error = false;
        let mut retry_scan = false;

        loop {
            if !waiting_after_error
                && let Some(status) = child
                    .try_wait()
                    .map_err(|err| error_fmt(format_args!("failed waiting on host app: {err}")))?
            {
                if status.success() {
                    return Ok(());
                }
                eprintln!(
                    "rune dev: host exited with status {}; waiting for file changes (Ctrl+C to quit)...",
                    status.code().unwrap_or(1)
                );
                waiting_after_error = true;
            }

            if retry_scan {
                thread::sleep(SETTLE_WINDOW);
                retry_scan = false;
            } else if watcher.wait_for_change(IDLE_LIVENESS_INTERVAL) == WatchWait::Timeout {
                continue;
            }

            let current_sources = layout.source_entries();
            let Ok(current) = scan_sources(&mut cache, &current_sources) else {
                retry_scan = true;
                continue;
            };
            let diff = diff_snapshots(&baseline, &current);
            if diff.is_empty() {
                continue;
            }

            let changed = diff.all_changed();
            if waiting_after_error || is_manifest_change(&changed) {
                println!(
                    "rune dev: manifest/process restart needed ({}); relaunching...",
                    ChangedPreview(&changed)
                );
                if let Some(h) = &handoff {
                    h.request_save();
                }
                child.stop();
                break;
            }

            baseline = current;
            let generation = next_generation;
            next_generation = next_generation.saturating_add(1);
            println!(
                "rune dev: changed {}; rebuilding cdylib gen-{generation}...",
                ChangedPreview(&changed)
            );
            match rebuild_and_stage(&cfg, &target_dir, lib_name, &control, generation) {
                Ok(staged) => {
                    let clients = control.notify_reload(generation, &staged);
                    println!(
                        "rune dev: staged {} (notified {clients} host{})",
                        staged
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("cdylib"),
                        if clients == 1 { "" } else { "s" }
                    );
                }
                Err(err) => {
                    eprintln!(
                        "rune dev: {}; keeping running app alive until next save",
                        err.message
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "cdylib_tests.rs"]
mod tests;