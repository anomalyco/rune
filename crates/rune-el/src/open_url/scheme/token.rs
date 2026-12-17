//! Opaque, string-serializable restore token returned by
//! [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme) and consumed by
//! [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme).

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use super::{UrlSchemeError, UrlSchemeHandler, check};

const PREFIX: &str = "rune-url-scheme-restore:v1:";
const MAX_TOKEN_LEN: usize = 65_536;

/// Win32 registry value types whose payloads must be UTF-16 NUL-terminated.
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_MULTI_SZ: u32 = 7;

/// Opaque snapshot of a URL scheme's previous handler captured right before
/// [`AppHandle::claim_url_scheme`](crate::AppHandle::claim_url_scheme) claims the scheme.
///
/// Persist the token as a string via [`Self::as_str`] / [`fmt::Display`] (or via `serde` when
/// Rune's `json` feature is enabled), reload it with [`FromStr`], and pass it to
/// [`AppHandle::restore_url_scheme`](crate::AppHandle::restore_url_scheme) to hand the scheme
/// back if this app is still the active default.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UrlSchemeRestoreToken {
    raw: String,
}

impl UrlSchemeRestoreToken {
    /// Returns the opaque string form of this restore token for persistence.
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    #[doc(hidden)] pub fn encode(scheme: &str, payload: &RestorePayload) -> Result<Self, UrlSchemeError> {
        let mut raw = String::with_capacity(PREFIX.len() + scheme.len() + 32);
        raw.push_str(PREFIX);
        match payload {
            RestorePayload::Headless { previous } => {
                raw.push_str("headless:");
                raw.push_str(scheme);
                raw.push(':');
                match previous {
                    None => raw.push_str("none"),
                    Some(h) => {
                        raw.push_str("prev:");
                        push_opt_hex(&mut raw, h.name.as_deref());
                        raw.push(';');
                        push_opt_hex(&mut raw, h.path.as_deref());
                        raw.push(';');
                        push_opt_hex(&mut raw, h.id.as_deref());
                        raw.push(';');
                        raw.push(if h.is_current_app { '1' } else { '0' });
                    }
                }
            }
            RestorePayload::Linux { mimeapps_file, previous_desktop_id } => {
                raw.push_str("linux:");
                raw.push_str(scheme);
                raw.push_str(":file=");
                push_hex(&mut raw, mimeapps_file.as_bytes());
                match previous_desktop_id {
                    None => raw.push_str(";none"),
                    Some(id) => {
                        raw.push_str(";id=");
                        push_hex(&mut raw, id.as_bytes());
                    }
                }
            }
            RestorePayload::Macos { previous_app_path } => {
                raw.push_str("macos:");
                raw.push_str(scheme);
                raw.push(':');
                match previous_app_path {
                    None => raw.push_str("none"),
                    Some(path) => {
                        raw.push_str("path=");
                        push_hex(&mut raw, path.as_bytes());
                    }
                }
            }
            RestorePayload::Windows(snapshot) => {
                raw.push_str("windows:");
                raw.push_str(scheme);
                raw.push(':');
                match snapshot {
                    WindowsHkcuSnapshot::Absent => raw.push_str("absent"),
                    WindowsHkcuSnapshot::Present { def, proto, icon, cmd } => {
                        raw.push_str("hkcu:");
                        let mut first = true;
                        for (slot, val) in [
                            ("def", def.as_ref()),
                            ("proto", proto.as_ref()),
                            ("icon", icon.as_ref()),
                            ("cmd", cmd.as_ref()),
                        ] {
                            let Some(val) = val else { continue };
                            if !first {
                                raw.push(';');
                            }
                            first = false;
                            raw.push_str(slot);
                            raw.push('=');
                            raw.push_str(&val.ty.to_string());
                            raw.push(':');
                            push_hex(&mut raw, &val.bytes);
                        }
                    }
                }
            }
        }
        parse_raw(&raw).map_err(|_| {
            UrlSchemeError::Failed(
                "previous URL scheme handler cannot be encoded into a valid restore token".into(),
            )
        })?;
        Ok(Self { raw })
    }

    #[doc(hidden)] pub fn decode(&self) -> Result<(String, RestorePayload), UrlSchemeError> {
        parse_raw(&self.raw)
    }

    #[doc(hidden)] pub fn decode_for_scheme(
        &self,
        expected_scheme: &str,
    ) -> Result<RestorePayload, UrlSchemeError> {
        let (scheme, payload) = self.decode()?;
        if scheme != expected_scheme {
            return Err(UrlSchemeError::Failed(
                "restore token does not match the requested URL scheme".into(),
            ));
        }
        Ok(payload)
    }
}

impl fmt::Display for UrlSchemeRestoreToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for UrlSchemeRestoreToken {
    type Err = UrlSchemeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_raw(s)?;
        Ok(Self { raw: s.to_owned() })
    }
}

#[cfg(feature = "json")]
impl serde::Serialize for UrlSchemeRestoreToken {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.raw)
    }
}

#[cfg(feature = "json")]
impl<'de> serde::Deserialize<'de> for UrlSchemeRestoreToken {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct TokenVisitor;

        impl serde::de::Visitor<'_> for TokenVisitor {
            type Value = UrlSchemeRestoreToken;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a Rune URL scheme restore token string")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                UrlSchemeRestoreToken::from_str(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(TokenVisitor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct HeadlessHandlerSnapshot {
    pub name: Option<String>,
    pub path: Option<String>,
    pub id: Option<String>,
    pub is_current_app: bool,
}

impl HeadlessHandlerSnapshot {
    #[doc(hidden)] pub fn from_handler(h: &UrlSchemeHandler) -> Self {
        Self {
            name: h.name.clone(),
            path: h.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            id: h.id.clone(),
            is_current_app: h.is_current_app,
        }
    }

    #[doc(hidden)] pub fn into_handler(self) -> UrlSchemeHandler {
        UrlSchemeHandler {
            name: self.name,
            path: self.path.map(PathBuf::from),
            id: self.id,
            is_current_app: self.is_current_app,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
#[doc(hidden)] pub struct RegValueSnapshot {
    pub ty: u32,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
#[doc(hidden)] pub enum WindowsHkcuSnapshot {
    Absent,
    Present {
        def: Option<RegValueSnapshot>,
        proto: Option<RegValueSnapshot>,
        icon: Option<RegValueSnapshot>,
        cmd: Option<RegValueSnapshot>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
#[doc(hidden)] pub enum RestorePayload {
    Headless { previous: Option<HeadlessHandlerSnapshot> },
    Linux { mimeapps_file: String, previous_desktop_id: Option<String> },
    Macos { previous_app_path: Option<String> },
    Windows(WindowsHkcuSnapshot),
}

fn parse_raw(raw: &str) -> Result<(String, RestorePayload), UrlSchemeError> {
    if raw.len() > MAX_TOKEN_LEN || !raw.is_ascii() {
        return Err(UrlSchemeError::Invalid);
    }
    let rest = raw.strip_prefix(PREFIX).ok_or(UrlSchemeError::Invalid)?;
    let (platform, rest) = rest.split_once(':').ok_or(UrlSchemeError::Invalid)?;
    let (scheme_raw, body) = rest.split_once(':').ok_or(UrlSchemeError::Invalid)?;
    let scheme = check(scheme_raw)?;
    if scheme != scheme_raw {
        return Err(UrlSchemeError::Invalid);
    }
    let payload = match platform {
        "headless" => parse_headless_body(body)?,
        "linux" => parse_linux_body(body)?,
        "macos" => parse_macos_body(body)?,
        "windows" => parse_windows_body(body)?,
        _ => return Err(UrlSchemeError::Invalid),
    };
    Ok((scheme, payload))
}

fn parse_headless_body(body: &str) -> Result<RestorePayload, UrlSchemeError> {
    if body == "none" {
        return Ok(RestorePayload::Headless { previous: None });
    }
    let rest = body.strip_prefix("prev:").ok_or(UrlSchemeError::Invalid)?;
    let mut parts = rest.split(';');
    let name = decode_opt_utf8(parts.next().ok_or(UrlSchemeError::Invalid)?)?;
    let path = decode_opt_utf8(parts.next().ok_or(UrlSchemeError::Invalid)?)?;
    let id = decode_opt_utf8(parts.next().ok_or(UrlSchemeError::Invalid)?)?;
    let flag = parts.next().ok_or(UrlSchemeError::Invalid)?;
    if parts.next().is_some() {
        return Err(UrlSchemeError::Invalid);
    }
    let is_current_app = match flag {
        "0" => false,
        "1" => true,
        _ => return Err(UrlSchemeError::Invalid),
    };
    Ok(RestorePayload::Headless {
        previous: Some(HeadlessHandlerSnapshot { name, path, id, is_current_app }),
    })
}

/// Validates a persisted per-user `$XDG_CONFIG_HOME` `mimeapps.list` filename: either
/// `"mimeapps.list"` or `"<desktop>-mimeapps.list"` where `<desktop>` is non-empty lowercase
/// ASCII alphanumeric / `-` / `_` (no path separators, traversal, or control characters).
#[doc(hidden)] pub fn is_valid_mimeapps_filename(name: &str) -> bool {
    if name == "mimeapps.list" {
        return true;
    }
    let Some(prefix) = name.strip_suffix("-mimeapps.list") else {
        return false;
    };
    !prefix.is_empty()
        && prefix
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
}

fn parse_linux_body(body: &str) -> Result<RestorePayload, UrlSchemeError> {
    let rest = body.strip_prefix("file=").ok_or(UrlSchemeError::Invalid)?;
    let (file_hex, prev_part) = rest.split_once(';').ok_or(UrlSchemeError::Invalid)?;
    let mimeapps_file = decode_utf8_hex(file_hex)?;
    if !is_valid_mimeapps_filename(&mimeapps_file) {
        return Err(UrlSchemeError::Invalid);
    }
    let previous_desktop_id = if prev_part == "none" {
        None
    } else {
        let hex = prev_part.strip_prefix("id=").ok_or(UrlSchemeError::Invalid)?;
        let id = decode_utf8_hex(hex)?;
        if id.is_empty() || id.contains('\0') {
            return Err(UrlSchemeError::Invalid);
        }
        Some(id)
    };
    Ok(RestorePayload::Linux { mimeapps_file, previous_desktop_id })
}

fn parse_macos_body(body: &str) -> Result<RestorePayload, UrlSchemeError> {
    if body == "none" {
        return Ok(RestorePayload::Macos { previous_app_path: None });
    }
    let hex = body.strip_prefix("path=").ok_or(UrlSchemeError::Invalid)?;
    let path = decode_utf8_hex(hex)?;
    if path.is_empty() || path.contains('\0') {
        return Err(UrlSchemeError::Invalid);
    }
    Ok(RestorePayload::Macos { previous_app_path: Some(path) })
}

fn parse_windows_body(body: &str) -> Result<RestorePayload, UrlSchemeError> {
    if body == "absent" {
        return Ok(RestorePayload::Windows(WindowsHkcuSnapshot::Absent));
    }
    let rest = body.strip_prefix("hkcu:").ok_or(UrlSchemeError::Invalid)?;
    let mut def = None;
    let mut proto = None;
    let mut icon = None;
    let mut cmd = None;
    if !rest.is_empty() {
        for item in rest.split(';') {
            let (slot, value_part) = item.split_once('=').ok_or(UrlSchemeError::Invalid)?;
            let (ty_str, hex) = value_part.split_once(':').ok_or(UrlSchemeError::Invalid)?;
            let ty: u32 = ty_str.parse().map_err(|_| UrlSchemeError::Invalid)?;
            let bytes = decode_hex(hex)?;
            if matches!(ty, REG_SZ | REG_EXPAND_SZ | REG_MULTI_SZ)
                && (bytes.len() < 2
                    || bytes.len() % 2 != 0
                    || bytes[bytes.len() - 2] != 0
                    || bytes[bytes.len() - 1] != 0)
            {
                return Err(UrlSchemeError::Invalid);
            }
            let snap = RegValueSnapshot { ty, bytes };
            let target = match slot {
                "def" => &mut def,
                "proto" => &mut proto,
                "icon" => &mut icon,
                "cmd" => &mut cmd,
                _ => return Err(UrlSchemeError::Invalid),
            };
            if target.is_some() {
                return Err(UrlSchemeError::Invalid);
            }
            *target = Some(snap);
        }
    }
    Ok(RestorePayload::Windows(WindowsHkcuSnapshot::Present { def, proto, icon, cmd }))
}

fn push_opt_hex(out: &mut String, val: Option<&str>) {
    match val {
        None => out.push('-'),
        Some(s) => {
            out.push('+');
            push_hex(out, s.as_bytes());
        }
    }
}

fn decode_opt_utf8(raw: &str) -> Result<Option<String>, UrlSchemeError> {
    if raw == "-" {
        return Ok(None);
    }
    let hex = raw.strip_prefix('+').ok_or(UrlSchemeError::Invalid)?;
    decode_utf8_hex(hex).map(Some)
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.reserve(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, UrlSchemeError> {
    if hex.len() % 2 != 0 {
        return Err(UrlSchemeError::Invalid);
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        let hi = from_hex_digit(pair[0]).ok_or(UrlSchemeError::Invalid)?;
        let lo = from_hex_digit(pair[1]).ok_or(UrlSchemeError::Invalid)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn decode_utf8_hex(hex: &str) -> Result<String, UrlSchemeError> {
    let bytes = decode_hex(hex)?;
    String::from_utf8(bytes).map_err(|_| UrlSchemeError::Invalid)
}

fn from_hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}