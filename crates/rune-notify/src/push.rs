//! Opt-in browser Web Push (`ServiceWorker` `PushManager` + VAPID) subscription API.
//!
//! Public types and pure-Rust base64url, VAPID key, endpoint validation, JSON serialization, and
//! error-classification helpers live here so every host target compiles and unit-tests the full
//! contract without a browser runtime. The browser implementation lives in `web/push.rs`
//! (`wasm32-unknown-unknown`); all other targets return `false` / [`PushError::Unsupported`].

#![forbid(unsafe_code)]

use std::fmt::{self, Write as _};

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
use crate::Permission;

/// Expected byte length of an uncompressed SEC1 P-256 VAPID application server public key
/// (`0x04 || x (32) || y (32)`, per RFC 8292).
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) const VAPID_PUBLIC_KEY_LEN: usize = 65;

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
const BASE64URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// An active Web Push subscription returned by [`subscribe_push`] or
/// [`current_push_subscription`].
///
/// Both `p256dh` and `auth` are encoded as unpadded RFC 4648 §5 base64url strings matching
/// standard Web Push backends and `PushSubscription.toJSON().keys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushSubscription {
    /// Push service delivery endpoint URL (`https://`).
    pub endpoint: String,
    /// Client P-256 ECDH public key (`p256dh`), encoded as unpadded base64url.
    pub p256dh: String,
    /// Client authentication secret (`auth`), encoded as unpadded base64url.
    pub auth: String,
}

impl PushSubscription {
    /// Serializes this subscription as a JSON object matching the W3C `PushSubscriptionJSON`
    /// shape (`{"endpoint":"...","keys":{"p256dh":"...","auth":"..."}}`), safely escaping all
    /// string fields per RFC 8259.
    pub fn to_json(&self) -> String {
        let mut out =
            String::with_capacity(self.endpoint.len() + self.p256dh.len() + self.auth.len() + 44);
        out.push_str("{\"endpoint\":\"");
        write_json_escaped(&mut out, &self.endpoint);
        out.push_str("\",\"keys\":{\"p256dh\":\"");
        write_json_escaped(&mut out, &self.p256dh);
        out.push_str("\",\"auth\":\"");
        write_json_escaped(&mut out, &self.auth);
        out.push_str("\"}}");
        out
    }
}

fn write_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                write!(out, "\\u{:04x}", c as u32).ok();
            }
            c => out.push(c),
        }
    }
}

/// Why a Web Push operation ([`subscribe_push`], [`current_push_subscription`], or
/// [`unsubscribe_push`]) did not succeed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PushError {
    /// Notification or push permission was explicitly denied by the user or browser policy.
    Denied,
    /// The browser notification permission prompt was dismissed without granting or denying.
    Dismissed,
    /// Web Push is unavailable on this platform, context (such as insecure HTTP or a worker),
    /// or because no `PushManager` / Service Worker registration is available.
    Unsupported(String),
    /// The operation failed (for example, an invalid VAPID key, malformed subscription payload,
    /// or a rejected browser Promise).
    Failed(String),
}

impl PushError {
    /// Whether this error indicates Web Push is unsupported in the current environment.
    pub const fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported(_))
    }
}

impl fmt::Display for PushError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Denied => f.write_str("Web Push permission denied"),
            Self::Dismissed => f.write_str("Web Push permission prompt dismissed"),
            Self::Unsupported(why) => write!(f, "Web Push unsupported: {why}"),
            Self::Failed(why) => write!(f, "Web Push failed: {why}"),
        }
    }
}

impl std::error::Error for PushError {}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn unsupported_non_web() -> PushError {
    PushError::Unsupported(
        "Web Push is only supported in web browsers (wasm32-unknown-unknown)".into(),
    )
}

/// Whether Web Push is supported in the current runtime environment: `true` on
/// `wasm32-unknown-unknown` in a secure `Window` context exposing `Notification`,
/// `navigator.serviceWorker`, and `PushManager`; `false` elsewhere.
///
/// Note that `true` only indicates browser API availability; [`subscribe_push`] still requires
/// an active registered Service Worker (returning [`PushError::Unsupported`] if none is
/// registered).
pub fn push_supported() -> bool {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        crate::web::push::push_supported()
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        false
    }
}

/// Subscribes to Web Push using a base64url-encoded uncompressed 65-byte P-256 VAPID application
/// server public key (`vapid_key`) and delivers the resulting [`PushSubscription`] or
/// [`PushError`] to `cb`.
///
/// Call this directly inside a user gesture (such as a click or tap handler): on
/// `wasm32-unknown-unknown`, `Notification.requestPermission()` is invoked synchronously before
/// yielding to the microtask queue so Safari/WebKit preserves user activation.
///
/// - Checks `navigator.serviceWorker.getRegistration()` before awaiting `navigator.serviceWorker.ready`
///   so pages without a registered Service Worker receive [`PushError::Unsupported`] instead of
///   hanging indefinitely.
/// - Reuses an existing subscription when its `applicationServerKey` matches `vapid_key`, or
///   unsubscribes and re-subscribes when the key rotated.
/// - On non-web targets, invokes `cb` synchronously with [`PushError::Unsupported`].
pub fn subscribe_push(
    vapid_key: &str,
    cb: impl FnOnce(Result<PushSubscription, PushError>) + Send + 'static,
) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        crate::web::push::subscribe_push(vapid_key, cb);
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let _ = vapid_key;
        crate::caught("a Web Push subscribe callback", (), || {
            cb(Err(unsupported_non_web()));
        });
    }
}

/// Reads the current browser Web Push subscription without prompting for permission.
///
/// On `wasm32-unknown-unknown`, checks `navigator.serviceWorker.getRegistration()` before awaiting
/// `ready` and passes `Ok(None)` when unsubscribed or when no Service Worker is registered, or
/// `Err(PushError::Unsupported(_))` when `PushManager` / Service Workers are unavailable. On
/// non-web targets, invokes `cb` synchronously with [`PushError::Unsupported`].
pub fn current_push_subscription(
    cb: impl FnOnce(Result<Option<PushSubscription>, PushError>) + Send + 'static,
) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        crate::web::push::current_push_subscription(cb);
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        crate::caught("a Web Push subscription callback", (), || {
            cb(Err(unsupported_non_web()));
        });
    }
}

/// Unsubscribes the current browser Web Push subscription, if one exists.
///
/// Passes `Ok(true)` when a subscription was unsubscribed, `Ok(false)` when no subscription or no
/// registered Service Worker existed, or `Err(PushError::Unsupported(_))` when `PushManager` /
/// Service Workers are unavailable or on non-web targets.
pub fn unsubscribe_push(cb: impl FnOnce(Result<bool, PushError>) + Send + 'static) {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        crate::web::push::unsubscribe_push(cb);
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        crate::caught("a Web Push unsubscribe callback", (), || {
            cb(Err(unsupported_non_web()));
        });
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) const fn is_push_supported(
    has_window: bool,
    is_secure_context: Option<bool>,
    has_notification_ctor: bool,
    has_service_worker: bool,
    has_push_manager: bool,
) -> bool {
    crate::web_format::is_available(has_window, is_secure_context, has_notification_ctor)
        && has_service_worker
        && has_push_manager
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn b64url_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn encode_base64url(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut chunks = bytes.chunks_exact(3);
    for chunk in &mut chunks {
        let (a, b, c) = (chunk[0], chunk[1], chunk[2]);
        out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
        out.push(BASE64URL_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        out.push(BASE64URL_ALPHABET[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char);
        out.push(BASE64URL_ALPHABET[(c & 0x3f) as usize] as char);
    }
    match chunks.remainder() {
        [] => {}
        [a] => {
            out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
            out.push(BASE64URL_ALPHABET[((a & 0x03) << 4) as usize] as char);
        }
        [a, b] => {
            out.push(BASE64URL_ALPHABET[(a >> 2) as usize] as char);
            out.push(BASE64URL_ALPHABET[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
            out.push(BASE64URL_ALPHABET[((b & 0x0f) << 2) as usize] as char);
        }
        _ => unreachable!(),
    }
    out
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn decode_base64url(input: &str) -> Result<Vec<u8>, &'static str> {
    let raw = input.as_bytes();
    let pad = raw.iter().rev().take_while(|&&b| b == b'=').count();
    let bytes = &raw[..raw.len() - pad];
    if pad > 0 && (pad > 2 || !raw.len().is_multiple_of(4) || bytes.is_empty()) {
        return Err("invalid base64url padding");
    }
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if bytes.len() % 4 == 1 {
        return Err("invalid base64url length");
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3 + 2);
    let mut chunks = bytes.chunks_exact(4);
    for chunk in &mut chunks {
        let (Some(v0), Some(v1), Some(v2), Some(v3)) = (
            b64url_value(chunk[0]),
            b64url_value(chunk[1]),
            b64url_value(chunk[2]),
            b64url_value(chunk[3]),
        ) else {
            return Err("invalid base64url character");
        };
        out.push((v0 << 2) | (v1 >> 4));
        out.push((v1 << 4) | (v2 >> 2));
        out.push((v2 << 6) | v3);
    }
    match chunks.remainder() {
        [] => {}
        [c0, c1] => {
            let (Some(v0), Some(v1)) = (b64url_value(*c0), b64url_value(*c1)) else {
                return Err("invalid base64url character");
            };
            if (v1 & 0x0f) != 0 {
                return Err("non-canonical base64url trailing bits");
            }
            out.push((v0 << 2) | (v1 >> 4));
        }
        [c0, c1, c2] => {
            let (Some(v0), Some(v1), Some(v2)) =
                (b64url_value(*c0), b64url_value(*c1), b64url_value(*c2))
            else {
                return Err("invalid base64url character");
            };
            if (v2 & 0x03) != 0 {
                return Err("non-canonical base64url trailing bits");
            }
            out.push((v0 << 2) | (v1 >> 4));
            out.push((v1 << 4) | (v2 >> 2));
        }
        _ => unreachable!(),
    }
    Ok(out)
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
const P256_P: [u64; 4] = [
    0xffff_ffff_ffff_ffff,
    0x0000_0000_ffff_ffff,
    0x0000_0000_0000_0000,
    0xffff_ffff_0000_0001,
];

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
const P256_B: [u64; 4] = [
    0x3bce_3c3e_27d2_604b,
    0x651d_06b0_cc53_b0f6,
    0xb3eb_bd55_7698_86bc,
    0x5ac6_35d8_aa3a_93e7,
];

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_from_be(bytes: &[u8]) -> [u64; 4] {
    let limb = |o: usize| {
        u64::from_be_bytes([
            bytes[o],
            bytes[o + 1],
            bytes[o + 2],
            bytes[o + 3],
            bytes[o + 4],
            bytes[o + 5],
            bytes[o + 6],
            bytes[o + 7],
        ])
    };
    [limb(24), limb(16), limb(8), limb(0)]
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_lt(a: [u64; 4], b: [u64; 4]) -> bool {
    for i in (0..4).rev() {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
    }
    false
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_add_raw(a: [u64; 4], b: [u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut carry = 0u128;
    for i in 0..4 {
        let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
        out[i] = sum as u64;
        carry = sum >> 64;
    }
    (out, carry != 0)
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_sub_raw(a: [u64; 4], b: [u64; 4]) -> ([u64; 4], bool) {
    let mut out = [0u64; 4];
    let mut borrow = 0u128;
    for i in 0..4 {
        let lhs = u128::from(a[i]);
        let rhs = u128::from(b[i]) + borrow;
        if lhs >= rhs {
            out[i] = (lhs - rhs) as u64;
            borrow = 0;
        } else {
            out[i] = ((1u128 << 64) + lhs - rhs) as u64;
            borrow = 1;
        }
    }
    (out, borrow != 0)
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_add(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let (sum, carry) = p256_add_raw(a, b);
    if carry || !p256_lt(sum, P256_P) {
        p256_sub_raw(sum, P256_P).0
    } else {
        sum
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_sub(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let (diff, borrow) = p256_sub_raw(a, b);
    if borrow {
        p256_add_raw(diff, P256_P).0
    } else {
        diff
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn p256_mul(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    let mut acc = [0u64; 4];
    for limb in b.into_iter().rev() {
        for bit in (0..64).rev() {
            acc = p256_add(acc, acc);
            if (limb >> bit) & 1 != 0 {
                acc = p256_add(acc, a);
            }
        }
    }
    acc
}

/// Returns whether a 65-byte uncompressed SEC1 key (`0x04 || x || y`) lies on NIST P-256
/// (`secp256r1`): `0 <= x, y < p` and `y^2 ≡ x^3 - 3x + b (mod p)`.
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
fn is_valid_p256_point(bytes: &[u8; VAPID_PUBLIC_KEY_LEN]) -> bool {
    let x = p256_from_be(&bytes[1..33]);
    let y = p256_from_be(&bytes[33..65]);
    if !p256_lt(x, P256_P) || !p256_lt(y, P256_P) {
        return false;
    }
    let lhs = p256_mul(y, y);
    let x2 = p256_mul(x, x);
    let x3 = p256_mul(x2, x);
    let three_x = p256_add(p256_add(x, x), x);
    let rhs = p256_add(p256_sub(x3, three_x), P256_B);
    lhs == rhs
}
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn decode_vapid_public_key(
    vapid_key: &str,
) -> Result<[u8; VAPID_PUBLIC_KEY_LEN], PushError> {
    if vapid_key.is_empty() {
        return Err(PushError::Failed(
            "VAPID public key must not be empty".into(),
        ));
    }
    let decoded = decode_base64url(vapid_key)
        .map_err(|why| PushError::Failed(format!("invalid VAPID public key: {why}")))?;
    let bytes: [u8; VAPID_PUBLIC_KEY_LEN] = decoded.try_into().map_err(|v: Vec<u8>| {
        PushError::Failed(format!(
            "invalid VAPID public key length: expected {VAPID_PUBLIC_KEY_LEN} bytes, got {}",
            v.len(),
        ))
    })?;
    if bytes[0] != 0x04 {
        return Err(PushError::Failed(
            "invalid VAPID public key: expected uncompressed P-256 point (0x04 prefix)".into(),
        ));
    }
    if !is_valid_p256_point(&bytes) {
        return Err(PushError::Failed(
            "invalid VAPID public key: point is not on the P-256 curve".into(),
        ));
    }
    Ok(bytes)
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn normalize_subscription_key(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() {
        return Err("key is empty");
    }
    let decoded = decode_base64url(raw)?;
    if decoded.is_empty() {
        return Err("key is empty");
    }
    Ok(encode_base64url(&decoded))
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn validate_endpoint(endpoint: &str) -> Result<String, PushError> {
    if endpoint.is_empty()
        || endpoint
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(PushError::Failed(
            "PushSubscription endpoint is empty or contains invalid characters".into(),
        ));
    }
    let Some(prefix) = endpoint.get(..8) else {
        return Err(PushError::Failed(
            "PushSubscription endpoint must use the https:// scheme".into(),
        ));
    };
    if !prefix.eq_ignore_ascii_case("https://") {
        return Err(PushError::Failed(
            "PushSubscription endpoint must use the https:// scheme".into(),
        ));
    }
    let rest = &endpoint[8..];
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(PushError::Failed(
            "PushSubscription endpoint has an invalid or missing host".into(),
        ));
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((inner, tail)) = after_open.split_once(']') else {
            return Err(PushError::Failed(
                "PushSubscription endpoint has an unterminated IPv6 host".into(),
            ));
        };
        if inner.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(PushError::Failed(
                "PushSubscription endpoint has an invalid IPv6 host".into(),
            ));
        }
        let port = if tail.is_empty() {
            None
        } else if let Some(p) = tail.strip_prefix(':') {
            Some(p)
        } else {
            return Err(PushError::Failed(
                "PushSubscription endpoint has an invalid host/port".into(),
            ));
        };
        (inner, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            return Err(PushError::Failed(
                "PushSubscription endpoint IPv6 host must be bracketed".into(),
            ));
        }
        (h, Some(p))
    } else {
        (authority, None)
    };
    if host.is_empty() {
        return Err(PushError::Failed(
            "PushSubscription endpoint is missing a host".into(),
        ));
    }
    if let Some(p) = port {
        let valid_port = !p.is_empty()
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u16>().is_ok_and(|n| n >= 1);
        if !valid_port {
            return Err(PushError::Failed(
                "PushSubscription endpoint has an invalid port".into(),
            ));
        }
    }
    Ok(endpoint.to_owned())
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn build_subscription(
    endpoint: Option<&str>,
    p256dh_json: Option<&str>,
    auth_json: Option<&str>,
    p256dh_bytes: Option<&[u8]>,
    auth_bytes: Option<&[u8]>,
) -> Result<PushSubscription, PushError> {
    let endpoint = endpoint
        .ok_or_else(|| PushError::Failed("PushSubscription is missing endpoint".into()))
        .and_then(validate_endpoint)?;
    let resolve_key = |name: &str, json: Option<&str>, raw: Option<&[u8]>| {
        if let Some(val) = json
            && let Ok(norm) = normalize_subscription_key(val)
        {
            return Ok(norm);
        }
        if let Some(bytes) = raw
            && !bytes.is_empty()
        {
            return Ok(encode_base64url(bytes));
        }
        Err(PushError::Failed(format!(
            "PushSubscription is missing valid {name} key",
        )))
    };
    Ok(PushSubscription {
        endpoint,
        p256dh: resolve_key("p256dh", p256dh_json, p256dh_bytes)?,
        auth: resolve_key("auth", auth_json, auth_bytes)?,
    })
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn classify_permission_for_push(permission: Permission) -> Result<(), PushError> {
    match permission {
        Permission::Allowed | Permission::Provisional => Ok(()),
        Permission::Denied => Err(PushError::Denied),
        Permission::NotDetermined => Err(PushError::Dismissed),
        Permission::Unavailable => Err(PushError::Unsupported(
            "notifications are unavailable in this context".into(),
        )),
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn format_js_error(name: Option<&str>, message: Option<&str>) -> String {
    match (
        name.map(str::trim).filter(|s| !s.is_empty()),
        message.map(str::trim).filter(|s| !s.is_empty()),
    ) {
        (Some(n), Some(m)) => format!("{n}: {m}"),
        (Some(n), None) => n.to_owned(),
        (None, Some(m)) => m.to_owned(),
        (None, None) => "unknown browser error".to_owned(),
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn classify_js_subscribe_error(name: Option<&str>, message: Option<&str>) -> PushError {
    match name {
        Some("NotAllowedError") => PushError::Denied,
        Some("NotSupportedError") => PushError::Unsupported(format_js_error(name, message)),
        _ => PushError::Failed(format_js_error(name, message)),
    }
}

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub(crate) fn keys_match(existing: Option<&[u8]>, requested: &[u8; VAPID_PUBLIC_KEY_LEN]) -> bool {
    existing == Some(requested.as_slice())
}
