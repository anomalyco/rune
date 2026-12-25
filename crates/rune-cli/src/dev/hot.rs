//! Guarded live hot-patching loop powered by Dioxus CLI (`dx`) and the embedded AST guard.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, IsTerminal};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::CliError;
use crate::config::ResolvedDevConfig;
use crate::dev::fingerprint::{clear_manifest_fingerprints, is_manifest_change};
use crate::dev::mirror::{
    PendingScan, ProjectLayout, atomic_write, default_target_dir_for, discover_layout, join_posix,
    mirror_dir_for, resolve_package_crate_key_map, scan_layout_changes,
    sync_generated_lockfile_map, sync_mirror_map, touch_bin_entries_map,
};
use crate::dev::proc::ChildGuard;
use crate::dev::state::DevStateHandoff;
use crate::glob;
use crate::guard::{self, GuardOutcome};
use crate::watch::{
    ArcSnapshot, FileCache, FileWatcher, Snapshot, SnapshotDiff, diff_arc_snapshots,
    diff_snapshots, scan_sources_arc,
};

struct Joined<'a, T>(&'a [T], &'static str);

impl<T: fmt::Display> fmt::Display for Joined<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, item) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(self.1)?;
            }
            fmt::Display::fmt(item, f)?;
        }
        Ok(())
    }
}

const HOT_PROFILE_NAME: &str = "rune-hot";

const RUNE_HOT_PROFILE_CONFIG: &[&str] = &[
    r#"profile.rune-hot.inherits="dev""#,
    "profile.rune-hot.debug=0",
    "profile.rune-hot.incremental=true",
    "profile.rune-hot.package.png.opt-level=3",
    "profile.rune-hot.package.fdeflate.opt-level=3",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeDecision {
    Patch { files: Vec<String> },
    WaitForSyntax { file: String, error: String },
    Restart { reason: String },
}

fn push_shell_quoted(out: &mut String, arg: &str) {
    if arg.is_empty() {
        out.push_str("''");
        return;
    }
    let safe = arg.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if safe {
        out.push_str(arg);
        return;
    }
    out.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
}

/// Quotes a single argument using POSIX shell rules compatible with `shell_words::split` (which
/// `dx` uses to parse `--cargo-args`).
pub fn shell_quote_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    push_shell_quoted(&mut out, arg);
    out
}

/// The first app argument `dx serve --args` can't hand the app as it is: dx splits that string
/// on whitespace without unquoting it, so an argument that is empty or holds whitespace would
/// arrive dropped or in pieces. Every other argument, quotes and all, arrives intact.
pub(crate) fn dx_unsplittable_arg(args: &[String]) -> Option<&str> {
    args.iter().map(String::as_str).find(|a| a.is_empty() || a.chars().any(char::is_whitespace))
}

/// Joins arguments with POSIX shell quoting so `shell_words::split` recovers each token verbatim.
pub fn shell_join(args: &[String]) -> String {
    let cap: usize = args.iter().map(|a| a.len() + 3).sum();
    let mut out = String::with_capacity(cap);
    for (idx, arg) in args.iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        push_shell_quoted(&mut out, arg);
    }
    out
}

/// Collects minimal trailing-slash directory prefixes for nested Cargo packages under `prefix`
/// across both `before` and `after`.
fn collect_nested_package_prefixes<'a, V>(
    prefix: &str,
    before: &'a BTreeMap<String, V>,
    after: &'a BTreeMap<String, V>,
) -> Vec<&'a str> {
    const MANIFEST: &str = "Cargo.toml";
    let min_len = prefix.len() + MANIFEST.len();
    let mut nested = Vec::new();
    for snapshot in [before, after] {
        for (key, _) in snapshot
            .range::<str, _>((Bound::Included(prefix), Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix))
        {
            if key.len() > min_len
                && key.ends_with("/Cargo.toml")
                && let Some(pkg_prefix) = key.strip_suffix(MANIFEST)
            {
                nested.push(pkg_prefix);
            }
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut nested, |a, b| a < b);
    let mut prev: Option<&str> = None;
    nested.retain(|&candidate| {
        if prev.is_some_and(|p| candidate.starts_with(p)) {
            false
        } else {
            prev = Some(candidate);
            true
        }
    });
    nested
}

#[inline]
fn in_app_crate(key: &str, prefix: &str, nested: &[&str]) -> bool {
    key.starts_with(prefix) && !nested.iter().any(|&n| key.starts_with(n))
}

/// Evaluates a snapshot diff against `patch_globs` and the embedded AST guard.
pub fn classify_change(
    crate_key: &str,
    patch_globs: &[String],
    before: &Snapshot,
    after: &Snapshot,
) -> Option<ChangeDecision> {
    let diff = diff_snapshots(before, after);
    classify_change_with_diff(crate_key, patch_globs, before, after, diff)
}

pub(super) fn classify_change_arc(
    crate_key: &str,
    patch_globs: &[String],
    before: &ArcSnapshot,
    after: &ArcSnapshot,
) -> Option<ChangeDecision> {
    let diff = diff_arc_snapshots(before, after);
    classify_change_with_diff(crate_key, patch_globs, before, after, diff)
}

fn classify_change_with_diff<V: AsRef<[u8]>>(
    crate_key: &str,
    patch_globs: &[String],
    before: &BTreeMap<String, V>,
    after: &BTreeMap<String, V>,
    diff: SnapshotDiff,
) -> Option<ChangeDecision> {
    if diff.is_empty() {
        return None;
    }

    if !diff.added.is_empty() || !diff.removed.is_empty() {
        let mut names = diff.added;
        names.extend(diff.removed);
        rune_core::sort::small_sort_unstable_by(&mut names, |a, b| a < b);
        return Some(ChangeDecision::Restart {
            reason: format!("files added/removed: {}", Joined(names.as_slice(), ", ")),
        });
    }

    let trimmed = crate_key.trim_end_matches('/');
    let prefix = if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}/")
    };
    let nested_prefixes = collect_nested_package_prefixes(&prefix, before, after);
    let mut non_patchable: Vec<&str> = Vec::new();
    for key in &diff.modified {
        let is_patchable = in_app_crate(key, &prefix, &nested_prefixes)
            && key.strip_prefix(&prefix).is_some_and(|rel| {
                rel.ends_with(".rs") && glob::matches_any(rel, patch_globs)
            });
        if !is_patchable {
            non_patchable.push(key.as_str());
        }
    }
    if !non_patchable.is_empty() {
        return Some(ChangeDecision::Restart {
            reason: format!(
                "outside --patch globs: {}",
                Joined(non_patchable.as_slice(), ", ")
            ),
        });
    }

    // Decode and syntax-check every modified file first so a mid-save syntax error in one file
    // always reports WaitForSyntax rather than degrading crate-wide const checks on another file.
    let mut depth_restart: Option<String> = None;
    let mut parsed_edits = Vec::with_capacity(diff.modified.len());
    for key in &diff.modified {
        let old_bytes: &[u8] = before.get(key).map_or(&[], AsRef::as_ref);
        let new_bytes: &[u8] = after.get(key).map_or(&[], AsRef::as_ref);
        let (Ok(old_src), Ok(new_src)) =
            (std::str::from_utf8(old_bytes), std::str::from_utf8(new_bytes))
        else {
            return Some(ChangeDecision::Restart {
                reason: format!("non-UTF-8 edit in {key}"),
            });
        };
        let new_res = guard::contract(new_src);
        let old_res = guard::contract(old_src);
        if let Err(err) = &new_res
            && !err.is_depth_limit()
        {
            return Some(ChangeDecision::WaitForSyntax {
                file: key.clone(),
                error: err.to_string(),
            });
        }
        if let Err(err) = &old_res
            && !err.is_depth_limit()
        {
            return Some(ChangeDecision::WaitForSyntax {
                file: key.clone(),
                error: err.to_string(),
            });
        }
        if new_res.is_err() || old_res.is_err() {
            depth_restart.get_or_insert_with(|| {
                format!("{key} (nesting depth exceeds hot-patch guard limit)")
            });
            continue;
        }
        parsed_edits.push((key, old_src, new_src));
    }
    if let Some(reason) = depth_restart {
        return Some(ChangeDecision::Restart { reason });
    }

    for (key, old_src, new_src) in &parsed_edits {
        let mut other_sources = Vec::new();
        for (other_key, bytes) in before
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .take_while(|(k, _)| k.starts_with(prefix.as_str()))
        {
            if other_key != *key
                && other_key.ends_with(".rs")
                && !nested_prefixes.iter().any(|&n| other_key.starts_with(n))
                && let Ok(src) = std::str::from_utf8(bytes.as_ref())
            {
                other_sources.push(src);
            }
        }
        for (other_key, _, other_new) in &parsed_edits {
            if other_key != key {
                other_sources.push(*other_new);
            }
        }
        match guard::check_edit_in_crate(old_src, new_src, other_sources) {
            GuardOutcome::Compatible => {}
            GuardOutcome::RestartNeeded => {
                return Some(ChangeDecision::Restart {
                    reason: format!(
                        "{key} (declaration, state schema, signature, startup code, or persistent macro changed)"
                    ),
                });
            }
            GuardOutcome::SyntaxError(err) => {
                return Some(ChangeDecision::WaitForSyntax {
                    file: (*key).clone(),
                    error: err,
                });
            }
        }
    }

    Some(ChangeDecision::Patch {
        files: diff.modified,
    })
}

/// Returns `true` when both standard input and standard output are attached to a TTY.
pub fn stdio_is_interactive() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Resolves whether `dx serve` should run with `--interactive true` or `--interactive false`.
///
/// Explicit configuration (`--interactive`, `--no-interactive`, or `[dev] interactive`) always
/// wins; otherwise interactive mode is enabled automatically when both stdin and stdout are TTYs.
pub fn resolve_interactive(
    explicit: Option<bool>,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> bool {
    explicit.unwrap_or(stdin_is_tty && stdout_is_tty)
}

/// Formats the startup banner line for guarded hot reload, accurately reflecting whether `dx`'s
/// interactive TUI (build progress list and keyboard shortcuts) is enabled.
pub fn format_hot_banner(cfg: &ResolvedDevConfig, interactive: bool, is_tty: bool) -> String {
    let interactive_status = if interactive {
        "on"
    } else if !is_tty && cfg.interactive.is_none() {
        "off [non-TTY; dx TUI and shortcuts disabled]"
    } else {
        "off [dx TUI and shortcuts disabled]"
    };
    format!(
        "rune dev: guarded hot reload for `{}` (port {}, interactive: {}, patch: {})",
        cfg.package,
        cfg.port,
        interactive_status,
        Joined(cfg.patch.as_slice(), ", ")
    )
}

/// Constructs the exact `dx serve` command-line arguments for a guarded Rune hot-patch session,
/// enabling `dx`'s interactive TUI automatically when stdin and stdout are TTYs unless overridden
/// via `cfg.interactive`.
pub fn build_dx_args(cfg: &ResolvedDevConfig) -> Vec<String> {
    build_dx_args_with_tty(
        cfg,
        std::io::stdin().is_terminal(),
        std::io::stdout().is_terminal(),
    )
}

/// Testable variant of [`build_dx_args`] with explicit TTY flags for stdin and stdout.
pub fn build_dx_args_with_tty(
    cfg: &ResolvedDevConfig,
    stdin_is_tty: bool,
    stdout_is_tty: bool,
) -> Vec<String> {
    let interactive = resolve_interactive(cfg.interactive, stdin_is_tty, stdout_is_tty);
    let mut features: Vec<&str> = Vec::with_capacity(1 + cfg.features.len());
    features.push("hot");
    for f in &cfg.features {
        let f = f.as_str();
        if f != "hot" && !features.contains(&f) {
            features.push(f);
        }
    }

    // 18 fixed arguments, then at most `--bin <name>`, the hot-profile flag and `--args=`.
    let mut args = Vec::with_capacity(22);
    args.extend([
        "serve".to_string(),
        "--hot-patch".to_string(),
        "--platform".to_string(),
        "server".to_string(),
        "--open".to_string(),
        "false".to_string(),
        "--interactive".to_string(),
        if interactive { "true" } else { "false" }.to_string(),
        "--addr".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        cfg.port.to_string(),
        "--package".to_string(),
        cfg.package.clone(),
        "--features".to_string(),
        features.join(","),
        "--profile".to_string(),
        HOT_PROFILE_NAME.to_string(),
    ]);

    if let Some(bin) = &cfg.bin {
        args.push("--bin".to_string());
        args.push(bin.clone());
    }

    if !cfg.meta.has_hot_profile {
        let cap: usize = "--cargo-args=".len()
            + RUNE_HOT_PROFILE_CONFIG
                .iter()
                .map(|item| "--config ".len() + item.len() + 3)
                .sum::<usize>();
        let mut flag = String::with_capacity(cap);
        flag.push_str("--cargo-args=");
        for (idx, item) in RUNE_HOT_PROFILE_CONFIG.iter().enumerate() {
            if idx > 0 {
                flag.push(' ');
            }
            flag.push_str("--config ");
            push_shell_quoted(&mut flag, item);
        }
        args.push(flag);
    }

    // dx splits `--args` on whitespace and doesn't unquote it, so the arguments go joined by
    // spaces as they are: quoting them would hand the app the quotes. One that can't survive
    // the split is refused before dx starts (`dx_unsplittable_arg`).
    if !cfg.app_args.is_empty() {
        args.push(format!("--args={}", Joined(&cfg.app_args, " ")));
    }

    args
}

/// Ensures `<workspace_root>/Cargo.lock` exists before mirroring and spawning `dx`.
///
/// Stock `dx` aborts `cargo metadata` after ~200 s with a misleading `--offline` hint when a
/// project has no `Cargo.lock` and must resolve a full dependency graph from scratch. Generating
/// the lockfile up front lets Cargo stream its real progress and diagnostics without any hidden
/// timeout, and lets `sync_mirror` stage `Cargo.lock` so `dx`'s `cargo metadata` finishes in
/// seconds.
pub fn ensure_workspace_lockfile(
    manifest_path: &Path,
    workspace_root: &Path,
) -> Result<bool, CliError> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    ensure_workspace_lockfile_with(&cargo, manifest_path, workspace_root)
}

/// Testable implementation of `ensure_workspace_lockfile` using an explicit `cargo` binary.
pub fn ensure_workspace_lockfile_with(
    cargo_bin: &OsStr,
    manifest_path: &Path,
    workspace_root: &Path,
) -> Result<bool, CliError> {
    if workspace_root.join("Cargo.lock").is_file() {
        return Ok(false);
    }
    println!(
        "rune dev: no Cargo.lock in {}; running `cargo generate-lockfile` before starting dx...",
        workspace_root.display()
    );
    let status = Command::new(cargo_bin)
        .arg("generate-lockfile")
        .arg("--manifest-path")
        .arg(manifest_path)
        .current_dir(workspace_root)
        .status()
        .map_err(|err| CliError::new(format!("failed to invoke cargo generate-lockfile: {err}")))?;
    if status.success() {
        Ok(true)
    } else {
        let code = status.code().unwrap_or(1);
        Err(CliError::with_code(
            format!(
                "cargo generate-lockfile failed (status {code}); fix the manifest or network/registry issue above and retry (passing --offline only works when all dependencies are already cached locally)"
            ),
            code,
        ))
    }
}

/// Tracks the last mirrored `baseline` snapshot separately from the incrementally updated
/// `current` snapshot so [`ChangeDecision::WaitForSyntax`] leaves `baseline` untouched until a
/// subsequent edit validates and commits a patch.
pub(super) struct HotSnapshotState {
    baseline: ArcSnapshot,
    current: ArcSnapshot,
    last_syntax_notice: Option<String>,
}

impl HotSnapshotState {
    pub(super) fn new(baseline: ArcSnapshot) -> Self {
        let current = baseline.clone();
        Self {
            baseline,
            current,
            last_syntax_notice: None,
        }
    }

    pub(super) fn baseline(&self) -> &ArcSnapshot {
        &self.baseline
    }

    pub(super) fn current(&self) -> &ArcSnapshot {
        &self.current
    }

    pub(super) fn scan_and_classify(
        &mut self,
        layout: &ProjectLayout,
        cache: &mut FileCache,
        paths: Option<&[PathBuf]>,
        target_crate_key: &str,
        patch_globs: &[String],
    ) -> io::Result<Option<ChangeDecision>> {
        let scan_diff = scan_layout_changes(layout, cache, &mut self.current, paths)?;
        if scan_diff.is_empty() {
            return Ok(None);
        }
        Ok(classify_change_arc(
            target_crate_key,
            patch_globs,
            &self.baseline,
            &self.current,
        ))
    }

    pub(super) fn commit_patch(&mut self) {
        self.last_syntax_notice = None;
        self.baseline = self.current.clone();
    }

    pub(super) fn should_report_syntax(&mut self, msg: String) -> bool {
        if self.last_syntax_notice.as_deref() == Some(msg.as_str()) {
            false
        } else {
            self.last_syntax_notice = Some(msg);
            true
        }
    }

    pub(super) fn changed_keys(&self) -> Vec<String> {
        diff_arc_snapshots(&self.baseline, &self.current).all_changed()
    }
}

/// Runs the guarded hot-patching loop with a fixed config.
pub fn run_hot(cfg: &ResolvedDevConfig, dx_path: &Path) -> Result<(), CliError> {
    let initial = cfg.clone();
    run_hot_with_reloader(initial, dx_path, || Ok(cfg.clone()))
}

/// Runs the guarded hot-patching loop, reloading `ResolvedDevConfig` on each restart so edits to
/// `Cargo.toml` or `rune.toml` take effect without restarting `rune dev`.
#[inline]
pub fn run_hot_with_reloader<F>(
    cfg: ResolvedDevConfig,
    dx_path: &Path,
    reload_cfg: F,
) -> Result<(), CliError>
where
    F: FnMut() -> Result<ResolvedDevConfig, CliError>,
{
    let mut reload_cfg = reload_cfg;
    run_hot_with_reloader_dyn(cfg, dx_path, &mut reload_cfg)
}

#[inline(never)]
fn run_hot_with_reloader_dyn(
    mut cfg: ResolvedDevConfig,
    dx_path: &Path,
    reload_cfg: &mut dyn FnMut() -> Result<ResolvedDevConfig, CliError>,
) -> Result<(), CliError> {
    let initial_stdin_tty = std::io::stdin().is_terminal();
    let initial_stdout_tty = std::io::stdout().is_terminal();
    let initial_interactive =
        resolve_interactive(cfg.interactive, initial_stdin_tty, initial_stdout_tty);
    println!(
        "{}",
        format_hot_banner(
            &cfg,
            initial_interactive,
            initial_stdin_tty && initial_stdout_tty,
        )
    );

    let mut cache = FileCache::default();
    let mut first_run = true;
    let mut clear_fingerprints_next = false;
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

        let mirror_dir = mirror_dir_for(&cfg.meta.manifest_path);
        let target_dir = cfg
            .target_dir
            .clone()
            .unwrap_or_else(|| default_target_dir_for(&cfg.meta.manifest_path));

        if std::mem::take(&mut clear_fingerprints_next) {
            clear_manifest_fingerprints(&target_dir, HOT_PROFILE_NAME, &cfg.package);
        }

        ensure_workspace_lockfile(&cfg.meta.manifest_path, &cfg.meta.workspace_root)?;

        let layout = discover_layout(&cfg.meta.manifest_path)?;
        // Register watcher BEFORE capturing baseline so edits during startup are never lost.
        let (rec_roots, top_roots) = layout.watch_roots();
        let watcher = FileWatcher::from_roots(&rec_roots, &top_roots);
        let sources = layout.source_entries();
        let baseline = scan_sources_arc(&mut cache, &sources).map_err(|err| {
            CliError::new(format!("failed to scan project files: {err}"))
        })?;
        let target_crate_key = resolve_package_crate_key_map(
            &layout.crate_key,
            &baseline,
            (!cfg.package.is_empty()).then_some(cfg.package.as_str()),
        );
        sync_mirror_map(&mirror_dir, &layout.crate_key, &baseline)?;
        touch_bin_entries_map(
            &mirror_dir,
            &layout.crate_key,
            &baseline,
            Some(&cfg.package),
            cfg.bin.as_deref(),
        )?;

        let dx_cwd = join_posix(&mirror_dir, &layout.crate_key);
        let stdin_is_tty = std::io::stdin().is_terminal();
        let stdout_is_tty = std::io::stdout().is_terminal();
        let interactive = resolve_interactive(cfg.interactive, stdin_is_tty, stdout_is_tty);
        let dx_args = build_dx_args_with_tty(&cfg, stdin_is_tty, stdout_is_tty);

        let mut cmd = Command::new(dx_path);
        cmd.args(&dx_args)
            .current_dir(&dx_cwd)
            .env("RUSTC_WRAPPER", "")
            .env("CARGO_INCREMENTAL", "1")
            .env("CARGO_BUILD_JOBS", cfg.jobs.to_string())
            .env("CARGO_TARGET_DIR", &target_dir)
            .env("RUNE_DEV_GUARDED", "1")
            .env("RUNE_HOT", "1");
        if let Some(h) = &handoff {
            h.apply_env(&mut cmd);
        }

        let spawn_result = if interactive {
            ChildGuard::spawn_interactive(&mut cmd)
        } else {
            ChildGuard::spawn(&mut cmd)
        };
        let mut child = spawn_result.map_err(|err| {
            CliError::new(format!(
                "failed to start {}: {err}",
                dx_path.display()
            ))
        })?;

        let mut snapshots = HotSnapshotState::new(baseline);
        let mut pending_scan = PendingScan::None;

        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|err| CliError::new(format!("failed waiting on dx: {err}")))?
            {
                if let Err(err) = sync_generated_lockfile_map(
                    &mirror_dir,
                    &layout,
                    &cfg.meta.workspace_root,
                    snapshots.baseline(),
                ) {
                    eprintln!("rune dev: warning: {}", err.message);
                }
                if status.success() {
                    return Ok(());
                }
                return Err(CliError::with_code(
                    format!("dx exited with status {}", status.code().unwrap_or(1)),
                    status.code().unwrap_or(1),
                ));
            }

            let Some(scan_paths) = pending_scan.wait(&watcher) else {
                continue;
            };

            let Ok(decision) = snapshots.scan_and_classify(
                &layout,
                &mut cache,
                scan_paths.as_deref(),
                &target_crate_key,
                &cfg.patch,
            ) else {
                // An editor is mid-save; retry after a short settle window.
                pending_scan.retry(scan_paths);
                continue;
            };

            let Some(decision) = decision else {
                continue;
            };

            match decision {
                ChangeDecision::Patch { files } => {
                    for key in &files {
                        if let Some(bytes) = snapshots.current().get(key) {
                            let dest = join_posix(&mirror_dir, key);
                            atomic_write(&dest, bytes)?;
                        }
                    }
                    snapshots.commit_patch();
                    // When dx's interactive TUI owns the alternate screen, dx displays the live
                    // hot-patch result itself; writing directly to stdout would corrupt the TUI.
                    if !interactive {
                        println!("rune dev: patched {}", Joined(files.as_slice(), ", "));
                    }
                }
                ChangeDecision::WaitForSyntax { file, error } => {
                    if snapshots.should_report_syntax(format!("{file}: {error}")) {
                        eprintln!("rune dev: edit not ready in {file}: {error}");
                    }
                }
                ChangeDecision::Restart { reason } => {
                    let changed_keys = snapshots.changed_keys();
                    clear_fingerprints_next = is_manifest_change(&changed_keys);
                    // Give any app opted into `App::dev_state` a brief window to snapshot its
                    // state before stopping `dx` and the app process group.
                    if let Some(h) = &handoff {
                        h.request_save();
                    }
                    // Stop dx first so its TUI exits the alternate screen and restores terminal
                    // state before we print the restart reason on the main screen.
                    child.stop();
                    println!("rune dev: restart needed: {reason}");
                    println!("rune dev: rebuilding and relaunching...");
                    if let Err(err) = sync_generated_lockfile_map(
                        &mirror_dir,
                        &layout,
                        &cfg.meta.workspace_root,
                        snapshots.baseline(),
                    ) {
                        eprintln!("rune dev: warning: {}", err.message);
                    }
                    break;
                }
            }
        }
    }
}
