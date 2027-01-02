//! Shared flag-splitting and value helpers for the `rune` argument parsers.

use super::usage_fmt;
use crate::CliError;

fn next_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .filter(|v| !is_flag_token(v))
        .ok_or_else(|| usage_fmt(format_args!("{flag} requires a value")))
}

/// Rejects `--`, any `--*` flag, and single-letter short flags (such as `-h` or `-p`) as a
/// separate-arg value, while keeping `-` (stdin or ad-hoc signing) and negative numbers valid.
/// Use `--flag=value` for literal flag-shaped values.
fn is_flag_token(arg: &str) -> bool {
    arg.starts_with("--") || matches!(arg.as_bytes(), [b'-', c] if c.is_ascii_alphabetic())
}

pub(crate) fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) if k.starts_with("--") => (k, Some(v)),
        _ => (arg, None),
    }
}

pub(crate) fn value_or_next<'a>(
    args: &'a [String],
    i: &mut usize,
    flag: &str,
    inline: Option<&'a str>,
) -> Result<&'a str, CliError> {
    match inline {
        Some(v) => Ok(v),
        None => next_value(args, i, flag),
    }
}

pub(crate) fn parse_bool_flag(flag: &str, value: &str) -> Result<bool, CliError> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(usage_fmt(format_args!(
            "invalid {flag} '{other}'; expected true or false"
        ))),
    }
}
