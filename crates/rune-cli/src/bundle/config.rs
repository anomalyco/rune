//! Configuration loading, precedence merging, virtual workspace `-p` resolution, secret-key
//! rejection, and input validation for `rune bundle`:
//! defaults < `Cargo.toml` `[package.metadata.rune.bundle]` < `rune.toml` `[bundle]` < env < CLI.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rune_toml::Value;

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::{BundleArch, BundleArgs, BundleFormat, BundleTargetOs};
use crate::bundle::workspace::{default_bundle_out_dir, resolve_workspace_member_manifest};
use crate::config::{find_manifest, load_crate_meta, parse_toml};

pub const DEFAULT_MIN_MACOS: &str = "13.0";
pub const DEFAULT_PUBLISHER: &str = "CN=Rune";
pub const DEFAULT_TIMESTAMP_URL: &str = "http://timestamp.digicert.com";
pub const MIC_USAGE_KEY: &str = "NSMicrophoneUsageDescription";
pub const CAMERA_USAGE_KEY: &str = "NSCameraUsageDescription";

const FORBIDDEN_SECRET_PATTERNS: &[&str] = &["password", "secret", "notary_key", "pfx_pass", "private_key", "passphrase"];

/// An extra file or directory resource staged into a bundle at a validated relative destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceEntry {
    pub src: PathBuf,
    pub dst: String,
}

/// A file-type / document association registered in OS manifests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTypeAssoc {
    pub ext: String,
    pub mime: String,
    pub uti: Option<String>,
    pub role: String,
}

/// Credential and signing overrides sourced exclusively from environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleEnv {
    pub apple_sign_identity: Option<String>,
    pub apple_notary_profile: Option<String>,
    pub apple_notary_key: Option<PathBuf>,
    pub apple_notary_key_id: Option<String>,
    pub apple_notary_issuer_id: Option<String>,
    pub windows_sign_sha1: Option<String>,
    pub windows_sign_pfx: Option<PathBuf>,
    pub windows_sign_pfx_pass: Option<String>,
    pub windows_sign_dlib: Option<PathBuf>,
    pub windows_sign_dmdf: Option<PathBuf>,
    pub windows_sign_timestamp_url: Option<String>,
    pub windows_sign_tool: Option<String>,
    pub windows_sign_cmd: Option<String>,
    pub windows_publisher: Option<String>,
}

impl BundleEnv {
    pub fn from_env() -> Self {
        Self {
            apple_sign_identity: env_str("APPLE_SIGN_IDENTITY").or_else(|| env_str("RUNE_BUNDLE_SIGN_IDENTITY")),
            apple_notary_profile: env_str("APPLE_NOTARY_PROFILE"),
            apple_notary_key: env_path("APPLE_NOTARY_KEY"),
            apple_notary_key_id: env_str("APPLE_NOTARY_KEY_ID"),
            apple_notary_issuer_id: env_str("APPLE_NOTARY_ISSUER_ID"),
            windows_sign_sha1: env_str("WINDOWS_SIGN_SHA1").or_else(|| env_str("RUNE_WINDOWS_SIGN_SHA1")),
            windows_sign_pfx: env_path("WINDOWS_SIGN_PFX").or_else(|| env_path("RUNE_WINDOWS_SIGN_PFX")),
            windows_sign_pfx_pass: env_str("WINDOWS_SIGN_PFX_PASS").or_else(|| env_str("RUNE_WINDOWS_SIGN_PFX_PASS")),
            windows_sign_dlib: env_path("WINDOWS_SIGN_DLIB"),
            windows_sign_dmdf: env_path("WINDOWS_SIGN_DMDF"),
            windows_sign_timestamp_url: env_str("WINDOWS_SIGN_TIMESTAMP_URL"),
            windows_sign_tool: env_str("WINDOWS_SIGN_TOOL").or_else(|| env_str("RUNE_WINDOWS_SIGN_TOOL")),
            windows_sign_cmd: env_str("WINDOWS_SIGN_CMD").or_else(|| env_str("RUNE_WINDOWS_SIGN_CMD")),
            windows_publisher: env_str("RUNE_WINDOWS_PUBLISHER"),
        }
    }
}

/// Settings loaded from `Cargo.toml` `[package.metadata.rune.bundle]` or `rune.toml` `[bundle]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileBundleConfig {
    pub package: Option<String>,
    pub bin: Option<String>,
    pub features: Option<Vec<String>>,
    pub no_default_features: Option<bool>,
    pub target: Option<String>,
    pub debug: Option<bool>,
    pub out_dir: Option<PathBuf>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub version: Option<String>,
    pub build_version: Option<String>,
    pub icon: Option<PathBuf>,
    pub resources: Option<Vec<ResourceEntry>>,
    pub schemes: Option<Vec<String>>,
    pub file_types: Option<Vec<FileTypeAssoc>>,
    pub category: Option<String>,
    pub copyright: Option<String>,
    pub min_macos: Option<String>,
    pub entitlements: Option<PathBuf>,
    pub signing: crate::bundle::nested_sign::FileNestedSignConfig,
    pub dmg: crate::bundle::dmg::FileDmgConfig,
    pub linux: crate::bundle::linux::FileLinuxConfig,
    pub privileged_updater: crate::bundle::privileged_updater::FilePrivilegedUpdaterConfig,
    pub usage_descriptions: BTreeMap<String, String>,
    pub mic: Option<bool>,
    pub camera: Option<bool>,
    pub formats: Option<Vec<BundleFormat>>,
    pub sign_identity: Option<String>,
    pub notarize: Option<bool>,
    pub sign: Option<bool>,
    pub publisher: Option<String>,
    pub shortcut_basename: Option<String>,
}

/// Fully resolved and validated configuration for one `rune bundle` execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBundleConfig {
    pub manifest_path: Option<PathBuf>,
    pub crate_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub package: String,
    pub bin: String,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub debug: bool,
    pub target_triple: Option<String>,
    pub target_os: BundleTargetOs,
    pub arch: BundleArch,
    pub target_dir: Option<PathBuf>,
    pub bin_path: Option<PathBuf>,
    pub out_dir: PathBuf,
    pub name: String,
    pub app_id: String,
    pub version: String,
    pub build_version: String,
    pub icon: Option<PathBuf>,
    pub resources: Vec<ResourceEntry>,
    pub schemes: Vec<String>,
    pub file_types: Vec<FileTypeAssoc>,
    pub category: Option<String>,
    pub copyright: Option<String>,
    pub min_macos: String,
    pub entitlements: Option<PathBuf>,
    pub signing: crate::bundle::nested_sign::NestedSignConfig,
    pub dmg: crate::bundle::dmg::DmgConfig,
    pub linux: crate::bundle::linux::LinuxBundleConfig,
    pub privileged_updater: Option<crate::bundle::privileged_updater::PrivilegedUpdaterConfig>,
    pub allow_unsigned_privileged_updater: bool,
    pub usage_descriptions: BTreeMap<String, String>,
    pub formats: Vec<BundleFormat>,
    pub sign_identity: Option<String>,
    pub notarize: bool,
    pub sign: bool,
    pub publisher: String,
    pub shortcut_basename: Option<String>,
    pub env: BundleEnv,
    pub dry_run: bool,
    pub json: bool,
}

impl ResolvedBundleConfig {
    /// Deterministic stem used for archives and `<stem>.bundle.json`.
    pub fn artifact_stem(&self) -> String {
        sanitize_file_stem(&self.bin)
    }

    /// Canonical target string written to the bundle receipt.
    pub fn target_label(&self) -> String {
        match &self.target_triple {
            Some(triple) => triple.clone(),
            None => format!("{}-{}", self.target_os.as_str(), self.arch.as_str()),
        }
    }
}

/// Resolves effective `rune bundle` configuration using the live process environment.
pub fn resolve_bundle_config(args: &BundleArgs, cwd: &Path) -> Result<ResolvedBundleConfig, CliError> {
    resolve_bundle_config_inner(args, cwd, &BundleEnv::from_env(), true)
}

/// Resolves effective `rune bundle` configuration with an injected [`BundleEnv`].
pub fn resolve_bundle_config_with_env(
    args: &BundleArgs,
    cwd: &Path,
    env: &BundleEnv,
) -> Result<ResolvedBundleConfig, CliError> {
    resolve_bundle_config_inner(args, cwd, env, false)
}

fn resolve_bundle_config_inner(
    args: &BundleArgs,
    cwd: &Path,
    env: &BundleEnv,
    live_target: bool,
) -> Result<ResolvedBundleConfig, CliError> {
    let (manifest_path, crate_dir, workspace_root, meta_pkg, meta_ver) =
        load_project_context(args, cwd)?;

    let mut merged = match &manifest_path {
        Some(mp) => load_cargo_bundle_metadata(mp, &crate_dir)?,
        None => FileBundleConfig::default(),
    };
    if let Some(rune_cfg) = load_rune_toml_bundle(&crate_dir, &workspace_root)? {
        apply_overlay(&mut merged, rune_cfg);
    }

    let bin_path = args.bin_path.as_deref().map(|p| resolve_relative(cwd, p));
    let inferred_bin = bin_path
        .as_deref()
        .and_then(Path::file_stem)
        .and_then(|s| s.to_str())
        .map(ToString::to_string);

    let package = args
        .package
        .clone()
        .or(merged.package)
        .or(meta_pkg)
        .or_else(|| inferred_bin.clone())
        .unwrap_or_else(|| "rune-app".to_string());
    let bin = args
        .bin
        .clone()
        .or(merged.bin)
        .or(inferred_bin)
        .unwrap_or_else(|| package.clone());

    let mut features = merged.features.unwrap_or_default();
    for feat in &args.features {
        if !features.contains(feat) {
            features.push(feat.clone());
        }
    }

    let target_triple = args.target.clone().or(merged.target);
    let (target_os, arch) = match target_triple.as_deref() {
        Some(triple) => (
            BundleTargetOs::from_rust_target(triple)?,
            BundleArch::from_rust_target(triple)?,
        ),
        None => (BundleTargetOs::current()?, BundleArch::current()?),
    };

    let target_dir = args.target_dir.as_deref().map(|p| resolve_relative(cwd, p));
    let out_dir = args.out_dir.as_deref().map(|p| resolve_relative(cwd, p)).or(merged.out_dir)
        .unwrap_or_else(|| {
            default_bundle_out_dir(target_dir.as_deref(), manifest_path.as_deref(), &workspace_root, cwd, live_target)
        });

    let name = args.name.clone().or(merged.name).unwrap_or_else(|| package.clone());
    let app_id = args.id.clone().or(merged.id).unwrap_or_else(|| default_bundle_id(&package));
    let version = args.version.clone().or(merged.version).or(meta_ver).unwrap_or_else(|| "0.1.0".to_string());
    let build_version = args.build_version.clone().or(merged.build_version).unwrap_or_else(|| version.clone());

    let mut resources = merged.resources.unwrap_or_default();
    for raw in &args.resources {
        resources.push(parse_resource_spec(raw, cwd)?);
    }
    let mut schemes = merged.schemes.unwrap_or_default();
    for scheme in &args.schemes {
        let lower = scheme.trim().to_ascii_lowercase();
        if !schemes.contains(&lower) {
            schemes.push(lower);
        }
    }
    let mut file_types = merged.file_types.unwrap_or_default();
    for raw in &args.file_types {
        file_types.push(parse_file_type_spec(raw)?);
    }

    let mut usage_descriptions = merged.usage_descriptions;
    if merged.mic.unwrap_or(false) && !usage_descriptions.contains_key(MIC_USAGE_KEY) {
        usage_descriptions.insert(MIC_USAGE_KEY.to_string(), format!("{name} requires microphone access."));
    }
    if merged.camera.unwrap_or(false) && !usage_descriptions.contains_key(CAMERA_USAGE_KEY) {
        usage_descriptions.insert(CAMERA_USAGE_KEY.to_string(), format!("{name} requires camera access."));
    }
    if let Some(desc) = &args.mic {
        let text = if desc.trim().is_empty() { format!("{name} requires microphone access.") } else { desc.trim().to_string() };
        usage_descriptions.insert(MIC_USAGE_KEY.to_string(), text);
    }
    if let Some(desc) = &args.camera {
        let text = if desc.trim().is_empty() { format!("{name} requires camera access.") } else { desc.trim().to_string() };
        usage_descriptions.insert(CAMERA_USAGE_KEY.to_string(), text);
    }
    for (k, v) in &args.usage {
        usage_descriptions.insert(k.clone(), v.clone());
    }

    let formats = if !args.formats.is_empty() {
        args.formats.clone()
    } else if let Some(cfg_fmts) = merged.formats {
        cfg_fmts
    } else {
        BundleFormat::defaults_for(target_os)
    };

    let priv_bin = args.privileged_updater_bin_path.as_deref().map(|p| resolve_relative(cwd, p));
    let privileged_updater = merged.privileged_updater.resolve(&bin, &app_id, priv_bin)?;
    let resolved = ResolvedBundleConfig {
        manifest_path,
        crate_dir,
        workspace_root,
        package,
        bin,
        features,
        no_default_features: args.no_default_features || merged.no_default_features.unwrap_or(false),
        debug: args.debug || merged.debug.unwrap_or(false),
        target_triple,
        target_os,
        arch,
        target_dir,
        bin_path,
        out_dir,
        name,
        app_id,
        version,
        build_version,
        icon: args.icon.as_deref().map(|p| resolve_relative(cwd, p)).or(merged.icon),
        resources,
        schemes,
        file_types,
        category: args.category.clone().or(merged.category),
        copyright: args.copyright.clone().or(merged.copyright),
        min_macos: args.min_macos.clone().or(merged.min_macos).unwrap_or_else(|| DEFAULT_MIN_MACOS.to_string()),
        entitlements: args.entitlements.as_deref().map(|p| resolve_relative(cwd, p)).or(merged.entitlements),
        signing: merged.signing.resolve(),
        dmg: merged.dmg.resolve(),
        linux: merged.linux.resolve()?,
        privileged_updater,
        allow_unsigned_privileged_updater: args.allow_unsigned_privileged_updater,
        usage_descriptions,
        formats,
        sign_identity: args.sign_identity.clone().or_else(|| env.apple_sign_identity.clone()).or(merged.sign_identity),
        notarize: args.notarize || merged.notarize.unwrap_or(false),
        sign: args.sign || merged.sign.unwrap_or(false),
        publisher: args.publisher.clone().or_else(|| env.windows_publisher.clone())
            .or(merged.publisher).unwrap_or_else(|| DEFAULT_PUBLISHER.to_string()),
        shortcut_basename: args.shortcut_basename.clone().or(merged.shortcut_basename),
        env: env.clone(),
        dry_run: args.dry_run,
        json: args.json,
    };

    validate_resolved_config(&resolved)?;
    Ok(resolved)
}

fn load_project_context(
    args: &BundleArgs,
    cwd: &Path,
) -> Result<(Option<PathBuf>, PathBuf, PathBuf, Option<String>, Option<String>), CliError> {
    let manifest_opt = match find_manifest(args.manifest_path.as_deref(), cwd) {
        Ok(path) => Some(path),
        Err(_) if args.manifest_path.is_none() && args.bin_path.is_some() => None,
        Err(err) => return Err(err),
    };
    let Some(initial_manifest) = manifest_opt else {
        return Ok((None, cwd.to_path_buf(), cwd.to_path_buf(), None, None));
    };

    let allow_standalone = args.bin_path.is_some() && args.manifest_path.is_none();
    let Some(member_manifest) =
        resolve_workspace_member_manifest(&initial_manifest, args.package.as_deref(), allow_standalone)?
    else {
        let dir = initial_manifest.parent().unwrap_or(cwd).to_path_buf();
        return Ok((None, dir.clone(), dir, None, None));
    };

    let meta = load_crate_meta(&member_manifest)?;
    Ok((
        Some(meta.manifest_path),
        meta.crate_dir,
        meta.workspace_root,
        Some(meta.package_name),
        meta.package_version,
    ))
}

fn validate_resolved_config(cfg: &ResolvedBundleConfig) -> Result<(), CliError> {
    validate_single_line_text("name", &cfg.name)?;
    if cfg.name.contains('/') || cfg.name.contains('\\') || cfg.name.contains("..") {
        return Err(usage_fmt(format_args!(
            "invalid display name '{}': must not contain path separators or `..`",
            cfg.name
        )));
    }
    validate_executable_name(&cfg.bin)?;
    validate_bundle_id(&cfg.app_id)?;
    validate_single_line_text("version", &cfg.version)?;
    validate_single_line_text("build-version", &cfg.build_version)?;
    validate_single_line_text("min-macos", &cfg.min_macos)?;
    validate_single_line_text("publisher", &cfg.publisher)?;
    if let Some(sb) = &cfg.shortcut_basename {
        validate_single_line_text("shortcut-basename", sb)?;
        if sb.contains('/') || sb.contains('\\') || sb.contains("..") {
            return Err(usage_fmt(format_args!("invalid shortcut-basename '{sb}': must not contain path separators or `..`")));
        }
    }
    if let Some(cat) = &cfg.category {
        validate_single_line_text("category", cat)?;
    }
    if let Some(copy) = &cfg.copyright {
        validate_single_line_text("copyright", copy)?;
    }
    for scheme in &cfg.schemes {
        validate_url_scheme(scheme)?;
    }
    for ft in &cfg.file_types {
        validate_file_type(ft)?;
    }
    for res in &cfg.resources {
        validate_relative_resource_path(&res.dst)?;
    }
    for (k, v) in &cfg.usage_descriptions {
        validate_single_line_text("usage key", k)?;
        validate_xml_text("usage description", v)?;
    }
    if cfg.formats.is_empty() {
        return Err(CliError::usage("at least one bundle format is required"));
    }
    for fmt in &cfg.formats {
        if fmt.target_os() != cfg.target_os {
            return Err(usage_fmt(format_args!(
                "format `{}` targets {}, which does not match target OS {}",
                fmt.as_str(),
                fmt.target_os(),
                cfg.target_os
            )));
        }
    }
    Ok(())
}

/// Validates a reverse-DNS bundle identifier (e.g. `com.example.my-app`).
pub fn validate_bundle_id(id: &str) -> Result<(), CliError> {
    validate_single_line_text("id", id)?;
    let labels: Vec<&str> = id.split('.').collect();
    if labels.len() < 2 {
        return Err(usage_fmt(format_args!(
            "invalid bundle id '{id}': must be reverse-DNS with at least two dot-separated segments"
        )));
    }
    for label in labels {
        let bytes = label.as_bytes();
        if bytes.is_empty()
            || !bytes[0].is_ascii_alphanumeric()
            || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_')
        {
            return Err(usage_fmt(format_args!(
                "invalid bundle id '{id}': segments must start with ASCII alphanumeric and use [A-Za-z0-9_-]"
            )));
        }
    }
    Ok(())
}

/// Validates an RFC 3986 URI scheme (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`).
pub fn validate_url_scheme(scheme: &str) -> Result<(), CliError> {
    let bytes = scheme.as_bytes();
    let Some(&first) = bytes.first() else {
        return Err(CliError::usage("URL scheme must not be empty"));
    };
    if !first.is_ascii_alphabetic()
        || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'-' | b'.'))
    {
        return Err(usage_fmt(format_args!(
            "invalid URL scheme '{scheme}': must match RFC 3986 ALPHA *( ALPHA / DIGIT / '+' / '-' / '.' )"
        )));
    }
    Ok(())
}

/// Validates that `value` contains no XML 1.0 illegal control characters.
pub fn validate_xml_text(field: &str, value: &str) -> Result<(), CliError> {
    for ch in value.chars() {
        let code = ch as u32;
        let legal = ch == '\t'
            || ch == '\n'
            || ch == '\r'
            || (0x20..=0xD7FF).contains(&code)
            || (0xE000..=0xFFFD).contains(&code)
            || (0x10000..=0x10FFFF).contains(&code);
        if !legal || code == 0x7F {
            return Err(usage_fmt(format_args!(
                "invalid `{field}`: contains disallowed control character U+{code:04X}"
            )));
        }
    }
    Ok(())
}

/// Validates a non-empty single-line string (rejects XML control chars, `\n`, `\r`, and `\0`).
pub fn validate_single_line_text(field: &str, value: &str) -> Result<(), CliError> {
    if value.trim().is_empty() {
        return Err(usage_fmt(format_args!("`{field}` must not be empty")));
    }
    if value.contains('\n') || value.contains('\r') || value.contains('\0') {
        return Err(usage_fmt(format_args!(
            "invalid `{field}`: must not contain newlines or NUL bytes"
        )));
    }
    validate_xml_text(field, value)
}

fn validate_executable_name(name: &str) -> Result<(), CliError> {
    validate_single_line_text("bin", name)?;
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return Err(usage_fmt(format_args!(
            "invalid executable name '{name}': only ASCII [A-Za-z0-9._-] characters are allowed"
        )));
    }
    Ok(())
}

/// Normalizes and validates a relative resource destination path, rejecting path traversal.
pub fn validate_relative_resource_path(raw: &str) -> Result<String, CliError> {
    crate::bundle::archive::normalize_archive_path(raw)
}

/// Parses `--resource <src[:dst]>`, handling Windows drive letters (`C:\...`) and UNC paths
/// (`\\server\...`) identically across Windows, macOS, and Linux hosts.
pub fn parse_resource_spec(raw: &str, base_dir: &Path) -> Result<ResourceEntry, CliError> {
    if raw.is_empty() {
        return Err(CliError::usage("--resource must not be empty"));
    }
    let bytes = raw.as_bytes();
    let start = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' { 2 } else { 0 };
    let (src_raw, dst_raw) = match raw[start..].rfind(':') {
        Some(off) => (&raw[..start + off], Some(&raw[start + off + 1..])),
        None => (raw, None),
    };
    if src_raw.is_empty() {
        return Err(usage_fmt(format_args!("invalid --resource '{raw}': source path is empty")));
    }
    let src = resolve_relative(base_dir, Path::new(src_raw));
    let dst = match dst_raw {
        Some(explicit) => validate_relative_resource_path(explicit)?,
        None => {
            let name = src_raw
                .rsplit(['/', '\\'])
                .find(|s| !s.is_empty())
                .ok_or_else(|| usage_fmt(format_args!("invalid --resource '{raw}': cannot infer destination name")))?;
            validate_relative_resource_path(name)?
        }
    };
    Ok(ResourceEntry { src, dst })
}

/// Parses `--file-type <ext:mime[:uti[:role]]>`.
pub fn parse_file_type_spec(raw: &str) -> Result<FileTypeAssoc, CliError> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() < 2 || parts.len() > 4 {
        return Err(usage_fmt(format_args!(
            "invalid --file-type '{raw}'; expected <ext:mime[:uti[:role]]>"
        )));
    }
    let ft = FileTypeAssoc {
        ext: parts[0].trim().trim_start_matches('.').to_ascii_lowercase(),
        mime: parts[1].trim().to_ascii_lowercase(),
        uti: parts.get(2).copied().map(str::trim).filter(|s| !s.is_empty()).map(ToString::to_string),
        role: parts.get(3).copied().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("Viewer").to_string(),
    };
    validate_file_type(&ft)?;
    Ok(ft)
}

fn validate_file_type(ft: &FileTypeAssoc) -> Result<(), CliError> {
    if ft.ext.is_empty() || !ft.ext.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')) {
        return Err(usage_fmt(format_args!("invalid file-type extension '{}'", ft.ext)));
    }
    let Some((major, minor)) = ft.mime.split_once('/') else {
        return Err(usage_fmt(format_args!("invalid MIME type '{}': expected type/subtype", ft.mime)));
    };
    let ok = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+' | b'_'));
    if !ok(major) || !ok(minor) {
        return Err(usage_fmt(format_args!("invalid MIME type '{}'", ft.mime)));
    }
    if let Some(uti) = &ft.uti {
        validate_bundle_id(uti)?;
    }
    if !matches!(ft.role.as_str(), "Viewer" | "Editor" | "Shell" | "None") {
        return Err(usage_fmt(format_args!(
            "invalid file-type role '{}'; expected Viewer, Editor, Shell, or None",
            ft.role
        )));
    }
    Ok(())
}

fn default_bundle_id(pkg: &str) -> String {
    let seg: String = pkg
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c.to_ascii_lowercase() } else { '-' })
        .collect();
    let trimmed = seg.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() { "dev.rune.app".to_string() } else { format!("dev.rune.{trimmed}") }
}

fn sanitize_file_stem(raw: &str) -> String {
    let out: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' })
        .collect();
    if out.is_empty() { "rune-app".to_string() } else { out }
}

fn load_cargo_bundle_metadata(manifest_path: &Path, crate_dir: &Path) -> Result<FileBundleConfig, CliError> {
    let text = fs::read_to_string(manifest_path)
        .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", manifest_path.display())))?;
    let doc = parse_toml(&text, manifest_path)?;
    let Some(table) = doc
        .get(&["package", "metadata", "rune", "bundle"])
        .filter(|v| v.is_table())
    else {
        return Ok(FileBundleConfig::default());
    };
    parse_bundle_table(table, manifest_path, crate_dir)
}

pub(crate) fn load_rune_toml_bundle(crate_dir: &Path, workspace_root: &Path) -> Result<Option<FileBundleConfig>, CliError> {
    let crate_cfg = crate_dir.join("rune.toml");
    let (path, base_dir, text) = if let Some(text) = read_optional_file(&crate_cfg)? {
        (crate_cfg, crate_dir, text)
    } else if workspace_root != crate_dir {
        let ws_cfg = workspace_root.join("rune.toml");
        let Some(text) = read_optional_file(&ws_cfg)? else { return Ok(None); };
        (ws_cfg, workspace_root, text)
    } else {
        return Ok(None);
    };
    let doc = parse_toml(&text, &path)?;
    let Some(table) = doc.get_key("bundle").filter(|v| v.is_table()) else { return Ok(None); };
    parse_bundle_table(table, &path, base_dir).map(Some)
}

fn reject_secret_keys(table: &Value, path: &Path, prefix: &str) -> Result<(), CliError> {
    let Some(entries) = table.as_table() else { return Ok(()); };
    for (key, item) in entries {
        let full = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        let lower = key.to_ascii_lowercase();
        if FORBIDDEN_SECRET_PATTERNS.iter().any(|pat| lower.contains(pat)) {
            return Err(error_fmt(format_args!(
                "{}: secret key `{full}` is forbidden in TOML; pass signing/notarization secrets via environment variables",
                path.display()
            )));
        }
        if item.is_table() {
            reject_secret_keys(item, path, &full)?;
        }
    }
    Ok(())
}

fn parse_bundle_table(table: &Value, path: &Path, base_dir: &Path) -> Result<FileBundleConfig, CliError> {
    reject_secret_keys(table, path, "bundle")?;
    let mut cfg = FileBundleConfig::default();
    let get_str = |k: &str| table.get(k).map(|i| expect_string(i, k, path)).transpose();
    let get_bool = |k: &str| table.get(k).map(|i| expect_bool(i, k, path)).transpose();
    let get_arr = |k: &str| table.get(k).map(|i| expect_string_array(i, k, path)).transpose();

    cfg.package = get_str("package")?;
    cfg.bin = get_str("bin")?;
    cfg.features = get_arr("features")?;
    cfg.no_default_features = get_bool("no_default_features")?;
    cfg.target = get_str("target")?;
    cfg.debug = get_bool("debug")?;
    cfg.out_dir = get_str("out_dir")?.map(|s| resolve_relative(base_dir, Path::new(&s)));
    cfg.name = get_str("name")?;
    cfg.id = get_str("id")?;
    cfg.version = get_str("version")?;
    cfg.build_version = get_str("build_version")?;
    cfg.icon = get_str("icon")?.map(|s| resolve_relative(base_dir, Path::new(&s)));
    if let Some(raw) = get_arr("resources")? {
        cfg.resources = Some(raw.iter().map(|s| parse_resource_spec(s, base_dir)).collect::<Result<_, _>>()?);
    }
    if let Some(raw) = get_arr("schemes")? {
        cfg.schemes = Some(raw.into_iter().map(|s| s.trim().to_ascii_lowercase()).collect());
    }
    if let Some(raw) = get_arr("file_types")? {
        cfg.file_types = Some(raw.iter().map(|s| parse_file_type_spec(s)).collect::<Result<_, _>>()?);
    }
    cfg.category = get_str("category")?;
    cfg.copyright = get_str("copyright")?;
    cfg.min_macos = get_str("min_macos")?;
    cfg.entitlements = get_str("entitlements")?.map(|s| resolve_relative(base_dir, Path::new(&s)));
    cfg.signing = crate::bundle::nested_sign::FileNestedSignConfig::parse(table, path, base_dir)?;
    cfg.dmg = crate::bundle::dmg::FileDmgConfig::parse(table, path, base_dir)?;
    cfg.linux = crate::bundle::linux::FileLinuxConfig::parse(table, path, base_dir)?;
    cfg.privileged_updater = crate::bundle::privileged_updater::FilePrivilegedUpdaterConfig::parse(table, path, base_dir)?;
    if let Some(item) = table.get("usage") {
        let sub = item.as_table().ok_or_else(|| invalid_field(path, "usage", "must be a table of KEY = \"DESC\""))?;
        for (k, v) in sub {
            cfg.usage_descriptions.insert(k.clone(), expect_string(v, &format!("usage.{k}"), path)?);
        }
    }
    cfg.mic = get_bool("mic")?;
    cfg.camera = get_bool("camera")?;
    if let Some(raw) = get_arr("formats")? {
        let mut fmts = Vec::with_capacity(raw.len());
        for s in raw {
            let f = BundleFormat::parse(&s)?;
            if !fmts.contains(&f) { fmts.push(f); }
        }
        cfg.formats = Some(fmts);
    }
    cfg.sign_identity = get_str("sign_identity")?;
    cfg.notarize = get_bool("notarize")?;
    cfg.sign = get_bool("sign")?;
    cfg.publisher = get_str("publisher")?;
    cfg.shortcut_basename = get_str("shortcut_basename")?;
    Ok(cfg)
}

fn apply_overlay(base: &mut FileBundleConfig, o: FileBundleConfig) {
    macro_rules! ov { ($f:ident) => { if o.$f.is_some() { base.$f = o.$f; } }; }
    ov!(package); ov!(bin); ov!(features); ov!(no_default_features); ov!(target); ov!(debug);
    ov!(out_dir); ov!(name); ov!(id); ov!(version); ov!(build_version); ov!(icon);
    ov!(resources); ov!(schemes); ov!(file_types); ov!(category); ov!(copyright); ov!(min_macos);
    ov!(entitlements); ov!(mic); ov!(camera); ov!(formats); ov!(sign_identity); ov!(notarize);
    ov!(sign); ov!(publisher); ov!(shortcut_basename);
    for (k, v) in o.usage_descriptions { base.usage_descriptions.insert(k, v); }
    base.signing.apply_overlay(o.signing);
    base.dmg.apply_overlay(o.dmg);
    base.linux.apply_overlay(o.linux);
    base.privileged_updater.apply_overlay(o.privileged_updater);
}

/// Detects Unix absolute paths as well as Windows drive-letter (`C:\...`, `C:/...`) and UNC (`\\...`)
/// paths regardless of the host OS.
fn is_absolute_cross_platform(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let Some(s) = path.to_str() else { return false };
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with("\\\\")
}

pub(crate) fn resolve_relative(base_dir: &Path, path: &Path) -> PathBuf {
    if is_absolute_cross_platform(path) { path.to_path_buf() } else { base_dir.join(path) }
}

pub(crate) fn read_optional_file(path: &Path) -> Result<Option<String>, CliError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err)
            if err.kind() == io::ErrorKind::NotFound
                || err.kind() == io::ErrorKind::IsADirectory
                || (cfg!(windows) && err.kind() == io::ErrorKind::PermissionDenied && path.is_dir()) =>
        {
            Ok(None)
        }
        Err(err) => Err(error_fmt(format_args!("failed to read {}: {err}", path.display()))),
    }
}

#[cold]
#[inline(never)]
pub(crate) fn invalid_field(path: &Path, key: &str, rule: &str) -> CliError {
    error_fmt(format_args!("{}: `{key}` {rule}", path.display()))
}

pub(crate) fn expect_string(item: &Value, key: &str, path: &Path) -> Result<String, CliError> {
    item.as_str().map(ToString::to_string).ok_or_else(|| invalid_field(path, key, "must be a string"))
}

pub(crate) fn expect_bool(item: &Value, key: &str, path: &Path) -> Result<bool, CliError> {
    item.as_bool().ok_or_else(|| invalid_field(path, key, "must be a boolean"))
}

pub(crate) fn expect_string_array(item: &Value, key: &str, path: &Path) -> Result<Vec<String>, CliError> {
    let arr = item.as_array().ok_or_else(|| invalid_field(path, key, "must be an array of strings"))?;
    let mut values = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let s = elem.as_str().ok_or_else(|| {
            error_fmt(format_args!("{}: every entry in `{key}` must be a string", path.display()))
        })?;
        values.push(s.to_string());
    }
    Ok(values)
}

pub(crate) fn env_str(key: &str) -> Option<String> {
    env::var_os(key).and_then(|v| v.into_string().ok()).filter(|s| !s.is_empty())
}

pub(crate) fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}