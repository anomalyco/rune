//! Platform-independent Android in-app auth-session JNI status decoding and native JNI bridge.

use rune_el::auth_session::{AuthResult, matches_callback_scheme};

#[cfg(target_os = "android")]
pub(super) mod jni;

/// Wire status constants shared with `dev.rune.RuneView.nativeAuthSessionResult`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_DONE: i32 = 0;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_CANCELLED: i32 = 1;
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) const STATUS_FAILED: i32 = 2;

/// Decodes the JNI wire status from `RuneView.nativeAuthSessionResult`, verifying that a `Done`
/// callback URL matches `expected_scheme`.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn decode_jni_status(
    status: i32,
    value: Option<String>,
    expected_scheme: &str,
) -> AuthResult {
    match status {
        STATUS_DONE => {
            let Some(url) = value else {
                return AuthResult::Failed(
                    "Android authentication session returned no valid callback URL".into(),
                );
            };
            if !matches_callback_scheme(&url, expected_scheme) {
                return AuthResult::Failed(
                    "Android authentication session returned an unexpected callback scheme".into(),
                );
            }
            AuthResult::Done(url)
        }
        STATUS_CANCELLED => AuthResult::Cancelled,
        STATUS_FAILED => {
            let msg = value
                .map(|m| m.trim().to_owned())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| "Android authentication session failed".to_owned());
            AuthResult::Failed(msg)
        }
        other => AuthResult::Failed(format!(
            "unexpected Android authentication session status ({other})"
        )),
    }
}
