#![forbid(unsafe_code)]

//! Shared flag handling for the `rune inspect <subcommand>` parsers.

use std::path::PathBuf;

use crate::CliError;
use crate::args::{Command, parse_bool_flag, split_flag, usage_fmt, value_or_next};
use crate::inspect_mcp::MAX_WAIT_TIMEOUT_S;

use super::super::args::InspectJsonSource;

#[derive(Clone, Copy)]
pub(super) struct FlagSpec {
    window: bool,
    await_frame: bool,
    timeout: bool,
}

impl FlagSpec {
    pub(super) const NONE: Self = Self { window: false, await_frame: false, timeout: false };
    pub(super) const WINDOW: Self = Self { window: true, await_frame: false, timeout: false };
    pub(super) const WINDOW_TIMEOUT: Self = Self { window: true, await_frame: false, timeout: true };
    pub(super) const ALL: Self = Self { window: true, await_frame: true, timeout: true };
}

pub(super) struct CommonFlags {
    socket: Option<PathBuf>,
    pub(super) window: Option<String>,
    pub(super) compact: bool,
    pub(super) await_frame: Option<bool>,
    pub(super) timeout: Option<f64>,
}

impl CommonFlags {
    pub(super) fn new(socket: Option<PathBuf>, compact: bool) -> Self {
        Self { socket, window: None, compact, await_frame: None, timeout: None }
    }

    pub(super) fn require_socket(&self, sub: &str) -> Result<PathBuf, CliError> {
        self.socket
            .clone()
            .ok_or_else(|| usage_fmt(format_args!("`rune inspect {sub}` requires --socket <path>")))
    }

    fn try_consume(
        &mut self,
        args: &[String],
        i: &mut usize,
        flag: &str,
        inline: Option<&str>,
        spec: FlagSpec,
    ) -> Result<Option<bool>, CliError> {
        match flag {
            "-h" | "--help" => Ok(Some(true)),
            "--socket" => {
                self.socket = Some(PathBuf::from(value_or_next(args, i, "--socket", inline)?));
                Ok(Some(false))
            }
            "--compact" => {
                reject_inline("--compact", inline)?;
                self.compact = true;
                Ok(Some(false))
            }
            "--window" if spec.window => {
                self.window = Some(next_non_empty(args, i, "--window", inline)?);
                Ok(Some(false))
            }
            "--await-frame" if spec.await_frame => {
                self.await_frame = Some(parse_await_frame_flag(args, i, inline)?);
                Ok(Some(false))
            }
            "--no-await-frame" if spec.await_frame => {
                reject_inline("--no-await-frame", inline)?;
                self.await_frame = Some(false);
                Ok(Some(false))
            }
            "--timeout" if spec.timeout => {
                self.timeout = Some(parse_range_f64(
                    "--timeout",
                    value_or_next(args, i, "--timeout", inline)?,
                    MAX_WAIT_TIMEOUT_S,
                )?);
                Ok(Some(false))
            }
            _ => Ok(None),
        }
    }
}

pub(super) fn help_inspect() -> Command {
    Command::Help(Some("inspect".to_string()))
}

pub(super) fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(usage_fmt(format_args!("{flag} does not take a value")));
    }
    Ok(())
}

pub(super) fn unknown_arg(sub: &str, arg: &str) -> CliError {
    usage_fmt(format_args!("unknown argument for `rune inspect {sub}`: {arg}"))
}

pub(super) fn next_non_empty(
    args: &[String],
    i: &mut usize,
    flag: &str,
    inline: Option<&str>,
) -> Result<String, CliError> {
    let raw = value_or_next(args, i, flag, inline)?;
    if raw.is_empty() {
        return Err(CliError::usage([flag, " must not be empty"].concat()));
    }
    Ok(raw.to_owned())
}

pub(super) fn parse_u64_flag(flag: &str, raw: &str) -> Result<u64, CliError> {
    raw.parse::<u64>()
        .map_err(|_| invalid_value(flag, raw, "expected non-negative integer"))
}

pub(super) fn parse_range_f64(flag: &str, raw: &str, max: f64) -> Result<f64, CliError> {
    let val = raw.parse::<f64>().map_err(|_| {
        usage_fmt(format_args!("invalid {flag} '{raw}': expected number in 0..={max}"))
    })?;
    if !(val.is_finite() && (0.0..=max).contains(&val)) {
        return Err(usage_fmt(format_args!(
            "invalid {flag} '{raw}': expected finite number in 0..={max}"
        )));
    }
    Ok(val)
}

fn parse_await_frame_flag(args: &[String], i: &mut usize, inline: Option<&str>) -> Result<bool, CliError> {
    if let Some(v) = inline {
        parse_bool_flag("--await-frame", v)
    } else if let Some(next) = args.get(*i + 1).map(String::as_str)
        && matches!(next, "true" | "false")
    {
        *i += 1;
        Ok(next == "true")
    } else {
        Ok(true)
    }
}

/// `invalid <flag> '<raw>': <why>`, built off the flag-parsing path.
#[cold]
#[inline(never)]
pub(super) fn invalid_value(flag: &str, raw: &str, why: &str) -> CliError {
    usage_fmt(format_args!("invalid {flag} '{raw}': {why}"))
}

pub(super) fn parse_rect_flag(raw: &str) -> Result<[f32; 4], CliError> {
    let mut fields = raw.splitn(5, ',');
    let [Some(x), Some(y), Some(w), Some(h), None] = std::array::from_fn(|_| fields.next()) else {
        return Err(invalid_value("--rect", raw, "expected X,Y,W,H (4 comma-separated numbers)"));
    };
    let mut out = [0.0f32; 4];
    for (dst, part) in out.iter_mut().zip([x, y, w, h].map(str::trim)) {
        let n = part.parse::<f32>().map_err(|_| {
            usage_fmt(format_args!("invalid --rect '{raw}': '{part}' is not a valid finite number"))
        })?;
        if !n.is_finite() {
            return Err(invalid_value("--rect", raw, "values must be finite numbers"));
        }
        *dst = n;
    }
    if out[2] <= 0.0 || out[3] <= 0.0 {
        return Err(invalid_value("--rect", raw, "width and height must be positive"));
    }
    Ok(out)
}

pub(super) fn push_allow_keys(out: &mut Vec<String>, raw: &str) -> Result<(), CliError> {
    let before = out.len();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        out.push(part.to_owned());
    }
    if out.len() == before {
        return Err(CliError::usage("--allow-key requires at least one non-empty key"));
    }
    Ok(())
}

pub(super) fn set_json_source(
    slot: &mut Option<InspectJsonSource>,
    next: InspectJsonSource,
    sub: &str,
) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(usage_fmt(format_args!(
            "`rune inspect {sub}` accepts only one JSON payload source (inline JSON, --file, or --stdin)"
        )));
    }
    *slot = Some(next);
    Ok(())
}

pub(super) fn set_positional_path(slot: &mut Option<PathBuf>, pos: &str, sub: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(usage_fmt(format_args!(
            "unexpected extra argument for `rune inspect {sub}`: {pos}"
        )));
    }
    *slot = Some(PathBuf::from(pos));
    Ok(())
}

pub(super) fn parse_file_source(v: &str) -> InspectJsonSource {
    if v == "-" { InspectJsonSource::Stdin } else { InspectJsonSource::File(PathBuf::from(v)) }
}

pub(super) fn parse_loop(
    tail: &[String],
    common: &mut CommonFlags,
    spec: FlagSpec,
    mut on_arg: impl FnMut(&[String], &mut usize, &str, Option<&str>) -> Result<(), CliError>,
) -> Result<bool, CliError> {
    let mut i = 0;
    while i < tail.len() {
        let (flag, inline) = split_flag(tail[i].as_str());
        if let Some(help) = common.try_consume(tail, &mut i, flag, inline, spec)? {
            if help {
                return Ok(true);
            }
        } else {
            on_arg(tail, &mut i, flag, inline)?;
        }
        i += 1;
    }
    Ok(false)
}
