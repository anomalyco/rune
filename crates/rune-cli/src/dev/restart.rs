//! Cross-platform watch-and-restart loop using `cargo run`.

use std::fmt;
use std::process::Command;

use crate::CliError;
use crate::args::error_fmt;
use crate::config::ResolvedDevConfig;
use crate::dev::mirror::discover_layout;
use crate::dev::proc::ChildGuard;
use crate::dev::state::DevStateHandoff;
use crate::watch::{
    FileCache, FileWatcher, IDLE_LIVENESS_INTERVAL, SETTLE_WINDOW, WatchWait, diff_snapshots,
    scan_sources,
};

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

/// Builds the `cargo run` argument list for watch-and-restart mode.
pub fn build_cargo_run_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    // 5 fixed arguments, then at most `--bin <name>`, `--features <list>` and `--` + app args.
    let mut args = Vec::with_capacity(10 + cfg.app_args.len());
    args.extend([
        "run".to_string(),
        "--manifest-path".to_string(),
        cfg.meta.manifest_path.to_string_lossy().into_owned(),
        "--package".to_string(),
        cfg.package.clone(),
    ]);
    if let Some(bin) = &cfg.bin {
        args.push("--bin".to_string());
        args.push(bin.clone());
    }
    if !cfg.features.is_empty() {
        args.push("--features".to_string());
        args.push(cfg.features.join(","));
    }
    if !cfg.app_args.is_empty() {
        args.push("--".to_string());
        args.extend_from_slice(&cfg.app_args);
    }
    args
}

/// Runs the app with `cargo run` and automatically rebuilds & relaunches on file edits.
pub fn run_restart(cfg: &ResolvedDevConfig) -> Result<(), CliError> {
    let initial = cfg.clone();
    run_restart_with_reloader(initial, || Ok(cfg.clone()))
}

/// Runs watch-and-restart mode, reloading `ResolvedDevConfig` on each restart so edits to
/// `Cargo.toml` or `rune.toml` take effect immediately.
pub fn run_restart_with_reloader<F>(
    mut cfg: ResolvedDevConfig,
    mut reload_cfg: F,
) -> Result<(), CliError>
where
    F: FnMut() -> Result<ResolvedDevConfig, CliError>,
{
    println!("rune dev: watch-and-restart for `{}`", cfg.package);

    let mut cache = FileCache::default();
    let mut first_run = true;
    let handoff = DevStateHandoff::from_env().ok();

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

        let layout = discover_layout(&cfg.meta.manifest_path)?;
        // Register watcher BEFORE capturing baseline so edits during startup are never lost.
        let (rec_roots, top_roots) = layout.watch_roots();
        let watcher = FileWatcher::from_roots(&rec_roots, &top_roots);
        let sources = layout.source_entries();
        let baseline = scan_sources(&mut cache, &sources).map_err(|err| {
            error_fmt(format_args!("failed to scan project files: {err}"))
        })?;

        let cargo_args = build_cargo_run_args(&cfg);
        let mut cmd = Command::new(crate::cargo_program());
        cmd.args(&cargo_args).current_dir(&cfg.meta.crate_dir);
        if let Some(target_dir) = &cfg.target_dir {
            cmd.env("CARGO_TARGET_DIR", target_dir);
        }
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
                    .map_err(|err| error_fmt(format_args!("failed waiting on cargo run: {err}")))?
            {
                if status.success() {
                    return Ok(());
                }
                eprintln!(
                    "rune dev: process exited with status {}; waiting for file changes (Ctrl+C to quit)...",
                    status.code().unwrap_or(1)
                );
                waiting_after_error = true;
            }

            if retry_scan {
                let _changed = watcher.wait_for_change(SETTLE_WINDOW);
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
            if !diff.is_empty() {
                let changed = diff.all_changed();
                println!("rune dev: changed {}; rebuilding...", ChangedPreview(&changed));
                if let Some(h) = &handoff {
                    h.request_save();
                }
                child.stop();
                break;
            }
        }
    }
}
