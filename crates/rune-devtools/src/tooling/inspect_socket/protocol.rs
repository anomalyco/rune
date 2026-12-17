//! Pure cross-platform JSON-RPC 2.0 protocol parser, validator, response builder, and wait
//! condition evaluator for `--inspect-socket`.

use std::path::PathBuf;
use std::time::Duration;

use rune_json::{Value, json};

#[doc(hidden)] pub use super::query::{
    A11yAuditMethod, ClockMethod, FindMethod, RecordStartMethod, WaitMethod, WindowAppearanceMethod,
    WindowResizeMethod,
};
use super::query::{
    parse_a11y_audit, parse_clock, parse_find, parse_quit, parse_record_start, parse_record_stop,
    parse_wait, parse_window_appearance, parse_window_foreground, parse_window_resize,
};
use super::recording::validate_output_path;
use super::{
    DEFAULT_WAIT_TIMEOUT_S, MAX_ALLOW_KEYS, MAX_INPUT_EVENTS, MAX_PACED_INPUT_SPAN_S,
    MAX_WAIT_TIMEOUT_S, PROTOCOL_MIN_VERSION, PROTOCOL_NAME, PROTOCOL_VERSION, RUNE_BUILD_REV,
    RUNE_PKG_VERSION, transport_name_for,
};
use crate::rewind::capture::{
    DEFAULT_CAPTURE_MAX_BYTES, MAX_DECODE_BYTES, MIN_CAPTURE_MAX_BYTES,
};
use crate::runtime::RuntimeCore;
use crate::tooling::{Ev, try_parse_script_bounded};

// Standard JSON-RPC 2.0 error codes.
#[doc(hidden)] pub const ERR_PARSE: i64 = -32700;
#[doc(hidden)] pub const ERR_INVALID_REQUEST: i64 = -32600;
#[doc(hidden)] pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
#[doc(hidden)] pub const ERR_INVALID_PARAMS: i64 = -32602;

// Application-specific server error codes (-32000..-32099).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_OVERLOADED: i64 = -32000;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_WINDOW: i64 = -32001;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_INPUT: i64 = -32002;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_CAPTURE: i64 = -32003;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_TIMEOUT: i64 = -32004;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_SHUTDOWN: i64 = -32005;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_CLOCK: i64 = -32006;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_STALE_REVISION: i64 = -32007;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_ACTION_REJECTED: i64 = -32008;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_INPUT_DENIED: i64 = -32009;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_GUARD_REQUIRED: i64 = -32010;
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const ERR_RECORDING: i64 = -32011;

/// Supported v2 JSON-RPC method names (strict superset of v1), advertised by `hello`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const SUPPORTED_METHODS: &[&str] = &[
    "hello",
    "windows",
    "tree",
    "tree.diff",
    "a11y.audit",
    "find",
    "action",
    "capture.save",
    "snap",
    "input",
    "wait",
    "clock",
    "window.resize",
    "window.appearance",
    "window.foreground",
    "record.start",
    "record.stop",
    "quit",
];

/// Supported revision-fenced semantic actions for the `action` method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum SemanticAction {
    Click,
    Focus,
    Expand,
    Collapse,
    Increment,
    Decrement,
    ScrollIntoView,
    ContextMenu,
    Custom,
}

impl SemanticAction {
    #[doc(hidden)] pub fn parse(s: &str) -> Option<Self> {
        match s {
            "click" => Some(Self::Click),
            "focus" => Some(Self::Focus),
            "expand" => Some(Self::Expand),
            "collapse" => Some(Self::Collapse),
            "increment" => Some(Self::Increment),
            "decrement" => Some(Self::Decrement),
            "scrollIntoView" => Some(Self::ScrollIntoView),
            "contextMenu" => Some(Self::ContextMenu),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub const fn as_str(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::Focus => "focus",
            Self::Expand => "expand",
            Self::Collapse => "collapse",
            Self::Increment => "increment",
            Self::Decrement => "decrement",
            Self::ScrollIntoView => "scrollIntoView",
            Self::ContextMenu => "contextMenu",
            Self::Custom => "custom",
        }
    }
}

/// Target selector for a revision-fenced `action` request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ActionTarget {
    /// Capture-local semantic node ID returned by `tree.diff` at the same revision.
    NodeId(u32),
    /// Live element key or `/`-separated path suffix.
    Key(String),
}

/// A validated incoming JSON-RPC 2.0 request.
#[derive(Debug)]
#[doc(hidden)] pub struct ParsedRequest {
    /// `Some(id)` for calls expecting a reply (`String`, `Number`, or `Null`), `None` for
    /// JSON-RPC notifications (no `"id"` member present).
    #[doc(hidden)] pub id: Option<Value>,
    #[doc(hidden)] pub method: Method,
}

/// Requested clock mode transition for the `clock` method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum ClockMode {
    Wall,
    Virtual,
}

/// Condition evaluated deterministically against a window's presented frame by `wait`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct WaitCondition {
    /// Live (mounted, non-exiting) element key or `/`-separated path suffix (`live_named`).
    #[doc(hidden)] pub key: Option<String>,
    /// Case-sensitive substring match on any non-secure live element's `text` or `label`.
    #[doc(hidden)] pub text: Option<String>,
    /// Wait until the window has presented at least one frame and stopped requesting redraws.
    #[doc(hidden)] pub idle: bool,
    /// Wait until the window's presented frame count is at least this value.
    #[doc(hidden)] pub frame: Option<u64>,
}

impl WaitCondition {
    /// Whether the condition contains at least one active predicate.
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.key.is_none() && self.text.is_none() && !self.idle && self.frame.is_none()
    }

    /// Evaluates all configured predicates (`AND` semantics) against `rt`, `presented_frame`, and
    /// `host_idle`. Element/text/idle checks require at least one presented frame (`presented_frame > 0`).
    #[doc(hidden)] pub fn matches(&self, rt: &RuntimeCore, presented_frame: u64, host_idle: bool) -> bool {
        if let Some(target_frame) = self.frame
            && presented_frame < target_frame
        {
            return false;
        }
        let needs_presented = self.key.is_some() || self.text.is_some() || self.idle;
        if needs_presented && presented_frame == 0 {
            return false;
        }
        if self.idle && !host_idle {
            return false;
        }
        if let Some(key) = &self.key
            && rt.live_named(None, key).is_none()
        {
            return false;
        }
        if let Some(needle) = &self.text
            && !runtime_contains_text(rt, needle)
        {
            return false;
        }
        true
    }
}

/// Checks whether any non-exiting, non-secure element displays or is labelled with `needle`.
fn runtime_contains_text(rt: &RuntimeCore, needle: &str) -> bool {
    rt.elements().iter().any(|el| {
        if el.exiting || rt.element_is_secure(&el.path) {
            return false;
        }
        el.text.as_deref().is_some_and(|t| t.contains(needle))
            || el.label.as_deref().is_some_and(|l| l.contains(needle))
    })
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct TreeDiffMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub since_revision: Option<u64>,
    #[doc(hidden)] pub allow_keys: Vec<String>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct ActionMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub revision: u64,
    #[doc(hidden)] pub target: ActionTarget,
    #[doc(hidden)] pub action: SemanticAction,
    #[doc(hidden)] pub custom_id: Option<String>,
    #[doc(hidden)] pub await_frame: bool,
    #[doc(hidden)] pub timeout: Duration,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct CaptureSaveMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub max_bytes: usize,
    #[doc(hidden)] pub allow_keys: Vec<String>,
    #[doc(hidden)] pub build_id: Option<String>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct SnapMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub rect: Option<[f32; 4]>,
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[derive(Debug)]
#[doc(hidden)] pub struct InputMethod {
    #[doc(hidden)] pub window: Option<String>,
    #[doc(hidden)] pub events: Vec<Ev>,
    #[doc(hidden)] pub await_frame: bool,
    #[doc(hidden)] pub paced: bool,
    #[doc(hidden)] pub timeout: Duration,
}

/// Parsed method and validated parameters.
#[derive(Debug)]
#[doc(hidden)] pub enum Method {
    Hello,
    Windows,
    Tree { window: Option<String> },
    TreeDiff(Box<TreeDiffMethod>),
    A11yAudit(Box<A11yAuditMethod>),
    Action(Box<ActionMethod>),
    CaptureSave(Box<CaptureSaveMethod>),
    Snap(Box<SnapMethod>),
    Find(Box<FindMethod>),
    Input(Box<InputMethod>),
    Wait(Box<WaitMethod>),
    Clock(Box<ClockMethod>),
    WindowResize(Box<WindowResizeMethod>),
    WindowAppearance(Box<WindowAppearanceMethod>),
    WindowForeground { window: Option<String>, confirm: bool },
    RecordStart(Box<RecordStartMethod>),
    RecordStop { window: Option<String> },
    Quit { confirm: bool },
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Method>() <= 32);

impl Method {
    /// Whether this method is purely observational with no side effects when called as a
    /// notification (missing `"id"`), so notification floods can be dropped before waking the UI.
    #[cfg_attr(not(any(unix, windows)), allow(dead_code))]
    #[doc(hidden)] pub const fn is_wait_only(&self) -> bool {
        matches!(self, Self::Wait(_))
    }
}

/// Outcome of parsing one request line.
#[derive(Debug)]
#[doc(hidden)] pub enum ParseOutcome {
    /// Blank/whitespace line; ignore without replying.
    Empty,
    /// Validated request ready for dispatch.
    Request(ParsedRequest),
    /// Protocol or parameter error; holds the serialized JSON-RPC error response, or `None` when
    /// the request was a notification (missing `"id"`).
    Error(Option<Value>),
}

/// Parses one UTF-8 JSON-RPC 2.0 request line without panicking on any input.
#[doc(hidden)] pub fn parse_line(line: &str) -> ParseOutcome {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return ParseOutcome::Empty;
    }
    let raw: Value = match rune_json::parse_owned(trimmed) {
        Ok(v) => v,
        Err(err) => {
            return ParseOutcome::Error(Some(error_response(
                Value::Null,
                ERR_PARSE,
                format!("parse error: {err}"),
                None,
            )));
        }
    };
    parse_value(raw)
}

/// Parses a pre-decoded JSON value as a single JSON-RPC 2.0 request.
#[doc(hidden)] pub fn parse_value(raw: Value) -> ParseOutcome {
    if !raw.is_object() {
        let msg = if raw.is_array() {
            "batch requests are not supported"
        } else {
            "request must be a JSON object"
        };
        return ParseOutcome::Error(Some(error_response(
            Value::Null,
            ERR_INVALID_REQUEST,
            msg,
            None,
        )));
    }
    let mut obj = raw;

    // Validate optional `id` (JSON-RPC 2.0: string, number, or null; absent = notification).
    let id = match obj.remove("id") {
        None => None,
        Some(v @ (Value::String(_) | Value::Int(_) | Value::Uint(_) | Value::Float(_) | Value::Null)) => Some(v),
        Some(_) => {
            return ParseOutcome::Error(Some(error_response(
                Value::Null,
                ERR_INVALID_REQUEST,
                "request \"id\" must be a string, number, or null",
                None,
            )));
        }
    };

    let err_with_id = |code: i64, msg: String| {
        ParseOutcome::Error(id.clone().map(|id| error_response(id, code, msg, None)))
    };

    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return ParseOutcome::Error(Some(error_response(
            id.unwrap_or(Value::Null),
            ERR_INVALID_REQUEST,
            "request \"jsonrpc\" must be \"2.0\"",
            None,
        )));
    }

    let method_val = obj.remove("method");
    let Some(method_name) = method_val.as_ref().and_then(Value::as_str) else {
        return ParseOutcome::Error(Some(error_response(
            id.unwrap_or(Value::Null),
            ERR_INVALID_REQUEST,
            "request \"method\" must be a string",
            None,
        )));
    };

    let params = match obj.remove("params") {
        None | Some(Value::Null) => Value::Object(Vec::new()),
        Some(map) if map.is_object() => map,
        Some(_) => {
            return err_with_id(ERR_INVALID_PARAMS, "request \"params\" must be a JSON object".into());
        }
    };

    let method = match method_name {
        "hello" => Ok(Method::Hello),
        "windows" => Ok(Method::Windows),
        "tree" => parse_tree(params),
        "tree.diff" => parse_tree_diff(params),
        "a11y.audit" => parse_a11y_audit(params),
        "find" => parse_find(params),
        "action" => parse_action(params),
        "capture.save" => parse_capture_save(params),
        "snap" => parse_snap(params),
        "input" => parse_input(params),
        "wait" => parse_wait(params),
        "clock" => parse_clock(params),
        "window.resize" => parse_window_resize(params),
        "window.appearance" => parse_window_appearance(params),
        "window.foreground" => parse_window_foreground(params),
        "record.start" => parse_record_start(params),
        "record.stop" => parse_record_stop(params),
        "quit" => parse_quit(params),
        other => {
            return err_with_id(
                ERR_METHOD_NOT_FOUND,
                format!("unknown method {other:?}; supported: {}", SUPPORTED_METHODS.join(", ")),
            );
        }
    };

    match method {
        Ok(method) => ParseOutcome::Request(ParsedRequest { id, method }),
        Err(msg) => err_with_id(ERR_INVALID_PARAMS, msg),
    }
}

#[doc(hidden)] pub fn parse_optional_window(params: &mut Value) -> Result<Option<String>, String> {
    match params.remove("window").as_mut() {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if !s.is_empty() => Ok(Some(std::mem::take(s))),
        Some(_) => Err("\"window\" must be a non-empty string".into()),
    }
}

#[doc(hidden)] pub fn parse_optional_timeout(params: &Value) -> Result<Duration, String> {
    match params.get("timeout") {
        None | Some(Value::Null) => Ok(Duration::from_secs_f64(DEFAULT_WAIT_TIMEOUT_S)),
        Some(v) => {
            let secs = v
                .as_f64()
                .filter(|s| s.is_finite() && (0.0..=MAX_WAIT_TIMEOUT_S).contains(s))
                .ok_or_else(|| {
                    format!("\"timeout\" must be a finite number between 0 and {MAX_WAIT_TIMEOUT_S} seconds")
                })?;
            Duration::try_from_secs_f64(secs)
                .map_err(|_| format!("\"timeout\" {secs} cannot be represented as a duration"))
        }
    }
}

#[doc(hidden)] pub fn parse_optional_bool(params: &Value, field: &str, default: bool) -> Result<bool, String> {
    match params.get(field) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| format!("\"{field}\" must be a boolean")),
    }
}

fn parse_tree(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    Ok(Method::Tree { window })
}

#[doc(hidden)] pub fn parse_optional_allow_keys(params: &Value) -> Result<Vec<String>, String> {
    let Some(val) = params.get("allowKeys") else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = val.as_array() else {
        return Err("\"allowKeys\" must be an array of non-empty strings".into());
    };
    if arr.len() > MAX_ALLOW_KEYS {
        return Err(format!(
            "\"allowKeys\" length {} exceeds limit of {MAX_ALLOW_KEYS}",
            arr.len()
        ));
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str().filter(|s| !s.is_empty() && !s.contains('\0')) else {
            return Err("\"allowKeys\" entries must be non-empty strings without NUL bytes".into());
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_tree_diff(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let since_revision = match params.get("sinceRevision") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| "tree.diff \"sinceRevision\" must be a non-negative integer".to_owned())?,
        ),
    };
    let allow_keys = parse_optional_allow_keys(&params)?;
    Ok(Method::TreeDiff(Box::new(TreeDiffMethod {
        window,
        since_revision,
        allow_keys,
    })))
}

fn parse_action(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let revision = params
        .get("revision")
        .and_then(Value::as_u64)
        .ok_or_else(|| "action requires a non-negative integer \"revision\"".to_owned())?;
    let await_frame = parse_optional_bool(&params, "awaitFrame", true)?;
    let timeout = parse_optional_timeout(&params)?;

    let node_id = match params.get("nodeId") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v
                .as_u64()
                .filter(|&n| n >= 1)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| "action \"nodeId\" must be a positive 32-bit integer".to_owned())?;
            Some(raw)
        }
    };
    let key = match params.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => return Err("action \"key\" must be a non-empty string".into()),
    };
    let target = match (node_id, key) {
        (Some(id), None) => ActionTarget::NodeId(id),
        (None, Some(k)) => ActionTarget::Key(k),
        (Some(_), Some(_)) => {
            return Err("action accepts either \"nodeId\" or \"key\", not both".into());
        }
        (None, None) => {
            return Err("action requires either \"nodeId\" or \"key\"".into());
        }
    };

    let action_name = params
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "action requires a string \"action\"".to_owned())?;
    let action = SemanticAction::parse(action_name).ok_or_else(|| {
        format!(
            "unknown action {action_name:?}; supported: click, focus, expand, collapse, increment, decrement, scrollIntoView, contextMenu, custom"
        )
    })?;
    let custom_id = match params.get("customId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(_) => return Err("action \"customId\" must be a non-empty string".into()),
    };
    if action == SemanticAction::Custom && custom_id.is_none() {
        return Err("action \"custom\" requires a non-empty string \"customId\"".into());
    }
    Ok(Method::Action(Box::new(ActionMethod {
        window,
        revision,
        target,
        action,
        custom_id,
        await_frame,
        timeout,
    })))
}

fn parse_capture_save(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let path_str = params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "capture.save requires a non-empty string \"path\"".to_owned())?;
    let (path, _) = validate_output_path(path_str, "capture.save", &["runecap"])?;
    let max_bytes = match params.get("maxBytes") {
        None | Some(Value::Null) => DEFAULT_CAPTURE_MAX_BYTES,
        Some(v) => v
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| (MIN_CAPTURE_MAX_BYTES..=MAX_DECODE_BYTES).contains(&n))
            .ok_or_else(|| {
                format!(
                    "capture.save \"maxBytes\" must be an integer in {MIN_CAPTURE_MAX_BYTES}..={MAX_DECODE_BYTES}"
                )
            })?,
    };
    let allow_keys = parse_optional_allow_keys(&params)?;
    let build_id = match params.get("buildId") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() && !s.contains('\0') => Some(s.clone()),
        Some(_) => return Err("capture.save \"buildId\" must be a non-empty string".into()),
    };
    Ok(Method::CaptureSave(Box::new(CaptureSaveMethod {
        window,
        path,
        max_bytes,
        allow_keys,
        build_id,
    })))
}

fn parse_snap(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let path_str = params
        .get("path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "snap requires a non-empty string \"path\"".to_owned())?;
    let (path, _) = validate_output_path(path_str, "snap", &["png"])?;
    let rect = match params.get("rect") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) if arr.len() == 4 => {
            let mut out = [0.0f32; 4];
            for (idx, item) in arr.iter().enumerate() {
                let n = item
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| "snap \"rect\" must contain 4 finite numbers [x, y, width, height]".to_owned())?;
                out[idx] = n as f32;
            }
            if out[2] <= 0.0 || out[3] <= 0.0 {
                return Err("snap \"rect\" width and height must be positive".into());
            }
            Some(out)
        }
        Some(_) => {
            return Err("snap \"rect\" must be an array of 4 finite numbers [x, y, width, height]".into());
        }
    };
    Ok(Method::Snap(Box::new(SnapMethod {
        window,
        path,
        rect,
    })))
}

fn parse_input(mut params: Value) -> Result<Method, String> {
    let window = parse_optional_window(&mut params)?;
    let await_frame = parse_optional_bool(&params, "awaitFrame", true)?;
    let paced = parse_optional_bool(&params, "paced", false)?;
    let timeout = parse_optional_timeout(&params)?;
    params.remove("awaitFrame");
    params.remove("paced");
    params.remove("timeout");

    let list = if let Some(events_val) = params.remove("events") {
        if !events_val.is_array() {
            return Err("input \"events\" must be an array of script event objects".into());
        }
        events_val
    } else if let Some(event_val) = params.remove("event") {
        if !event_val.is_object() {
            return Err("input \"event\" must be a script event object".into());
        }
        Value::Array(vec![event_val])
    } else if params.is_empty() {
        return Err("input requires a script event object, \"event\", or \"events\"".into());
    } else {
        Value::Array(vec![params])
    };

    let events = try_parse_script_bounded(list, Some(MAX_INPUT_EVENTS), false)?;
    if paced && let (Some(first), Some(last)) = (events.first(), events.last()) {
        let span = (last.t - first.t).max(0.0);
        if !span.is_finite() || span > MAX_PACED_INPUT_SPAN_S {
            return Err(format!(
                "paced input span {span:.3}s exceeds the {MAX_PACED_INPUT_SPAN_S}s limit"
            ));
        }
    }
    Ok(Method::Input(Box::new(InputMethod {
        window,
        events,
        await_frame,
        paced,
        timeout,
    })))
}



/// Builds a JSON-RPC 2.0 success response object.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn ok_response(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

/// Builds a JSON-RPC 2.0 error response object.
#[doc(hidden)] pub fn error_response(
    id: Value,
    code: i64,
    message: impl Into<String>,
    data: Option<Value>,
) -> Value {
    error_response_owned(id, code, message.into(), data)
}

/// Non-generic body of [`error_response`], kept out of line on the error path.
#[cold]
#[inline(never)]
fn error_response_owned(id: Value, code: i64, message: String, data: Option<Value>) -> Value {
    let mut err = json!({
        "code": code,
        "message": message,
    });
    if let Some(d) = data {
        err["data"] = d;
    }
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": err,
    })
}

/// Builds the `hello` result payload.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn hello_result(
    default_window: Option<&str>,
    windows: Vec<Value>,
    frame: u64,
) -> Value {
    hello_result_with_meta(default_window, windows, frame, false, false)
}

/// Builds the `hello` result payload with transport and background-lock metadata.
#[cfg_attr(any(target_arch = "wasm32", target_os = "android", target_os = "ios", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn hello_result_with_meta(
    default_window: Option<&str>,
    windows: Vec<Value>,
    frame: u64,
    is_stdin: bool,
    background_locked: bool,
) -> Value {
    hello_result_for_transport(
        default_window,
        windows,
        frame,
        transport_name_for(is_stdin),
        background_locked,
    )
}

/// Builds the `hello` result payload with an explicit wire transport label.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))), allow(dead_code))]
#[doc(hidden)] pub fn hello_result_for_transport(
    default_window: Option<&str>,
    windows: Vec<Value>,
    frame: u64,
    transport: &'static str,
    background_locked: bool,
) -> Value {
    let rune_rev = (!RUNE_BUILD_REV.is_empty()).then_some(RUNE_BUILD_REV);
    json!({
        "protocol": PROTOCOL_NAME,
        "version": PROTOCOL_VERSION,
        "minVersion": PROTOCOL_MIN_VERSION,
        "runeVersion": RUNE_PKG_VERSION,
        "runeRev": rune_rev,
        "transport": transport,
        "backgroundLocked": background_locked,
        "methods": SUPPORTED_METHODS,
        "defaultWindow": default_window,
        "windows": windows,
        "frame": frame,
    })
}
