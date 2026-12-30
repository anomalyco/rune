//! Opt-in macOS `[bundle.privileged_updater]` configuration, validation, helper build/lookup,
//! fail-closed Developer ID + notarization gate, and `.app` staging for `rune bundle`.
//!
//! Reuses `rune_update::privileged::{render_launch_daemon_plist, validate_bundle_program,
//! validate_mac_identifier}` so `rune bundle` and `rune-update-helper` enforce the exact same
//! identifier, `BundleProgram`, and on-demand `LaunchDaemon` plist contract.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use rune_toml::Value;
use rune_update::privileged::{
    render_launch_daemon_plist, validate_bundle_program, validate_mac_identifier,
};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::CommandSpec;
use crate::bundle::archive::set_executable_permissions;
use crate::bundle::config::{
    ResolvedBundleConfig, expect_string, invalid_field, resolve_relative, validate_single_line_text,
};
use crate::bundle::macos::MacSignMode;
use crate::bundle::pipeline::run_command_spec;
use crate::cargo_program;

/// Bundle-relative directory where `SMAppService.daemonServiceWithPlistName:` reads daemon plists.
pub const LAUNCH_DAEMONS_REL_DIR: &str = "Contents/Library/LaunchDaemons";
/// Required prefix for production Developer ID Application signing identities.
pub const DEVELOPER_ID_APP_PREFIX: &str = "Developer ID Application:";
const MAX_HELPER_NAME_LEN: usize = 128;

/// Unmerged TOML overlay for `[bundle.privileged_updater]` (or
/// `[package.metadata.rune.bundle.privileged_updater]`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePrivilegedUpdaterConfig {
    pub present: bool,
    pub bin: Option<String>,
    pub identifier: Option<String>,
    pub package: Option<String>,
    pub bundle_program: Option<String>,
    pub bin_path: Option<PathBuf>,
}

/// Validated macOS privileged updater helper packaging settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegedUpdaterConfig {
    /// Helper executable target name (e.g. `app-updater`).
    pub bin: String,
    /// `LaunchDaemon` `Label`, `MachServices` key, and `codesign --identifier`.
    pub identifier: String,
    /// Optional Cargo package owning `bin` (defaults to the main app package when omitted).
    pub package: Option<String>,
    /// Validated bundle-relative destination (`Contents/MacOS/<name>` or
    /// `Contents/Library/LaunchServices/<name>`).
    pub bundle_program: String,
    /// Optional prebuilt (or pre-signed) helper executable path.
    pub bin_path: Option<PathBuf>,
}

impl FilePrivilegedUpdaterConfig {
    /// Parses the optional `[bundle.privileged_updater]` subtable from a `[bundle]` TOML table.
    pub fn parse(bundle_table: &Value, path: &Path, base_dir: &Path) -> Result<Self, CliError> {
        let Some(item) = bundle_table.get("privileged_updater") else {
            return Ok(Self::default());
        };
        let entries = item
            .as_table()
            .ok_or_else(|| invalid_field(path, "privileged_updater", "must be a table"))?;
        let mut cfg = Self {
            present: true,
            ..Self::default()
        };
        for (key, val) in entries {
            match key.as_str() {
                "bin" => cfg.bin = Some(expect_string(val, "privileged_updater.bin", path)?),
                "identifier" => {
                    cfg.identifier =
                        Some(expect_string(val, "privileged_updater.identifier", path)?);
                }
                "package" => {
                    cfg.package = Some(expect_string(val, "privileged_updater.package", path)?);
                }
                "bundle_program" => {
                    cfg.bundle_program =
                        Some(expect_string(val, "privileged_updater.bundle_program", path)?);
                }
                "bin_path" => {
                    let raw = expect_string(val, "privileged_updater.bin_path", path)?;
                    validate_single_line_text("privileged_updater.bin_path", &raw)?;
                    cfg.bin_path = Some(resolve_relative(base_dir, Path::new(&raw)));
                }
                other => {
                    return Err(invalid_field(
                        path,
                        &format!("privileged_updater.{other}"),
                        "is not a recognized [bundle.privileged_updater] key",
                    ));
                }
            }
        }
        Ok(cfg)
    }

    /// Merges a higher-precedence TOML overlay (`rune.toml` over `Cargo.toml`).
    pub fn apply_overlay(&mut self, other: Self) {
        if !other.present {
            return;
        }
        self.present = true;
        if other.bin.is_some() {
            self.bin = other.bin;
        }
        if other.identifier.is_some() {
            self.identifier = other.identifier;
        }
        if other.package.is_some() {
            self.package = other.package;
        }
        if other.bundle_program.is_some() {
            self.bundle_program = other.bundle_program;
        }
        if other.bin_path.is_some() {
            self.bin_path = other.bin_path;
        }
    }

    /// Resolves and strictly validates `[bundle.privileged_updater]` against the main app's
    /// `main_bin`, `app_id`, and optional CLI `--privileged-updater-bin-path`.
    pub fn resolve(
        self,
        main_bin: &str,
        app_id: &str,
        cli_bin_path: Option<PathBuf>,
    ) -> Result<Option<PrivilegedUpdaterConfig>, CliError> {
        if !self.present {
            if cli_bin_path.is_some() {
                return Err(CliError::usage(
                    "`--privileged-updater-bin-path` requires `[bundle.privileged_updater]` to be configured",
                ));
            }
            return Ok(None);
        }
        let bin = self.bin.ok_or_else(|| {
            CliError::usage("`[bundle.privileged_updater]` requires `bin`")
        })?;
        validate_cargo_name("privileged_updater.bin", &bin)?;

        let identifier = self.identifier.ok_or_else(|| {
            CliError::usage("`[bundle.privileged_updater]` requires `identifier`")
        })?;
        validate_helper_identifier(&identifier)?;
        if identifier == app_id {
            return Err(usage_fmt(format_args!(
                "invalid `privileged_updater.identifier` '{identifier}': must differ from the app bundle id '{app_id}'"
            )));
        }

        if let Some(pkg) = &self.package {
            validate_cargo_name("privileged_updater.package", pkg)?;
        }

        let bundle_program = self
            .bundle_program
            .unwrap_or_else(|| format!("Contents/MacOS/{bin}"));
        validate_bundle_program(&bundle_program).map_err(|msg| {
            usage_fmt(format_args!(
                "invalid `privileged_updater.bundle_program`: {msg}"
            ))
        })?;
        if bundle_program == format!("Contents/MacOS/{main_bin}") {
            return Err(usage_fmt(format_args!(
                "invalid `privileged_updater.bundle_program` '{bundle_program}': collides with the main app executable"
            )));
        }

        Ok(Some(PrivilegedUpdaterConfig {
            bin,
            identifier,
            package: self.package,
            bundle_program,
            bin_path: cli_bin_path.or(self.bin_path),
        }))
    }
}

impl PrivilegedUpdaterConfig {
    /// Bundle-relative path of the emitted `LaunchDaemon` property list.
    pub fn plist_rel_path(&self) -> String {
        format!("{LAUNCH_DAEMONS_REL_DIR}/{}.plist", self.identifier)
    }

    /// Renders the on-demand `LaunchDaemon` plist via `rune_update::privileged::render_launch_daemon_plist`.
    pub fn render_plist(&self) -> Result<String, CliError> {
        render_launch_daemon_plist(&self.identifier, &self.bundle_program).map_err(|msg| {
            error_fmt(format_args!(
                "failed to render privileged updater LaunchDaemon plist: {msg}"
            ))
        })
    }
}

fn validate_cargo_name(field: &str, value: &str) -> Result<(), CliError> {
    if value.is_empty() || value.len() > MAX_HELPER_NAME_LEN {
        return Err(usage_fmt(format_args!(
            "invalid `{field}`: must be 1..={MAX_HELPER_NAME_LEN} ASCII bytes"
        )));
    }
    if value.starts_with('.')
        || value.starts_with('-')
        || value.contains("..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(usage_fmt(format_args!(
            "invalid `{field}` '{value}': must use ASCII [A-Za-z0-9._-], not start with '.' or '-', and not contain '..'"
        )));
    }
    Ok(())
}

fn validate_helper_identifier(id: &str) -> Result<(), CliError> {
    validate_mac_identifier(id).map_err(|msg| {
        usage_fmt(format_args!("invalid `privileged_updater.identifier`: {msg}"))
    })?;
    if id.starts_with('-') || id.split('.').count() < 2 {
        return Err(usage_fmt(format_args!(
            "invalid `privileged_updater.identifier` '{id}': must be reverse-DNS with at least two dot-separated segments and not start with '-'"
        )));
    }
    Ok(())
}

/// Returns `true` when `identity` names a `Developer ID Application:` certificate.
pub fn is_developer_id_identity(identity: &str) -> bool {
    let trimmed = identity.trim();
    trimmed
        .strip_prefix(DEVELOPER_ID_APP_PREFIX)
        .is_some_and(|rest| !rest.trim().is_empty())
}

/// Enforces the fail-closed signing and notarization requirement for `[bundle.privileged_updater]`.
///
/// Apple requires apps bundling an `SMAppService` `LaunchDaemon` to be signed with a Developer ID
/// Application identity and notarized. Pass `--allow-unsigned-privileged-updater` strictly for
/// local development and testing builds.
pub fn validate_signing_gate(
    cfg: &ResolvedBundleConfig,
    sign_mode: Option<&MacSignMode>,
) -> Result<(), CliError> {
    if cfg.privileged_updater.is_none() || cfg.allow_unsigned_privileged_updater {
        return Ok(());
    }
    let has_dev_id = matches!(
        sign_mode,
        Some(MacSignMode::Identity { identity, .. }) if is_developer_id_identity(identity)
    );
    if !has_dev_id || !cfg.notarize {
        return Err(CliError::new(
            "`[bundle.privileged_updater]` requires a `Developer ID Application: ...` signing identity (`--sign-identity` or `APPLE_SIGN_IDENTITY`) and `--notarize` (Apple requires notarization for `SMAppService` LaunchDaemons). Pass `--allow-unsigned-privileged-updater` only for local development builds.",
        ));
    }
    Ok(())
}

/// Returns the per-path `codesign --identifier` map for `plan_macos_codesign_commands_with_identifiers`.
pub fn codesign_identifiers(cfg: &ResolvedBundleConfig) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(helper) = &cfg.privileged_updater {
        map.insert(helper.bundle_program.clone(), helper.identifier.clone());
    }
    map
}

/// Builds the standalone `cargo build` command spec for the privileged updater helper binary.
///
/// Runs as a separate Cargo invocation from the main app so a helper in its own workspace package
/// never unifies `rune-update`'s `in-app` / `AppKit` features with the root `LaunchDaemon`.
pub fn build_helper_cargo_build_command(
    cfg: &ResolvedBundleConfig,
    helper: &PrivilegedUpdaterConfig,
) -> CommandSpec {
    let mut args = vec!["build".to_string()];
    if let Some(manifest) = &cfg.manifest_path {
        args.push("--manifest-path".to_string());
        args.push(manifest.to_string_lossy().into_owned());
    }
    let pkg = helper.package.as_deref().unwrap_or(&cfg.package);
    args.push("-p".to_string());
    args.push(pkg.to_string());
    args.push("--bin".to_string());
    args.push(helper.bin.clone());
    if !cfg.debug {
        args.push("--release".to_string());
    }
    if pkg == cfg.package {
        if cfg.no_default_features {
            args.push("--no-default-features".to_string());
        }
        if !cfg.features.is_empty() {
            args.push("--features".to_string());
            args.push(cfg.features.join(","));
        }
    }
    if let Some(triple) = &cfg.target_triple {
        args.push("--target".to_string());
        args.push(triple.clone());
    }
    if let Some(target_dir) = &cfg.target_dir {
        args.push("--target-dir".to_string());
        args.push(target_dir.to_string_lossy().into_owned());
    }
    CommandSpec::new(cargo_program().to_string_lossy().into_owned(), args)
}

fn ensure_regular_non_symlink(path: &Path, label: &str) -> Result<PathBuf, CliError> {
    let meta = fs::symlink_metadata(path).map_err(|_| {
        error_fmt(format_args!(
            "{label} not found: {}",
            path.display()
        ))
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(error_fmt(format_args!(
            "{label} must be a regular non-symlink file: {}",
            path.display()
        )));
    }
    Ok(path.to_path_buf())
}

/// Resolves an already-built helper binary without invoking Cargo (from `helper.bin_path` or as a
/// sibling of `main_binary`).
pub fn resolve_existing_helper_binary(
    helper: &PrivilegedUpdaterConfig,
    main_binary: &Path,
) -> Result<PathBuf, CliError> {
    if let Some(explicit) = &helper.bin_path {
        return ensure_regular_non_symlink(explicit, "privileged updater helper binary");
    }
    let sibling = main_binary
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&helper.bin);
    ensure_regular_non_symlink(&sibling, "privileged updater helper binary").map_err(|_| {
        error_fmt(format_args!(
            "privileged updater helper binary '{}' not found at {} (pass `--privileged-updater-bin-path <file>` or set `privileged_updater.bin_path`)",
            helper.bin,
            sibling.display()
        ))
    })
}

/// Returns the expected Cargo output path for the built privileged updater helper executable.
pub(crate) fn planned_helper_binary_path(
    cfg: &ResolvedBundleConfig,
    helper: &PrivilegedUpdaterConfig,
) -> PathBuf {
    let mut candidate = cfg.effective_target_dir();
    if let Some(triple) = &cfg.target_triple {
        candidate = candidate.join(triple);
    }
    let profile = if cfg.debug { "debug" } else { "release" };
    candidate.join(profile).join(&helper.bin)
}

/// Resolves or builds the privileged updater helper binary for a macOS `rune bundle` run.
pub fn resolve_or_build_helper_binary(
    cfg: &ResolvedBundleConfig,
    main_binary: &Path,
) -> Result<Option<PathBuf>, CliError> {
    let Some(helper) = &cfg.privileged_updater else {
        return Ok(None);
    };
    if helper.bin_path.is_some() || cfg.bin_path.is_some() {
        return resolve_existing_helper_binary(helper, main_binary).map(Some);
    }
    let spec = build_helper_cargo_build_command(cfg, helper);
    run_command_spec(&spec, "cargo build (privileged updater helper)")?;

    let candidate = planned_helper_binary_path(cfg, helper);
    ensure_regular_non_symlink(&candidate, "built privileged updater helper binary").map(Some)
}

/// Copies the helper binary to `<app_dir>/<bundle_program>` (executable) and writes
/// `<app_dir>/Contents/Library/LaunchDaemons/<identifier>.plist`.
pub fn stage_into_app_bundle(
    app_dir: &Path,
    helper: &PrivilegedUpdaterConfig,
    helper_binary: &Path,
) -> Result<(), CliError> {
    // Re-validate before touching the filesystem in case callers constructed the struct directly.
    validate_helper_identifier(&helper.identifier)?;
    validate_bundle_program(&helper.bundle_program).map_err(|msg| {
        error_fmt(format_args!(
            "invalid `privileged_updater.bundle_program`: {msg}"
        ))
    })?;
    let src = ensure_regular_non_symlink(helper_binary, "privileged updater helper binary")?;
    let plist_xml = helper.render_plist()?;

    let helper_dst = app_dir.join(&helper.bundle_program);
    if let Some(parent) = helper_dst.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!(
                "failed to create {}: {err}",
                parent.display()
            ))
        })?;
    }
    fs::copy(&src, &helper_dst).map_err(|err| {
        error_fmt(format_args!(
            "failed to copy privileged updater helper {} -> {}: {err}",
            src.display(),
            helper_dst.display()
        ))
    })?;
    set_executable_permissions(&helper_dst)?;

    let plist_dst = app_dir.join(helper.plist_rel_path());
    if let Some(parent) = plist_dst.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            error_fmt(format_args!(
                "failed to create {}: {err}",
                parent.display()
            ))
        })?;
    }
    fs::write(&plist_dst, plist_xml.as_bytes()).map_err(|err| {
        error_fmt(format_args!(
            "failed to write {}: {err}",
            plist_dst.display()
        ))
    })?;
    Ok(())
}
