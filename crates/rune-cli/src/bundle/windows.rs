//! Windows portable directory, deterministic `.zip`, and MSIX packaging, strict XML
//! `AppxManifest.xml` generation, and testable command-spec builders for `makeappx` and `signtool`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::archive::{collect_dir_entries, copy_path_recursive, write_bundle_zip};
use crate::bundle::config::{
    CAMERA_USAGE_KEY, DEFAULT_TIMESTAMP_URL, MIC_USAGE_KEY, ResolvedBundleConfig, validate_xml_text,
};
use crate::bundle::macos::escape_xml;
use crate::bundle::pipeline::run_command_spec;
use crate::bundle::{BundleFormat, BundleTargetOs, CommandSpec};

/// Supported Windows Authenticode signing methods.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsSignMethod {
    Sha1Thumbprint {
        sha1: String,
        timestamp_url: String,
    },
    Pfx {
        pfx_path: PathBuf,
        has_password: bool,
        timestamp_url: String,
    },
    AzureTrustedSigning {
        dlib_path: PathBuf,
        dmdf_path: PathBuf,
        timestamp_url: String,
    },
}

/// Output produced by [`package_windows`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsOutcome {
    pub artifacts: Vec<(BundleFormat, PathBuf)>,
    pub signed: bool,
}

/// Converts SemVer `X.Y.Z[-pre.N][+build]` into MSIX 4-part version `X.Y.Z.N`.
pub fn semver_to_msix_version(version: &str) -> Result<String, CliError> {
    let no_build = version.split('+').next().unwrap_or(version).trim();
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (no_build, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return Err(usage_fmt(format_args!(
            "invalid SemVer '{version}' for MSIX version: expected X.Y.Z[-pre.N]"
        )));
    }
    let parse_u16 = |s: &str, label: &str| {
        s.parse::<u16>().map_err(|_| {
            usage_fmt(format_args!(
                "invalid MSIX {label} component '{s}' in '{version}': expected 0..=65535"
            ))
        })
    };
    let major = parse_u16(parts[0], "major")?;
    let minor = parse_u16(parts[1], "minor")?;
    let patch = parse_u16(parts[2], "patch")?;
    let rev = match pre {
        None => 0u16,
        Some(pre_str) => {
            let numeric = pre_str
                .rsplit('.')
                .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()));
            match numeric {
                Some(digits) => parse_u16(digits, "prerelease revision")?,
                None => 0u16,
            }
        }
    };
    Ok(format!("{major}.{minor}.{patch}.{rev}"))
}

fn windows_exe_name(bin: &str) -> String {
    if bin.to_ascii_lowercase().ends_with(".exe") {
        bin.to_string()
    } else {
        format!("{bin}.exe")
    }
}

fn sanitize_msix_identity_name(app_id: &str) -> String {
    let cleaned: String = app_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '-' })
        .collect();
    if cleaned.len() >= 3 { cleaned } else { format!("Rune.{cleaned}") }
}

/// Renders a strict XML 1.0 `AppxManifest.xml` for Windows MSIX packaging.
pub fn render_appx_manifest(cfg: &ResolvedBundleConfig) -> Result<String, CliError> {
    let msix_ver = semver_to_msix_version(&cfg.version)?;
    let identity_name = sanitize_msix_identity_name(&cfg.app_id);
    let exe = windows_exe_name(&cfg.bin);
    validate_xml_text("name", &cfg.name)?;
    validate_xml_text("publisher", &cfg.publisher)?;
    validate_xml_text("executable", &exe)?;

    let pub_display = cfg
        .publisher
        .strip_prefix("CN=")
        .and_then(|rest| rest.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cfg.publisher);
    let logo = cfg
        .icon
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .map(|f| format!("Assets\\{f}"))
        .unwrap_or_else(|| "Assets\\AppIcon.png".to_string());
    validate_xml_text("logo", &logo)?;

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
    out.push_str(
        "<Package xmlns=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10\" \
xmlns:uap=\"http://schemas.microsoft.com/appx/manifest/uap/windows10\" \
xmlns:rescap=\"http://schemas.microsoft.com/appx/manifest/foundation/windows10/restrictedcapabilities\" \
IgnorableNamespaces=\"uap rescap\">\n",
    );
    writeln!(
        out,
        "  <Identity Name=\"{}\" Publisher=\"{}\" Version=\"{}\" ProcessorArchitecture=\"{}\" />",
        escape_xml(&identity_name),
        escape_xml(&cfg.publisher),
        escape_xml(&msix_ver),
        cfg.arch.msix_arch()
    )
    .ok();
    out.push_str("  <Properties>\n");
    writeln!(out, "    <DisplayName>{}</DisplayName>", escape_xml(&cfg.name)).ok();
    writeln!(
        out,
        "    <PublisherDisplayName>{}</PublisherDisplayName>",
        escape_xml(pub_display)
    )
    .ok();
    writeln!(out, "    <Logo>{}</Logo>", escape_xml(&logo)).ok();
    out.push_str("  </Properties>\n");
    out.push_str("  <Dependencies>\n");
    out.push_str(
        "    <TargetDeviceFamily Name=\"Windows.Desktop\" MinVersion=\"10.0.19041.0\" MaxVersionTested=\"10.0.26100.0\" />\n",
    );
    out.push_str("  </Dependencies>\n");
    out.push_str("  <Resources>\n    <Resource Language=\"en-US\" />\n  </Resources>\n");
    out.push_str("  <Applications>\n");
    writeln!(
        out,
        "    <Application Id=\"App\" Executable=\"{}\" EntryPoint=\"Windows.FullTrustApplication\">",
        escape_xml(&exe)
    )
    .ok();
    writeln!(
        out,
        "      <uap:VisualElements DisplayName=\"{}\" Description=\"{}\" BackgroundColor=\"transparent\" Square150x150Logo=\"{}\" Square44x44Logo=\"{}\" />",
        escape_xml(&cfg.name),
        escape_xml(&cfg.name),
        escape_xml(&logo),
        escape_xml(&logo)
    )
    .ok();

    if !cfg.schemes.is_empty() || !cfg.file_types.is_empty() {
        out.push_str("      <Extensions>\n");
        for scheme in &cfg.schemes {
            writeln!(
                out,
                "        <uap:Extension Category=\"windows.protocol\">\n          <uap:Protocol Name=\"{}\" />\n        </uap:Extension>",
                escape_xml(scheme)
            )
            .ok();
        }
        if !cfg.file_types.is_empty() {
            out.push_str("        <uap:Extension Category=\"windows.fileTypeAssociation\">\n");
            out.push_str("          <uap:FileTypeAssociation Name=\"files\">\n");
            out.push_str("            <uap:SupportedFileTypes>\n");
            for ft in &cfg.file_types {
                writeln!(
                    out,
                    "              <uap:FileType ContentType=\"{}\">.{}</uap:FileType>",
                    escape_xml(&ft.mime),
                    escape_xml(&ft.ext)
                )
                .ok();
            }
            out.push_str("            </uap:SupportedFileTypes>\n");
            out.push_str("          </uap:FileTypeAssociation>\n");
            out.push_str("        </uap:Extension>\n");
        }
        out.push_str("      </Extensions>\n");
    }

    out.push_str("    </Application>\n  </Applications>\n");
    out.push_str("  <Capabilities>\n");
    out.push_str("    <rescap:Capability Name=\"runFullTrust\" />\n");
    if cfg.usage_descriptions.contains_key(MIC_USAGE_KEY) {
        out.push_str("    <DeviceCapability Name=\"microphone\" />\n");
    }
    if cfg.usage_descriptions.contains_key(CAMERA_USAGE_KEY) {
        out.push_str("    <DeviceCapability Name=\"webcam\" />\n");
    }
    out.push_str("  </Capabilities>\n</Package>\n");
    Ok(out)
}

/// Resolves Windows Authenticode signing method from environment variables / CLI flags.
pub fn resolve_windows_sign_method(
    cfg: &ResolvedBundleConfig,
) -> Result<Option<WindowsSignMethod>, CliError> {
    let ts = cfg
        .env
        .windows_sign_timestamp_url
        .clone()
        .unwrap_or_else(|| DEFAULT_TIMESTAMP_URL.to_string());

    if let (Some(dlib), Some(dmdf)) = (&cfg.env.windows_sign_dlib, &cfg.env.windows_sign_dmdf) {
        return Ok(Some(WindowsSignMethod::AzureTrustedSigning {
            dlib_path: dlib.clone(),
            dmdf_path: dmdf.clone(),
            timestamp_url: ts,
        }));
    }
    if cfg.env.windows_sign_dlib.is_some() || cfg.env.windows_sign_dmdf.is_some() {
        return Err(CliError::new(
            "Azure Trusted Signing requires both `WINDOWS_SIGN_DLIB` and `WINDOWS_SIGN_DMDF`",
        ));
    }
    if let Some(sha1) = cfg
        .env
        .windows_sign_sha1
        .clone()
        .or_else(|| cfg.sign_identity.clone().filter(|s| s != "-"))
    {
        return Ok(Some(WindowsSignMethod::Sha1Thumbprint {
            sha1,
            timestamp_url: ts,
        }));
    }
    if let Some(pfx_path) = &cfg.env.windows_sign_pfx {
        return Ok(Some(WindowsSignMethod::Pfx {
            pfx_path: pfx_path.clone(),
            has_password: cfg.env.windows_sign_pfx_pass.is_some(),
            timestamp_url: ts,
        }));
    }
    if cfg.sign {
        return Err(CliError::new(
            "`--sign` on Windows requires `WINDOWS_SIGN_SHA1`, `WINDOWS_SIGN_PFX`, or `WINDOWS_SIGN_DLIB` + `WINDOWS_SIGN_DMDF`",
        ));
    }
    Ok(None)
}

/// Builds the `makeappx pack` command spec for an MSIX staging directory.
pub fn build_makeappx_command(staging_dir: &Path, msix_path: &Path) -> CommandSpec {
    CommandSpec::new(
        "makeappx",
        vec![
            "pack".to_string(),
            "/d".to_string(),
            staging_dir.to_string_lossy().into_owned(),
            "/p".to_string(),
            msix_path.to_string_lossy().into_owned(),
            "/o".to_string(),
        ],
    )
}

/// Builds the `signtool sign` command spec for SHA1 thumbprint, PFX, or Azure Trusted Signing.
pub fn build_signtool_command(
    target_path: &Path,
    method: &WindowsSignMethod,
    pfx_password: Option<&str>,
) -> CommandSpec {
    let mut args = vec!["sign".to_string(), "/fd".to_string(), "SHA256".to_string()];
    match method {
        WindowsSignMethod::Sha1Thumbprint {
            sha1,
            timestamp_url,
        } => {
            args.extend([
                "/sha1".to_string(),
                sha1.clone(),
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
            ]);
        }
        WindowsSignMethod::Pfx {
            pfx_path,
            timestamp_url,
            ..
        } => {
            args.extend(["/f".to_string(), pfx_path.to_string_lossy().into_owned()]);
            if let Some(pass) = pfx_password.filter(|s| !s.is_empty()) {
                args.extend(["/p".to_string(), pass.to_string()]);
            }
            args.extend([
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
            ]);
        }
        WindowsSignMethod::AzureTrustedSigning {
            dlib_path,
            dmdf_path,
            timestamp_url,
        } => {
            args.extend([
                "/v".to_string(),
                "/tr".to_string(),
                timestamp_url.clone(),
                "/td".to_string(),
                "SHA256".to_string(),
                "/dlib".to_string(),
                dlib_path.to_string_lossy().into_owned(),
                "/dmdf".to_string(),
                dmdf_path.to_string_lossy().into_owned(),
            ]);
        }
    }
    args.push(target_path.to_string_lossy().into_owned());
    CommandSpec::new("signtool", args)
}

/// Returns the planned output path for a Windows bundle format.
pub fn planned_output_path(cfg: &ResolvedBundleConfig, fmt: BundleFormat) -> PathBuf {
    let stem = cfg.artifact_stem();
    match fmt {
        BundleFormat::WinDir => cfg.out_dir.join(format!("{stem}-windows-{}", cfg.arch)),
        BundleFormat::WinZip => cfg.out_dir.join(format!("{stem}-windows-{}.zip", cfg.arch)),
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

    if let Some(icon) = &cfg.icon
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

/// Executes Windows packaging (portable dir, deterministic zip, optional MSIX + Authenticode signing).
pub fn package_windows(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
) -> Result<WindowsOutcome, CliError> {
    let sign_method = resolve_windows_sign_method(cfg)?;
    let win_dir = assemble_win_dir(cfg, binary)?;
    let exe_in_dir = win_dir.join(windows_exe_name(&cfg.bin));

    let mut signed = false;
    if let Some(method) = &sign_method {
        if host_os != BundleTargetOs::Windows {
            return Err(CliError::new(
                "Windows Authenticode signing requires a Windows host with `signtool`",
            ));
        }
        let spec = build_signtool_command(
            &exe_in_dir,
            method,
            cfg.env.windows_sign_pfx_pass.as_deref(),
        );
        run_command_spec(&spec, "signtool")?;
        signed = true;
    }

    let mut artifacts = Vec::new();
    if cfg.formats.contains(&BundleFormat::WinDir) {
        artifacts.push((BundleFormat::WinDir, win_dir.clone()));
    }
    if cfg.formats.contains(&BundleFormat::WinZip) {
        artifacts.push((BundleFormat::WinZip, build_win_zip(cfg, &win_dir)?));
    }
    if cfg.formats.contains(&BundleFormat::Msix) {
        if host_os != BundleTargetOs::Windows {
            return Err(CliError::new(
                "building `.msix` packages requires a Windows host with `makeappx`",
            ));
        }
        let staging = cfg.out_dir.join(format!("{}-msix-staging", cfg.artifact_stem()));
        if staging.exists() {
            fs::remove_dir_all(&staging).ok();
        }
        copy_path_recursive(&win_dir, &staging)?;
        let manifest = render_appx_manifest(cfg)?;
        fs::write(staging.join("AppxManifest.xml"), manifest.as_bytes())
            .map_err(|err| error_fmt(format_args!("failed to write AppxManifest.xml: {err}")))?;
        let msix_path = planned_output_path(cfg, BundleFormat::Msix);
        run_command_spec(&build_makeappx_command(&staging, &msix_path), "makeappx")?;
        if let Some(method) = &sign_method {
            let spec = build_signtool_command(
                &msix_path,
                method,
                cfg.env.windows_sign_pfx_pass.as_deref(),
            );
            run_command_spec(&spec, "signtool")?;
            signed = true;
        }
        fs::remove_dir_all(&staging).ok();
        artifacts.push((BundleFormat::Msix, msix_path));
    }
    if !cfg.formats.contains(&BundleFormat::WinDir) {
        fs::remove_dir_all(&win_dir).ok();
    }

    Ok(WindowsOutcome { artifacts, signed })
}