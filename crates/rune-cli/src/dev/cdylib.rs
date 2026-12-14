//! Cross-platform opt-in native `cdylib` hot-reload loop for `rune dev`.
//!
//! Activated explicitly via `rune dev --cdylib`, `rune dev --mode cdylib`, or
//! `[package.metadata.rune] hot = "cdylib"` in `Cargo.toml`. Compiles the app crate's `cdylib`
//! library target directly from the workspace with fast incremental flags (`cargo rustc --lib
//! --crate-type cdylib --profile dev`, `debug = 0`, `strip = "none"`, leaf `opt-level = 0`,
//! `codegen-units = 64`, and auto-detected fast linkers) — no private mirror copy, no full-crate
//! `syn` re-parsing, and no `dx` (`dioxus-cli`) prerequisite on Windows, macOS, or Linux.
//!
//! Each rebuild is shadow-copied into a staging directory as monotonically numbered
//! `gen-<N>.{dll,dylib,so}` (keeping the latest 2 generations on disk) so Windows never
//! encounters DLL/PDB file locks during rebuilds, and a lightweight loopback notification wakes
//! connected host processes immediately after the atomic rename before metadata cleanup.

mod linker;
mod staging;

use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use toml_edit::{DocumentMut, Item};

use crate::CliError;
use crate::args::error_fmt;
use crate::config::ResolvedDevConfig;
use crate::dev::fingerprint::is_manifest_change;
use crate::dev::mirror::{ProjectLayout, default_target_dir_for, discover_layout};
use crate::dev::proc::ChildGuard;
use crate::dev::state::DevStateHandoff;
use crate::watch::{
    ArcSnapshot, FileCache, FileWatcher, IDLE_LIVENESS_INTERVAL, SETTLE_WINDOW, SnapshotDiff,
    WatchEvent, diff_arc_snapshots, scan_incremental_paths, scan_sources_arc,
};

pub use linker::{
    DetectedFastLinker, FastLinkerProbe, TargetPlatform, detect_fast_linker,
    fast_linker_rustc_args, has_explicit_linker_in_cargo_config, has_explicit_linker_in_env,
    host_target_platform, host_target_triple, select_linux_linker_flag, sysroot_rust_lld_dir,
};
pub use staging::{
    CDYLIB_CONTROL_ENV, CDYLIB_DIR_ENV, CdylibControl, DYLIB_RUSTC_TAG_ENV, KEEP_GENERATIONS,
    SHARED_DYLIB_CARGO_CONFIG, SHARED_DYLIB_ENV, apply_shared_dylib_runtime_env,
    cleanup_stale_generations, copy_and_rename_shadow, finalize_staged_metadata,
    next_generation_in_dir, parse_restart_required_line, parse_shadow_generation,
    parse_shared_dylib_env, shadow_filename, shared_dylib_loader_env_var, shared_dylib_rustc_args,
    shared_dylib_search_dirs, stage_shadow_copy, stage_shadow_copy_and_notify,
};

const FAST_DEV_CONFIG_FLAGS: &[&str] = &[
    "profile.dev.debug=0",
    "profile.dev.strip=\"none\"",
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
pub const fn dylib_prefix_and_ext(
    is_windows: bool,
    is_macos: bool,
) -> (&'static str, &'static str) {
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
    let has_cdylib = crate_types.iter().any(|val| val.as_str() == Some("cdylib"));
    if !has_cdylib {
        return None;
    }
    let raw_name = lib.get("name").and_then(Item::as_str).or_else(|| {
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

/// Returns `true` when a `Cargo.toml` string opts into shared `rune-dylib` linking via
/// `[package.metadata.rune] shared-dylib = true` (or `shared_dylib = true`).
pub fn has_shared_dylib_opt_in_in_manifest_str(toml_text: &str) -> bool {
    let Ok(doc) = toml_text.parse::<DocumentMut>() else {
        return false;
    };
    let Some(rune) = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|pkg| pkg.get("metadata"))
        .and_then(Item::as_table_like)
        .and_then(|meta| meta.get("rune"))
        .and_then(Item::as_table_like)
    else {
        return false;
    };
    rune.get("shared-dylib")
        .or_else(|| rune.get("shared_dylib"))
        .and_then(Item::as_bool)
        == Some(true)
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

/// Returns `true` when `package` opts into shared `rune-dylib` linking via `RUNE_DEV_SHARED_DYLIB`
/// or `[package.metadata.rune] shared-dylib = true`.
pub fn shared_dylib_enabled(manifest_path: &Path, package: &str) -> bool {
    if let Some(override_val) = parse_shared_dylib_env(
        std::env::var_os(SHARED_DYLIB_ENV)
            .and_then(|v| v.into_string().ok())
            .as_deref(),
    ) {
        return override_val;
    }
    read_package_manifest_text(manifest_path, package)
        .is_some_and(|text| has_shared_dylib_opt_in_in_manifest_str(&text))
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

/// Builds fast incremental `cargo rustc --lib --crate-type cdylib` arguments so `llvm-ar` skips
/// archiving an unused `.rlib` on every edit.
///
/// When `warm` is `true` (after the initial startup build succeeds), adds `--offline`. When
/// `shared_dylib` is `true`, passes `--config build.rustflags=["-C","prefer-dynamic"]` matching
/// [`build_host_run_args_with_options`] so host and `cdylib` link dynamically against shared
/// `dylib` crates with one shared Cargo fingerprint cache. Fast-linker flags still go after `--`.
pub fn build_cdylib_cargo_args_with_options(
    cfg: &ResolvedDevConfig,
    warm: bool,
    linker_rustc_args: &[String],
    shared_dylib: bool,
) -> Vec<String> {
    let mut args = Vec::with_capacity(30 + linker_rustc_args.len());
    args.extend([
        "rustc".to_string(),
        "--manifest-path".to_string(),
        cfg.meta.manifest_path.to_string_lossy().into_owned(),
        "--package".to_string(),
        cfg.package.clone(),
        "--lib".to_string(),
        "--crate-type".to_string(),
        "cdylib".to_string(),
        "--profile".to_string(),
        "dev".to_string(),
    ]);
    for flag in FAST_DEV_CONFIG_FLAGS {
        args.push("--config".to_string());
        args.push((*flag).to_string());
    }
    if shared_dylib {
        args.push("--config".to_string());
        args.push(SHARED_DYLIB_CARGO_CONFIG.to_string());
    }
    args.push("--config".to_string());
    args.push(format!("profile.dev.package.{}.opt-level=0", cfg.package));
    args.push("--config".to_string());
    args.push(format!(
        "profile.dev.package.{}.codegen-units=64",
        cfg.package
    ));
    let features = collected_features(cfg);
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(","));
    }
    if warm {
        args.push("--offline".to_string());
    }
    if !linker_rustc_args.is_empty() {
        args.push("--".to_string());
        args.extend(linker_rustc_args.iter().cloned());
    }
    args
}

/// Builds fast incremental `cargo rustc --lib --crate-type cdylib` arguments without shared
/// `rune-dylib` linking.
pub fn build_cdylib_cargo_args_with(
    cfg: &ResolvedDevConfig,
    warm: bool,
    linker_rustc_args: &[String],
) -> Vec<String> {
    build_cdylib_cargo_args_with_options(cfg, warm, linker_rustc_args, false)
}

/// Builds initial `cargo rustc --lib --crate-type cdylib` arguments (online, no linker args).
pub fn build_cdylib_cargo_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    build_cdylib_cargo_args_with(cfg, false, &[])
}

/// Returns environment variable overrides for a `cdylib` build invocation.
///
/// Warm rebuilds clear `RUSTC_WRAPPER` to avoid `sccache` IPC overhead on uncacheable leaf edits.
pub fn cdylib_build_env_overrides(
    cfg: &ResolvedDevConfig,
    target_dir: &Path,
    warm: bool,
) -> Vec<(&'static str, OsString)> {
    let mut envs = Vec::with_capacity(4);
    envs.push(("CARGO_INCREMENTAL", OsString::from("1")));
    envs.push(("CARGO_BUILD_JOBS", OsString::from(cfg.jobs.to_string())));
    envs.push(("CARGO_TARGET_DIR", target_dir.as_os_str().to_os_string()));
    if warm {
        envs.push(("RUSTC_WRAPPER", OsString::new()));
    }
    envs
}

/// Builds `cargo run` arguments for launching the host process in `cdylib` hot-reload mode.
///
/// When `shared_dylib` is `true`, passes `--config build.rustflags=["-C","prefer-dynamic"]`
/// consistently with [`build_cdylib_cargo_args_with_options`].
pub fn build_host_run_args_with_options(
    cfg: &ResolvedDevConfig,
    shared_dylib: bool,
) -> Vec<String> {
    let mut args = Vec::with_capacity(22 + cfg.app_args.len());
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
    if shared_dylib {
        args.push("--config".to_string());
        args.push(SHARED_DYLIB_CARGO_CONFIG.to_string());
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

/// Builds `cargo run` arguments for launching the host process without shared `rune-dylib` linking.
pub fn build_host_run_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    build_host_run_args_with_options(cfg, false)
}

#[allow(clippy::too_many_arguments)]
fn rebuild_and_stage<F>(
    cfg: &ResolvedDevConfig,
    target_dir: &Path,
    lib_name: &str,
    control: &CdylibControl,
    generation: u64,
    warm: bool,
    linker: &DetectedFastLinker,
    shared_dylib: bool,
    rustc_abi_tag: Option<&str>,
    on_staged: F,
) -> Result<PathBuf, CliError>
where
    F: FnOnce(&Path),
{
    let cargo = crate::cargo_program();
    let cargo_args =
        build_cdylib_cargo_args_with_options(cfg, warm, &linker.rustc_args, shared_dylib);
    let mut build_cmd = Command::new(&cargo);
    build_cmd.args(&cargo_args).current_dir(&cfg.meta.crate_dir);
    for (key, val) in cdylib_build_env_overrides(cfg, target_dir, warm) {
        build_cmd.env(key, val);
    }
    if let Some(tag) = rustc_abi_tag {
        build_cmd.env(DYLIB_RUSTC_TAG_ENV, tag);
    }
    linker::apply_extra_path(&mut build_cmd, linker.extra_path_dir.as_deref());
    let status = build_cmd
        .status()
        .map_err(|err| error_fmt(format_args!("failed to invoke cargo rustc --lib: {err}")))?;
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
    stage_shadow_copy_and_notify(&built, control.staging_dir(), generation, ext, on_staged)
}

enum PendingScan {
    None,
    Paths(Vec<PathBuf>),
    Full,
}

fn scan_cdylib_changes(
    layout: &ProjectLayout,
    cache: &mut FileCache,
    baseline: &mut ArcSnapshot,
    paths: Option<&[PathBuf]>,
) -> io::Result<SnapshotDiff> {
    if let Some(changed_paths) = paths {
        let mut candidates: Vec<(String, PathBuf)> = Vec::with_capacity(changed_paths.len());
        let mut needs_full = false;
        for path in changed_paths {
            if path.is_dir() {
                needs_full = true;
                break;
            }
            let Some(key) = layout.key_for_path(path) else {
                continue;
            };
            let dir_prefix = [key.as_str(), "/"].concat();
            if !path.exists() && baseline.keys().any(|k| k.starts_with(dir_prefix.as_str())) {
                needs_full = true;
                break;
            }
            candidates.push((key, path.clone()));
        }
        if !needs_full {
            if candidates.is_empty() {
                return Ok(SnapshotDiff {
                    added: Vec::new(),
                    removed: Vec::new(),
                    modified: Vec::new(),
                });
            }
            return scan_incremental_paths(cache, baseline, &candidates);
        }
    }

    let current_sources = layout.source_entries();
    let current = scan_sources_arc(cache, &current_sources)?;
    let diff = diff_arc_snapshots(baseline, &current);
    if !diff.is_empty() {
        *baseline = current;
    }
    Ok(diff)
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
    let rustc_abi_tag = staging::detect_rustc_abi_tag();
    let sysroot_libdir = staging::detect_rustc_target_libdir();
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
        let fast_linker = detect_fast_linker(&cfg.meta.crate_dir);
        let shared_dylib = shared_dylib_enabled(&cfg.meta.manifest_path, &cfg.package);
        let layout = discover_layout(&cfg.meta.manifest_path)?;
        // Register the OS file watcher BEFORE capturing the baseline snapshot so edits made
        // during initial scanning, building, or host startup are never lost.
        let (rec_roots, top_roots) = layout.watch_roots();
        let watcher = FileWatcher::from_roots(&rec_roots, &top_roots);

        let sources = layout.source_entries();
        let mut baseline = scan_sources_arc(&mut cache, &sources)
            .map_err(|err| error_fmt(format_args!("failed to scan project files: {err}")))?;

        let mut initial_build_succeeded = false;
        let generation = next_generation;
        next_generation = next_generation.saturating_add(1);
        match rebuild_and_stage(
            &cfg,
            &target_dir,
            lib_name,
            &control,
            generation,
            false,
            &fast_linker,
            shared_dylib,
            rustc_abi_tag.as_deref(),
            |_| {},
        ) {
            Ok(_) => initial_build_succeeded = true,
            Err(err) => eprintln!("rune dev: initial cdylib build failed: {}", err.message),
        }

        let cargo = crate::cargo_program();
        let run_args = build_host_run_args_with_options(&cfg, shared_dylib);
        let mut cmd = Command::new(&cargo);
        cmd.args(&run_args)
            .current_dir(&cfg.meta.crate_dir)
            .env("CARGO_INCREMENTAL", "1")
            .env("CARGO_BUILD_JOBS", cfg.jobs.to_string())
            .env("CARGO_TARGET_DIR", &target_dir);
        if let Some(tag) = rustc_abi_tag.as_deref() {
            cmd.env(DYLIB_RUSTC_TAG_ENV, tag);
        }
        if shared_dylib {
            apply_shared_dylib_runtime_env(
                &mut cmd,
                &target_dir,
                "debug",
                sysroot_libdir.as_deref(),
            );
        }
        control.apply_env(&mut cmd);
        if let Some(h) = &handoff {
            h.apply_env(&mut cmd);
        }
        let _ = control.take_restart_required();

        let mut child = ChildGuard::spawn(&mut cmd)
            .map_err(|err| error_fmt(format_args!("failed to invoke cargo run: {err}")))?;

        let mut waiting_after_error = false;
        let mut pending_scan = PendingScan::None;

        loop {
            if let Some(restart_gen) = control.take_restart_required() {
                println!(
                    "rune dev: host requested restart after state schema change (gen-{restart_gen}); saving state and relaunching..."
                );
                if let Some(h) = &handoff {
                    h.request_save();
                }
                child.stop();
                break;
            }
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

            let scan_paths: Option<Vec<PathBuf>> =
                match std::mem::replace(&mut pending_scan, PendingScan::None) {
                    PendingScan::None => match watcher.wait_for_events(IDLE_LIVENESS_INTERVAL) {
                        WatchEvent::Timeout => continue,
                        WatchEvent::Paths(paths) => Some(paths),
                        WatchEvent::FullRescan => None,
                    },
                    PendingScan::Paths(mut paths) => match watcher.wait_for_events(SETTLE_WINDOW) {
                        WatchEvent::Timeout => Some(paths),
                        WatchEvent::Paths(more) => {
                            for p in more {
                                if !paths.contains(&p) {
                                    paths.push(p);
                                }
                            }
                            Some(paths)
                        }
                        WatchEvent::FullRescan => None,
                    },
                    PendingScan::Full => {
                        drop(watcher.wait_for_events(SETTLE_WINDOW));
                        None
                    }
                };

            let Ok(diff) =
                scan_cdylib_changes(&layout, &mut cache, &mut baseline, scan_paths.as_deref())
            else {
                pending_scan = match scan_paths {
                    Some(paths) => PendingScan::Paths(paths),
                    None => PendingScan::Full,
                };
                continue;
            };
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

            let generation = next_generation;
            next_generation = next_generation.saturating_add(1);
            println!(
                "rune dev: changed {}; rebuilding cdylib gen-{generation}...",
                ChangedPreview(&changed)
            );
            let mut clients = 0usize;
            match rebuild_and_stage(
                &cfg,
                &target_dir,
                lib_name,
                &control,
                generation,
                initial_build_succeeded,
                &fast_linker,
                shared_dylib,
                rustc_abi_tag.as_deref(),
                |staged| {
                    clients = control.notify_reload(generation, staged);
                },
            ) {
                Ok(staged) => {
                    initial_build_succeeded = true;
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
