#![forbid(unsafe_code)]

//! Argument parsers for `rune inspect <subcommand>`.

use std::path::PathBuf;

use crate::CliError;
use crate::args::{Command, parse_bool_flag, split_flag, value_or_next};
use crate::inspect_mcp::MAX_WAIT_TIMEOUT_S;

use super::args::{
    InspectActionArgs, InspectActionTarget, InspectCallArgs, InspectCaptureSaveArgs,
    InspectClockArgs, InspectCommand, InspectHelloArgs, InspectInputArgs, InspectJsonSource,
    InspectMcpArgs, InspectSnapArgs, InspectTreeArgs, InspectTreeDiffArgs, InspectWaitArgs,
    InspectWindowsArgs,
};

const MAX_CLOCK_ADVANCE_S: f64 = 60.0;

const VALID_SEMANTIC_ACTIONS: &[&str] = &[
    "click",
    "focus",
    "expand",
    "collapse",
    "increment",
    "decrement",
    "scrollIntoView",
    "contextMenu",
    "custom",
];

#[derive(Clone, Copy)]
struct FlagSpec {
    window: bool,
    await_frame: bool,
    timeout: bool,
}

impl FlagSpec {
    const NONE: Self = Self { window: false, await_frame: false, timeout: false };
    const WINDOW: Self = Self { window: true, await_frame: false, timeout: false };
    const WINDOW_TIMEOUT: Self = Self { window: true, await_frame: false, timeout: true };
    const ALL: Self = Self { window: true, await_frame: true, timeout: true };
}

struct CommonFlags {
    socket: Option<PathBuf>,
    window: Option<String>,
    compact: bool,
    await_frame: Option<bool>,
    timeout: Option<f64>,
}

impl CommonFlags {
    fn new(socket: Option<PathBuf>, compact: bool) -> Self {
        Self { socket, window: None, compact, await_frame: None, timeout: None }
    }

    fn require_socket(&self, sub: &str) -> Result<PathBuf, CliError> {
        self.socket
            .clone()
            .ok_or_else(|| CliError::usage(format!("`rune inspect {sub}` requires --socket <path>")))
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

fn help_inspect() -> Command {
    Command::Help(Some("inspect".to_string()))
}

fn reject_inline(flag: &str, inline: Option<&str>) -> Result<(), CliError> {
    if inline.is_some() {
        return Err(CliError::usage(format!("{flag} does not take a value")));
    }
    Ok(())
}

fn unknown_arg(sub: &str, arg: &str) -> CliError {
    CliError::usage(format!("unknown argument for `rune inspect {sub}`: {arg}"))
}

fn next_non_empty(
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

fn parse_u64_flag(flag: &str, raw: &str) -> Result<u64, CliError> {
    raw.parse::<u64>()
        .map_err(|_| invalid_value(flag, raw, "expected non-negative integer"))
}

fn parse_range_f64(flag: &str, raw: &str, max: f64) -> Result<f64, CliError> {
    let val = raw.parse::<f64>().map_err(|_| {
        CliError::usage(format!("invalid {flag} '{raw}': expected number in 0..={max}"))
    })?;
    if !(val.is_finite() && (0.0..=max).contains(&val)) {
        return Err(CliError::usage(format!(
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
fn invalid_value(flag: &str, raw: &str, why: &str) -> CliError {
    CliError::usage(format!("invalid {flag} '{raw}': {why}"))
}

fn parse_rect_flag(raw: &str) -> Result<[f32; 4], CliError> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(invalid_value("--rect", raw, "expected X,Y,W,H (4 comma-separated numbers)"));
    }
    let mut out = [0.0f32; 4];
    for (idx, part) in parts.iter().enumerate() {
        let n = part.parse::<f32>().map_err(|_| {
            CliError::usage(format!("invalid --rect '{raw}': '{part}' is not a valid finite number"))
        })?;
        if !n.is_finite() {
            return Err(invalid_value("--rect", raw, "values must be finite numbers"));
        }
        out[idx] = n;
    }
    if out[2] <= 0.0 || out[3] <= 0.0 {
        return Err(invalid_value("--rect", raw, "width and height must be positive"));
    }
    Ok(out)
}

fn push_allow_keys(out: &mut Vec<String>, raw: &str) -> Result<(), CliError> {
    let before = out.len();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        out.push(part.to_owned());
    }
    if out.len() == before {
        return Err(CliError::usage("--allow-key requires at least one non-empty key"));
    }
    Ok(())
}

fn set_json_source(
    slot: &mut Option<InspectJsonSource>,
    next: InspectJsonSource,
    sub: &str,
) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::usage(format!(
            "`rune inspect {sub}` accepts only one JSON payload source (inline JSON, --file, or --stdin)"
        )));
    }
    *slot = Some(next);
    Ok(())
}

fn set_positional_path(slot: &mut Option<PathBuf>, pos: &str, sub: &str) -> Result<(), CliError> {
    if slot.is_some() {
        return Err(CliError::usage(format!(
            "unexpected extra argument for `rune inspect {sub}`: {pos}"
        )));
    }
    *slot = Some(PathBuf::from(pos));
    Ok(())
}

fn parse_file_source(v: &str) -> InspectJsonSource {
    if v == "-" { InspectJsonSource::Stdin } else { InspectJsonSource::File(PathBuf::from(v)) }
}

fn parse_loop(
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

pub fn parse_inspect(args: &[String]) -> Result<Command, CliError> {
    let mut pre_socket: Option<PathBuf> = None;
    let mut pre_compact = false;
    let mut i = 0;
    while i < args.len() {
        let (flag, inline) = split_flag(args[i].as_str());
        match flag {
            "-h" | "--help" => return Ok(help_inspect()),
            "--socket" => {
                pre_socket = Some(PathBuf::from(value_or_next(args, &mut i, "--socket", inline)?));
            }
            "--compact" => {
                reject_inline("--compact", inline)?;
                pre_compact = true;
            }
            other if other.starts_with('-') => {
                return Err(CliError::usage(format!("unknown flag for `rune inspect`: {other}")));
            }
            _ => break,
        }
        i += 1;
    }

    let Some(sub) = args.get(i).map(String::as_str) else {
        return Ok(help_inspect());
    };
    let tail = &args[i + 1..];

    match sub {
        "-h" | "--help" => Ok(help_inspect()),
        "mcp" => parse_mcp(tail, pre_socket, pre_compact),
        "hello" => parse_simple(tail, pre_socket, pre_compact, "hello", |socket, compact| {
            InspectCommand::Hello(InspectHelloArgs { socket, compact })
        }),
        "windows" => parse_simple(tail, pre_socket, pre_compact, "windows", |socket, compact| {
            InspectCommand::Windows(InspectWindowsArgs { socket, compact })
        }),
        "tree" => parse_tree(tail, pre_socket, pre_compact),
        "tree-diff" => parse_tree_diff(tail, pre_socket, pre_compact),
        "action" => parse_action(tail, pre_socket, pre_compact),
        "input" => parse_input(tail, pre_socket, pre_compact),
        "snap" => parse_snap(tail, pre_socket, pre_compact),
        "capture-save" => parse_capture_save(tail, pre_socket, pre_compact),
        "wait" => parse_wait(tail, pre_socket, pre_compact),
        "clock" => parse_clock(tail, pre_socket, pre_compact),
        "call" => parse_call(tail, pre_socket, pre_compact),
        other => Err(CliError::usage(format!(
            "unknown `rune inspect` subcommand '{other}'; expected: mcp, hello, windows, tree, tree-diff, action, input, snap, capture-save, wait, clock, call"
        ))),
    }
}

fn parse_mcp(tail: &[String], mut socket: Option<PathBuf>, pre_compact: bool) -> Result<Command, CliError> {
    if pre_compact {
        return Err(CliError::usage("--compact is not supported by `rune inspect mcp`"));
    }
    let mut i = 0;
    while i < tail.len() {
        let (flag, inline) = split_flag(tail[i].as_str());
        match flag {
            "-h" | "--help" => return Ok(help_inspect()),
            "--socket" => socket = Some(PathBuf::from(value_or_next(tail, &mut i, "--socket", inline)?)),
            other => return Err(unknown_arg("mcp", other)),
        }
        i += 1;
    }
    let socket = socket.ok_or_else(|| CliError::usage("`rune inspect mcp` requires --socket <path>"))?;
    Ok(Command::Inspect(InspectCommand::Mcp(InspectMcpArgs { socket })))
}

fn parse_simple(
    tail: &[String],
    socket: Option<PathBuf>,
    compact: bool,
    sub: &str,
    build: impl FnOnce(PathBuf, bool) -> InspectCommand,
) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    if parse_loop(tail, &mut common, FlagSpec::NONE, |_, _, flag, _| Err(unknown_arg(sub, flag)))? {
        return Ok(help_inspect());
    }
    Ok(Command::Inspect(build(common.require_socket(sub)?, common.compact)))
}

fn parse_tree(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    if parse_loop(tail, &mut common, FlagSpec::WINDOW, |_, _, flag, _| Err(unknown_arg("tree", flag)))? {
        return Ok(help_inspect());
    }
    Ok(Command::Inspect(InspectCommand::Tree(InspectTreeArgs {
        socket: common.require_socket("tree")?,
        window: common.window,
        compact: common.compact,
    })))
}

fn parse_tree_diff(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let mut since_revision = None;
    let mut allow_keys = Vec::new();
    if parse_loop(tail, &mut common, FlagSpec::WINDOW, |a, i, flag, inline| {
        match flag {
            "--since-revision" | "--since" => {
                since_revision = Some(parse_u64_flag(flag, value_or_next(a, i, flag, inline)?)?);
            }
            "--allow-key" => push_allow_keys(&mut allow_keys, value_or_next(a, i, flag, inline)?)?,
            other => return Err(unknown_arg("tree-diff", other)),
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }
    Ok(Command::Inspect(InspectCommand::TreeDiff(InspectTreeDiffArgs {
        socket: common.require_socket("tree-diff")?,
        window: common.window,
        since_revision,
        allow_keys,
        compact: common.compact,
    })))
}

fn parse_action(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut revision, mut node_id, mut key, mut action, mut custom_id) = (None, None, None, None, None);

    if parse_loop(tail, &mut common, FlagSpec::ALL, |a, i, flag, inline| {
        match flag {
            "--revision" => revision = Some(parse_u64_flag(flag, value_or_next(a, i, flag, inline)?)?),
            "--node-id" => {
                let v = value_or_next(a, i, flag, inline)?;
                let id = v
                    .parse::<u32>()
                    .map_err(|_| invalid_value("--node-id", v, "expected positive integer"))?;
                if id == 0 {
                    return Err(CliError::usage("invalid --node-id '0': expected positive integer >= 1"));
                }
                node_id = Some(id);
            }
            "--key" => key = Some(next_non_empty(a, i, flag, inline)?),
            "--action" => action = Some(value_or_next(a, i, flag, inline)?.to_owned()),
            "--custom-id" => custom_id = Some(next_non_empty(a, i, flag, inline)?),
            other if other.starts_with('-') => return Err(unknown_arg("action", other)),
            pos => {
                if action.is_some() {
                    return Err(CliError::usage(format!(
                        "unexpected extra argument for `rune inspect action`: {pos}"
                    )));
                }
                action = Some(pos.to_owned());
            }
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("action")?;
    let revision = revision.ok_or_else(|| CliError::usage("`rune inspect action` requires --revision <n>"))?;
    let target = match (node_id, key) {
        (Some(id), None) => InspectActionTarget::NodeId(id),
        (None, Some(k)) => InspectActionTarget::Key(k),
        (Some(_), Some(_)) => {
            return Err(CliError::usage("`rune inspect action` accepts either --node-id or --key, not both"));
        }
        (None, None) => {
            return Err(CliError::usage("`rune inspect action` requires either --node-id <id> or --key <key>"));
        }
    };
    let action = action.ok_or_else(|| {
        CliError::usage(format!(
            "`rune inspect action` requires an action name ({})",
            VALID_SEMANTIC_ACTIONS.join(", ")
        ))
    })?;
    if !VALID_SEMANTIC_ACTIONS.contains(&action.as_str()) {
        return Err(CliError::usage(format!(
            "unknown action '{action}'; expected one of: {}",
            VALID_SEMANTIC_ACTIONS.join(", ")
        )));
    }
    if action == "custom" && custom_id.is_none() {
        return Err(CliError::usage("`rune inspect action custom` requires --custom-id <id>"));
    }

    Ok(Command::Inspect(InspectCommand::Action(InspectActionArgs {
        socket,
        window: common.window,
        revision,
        target,
        action,
        custom_id,
        await_frame: common.await_frame,
        timeout: common.timeout,
        compact: common.compact,
    })))
}

fn parse_input(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let mut source: Option<InspectJsonSource> = None;

    if parse_loop(tail, &mut common, FlagSpec::ALL, |a, i, flag, inline| {
        match flag {
            "-f" | "--file" => {
                set_json_source(&mut source, parse_file_source(value_or_next(a, i, flag, inline)?), "input")?;
            }
            "--stdin" => {
                reject_inline("--stdin", inline)?;
                set_json_source(&mut source, InspectJsonSource::Stdin, "input")?;
            }
            other if other.starts_with('-') => return Err(unknown_arg("input", other)),
            pos => set_json_source(&mut source, InspectJsonSource::Inline(pos.to_owned()), "input")?,
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("input")?;
    let source = source.ok_or_else(|| {
        CliError::usage("`rune inspect input` requires <events-json>, --file <path>, or --stdin")
    })?;
    Ok(Command::Inspect(InspectCommand::Input(InspectInputArgs {
        socket,
        window: common.window,
        source,
        await_frame: common.await_frame,
        timeout: common.timeout,
        compact: common.compact,
    })))
}

fn parse_snap(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut out, mut rect) = (None, None);

    if parse_loop(tail, &mut common, FlagSpec::WINDOW, |a, i, flag, inline| {
        match flag {
            "--out" => out = Some(PathBuf::from(next_non_empty(a, i, flag, inline)?)),
            "--rect" => rect = Some(parse_rect_flag(value_or_next(a, i, flag, inline)?)?),
            other if other.starts_with('-') => return Err(unknown_arg("snap", other)),
            pos => set_positional_path(&mut out, pos, "snap")?,
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("snap")?;
    let out = out.ok_or_else(|| {
        CliError::usage("`rune inspect snap` requires an output path (<out.png> or --out <path>)")
    })?;
    Ok(Command::Inspect(InspectCommand::Snap(InspectSnapArgs {
        socket,
        out,
        window: common.window,
        rect,
        compact: common.compact,
    })))
}

fn parse_capture_save(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut out, mut max_bytes, mut build_id, mut allow_keys) = (None, None, None, Vec::new());

    if parse_loop(tail, &mut common, FlagSpec::WINDOW, |a, i, flag, inline| {
        match flag {
            "--out" => out = Some(PathBuf::from(next_non_empty(a, i, flag, inline)?)),
            "--max-bytes" => {
                let v = value_or_next(a, i, flag, inline)?;
                max_bytes = Some(
                    v.parse::<usize>()
                        .map_err(|_| invalid_value("--max-bytes", v, "expected integer"))?,
                );
            }
            "--build-id" => build_id = Some(next_non_empty(a, i, flag, inline)?),
            "--allow-key" => push_allow_keys(&mut allow_keys, value_or_next(a, i, flag, inline)?)?,
            other if other.starts_with('-') => return Err(unknown_arg("capture-save", other)),
            pos => set_positional_path(&mut out, pos, "capture-save")?,
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("capture-save")?;
    let out = out.ok_or_else(|| {
        CliError::usage("`rune inspect capture-save` requires an output path (<out.runecap> or --out <path>)")
    })?;
    Ok(Command::Inspect(InspectCommand::CaptureSave(InspectCaptureSaveArgs {
        socket,
        out,
        window: common.window,
        max_bytes,
        build_id,
        allow_keys,
        compact: common.compact,
    })))
}

fn parse_wait(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut key, mut text, mut idle, mut frame) = (None, None, false, None);

    if parse_loop(tail, &mut common, FlagSpec::WINDOW_TIMEOUT, |a, i, flag, inline| {
        match flag {
            "--key" => key = Some(next_non_empty(a, i, flag, inline)?),
            "--text" => text = Some(next_non_empty(a, i, flag, inline)?),
            "--idle" => idle = inline.map_or(Ok(true), |v| parse_bool_flag("--idle", v))?,
            "--frame" => frame = Some(parse_u64_flag(flag, value_or_next(a, i, flag, inline)?)?),
            other => return Err(unknown_arg("wait", other)),
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("wait")?;
    if key.is_none() && text.is_none() && !idle && frame.is_none() {
        return Err(CliError::usage(
            "`rune inspect wait` requires at least one condition: --key, --text, --idle, or --frame",
        ));
    }
    Ok(Command::Inspect(InspectCommand::Wait(InspectWaitArgs {
        socket,
        window: common.window,
        key,
        text,
        idle,
        frame,
        timeout: common.timeout,
        compact: common.compact,
    })))
}

fn parse_clock(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut mode, mut advance) = (None, None);

    if parse_loop(tail, &mut common, FlagSpec::ALL, |a, i, flag, inline| {
        match flag {
            "--mode" => {
                let v = value_or_next(a, i, flag, inline)?;
                if !matches!(v, "wall" | "virtual") {
                    return Err(invalid_value("--mode", v, "expected 'wall' or 'virtual'"));
                }
                mode = Some(v.to_owned());
            }
            "--advance" => {
                advance = Some(parse_range_f64(
                    "--advance",
                    value_or_next(a, i, flag, inline)?,
                    MAX_CLOCK_ADVANCE_S,
                )?);
            }
            other => return Err(unknown_arg("clock", other)),
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("clock")?;
    if mode.as_deref() == Some("wall") && advance.is_some() {
        return Err(CliError::usage("`rune inspect clock` cannot combine --mode wall with --advance"));
    }
    Ok(Command::Inspect(InspectCommand::Clock(InspectClockArgs {
        socket,
        window: common.window,
        mode,
        advance,
        await_frame: common.await_frame,
        timeout: common.timeout,
        compact: common.compact,
    })))
}

fn parse_call(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let (mut method, mut params) = (None, None);

    if parse_loop(tail, &mut common, FlagSpec::NONE, |a, i, flag, inline| {
        match flag {
            "--params" => {
                let v = value_or_next(a, i, flag, inline)?.to_owned();
                set_json_source(&mut params, InspectJsonSource::Inline(v), "call")?;
            }
            "-f" | "--file" => {
                set_json_source(&mut params, parse_file_source(value_or_next(a, i, flag, inline)?), "call")?;
            }
            "--stdin" => {
                reject_inline("--stdin", inline)?;
                set_json_source(&mut params, InspectJsonSource::Stdin, "call")?;
            }
            other if other.starts_with('-') => return Err(unknown_arg("call", other)),
            pos => {
                if method.is_none() {
                    if pos.is_empty() {
                        return Err(CliError::usage("`rune inspect call` method name must not be empty"));
                    }
                    method = Some(pos.to_owned());
                } else {
                    set_json_source(&mut params, InspectJsonSource::Inline(pos.to_owned()), "call")?;
                }
            }
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }

    let socket = common.require_socket("call")?;
    let method = method.ok_or_else(|| CliError::usage("`rune inspect call` requires a <method> name"))?;
    Ok(Command::Inspect(InspectCommand::Call(InspectCallArgs {
        socket,
        method,
        params,
        compact: common.compact,
    })))
}