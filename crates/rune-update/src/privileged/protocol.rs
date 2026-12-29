//! Flat, versioned, bounded XPC protocol types shared between `rune-update` and
//! `rune-update-helper`.

#![forbid(unsafe_code)]

use std::fmt;

use super::config::{MAX_ERROR_LEN, MAX_META_FIELD_LEN, MAX_SIG_B64_LEN, MAX_VERSION_LEN};

/// Wire protocol version required on every request and reply dictionary.
pub const PROTOCOL_VERSION: u64 = 1;
/// Byte length of a 128-bit CSPRNG transaction token.
pub const TOKEN_LEN: usize = 16;
/// Maximum number of keys accepted in any XPC request or reply dictionary.
pub const MAX_DICT_KEYS: usize = 12;

/// 128-bit single-use transaction token compared in constant time and redacted in `Debug`.
#[derive(Clone, Copy, Eq)]
pub struct TxToken([u8; TOKEN_LEN]);

impl TxToken {
    /// Wraps 16 raw token bytes.
    pub const fn from_bytes(bytes: [u8; TOKEN_LEN]) -> Self {
        Self(bytes)
    }

    /// Returns the underlying 16 raw bytes.
    pub const fn as_bytes(&self) -> &[u8; TOKEN_LEN] {
        &self.0
    }

    /// Constant-time equality comparison over all 16 bytes.
    pub fn ct_eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        let mut i = 0;
        while i < TOKEN_LEN {
            diff |= self.0[i] ^ other.0[i];
            i += 1;
        }
        diff == 0
    }
}

impl PartialEq for TxToken {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl fmt::Debug for TxToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TxToken(<redacted>)")
    }
}

/// Optional Ed25519 signed-manifest tuple (`SIGNING_DOMAIN = "rune-update-v1"`) sent with `prepare`
/// so the helper can verify the exact compressed `.tar.zst` bytes read in its single-pass `pread`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ed25519ArchiveSig {
    pub app: String,
    pub artifact: String,
    pub channel: String,
    pub sequence: u64,
    pub target_key: String,
    pub signature_b64: String,
}

impl Ed25519ArchiveSig {
    /// Validates field lengths and rejects NUL or ASCII control characters.
    pub fn validate(&self) -> Result<(), HelperError> {
        validate_meta_field("ed25519_app", &self.app)?;
        validate_meta_field("ed25519_artifact", &self.artifact)?;
        validate_meta_field("ed25519_channel", &self.channel)?;
        validate_meta_field("ed25519_target_key", &self.target_key)?;
        if self.signature_b64.is_empty() || self.signature_b64.len() > MAX_SIG_B64_LEN {
            return Err(HelperError::invalid_request(
                "ed25519_sig length is out of bounds",
            ));
        }
        if !self
            .signature_b64
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        {
            return Err(HelperError::invalid_request(
                "ed25519_sig contains non-base64 characters",
            ));
        }
        Ok(())
    }
}

/// High-level helper lifecycle state reported by `status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperStateKind {
    Idle,
    Preparing,
    Prepared,
    Swapped,
    RollingBack,
}

impl HelperStateKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Preparing => "preparing",
            Self::Prepared => "prepared",
            Self::Swapped => "swapped",
            Self::RollingBack => "rolling_back",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "idle" => Some(Self::Idle),
            "preparing" => Some(Self::Preparing),
            "prepared" => Some(Self::Prepared),
            "swapped" => Some(Self::Swapped),
            "rolling_back" => Some(Self::RollingBack),
            _ => None,
        }
    }
}

/// Structured error code carried in XPC error replies and returned by helper APIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelperErrorCode {
    InvalidRequest,
    ProtocolMismatch,
    Unauthorized,
    InvalidState,
    InvalidToken,
    Busy,
    VerificationFailed,
    DowngradeRejected,
    Io,
    Timeout,
    Internal,
}

impl HelperErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::ProtocolMismatch => "protocol_mismatch",
            Self::Unauthorized => "unauthorized",
            Self::InvalidState => "invalid_state",
            Self::InvalidToken => "invalid_token",
            Self::Busy => "busy",
            Self::VerificationFailed => "verification_failed",
            Self::DowngradeRejected => "downgrade_rejected",
            Self::Io => "io",
            Self::Timeout => "timeout",
            Self::Internal => "internal",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "invalid_request" => Some(Self::InvalidRequest),
            "protocol_mismatch" => Some(Self::ProtocolMismatch),
            "unauthorized" => Some(Self::Unauthorized),
            "invalid_state" => Some(Self::InvalidState),
            "invalid_token" => Some(Self::InvalidToken),
            "busy" => Some(Self::Busy),
            "verification_failed" => Some(Self::VerificationFailed),
            "downgrade_rejected" => Some(Self::DowngradeRejected),
            "io" => Some(Self::Io),
            "timeout" => Some(Self::Timeout),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

/// Bounded error returned by the privileged helper and its XPC client.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperError {
    pub code: HelperErrorCode,
    pub message: String,
}

impl HelperError {
    pub fn new(code: HelperErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: sanitize_error_message(message.into()),
        }
    }

    pub fn invalid_request(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::InvalidRequest, msg)
    }

    pub fn unauthorized(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::Unauthorized, msg)
    }

    pub fn invalid_state(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::InvalidState, msg)
    }

    pub fn invalid_token(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::InvalidToken, msg)
    }

    pub fn busy(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::Busy, msg)
    }

    pub fn verification(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::VerificationFailed, msg)
    }

    pub fn downgrade(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::DowngradeRejected, msg)
    }

    pub fn io(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::Io, msg)
    }

    pub fn timeout(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::Timeout, msg)
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(HelperErrorCode::Internal, msg)
    }
}

impl fmt::Display for HelperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for HelperError {}

fn sanitize_error_message(raw: String) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_ERROR_LEN));
    for ch in raw.chars() {
        let clean = if ch == '\0' || (ch.is_control() && ch != ' ') {
            ' '
        } else {
            ch
        };
        if out.len() + clean.len_utf8() > MAX_ERROR_LEN {
            break;
        }
        out.push(clean);
    }
    out
}

/// Read-only status snapshot returned by the `status` operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HelperStatus {
    pub state: HelperStateKind,
    pub installed_version: String,
    pub pending_version: Option<String>,
    pub helper_version: String,
}

/// Decoded XPC request (for `Prepare`, the duplicated `archive_fd` is passed alongside).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Status,
    Prepare {
        version: String,
        ed25519: Option<Ed25519ArchiveSig>,
    },
    Cancel {
        token: TxToken,
    },
    Swap {
        token: TxToken,
    },
    Commit {
        token: TxToken,
    },
    Rollback {
        token: TxToken,
    },
    CommitPending {
        version: String,
    },
}

impl Request {
    pub const fn op_name(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Prepare { .. } => "prepare",
            Self::Cancel { .. } => "cancel",
            Self::Swap { .. } => "swap",
            Self::Commit { .. } => "commit",
            Self::Rollback { .. } => "rollback",
            Self::CommitPending { .. } => "commit_pending",
        }
    }

    pub fn validate(&self) -> Result<(), HelperError> {
        match self {
            Self::Status
            | Self::Cancel { .. }
            | Self::Swap { .. }
            | Self::Commit { .. }
            | Self::Rollback { .. } => Ok(()),
            Self::Prepare { version, ed25519 } => {
                validate_version_str(version)?;
                if let Some(sig) = ed25519 {
                    sig.validate()?;
                }
                Ok(())
            }
            Self::CommitPending { version } => {
                validate_version_str(version)?;
                Ok(())
            }
        }
    }
}

/// Decoded XPC reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Ok,
    Status(HelperStatus),
    Prepared { token: TxToken },
    Error(HelperError),
}

/// Validates a bounded version string (printable ASCII `[A-Za-z0-9.+_-]`, non-empty).
pub fn validate_version_str(v: &str) -> Result<&str, HelperError> {
    if v.is_empty() || v.len() > MAX_VERSION_LEN {
        return Err(HelperError::invalid_request("version length is out of bounds"));
    }
    if !v
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-'))
    {
        return Err(HelperError::invalid_request(
            "version contains disallowed characters",
        ));
    }
    Ok(v)
}

fn validate_meta_field(name: &str, value: &str) -> Result<(), HelperError> {
    if value.len() > MAX_META_FIELD_LEN {
        return Err(HelperError::invalid_request(format!(
            "{name} exceeds {MAX_META_FIELD_LEN} bytes"
        )));
    }
    if value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(HelperError::invalid_request(format!(
            "{name} contains control characters"
        )));
    }
    Ok(())
}

/// Strict per-operation allowlist of XPC request dictionary keys.
pub fn allowed_request_keys(op: &str) -> Option<&'static [&'static str]> {
    match op {
        "status" => Some(&["protocol_version", "op"]),
        "prepare" => Some(&[
            "protocol_version",
            "op",
            "archive_fd",
            "version",
            "ed25519_sig",
            "ed25519_app",
            "ed25519_artifact",
            "ed25519_channel",
            "ed25519_sequence",
            "ed25519_target_key",
        ]),
        "cancel" | "swap" | "commit" | "rollback" => Some(&["protocol_version", "op", "token"]),
        "commit_pending" => Some(&["protocol_version", "op", "version"]),
        _ => None,
    }
}

/// Strict allowlist of XPC reply dictionary keys.
pub const ALLOWED_REPLY_KEYS: &[&str] = &[
    "protocol_version",
    "ok",
    "kind",
    "token",
    "state",
    "installed_version",
    "pending_version",
    "helper_version",
    "error_code",
    "error_message",
];
