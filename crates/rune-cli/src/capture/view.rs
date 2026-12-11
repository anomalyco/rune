//! `rune capture view <file.runecap>` argument parsing and standalone offline viewer launcher.
//!
//! Validates the `.runecap` v1 file through `rune-cli`'s bounded 16 MiB reader (header + BLAKE3
//! integrity check) before launching the standalone `runecap_viewer` GUI target, keeping
//! `rune-cli` itself free of GPU and windowing dependencies.

use std::env;
use std::fmt;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use crate::CliError;
use crate::args::{
    CaptureCommand, CaptureViewArgs, Command as CliCommand, error_fmt, split_flag, usage_fmt,
    value_or_next,
};
use crate::config::strip_windows_verbatim;

use super::{find_first_bad_frame, read_file};

/// Resolved command line for launching the standalone `.runecap` visual viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerLaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub capture_path: PathBuf,
    /// Working directory to spawn `program` in. Set to the trusted manifest directory for the
    /// `cargo run` fallback so Cargo and rustup never consult `.cargo/config.toml` or
    /// `rust-toolchain.toml` from an untrusted caller directory.
    pub current_dir: Option<PathBuf>,
}

/// Parses `rune capture view <file.runecap> [options]`.
pub fn parse_view(args: &[String]) -> Result<CliCommand, CliError> {
    let (mut path, mut viewer_bin, mut manifest_path) = (None, None, None);
    let (mut dry_run, mut json, mut after_double_dash) = (false, false, false);

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        if after_double_dash {
            set_path(&mut path, raw)?;
        } else if raw == "--" {
            after_double_dash = true;
        } else {
            let (flag, inline) = split_flag(raw);
            let value = |i: &mut usize| value_or_next(args, i, flag, inline).map(PathBuf::from);
            match flag {
                "-h" | "--help" => {
                    no_value("--help", inline)?;
                    return Ok(CliCommand::Help(Some("capture".to_string())));
                }
                "--viewer-bin" => viewer_bin = Some(value(&mut i)?),
                "--manifest-path" => manifest_path = Some(value(&mut i)?),
                "--dry-run" => dry_run = no_value(flag, inline).map(|()| true)?,
                "--json" => json = no_value(flag, inline).map(|()| true)?,
                other if other.starts_with('-') => {
                    return Err(usage_fmt(format_args!(
                        "unknown flag for `rune capture view`: {other}"
                    )));
                }
                pos => set_path(&mut path, pos)?,
            }
        }
        i += 1;
    }

    let path =
        path.ok_or_else(|| CliError::usage("`rune capture view` requires a <file.runecap> path"))?;
    Ok(CliCommand::Capture(CaptureCommand::View(CaptureViewArgs {
        path,
        viewer_bin,
        manifest_path,
        dry_run,
        json,
    })))
}

fn set_path(path: &mut Option<PathBuf>, raw: &str) -> Result<(), CliError> {
    if path.is_some() {
        return Err(usage_fmt(format_args!(
            "unexpected extra argument for `rune capture view`: {raw}"
        )));
    }
    *path = Some(PathBuf::from(raw));
    Ok(())
}

fn no_value(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    match inline {
        Some(_) => Err(usage_fmt(format_args!("`{flag}` does not take a value"))),
        None => Ok(()),
    }
}

fn absolutize_path(path: &Path) -> Result<PathBuf, CliError> {
    if let Ok(canon) = path.canonicalize() {
        return Ok(strip_windows_verbatim(canon));
    }
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = env::current_dir()
        .map_err(|e| error_fmt(format_args!("failed to resolve current directory: {e}")))?;
    Ok(cwd.join(path))
}

#[cold]
#[inline(never)]
fn launch_plan_err(e: &dyn fmt::Display) -> CliError {
    error_fmt(format_args!("failed to serialize launch plan: {e}"))
}

/// Executes `rune capture view`: validates the untrusted `.runecap` file first, resolves the
/// standalone viewer binary or `cargo run -p rune --example runecap_viewer`, and launches it
/// (or prints the validated launch plan when `--dry-run` is set).
pub fn run_view(opts: &CaptureViewArgs) -> Result<(), CliError> {
    let decoded = read_file(&opts.path)?;
    let abs_capture = absolutize_path(&opts.path)?;
    let plan = resolve_launch_plan(
        &abs_capture,
        opts.viewer_bin.as_deref(),
        opts.manifest_path.as_deref(),
    )?;
    let first_bad = find_first_bad_frame(&decoded.payload);

    if opts.dry_run {
        if opts.json {
            let out = json!({
                "capturePath": plan.capture_path.to_string_lossy(),
                "version": decoded.header.version,
                "bytes": decoded.total_bytes,
                "retainedFrames": decoded.header.frame_count,
                "privacyStrict": decoded.header.is_privacy_strict(),
                "truncated": decoded.header.is_truncated(),
                "firstBadFrame": first_bad,
                "launch": {
                    "program": plan.program.to_string_lossy(),
                    "args": plan.args,
                    "currentDir": plan.current_dir.as_ref().map(|p| p.to_string_lossy()),
                },
            });
            let mut writer = BufWriter::new(io::stdout().lock());
            serde_json::to_writer_pretty(&mut writer, &out).map_err(|e| launch_plan_err(&e))?;
            writer
                .write_all(b"\n")
                .and_then(|()| writer.flush())
                .map_err(|e| launch_plan_err(&e))?;
        } else {
            println!("{} {}", plan.program.display(), Joined(&plan.args, " "));
        }
        return Ok(());
    }

    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args);
    if let Some(dir) = &plan.current_dir {
        cmd.current_dir(dir);
    }
    let status = cmd.status().map_err(|e| {
        error_fmt(format_args!(
            "failed to launch capture viewer ({}): {e}",
            plan.program.display()
        ))
    })?;
    if !status.success() {
        let code = status.code().unwrap_or(1);
        return Err(CliError::with_code(
            format!("capture viewer exited with status {code}"),
            code,
        ));
    }
    Ok(())
}

/// Resolves the standalone viewer executable or `cargo run` invocation for `capture_path`.
///
/// Security: when falling back to `cargo run`, only an explicit `--manifest-path` or ancestors
/// of `std::env::current_exe()` are consulted — never `std::env::current_dir()` — and the
/// returned [`ViewerLaunchPlan::current_dir`] is pinned to the trusted manifest's directory (with
/// `capture_path` resolved to an absolute path first) so Cargo and rustup cannot pick up an
/// untrusted `.cargo/config.toml` or `rust-toolchain.toml` from the caller's checkout.
pub fn resolve_launch_plan(
    capture_path: &Path,
    explicit_bin: Option<&Path>,
    explicit_manifest: Option<&Path>,
) -> Result<ViewerLaunchPlan, CliError> {
    let env_bin = || env::var_os("RUNE_CAPTURE_VIEWER").filter(|v| !v.is_empty());
    if let Some(bin) = explicit_bin
        .map(Path::to_path_buf)
        .or_else(|| env_bin().map(PathBuf::from))
    {
        return Ok(direct_plan(bin, capture_path));
    }
    let current_exe = env::current_exe().ok();
    if let Some(dir) = current_exe.as_deref().and_then(Path::parent)
        && let Some(found) = SIBLING_VIEWER_NAMES
            .iter()
            .map(|n| dir.join(n))
            .find(|c| c.is_file())
    {
        return Ok(direct_plan(found, capture_path));
    }

    let manifest = match explicit_manifest {
        Some(m) => {
            let resolved = absolutize_path(m)?;
            if resolved.is_dir() {
                return Err(usage_fmt(format_args!(
                    "`--manifest-path` must point to a Cargo.toml file, not a directory: {}",
                    resolved.display()
                )));
            }
            resolved
        }
        None => find_rune_workspace_manifest_from_exe(current_exe.as_deref()).ok_or_else(|| {
            CliError::new(
                "could not locate `rune-capture-viewer` or a trusted Rune workspace Cargo.toml; pass --viewer-bin <path>, set RUNE_CAPTURE_VIEWER, or pass --manifest-path <Cargo.toml>",
            )
        })?,
    };

    let manifest_dir = manifest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            error_fmt(format_args!(
                "could not determine workspace directory for manifest {}",
                manifest.display()
            ))
        })?
        .to_path_buf();

    let abs_capture = absolutize_path(capture_path)?;
    let abs_cap_str = abs_capture.to_string_lossy().into_owned();

    Ok(ViewerLaunchPlan {
        program: PathBuf::from("cargo"),
        args: vec![
            "run".into(),
            "--manifest-path".into(),
            manifest.to_string_lossy().into_owned(),
            "-p".into(),
            "rune".into(),
            "--example".into(),
            "runecap_viewer".into(),
            "--".into(),
            "--".into(),
            abs_cap_str,
        ],
        capture_path: abs_capture,
        current_dir: Some(manifest_dir),
    })
}

/// Launches `program` directly with `-- <capture_path>`.
fn direct_plan(program: PathBuf, capture_path: &Path) -> ViewerLaunchPlan {
    ViewerLaunchPlan {
        program,
        args: vec!["--".into(), capture_path.to_string_lossy().into_owned()],
        capture_path: capture_path.to_path_buf(),
        current_dir: None,
    }
}

#[cfg(windows)]
const SIBLING_VIEWER_NAMES: [&str; 2] = ["rune-capture-viewer.exe", "runecap_viewer.exe"];
#[cfg(not(windows))]
const SIBLING_VIEWER_NAMES: [&str; 2] = ["rune-capture-viewer", "runecap_viewer"];

/// Searches only ancestors of the running `rune` executable (never `cwd`) for a trusted Rune
/// workspace containing `crates/rune/examples/runecap_viewer.rs`.
fn find_rune_workspace_manifest_from_exe(exe: Option<&Path>) -> Option<PathBuf> {
    let exe = exe?;
    let canon = exe
        .canonicalize()
        .map(strip_windows_verbatim)
        .unwrap_or_else(|_| exe.to_path_buf());
    let viewer = "crates/rune/examples/runecap_viewer.rs";
    canon
        .parent()?
        .ancestors()
        .map(|ancestor| (ancestor, ancestor.join("Cargo.toml")))
        .find(|(ancestor, manifest)| manifest.is_file() && ancestor.join(viewer).is_file())
        .map(|(_, manifest)| manifest)
}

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
