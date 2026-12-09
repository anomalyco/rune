//! Cross-platform client transport (Unix domain socket + Windows local named pipe) and thin
//! optional MCP (Model Context Protocol) stdio JSON-RPC 2.0 adapter (`rune inspect mcp`).

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;
use crate::args::InspectMcpArgs;

/// Safety cap for a single JSON-RPC reply read from the inspector socket (8 MiB).
const MAX_RPC_REPLY_BYTES: usize = 8 * 1024 * 1024;
/// Safety cap for a single incoming MCP stdio line (1 MiB).
const MAX_MCP_LINE_BYTES: usize = 1024 * 1024;
/// Maximum UTF-16 code units allowed in a Win32 named pipe path (mirrors `rune::tooling::inspect_socket`).
const MAX_WINDOWS_PIPE_UNITS: usize = 256;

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
    let normalized = raw.replace('/', "\\");
    let lower = normalized.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix(r"\\.\pipe\").map(|_| &normalized[9..]) else {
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
    let canonical = format!(r"\\.\pipe\{rest}");
    let utf16_len = canonical.encode_utf16().count();
    if utf16_len > MAX_WINDOWS_PIPE_UNITS {
        return Err(format!(
            "Windows pipe path is {utf16_len} UTF-16 units, exceeding limit of {MAX_WINDOWS_PIPE_UNITS}"
        ));
    }
    Ok(canonical)
}

/// Supported MCP tool declarations forwarding to the local `rune-inspect` v2 socket.
pub fn mcp_tool_catalog() -> Value {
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
        "rune_capture_save" => Some("capture.save"),
        "rune_snap" => Some("snap"),
        "rune_wait" => Some("wait"),
        "rune_clock" => Some("clock"),
        _ => None,
    }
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

/// Sends one newline-delimited JSON-RPC 2.0 request to a local `rune-inspect` socket or Windows
/// named pipe and reads one bounded JSON reply.
pub fn send_inspect_rpc(socket: &Path, request: &Value) -> Result<Value, CliError> {
    let mut wire = serde_json::to_vec(request)
        .map_err(|e| CliError::new(format!("failed to encode JSON-RPC request: {e}")))?;
    wire.push(b'\n');

    #[cfg(unix)]
    {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;
        let mut stream = UnixStream::connect(socket).map_err(|e| {
            CliError::new(format!("failed to connect to {}: {e}", socket.display()))
        })?;
        stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
        stream
            .write_all(&wire)
            .and_then(|()| stream.flush())
            .map_err(|e| CliError::new(format!("failed to write to {}: {e}", socket.display())))?;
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
        use std::time::Duration;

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
        pipe.write_all(&wire)
            .and_then(|()| pipe.flush())
            .map_err(|e| CliError::new(format!("failed to write to pipe {normalized}: {e}")))?;
        let mut reader = BufReader::new(pipe);
        let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
            .map_err(|e| CliError::new(format!("failed to read pipe reply: {e}")))?
            .ok_or_else(|| CliError::new("inspector pipe closed before replying"))?;
        serde_json::from_str(&line)
            .map_err(|e| CliError::new(format!("invalid JSON-RPC reply: {e}")))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (socket, wire);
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
            let rpc = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": rpc_method,
                "params": args,
            });
            match forward(&rpc) {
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
    let mut writer = stdout.lock();
    loop {
        let Some(line) = read_line_bounded(&mut reader, MAX_MCP_LINE_BYTES)
            .map_err(|e| CliError::new(format!("MCP stdin read error: {e}")))?
        else {
            break;
        };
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
                writeln!(writer, "{resp}")
                    .and_then(|()| writer.flush())
                    .map_err(|e| CliError::new(format!("MCP stdout write error: {e}")))?;
                continue;
            }
        };
        if let Some(resp) = handle_mcp_request(&req, |rpc| send_inspect_rpc(&opts.socket, rpc)) {
            writeln!(writer, "{resp}")
                .and_then(|()| writer.flush())
                .map_err(|e| CliError::new(format!("MCP stdout write error: {e}")))?;
        }
    }
    Ok(())
}
