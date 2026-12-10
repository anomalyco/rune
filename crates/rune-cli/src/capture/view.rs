//! `rune capture view <file.runecap>` argument parsing and standalone offline viewer launcher.
//!
//! Validates the `.runecap` v1 file through `rune-cli`'s bounded 16 MiB reader (header + BLAKE3
//! integrity check) before launching the standalone `runecap_viewer` GUI target, keeping
//! `rune-cli` itself free of GPU and windowing dependencies.

use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use crate::CliError;
use crate::args::{
    CaptureCommand, CaptureViewArgs, Command as CliCommand, split_flag, value_or_next,
};

use super::{find_first_bad_frame, read_file};

/// Resolved command line for launching the standalone `.runecap` visual viewer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerLaunchPlan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub capture_path: PathBuf,
}

/// Parses `rune capture view <file.runecap> [options]`.
pub fn parse_view(args: &[String]) -> Result<CliCommand, CliError> {
    let mut path: Option<PathBuf> = None;
    let mut viewer_bin: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut dry_run = false;
    let mut json = false;
    let mut after_double_dash = false;

    let mut i = 0;
    while i < args.len() {
        let raw = args[i].as_str();
        if !after_double_dash && raw == "--" {
            after_double_dash = true;
            i += 1;
            continue;
        }
        if after_double_dash {
            if path.is_some() {
                return Err(CliError::usage(format!(
                    "unexpected extra argument for `rune capture view`: {raw}"
                )));
            }
            path = Some(PathBuf::from(raw));
            i += 1;
            continue;
        }
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => {
                if inline.is_some() {
                    return Err(CliError::usage("`--help` does not take a value"));
                }
                return Ok(CliCommand::Help(Some("capture".to_string())));
            }
            "--viewer-bin" => {
                viewer_bin = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--viewer-bin",
                    inline,
                )?));
            }
            "--manifest-path" => {
                manifest_path = Some(PathBuf::from(value_or_next(
                    args,
                    &mut i,
                    "--manifest-path",
                    inline,
                )?));
            }
            "--dry-run" => {
                if inline.is_some() {
                    return Err(CliError::usage("`--dry-run` does not take a value"));
                }
                dry_run = true;
            }
            "--json" => {
                if inline.is_some() {
                    return Err(CliError::usage("`--json` does not take a value"));
                }
                json = true;
            }
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!(
                    "unknown flag for `rune capture view`: {other}"
                )));
            }
            pos => {
                if path.is_some() {
                    return Err(CliError::usage(format!(
                        "unexpected extra argument for `rune capture view`: {pos}"
                    )));
                }
                path = Some(PathBuf::from(pos));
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

/// Executes `rune capture view`: validates the untrusted `.runecap` file first, resolves the
/// standalone viewer binary or `cargo run -p rune --example runecap_viewer`, and launches it
/// (or prints the validated launch plan when `--dry-run` is set).
pub fn run_view(opts: &CaptureViewArgs) -> Result<(), CliError> {
    let decoded = read_file(&opts.path)?;
    let abs_capture = opts
        .path
        .canonicalize()
        .unwrap_or_else(|_| opts.path.clone());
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
                },
            });
            let text = serde_json::to_string_pretty(&out)
                .map_err(|e| CliError::new(format!("failed to serialize launch plan: {e}")))?;
            println!("{text}");
        } else {
            println!("{} {}", plan.program.display(), plan.args.join(" "));
        }
        return Ok(());
    }

    let status = Command::new(&plan.program)
        .args(&plan.args)
        .status()
        .map_err(|e| {
            CliError::new(format!(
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
/// of `std::env::current_exe()` are consulted — never `std::env::current_dir()`, so opening a
/// `.runecap` inside an untrusted checkout cannot execute arbitrary build scripts.
pub fn resolve_launch_plan(
    capture_path: &Path,
    explicit_bin: Option<&Path>,
    explicit_manifest: Option<&Path>,
) -> Result<ViewerLaunchPlan, CliError> {
    let cap_str = capture_path.to_string_lossy().into_owned();

    if let Some(bin) = explicit_bin {
        return Ok(ViewerLaunchPlan {
            program: bin.to_path_buf(),
            args: vec!["--".into(), cap_str],
            capture_path: capture_path.to_path_buf(),
        });
    }

    if let Some(env_bin) = env::var_os("RUNE_CAPTURE_VIEWER").filter(|v| !v.is_empty()) {
        return Ok(ViewerLaunchPlan {
            program: PathBuf::from(env_bin),
            args: vec!["--".into(), cap_str],
            capture_path: capture_path.to_path_buf(),
        });
    }

    if let Ok(exe) = env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for name in sibling_viewer_names() {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(ViewerLaunchPlan {
                    program: candidate,
                    args: vec!["--".into(), cap_str],
                    capture_path: capture_path.to_path_buf(),
                });
            }
        }
    }

    let manifest = if let Some(m) = explicit_manifest {
        m.to_path_buf()
    } else if let Some(found) = find_rune_workspace_manifest_from_exe() {
        found
    } else {
        return Err(CliError::new(
            "could not locate `rune-capture-viewer` or a trusted Rune workspace Cargo.toml; pass --viewer-bin <path>, set RUNE_CAPTURE_VIEWER, or pass --manifest-path <Cargo.toml>",
        ));
    };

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
            cap_str,
        ],
        capture_path: capture_path.to_path_buf(),
    })
}

fn sibling_viewer_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["rune-capture-viewer.exe", "runecap_viewer.exe"]
    }
    #[cfg(not(windows))]
    {
        &["rune-capture-viewer", "runecap_viewer"]
    }
}

/// Searches only ancestors of the running `rune` executable (never `cwd`) for a trusted Rune
/// workspace containing `crates/rune/examples/runecap_viewer.rs`.
fn find_rune_workspace_manifest_from_exe() -> Option<PathBuf> {
    let exe = env::current_exe().ok()?;
    let dir = exe.parent()?;
    for ancestor in dir.ancestors() {
        let manifest = ancestor.join("Cargo.toml");
        let viewer_ex = ancestor.join("crates/rune/examples/runecap_viewer.rs");
        if manifest.is_file() && viewer_ex.is_file() {
            return Some(manifest);
        }
    }
    None
}
