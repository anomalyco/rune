//! Cross-platform client transport (Unix domain socket + Windows local named pipe) and thin
//! optional MCP (Model Context Protocol) stdio JSON-RPC 2.0 adapter (`rune inspect mcp`).

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::CliError;
use crate::args::InspectMcpArgs;

/// Safety cap for a single JSON-RPC reply read from the inspector socket (8 MiB).
const MAX_RPC_REPLY_BYTES: usize = 8 * 1024 * 1024;
/// Safety cap for a single incoming MCP stdio line (1 MiB).
const MAX_MCP_LINE_BYTES: usize = 1024 * 1024;
/// Maximum UTF-16 code units allowed in a Win32 named pipe path (mirrors `rune::tooling::inspect_socket`).
const MAX_WINDOWS_PIPE_UNITS: usize = 256;
/// Maximum script timestamp (seconds), mirroring `rune::tooling::script::MAX_SCRIPT_SECS`.
const MAX_SCRIPT_SECS: f64 = 86_400.0;
/// Maximum wait/input/action/clock timeout (seconds), mirroring `rune::tooling::inspect_socket::MAX_WAIT_TIMEOUT_S`.
pub(crate) const MAX_WAIT_TIMEOUT_S: f64 = 300.0;

/// Platform `sockaddr_un.sun_path` byte limit (excluding trailing NUL), mirroring
/// `crates/rune/src/tooling/inspect_socket/transport.rs`.
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
pub const UNIX_SUN_PATH_MAX: usize = 103;
/// Platform `sockaddr_un.sun_path` byte limit (excluding trailing NUL), mirroring
/// `crates/rune/src/tooling/inspect_socket/transport.rs`.
#[cfg(not(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
pub const UNIX_SUN_PATH_MAX: usize = 107;

/// Validates a single `sockaddr_un.sun_path` byte slice against empty, NUL, and `max_len` limits.
///
/// Note that [`send_inspect_rpc`] transparently supports Unix socket paths longer than
/// [`UNIX_SUN_PATH_MAX`] via `/proc/self/fd` (Linux) or a short RAII alias without changing CWD.
pub fn validate_unix_socket_path_bytes(bytes: &[u8], max_len: usize) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("Unix inspect socket path must not be empty".into());
    }
    if bytes.contains(&0) {
        return Err("Unix inspect socket path must not contain NUL bytes".into());
    }
    if bytes.len() > max_len {
        return Err(format!(
            "Unix inspect socket path is {} bytes, exceeding SUN_PATH_MAX limit of {max_len} bytes (use a shorter path such as /tmp/rune.sock)",
            bytes.len()
        ));
    }
    Ok(())
}

/// Derives a safe socket read timeout from a JSON-RPC request's optional `params.timeout`
/// (in seconds) so long `wait` / `input` / `action` / `clock` calls are not cut off early.
pub fn rpc_read_timeout(request: &Value) -> Duration {
    const MIN_TIMEOUT_SECS: f64 = 30.0;
    const MARGIN_SECS: f64 = 5.0;
    const MAX_TIMEOUT_SECS: f64 = MAX_WAIT_TIMEOUT_S + 10.0;

    let requested = request
        .get("params")
        .and_then(|p| p.get("timeout"))
        .and_then(Value::as_f64)
        .filter(|s| s.is_finite() && *s >= 0.0)
        .unwrap_or(0.0);
    let secs = (requested + MARGIN_SECS).clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
    Duration::from_secs_f64(secs)
}

/// Validates and normalizes a Windows local named-pipe path (`\\.\pipe\<name>`), mirroring
/// `crates/rune/src/tooling/inspect_socket.rs::normalize_windows_pipe_name`.
pub fn normalize_windows_pipe_name(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("Windows named pipe path must not be empty".into());
    }
    if raw.contains('\0') {
        return Err("Windows named pipe path must not contain NUL bytes".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("Windows named pipe path must not contain control characters".into());
    }
    let normalized: Cow<'_, str> = if raw.contains('/') {
        Cow::Owned(raw.replace('/', "\\"))
    } else {
        Cow::Borrowed(raw)
    };
    let Some(rest) = (normalized.len() >= 9
        && normalized.as_bytes()[..9].eq_ignore_ascii_case(br"\\.\pipe\"))
    .then(|| &normalized[9..]) else {
        return Err(format!(
            "Windows inspect transport requires a local named pipe path starting with \\\\.\\pipe\\ (got {raw:?})"
        ));
    };
    if rest.is_empty() || rest.starts_with('\\') || rest.ends_with('\\') {
        return Err(format!(
            "Windows pipe name after \\\\.\\pipe\\ must be non-empty without leading/trailing backslashes (got {raw:?})"
        ));
    }
    if rest
        .split('\\')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!(
            "Windows pipe path contains invalid relative or empty segment (got {raw:?})"
        ));
    }
    let mut canonical = String::with_capacity(9 + rest.len());
    canonical.push_str(r"\\.\pipe\");
    canonical.push_str(rest);
    let utf16_len = canonical.encode_utf16().count();
    if utf16_len > MAX_WINDOWS_PIPE_UNITS {
        return Err(format!(
            "Windows pipe path is {utf16_len} UTF-16 units, exceeding limit of {MAX_WINDOWS_PIPE_UNITS}"
        ));
    }
    Ok(canonical)
}

fn rune_input_event_item_schema() -> Value {
    let event_types = [
        "move",
        "down",
        "up",
        "tap",
        "click",
        "double-click",
        "double-tap",
        "triple-click",
        "secondary-down",
        "secondary-up",
        "secondary-click",
        "drag",
        "type",
        "key",
        "key-up",
        "shortcut",
        "wheel",
        "scroll",
        "fling",
        "magnify",
        "rotate",
        "smart-magnify",
        "pointer-motion",
        "paste",
        "ime",
        "resize",
        "menu-pick",
        "menu-cancel",
        "file-dialog",
        "file-dialog-cancel",
        "mark",
    ];
    let buttons = ["primary", "secondary", "middle", "back", "forward"];
    let phases = ["began", "moved", "ended"];
    let mut props = Map::new();
    props.insert("t".into(), json!({ "type": "number", "minimum": 0 }));
    props.insert(
        "type".into(),
        json!({ "type": "string", "enum": event_types }),
    );
    for num in ["x", "y", "dx", "dy", "delta", "degrees"] {
        props.insert(num.into(), json!({ "type": "number" }));
    }
    for non_neg in ["dur", "gap", "every"] {
        props.insert(non_neg.into(), json!({ "type": "number", "minimum": 0 }));
    }
    for s in [
        "key",
        "to",
        "text",
        "name",
        "code",
        "chord",
        "mods",
        "shortcut",
        "physical",
        "modifier",
        "focus_key",
        "preedit",
        "commit",
    ] {
        props.insert(s.into(), json!({ "type": "string" }));
    }
    for b in [
        "repeat", "shift", "ctrl", "alt", "cmd", "logo", "precise", "notch", "momentum", "down",
        "focus", "ring",
    ] {
        props.insert(b.into(), json!({ "type": "boolean" }));
    }
    props.insert("button".into(), json!({ "type": "string", "enum": buttons }));
    props.insert("phase".into(), json!({ "type": "string", "enum": phases }));
    props.insert("hold".into(), json!({ "type": ["number", "string"] }));
    props.insert("paste".into(), json!({ "type": ["string", "object"] }));
    props.insert("drag_files".into(), json!({ "type": ["string", "object"] }));
    props.insert("drop_files".into(), json!({ "type": "object" }));
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "additionalProperties": true
    })
}

fn rune_input_tool_decl() -> Value {
    let item_schema = rune_input_event_item_schema();
    json!({
        "name": "rune_input",
        "description": "Inject synthetic pointer, wheel, keyboard, text, IME, modifier, or file-drop script events into a window. When multiple events in \"events\" carry distinct increasing \"t\" timestamps and awaitFrame is true, each timestamp step is dispatched across its own presented frame.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "window": {
                    "type": "string",
                    "description": "Target window key (defaults to primary window)."
                },
                "events": {
                    "type": "array",
                    "description": "Ordered array of Rune script event objects (up to 4096 expanded events). Supports pointer (move, down, up, tap, click, double-click, triple-click, secondary-down, secondary-up, secondary-click, drag, wheel, scroll, fling, magnify, rotate, smart-magnify, pointer-motion), keyboard/text (type, key, key-up, shortcut, paste, ime), and shorthand keys (shortcut, physical, modifier, hold, paste, focus, focus_key, drag_files, drop_files, prefer, text_scale). Optional \"t\" (seconds) paces multi-step gestures across frames.",
                    "items": item_schema
                },
                "event": {
                    "type": "object",
                    "description": "Single script event object (alternative to \"events\")."
                },
                "awaitFrame": {
                    "type": "boolean",
                    "description": "Wait until the next presented frame after dispatching (default: true)."
                },
                "timeout": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 300,
                    "description": "Frame-wait timeout in seconds (0..=300, default: 10)."
                }
            }
        }
    })
}

/// Supported MCP tool declarations forwarding to the local `rune-inspect` v2 socket.
pub fn mcp_tool_catalog() -> Value {
    let input_tool = rune_input_tool_decl();
    json!({
        "tools": [
            {
                "name": "rune_windows",
                "description": "List open windows with their frame count and semantic tree revision.",
                "inputSchema": { "type": "object", "properties": {} }
            },
            {
                "name": "rune_tree",
                "description": "Inspect a window's full element tree and record its semantic revision.",
                "inputSchema": {
                    "type": "object",
                    "properties": { "window": { "type": "string" } }
                }
            },
            {
                "name": "rune_tree_diff",
                "description": "Return a privacy-safe incremental semantic tree delta from sinceRevision.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "window": { "type": "string" },
                        "sinceRevision": { "type": "integer", "minimum": 0 },
                        "allowKeys": { "type": "array", "items": { "type": "string" } }
                    }
                }
            },
            {
                "name": "rune_action",
                "description": "Dispatch a revision-fenced semantic accessibility action; rejects stale revisions.",
                "inputSchema": {
                    "type": "object",
                    "required": ["revision", "action"],
                    "properties": {
                        "window": { "type": "string" },
                        "revision": { "type": "integer", "minimum": 0 },
                        "nodeId": { "type": "integer", "minimum": 1 },
                        "key": { "type": "string" },
                        "action": { "type": "string" },
                        "customId": { "type": "string" },
                        "awaitFrame": { "type": "boolean" },
                        "timeout": { "type": "number" }
                    }
                }
            },
            input_tool,
            {
                "name": "rune_capture_save",
                "description": "Save a bounded, privacy-safe observed diagnostic .runecap bundle off the UI thread.",
                "inputSchema": {
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "window": { "type": "string" },
                        "path": { "type": "string" },
                        "maxBytes": { "type": "integer" },
                        "buildId": { "type": "string" },
                        "allowKeys": { "type": "array", "items": { "type": "string" } }
                    }
                }
            },
            {
                "name": "rune_snap",
                "description": "Capture a window PNG screenshot off the UI thread.",
                "inputSchema": {
                    "type": "object",
                    "required": ["path"],
                    "properties": {
                        "window": { "type": "string" },
                        "path": { "type": "string" },
                        "rect": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4 }
                    }
                }
            },
            {
                "name": "rune_wait",
                "description": "Wait for a deterministic element/text/idle/frame condition.",
                "inputSchema": { "type": "object" }
            },
            {
                "name": "rune_clock",
                "description": "Switch or advance a window's virtual frame clock.",
                "inputSchema": { "type": "object" }
            }
        ]
    })
}

/// Maps an MCP tool name to the corresponding `rune-inspect` JSON-RPC method name.
pub fn map_mcp_tool_to_method(tool: &str) -> Option<&'static str> {
    match tool {
        "rune_windows" => Some("windows"),
        "rune_tree" => Some("tree"),
        "rune_tree_diff" => Some("tree.diff"),
        "rune_action" => Some("action"),
        "rune_input" => Some("input"),
        "rune_capture_save" => Some("capture.save"),
        "rune_snap" => Some("snap"),
        "rune_wait" => Some("wait"),
        "rune_clock" => Some("clock"),
        _ => None,
    }
}

/// Groups a multi-step `events` array into ordered timestamp buckets when `awaitFrame` is enabled
/// and events carry at least two distinct finite `"t"` values. Returns `None` when the request
/// should be forwarded as a single atomic `input` RPC call.
fn split_paced_input_buckets(params: &Map<String, Value>) -> Option<Vec<Vec<Value>>> {
    match params.get("awaitFrame") {
        None | Some(Value::Null) | Some(Value::Bool(true)) => {}
        _ => return None,
    }
    if let Some(t) = params.get("timeout")
        && !t.is_null()
        && !t
            .as_f64()
            .is_some_and(|s| s.is_finite() && (0.0..=MAX_WAIT_TIMEOUT_S).contains(&s))
    {
        return None;
    }
    let events = params.get("events")?.as_array()?;
    if events.len() < 2 {
        return None;
    }

    let mut tagged: Vec<(f64, usize, &Value)> = Vec::with_capacity(events.len());
    for (idx, ev) in events.iter().enumerate() {
        if !ev.is_object() {
            return None;
        }
        let t = match ev.get("t") {
            None | Some(Value::Null) => 0.0,
            Some(v) => {
                let n = v.as_f64()?;
                if !(n.is_finite() && (0.0..=MAX_SCRIPT_SECS).contains(&n)) {
                    return None;
                }
                if n == 0.0 { 0.0 } else { n }
            }
        };
        tagged.push((t, idx, ev));
    }

    let first_bits = tagged[0].0.to_bits();
    if tagged.iter().all(|(t, _, _)| t.to_bits() == first_bits) {
        return None;
    }

    tagged.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut buckets: Vec<Vec<Value>> = Vec::new();
    let mut current_bits: Option<u64> = None;
    for (t, _, ev) in tagged {
        let bits = t.to_bits();
        if current_bits != Some(bits) {
            buckets.push(Vec::new());
            current_bits = Some(bits);
        }
        if let Some(bucket) = buckets.last_mut() {
            bucket.push(ev.clone());
        }
    }
    (buckets.len() >= 2).then_some(buckets)
}

/// Forwards an `input` JSON-RPC call through `forward`, automatically pacing multi-step `events`
/// arrays across presented frames whenever events specify distinct `"t"` timestamps and
/// `awaitFrame` is not `false`.
pub fn forward_input_rpc(
    params: &Value,
    mut forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Result<Value, CliError> {
    let Some(obj) = params.as_object() else {
        let rpc = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "input",
            "params": params,
        });
        return forward(&rpc);
    };
    let Some(buckets) = split_paced_input_buckets(obj) else {
        let rpc = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "input",
            "params": params,
        });
        return forward(&rpc);
    };

    let window = obj.get("window").cloned();
    let total_timeout = obj.get("timeout").and_then(Value::as_f64);
    #[allow(clippy::disallowed_methods)] // rune-cli is native-only and intentionally avoids rune-core
    let started = Instant::now();
    let step_count = buckets.len();
    let mut total_dispatched: u64 = 0;
    let mut last_resp: Option<Value> = None;

    for bucket in buckets {
        let mut step_params = Map::new();
        if let Some(w) = &window {
            step_params.insert("window".into(), w.clone());
        }
        step_params.insert("events".into(), Value::Array(bucket));
        step_params.insert("awaitFrame".into(), Value::Bool(true));
        if let Some(limit) = total_timeout {
            let remaining = (limit - started.elapsed().as_secs_f64()).max(0.0);
            step_params.insert("timeout".into(), json!(remaining));
        }
        let rpc = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "input",
            "params": Value::Object(step_params),
        });
        let resp = forward(&rpc)?;
        if resp.get("error").is_some() {
            return Ok(resp);
        }
        total_dispatched = total_dispatched.saturating_add(
            resp.get("result")
                .and_then(|r| r.get("dispatched"))
                .and_then(Value::as_u64)
                .unwrap_or(0),
        );
        last_resp = Some(resp);
    }

    let mut final_resp = last_resp.unwrap_or_else(|| json!({ "jsonrpc": "2.0", "id": 1, "result": {} }));
    if let Some(res) = final_resp.get_mut("result").and_then(Value::as_object_mut) {
        res.insert("dispatched".into(), json!(total_dispatched));
        res.insert("steps".into(), json!(step_count));
    }
    Ok(final_resp)
}

fn read_line_bounded<R: BufRead>(reader: &mut R, limit: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(nl) > limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line exceeds {limit}-byte limit"),
                ));
            }
            buf.extend_from_slice(&chunk[..nl]);
            reader.consume(nl + 1);
            break;
        }
        if buf.len().saturating_add(chunk.len()) > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("line exceeds {limit}-byte limit"),
            ));
        }
        buf.extend_from_slice(chunk);
        let n = chunk.len();
        reader.consume(n);
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 line"))
}

fn write_json_line<W: Write>(writer: &mut BufWriter<W>, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Sends one newline-delimited JSON-RPC 2.0 request to a local `rune-inspect` socket or Windows
/// named pipe and reads one bounded JSON reply.
pub fn send_inspect_rpc(socket: &Path, request: &Value) -> Result<Value, CliError> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        crate::inspect::unix_socket::validate_unix_socket_path_input(socket.as_os_str().as_bytes())
            .map_err(CliError::usage)?;
        let mut stream = crate::inspect::unix_socket::connect_unix_stream(socket).map_err(|e| {
            CliError::new(format!("failed to connect to {}: {e}", socket.display()))
        })?;
        stream.set_read_timeout(Some(rpc_read_timeout(request))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
        {
            let mut writer = BufWriter::new(&mut stream);
            write_json_line(&mut writer, request).map_err(|e| {
                CliError::new(format!("failed to write to {}: {e}", socket.display()))
            })?;
        }
        let mut reader = BufReader::new(stream);
        let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
            .map_err(|e| CliError::new(format!("failed to read reply: {e}")))?
            .ok_or_else(|| CliError::new("inspector socket closed before replying"))?;
        serde_json::from_str(&line)
            .map_err(|e| CliError::new(format!("invalid JSON-RPC reply: {e}")))
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // Prevent a named-pipe server from impersonating the CLI client's token.
        const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
        const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
        const ERROR_PIPE_BUSY: i32 = 231;
        const MAX_BUSY_RETRIES: u32 = 10;

        let raw = socket
            .to_str()
            .ok_or_else(|| CliError::usage("Windows named pipe path must be valid UTF-8"))?;
        let normalized = normalize_windows_pipe_name(raw).map_err(CliError::usage)?;

        // Synchronous `std::fs::File` avoids pulling `windows-sys` into `rune-cli`; retry briefly
        // on `ERROR_PIPE_BUSY` across concurrent client handoffs.
        let mut attempt = 0u32;
        let mut pipe = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
                .open(&normalized)
            {
                Ok(f) => break f,
                Err(e)
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < MAX_BUSY_RETRIES =>
                {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    return Err(CliError::new(format!(
                        "failed to open pipe {normalized}: {e}"
                    )));
                }
            }
        };
        {
            let mut writer = BufWriter::new(&mut pipe);
            write_json_line(&mut writer, request)
                .map_err(|e| CliError::new(format!("failed to write to pipe {normalized}: {e}")))?;
        }
        let mut reader = BufReader::new(pipe);
        let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
            .map_err(|e| CliError::new(format!("failed to read pipe reply: {e}")))?
            .ok_or_else(|| CliError::new("inspector pipe closed before replying"))?;
        serde_json::from_str(&line)
            .map_err(|e| CliError::new(format!("invalid JSON-RPC reply: {e}")))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (socket, request);
        Err(CliError::new(
            "inspect socket client is only supported on Unix and Windows",
        ))
    }
}

/// Handles one parsed MCP JSON-RPC request using `forward` for `tools/call`.
/// Returns `None` for notifications that require no reply.
pub fn handle_mcp_request(
    req: &Value,
    mut forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Option<Value> {
    if !req.is_object() {
        return Some(json!({
            "jsonrpc": "2.0",
            "id": Value::Null,
            "error": { "code": -32600, "message": "request must be a JSON object" }
        }));
    }
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id_val = id.unwrap_or(Value::Null);
    match method {
        "initialize" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "rune-inspect-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }
        })),
        "ping" => Some(json!({ "jsonrpc": "2.0", "id": id_val, "result": {} })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "result": mcp_tool_catalog(),
        })),
        "tools/call" => {
            let params = &req["params"];
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "error": { "code": -32602, "message": "tools/call requires string \"name\"" }
                }));
            };
            let Some(rpc_method) = map_mcp_tool_to_method(name) else {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "error": { "code": -32602, "message": format!("unknown tool {name:?}") }
                }));
            };
            let args = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => {
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "error": { "code": -32602, "message": "tools/call \"arguments\" must be a JSON object or null" }
                    }));
                }
            };
            let outcome = if rpc_method == "input" {
                forward_input_rpc(&args, &mut forward)
            } else {
                let rpc = json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": rpc_method,
                    "params": args,
                });
                forward(&rpc)
            };
            match outcome {
                Ok(resp) => {
                    let is_err = resp.get("error").is_some();
                    let body = if is_err {
                        &resp["error"]
                    } else {
                        &resp["result"]
                    };
                    let text = serde_json::to_string_pretty(body).unwrap_or_else(|_| "{}".into());
                    Some(json!({
                        "jsonrpc": "2.0",
                        "id": id_val,
                        "result": {
                            "content": [{ "type": "text", "text": text }],
                            "isError": is_err,
                        }
                    }))
                }
                Err(err) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id_val,
                    "result": {
                        "content": [{ "type": "text", "text": err.message }],
                        "isError": true,
                    }
                })),
            }
        }
        other => Some(json!({
            "jsonrpc": "2.0",
            "id": id_val,
            "error": { "code": -32601, "message": format!("unsupported MCP method {other:?}") }
        })),
    }
}

/// Runs the stdio newline-delimited MCP adapter forwarding to `opts.socket`.
pub fn run(opts: &InspectMcpArgs) -> Result<(), CliError> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = BufWriter::new(stdout.lock());
    let client = crate::inspect::ClientVersionInfo::current();
    let mut compat_checked = false;
    let hello_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "hello", "params": {} });
    while let Some(line) = read_line_bounded(&mut reader, MAX_MCP_LINE_BYTES)
        .map_err(|e| CliError::new(format!("MCP stdin read error: {e}")))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("parse error: {err}") }
                });
                write_json_line(&mut writer, &resp)
                    .map_err(|e| CliError::new(format!("MCP stdout write error: {e}")))?;
                continue;
            }
        };
        if !compat_checked
            && matches!(
                req.get("method").and_then(Value::as_str),
                Some("initialize" | "tools/call")
            )
            && let Ok(hello_resp) = send_inspect_rpc(&opts.socket, &hello_req)
            && let Some(hello_res) = hello_resp.get("result")
        {
            compat_checked = true;
            if let Some(diag) = crate::inspect::check_hello_compatibility(hello_res, &client, None)
            {
                eprintln!("rune: warning: {}", diag.message);
            }
        }
        if let Some(resp) = handle_mcp_request(&req, |rpc| send_inspect_rpc(&opts.socket, rpc)) {
            write_json_line(&mut writer, &resp)
                .map_err(|e| CliError::new(format!("MCP stdout write error: {e}")))?;
        }
    }
    Ok(())
}