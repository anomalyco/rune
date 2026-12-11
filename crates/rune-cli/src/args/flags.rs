//! Shared flag-splitting and value helpers for the `rune` argument parsers.

use super::usage_fmt;
use crate::CliError;

fn next_value<'a>(args: &'a [String], i: &mut usize, flag: &str) -> Result<&'a str, CliError> {
    *i += 1;
    args.get(*i)
        .map(String::as_str)
        .ok_or_else(|| usage_fmt(format_args!("{flag} requires a value")))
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
