//! Core pure data types shared across feeds, state machines, archives, and binary delta patches.

#![forbid(unsafe_code)]

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Desktop operating system targeted by an update payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetOs {
    Linux,
    Macos,
    Windows,
}

impl TargetOs {
    /// Returns the compile-time desktop OS, or `None` on mobile/web targets.
    pub const fn current() -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            Some(Self::Linux)
        }
        #[cfg(target_os = "macos")]
        {
            Some(Self::Macos)
        }
        #[cfg(target_os = "windows")]
        {
            Some(Self::Windows)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Macos => "darwin",
            Self::Windows => "windows",
        }
    }
}

/// CPU architecture targeted by an update payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TargetArch {
    X86_64,
    Aarch64,
}

impl TargetArch {
    /// Returns the compile-time architecture when supported by desktop updates.
    pub const fn current() -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        {
            Some(Self::X86_64)
        }
        #[cfg(target_arch = "aarch64")]
        {
            Some(Self::Aarch64)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
        }
    }
}

/// Linux packaging flavor governing whether in-app atomic self-update or external download applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinuxPkgKind {
    AppImage,
    Unpacked,
    Deb,
    Rpm,
    Flatpak,
    Unknown,
}

/// Detected installation layout of the running application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InstallKind {
    MacosApp,
    WindowsBundle,
    WindowsThinBundle,
    Linux(LinuxPkgKind),
}

/// Full target descriptor combining OS, CPU architecture, and installation layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetPlatform {
    pub os: TargetOs,
    pub arch: TargetArch,
    pub install: InstallKind,
}

impl TargetPlatform {
    /// Canonical feed target key (e.g. `"darwin-aarch64"`, `"windows-x86_64"`, `"linux-x86_64"`).
    pub const fn target_key(self) -> &'static str {
        match (self.os, self.arch) {
            (TargetOs::Macos, TargetArch::Aarch64) => "darwin-aarch64",
            (TargetOs::Macos, TargetArch::X86_64) => "darwin-x86_64",
            (TargetOs::Windows, TargetArch::X86_64) => "windows-x86_64",
            (TargetOs::Windows, TargetArch::Aarch64) => "windows-aarch64",
            (TargetOs::Linux, TargetArch::X86_64) => "linux-x86_64",
            (TargetOs::Linux, TargetArch::Aarch64) => "linux-aarch64",
        }
    }
}

/// Cryptographic digest carried on release payloads and binary delta patches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Checksum {
    Sha256([u8; 32]),
    Sha512([u8; 64]),
}

impl Checksum {
    /// Parses a 64-character lowercase or uppercase hexadecimal SHA-256 digest.
    pub fn from_hex_sha256(hex: &str) -> Result<Self, UpdateError> {
        let mut out = [0u8; 32];
        decode_hex_into(hex, &mut out, "sha256")?;
        Ok(Self::Sha256(out))
    }

    /// Parses a 128-character lowercase or uppercase hexadecimal SHA-512 digest.
    pub fn from_hex_sha512(hex: &str) -> Result<Self, UpdateError> {
        let mut out = [0u8; 64];
        decode_hex_into(hex, &mut out, "sha512")?;
        Ok(Self::Sha512(out))
    }

    /// Parses a tagged digest (`"sha256:<hex>"` or `"sha512:<hex>"`).
    pub fn parse_tagged(s: &str) -> Result<Self, UpdateError> {
        let Some((alg, hex)) = s.split_once(':') else {
            return Err(UpdateError::format(
                "checksum must use '<alg>:<hex>' format",
            ));
        };
        match alg {
            "sha256" => Self::from_hex_sha256(hex),
            "sha512" => Self::from_hex_sha512(hex),
            other => Err(UpdateError::format(format!(
                "unsupported checksum algorithm: {other}"
            ))),
        }
    }

    pub const fn algorithm(&self) -> &'static str {
        match self {
            Self::Sha256(_) => "sha256",
            Self::Sha512(_) => "sha512",
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Sha256(b) => b,
            Self::Sha512(b) => b,
        }
    }

    /// Returns the lowercase hexadecimal digest without an algorithm prefix.
    pub fn to_hex(&self) -> String {
        encode_hex(self.as_bytes())
    }

    /// Returns `"<alg>:<lowercase-hex>"`.
    pub fn to_tagged_string(&self) -> String {
        let mut out = String::with_capacity(self.algorithm().len() + 1 + self.as_bytes().len() * 2);
        out.push_str(self.algorithm());
        out.push(':');
        out.push_str(&self.to_hex());
        out
    }
}

impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.algorithm(), self.to_hex())
    }
}

impl Serialize for Checksum {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_tagged_string())
    }
}

impl<'de> Deserialize<'de> for Checksum {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse_tagged(&s).map_err(serde::de::Error::custom)
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_into(hex: &str, out: &mut [u8], label: &str) -> Result<(), UpdateError> {
    let bytes = hex.as_bytes();
    if bytes.len() != out.len() * 2 {
        return Err(UpdateError::format(format!(
            "{label} digest must be {} hex characters, got {}",
            out.len() * 2,
            bytes.len()
        )));
    }
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let (Some(hi), Some(lo)) = (hex_nibble(pair[0]), hex_nibble(pair[1])) else {
            return Err(UpdateError::format(format!(
                "{label} digest contains non-hex character"
            )));
        };
        *slot = (hi << 4) | lo;
    }
    Ok(())
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Container format of a full update payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PayloadFormat {
    TarZst,
    Zip,
    AppImage,
    Installer,
    RawBinary,
}

/// Wire format of a bundle-level binary delta patch.
///
/// Both `rnpatch-v1` (`RNPATCH1`) and legacy `ocpatch-v1` (`OCPTCH01`) share the exact wire
/// framing, differing only in their 8-byte magic and manifest `format` tag (which must match).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PatchFormat {
    #[default]
    #[serde(rename = "rnpatch-v1")]
    RunePatchV1,
    #[serde(rename = "ocpatch-v1")]
    OcPatchV1,
}

impl PatchFormat {
    pub const RUNE_MAGIC: &'static [u8; 8] = b"RNPATCH1";
    pub const OC_MAGIC: &'static [u8; 8] = b"OCPTCH01";

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunePatchV1 => "rnpatch-v1",
            Self::OcPatchV1 => "ocpatch-v1",
        }
    }

    pub const fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::RunePatchV1 => Self::RUNE_MAGIC,
            Self::OcPatchV1 => Self::OC_MAGIC,
        }
    }

    pub fn from_magic(magic: &[u8; 8]) -> Option<Self> {
        if magic == Self::RUNE_MAGIC {
            Some(Self::RunePatchV1)
        } else if magic == Self::OC_MAGIC {
            Some(Self::OcPatchV1)
        } else {
            None
        }
    }

    pub fn from_format_name(name: &str) -> Option<Self> {
        match name {
            "rnpatch-v1" => Some(Self::RunePatchV1),
            "ocpatch-v1" => Some(Self::OcPatchV1),
            _ => None,
        }
    }
}

/// Metadata describing an available binary delta patch from an installed build to a target release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaPatch {
    pub format: PatchFormat,
    pub url: String,
    pub size: u64,
    pub checksum: Checksum,
    pub from_sha256: String,
    pub to_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// Downloadable release payload plus any optional binary delta patches targeting it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub format: PayloadFormat,
    pub url: String,
    pub size: u64,
    pub checksum: Checksum,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deltas: Vec<DeltaPatch>,
}

impl Payload {
    /// Selects the best applicable delta patch for the currently installed or staged build.
    ///
    /// Ignores zero-byte patches and patches that are not strictly smaller than the full archive
    /// (`patch.size > 0 && patch.size < self.size`). Prefers an exact ASCII case-insensitive
    /// `from_sha256` match when `installed_sha256` is known, then falls back to
    /// `from_version == Some(running_version)` when no installed digest matched.
    pub fn select_delta(
        &self,
        installed_sha256: Option<&str>,
        running_version: &str,
    ) -> Option<&DeltaPatch> {
        let eligible = |patch: &&DeltaPatch| patch.size > 0 && patch.size < self.size;
        if let Some(sha) = installed_sha256.filter(|s| !s.is_empty())
            && let Some(hit) = self
                .deltas
                .iter()
                .filter(eligible)
                .find(|p| p.from_sha256.eq_ignore_ascii_case(sha))
        {
            return Some(hit);
        }
        if !running_version.is_empty() {
            return self
                .deltas
                .iter()
                .filter(eligible)
                .find(|p| p.from_version.as_deref() == Some(running_version));
        }
        None
    }
}

/// How an offered update will be delivered to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum DeliveryMode {
    /// Download and stage in place, then restart into the new bundle.
    InAppRestart,
    /// Open an external browser download URL for manual installation.
    ExternalDownload { url: String },
    /// Already published at the install location; this process still runs the previous image.
    AlreadyInstalled,
}

/// Build release channel governing background ready-refresh cooldowns and feed routing.
///
/// Distinct from feed channel routing: only `Dev` uses the 6-hour background ready-refresh
/// cooldown, while `Beta`, `Stable`, `Local`, and `Other` keep the 1-hour refresh cadence.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildChannel {
    Dev,
    Beta,
    #[default]
    Stable,
    Local,
    Other,
}

impl BuildChannel {
    pub fn parse(channel: &str) -> Self {
        match channel {
            "dev" => Self::Dev,
            "beta" => Self::Beta,
            "stable" => Self::Stable,
            "local" => Self::Local,
            _ => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Beta => "beta",
            Self::Stable => "stable",
            Self::Local => "local",
            Self::Other => "other",
        }
    }

    /// Maps build channel onto its default release feed channel (`stable` stays `stable`;
    /// prerelease/local builds track `dev`).
    pub const fn default_feed_channel(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Dev | Self::Beta | Self::Local | Self::Other => "dev",
        }
    }
}

/// A parsed, candidate update release returned by a feed adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub version: String,
    pub channel: BuildChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub delivery: DeliveryMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Payload>,
}

/// Fine-grained staging progress reported off the UI thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "kebab-case")]
pub enum StagePhase {
    #[default]
    Idle,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Verifying,
    ApplyingDelta {
        written: u64,
        total: u64,
    },
    Unpacking {
        read_bytes: u64,
        total: Option<u64>,
    },
    Warming,
    Ready,
}

/// Thin-boxed error type for core updater operations (`size_of::<UpdateError>() == 8` on 64-bit).
#[derive(Debug)]
pub struct UpdateError(Box<UpdateErrorKind>);

/// Classification carried inside [`UpdateError`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateErrorKind {
    Format(Box<str>),
    Verification(Box<str>),
    DowngradeRejected { current: u64, offered: u64 },
    EquivocationRejected { sequence: u64 },
    Unsupported(Box<str>),
    Cancelled(Box<str>),
    Handoff(Box<str>),
    RollbackFailed(Box<str>),
    Io(Box<str>),
}

impl UpdateError {
    #[cold]
    #[inline(never)]
    pub fn format(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Format(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn verification(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Verification(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn downgrade(current: u64, offered: u64) -> Self {
        Self(Box::new(UpdateErrorKind::DowngradeRejected {
            current,
            offered,
        }))
    }

    #[cold]
    #[inline(never)]
    pub fn equivocation(sequence: u64) -> Self {
        Self(Box::new(UpdateErrorKind::EquivocationRejected { sequence }))
    }

    #[cold]
    #[inline(never)]
    pub fn unsupported(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Unsupported(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn cancelled(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Cancelled(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn handoff(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Handoff(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn rollback_failed(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::RollbackFailed(msg.into())))
    }

    #[cold]
    #[inline(never)]
    pub fn io(msg: impl Into<Box<str>>) -> Self {
        Self(Box::new(UpdateErrorKind::Io(msg.into())))
    }

    #[inline]
    pub fn kind(&self) -> &UpdateErrorKind {
        &self.0
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind() {
            UpdateErrorKind::Format(m)
            | UpdateErrorKind::Verification(m)
            | UpdateErrorKind::Unsupported(m)
            | UpdateErrorKind::Cancelled(m)
            | UpdateErrorKind::Handoff(m)
            | UpdateErrorKind::RollbackFailed(m)
            | UpdateErrorKind::Io(m) => f.write_str(m),
            UpdateErrorKind::DowngradeRejected { current, offered } => {
                write!(
                    f,
                    "release sequence rollback rejected ({offered} < {current})"
                )
            }
            UpdateErrorKind::EquivocationRejected { sequence } => {
                write!(f, "release equivocation rejected for sequence {sequence}")
            }
        }
    }
}

impl std::error::Error for UpdateError {}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<UpdateError>() == 8);
    assert!(std::mem::size_of::<Result<(), UpdateError>>() == 8);
};
