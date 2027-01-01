//! Argument parser and help text for `rune bundle`.

use std::path::PathBuf;

use crate::CliError;
use crate::args::{Command, split_flag, usage_fmt, value_or_next};
use crate::bundle::BundleFormat;

pub const BUNDLE_HELP: &str = "Build signed, installable desktop application bundles for macOS, Windows, and Linux.

Usage:
  rune bundle [options]

Build options:
  --manifest-path <Cargo.toml>    Path to the app's Cargo.toml (auto-detected by default)
  -p, --package <name>            Cargo package name
  --bin <name>                    Binary target name
  -F, --features <a,b>            Extra Cargo features (repeatable or comma-separated)
  --no-default-features           Pass --no-default-features to Cargo
  --target <triple>               Target Rust triple (defaults to host platform)
  --debug                         Build/package the debug profile instead of release
  --target-dir <dir>              Override Cargo target directory
  --bin-path <file>               Package an existing binary instead of running `cargo build`
  -o, --out-dir <dir>             Output directory (default: <target-dir>/bundle)

Metadata & assets:
  --name <name>                   Human-readable display name
  --id <bundle-id>                Reverse-DNS application ID (e.g. com.example.app)
  --version <semver>              Application version (default: Cargo.toml version)
  --build-version <ver>           Platform build version / CFBundleVersion (default: --version)
  --icon <path>                   Application icon (.icon, .icns, .ico, .png, or .svg)
  --resource <src[:dst]>          Extra asset file or directory to bundle (repeatable)
  --scheme <scheme>               Custom URL scheme to register (repeatable or comma-separated)
  --file-type <ext:mime[:uti[:role]]>
                                  Document association (repeatable; role: Viewer|Editor|Shell|None)
  --category <cat>                App category (LSApplicationCategoryType / FreeDesktop category)
  --copyright <text>              Copyright string (NSHumanReadableCopyright / maintainer)

macOS options:
  --min-macos <ver>               LSMinimumSystemVersion (default: 13.0)
  --entitlements <file>           Entitlements plist for hardened-runtime codesign
  --usage <KEY=DESC>              Info.plist privacy usage description (repeatable)
  --mic[=<desc>]                  Add NSMicrophoneUsageDescription (and MSIX microphone cap)
  --camera[=<desc>]               Add NSCameraUsageDescription (and MSIX webcam cap)
  --sign-identity <id>            Codesign identity (Developer ID or `-` for ad-hoc)
  --notarize                      Submit to Apple notarization (`xcrun notarytool`) and staple
  --privileged-updater-bin-path <file>
                                  Use an existing helper binary for [bundle.privileged_updater]
  --allow-unsigned-privileged-updater
                                  Allow [bundle.privileged_updater] without Developer ID + --notarize (local testing only)

Windows & Linux options:
  --sign                          Sign Windows binaries/setup/MSIX (or require signing on macOS)
  --publisher <dn>                Windows publisher / MSIX DN (e.g. CN=Example Corp)
  --shortcut-basename <name>      Custom Windows Start menu/Desktop shortcut stem (without .lnk)
  --appinstaller-url <uri>        Emit a companion `.appinstaller` XML beside `.msix` from this URI
  --appimagetool <path>           Path or name of the `appimagetool` executable (default: appimagetool)
  --appimage-runtime-file <file>  Offline AppImage type-2 runtime passed via `--runtime-file`

Output options:
  --format <fmt>                  Output format (repeatable or comma-separated):
                                  macOS:   app, app-zip, dmg
                                  Windows: win-dir, win-zip, win-setup, msix
                                  Linux:   linux-dir, tar-gz, deb, appimage
  --dry-run                       Resolve plan and emit receipt without building or writing files
  --json                          Print the bundle receipt as pretty JSON to stdout
  -h, --help                      Show this help message

Environment (credentials are never read from TOML):
  APPLE_SIGN_IDENTITY / RUNE_BUNDLE_SIGN_IDENTITY
  APPLE_NOTARY_PROFILE  (or APPLE_NOTARY_KEY + APPLE_NOTARY_KEY_ID + APPLE_NOTARY_ISSUER_ID)
  WINDOWS_SIGN_TOOL (signtool|osslsigncode|jsign) / WINDOWS_SIGN_CMD (argv template; {file})
  WINDOWS_SIGN_SHA1 / WINDOWS_SIGN_PFX + WINDOWS_SIGN_PFX_PASS
  WINDOWS_SIGN_DLIB + WINDOWS_SIGN_DMDF + WINDOWS_SIGN_TIMESTAMP_URL
  APPIMAGETOOL / RUNE_APPIMAGETOOL (path or name of appimagetool)
  APPIMAGE_RUNTIME_FILE / RUNE_APPIMAGE_RUNTIME_FILE (forwarded as --runtime-file)
  APPIMAGETOOL_ARGS / RUNE_APPIMAGETOOL_ARGS (extra whitespace/quote-split flags; no shell)

Configuration:
  Defaults can be placed in `Cargo.toml` under `[package.metadata.rune.bundle]` or in
  `rune.toml` under `[bundle]`. Precedence: defaults < Cargo.toml < rune.toml < env < CLI.
  Linux subtables: `[bundle.linux]` (`icons = [...]` PNG/SVG paths for hicolor,
  `files = [\"<src>:<dst>\", ...]` extra FHS files such as udev rules; AppImage warns and
  cannot install system-wide files at runtime) and `[bundle.deb]` (`depends = [...]`,
  `recommends = [...]`).
";

/// Parsed command-line options for `rune bundle`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BundleArgs {
    pub manifest_path: Option<PathBuf>,
    pub package: Option<String>,
    pub bin: Option<String>,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub target: Option<String>,
    pub debug: bool,
    pub target_dir: Option<PathBuf>,
    pub bin_path: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub name: Option<String>,
    pub id: Option<String>,
    pub version: Option<String>,
    pub build_version: Option<String>,
    pub icon: Option<PathBuf>,
    pub resources: Vec<String>,
    pub schemes: Vec<String>,
    pub file_types: Vec<String>,
    pub category: Option<String>,
    pub copyright: Option<String>,
    pub min_macos: Option<String>,
    pub entitlements: Option<PathBuf>,
    pub usage: Vec<(String, String)>,
    pub mic: Option<String>,
    pub camera: Option<String>,
    pub formats: Vec<BundleFormat>,
    pub sign_identity: Option<String>,
    pub notarize: bool,
    pub privileged_updater_bin_path: Option<PathBuf>,
    pub allow_unsigned_privileged_updater: bool,
    pub sign: bool,
    pub publisher: Option<String>,
    pub shortcut_basename: Option<String>,
    pub dry_run: bool,
    pub json: bool,
}

/// Sidecar CLI flags for Linux AppImage packaging (`--appimagetool`,
/// `--appimage-runtime-file`), kept outside [`BundleArgs`] to preserve struct-literal
/// compatibility for library callers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppImageArgs {
    pub appimagetool: Option<PathBuf>,
    pub appimage_runtime_file: Option<PathBuf>,
}

/// Sidecar CLI flags for Windows MSIX packaging (`--appinstaller-url`), kept outside
/// [`BundleArgs`] to preserve struct-literal compatibility for library callers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MsixArgs {
    pub appinstaller_url: Option<String>,
}

fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(usage_fmt(format_args!("{flag} does not take a value")));
    }
    Ok(())
}

fn push_csv(target: &mut Vec<String>, raw: &str) {
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !target.iter().any(|existing| existing == part) {
            target.push(part.to_string());
        }
    }
}

fn parse_usage_pair(raw: &str) -> Result<(String, String), CliError> {
    let Some((key, desc)) = raw.split_once('=') else {
        return Err(usage_fmt(format_args!(
            "invalid --usage '{raw}'; expected KEY=DESC"
        )));
    };
    let key = key.trim();
    let desc = desc.trim();
    if key.is_empty() || desc.is_empty() {
        return Err(usage_fmt(format_args!(
            "invalid --usage '{raw}'; both KEY and DESC must be non-empty"
        )));
    }
    Ok((key.to_string(), desc.to_string()))
}

/// Parses `rune bundle` flags, returning [`AppImageArgs`] alongside the parsed [`Command`].
pub fn parse_bundle_with_appimage(args: &[String]) -> Result<(Command, AppImageArgs), CliError> {
    parse_bundle_with_extras(args).map(|(cmd, appimage, _)| (cmd, appimage))
}

/// Parses `rune bundle` flags, returning [`AppImageArgs`] and [`MsixArgs`] alongside [`Command`].
pub fn parse_bundle_with_extras(
    args: &[String],
) -> Result<(Command, AppImageArgs, MsixArgs), CliError> {
    let mut opts = BundleArgs::default();
    let mut appimage = AppImageArgs::default();
    let mut msix = MsixArgs::default();
    let mut i = 0;

    while i < args.len() {
        let raw = args[i].as_str();
        let (flag, inline) = split_flag(raw);
        match flag {
            "-h" | "--help" => {
                return Ok((
                    Command::Help(Some("bundle".to_string())),
                    AppImageArgs::default(),
                    MsixArgs::default(),
                ));
            }
            "--manifest-path" => {
                let v = value_or_next(args, &mut i, "--manifest-path", inline)?;
                opts.manifest_path = Some(PathBuf::from(v));
            }
            "-p" | "--package" => {
                let v = value_or_next(args, &mut i, "--package", inline)?;
                opts.package = Some(v.to_string());
            }
            "--bin" => {
                let v = value_or_next(args, &mut i, "--bin", inline)?;
                opts.bin = Some(v.to_string());
            }
            "-F" | "--features" => {
                let v = value_or_next(args, &mut i, "--features", inline)?;
                push_csv(&mut opts.features, v);
            }
            "--no-default-features" => {
                reject_inline("--no-default-features", inline)?;
                opts.no_default_features = true;
            }
            "--target" => {
                let v = value_or_next(args, &mut i, "--target", inline)?;
                opts.target = Some(v.to_string());
            }
            "--debug" => {
                reject_inline("--debug", inline)?;
                opts.debug = true;
            }
            "--target-dir" => {
                let v = value_or_next(args, &mut i, "--target-dir", inline)?;
                opts.target_dir = Some(PathBuf::from(v));
            }
            "--bin-path" => {
                let v = value_or_next(args, &mut i, "--bin-path", inline)?;
                opts.bin_path = Some(PathBuf::from(v));
            }
            "-o" | "--out-dir" => {
                let v = value_or_next(args, &mut i, "--out-dir", inline)?;
                opts.out_dir = Some(PathBuf::from(v));
            }
            "--name" => {
                let v = value_or_next(args, &mut i, "--name", inline)?;
                opts.name = Some(v.to_string());
            }
            "--id" => {
                let v = value_or_next(args, &mut i, "--id", inline)?;
                opts.id = Some(v.to_string());
            }
            "--version" => {
                let v = value_or_next(args, &mut i, "--version", inline)?;
                opts.version = Some(v.to_string());
            }
            "--build-version" => {
                let v = value_or_next(args, &mut i, "--build-version", inline)?;
                opts.build_version = Some(v.to_string());
            }
            "--icon" => {
                let v = value_or_next(args, &mut i, "--icon", inline)?;
                opts.icon = Some(PathBuf::from(v));
            }
            "--resource" => {
                let v = value_or_next(args, &mut i, "--resource", inline)?;
                opts.resources.push(v.to_string());
            }
            "--scheme" => {
                let v = value_or_next(args, &mut i, "--scheme", inline)?;
                push_csv(&mut opts.schemes, v);
            }
            "--file-type" => {
                let v = value_or_next(args, &mut i, "--file-type", inline)?;
                opts.file_types.push(v.to_string());
            }
            "--category" => {
                let v = value_or_next(args, &mut i, "--category", inline)?;
                opts.category = Some(v.to_string());
            }
            "--copyright" => {
                let v = value_or_next(args, &mut i, "--copyright", inline)?;
                opts.copyright = Some(v.to_string());
            }
            "--min-macos" => {
                let v = value_or_next(args, &mut i, "--min-macos", inline)?;
                opts.min_macos = Some(v.to_string());
            }
            "--entitlements" => {
                let v = value_or_next(args, &mut i, "--entitlements", inline)?;
                opts.entitlements = Some(PathBuf::from(v));
            }
            "--usage" => {
                let v = value_or_next(args, &mut i, "--usage", inline)?;
                opts.usage.push(parse_usage_pair(v)?);
            }
            "--mic" => {
                opts.mic = Some(inline.unwrap_or_default().to_string());
            }
            "--camera" => {
                opts.camera = Some(inline.unwrap_or_default().to_string());
            }
            "--format" => {
                let v = value_or_next(args, &mut i, "--format", inline)?;
                let mut any = false;
                for part in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    any = true;
                    let fmt = BundleFormat::parse(part)?;
                    if !opts.formats.contains(&fmt) {
                        opts.formats.push(fmt);
                    }
                }
                if !any {
                    return Err(CliError::usage("--format must not be empty"));
                }
            }
            "--sign-identity" => {
                let v = value_or_next(args, &mut i, "--sign-identity", inline)?;
                opts.sign_identity = Some(v.to_string());
            }
            "--notarize" => {
                reject_inline("--notarize", inline)?;
                opts.notarize = true;
            }
            "--privileged-updater-bin-path" => {
                let v = value_or_next(args, &mut i, "--privileged-updater-bin-path", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage("--privileged-updater-bin-path must not be empty"));
                }
                opts.privileged_updater_bin_path = Some(PathBuf::from(v));
            }
            "--allow-unsigned-privileged-updater" => {
                reject_inline("--allow-unsigned-privileged-updater", inline)?;
                opts.allow_unsigned_privileged_updater = true;
            }
            "--sign" => {
                reject_inline("--sign", inline)?;
                opts.sign = true;
            }
            "--publisher" => {
                let v = value_or_next(args, &mut i, "--publisher", inline)?;
                opts.publisher = Some(v.to_string());
            }
            "--shortcut-basename" => {
                let v = value_or_next(args, &mut i, "--shortcut-basename", inline)?;
                opts.shortcut_basename = Some(v.to_string());
            }
            "--appinstaller-url" => {
                let v = value_or_next(args, &mut i, "--appinstaller-url", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage("--appinstaller-url must not be empty"));
                }
                msix.appinstaller_url = Some(v.to_string());
            }
            "--appimagetool" => {
                let v = value_or_next(args, &mut i, "--appimagetool", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage("--appimagetool must not be empty"));
                }
                appimage.appimagetool = Some(PathBuf::from(v));
            }
            "--appimage-runtime-file" => {
                let v = value_or_next(args, &mut i, "--appimage-runtime-file", inline)?;
                if v.trim().is_empty() {
                    return Err(CliError::usage("--appimage-runtime-file must not be empty"));
                }
                appimage.appimage_runtime_file = Some(PathBuf::from(v));
            }
            "--dry-run" => {
                reject_inline("--dry-run", inline)?;
                opts.dry_run = true;
            }
            "--json" => {
                reject_inline("--json", inline)?;
                opts.json = true;
            }
            other => {
                return Err(usage_fmt(format_args!(
                    "unknown argument for `rune bundle`: {other}"
                )));
            }
        }
        i += 1;
    }

    Ok((Command::Bundle(opts), appimage, msix))
}