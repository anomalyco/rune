//! Windows desktop packaging: portable directory, deterministic `.zip`, self-extracting
//! `RNWINSETUP_V1` PE overlay installer (`win-setup`), MSIX (`AppxManifest.xml` + `makeappx`),
//! and cross-OS Authenticode signing (`signtool`, `osslsigncode`, `jsign`, `WINDOWS_SIGN_CMD`).

pub mod msix;
pub mod setup;
pub mod sign;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::archive::{collect_dir_entries, copy_path_recursive, write_bundle_zip};
use crate::bundle::config::ResolvedBundleConfig;
use crate::bundle::macos::icon_composer_stem;
use crate::bundle::pipeline::run_command_spec;
use crate::bundle::{BundleFormat, BundleTargetOs};

pub use msix::{
    DEFAULT_MSIX_ICON_PNG, build_makeappx_command, planned_appinstaller_path, render_appinstaller,
    render_appx_manifest, resolve_msix_version, semver_to_msix_version, stage_msix_dir,
    validate_appinstaller_url, write_appinstaller,
};
pub use setup::{
    MAX_OVERLAY_PAYLOAD_BYTES, MAX_SETUP_META_BYTES, MAX_SETUP_ZIP_ENTRIES,
    MAX_SETUP_ZIP_ENTRY_BYTES, MAX_SETUP_ZIP_TOTAL_BYTES, OVERLAY_FOOTER_SIZE, OVERLAY_MAGIC,
    OverlayFooter, ParsedSetupOverlay, PeLayout, WIN_INSTALL_MARKER, append_setup_overlay,
    build_setup_meta_json, build_win_setup, build_win_setup_archive, has_win_install_marker,
    parse_pe_layout_reader, read_setup_overlay, strip_pe_cert_table,
    validate_overlay_payload_len, validate_setup_archive_limits,
};
pub use sign::{
    WindowsSignMethod, WindowsSignTool, build_custom_sign_command, build_jsign_command,
    build_osslsigncode_command, build_signtool_command, collect_win_dir_sign_targets,
    collect_win_dir_sign_targets_with_excludes,
    parse_command_template, resolve_windows_sign_method, resolve_windows_sign_tool,
    sign_windows_file, staged_unsigned_path,
};

/// Output produced by [`package_windows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsOutcome {
    pub artifacts: Vec<(BundleFormat, PathBuf)>,
    pub signed: bool,
}

pub(crate) fn windows_exe_name(bin: &str) -> String {
    if bin.to_ascii_lowercase().ends_with(".exe") {
        bin.to_string()
    } else {
        format!("{bin}.exe")
    }
}

pub(crate) fn windows_icon_file(cfg: &ResolvedBundleConfig) -> Option<&Path> {
    cfg.icon
        .as_deref()
        .filter(|path| icon_composer_stem(path).is_none())
}

/// Returns the planned output path for a Windows bundle format.
pub fn planned_output_path(cfg: &ResolvedBundleConfig, fmt: BundleFormat) -> PathBuf {
    let stem = cfg.artifact_stem();
    match fmt {
        BundleFormat::WinDir => cfg.out_dir.join(format!("{stem}-windows-{}", cfg.arch)),
        BundleFormat::WinZip => cfg.out_dir.join(format!("{stem}-windows-{}.zip", cfg.arch)),
        BundleFormat::WinSetup => {
            cfg.out_dir.join(format!("{stem}-windows-{}-setup.exe", cfg.arch))
        }
        BundleFormat::Msix => cfg.out_dir.join(format!("{stem}-windows-{}.msix", cfg.arch)),
        _ => cfg.out_dir.join(stem),
    }
}

/// Assembles `<out_dir>/<stem>-windows-<arch>/` with executable, icon, and resources.
pub fn assemble_win_dir(cfg: &ResolvedBundleConfig, binary: &Path) -> Result<PathBuf, CliError> {
    let dir = planned_output_path(cfg, BundleFormat::WinDir);
    if dir.exists() {
        fs::remove_dir_all(&dir)
            .map_err(|err| error_fmt(format_args!("failed to clean {}: {err}", dir.display())))?;
    }
    fs::create_dir_all(&dir)
        .map_err(|err| error_fmt(format_args!("failed to create {}: {err}", dir.display())))?;

    let exe_dst = dir.join(windows_exe_name(&cfg.bin));
    fs::copy(binary, &exe_dst).map_err(|err| {
        error_fmt(format_args!(
            "failed to copy binary {} -> {}: {err}",
            binary.display(),
            exe_dst.display()
        ))
    })?;

    if let Some(icon) = windows_icon_file(cfg)
        && let Some(file_name) = icon.file_name()
    {
        copy_path_recursive(icon, &dir.join("Assets").join(file_name))?;
    }
    for res in &cfg.resources {
        copy_path_recursive(&res.src, &dir.join(&res.dst))?;
    }
    Ok(dir)
}

/// Packs `<stem>-windows-<arch>/` into a deterministic pure-Rust `.zip`.
pub fn build_win_zip(cfg: &ResolvedBundleConfig, win_dir: &Path) -> Result<PathBuf, CliError> {
    let zip_path = planned_output_path(cfg, BundleFormat::WinZip);
    let prefix = format!("{}-windows-{}", cfg.artifact_stem(), cfg.arch);
    let mut exec_paths = BTreeSet::new();
    exec_paths.insert(windows_exe_name(&cfg.bin));
    let entries = collect_dir_entries(win_dir, &prefix, &exec_paths)?;
    let bytes = write_bundle_zip(&entries)?;
    fs::write(&zip_path, bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", zip_path.display())))?;
    Ok(zip_path)
}

/// Executes Windows packaging (portable dir, deterministic `.zip`, self-extracting `win-setup`
/// with two-stage signing, and optional MSIX + Authenticode signing).
pub fn package_windows(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
) -> Result<WindowsOutcome, CliError> {
    package_windows_with_options(cfg, binary, host_os, None)
}

/// Executes Windows packaging with an optional `--appinstaller-url` used to write a companion
/// `.appinstaller` XML file beside the `.msix` artifact.
pub fn package_windows_with_options(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
    appinstaller_url: Option<&str>,
) -> Result<WindowsOutcome, CliError> {
    if cfg.formats.contains(&BundleFormat::Msix)
        && let Some(url) = appinstaller_url
    {
        validate_appinstaller_url(url)?;
    }
    let sign_tool = resolve_windows_sign_tool(cfg)?;
    let sign_method = resolve_windows_sign_method(cfg)?;
    let pfx_pass = cfg.env.windows_sign_pfx_pass.as_deref();

    // Stage 1: assemble portable directory and sign inner `<exe>` plus any `.dll`s first.
    let win_dir = assemble_win_dir(cfg, binary)?;
    let exe_name = windows_exe_name(&cfg.bin);
    let mut signed = false;
    if let Some(method) = &sign_method {
        for target in collect_win_dir_sign_targets_with_excludes(
            &win_dir,
            &exe_name,
            &cfg.signing.sign_exclude,
        )? {
            sign_windows_file(&target, method, sign_tool, pfx_pass, host_os)?;
        }
        signed = true;
    }

    let mut artifacts = Vec::new();
    if cfg.formats.contains(&BundleFormat::WinDir) {
        artifacts.push((BundleFormat::WinDir, win_dir.clone()));
    }
    if cfg.formats.contains(&BundleFormat::WinZip) {
        artifacts.push((BundleFormat::WinZip, build_win_zip(cfg, &win_dir)?));
    }
    if cfg.formats.contains(&BundleFormat::WinSetup) {
        // Stage 2: pack signed `win_dir`, attach `RNWINSETUP_V1` overlay onto a stripped fresh
        // launcher copy, and sign the final `<stem>-windows-<arch>-setup.exe`.
        let setup_path = build_win_setup(cfg, &win_dir, binary)?;
        if let Some(method) = &sign_method {
            sign_windows_file(&setup_path, method, sign_tool, pfx_pass, host_os)?;
            signed = true;
        }
        artifacts.push((BundleFormat::WinSetup, setup_path));
    }
    if cfg.formats.contains(&BundleFormat::Msix) {
        if host_os != BundleTargetOs::Windows {
            return Err(CliError::new(
                "building `.msix` packages requires a Windows host with `makeappx`",
            ));
        }
        let staging = cfg.out_dir.join(format!("{}-msix-staging", cfg.artifact_stem()));
        stage_msix_dir(cfg, &win_dir, &staging)?;
        let msix_path = planned_output_path(cfg, BundleFormat::Msix);
        run_command_spec(&build_makeappx_command(&staging, &msix_path), "makeappx")?;
        if let Some(method) = &sign_method {
            sign_windows_file(&msix_path, method, sign_tool, pfx_pass, host_os)?;
            signed = true;
        }
        if let Some(url) = appinstaller_url {
            write_appinstaller(cfg, url)?;
        }
        fs::remove_dir_all(&staging).ok();
        artifacts.push((BundleFormat::Msix, msix_path));
    }
    if !cfg.formats.contains(&BundleFormat::WinDir) {
        fs::remove_dir_all(&win_dir).ok();
    }

    Ok(WindowsOutcome { artifacts, signed })
}
