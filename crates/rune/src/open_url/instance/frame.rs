//! Byte-safe wire framing and launch payload for [`single_instance`](crate::single_instance).
//!
//! Protocol v3 (`MAGIC_V3`) frames the launch id, optional activation token, optional caller
//! working directory, and raw `OsString` arguments as length-prefixed TLV records:
//!
//! ```text
//! MAGIC_V3 (16 bytes) | body_len: u32 LE | record*
//! record = tag: u8 | len: u32 LE | payload: [u8; len]
//! ```
//!
//! On Unix, `OsString` values are encoded as their raw `OsStrExt::as_bytes()` byte sequences so
//! valid non-UTF-8 filenames round-trip without loss or panicking. On Windows, `OsString` values
//! are encoded as raw little-endian UTF-16/WTF-16 code units (`OsStrExt::encode_wide()`) so
//! unpaired surrogates round-trip without loss.
//!
//! Legacy v2 (`MAGIC_V2`, NUL-separated UTF-8) remains accepted on the receiving side.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Command-line arguments and working directory forwarded from a secondary launch by
/// [`single_instance`](crate::single_instance) to [`App::on_open_args`](crate::App::on_open_args).
///
/// `args` holds every argument after the executable name (`argv[1..]`) as raw [`OsString`]s,
/// preserving non-UTF-8 Unix filenames and arbitrary flags verbatim. `cwd` holds the secondary
/// process's working directory when available, so relative paths in `args` can be resolved against
/// the caller's directory rather than the primary process's.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LaunchArgs {
    /// Raw command-line arguments after the executable name (`argv[1..]`).
    pub args: Vec<OsString>,
    /// The invoking process's working directory, when known.
    pub cwd: Option<PathBuf>,
}

impl LaunchArgs {
    /// Builds a [`LaunchArgs`] payload from raw arguments and an optional working directory.
    pub fn new(args: Vec<OsString>, cwd: Option<PathBuf>) -> Self {
        Self { args, cwd }
    }

    /// Raw command-line arguments after the executable name (`argv[1..]`).
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// The invoking process's working directory, when known.
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd.as_deref()
    }
}

/// Legacy v2 message prefix: `u32` LE body length followed by NUL-separated UTF-8 strings.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const MAGIC_V2: &[u8] = b"rune-instance 2\0";
/// v3 message prefix: `u32` LE body length followed by length-prefixed TLV records.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const MAGIC_V3: &[u8] = b"rune-instance 3\0";
/// Shared byte length of `MAGIC_V2` and `MAGIC_V3`.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const MAGIC_LEN: usize = 16;
/// Byte length of the v2/v3 header (`MAGIC_*` plus little-endian `u32` body length).
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const HEAD_LEN: usize = MAGIC_LEN + 4;

/// Legacy v2 argument prefix that carries a launch's deduplication id.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const ID_ARG: &str = "--rune-launch-id=";
/// Legacy v2 argument prefix that carries a Linux launch's activation token.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) const TOKEN_ARG: &str = "--rune-activation-token=";

#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
const TAG_ID: u8 = 1;
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
const TAG_TOKEN: u8 = 2;
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
const TAG_CWD: u8 = 3;
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
const TAG_ARG: u8 = 4;

/// Decoded v3 TLV records before platform `OsString` conversion.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RawFrame {
    pub(super) id: Option<String>,
    pub(super) token: Option<String>,
    pub(super) cwd: Option<Vec<u8>>,
    pub(super) args: Vec<Vec<u8>>,
}

/// Decoded single-instance launch message (from v3, v2, or Windows v1).
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DecodedMessage {
    pub(super) id: Option<String>,
    pub(super) token: Option<String>,
    pub(super) cwd: Option<PathBuf>,
    pub(super) args: Vec<OsString>,
}

#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
fn push_record(body: &mut Vec<u8>, tag: u8, payload: &[u8]) {
    let Ok(len) = u32::try_from(payload.len()) else { return };
    body.push(tag);
    body.extend_from_slice(&len.to_le_bytes());
    body.extend_from_slice(payload);
}

/// Encodes raw byte records into a complete v3 wire message (`MAGIC_V3`, length, TLV body).
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) fn encode_v3_raw(
    id: &str,
    token: Option<&str>,
    cwd: Option<&[u8]>,
    args: &[&[u8]],
) -> Vec<u8> {
    // One buffer sized for every record (5 header bytes each): write the head with a zero body
    // length, append the records in place, then patch the length, instead of a second body copy.
    let payload = id.len() + token.map_or(0, str::len) + cwd.map_or(0, <[u8]>::len) + args.iter().map(|a| a.len()).sum::<usize>();
    let mut message = Vec::with_capacity(HEAD_LEN + 5 * (3 + args.len()) + payload);
    message.extend_from_slice(MAGIC_V3);
    message.extend_from_slice(&[0; 4]);
    if !id.is_empty() {
        push_record(&mut message, TAG_ID, id.as_bytes());
    }
    if let Some(token) = token.filter(|t| !t.is_empty()) {
        push_record(&mut message, TAG_TOKEN, token.as_bytes());
    }
    if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
        push_record(&mut message, TAG_CWD, cwd);
    }
    for arg in args {
        push_record(&mut message, TAG_ARG, arg);
    }
    let body_len = (message.len() - HEAD_LEN) as u32;
    message[MAGIC_LEN..HEAD_LEN].copy_from_slice(&body_len.to_le_bytes());
    message
}

/// Decodes a v3 TLV body into raw byte records; returns `None` on truncation or invalid UTF-8 in
/// metadata tags (`TAG_ID`, `TAG_TOKEN`). Unknown tags with valid lengths are skipped for forward
/// compatibility.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) fn decode_v3_raw(body: &[u8]) -> Option<RawFrame> {
    let mut id = None;
    let mut token = None;
    let mut cwd = None;
    let mut args = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let tag = *body.get(i)?;
        let len_bytes: [u8; 4] = body.get(i + 1..i + 5)?.try_into().ok()?;
        let len = u32::from_le_bytes(len_bytes) as usize;
        let start = i.checked_add(5)?;
        let end = start.checked_add(len)?;
        let payload = body.get(start..end)?;
        match tag {
            TAG_ID => {
                let s = std::str::from_utf8(payload).ok()?;
                if !s.is_empty() && id.is_none() {
                    id = Some(s.to_owned());
                }
            }
            TAG_TOKEN => {
                let s = std::str::from_utf8(payload).ok()?;
                if !s.is_empty() && token.is_none() {
                    token = Some(s.to_owned());
                }
            }
            TAG_CWD => {
                if !payload.is_empty() && cwd.is_none() {
                    cwd = Some(payload.to_vec());
                }
            }
            TAG_ARG => args.push(payload.to_vec()),
            _ => {}
        }
        i = end;
    }
    Some(RawFrame { id, token, cwd, args })
}

#[cfg(all(unix, any(test, target_os = "linux", target_os = "macos")))]
fn os_to_wire(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    s.as_bytes().to_vec()
}

#[cfg(all(unix, any(test, target_os = "linux", target_os = "macos")))]
fn wire_to_os(bytes: Vec<u8>) -> Option<OsString> {
    use std::os::unix::ffi::OsStringExt;
    Some(OsString::from_vec(bytes))
}

#[cfg(all(windows, any(test, target_os = "windows")))]
fn os_to_wire(s: &std::ffi::OsStr) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().flat_map(u16::to_le_bytes).collect()
}

#[cfg(all(windows, any(test, target_os = "windows")))]
fn wire_to_os(bytes: Vec<u8>) -> Option<OsString> {
    use std::os::windows::ffi::OsStringExt;
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let wide: Vec<u16> = bytes.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    Some(OsString::from_wide(&wide))
}

#[cfg(all(test, not(any(unix, windows))))]
fn os_to_wire(s: &std::ffi::OsStr) -> Vec<u8> {
    s.to_string_lossy().into_owned().into_bytes()
}

#[cfg(all(test, not(any(unix, windows))))]
fn wire_to_os(bytes: Vec<u8>) -> Option<OsString> {
    String::from_utf8(bytes).ok().map(OsString::from)
}

/// Encodes native OS launch arguments and working directory into a complete v3 wire message.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) fn encode_v3(
    id: &str,
    token: Option<&str>,
    cwd: Option<&Path>,
    args: &[OsString],
) -> Vec<u8> {
    let cwd_bytes = cwd.map(|p| os_to_wire(p.as_os_str()));
    let arg_bytes: Vec<Vec<u8>> = args.iter().map(|a| os_to_wire(a.as_os_str())).collect();
    let arg_slices: Vec<&[u8]> = arg_bytes.iter().map(Vec::as_slice).collect();
    encode_v3_raw(id, token, cwd_bytes.as_deref(), &arg_slices)
}

/// Decodes a v3 TLV body into native [`OsString`] arguments and optional working directory.
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) fn decode_v3(body: &[u8]) -> Option<DecodedMessage> {
    let raw = decode_v3_raw(body)?;
    let cwd = match raw.cwd {
        Some(bytes) => Some(PathBuf::from(wire_to_os(bytes)?)),
        None => None,
    };
    let mut args = Vec::with_capacity(raw.args.len());
    for bytes in raw.args {
        args.push(wire_to_os(bytes)?);
    }
    Some(DecodedMessage { id: raw.id, token: raw.token, cwd, args })
}

/// Decodes a legacy v2 (or Windows v1) NUL-separated UTF-8 body into a [`DecodedMessage`].
#[cfg(any(test, target_os = "windows", target_os = "linux", target_os = "macos"))]
pub(super) fn decode_v2(body: &[u8]) -> Option<DecodedMessage> {
    let text = std::str::from_utf8(body).ok()?;
    let mut id = None;
    let mut token = None;
    let mut args = Vec::new();
    for part in text.split('\0').filter(|a| !a.is_empty()) {
        if let Some(rest) = part.strip_prefix(ID_ARG) {
            if !rest.is_empty() && id.is_none() {
                id = Some(rest.to_owned());
            }
        } else if let Some(rest) = part.strip_prefix(TOKEN_ARG) {
            if !rest.is_empty() && token.is_none() {
                token = Some(rest.to_owned());
            }
        } else {
            args.push(OsString::from(part));
        }
    }
    Some(DecodedMessage { id, token, cwd: None, args })
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
