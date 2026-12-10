#![forbid(unsafe_code)]

//! Protocol and Rune revision/version compatibility diagnostics between `rune-cli` and a live
//! `rune-inspect` server.

use std::fmt::{self, Write as _};

use serde_json::Value;

use crate::CliError;
use crate::git_rev::is_valid_git_sha;

/// Expected `hello.protocol` identifier.
pub const INSPECT_PROTOCOL_NAME: &str = "rune-inspect";
/// Highest `rune-inspect` wire protocol version supported by this CLI build.
pub const INSPECT_PROTOCOL_VERSION: u32 = 2;
/// Lowest `rune-inspect` wire protocol version supported by this CLI build.
pub const INSPECT_PROTOCOL_MIN_VERSION: u32 = 1;

/// Client-side protocol and Rune build metadata compared against a server's `hello` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientVersionInfo<'a> {
    pub protocol_version: u32,
    pub protocol_min_version: u32,
    pub rune_version: &'a str,
    pub rune_rev: &'a str,
}

impl ClientVersionInfo<'static> {
    /// Returns the protocol and revision metadata compiled into this `rune-cli` binary.
    pub const fn current() -> Self {
        Self {
            protocol_version: INSPECT_PROTOCOL_VERSION,
            protocol_min_version: INSPECT_PROTOCOL_MIN_VERSION,
            rune_version: env!("CARGO_PKG_VERSION"),
            rune_rev: crate::BUILD_REV,
        }
    }
}

/// Severity of a client/server version or protocol discrepancy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompatSeverity {
    /// Wire protocol is still usable, but revisions or minor protocol versions diverge.
    Warning,
    /// Protocol name, version range, or requested method is incompatible with the server.
    Incompatible,
}

/// Actionable client/server compatibility diagnostic surfaced on stderr or RPC errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatDiagnostic {
    pub severity: CompatSeverity,
    pub message: String,
}

/// Returns `true` when two Rune git revisions refer to the same commit (case-insensitive exact
/// match or 7..=40-char hex prefix match between a Cargo short checkout rev and a full SHA).
pub fn revs_match(a: &str, b: &str) -> bool {
    let a = a.trim();
    let b = b.trim();
    if a.is_empty() || b.is_empty() {
        return true;
    }
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    if is_valid_git_sha(a) && is_valid_git_sha(b) {
        let n = a.len().min(b.len());
        return a.as_bytes()[..n].eq_ignore_ascii_case(&b.as_bytes()[..n]);
    }
    false
}

/// Formats a Rune revision concisely for diagnostics (9-char hex prefix for full SHAs).
pub fn short_rev(rev: &str) -> &str {
    let trimmed = rev.trim();
    if trimmed.len() > 10 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        &trimmed[..9]
    } else {
        trimmed
    }
}

fn format_rev_label(rev: Option<&str>) -> &str {
    match rev.map(str::trim).filter(|s| !s.is_empty()) {
        Some(r) => short_rev(r),
        None => "unknown",
    }
}

struct OptVersion(Option<u32>);

impl fmt::Display for OptVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(v) => write!(f, "v{v}"),
            None => f.write_str("unknown"),
        }
    }
}

struct CommaMethods<'a>(&'a [Value]);

impl fmt::Display for CommaMethods<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut first = true;
        for m in self.0.iter().filter_map(Value::as_str) {
            if !first {
                f.write_str(", ")?;
            }
            first = false;
            f.write_str(m)?;
        }
        Ok(())
    }
}

fn parse_u32_field(val: &Value, key: &str) -> Option<u32> {
    val.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
}

/// Compares a server's `hello` result against `client` (and optional `requested_method`) and
/// returns an actionable diagnostic whenever protocol, method availability, or Rune revision
/// diverges.
pub fn check_hello_compatibility(
    hello: &Value,
    client: &ClientVersionInfo<'_>,
    requested_method: Option<&str>,
) -> Option<CompatDiagnostic> {
    let server_proto = hello.get("protocol").and_then(Value::as_str);
    if let Some(proto) = server_proto
        && proto != INSPECT_PROTOCOL_NAME
    {
        return Some(CompatDiagnostic {
            severity: CompatSeverity::Incompatible,
            message: format!(
                "unexpected inspect protocol {proto:?} (client expects {INSPECT_PROTOCOL_NAME:?})"
            ),
        });
    }

    let server_rev = hello
        .get("runeRev")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let server_pkg_ver = hello
        .get("runeVersion")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let client_rev = (!client.rune_rev.trim().is_empty()).then_some(client.rune_rev.trim());

    let server_ver = parse_u32_field(hello, "version");
    let server_min = parse_u32_field(hello, "minVersion").or(server_ver);

    if let (Some(s_ver), Some(s_min)) = (server_ver, server_min) {
        let s_rev_lbl = format_rev_label(server_rev);
        let c_rev_lbl = format_rev_label(client_rev);

        if s_min > client.protocol_version {
            return Some(CompatDiagnostic {
                severity: CompatSeverity::Incompatible,
                message: format!(
                    "inspect protocol mismatch: server requires v{s_min}..=v{s_ver} (rev {s_rev_lbl}), \
                     but rune-cli supports v{}..=v{} (rev {c_rev_lbl}); reinstall rune-cli from the server's Rune pin",
                    client.protocol_min_version, client.protocol_version
                ),
            });
        }
        if s_ver < client.protocol_min_version {
            return Some(CompatDiagnostic {
                severity: CompatSeverity::Incompatible,
                message: format!(
                    "inspect protocol mismatch: server speaks v{s_ver} (rev {s_rev_lbl}), \
                     but rune-cli requires at least v{} (rev {c_rev_lbl}); update the app's Rune pin or use a matching rune-cli",
                    client.protocol_min_version
                ),
            });
        }
    }

    if let (Some(method), Some(methods_arr)) = (
        requested_method,
        hello.get("methods").and_then(Value::as_array),
    ) {
        let mut any_method = false;
        let mut has_method = false;
        for m in methods_arr.iter().filter_map(Value::as_str) {
            any_method = true;
            if m == method {
                has_method = true;
                break;
            }
        }
        if any_method && !has_method {
            let ver_lbl = OptVersion(server_ver);
            let s_rev_lbl = format_rev_label(server_rev);
            let c_rev_lbl = format_rev_label(client_rev);
            let supported = CommaMethods(methods_arr);
            return Some(CompatDiagnostic {
                severity: CompatSeverity::Incompatible,
                message: format!(
                    "method {method:?} is not supported by this server (protocol {ver_lbl}, \
                     server rev {s_rev_lbl}, client rev {c_rev_lbl}; supported: {supported})"
                ),
            });
        }
    }

    if let (Some(s_ver), Some(s_min)) = (server_ver, server_min)
        && s_ver != client.protocol_version
    {
        let s_rev_lbl = format_rev_label(server_rev);
        let c_rev_lbl = format_rev_label(client_rev);
        let detail = if s_ver < client.protocol_version {
            format!(
                "inspect protocol skew: server speaks v{s_ver} while rune-cli supports v{} \
                 (newer commands may be unavailable; server rev {s_rev_lbl}, client rev {c_rev_lbl})",
                client.protocol_version
            )
        } else {
            format!(
                "inspect protocol skew: server speaks v{s_ver} (min v{s_min}) while rune-cli supports up to v{} \
                 (server rev {s_rev_lbl}, client rev {c_rev_lbl}; reinstall rune-cli to use newer methods)",
                client.protocol_version
            )
        };
        return Some(CompatDiagnostic {
            severity: CompatSeverity::Warning,
            message: detail,
        });
    }

    if let (Some(s_rev), Some(c_rev)) = (server_rev, client_rev)
        && !revs_match(c_rev, s_rev)
    {
        let ver_note = server_ver
            .map(|v| format!("protocol v{v} is compatible; "))
            .unwrap_or_default();
        let s_short = short_rev(s_rev);
        let c_short = short_rev(c_rev);
        return Some(CompatDiagnostic {
            severity: CompatSeverity::Warning,
            message: format!(
                "rune inspect revision mismatch: client rev {c_short} differs from server rev {s_short} \
                 ({ver_note}reinstall rune-cli at {s_short} to align pins)"
            ),
        });
    }

    if let Some(s_pkg) = server_pkg_ver
        && !client.rune_version.is_empty()
        && s_pkg != client.rune_version
    {
        let ver_note = server_ver
            .map(|v| format!(" (protocol v{v} is compatible)"))
            .unwrap_or_default();
        return Some(CompatDiagnostic {
            severity: CompatSeverity::Warning,
            message: format!(
                "rune inspect version mismatch: client v{} differs from server v{s_pkg}{ver_note}",
                client.rune_version
            ),
        });
    }

    None
}

/// Formats a JSON-RPC error object, enriching protocol/method/param errors (`-32600`, `-32601`,
/// `-32602`) with client/server compatibility diagnostics when `hello` metadata is available.
pub fn format_rpc_error_with_compat(
    method: &str,
    err: &Value,
    hello: Option<&Value>,
    client: &ClientVersionInfo<'_>,
) -> CliError {
    let code = &err["code"];
    let message = err["message"].as_str().unwrap_or("unknown error");
    let mut text = if let Some(data) = err.get("data").filter(|d| !d.is_null()) {
        format!("{method} failed ({code}): {message} ({data})")
    } else {
        format!("{method} failed ({code}): {message}")
    };

    let is_compat_error = matches!(code.as_i64(), Some(-32602..=-32600));
    if is_compat_error && let Some(h) = hello {
        if let Some(diag) = check_hello_compatibility(h, client, Some(method)) {
            text.push_str("; hint: ");
            text.push_str(&diag.message);
        } else if code.as_i64() == Some(-32601)
            && h.get("runeRev").and_then(Value::as_str).is_none()
            && !client.rune_rev.trim().is_empty()
        {
            let ver = OptVersion(parse_u32_field(h, "version"));
            write!(
                text,
                "; hint: server did not report runeRev (older Rune pin; protocol {ver}, client rev {})",
                short_rev(client.rune_rev)
            )
            .ok();
        }
    }

    CliError::new(text)
}
