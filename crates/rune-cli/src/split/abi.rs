//! ABI contract for `.rune_split_points` and `rune_build_id` custom sections.

use std::collections::BTreeSet;

use crate::CliError;
use crate::args::error_fmt;

/// Custom section emitted by Rune split-point markers (`<symbol>\t<logical_name>\n`).
pub const SPLIT_POINTS_SECTION: &str = ".rune_split_points";

/// Custom section stamped into `main.wasm` with the 16-hex-char build ID.
pub const BUILD_ID_SECTION: &str = "rune_build_id";

/// Logical name reserved for the main entry module.
pub const MAIN_MODULE_NAME: &str = "main";

/// Logical name reserved for the auto-extracted shared chunk.
pub const SHARED_CHUNK_NAME: &str = "shared";

/// Synthetic import module name used by chunks to import `main` exports.
pub const MAIN_IMPORT_MODULE: &str = "__rune_main";

/// Synthetic import module name used by feature chunks to import `shared` exports.
pub const SHARED_IMPORT_MODULE: &str = "__rune_shared";

const MAX_LOGICAL_NAME_LEN: usize = 64;

/// A validated `<symbol>\t<logical_name>` entry parsed from `.rune_split_points`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SplitPoint {
    pub symbol: String,
    pub logical_name: String,
}

/// Parses and validates a single `.rune_split_points` custom section payload.
pub fn parse_split_points(data: &[u8]) -> Result<Vec<SplitPoint>, CliError> {
    parse_split_point_sections(&[data])
}

/// Merges, parses, and globally validates one or more `.rune_split_points` custom sections.
///
/// Format: one `<symbol>\t<logical_name>` pair per non-empty line.
/// Duplicate symbols across any section, malformed lines, or invalid/reserved logical chunk
/// names return a descriptive [`CliError`].
pub fn parse_split_point_sections(sections: &[&[u8]]) -> Result<Vec<SplitPoint>, CliError> {
    let mut seen_symbols = BTreeSet::new();
    let mut points = Vec::new();

    for (sec_idx, data) in sections.iter().enumerate() {
        let text = std::str::from_utf8(data).map_err(|err| {
            error_fmt(format_args!(
                "invalid UTF-8 in `{SPLIT_POINTS_SECTION}` section #{}: {err}",
                sec_idx + 1
            ))
        })?;

        for (line_idx, raw_line) in text.lines().enumerate() {
            let line_no = line_idx + 1;
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }

            let mut cols = line.split('\t');
            let symbol = cols.next().unwrap_or("");
            let Some(logical_name) = cols.next() else {
                return Err(error_fmt(format_args!(
                    "malformed `{SPLIT_POINTS_SECTION}` entry at line {line_no}: expected `<symbol>\\t<logical_name>`"
                )));
            };
            if cols.next().is_some() {
                return Err(error_fmt(format_args!(
                    "malformed `{SPLIT_POINTS_SECTION}` entry at line {line_no}: unexpected extra tab separator"
                )));
            }

            validate_symbol_name(symbol, line_no)?;
            validate_logical_name(logical_name, line_no)?;

            if !seen_symbols.insert(symbol.to_string()) {
                return Err(error_fmt(format_args!(
                    "duplicate split-point symbol `{symbol}` in `{SPLIT_POINTS_SECTION}` at line {line_no}"
                )));
            }

            points.push(SplitPoint {
                symbol: symbol.to_string(),
                logical_name: logical_name.to_string(),
            });
        }
    }

    if points.is_empty() {
        return Err(CliError::new(format!(
            "`{SPLIT_POINTS_SECTION}` custom section contains no split-point entries"
        )));
    }

    // Canonical deterministic ordering independent of linker section concatenation order.
    points.sort_by(|a, b| {
        a.logical_name
            .cmp(&b.logical_name)
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    Ok(points)
}

fn validate_symbol_name(symbol: &str, line_no: usize) -> Result<(), CliError> {
    if symbol.is_empty() {
        return Err(error_fmt(format_args!(
            "empty symbol name in `{SPLIT_POINTS_SECTION}` at line {line_no}"
        )));
    }
    if symbol.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(error_fmt(format_args!(
            "invalid symbol name `{symbol}` in `{SPLIT_POINTS_SECTION}` at line {line_no}: whitespace and control characters are not allowed"
        )));
    }
    Ok(())
}

/// Validates a logical chunk name slug (`[a-z0-9][a-z0-9_-]*`, non-reserved).
pub fn validate_logical_name(name: &str, line_no: usize) -> Result<(), CliError> {
    if name.is_empty() || name.len() > MAX_LOGICAL_NAME_LEN {
        return Err(error_fmt(format_args!(
            "invalid logical chunk name `{name}` in `{SPLIT_POINTS_SECTION}` at line {line_no}: must be 1..={MAX_LOGICAL_NAME_LEN} characters"
        )));
    }
    if name == MAIN_MODULE_NAME || name == SHARED_CHUNK_NAME {
        return Err(error_fmt(format_args!(
            "reserved logical chunk name `{name}` in `{SPLIT_POINTS_SECTION}` at line {line_no}: `main` and `shared` are reserved"
        )));
    }
    let mut bytes = name.bytes();
    let first_ok = bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let rest_ok =
        bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !first_ok || !rest_ok {
        return Err(error_fmt(format_args!(
            "invalid logical chunk name `{name}` in `{SPLIT_POINTS_SECTION}` at line {line_no}: must match `[a-z0-9][a-z0-9_-]*`"
        )));
    }
    Ok(())
}

/// Validates a 16-hex-char `rune_build_id` string.
pub fn is_valid_build_id(id: &str) -> bool {
    id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Validates a 64-hex-char BLAKE3 digest string.
pub fn is_valid_blake3_hex(hex: &str) -> bool {
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}