//! Cross-platform client transport (Unix domain socket + Windows local named pipe) and thin
//! optional MCP (Model Context Protocol) stdio JSON-RPC 2.0 adapter (`rune inspect mcp`).

mod catalog;

use std::borrow::Cow;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use rune_json::{JsonError, Value};

use crate::CliError;
use crate::args::{InspectMcpArgs, error_fmt};
use crate::json::{get_or_null, json, obj_get, obj_set, parse_str, sorted_object, write_line};

pub use catalog::{map_mcp_tool_to_method, mcp_tool_catalog};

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
/// `crates/rune-devtools/src/tooling/inspect_socket/transport.rs`.
pub const UNIX_SUN_PATH_MAX: usize = if cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)) {
    103
} else {
    107
};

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
        return Err(message_fmt(format_args!(
            "Unix inspect socket path is {} bytes, exceeding SUN_PATH_MAX limit of {max_len} bytes (use a shorter path such as /tmp/rune.sock)",
            bytes.len()
        )));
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
/// `crates/rune-devtools/src/tooling/inspect_socket.rs::normalize_windows_pipe_name`.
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
        return Err(pipe_err(
            "Windows inspect transport requires a local named pipe path starting with \\\\.\\pipe\\",
            raw,
        ));
    };
    if rest.is_empty() || rest.starts_with('\\') || rest.ends_with('\\') {
        return Err(pipe_err(
            "Windows pipe name after \\\\.\\pipe\\ must be non-empty without leading/trailing backslashes",
            raw,
        ));
    }
    if rest
        .split('\\')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(pipe_err("Windows pipe path contains invalid relative or empty segment", raw));
    }
    let mut canonical = String::with_capacity(9 + rest.len());
    canonical.push_str(r"\\.\pipe\");
    canonical.push_str(rest);
    let utf16_len = canonical.encode_utf16().count();
    if utf16_len > MAX_WINDOWS_PIPE_UNITS {
        return Err(message_fmt(format_args!(
            "Windows pipe path is {utf16_len} UTF-16 units, exceeding limit of {MAX_WINDOWS_PIPE_UNITS}"
        )));
    }
    Ok(canonical)
}

/// `<what> (got <raw:?>)`, built off the pipe-name validation success path.
#[cold]
#[inline(never)]
fn pipe_err(what: &str, raw: &str) -> String {
    format!("{what} (got {raw:?})")
}

/// A formatted validation message, built off the success path.
#[cold]
#[inline(never)]
fn message_fmt(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Groups a multi-step `events` array into ordered timestamp buckets when `awaitFrame` is enabled
/// and events carry at least two distinct finite `"t"` values. Returns `None` when the request
/// should be forwarded as a single atomic `input` RPC call.
fn split_paced_input_buckets(params: &[(String, Value)]) -> Option<Vec<Vec<Value>>> {
    match obj_get(params, "awaitFrame") {
        None | Some(Value::Null) | Some(Value::Bool(true)) => {}
        _ => return None,
    }
    if let Some(t) = obj_get(params, "timeout")
        && !t.is_null()
        && !t
            .as_f64()
            .is_some_and(|s| s.is_finite() && (0.0..=MAX_WAIT_TIMEOUT_S).contains(&s))
    {
        return None;
    }
    let events = obj_get(params, "events")?.as_array()?;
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

    rune_core::sort::small_sort_unstable_by(&mut tagged, |a, b| {
        a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)).is_lt()
    });

    let buckets: Vec<Vec<Value>> = tagged
        .chunk_by(|a, b| a.0.to_bits() == b.0.to_bits())
        .map(|run| run.iter().map(|&(_, _, ev)| ev.clone()).collect())
        .collect();
    (buckets.len() >= 2).then_some(buckets)
}

/// Forwards an `input` JSON-RPC call through `forward`, automatically pacing multi-step `events`
/// arrays across presented frames whenever events specify distinct `"t"` timestamps and
/// `awaitFrame` is not `false`.
#[inline]
pub fn forward_input_rpc(
    params: &Value,
    forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Result<Value, CliError> {
    let mut forward = forward;
    forward_input_rpc_dyn(params, &mut forward)
}

#[inline(never)]
fn forward_input_rpc_dyn(
    params: &Value,
    forward: &mut dyn FnMut(&Value) -> Result<Value, CliError>,
) -> Result<Value, CliError> {
    let paced = params
        .as_object()
        .and_then(|obj| Some((obj, split_paced_input_buckets(obj)?)));
    let Some((obj, buckets)) = paced else {
        return forward(&inspect_rpc("input", params.clone()));
    };

    let window = obj_get(obj, "window").cloned();
    let total_timeout = obj_get(obj, "timeout").and_then(Value::as_f64);
    #[allow(clippy::disallowed_methods)] // rune-cli is native-only and intentionally avoids rune-core
    let started = Instant::now();
    let step_count = buckets.len();
    let mut total_dispatched: u64 = 0;
    let mut last_resp: Option<Value> = None;

    for bucket in buckets {
        let mut step_params = vec![
            ("events".into(), Value::Array(bucket)),
            ("awaitFrame".into(), Value::Bool(true)),
        ];
        if let Some(w) = &window {
            step_params.push(("window".into(), w.clone()));
        }
        if let Some(limit) = total_timeout {
            let remaining = (limit - started.elapsed().as_secs_f64()).max(0.0);
            step_params.push(("timeout".into(), json!(remaining)));
        }
        let resp = forward(&inspect_rpc("input", sorted_object(step_params)))?;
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
        obj_set(res, "dispatched", json!(total_dispatched));
        obj_set(res, "steps", json!(step_count));
    }
    Ok(final_resp)
}

/// A `rune-inspect` JSON-RPC 2.0 request envelope (`id` 1) calling `method` with `params`.
fn inspect_rpc(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
}

/// An MCP JSON-RPC 2.0 reply carrying `result` for request `id`.
fn mcp_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An MCP JSON-RPC 2.0 error reply for request `id`.
fn mcp_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// [`mcp_error`] for a formatted message, kept out of line so the request path stays small.
#[cold]
#[inline(never)]
fn mcp_error_fmt(id: Value, code: i64, message: std::fmt::Arguments<'_>) -> Value {
    mcp_error(id, code, &message.to_string())
}

#[cold]
#[inline(never)]
fn line_too_long(limit: usize) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("line exceeds {limit}-byte limit"))
}

#[inline(never)]
fn read_line_bounded(reader: &mut dyn BufRead, limit: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        let newline = chunk.iter().position(|&b| b == b'\n');
        let take = newline.unwrap_or(chunk.len());
        if buf.len().saturating_add(take) > limit {
            return Err(line_too_long(limit));
        }
        buf.extend_from_slice(&chunk[..take]);
        reader.consume(take + usize::from(newline.is_some()));
        if newline.is_some() {
            break;
        }
    }
    if buf.ends_with(b"\r") {
        buf.pop();
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 line"))
}

fn write_json_line(writer: &mut dyn Write, value: &Value) -> io::Result<()> {
    write_line(writer, value, false)
}

/// Blocks until a Windows named-pipe instance becomes available or `rem` elapses.
///
/// Returns `true` when the caller should retry opening the pipe, or `false` once `WaitNamedPipeW`
/// reports `ERROR_SEM_TIMEOUT`.
#[cfg(windows)]
#[allow(unsafe_code)]
fn wait_named_pipe(wide_name: &[u16], rem: Duration) -> bool {
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_SEM_TIMEOUT: i32 = 121;
    const FALLBACK_SLEEP: Duration = Duration::from_millis(20);
    // Clamp into `[1, u32::MAX - 1]` so `0` (`NMPWAIT_USE_DEFAULT_WAIT`) and
    // `u32::MAX` (`NMPWAIT_WAIT_FOREVER`) are never passed to `WaitNamedPipeW`.
    const MAX_WAIT_MS: u128 = (u32::MAX - 1) as u128;
    unsafe extern "system" {
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> i32;
    }

    let timeout_ms = rem.as_millis().clamp(1, MAX_WAIT_MS) as u32;
    // SAFETY: `wide_name` is a valid, aligned, NUL-terminated UTF-16 string (constructed with a
    // trailing `0` in `send_inspect_rpc`) alive for the duration of the `WaitNamedPipeW` call.
    if unsafe { WaitNamedPipeW(wide_name.as_ptr(), timeout_ms) } != 0 {
        return true;
    }
    match io::Error::last_os_error().raw_os_error() {
        Some(ERROR_SEM_TIMEOUT) => false,
        // Pipe closed or briefly absent between server instances; a capped sleep matches the prior
        // 20 ms cadence and lets the next `open` surface `ERROR_FILE_NOT_FOUND` directly.
        Some(ERROR_FILE_NOT_FOUND) => {
            std::thread::sleep(FALLBACK_SLEEP.min(rem));
            true
        }
        // Any other unexpected error: cap with the same sleep so retries cannot busy-spin.
        _ => {
            std::thread::sleep(FALLBACK_SLEEP.min(rem));
            true
        }
    }
}

#[cold]
#[inline(never)]
fn invalid_rpc_reply(e: JsonError) -> CliError {
    CliError::new(format!("invalid JSON-RPC reply: {e}"))
}

#[cold]
#[inline(never)]
fn mcp_stdout_err(e: io::Error) -> CliError {
    CliError::new(format!("MCP stdout write error: {e}"))
}

/// Sends one newline-delimited JSON-RPC 2.0 request over strict loopback TCP
/// (`tcp://127.0.0.1:<port>` or `tcp://[::1]:<port>`) for `adb forward` / `iproxy` tunnels.
fn send_inspect_rpc_loopback_tcp(addr_str: &str, request: &Value) -> Result<Value, CliError> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};

    let addr: SocketAddr = addr_str.parse().map_err(|_| {
        CliError::usage(format!(
            "tcp:// inspect endpoint requires a literal loopback address (127.0.0.1:<port> or [::1]:<port>), got {addr_str:?}"
        ))
    })?;
    if !matches!(addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST) | IpAddr::V6(Ipv6Addr::LOCALHOST)) {
        return Err(CliError::usage(format!(
            "tcp:// inspect endpoint must target strict loopback (127.0.0.1 or [::1]), refusing {addr}"
        )));
    }
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| {
        error_fmt(format_args!("failed to connect to tcp://{addr}: {e}"))
    })?;
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(rpc_read_timeout(request))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
    {
        let mut writer = BufWriter::new(&mut stream);
        write_json_line(&mut writer, request).map_err(|e| {
            error_fmt(format_args!("failed to write to tcp://{addr}: {e}"))
        })?;
    }
    let mut reader = BufReader::new(stream);
    let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
        .map_err(|e| error_fmt(format_args!("failed to read reply from tcp://{addr}: {e}")))?
        .ok_or_else(|| CliError::new("inspector socket closed before replying"))?;
    parse_str(&line).map_err(invalid_rpc_reply)
}

/// Sends one newline-delimited JSON-RPC 2.0 request to a local `rune-inspect` socket, Windows
/// named pipe, or strict loopback TCP tunnel (`tcp://127.0.0.1:<port>`) and reads one bounded
/// JSON reply.
pub fn send_inspect_rpc(socket: &Path, request: &Value) -> Result<Value, CliError> {
    if let Some(raw) = socket.to_str()
        && let Some(addr_str) = raw.strip_prefix("tcp://")
    {
        return send_inspect_rpc_loopback_tcp(addr_str, request);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;

        crate::inspect::unix_socket::validate_unix_socket_path_input(socket.as_os_str().as_bytes())
            .map_err(CliError::usage)?;
        let mut stream = crate::inspect::unix_socket::connect_unix_stream(socket).map_err(|e| {
            error_fmt(format_args!("failed to connect to {}: {e}", socket.display()))
        })?;
        stream.set_read_timeout(Some(rpc_read_timeout(request))).ok();
        stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
        {
            let mut writer = BufWriter::new(&mut stream);
            write_json_line(&mut writer, request).map_err(|e| {
                error_fmt(format_args!("failed to write to {}: {e}", socket.display()))
            })?;
        }
        let mut reader = BufReader::new(stream);
        let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
            .map_err(|e| error_fmt(format_args!("failed to read reply: {e}")))?
            .ok_or_else(|| CliError::new("inspector socket closed before replying"))?;
        parse_str(&line).map_err(invalid_rpc_reply)
    }

    #[cfg(windows)]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::OpenOptionsExt;

        // Prevent a named-pipe server from impersonating the CLI client's token.
        const SECURITY_SQOS_PRESENT: u32 = 0x0010_0000;
        const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
        const ERROR_PIPE_BUSY: i32 = 231;
        const BUSY_WAIT_TIMEOUT: Duration = Duration::from_millis(200);

        let raw = socket
            .to_str()
            .ok_or_else(|| CliError::usage("Windows named pipe path must be valid UTF-8"))?;
        let normalized = normalize_windows_pipe_name(raw).map_err(CliError::usage)?;
        let wide: Vec<u16> = OsStr::new(&normalized)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // Synchronous `std::fs::File` avoids pulling `windows-sys` into `rune-cli`; block on
        // `WaitNamedPipeW` across concurrent client handoffs instead of sleeping in a poll loop.
        let started = rune_core::time::now();
        let mut pipe = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION)
                .open(&normalized)
            {
                Ok(f) => break f,
                Err(e) => {
                    if e.raw_os_error() == Some(ERROR_PIPE_BUSY) {
                        let rem = BUSY_WAIT_TIMEOUT.saturating_sub(
                            rune_core::time::now().saturating_duration_since(started),
                        );
                        if !rem.is_zero() && wait_named_pipe(&wide, rem) {
                            continue;
                        }
                    }
                    return Err(error_fmt(format_args!(
                        "failed to open pipe {normalized}: {e}"
                    )));
                }
            }
        };
        {
            let mut writer = BufWriter::new(&mut pipe);
            write_json_line(&mut writer, request)
                .map_err(|e| error_fmt(format_args!("failed to write to pipe {normalized}: {e}")))?;
        }
        let mut reader = BufReader::new(pipe);
        let line = read_line_bounded(&mut reader, MAX_RPC_REPLY_BYTES)
            .map_err(|e| error_fmt(format_args!("failed to read pipe reply: {e}")))?
            .ok_or_else(|| CliError::new("inspector pipe closed before replying"))?;
        parse_str(&line).map_err(invalid_rpc_reply)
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
#[inline]
pub fn handle_mcp_request(
    req: &Value,
    forward: impl FnMut(&Value) -> Result<Value, CliError>,
) -> Option<Value> {
    let mut forward = forward;
    handle_mcp_request_dyn(req, &mut forward)
}

#[inline(never)]
fn handle_mcp_request_dyn(
    req: &Value,
    forward: &mut dyn FnMut(&Value) -> Result<Value, CliError>,
) -> Option<Value> {
    if !req.is_object() {
        let message = "request must be a JSON object";
        return Some(mcp_error(Value::Null, -32600, message));
    }
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    if method.starts_with("notifications/") || id.is_none() {
        return None;
    }
    let id_val = id.unwrap_or(Value::Null);
    match method {
        "initialize" => Some(mcp_result(
            id_val,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "rune-inspect-mcp",
                    "version": env!("CARGO_PKG_VERSION"),
                }
            }),
        )),
        "ping" => Some(mcp_result(id_val, json!({}))),
        "tools/list" => Some(mcp_result(id_val, mcp_tool_catalog())),
        "tools/call" => {
            let params = get_or_null(req, "params");
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                let message = "tools/call requires string \"name\"";
                return Some(mcp_error(id_val, -32602, message));
            };
            let Some(rpc_method) = map_mcp_tool_to_method(name) else {
                return Some(mcp_error_fmt(id_val, -32602, format_args!("unknown tool {name:?}")));
            };
            let args = match params.get("arguments") {
                None | Some(Value::Null) => json!({}),
                Some(v @ Value::Object(_)) => v.clone(),
                Some(_) => {
                    let message = "tools/call \"arguments\" must be a JSON object or null";
                    return Some(mcp_error(id_val, -32602, message));
                }
            };
            let outcome = if rpc_method == "input" {
                forward_input_rpc_dyn(&args, forward)
            } else {
                forward(&inspect_rpc(rpc_method, args))
            };
            let (text, is_err) = match outcome {
                Ok(resp) => {
                    let is_err = resp.get("error").is_some();
                    let body = if is_err {
                        get_or_null(&resp, "error")
                    } else {
                        get_or_null(&resp, "result")
                    };
                    let text = rune_json::to_string_pretty(body).unwrap_or_else(|_| "{}".into());
                    (text, is_err)
                }
                Err(err) => (err.message, true),
            };
            let content = json!([{ "type": "text", "text": text }]);
            let result = json!({ "content": content, "isError": is_err });
            Some(mcp_result(id_val, result))
        }
        other => {
            Some(mcp_error_fmt(id_val, -32601, format_args!("unsupported MCP method {other:?}")))
        }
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
        .map_err(|e| error_fmt(format_args!("MCP stdin read error: {e}")))?
    {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match parse_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                let resp = mcp_error_fmt(Value::Null, -32700, format_args!("parse error: {err}"));
                write_json_line(&mut writer, &resp).map_err(mcp_stdout_err)?;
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
            write_json_line(&mut writer, &resp).map_err(mcp_stdout_err)?;
        }
    }
    Ok(())
}
