#![forbid(unsafe_code)]

//! Thin cross-platform CLI client for `--inspect-socket` v2 (`rune inspect <subcommand>`),
//! reusing the Unix domain socket / Windows named-pipe JSON-RPC 2.0 transport in
//! [`crate::inspect_mcp`].

mod args;
pub mod compat;
mod parse;
#[cfg(test)]
mod tests;
pub(crate) mod unix_socket;

use std::borrow::Cow;
use std::ffi::OsStr;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::capture::read_file_bounded;
use crate::inspect_mcp::{forward_input_rpc, send_inspect_rpc};

pub use args::{
    InspectA11yAuditArgs, InspectActionArgs, InspectActionTarget, InspectCallArgs,
    InspectCaptureSaveArgs, InspectClockArgs, InspectCommand, InspectHelloArgs, InspectInputArgs,
    InspectJsonSource, InspectMcpArgs, InspectSnapArgs, InspectTreeArgs, InspectTreeDiffArgs,
    InspectWaitArgs, InspectWindowsArgs,
};
pub use compat::{
    ClientVersionInfo, CompatDiagnostic, CompatSeverity, INSPECT_PROTOCOL_MIN_VERSION,
    INSPECT_PROTOCOL_NAME, INSPECT_PROTOCOL_VERSION, check_hello_compatibility,
};
pub(crate) use args::INSPECT_HELP;
pub(crate) use parse::parse_inspect;

/// Safety limit when reading a JSON payload from `--file` or `--stdin` (4 MiB).
const MAX_JSON_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;

impl InspectCommand {
    /// Target Unix socket path or Windows named pipe for this subcommand.
    pub fn socket(&self) -> &Path {
        match self {
            Self::Mcp(a) => &a.socket,
            Self::Hello(a) => &a.socket,
            Self::Windows(a) => &a.socket,
            Self::Tree(a) => &a.socket,
            Self::TreeDiff(a) => &a.socket,
            Self::A11yAudit(a) => &a.socket,
            Self::Action(a) => &a.socket,
            Self::Input(a) => &a.socket,
            Self::Snap(a) => &a.socket,
            Self::CaptureSave(a) => &a.socket,
            Self::Wait(a) => &a.socket,
            Self::Clock(a) => &a.socket,
            Self::Call(a) => &a.socket,
        }
    }
}

fn read_stream_bounded<R: Read>(reader: R, label: &str) -> Result<String, CliError> {
    let limit = (MAX_JSON_PAYLOAD_BYTES as u64).saturating_add(1);
    let mut buf = Vec::new();
    reader
        .take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| error_fmt(format_args!("failed to read {label}: {e}")))?;
    if buf.len() > MAX_JSON_PAYLOAD_BYTES {
        return Err(error_fmt(format_args!(
            "{label} exceeds safety limit of {MAX_JSON_PAYLOAD_BYTES} bytes"
        )));
    }
    String::from_utf8(buf)
        .map_err(|_| usage_fmt(format_args!("{label} is not valid UTF-8")))
}

fn load_json_source<R: Read>(source: &InspectJsonSource, stdin: R) -> Result<Value, CliError> {
    // Inline payloads are parsed in place; only file and stdin sources own a fresh buffer.
    let raw: Cow<'_, str> = match source {
        InspectJsonSource::Inline(text) => Cow::Borrowed(text),
        InspectJsonSource::File(path) => {
            let bytes = read_file_bounded(path, MAX_JSON_PAYLOAD_BYTES)?;
            Cow::Owned(String::from_utf8(bytes).map_err(|_| {
                usage_fmt(format_args!("{} is not valid UTF-8", path.display()))
            })?)
        }
        InspectJsonSource::Stdin => Cow::Owned(read_stream_bounded(stdin, "stdin")?),
    };
    serde_json::from_str(&raw).map_err(|e| usage_fmt(format_args!("invalid JSON payload: {e}")))
}

fn resolve_output_path(path: &Path, required_ext: Option<&str>) -> Result<PathBuf, CliError> {
    let raw = path.to_string_lossy();
    if raw.is_empty() || raw.contains('\0') {
        return Err(CliError::usage(
            "output path must be non-empty without NUL bytes",
        ));
    }
    if let Some(ext) = required_ext {
        let has_ext = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|e| e.eq_ignore_ascii_case(ext));
        if !has_ext {
            return Err(usage_fmt(format_args!(
                "output path must end with the .{ext} extension"
            )));
        }
    }
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        let cwd = std::env::current_dir()
            .map_err(|e| error_fmt(format_args!("failed to resolve current directory: {e}")))?;
        Ok(cwd.join(path))
    }
}

fn build_input_params(
    opts: &InspectInputArgs,
    payload: Value,
) -> Result<Value, CliError> {
    let mut params = match payload {
        Value::Array(events) => {
            let mut m = Map::new();
            m.insert("events".into(), Value::Array(events));
            m
        }
        Value::Object(obj) => {
            if obj.contains_key("events") || obj.contains_key("event") {
                obj
            } else {
                let mut m = Map::new();
                m.insert("events".into(), Value::Array(vec![Value::Object(obj)]));
                m
            }
        }
        _ => {
            return Err(CliError::usage(
                "`rune inspect input` JSON payload must be an array of script events or a JSON object",
            ));
        }
    };
    if let Some(w) = &opts.window {
        params.insert("window".into(), json!(w));
    }
    if let Some(af) = opts.await_frame {
        params.insert("awaitFrame".into(), json!(af));
    }
    if let Some(t) = opts.timeout {
        params.insert("timeout".into(), json!(t));
    }
    Ok(Value::Object(params))
}

/// Converts a non-`mcp` [`InspectCommand`] into its `(method, params, compact)` JSON-RPC tuple.
pub fn build_rpc_call(cmd: &InspectCommand) -> Result<(String, Value, bool), CliError> {
    let stdin = io::stdin();
    build_rpc_call_with_reader(cmd, stdin.lock())
}

pub(crate) fn build_rpc_call_with_reader<R: Read>(
    cmd: &InspectCommand,
    stdin: R,
) -> Result<(String, Value, bool), CliError> {
    match cmd {
        InspectCommand::Mcp(_) => Err(CliError::new(
            "`rune inspect mcp` runs the stdio MCP adapter, not a single RPC call",
        )),
        InspectCommand::Hello(opts) => Ok(("hello".into(), json!({}), opts.compact)),
        InspectCommand::Windows(opts) => Ok(("windows".into(), json!({}), opts.compact)),
        InspectCommand::Tree(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            Ok(("tree".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::TreeDiff(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if let Some(rev) = opts.since_revision {
                params.insert("sinceRevision".into(), json!(rev));
            }
            if !opts.allow_keys.is_empty() {
                params.insert("allowKeys".into(), json!(opts.allow_keys));
            }
            Ok(("tree.diff".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::A11yAudit(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if opts.contrast {
                params.insert("contrast".into(), json!(true));
            }
            if let Some(min_target) = opts.min_target_size {
                params.insert("minTargetSize".into(), json!(min_target));
            }
            if !opts.disable.is_empty() {
                params.insert("disable".into(), json!(opts.disable));
            }
            if !opts.allow_keys.is_empty() {
                params.insert("allowKeys".into(), json!(opts.allow_keys));
            }
            Ok(("a11y.audit".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::Action(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            params.insert("revision".into(), json!(opts.revision));
            match &opts.target {
                InspectActionTarget::NodeId(id) => {
                    params.insert("nodeId".into(), json!(id));
                }
                InspectActionTarget::Key(key) => {
                    params.insert("key".into(), json!(key));
                }
            }
            params.insert("action".into(), json!(opts.action));
            if let Some(cid) = &opts.custom_id {
                params.insert("customId".into(), json!(cid));
            }
            if let Some(af) = opts.await_frame {
                params.insert("awaitFrame".into(), json!(af));
            }
            if let Some(t) = opts.timeout {
                params.insert("timeout".into(), json!(t));
            }
            Ok(("action".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::Input(opts) => {
            let payload = load_json_source(&opts.source, stdin)?;
            let params = build_input_params(opts, payload)?;
            Ok(("input".into(), params, opts.compact))
        }
        InspectCommand::Snap(opts) => {
            let abs_out = resolve_output_path(&opts.out, None)?;
            let mut params = Map::new();
            params.insert("path".into(), json!(abs_out.to_string_lossy()));
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if let Some(r) = opts.rect {
                params.insert("rect".into(), json!(r));
            }
            Ok(("snap".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::CaptureSave(opts) => {
            let abs_out = resolve_output_path(&opts.out, Some("runecap"))?;
            let mut params = Map::new();
            params.insert("path".into(), json!(abs_out.to_string_lossy()));
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if let Some(mb) = opts.max_bytes {
                params.insert("maxBytes".into(), json!(mb));
            }
            if let Some(bid) = &opts.build_id {
                params.insert("buildId".into(), json!(bid));
            }
            if !opts.allow_keys.is_empty() {
                params.insert("allowKeys".into(), json!(opts.allow_keys));
            }
            Ok(("capture.save".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::Wait(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if let Some(k) = &opts.key {
                params.insert("key".into(), json!(k));
            }
            if let Some(t) = &opts.text {
                params.insert("text".into(), json!(t));
            }
            if opts.idle {
                params.insert("idle".into(), json!(true));
            }
            if let Some(f) = opts.frame {
                params.insert("frame".into(), json!(f));
            }
            if let Some(to) = opts.timeout {
                params.insert("timeout".into(), json!(to));
            }
            Ok(("wait".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::Clock(opts) => {
            let mut params = Map::new();
            if let Some(w) = &opts.window {
                params.insert("window".into(), json!(w));
            }
            if let Some(m) = &opts.mode {
                params.insert("mode".into(), json!(m));
            }
            if let Some(adv) = opts.advance {
                params.insert("advance".into(), json!(adv));
            }
            if let Some(af) = opts.await_frame {
                params.insert("awaitFrame".into(), json!(af));
            }
            if let Some(to) = opts.timeout {
                params.insert("timeout".into(), json!(to));
            }
            Ok(("clock".into(), Value::Object(params), opts.compact))
        }
        InspectCommand::Call(opts) => {
            let params = match &opts.params {
                None => json!({}),
                Some(src) => match load_json_source(src, stdin)? {
                    Value::Null => json!({}),
                    v @ Value::Object(_) => v,
                    _ => {
                        return Err(CliError::usage(
                            "`rune inspect call` params must be a JSON object or null",
                        ));
                    }
                },
            };
            Ok((opts.method.clone(), params, opts.compact))
        }
    }
}

#[cold]
#[inline(never)]
fn format_rpc_error(method: &str, err: &Value) -> CliError {
    let code = &err["code"];
    let message = err["message"].as_str().unwrap_or("unknown error");
    if let Some(data) = err.get("data").filter(|d| !d.is_null()) {
        CliError::new(format!("{method} failed ({code}): {message} ({data})"))
    } else {
        CliError::new(format!("{method} failed ({code}): {message}"))
    }
}

/// Executes a non-`mcp` [`InspectCommand`] through `forward` and unwraps the JSON-RPC result.
pub fn execute_rpc_command(
    cmd: &InspectCommand,
    forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Result<(Value, bool), CliError> {
    let stdin = io::stdin();
    execute_rpc_command_with_reader(cmd, stdin.lock(), forward)
}

pub(crate) fn execute_rpc_command_with_reader<R: Read>(
    cmd: &InspectCommand,
    stdin: R,
    mut forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Result<(Value, bool), CliError> {
    let (method, params, compact) = build_rpc_call_with_reader(cmd, stdin)?;
    let resp = if method == "input" {
        forward_input_rpc(&params, &mut forward)?
    } else {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        forward(&req)?
    };
    if let Some(err) = resp.get("error") {
        return Err(format_rpc_error(&method, err));
    }
    let Some(result) = resp.get("result") else {
        return Err(CliError::new(
            "invalid JSON-RPC reply: missing both \"result\" and \"error\"",
        ));
    };
    Ok((result.clone(), compact))
}

/// Formats a JSON-RPC result value according to `--compact`.
pub fn format_json_output(value: &Value, compact: bool) -> Result<String, CliError> {
    if compact {
        serde_json::to_string(value)
    } else {
        serde_json::to_string_pretty(value)
    }
    .map_err(serialize_reply_err)
}

#[cold]
#[inline(never)]
fn serialize_reply_err(e: serde_json::Error) -> CliError {
    CliError::new(format!("failed to serialize JSON reply: {e}"))
}

fn write_json_output<W: Write>(
    mut writer: W,
    value: &Value,
    compact: bool,
) -> Result<(), CliError> {
    let res = if compact {
        serde_json::to_writer(&mut writer, value)
    } else {
        serde_json::to_writer_pretty(&mut writer, value)
    };
    res.map_err(serialize_reply_err)?;
    writer
        .write_all(b"\n")
        .and_then(|()| writer.flush())
        .map_err(|e| error_fmt(format_args!("failed to write JSON reply: {e}")))
}

/// Executes a non-`mcp` [`InspectCommand`] with client/server `hello` compatibility checking.
///
/// Always builds CLI parameters (including CWD-relative file paths for `snap`, `capture-save`,
/// and `--file`) before contacting the server. For `hello`, checks the single `hello` reply
/// directly; for other subcommands, probes `hello` once to surface protocol/revision mismatches
/// via `on_warning` and enrich RPC errors with actionable version diagnostics.
pub(crate) fn execute_rpc_command_checked<R: Read>(
    cmd: &InspectCommand,
    stdin: R,
    client: &ClientVersionInfo<'_>,
    mut forward: impl FnMut(&Value) -> Result<Value, CliError>,
    mut on_warning: impl FnMut(&str),
) -> Result<(Value, bool), CliError> {
    let (method, params, compact) = build_rpc_call_with_reader(cmd, stdin)?;

    let mut hello_meta: Option<Value> = None;
    if method != "hello" {
        let hello_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": {},
        });
        let hello_resp = forward(&hello_req)?;
        if let Some(res) = hello_resp.get("result") {
            if let Some(diag) = check_hello_compatibility(res, client, Some(&method)) {
                on_warning(&diag.message);
            }
            hello_meta = Some(res.clone());
        }
    }

    let resp = if method == "input" {
        forward_input_rpc(&params, &mut forward)?
    } else {
        let req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        forward(&req)?
    };
    if let Some(err) = resp.get("error") {
        return Err(compat::format_rpc_error_with_compat(
            &method,
            err,
            hello_meta.as_ref(),
            client,
        ));
    }
    let Some(result) = resp.get("result") else {
        return Err(CliError::new(
            "invalid JSON-RPC reply: missing both \"result\" and \"error\"",
        ));
    };
    if method == "hello"
        && let Some(diag) = check_hello_compatibility(result, client, None)
    {
        on_warning(&diag.message);
    }
    Ok((result.clone(), compact))
}

/// Dispatches `rune inspect <subcommand>`.
pub fn run(cmd: &InspectCommand) -> Result<(), CliError> {
    if let InspectCommand::Mcp(opts) = cmd {
        return crate::inspect_mcp::run(opts);
    }
    let socket = cmd.socket();
    let client = ClientVersionInfo::current();
    let stdin = io::stdin();
    let (result, compact) = execute_rpc_command_checked(
        cmd,
        stdin.lock(),
        &client,
        |rpc| send_inspect_rpc(socket, rpc),
        |msg| eprintln!("rune: warning: {msg}"),
    )?;
    let stdout = io::stdout();
    write_json_output(BufWriter::new(stdout.lock()), &result, compact)
}