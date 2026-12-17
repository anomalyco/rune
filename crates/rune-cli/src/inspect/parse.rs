#![forbid(unsafe_code)]

//! Argument parsers for `rune inspect <subcommand>`.

mod flags;

use std::path::PathBuf;

use crate::CliError;
use crate::args::{Command, parse_bool_flag, split_flag, usage_fmt, value_or_next};

use super::args::{
    InspectA11yAuditArgs, InspectActionArgs, InspectActionTarget, InspectCallArgs,
    InspectCaptureSaveArgs, InspectClockArgs, InspectCommand, InspectHelloArgs, InspectInputArgs,
    InspectJsonSource, InspectMcpArgs, InspectSnapArgs, InspectTreeArgs, InspectTreeDiffArgs,
    InspectWaitArgs, InspectWindowsArgs,
};

use flags::{
    CommonFlags, FlagSpec, help_inspect, invalid_value, next_non_empty, parse_file_source,
    parse_loop, parse_range_f64, parse_rect_flag, parse_u64_flag, push_allow_keys, reject_inline,
    set_json_source, set_positional_path, unknown_arg,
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
                return Err(usage_fmt(format_args!("unknown flag for `rune inspect`: {other}")));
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
        "a11y-audit" => parse_a11y_audit(tail, pre_socket, pre_compact),
        "action" => parse_action(tail, pre_socket, pre_compact),
        "input" => parse_input(tail, pre_socket, pre_compact),
        "snap" => parse_snap(tail, pre_socket, pre_compact),
        "capture-save" => parse_capture_save(tail, pre_socket, pre_compact),
        "wait" => parse_wait(tail, pre_socket, pre_compact),
        "clock" => parse_clock(tail, pre_socket, pre_compact),
        "call" => parse_call(tail, pre_socket, pre_compact),
        other => Err(usage_fmt(format_args!(
            "unknown `rune inspect` subcommand '{other}'; expected: mcp, hello, windows, tree, tree-diff, a11y-audit, action, input, snap, capture-save, wait, clock, call"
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

const VALID_A11Y_AUDIT_RULES: &[&str] = &[
    "unnamed-control",
    "focus-role-mismatch",
    "small-target",
    "unnamed-image",
    "label-in-name-mismatch",
    "duplicate-sibling-name",
    "low-text-contrast",
];

fn push_audit_rules(out: &mut Vec<String>, flag: &str, raw: &str) -> Result<(), CliError> {
    let before = out.len();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if !VALID_A11Y_AUDIT_RULES.contains(&part) {
            return Err(usage_fmt(format_args!(
                "invalid {flag} '{part}'; expected one of: {}",
                VALID_A11Y_AUDIT_RULES.join(", ")
            )));
        }
        out.push(part.to_owned());
    }
    if out.len() == before {
        return Err(usage_fmt(format_args!("{flag} requires at least one rule name")));
    }
    Ok(())
}

fn parse_a11y_audit(tail: &[String], socket: Option<PathBuf>, compact: bool) -> Result<Command, CliError> {
    let mut common = CommonFlags::new(socket, compact);
    let mut contrast = false;
    let mut min_target_size: Option<f32> = None;
    let mut disable = Vec::new();
    let mut allow_keys = Vec::new();
    if parse_loop(tail, &mut common, FlagSpec::WINDOW, |a, i, flag, inline| {
        match flag {
            "--contrast" => {
                reject_inline("--contrast", inline)?;
                contrast = true;
            }
            "--min-target" | "--min-target-size" => {
                let raw = value_or_next(a, i, flag, inline)?;
                let val = raw.parse::<f32>().map_err(|_| {
                    invalid_value(flag, raw, "expected finite non-negative number in points")
                })?;
                if !val.is_finite() || val < 0.0 {
                    return Err(invalid_value(
                        flag,
                        raw,
                        "expected finite non-negative number in points",
                    ));
                }
                min_target_size = Some(val);
            }
            "--disable" => push_audit_rules(&mut disable, flag, value_or_next(a, i, flag, inline)?)?,
            "--allow-key" => push_allow_keys(&mut allow_keys, value_or_next(a, i, flag, inline)?)?,
            other => return Err(unknown_arg("a11y-audit", other)),
        }
        Ok(())
    })? {
        return Ok(help_inspect());
    }
    Ok(Command::Inspect(InspectCommand::A11yAudit(InspectA11yAuditArgs {
        socket: common.require_socket("a11y-audit")?,
        window: common.window,
        contrast,
        min_target_size,
        disable,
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
                    return Err(usage_fmt(format_args!(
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
        usage_fmt(format_args!(
            "`rune inspect action` requires an action name ({})",
            VALID_SEMANTIC_ACTIONS.join(", ")
        ))
    })?;
    if !VALID_SEMANTIC_ACTIONS.contains(&action.as_str()) {
        return Err(usage_fmt(format_args!(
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
