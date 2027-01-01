#![forbid(unsafe_code)]

//! Cross-platform Android APK packaging and device launch (`rune android build` / `rune android run`).
//!
//! Works on Windows, macOS, and Linux hosts without Bash, Python, or external `zip` binaries:
//! - resolves SDK, NDK, build-tools, JDK, and Kotlin tools across host platforms;
//! - reads defaults from `[package.metadata.rune.android]` and `rune.toml` `[android]`;
//! - discovers Rune's pinned Kotlin host (`dev.rune.*`) via `cargo metadata` (with explicit override);
//! - compiles optional Android `res/` resources with `aapt2 compile --dir` and custom Kotlin/Java sources;
//! - verifies each compiled `.so` natively in Rust against NDK sysroot libraries;
//! - packs multiple ABIs into one universal APK by default (or per-ABI APKs with `--split-per-abi`),
//!   aligns uncompressed `.so` libraries on 16 KiB page boundaries (`zipalign -P 16 4`), and signs with
//!   a deterministic debug keystore or release credentials.

pub mod cli;
pub mod config;
pub mod dex;
pub mod jni_libs;
pub mod libraries;
pub mod manifest;
pub mod manifest_merge;
pub mod metadata;
pub mod pipeline;
pub mod plan;
pub mod sign;
pub mod so;
pub mod toolchain;
mod xml;
pub mod zip;

#[cfg(test)]
mod compact_tests;
#[cfg(test)]
mod jni_libs_tests;
#[cfg(test)]
mod libraries_tests;
#[cfg(test)]
mod manifest_merge_tests;
#[cfg(test)]
mod so_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod zip_tests;

use std::fmt;

use crate::CliError;
use crate::args::usage_fmt;

pub use cli::{AndroidBuildArgs, AndroidCommand, AndroidRunArgs};
pub(crate) use cli::{ANDROID_HELP, parse_android};
pub use so::StripMode;

/// Supported Android native ABIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AndroidAbi {
    Arm64V8a,
    ArmeabiV7a,
    X86_64,
    X86,
}

impl AndroidAbi {
    pub fn parse(value: &str) -> Result<Self, CliError> {
        match value.trim() {
            "arm64-v8a" => Ok(Self::Arm64V8a),
            "armeabi-v7a" => Ok(Self::ArmeabiV7a),
            "x86_64" => Ok(Self::X86_64),
            "x86" => Ok(Self::X86),
            other => Err(usage_fmt(format_args!(
                "unsupported Android ABI '{other}'; expected one of: arm64-v8a, armeabi-v7a, x86_64, x86"
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Arm64V8a => "arm64-v8a",
            Self::ArmeabiV7a => "armeabi-v7a",
            Self::X86_64 => "x86_64",
            Self::X86 => "x86",
        }
    }

    pub const fn rust_target(self) -> &'static str {
        match self {
            Self::Arm64V8a => "aarch64-linux-android",
            Self::ArmeabiV7a => "armv7-linux-androideabi",
            Self::X86_64 => "x86_64-linux-android",
            Self::X86 => "i686-linux-android",
        }
    }

    /// Prefix used by Android NDK LLVM clang target wrappers (`<prefix><api>-clang`).
    pub const fn ndk_clang_prefix(self) -> &'static str {
        match self {
            Self::Arm64V8a => "aarch64-linux-android",
            Self::ArmeabiV7a => "armv7a-linux-androideabi",
            Self::X86_64 => "x86_64-linux-android",
            Self::X86 => "i686-linux-android",
        }
    }

    /// Lowercase underscore suffix for `CC_<target>` / `AR_<target>` environment variables.
    pub const fn cc_env_suffix(self) -> &'static str {
        match self {
            Self::Arm64V8a => "aarch64_linux_android",
            Self::ArmeabiV7a => "armv7_linux_androideabi",
            Self::X86_64 => "x86_64_linux_android",
            Self::X86 => "i686_linux_android",
        }
    }

    /// Uppercase underscore suffix for `CARGO_TARGET_<TARGET>_LINKER`.
    pub const fn cargo_env_suffix(self) -> &'static str {
        match self {
            Self::Arm64V8a => "AARCH64_LINUX_ANDROID",
            Self::ArmeabiV7a => "ARMV7_LINUX_ANDROIDEABI",
            Self::X86_64 => "X86_64_LINUX_ANDROID",
            Self::X86 => "I686_LINUX_ANDROID",
        }
    }
}

impl fmt::Display for AndroidAbi {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Host operating system for Android SDK/NDK tool resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostOs {
    Linux,
    MacOs,
    Windows,
}

impl HostOs {
    pub fn current() -> Result<Self, CliError> {
        if cfg!(target_os = "linux") {
            Ok(Self::Linux)
        } else if cfg!(target_os = "macos") {
            Ok(Self::MacOs)
        } else if cfg!(target_os = "windows") {
            Ok(Self::Windows)
        } else {
            Err(CliError::new(format!(
                "unsupported host OS for `rune android`: {}",
                std::env::consts::OS
            )))
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::MacOs => "macos",
            Self::Windows => "windows",
        }
    }

    /// Candidate `<ndk>/toolchains/llvm/prebuilt/<tag>` directory names in search order.
    pub const fn ndk_prebuilt_tags(self) -> &'static [&'static str] {
        match self {
            Self::Linux => &["linux-x86_64"],
            Self::MacOs => &["darwin-x86_64", "darwin-aarch64"],
            Self::Windows => &["windows-x86_64"],
        }
    }

    pub const fn classpath_separator(self) -> &'static str {
        match self {
            Self::Windows => ";",
            Self::Linux | Self::MacOs => ":",
        }
    }

    /// Candidate binary filenames for compiled native executables (`aapt2`, `zipalign`, `adb`, `javac`, `llvm-ar`, ...).
    pub fn exe_candidates(self, base: &str) -> Vec<String> {
        match self {
            Self::Windows => vec![format!("{base}.exe"), base.to_string()],
            Self::Linux | Self::MacOs => vec![base.to_string()],
        }
    }

    /// Candidate filenames for wrapper scripts or binaries (`d8`, `apksigner`, `kotlinc`).
    pub fn script_candidates(self, base: &str) -> Vec<String> {
        match self {
            Self::Windows => vec![
                format!("{base}.bat"),
                format!("{base}.cmd"),
                format!("{base}.exe"),
                base.to_string(),
            ],
            Self::Linux | Self::MacOs => vec![base.to_string()],
        }
    }

    /// Parses an NDK target clang wrapper filename `<prefix><api>-clang[.cmd|.exe|.bat]` and returns
    /// `(api_level, preference_rank)` where lower rank is preferred on Windows (`.cmd` / `.exe`).
    pub fn parse_ndk_clang_filename(self, file_name: &str, prefix: &str) -> Option<(u32, u8)> {
        let (digits, rank) = match self {
            Self::Windows => {
                let lower = file_name.to_ascii_lowercase();
                let lower_prefix = prefix.to_ascii_lowercase();
                let rest = lower.strip_prefix(&lower_prefix)?;
                let (d_len, rank) = if let Some(d) = rest.strip_suffix("-clang.cmd") {
                    (d.len(), 0)
                } else if let Some(d) = rest.strip_suffix("-clang.exe") {
                    (d.len(), 1)
                } else if let Some(d) = rest.strip_suffix("-clang.bat") {
                    (d.len(), 2)
                } else {
                    let d = rest.strip_suffix("-clang")?;
                    (d.len(), 3)
                };
                (&file_name[prefix.len()..prefix.len() + d_len], rank)
            }
            Self::Linux | Self::MacOs => {
                let rest = file_name.strip_prefix(prefix)?;
                (rest.strip_suffix("-clang")?, 0)
            }
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let api = digits.parse::<u32>().ok()?;
        Some((api, rank))
    }
}

/// Dispatches `rune android build` or `rune android run`.
pub fn run(cmd: &AndroidCommand) -> Result<(), CliError> {
    match cmd {
        AndroidCommand::Build(args) => pipeline::run_build(args).map(|_| ()),
        AndroidCommand::Run(args) => pipeline::run_install_and_launch(args),
    }
}