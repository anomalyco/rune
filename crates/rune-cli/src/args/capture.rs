//! Parser for `rune capture` and its `inspect`, `diff`, and `save` subcommands.

use std::path::PathBuf;

use super::{
    CaptureCommand, CaptureDiffArgs, CaptureInspectArgs, CaptureSaveArgs, Command, split_flag,
    usage_fmt, value_or_next,
};
use crate::CliError;

pub(super) fn parse_capture(args: &[String]) -> Result<Command, CliError> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Ok(Command::Help(Some("capture".to_string())));
    };
    match sub {
        "-h" | "--help" => Ok(Command::Help(Some("capture".to_string()))),
        "inspect" => {
            let mut path: Option<PathBuf> = None;
            let mut json = false;
            for raw in &args[1..] {
                match raw.as_str() {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--json" => json = true,
                    other if other.starts_with('-') => {
                        return Err(usage_fmt(format_args!(
                            "unknown flag for `rune capture inspect`: {other}"
                        )));
                    }
                    pos => {
                        if path.is_some() {
                            return Err(usage_fmt(format_args!(
                                "unexpected extra argument for `rune capture inspect`: {pos}"
                            )));
                        }
                        path = Some(PathBuf::from(pos));
                    }
                }
            }
            let path = path.ok_or_else(|| {
                CliError::usage("`rune capture inspect` requires a <file.runecap> path")
            })?;
            Ok(Command::Capture(CaptureCommand::Inspect(
                CaptureInspectArgs { path, json },
            )))
        }
        "diff" => {
            let mut base: Option<PathBuf> = None;
            let mut other: Option<PathBuf> = None;
            let mut json = false;
            for raw in &args[1..] {
                match raw.as_str() {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--json" => json = true,
                    flag if flag.starts_with('-') => {
                        return Err(usage_fmt(format_args!(
                            "unknown flag for `rune capture diff`: {flag}"
                        )));
                    }
                    pos => {
                        if base.is_none() {
                            base = Some(PathBuf::from(pos));
                        } else if other.is_none() {
                            other = Some(PathBuf::from(pos));
                        } else {
                            return Err(usage_fmt(format_args!(
                                "unexpected extra argument for `rune capture diff`: {pos}"
                            )));
                        }
                    }
                }
            }
            let (Some(base), Some(other)) = (base, other) else {
                return Err(CliError::usage(
                    "`rune capture diff` requires <base.runecap> <other.runecap>",
                ));
            };
            Ok(Command::Capture(CaptureCommand::Diff(CaptureDiffArgs {
                base,
                other,
                json,
            })))
        }
        "save" => {
            let mut socket: Option<PathBuf> = None;
            let mut out: Option<PathBuf> = None;
            let mut window: Option<String> = None;
            let mut max_bytes: Option<usize> = None;
            let mut build_id: Option<String> = None;
            let mut json = false;
            let tail = &args[1..];
            let mut i = 0;
            while i < tail.len() {
                let (flag, inline) = split_flag(tail[i].as_str());
                match flag {
                    "-h" | "--help" => return Ok(Command::Help(Some("capture".to_string()))),
                    "--socket" => {
                        socket = Some(PathBuf::from(value_or_next(
                            tail, &mut i, "--socket", inline,
                        )?));
                    }
                    "--out" => {
                        out = Some(PathBuf::from(value_or_next(tail, &mut i, "--out", inline)?));
                    }
                    "--window" => {
                        window = Some(value_or_next(tail, &mut i, "--window", inline)?.to_owned());
                    }
                    "--max-bytes" => {
                        let v = value_or_next(tail, &mut i, "--max-bytes", inline)?;
                        max_bytes = Some(v.parse::<usize>().map_err(|_| {
                            usage_fmt(format_args!("invalid --max-bytes '{v}': expected integer"))
                        })?);
                    }
                    "--build-id" => {
                        build_id =
                            Some(value_or_next(tail, &mut i, "--build-id", inline)?.to_owned());
                    }
                    "--json" => json = true,
                    other => {
                        return Err(usage_fmt(format_args!(
                            "unknown argument for `rune capture save`: {other}"
                        )));
                    }
                }
                i += 1;
            }
            let socket = socket
                .ok_or_else(|| CliError::usage("`rune capture save` requires --socket <path>"))?;
            let out = out.ok_or_else(|| {
                CliError::usage("`rune capture save` requires --out <file.runecap>")
            })?;
            Ok(Command::Capture(CaptureCommand::Save(CaptureSaveArgs {
                socket,
                out,
                window,
                max_bytes,
                build_id,
                json,
            })))
        }
        "view" => crate::capture::view::parse_view(&args[1..]),
        other => Err(usage_fmt(format_args!(
            "unknown `rune capture` subcommand '{other}'; expected: inspect, diff, save, view"
        ))),
    }
}
