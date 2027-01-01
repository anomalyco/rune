#![forbid(unsafe_code)]

//! Cross-platform desktop application packaging (`rune bundle`).
//!
//! Assembles deterministic, installable app bundles, archives, manifests, and SHA-256/BLAKE3
//! receipts for macOS (`.app`, `.app.zip`, `.dmg`), Windows (portable dir, `.zip`,
//! self-extracting `win-setup`, `.msix`), and Linux (FHS dir, `.tar.gz`, `.deb`,
//! `.AppImage`) using pure Rust for archives and metadata plus testable command builders for
//! native signing and notarization tools.

pub mod archive;
pub mod cli;
pub mod config;
pub mod dmg;
pub mod linux;
mod linux_config;
pub mod macos;
pub mod nested_sign;
pub mod pipeline;
pub mod privileged_updater;
pub mod windows;
mod workspace;

#[cfg(test)]
mod archive_tests;
#[cfg(test)]
mod dmg_tests;
#[cfg(test)]
mod linux_files_tests;
#[cfg(test)]
mod linux_tests;
#[cfg(test)]
mod msix_tests;
#[cfg(test)]
mod nested_sign_tests;
#[cfg(test)]
mod privileged_updater_tests;
#[cfg(test)]
mod target_dir_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod windows_tests;

use std::fmt;
use std::path::PathBuf;

use rune_json::Value;

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::json::json;

pub use cli::{AppImageArgs, BUNDLE_HELP, BundleArgs, MsixArgs};
pub(crate) use cli::parse_bundle_with_extras;
pub use pipeline::{run, run_with_appimage, run_with_extras};

/// Target desktop operating system for `rune bundle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BundleTargetOs {
    MacOs,
    Windows,
    Linux,
}

impl BundleTargetOs {
    pub fn current() -> Result<Self, CliError> {
        if cfg!(target_os = "macos") {
            Ok(Self::MacOs)
        } else if cfg!(target_os = "windows") {
            Ok(Self::Windows)
        } else if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else {
            Err(error_fmt(format_args!(
                "unsupported host OS for `rune bundle`: {} (pass `--target <triple>`)",
                std::env::consts::OS
            )))
        }
    }

    pub fn from_rust_target(triple: &str) -> Result<Self, CliError> {
        let lower = triple.trim().to_ascii_lowercase();
        if lower.contains("apple-darwin") || lower == "macos" || lower == "darwin" {
            Ok(Self::MacOs)
        } else if lower.contains("-windows-") || lower == "windows" || lower == "win32" {
            Ok(Self::Windows)
        } else if lower.contains("-linux-") && !lower.contains("android") || lower == "linux" {
            Ok(Self::Linux)
        } else {
            Err(usage_fmt(format_args!(
                "unsupported target '{triple}' for `rune bundle`; expected a macOS, Windows, or Linux target triple"
            )))
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }
}

impl fmt::Display for BundleTargetOs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Supported CPU architectures for desktop bundles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BundleArch {
    X86_64,
    Aarch64,
}

impl BundleArch {
    pub fn current() -> Result<Self, CliError> {
        if cfg!(target_arch = "x86_64") {
            Ok(Self::X86_64)
        } else if cfg!(target_arch = "aarch64") {
            Ok(Self::Aarch64)
        } else {
            Err(error_fmt(format_args!(
                "unsupported host architecture for `rune bundle`: {} (pass `--target <triple>`)",
                std::env::consts::ARCH
            )))
        }
    }

    pub fn from_rust_target(triple: &str) -> Result<Self, CliError> {
        let lower = triple.trim().to_ascii_lowercase();
        if lower.starts_with("x86_64-") || lower == "x86_64" || lower == "amd64" || lower == "x64"
        {
            Ok(Self::X86_64)
        } else if lower.starts_with("aarch64-")
            || lower.starts_with("arm64-")
            || lower == "aarch64"
            || lower == "arm64"
        {
            Ok(Self::Aarch64)
        } else {
            Err(usage_fmt(format_args!(
                "unsupported architecture in target '{triple}'; expected x86_64 or aarch64"
            )))
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }

    pub const fn deb_arch(self) -> &'static str {
        match self {
            Self::X86_64 => "amd64",
            Self::Aarch64 => "arm64",
        }
    }

    pub const fn msix_arch(self) -> &'static str {
        self.short_arch()
    }

    pub const fn short_arch(self) -> &'static str {
        match self {
            Self::X86_64 => "x64",
            Self::Aarch64 => "arm64",
        }
    }
}

impl fmt::Display for BundleArch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Output package formats supported by `rune bundle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum BundleFormat {
    App,
    AppZip,
    Dmg,
    WinDir,
    WinZip,
    WinSetup,
    Msix,
    LinuxDir,
    TarGz,
    Deb,
    AppImage,
}

impl BundleFormat {
    pub fn parse(value: &str) -> Result<Self, CliError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "app" => Ok(Self::App),
            "app-zip" => Ok(Self::AppZip),
            "dmg" => Ok(Self::Dmg),
            "win-dir" => Ok(Self::WinDir),
            "win-zip" => Ok(Self::WinZip),
            "win-setup" => Ok(Self::WinSetup),
            "msix" => Ok(Self::Msix),
            "linux-dir" => Ok(Self::LinuxDir),
            "tar-gz" => Ok(Self::TarGz),
            "deb" => Ok(Self::Deb),
            "appimage" => Ok(Self::AppImage),
            other => Err(usage_fmt(format_args!(
                "unknown bundle format '{other}'; expected one of: app, app-zip, dmg, win-dir, win-zip, win-setup, msix, linux-dir, tar-gz, deb, appimage"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::AppZip => "app-zip",
            Self::Dmg => "dmg",
            Self::WinDir => "win-dir",
            Self::WinZip => "win-zip",
            Self::WinSetup => "win-setup",
            Self::Msix => "msix",
            Self::LinuxDir => "linux-dir",
            Self::TarGz => "tar-gz",
            Self::Deb => "deb",
            Self::AppImage => "appimage",
        }
    }

    pub const fn target_os(self) -> BundleTargetOs {
        match self {
            Self::App | Self::AppZip | Self::Dmg => BundleTargetOs::MacOs,
            Self::WinDir | Self::WinZip | Self::WinSetup | Self::Msix => BundleTargetOs::Windows,
            Self::LinuxDir | Self::TarGz | Self::Deb | Self::AppImage => BundleTargetOs::Linux,
        }
    }

    pub fn defaults_for(os: BundleTargetOs) -> Vec<Self> {
        match os {
            BundleTargetOs::MacOs => vec![Self::App, Self::AppZip],
            BundleTargetOs::Windows => vec![Self::WinDir, Self::WinZip],
            BundleTargetOs::Linux => vec![Self::LinuxDir, Self::TarGz, Self::Deb],
        }
    }

    /// Canonical `rune-update` manifest `target_key` emitted in `<stem>.bundle.json`
    /// (`None` for non-downloadable staging directories), matching
    /// `crates/rune-update/src/packaging/bundle_receipt.rs`.
    pub fn target_key(self, arch: BundleArch) -> Option<String> {
        let canon = arch.as_str();
        let short = arch.short_arch();
        let slug = match self {
            Self::WinDir | Self::App | Self::LinuxDir => return None,
            Self::WinSetup => format!("windows-{short}-setup"),
            Self::WinZip => format!("windows-{canon}"),
            Self::Msix => format!("windows-{canon}-msix"),
            Self::AppZip => format!("darwin-{canon}"),
            Self::Dmg => format!("darwin-{canon}-dmg"),
            Self::AppImage => format!("linux-{short}-appimage"),
            Self::TarGz => format!("linux-{canon}-tar-gz"),
            Self::Deb => format!("linux-{canon}-deb"),
        };
        Some(slug)
    }
}

impl fmt::Display for BundleFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Testable specification of an external tool invocation (e.g., `codesign`, `signtool`, `hdiutil`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }
}

/// One packaged artifact recorded in a [`BundleReceipt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleArtifact {
    pub format: BundleFormat,
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub blake3: Option<String>,
    pub target_key: Option<String>,
}

impl BundleArtifact {
    pub fn to_json(&self) -> Value {
        json!({
            "format": self.format.as_str(),
            "path": self.path.to_string_lossy(),
            "bytes": self.bytes,
            "sha256": self.sha256,
            "blake3": self.blake3,
            "target_key": self.target_key,
        })
    }
}

/// Provenance record for an explicit AppImage runtime file (`--runtime-file`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppImageRuntimeReceipt {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: Option<String>,
    pub blake3: Option<String>,
}

impl AppImageRuntimeReceipt {
    pub fn to_json(&self) -> Value {
        json!({
            "path": self.path.to_string_lossy(),
            "bytes": self.bytes,
            "sha256": self.sha256,
            "blake3": self.blake3,
        })
    }
}

/// Machine-readable packaging receipt emitted as `<stem>.bundle.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleReceipt {
    pub schema: u32,
    pub app_id: String,
    pub name: String,
    pub executable: String,
    pub version: String,
    pub build_version: String,
    pub target: String,
    pub signed: bool,
    pub notarized: bool,
    pub artifacts: Vec<BundleArtifact>,
}

impl BundleReceipt {
    pub fn to_json(&self) -> Value {
        self.to_json_with_runtime(None)
    }

    /// Serializes this receipt to JSON, appending `appimage_runtime` when supplied.
    pub fn to_json_with_runtime(&self, appimage_runtime: Option<&AppImageRuntimeReceipt>) -> Value {
        let artifacts: Vec<Value> = self.artifacts.iter().map(BundleArtifact::to_json).collect();
        let mut val = json!({
            "schema": self.schema,
            "app_id": self.app_id,
            "name": self.name,
            "executable": self.executable,
            "version": self.version,
            "build_version": self.build_version,
            "target": self.target,
            "signed": self.signed,
            "notarized": self.notarized,
            "artifacts": artifacts,
        });
        if let Some(runtime) = appimage_runtime
            && let Some(entries) = val.as_object_mut()
        {
            entries.push(("appimage_runtime".to_string(), runtime.to_json()));
        }
        val
    }

    pub fn to_json_pretty(&self) -> Result<String, CliError> {
        self.to_json_pretty_with_runtime(None)
    }

    /// Pretty-prints this receipt to JSON, appending `appimage_runtime` when supplied.
    pub fn to_json_pretty_with_runtime(
        &self,
        appimage_runtime: Option<&AppImageRuntimeReceipt>,
    ) -> Result<String, CliError> {
        rune_json::to_string_pretty(&self.to_json_with_runtime(appimage_runtime))
            .map_err(|err| error_fmt(format_args!("failed to serialize bundle receipt: {err}")))
    }
}

/// Bundling result pairing [`BundleReceipt`] with optional AppImage runtime provenance without
/// changing [`BundleReceipt`]'s public struct layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleOutcome {
    pub receipt: BundleReceipt,
    pub appimage_runtime: Option<AppImageRuntimeReceipt>,
}

impl BundleOutcome {
    pub fn to_json(&self) -> Value {
        self.receipt.to_json_with_runtime(self.appimage_runtime.as_ref())
    }

    pub fn to_json_pretty(&self) -> Result<String, CliError> {
        self.receipt.to_json_pretty_with_runtime(self.appimage_runtime.as_ref())
    }
}