//! Windows MSIX manifest generation (`AppxManifest.xml`), SemVer -> 4-part MSIX version mapping,
//! staging directory preparation, and `makeappx` command builder.

use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::archive::copy_path_recursive;
use crate::bundle::config::{
    CAMERA_USAGE_KEY, MIC_USAGE_KEY, ResolvedBundleConfig, validate_xml_text,
};
use crate::bundle::macos::escape_xml;
use crate::bundle::CommandSpec;

use super::{windows_exe_name, windows_icon_file};

/// Minimal valid 1×1 transparent RGBA PNG staged as `Assets/AppIcon.png` when `--icon` is omitted.
pub const DEFAULT_MSIX_ICON_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x60, 0x00, 0x02, 0x00,
    0x00, 0x05, 0x00, 0x01, 0xe9, 0xfa, 0xdc, 0xd8, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// Extracts a human-readable display name from an MSIX publisher DN (e.g. `CN=Acme Corp, O=Acme`
/// -> `Acme Corp`), falling back to the full string when not prefixed with `CN=`.
pub(super) fn publisher_display_name(publisher: &str) -> &str {
    publisher
        .strip_prefix("CN=")
        .and_then(|rest| rest.split(',').next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(publisher)
}

fn parse_semver_core(version: &str) -> Result<(u16, u16, u16, Option<&str>), CliError> {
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
    Ok((
        parse_u16(parts[0], "major")?,
        parse_u16(parts[1], "minor")?,
        parse_u16(parts[2], "patch")?,
        pre,
    ))
}

fn parse_four_part_msix(value: &str) -> Option<String> {
    let parts: Vec<&str> = value.trim().split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let a = parts[0].parse::<u16>().ok()?;
    let b = parts[1].parse::<u16>().ok()?;
    let c = parts[2].parse::<u16>().ok()?;
    let d = parts[3].parse::<u16>().ok()?;
    Some(format!("{a}.{b}.{c}.{d}"))
}

/// Converts SemVer `X.Y.Z[-pre.N][+build]` into MSIX 4-part version `X.Y.Z.R` such that
/// pre-releases (`0..=65534`) always sort strictly below the corresponding stable release (`65535`).
pub fn semver_to_msix_version(version: &str) -> Result<String, CliError> {
    let (major, minor, patch, pre) = parse_semver_core(version)?;
    let rev = match pre {
        None => u16::MAX,
        Some(pre_str) => {
            let numeric = pre_str
                .rsplit('.')
                .find(|seg| !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_digit()));
            match numeric {
                Some(digits) => digits
                    .parse::<u16>()
                    .map_err(|_| {
                        usage_fmt(format_args!(
                            "invalid MSIX prerelease revision '{digits}' in '{version}': expected 0..=65534"
                        ))
                    })?
                    .min(u16::MAX - 1),
                None => 0u16,
            }
        }
    };
    Ok(format!("{major}.{minor}.{patch}.{rev}"))
}

/// Resolves the 4-part MSIX version for `cfg`, honoring explicit `--build-version` overrides.
pub fn resolve_msix_version(cfg: &ResolvedBundleConfig) -> Result<String, CliError> {
    if cfg.build_version != cfg.version {
        if let Some(explicit) = parse_four_part_msix(&cfg.build_version) {
            return Ok(explicit);
        }
        if let Ok(rev) = cfg.build_version.trim().parse::<u16>() {
            let (major, minor, patch, _) = parse_semver_core(&cfg.version)?;
            return Ok(format!("{major}.{minor}.{patch}.{rev}"));
        }
        return semver_to_msix_version(&cfg.build_version);
    }
    semver_to_msix_version(&cfg.version)
}

fn sanitize_msix_identity_name(app_id: &str) -> String {
    let cleaned: String = app_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.len() >= 3 {
        cleaned
    } else {
        format!("Rune.{cleaned}")
    }
}

/// Renders a strict XML 1.0 `AppxManifest.xml` for Windows MSIX packaging.
pub fn render_appx_manifest(cfg: &ResolvedBundleConfig) -> Result<String, CliError> {
    let msix_ver = resolve_msix_version(cfg)?;
    let identity_name = sanitize_msix_identity_name(&cfg.app_id);
    let exe = windows_exe_name(&cfg.bin);
    validate_xml_text("name", &cfg.name)?;
    validate_xml_text("publisher", &cfg.publisher)?;
    validate_xml_text("executable", &exe)?;

    let pub_display = publisher_display_name(&cfg.publisher);
    let logo = windows_icon_file(cfg)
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

/// Stages an MSIX directory with `AppxManifest.xml` and a default `Assets/AppIcon.png`
/// when `--icon` is omitted so `makeappx` succeeds out of the box.
pub fn stage_msix_dir(
    cfg: &ResolvedBundleConfig,
    win_dir: &Path,
    staging: &Path,
) -> Result<(), CliError> {
    if staging.exists() {
        fs::remove_dir_all(staging).ok();
    }
    copy_path_recursive(win_dir, staging)?;
    if windows_icon_file(cfg).is_none() {
        let default_icon = staging.join("Assets").join("AppIcon.png");
        if !default_icon.is_file() {
            fs::create_dir_all(staging.join("Assets")).map_err(|err| {
                error_fmt(format_args!("failed to create MSIX Assets directory: {err}"))
            })?;
            fs::write(&default_icon, DEFAULT_MSIX_ICON_PNG).map_err(|err| {
                error_fmt(format_args!(
                    "failed to write default MSIX icon {}: {err}",
                    default_icon.display()
                ))
            })?;
        }
    }
    let manifest = render_appx_manifest(cfg)?;
    fs::write(staging.join("AppxManifest.xml"), manifest.as_bytes())
        .map_err(|err| error_fmt(format_args!("failed to write AppxManifest.xml: {err}")))?;
    Ok(())
}
