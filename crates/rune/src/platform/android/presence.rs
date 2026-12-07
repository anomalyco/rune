//! Platform-independent Android user-presence request planning and JNI status decoding.
//!
//! Compiles on every target so request-id fencing, `BiometricPrompt` `setNegativeButton`
//! suppression, API 26–30+ dispatch rules, and Android error-code translation are unit-tested
//! without a device.

use crate::runtime::RuntimeCore;
use crate::user_presence::{UserPresenceError, UserPresenceResult};

/// Wire status constants shared with `dev.rune.RuneView.nativeUserPresenceResult`.
pub(crate) const STATUS_OK: i32 = 0;
pub(crate) const STATUS_UNAVAILABLE: i32 = 1;
pub(crate) const STATUS_NOT_ENROLLED: i32 = 2;
pub(crate) const STATUS_CANCELLED: i32 = 3;
pub(crate) const STATUS_LOCKED_OUT: i32 = 4;
pub(crate) const STATUS_FAILED: i32 = 5;

/// Android `BiometricPrompt` / `BiometricManager` numeric error constants.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod codes {
    pub(crate) const HW_UNAVAILABLE: i32 = 1;
    pub(crate) const UNABLE_TO_PROCESS: i32 = 2;
    pub(crate) const TIMEOUT: i32 = 3;
    pub(crate) const NO_SPACE: i32 = 4;
    pub(crate) const CANCELED: i32 = 5;
    pub(crate) const LOCKOUT: i32 = 7;
    pub(crate) const VENDOR: i32 = 8;
    pub(crate) const LOCKOUT_PERMANENT: i32 = 9;
    pub(crate) const USER_CANCELED: i32 = 10;
    pub(crate) const NO_BIOMETRICS: i32 = 11;
    pub(crate) const HW_NOT_PRESENT: i32 = 12;
    pub(crate) const NO_DEVICE_CREDENTIAL: i32 = 14;
    pub(crate) const SECURITY_UPDATE_REQUIRED: i32 = 15;
}

/// Normalized user-presence request forwarded to `dev.rune.RuneView.startUserPresence`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PresenceRequest {
    pub(crate) id: u64,
    pub(crate) reason: String,
    /// `None` whenever `allow_device_credential` is `true` so Android's `BiometricPrompt` never
    /// receives `setNegativeButton` alongside device-credential fallback.
    pub(crate) cancel: Option<String>,
    pub(crate) allow_device_credential: bool,
}

/// Result of inspecting a runtime's pending user-presence slot after a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PresenceStep {
    None,
    Start(PresenceRequest),
}

/// Expected Android platform API dispatch mode (mirrors `dev.rune.RuneUserPresence`).
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AndroidAuthMode {
    /// API 30+: `BiometricPrompt.Builder.setAllowedAuthenticators`.
    BiometricPromptApi30 {
        allow_device_credential: bool,
        use_negative_button: bool,
    },
    /// API 29: `BiometricPrompt.Builder.setDeviceCredentialAllowed(true)` (no negative button) or
    /// biometric-only with negative button.
    BiometricPromptApi29 {
        allow_device_credential: bool,
        use_negative_button: bool,
    },
    /// API 28: `BiometricPrompt` biometric-only with negative button.
    BiometricPromptApi28,
    /// API 26–28: `KeyguardManager.createConfirmDeviceCredentialIntent` via `startActivityForResult`.
    KeyguardCredential,
    /// API < 26, or API 26–27 biometric-only (`allow_device_credential == false`): returns
    /// `UserPresenceError::Unavailable` rather than silently downgrading.
    Unavailable,
}

/// Pure mirror of `RuneUserPresence.kt`'s API-level routing decision.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn plan_android_api_mode(api_level: i32, allow_device_credential: bool) -> AndroidAuthMode {
    if api_level >= 30 {
        AndroidAuthMode::BiometricPromptApi30 {
            allow_device_credential,
            use_negative_button: !allow_device_credential,
        }
    } else if api_level == 29 {
        AndroidAuthMode::BiometricPromptApi29 {
            allow_device_credential,
            use_negative_button: !allow_device_credential,
        }
    } else if api_level == 28 {
        if allow_device_credential {
            AndroidAuthMode::KeyguardCredential
        } else {
            AndroidAuthMode::BiometricPromptApi28
        }
    } else if api_level >= 26 && allow_device_credential {
        AndroidAuthMode::KeyguardCredential
    } else {
        AndroidAuthMode::Unavailable
    }
}

/// Maps Android `BiometricPrompt` `BIOMETRIC_ERROR_*` codes (mirroring `RuneUserPresence.kt`).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn map_biometric_error_code(error_code: i32, message: &str) -> UserPresenceError {
    match error_code {
        codes::CANCELED | codes::USER_CANCELED => UserPresenceError::Cancelled,
        codes::NO_BIOMETRICS | codes::NO_DEVICE_CREDENTIAL => UserPresenceError::NotEnrolled,
        codes::HW_UNAVAILABLE | codes::HW_NOT_PRESENT | codes::SECURITY_UPDATE_REQUIRED => {
            UserPresenceError::Unavailable
        }
        codes::LOCKOUT | codes::LOCKOUT_PERMANENT => UserPresenceError::LockedOut,
        codes::TIMEOUT => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                UserPresenceError::Failed("authentication timed out".into())
            } else {
                UserPresenceError::Failed(trimmed.to_owned())
            }
        }
        other => {
            let trimmed = message.trim();
            if trimmed.is_empty() {
                UserPresenceError::Failed(format!("authentication failed ({other})"))
            } else {
                UserPresenceError::Failed(trimmed.to_owned())
            }
        }
    }
}

/// Takes a pending user-presence request from `rt`, normalizing `reason` and suppressing `cancel`
/// when `allow_device_credential` is `true`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn take_presence(rt: &mut RuntimeCore) -> PresenceStep {
    let Some((id, options)) = rt.take_user_presence() else {
        return PresenceStep::None;
    };
    let cancel = options.effective_cancel().map(str::to_owned);
    PresenceStep::Start(PresenceRequest {
        id,
        reason: options.reason.trim().to_owned(),
        cancel,
        allow_device_credential: options.allow_device_credential,
    })
}

/// Decodes the JNI wire status from `RuneView.nativeUserPresenceResult`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn decode_jni_status(status: i32, message: Option<String>) -> UserPresenceResult {
    match status {
        STATUS_OK => Ok(()),
        STATUS_UNAVAILABLE => Err(UserPresenceError::Unavailable),
        STATUS_NOT_ENROLLED => Err(UserPresenceError::NotEnrolled),
        STATUS_CANCELLED => Err(UserPresenceError::Cancelled),
        STATUS_LOCKED_OUT => Err(UserPresenceError::LockedOut),
        STATUS_FAILED => {
            let msg = message
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Android user-presence verification failed".to_owned());
            Err(UserPresenceError::Failed(msg))
        }
        other => Err(UserPresenceError::Failed(format!(
            "unexpected Android user-presence status ({other})"
        ))),
    }
}

/// Delivers a decoded user-presence outcome back to `rt` (fenced by `id`).
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn deliver_presence(
    rt: &mut RuntimeCore,
    id: u64,
    result: UserPresenceResult,
) -> bool {
    rt.answer_user_presence(id, result)
}
