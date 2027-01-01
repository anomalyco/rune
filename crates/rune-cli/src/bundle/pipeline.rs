//! End-to-end execution pipeline for `rune bundle`: Cargo build (or `--bin-path`),
//! platform packaging, SHA-256/BLAKE3 hashing, `--dry-run`, and `<stem>.bundle.json` receipt.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::archive::hash_file;
use crate::bundle::config::{ResolvedBundleConfig, resolve_bundle_config};
use crate::bundle::{
    AppImageArgs, AppImageRuntimeReceipt, BundleArch, BundleArgs, BundleArtifact, BundleFormat,
    BundleOutcome, BundleReceipt, BundleTargetOs, CommandSpec, MsixArgs, linux, macos, windows,
};
use crate::cargo_program;

/// CLI entry point for `rune bundle`.
pub fn run(args: &BundleArgs) -> Result<(), CliError> {
    run_with_appimage(args, &AppImageArgs::default())
}

/// CLI entry point for `rune bundle` with optional sidecar [`AppImageArgs`].
pub fn run_with_appimage(
    args: &BundleArgs,
    appimage_args: &AppImageArgs,
) -> Result<(), CliError> {
    run_with_extras(args, appimage_args, &MsixArgs::default())
}

/// CLI entry point for `rune bundle` with optional sidecar [`AppImageArgs`] and [`MsixArgs`].
pub fn run_with_extras(
    args: &BundleArgs,
    appimage_args: &AppImageArgs,
    msix_args: &MsixArgs,
) -> Result<(), CliError> {
    let cwd = env::current_dir()
        .map_err(|err| error_fmt(format_args!("failed to read current directory: {err}")))?;
    let cfg = resolve_bundle_config(args, &cwd)?;
    let appimage_opts = if cfg.target_os == BundleTargetOs::Linux
        && cfg.formats.contains(&BundleFormat::AppImage)
    {
        linux::resolve_appimage_options(
            &cfg,
            &cwd,
            appimage_args,
            &linux::AppImageEnv::from_env(),
        )?
    } else {
        linux::AppImageOptions::default()
    };
    let host_os = BundleTargetOs::current().unwrap_or(BundleTargetOs::Linux);
    let outcome = execute_bundle_for_host_with_extras(
        &cfg,
        host_os,
        &appimage_opts,
        msix_args.appinstaller_url.as_deref(),
    )?;
    let receipt = &outcome.receipt;

    if cfg.json {
        println!("{}", outcome.to_json_pretty()?);
    } else {
        let mode = if cfg.dry_run { " (dry-run)" } else { "" };
        println!(
            "Bundled {} {} ({}) [{}]{mode}",
            receipt.name, receipt.version, receipt.app_id, receipt.target
        );
        for art in &receipt.artifacts {
            let hash_info = match &art.sha256 {
                Some(sha) => format!(" ({} bytes, sha256:{})", art.bytes, short_sha_prefix(sha)),
                None => " (dir)".to_string(),
            };
            println!("  [{:<9}] {}{hash_info}", art.format.as_str(), art.path.display());
        }
        if let Some(rt) = &outcome.appimage_runtime {
            let info = match &rt.sha256 {
                Some(sha) => format!(" ({} bytes, sha256:{})", rt.bytes, short_sha_prefix(sha)),
                None => String::new(),
            };
            println!("  [runtime  ] {}{info}", rt.path.display());
        }
        if cfg.target_os == BundleTargetOs::Windows
            && cfg.formats.contains(&BundleFormat::Msix)
            && msix_args.appinstaller_url.is_some()
        {
            println!(
                "  [installer] {}",
                windows::planned_appinstaller_path(&cfg).display()
            );
        }
        if !cfg.dry_run {
            println!("  [receipt  ] {}", receipt_path(&cfg).display());
        }
    }
    Ok(())
}

/// Returns up to the first 12 Unicode scalar values of `s` on a valid UTF-8 boundary.
pub(crate) fn short_sha_prefix(s: &str) -> &str {
    if s.is_ascii() {
        &s[..s.len().min(12)]
    } else {
        match s.char_indices().nth(12) {
            Some((idx, _)) => &s[..idx],
            None => s,
        }
    }
}

/// Returns the deterministic path for `<out_dir>/<stem>.bundle.json`.
pub fn receipt_path(cfg: &ResolvedBundleConfig) -> PathBuf {
    cfg.out_dir.join(format!("{}.bundle.json", cfg.artifact_stem()))
}

/// Builds the `cargo build` command spec used when `--bin-path` is not supplied.
pub fn build_cargo_build_command(cfg: &ResolvedBundleConfig) -> CommandSpec {
    let mut args = vec!["build".to_string()];
    if let Some(manifest) = &cfg.manifest_path {
        args.push("--manifest-path".to_string());
        args.push(manifest.to_string_lossy().into_owned());
    }
    args.push("-p".to_string());
    args.push(cfg.package.clone());
    args.push("--bin".to_string());
    args.push(cfg.bin.clone());
    if !cfg.debug {
        args.push("--release".to_string());
    }
    if cfg.no_default_features {
        args.push("--no-default-features".to_string());
    }
    if !cfg.features.is_empty() {
        args.push("--features".to_string());
        args.push(cfg.features.join(","));
    }
    if let Some(triple) = &cfg.target_triple {
        args.push("--target".to_string());
        args.push(triple.clone());
    }
    if let Some(target_dir) = &cfg.target_dir {
        args.push("--target-dir".to_string());
        args.push(target_dir.to_string_lossy().into_owned());
    }
    let cargo = cargo_program().to_string_lossy().into_owned();
    CommandSpec::new(cargo, args)
}

/// Executes packaging for a resolved [`ResolvedBundleConfig`] and emits `<stem>.bundle.json`.
pub fn execute_bundle(cfg: &ResolvedBundleConfig) -> Result<BundleReceipt, CliError> {
    let host_os = BundleTargetOs::current().unwrap_or(BundleTargetOs::Linux);
    execute_bundle_for_host(cfg, host_os)
}

/// Testable entry point allowing an explicit `host_os` to be injected.
pub fn execute_bundle_for_host(
    cfg: &ResolvedBundleConfig,
    host_os: BundleTargetOs,
) -> Result<BundleReceipt, CliError> {
    execute_bundle_for_host_with_options(cfg, host_os, &linux::AppImageOptions::default())
        .map(|outcome| outcome.receipt)
}

/// Executes packaging with an explicit `host_os` and sidecar [`linux::AppImageOptions`].
pub fn execute_bundle_for_host_with_options(
    cfg: &ResolvedBundleConfig,
    host_os: BundleTargetOs,
    appimage_opts: &linux::AppImageOptions,
) -> Result<BundleOutcome, CliError> {
    execute_bundle_for_host_with_extras(cfg, host_os, appimage_opts, None)
}

/// Executes packaging with an explicit `host_os`, [`linux::AppImageOptions`], and optional
/// Windows `--appinstaller-url`.
pub fn execute_bundle_for_host_with_extras(
    cfg: &ResolvedBundleConfig,
    host_os: BundleTargetOs,
    appimage_opts: &linux::AppImageOptions,
    appinstaller_url: Option<&str>,
) -> Result<BundleOutcome, CliError> {
    if cfg.dry_run {
        return build_dry_run_receipt(cfg, host_os, appimage_opts, appinstaller_url);
    }

    if cfg.target_os == BundleTargetOs::MacOs && cfg.privileged_updater.is_some() {
        let mode = macos::resolve_sign_mode(cfg, host_os)?;
        crate::bundle::privileged_updater::validate_signing_gate(cfg, mode.as_ref())?;
    }

    let binary = resolve_or_build_binary(cfg)?;
    fs::create_dir_all(&cfg.out_dir).map_err(|err| {
        error_fmt(format_args!(
            "failed to create output directory {}: {err}",
            cfg.out_dir.display()
        ))
    })?;

    let (raw_artifacts, signed, notarized) = match cfg.target_os {
        BundleTargetOs::MacOs => {
            let helper_bin =
                crate::bundle::privileged_updater::resolve_or_build_helper_binary(cfg, &binary)?;
            let res = macos::package_macos_with_helper(cfg, &binary, helper_bin.as_deref(), host_os)?;
            (res.artifacts, res.signed, res.notarized)
        }
        BundleTargetOs::Windows => {
            let res =
                windows::package_windows_with_options(cfg, &binary, host_os, appinstaller_url)?;
            (res.artifacts, res.signed, false)
        }
        BundleTargetOs::Linux => {
            let res = linux::package_linux_with_options(cfg, &binary, host_os, appimage_opts)?;
            (res.artifacts, false, false)
        }
    };

    let mut artifacts = Vec::with_capacity(raw_artifacts.len());
    for (format, path) in raw_artifacts {
        artifacts.push(measure_artifact(format, cfg.arch, path)?);
    }

    let appimage_runtime = if cfg.target_os == BundleTargetOs::Linux
        && cfg.formats.contains(&BundleFormat::AppImage)
        && let Some(runtime_path) = &appimage_opts.runtime_file
    {
        let (bytes, sha256, blake3) = hash_file(runtime_path)?;
        Some(AppImageRuntimeReceipt {
            path: runtime_path.clone(),
            bytes,
            sha256: Some(sha256),
            blake3: Some(blake3),
        })
    } else {
        None
    };

    let receipt = BundleReceipt {
        schema: 1,
        app_id: cfg.app_id.clone(),
        name: cfg.name.clone(),
        executable: cfg.bin.clone(),
        version: cfg.version.clone(),
        build_version: cfg.build_version.clone(),
        target: cfg.target_label(),
        signed,
        notarized,
        artifacts,
    };
    let outcome = BundleOutcome {
        receipt,
        appimage_runtime,
    };

    let mut json = outcome.to_json_pretty()?;
    json.push('\n');
    let rpath = receipt_path(cfg);
    fs::write(&rpath, json.as_bytes()).map_err(|err| {
        error_fmt(format_args!(
            "failed to write bundle receipt {}: {err}",
            rpath.display()
        ))
    })?;

    Ok(outcome)
}

fn build_dry_run_receipt(
    cfg: &ResolvedBundleConfig,
    host_os: BundleTargetOs,
    appimage_opts: &linux::AppImageOptions,
    appinstaller_url: Option<&str>,
) -> Result<BundleOutcome, CliError> {
    let mut appimage_runtime = None;
    let (signed, notarized) = match cfg.target_os {
        BundleTargetOs::MacOs => {
            let mode = macos::resolve_sign_mode(cfg, host_os)?;
            crate::bundle::privileged_updater::validate_signing_gate(cfg, mode.as_ref())?;
            if cfg.notarize {
                macos::resolve_notary_auth(&cfg.env)?;
            }
            (mode.is_some(), cfg.notarize)
        }
        BundleTargetOs::Windows => {
            let method = windows::resolve_windows_sign_method(cfg)?;
            if cfg.formats.contains(&BundleFormat::Msix)
                && let Some(url) = appinstaller_url
            {
                windows::validate_appinstaller_url(url)?;
            }
            (method.is_some(), false)
        }
        BundleTargetOs::Linux => {
            linux::validate_linux_files(&cfg.linux.files)?;
            if cfg.formats.contains(&BundleFormat::AppImage) {
                linux::validate_appimage_options(appimage_opts)?;
                if let Some(warning) = linux::appimage_linux_files_warning(cfg) {
                    eprintln!("warning: {warning}");
                }
                appimage_runtime = appimage_opts.runtime_file.clone().map(|path| {
                    AppImageRuntimeReceipt {
                        path,
                        bytes: 0,
                        sha256: None,
                        blake3: None,
                    }
                });
            }
            (false, false)
        }
    };

    let artifacts = cfg
        .formats
        .iter()
        .map(|&format| {
            let path = match cfg.target_os {
                BundleTargetOs::MacOs => macos::planned_output_path(cfg, format),
                BundleTargetOs::Windows => windows::planned_output_path(cfg, format),
                BundleTargetOs::Linux => linux::planned_output_path(cfg, format),
            };
            BundleArtifact {
                format,
                path,
                bytes: 0,
                sha256: None,
                blake3: None,
                target_key: format.target_key(cfg.arch),
            }
        })
        .collect();

    Ok(BundleOutcome {
        receipt: BundleReceipt {
            schema: 1,
            app_id: cfg.app_id.clone(),
            name: cfg.name.clone(),
            executable: cfg.bin.clone(),
            version: cfg.version.clone(),
            build_version: cfg.build_version.clone(),
            target: cfg.target_label(),
            signed,
            notarized,
            artifacts,
        },
        appimage_runtime,
    })
}

fn resolve_or_build_binary(cfg: &ResolvedBundleConfig) -> Result<PathBuf, CliError> {
    if let Some(bin_path) = &cfg.bin_path {
        if !bin_path.is_file() {
            return Err(error_fmt(format_args!(
                "--bin-path binary not found: {}",
                bin_path.display()
            )));
        }
        return Ok(bin_path.clone());
    }

    let spec = build_cargo_build_command(cfg);
    run_command_spec(&spec, "cargo build")?;

    let cwd = env::current_dir().ok();
    let target_root = crate::bundle::workspace::resolve_cargo_target_dir(
        cfg.target_dir.as_deref(),
        cfg.manifest_path.as_deref(),
        &cfg.workspace_root,
        cwd.as_deref(),
    );
    let profile = if cfg.debug { "debug" } else { "release" };
    let exe_name = match cfg.target_os {
        BundleTargetOs::Windows if !cfg.bin.to_ascii_lowercase().ends_with(".exe") => {
            format!("{}.exe", cfg.bin)
        }
        _ => cfg.bin.clone(),
    };
    let mut candidate = target_root;
    if let Some(triple) = &cfg.target_triple {
        candidate = candidate.join(triple);
    }
    candidate = candidate.join(profile).join(&exe_name);
    if !candidate.is_file() {
        return Err(error_fmt(format_args!(
            "built binary not found at {} (pass `--bin-path` if using a custom target layout)",
            candidate.display()
        )));
    }
    Ok(candidate)
}

fn measure_artifact(
    format: BundleFormat,
    arch: BundleArch,
    path: PathBuf,
) -> Result<BundleArtifact, CliError> {
    let target_key = format.target_key(arch);
    if path.is_dir() {
        let bytes = dir_byte_size(&path)?;
        Ok(BundleArtifact {
            format,
            path,
            bytes,
            sha256: None,
            blake3: None,
            target_key,
        })
    } else {
        let (bytes, sha256, blake3) = hash_file(&path)?;
        Ok(BundleArtifact {
            format,
            path,
            bytes,
            sha256: Some(sha256),
            blake3: Some(blake3),
            target_key,
        })
    }
}

pub(super) fn dir_byte_size(root: &Path) -> Result<u64, CliError> {
    let mut total = 0u64;
    crate::fs_safe::walk_dir_non_reparse_files(root, |_path, meta| {
        total = total.saturating_add(meta.len());
        Ok(std::ops::ControlFlow::Continue(()))
    })?;
    Ok(total)
}

/// Runs an external tool described by [`CommandSpec`] and surfaces combined diagnostics on failure.
pub(crate) fn run_command_spec(spec: &CommandSpec, label: &str) -> Result<(), CliError> {
    run_command_spec_with_env(spec, &[], label)
}

/// Runs an external tool described by [`CommandSpec`] with extra environment variables.
pub(crate) fn run_command_spec_with_env(
    spec: &CommandSpec,
    extra_env: &[(&OsStr, &OsStr)],
    label: &str,
) -> Result<(), CliError> {
    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd.output().map_err(|err| {
        error_fmt(format_args!(
            "failed to invoke `{}` ({label}): {err}",
            spec.program
        ))
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(error_fmt(format_args!(
            "`{}` ({label}) failed with status {}:\n{}{}",
            spec.program,
            output.status,
            stderr.trim(),
            if stdout.trim().is_empty() {
                String::new()
            } else {
                format!("\n{}", stdout.trim())
            }
        )));
    }
    Ok(())
}