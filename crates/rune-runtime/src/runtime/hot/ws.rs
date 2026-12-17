//! Blocking RFC 6455 localhost WebSocket client for Dioxus devserver (`dx`) hot-reload messages.
//!
//! Replaces `dioxus-devtools` (and its `tungstenite`/`tokio`/`dioxus-core` closure) with a
//! self-contained stdlib-only client that connects to `/_dioxus`, validates the RFC 6455
//! handshake, handles fragmented frames and ping/pong/close control frames, and decodes
//! `DevserverMsg::HotReload` jump tables for [`subsecond::apply_patch`].

#![forbid(unsafe_code)]

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
#[doc(hidden)] pub const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

#[doc(hidden)] pub const OP_CONT: u8 = 0x0;
#[doc(hidden)] pub const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
#[doc(hidden)] pub const OP_CLOSE: u8 = 0x8;
#[doc(hidden)] pub const OP_PING: u8 = 0x9;
#[doc(hidden)] pub const OP_PONG: u8 = 0xA;

/// Explicit frame reassembly state for fragmented RFC 6455 data messages.
enum FrameState {
    Idle,
    Text(Vec<u8>),
    Binary,
}

#[doc(hidden)] pub struct Frame {
    #[doc(hidden)] pub fin: bool,
    #[doc(hidden)] pub opcode: u8,
    #[doc(hidden)] pub payload: Vec<u8>,
}

/// Spawns a background reader thread that upgrades `stream` to a WebSocket on `/_dioxus`
/// and invokes `on_patch` for each `HotReload` jump table targeting `pid`.
#[doc(hidden)] pub fn spawn_devserver_listener(
    stream: TcpStream,
    addr: SocketAddr,
    aslr_reference: usize,
    build_id: u64,
    pid: u32,
    mut on_patch: impl FnMut(subsecond::JumpTable) + Send + 'static,
) {
    stream.set_nodelay(true).ok();
    let Ok(mut writer) = stream.try_clone() else {
        eprintln!("rune-hot: could not clone devserver socket; edits will not patch");
        return;
    };
    let mut reader = BufReader::new(stream);
    std::thread::Builder::new()
        .name("rune-hot-ws".into())
        .spawn(move || {
            let path = format!(
                "/_dioxus?aslr_reference={aslr_reference}&build_id={build_id}&pid={pid}"
            );
            let mut nonce = [0u8; 16];
            fill_entropy(&mut nonce);
            let key = base64_encode(&nonce);
            if let Err(error) = handshake(&mut reader, &mut writer, &addr.to_string(), &path, &key) {
                eprintln!("rune-hot: devserver handshake failed at {addr} ({error}); edits will not patch");
                return;
            }
            while let Ok(Some(text)) = read_text_message(&mut reader, &mut writer) {
                if let Some(table) = decode_hot_reload_patch(&text, pid) {
                    on_patch(table);
                }
            }
        })
        .ok();
}

/// Decodes a `DevserverMsg::HotReload` JSON payload and returns its [`subsecond::JumpTable`]
/// when `for_pid` matches `pid`.
#[doc(hidden)] pub fn decode_hot_reload_patch(text: &str, pid: u32) -> Option<subsecond::JumpTable> {
    let root = rune_json::parse_owned(text).ok()?;
    let reload = root.get("HotReload")?;
    if reload.get("for_pid").and_then(rune_json::Value::as_u64) != Some(u64::from(pid)) {
        return None;
    }
    let jump_table = reload.get("jump_table")?;
    if jump_table.is_null() {
        return None;
    }
    let lib = std::path::PathBuf::from(jump_table.get("lib")?.as_str()?);
    let entries = jump_table.get("map")?.as_object()?;
    let mut map =
        std::collections::HashMap::with_capacity_and_hasher(entries.len(), Default::default());
    for (old, new) in entries {
        let canonical = old == "0"
            || (old.as_bytes().first().is_some_and(|&b| (b'1'..=b'9').contains(&b))
                && old.bytes().all(|b| b.is_ascii_digit()));
        if !canonical {
            return None;
        }
        map.insert(old.parse::<u64>().ok()?, new.as_u64()?);
    }
    Some(subsecond::JumpTable {
        lib,
        map,
        aslr_reference: jump_table.get("aslr_reference")?.as_u64()?,
        new_base_address: jump_table.get("new_base_address")?.as_u64()?,
        ifunc_count: jump_table.get("ifunc_count")?.as_u64()?,
    })
}

/// Reads the HTTP response header block up to and including `\r\n\r\n`, bounding total bytes
/// at [`MAX_HEADER_BYTES`] before allocating and leaving any trailing WebSocket frame bytes
/// untouched in `reader`'s internal buffer.
fn read_bounded_headers<R: BufRead>(reader: &mut R) -> io::Result<String> {
    let mut raw = Vec::new();
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                if raw.is_empty() { "empty HTTP response" } else { "truncated HTTP headers" },
            ));
        }
        let mut consumed = 0usize;
        let mut done = false;
        for &byte in chunk {
            if raw.len() >= MAX_HEADER_BYTES {
                return Err(invalid_data("HTTP response headers too large"));
            }
            raw.push(byte);
            consumed += 1;
            if raw.ends_with(b"\r\n\r\n") {
                done = true;
                break;
            }
        }
        reader.consume(consumed);
        if done {
            return String::from_utf8(raw)
                .map_err(|_| invalid_data("non-UTF-8 HTTP response headers"));
        }
    }
}

/// Performs an RFC 6455 client opening handshake and verifies `Sec-WebSocket-Accept`.
#[doc(hidden)] pub fn handshake<R: BufRead, W: Write>(
    reader: &mut R,
    writer: &mut W,
    host: &str,
    path_and_query: &str,
    key: &str,
) -> io::Result<()> {
    write!(
        writer,
        "GET {path_and_query} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         \r\n"
    )?;
    writer.flush()?;

    let head = read_bounded_headers(reader)?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") || code != "101" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("expected HTTP 101 Switching Protocols, got: {}", status_line.trim()),
        ));
    }

    let expected_accept = sec_websocket_accept(key);
    let mut saw_upgrade = false;
    let mut saw_connection = false;
    let mut accept_ok = false;

    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("upgrade") {
                saw_upgrade = value.eq_ignore_ascii_case("websocket");
            } else if name.eq_ignore_ascii_case("connection") {
                saw_connection = value
                    .split(',')
                    .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"));
            } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
                accept_ok = value == expected_accept;
            }
        }
    }

    if !saw_upgrade || !saw_connection || !accept_ok {
        return Err(invalid_data(
            "invalid WebSocket upgrade headers or Sec-WebSocket-Accept mismatch",
        ));
    }
    Ok(())
}

/// Reads the next complete UTF-8 text message from the server, enforcing RFC 6455 §5.1
/// unmasked server framing, handling fragmentation, and replying to Ping/Close control frames.
/// Returns `Ok(None)` on clean close or EOF.
#[doc(hidden)] pub fn read_text_message<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
) -> io::Result<Option<String>> {
    let mut state = FrameState::Idle;
    loop {
        let Some(frame) = read_frame(reader, false)? else {
            return Ok(None);
        };
        match frame.opcode {
            OP_CLOSE => {
                let code = if frame.payload.len() >= 2 { &frame.payload[..2] } else { &[] };
                write_client_frame(writer, OP_CLOSE, code).ok();
                return Ok(None);
            }
            OP_PING => {
                write_client_frame(writer, OP_PONG, &frame.payload)?;
            }
            OP_PONG => {}
            OP_TEXT => {
                if !matches!(state, FrameState::Idle) {
                    return Err(invalid_data("text frame started before previous message finished"));
                }
                if frame.fin {
                    return String::from_utf8(frame.payload)
                        .map(Some)
                        .map_err(|_| invalid_data("non-UTF-8 text frame"));
                }
                state = FrameState::Text(frame.payload);
            }
            OP_BINARY => {
                if !matches!(state, FrameState::Idle) {
                    return Err(invalid_data("binary frame started before previous message finished"));
                }
                if !frame.fin {
                    state = FrameState::Binary;
                }
            }
            OP_CONT => match &mut state {
                FrameState::Idle => {
                    return Err(invalid_data("unexpected continuation frame"));
                }
                FrameState::Text(buf) => {
                    if buf.len().saturating_add(frame.payload.len()) > MAX_MESSAGE_BYTES {
                        return Err(invalid_data("fragmented message exceeds size limit"));
                    }
                    buf.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let FrameState::Text(done) = std::mem::replace(&mut state, FrameState::Idle)
                        else {
                            unreachable!();
                        };
                        return String::from_utf8(done)
                            .map(Some)
                            .map_err(|_| invalid_data("non-UTF-8 fragmented text message"));
                    }
                }
                FrameState::Binary => {
                    if frame.fin {
                        state = FrameState::Idle;
                    }
                }
            },
            _ => return Err(invalid_data("unsupported WebSocket opcode")),
        }
    }
}

#[doc(hidden)] pub fn read_frame<R: Read>(reader: &mut R, allow_masked: bool) -> io::Result<Option<Frame>> {
    let mut first = [0u8; 1];
    loop {
        match reader.read(&mut first) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    let mut second = [0u8; 1];
    reader.read_exact(&mut second)?;

    let b0 = first[0];
    let b1 = second[0];
    if (b0 & 0x70) != 0 {
        return Err(invalid_data("non-zero WebSocket RSV bits"));
    }
    let fin = (b0 & 0x80) != 0;
    let opcode = b0 & 0x0f;
    let masked = (b1 & 0x80) != 0;
    if masked && !allow_masked {
        return Err(invalid_data("server-to-client WebSocket frame must not be masked"));
    }
    let len7 = b1 & 0x7f;

    let payload_len: u64 = match len7 {
        0..=125 => u64::from(len7),
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext)?;
            u64::from(u16::from_be_bytes(ext))
        }
        127 => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext)?;
            let len = u64::from_be_bytes(ext);
            if (len >> 63) != 0 {
                return Err(invalid_data("invalid 64-bit WebSocket payload length"));
            }
            len
        }
        _ => unreachable!(),
    };

    if opcode >= 0x8 && (!fin || payload_len > 125) {
        return Err(invalid_data("control frame must be unfragmented and <= 125 bytes"));
    }
    if payload_len > MAX_MESSAGE_BYTES as u64 {
        return Err(invalid_data("WebSocket frame exceeds size limit"));
    }

    let mask_key = if masked {
        let mut key = [0u8; 4];
        reader.read_exact(&mut key)?;
        Some(key)
    } else {
        None
    };

    let mut payload = vec![0u8; payload_len as usize];
    reader.read_exact(&mut payload)?;
    if let Some(key) = mask_key {
        for (i, byte) in payload.iter_mut().enumerate() {
            *byte ^= key[i & 3];
        }
    }
    Ok(Some(Frame { fin, opcode, payload }))
}

/// Writes a masked RFC 6455 client-to-server frame (used for Pong and Close replies).
#[doc(hidden)] pub fn write_client_frame<W: Write>(
    writer: &mut W,
    opcode: u8,
    payload: &[u8],
) -> io::Result<()> {
    let mut header = [0u8; 14];
    header[0] = 0x80 | (opcode & 0x0f);
    let len = payload.len();
    let mut pos = 2;
    if len <= 125 {
        header[1] = 0x80 | (len as u8);
    } else if len <= u16::MAX as usize {
        header[1] = 0x80 | 126;
        header[2..4].copy_from_slice(&(len as u16).to_be_bytes());
        pos = 4;
    } else {
        header[1] = 0x80 | 127;
        header[2..10].copy_from_slice(&(len as u64).to_be_bytes());
        pos = 10;
    }
    let mut mask = [0u8; 4];
    fill_entropy(&mut mask);
    header[pos..pos + 4].copy_from_slice(&mask);
    writer.write_all(&header[..pos + 4])?;
    if !payload.is_empty() {
        let mut masked = Vec::with_capacity(len);
        for (i, &b) in payload.iter().enumerate() {
            masked.push(b ^ mask[i & 3]);
        }
        writer.write_all(&masked)?;
    }
    writer.flush()
}

/// Computes the RFC 6455 Section 4.2.2 `Sec-WebSocket-Accept` header value for `key`.
#[doc(hidden)] pub fn sec_websocket_accept(key: &str) -> String {
    let trimmed = key.trim().as_bytes();
    let mut input = Vec::with_capacity(trimmed.len() + WS_GUID.len());
    input.extend_from_slice(trimmed);
    input.extend_from_slice(WS_GUID);
    base64_encode(&sha1(&input))
}

/// Standard FIPS 180-4 SHA-1 (used exclusively for the RFC 6455 opening handshake).
#[doc(hidden)] pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h = [0x6745_2301u32, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).next_multiple_of(64));
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.into_iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[doc(hidden)] pub fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((triple >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(triple & 0x3f) as usize] as char } else { '=' });
    }
    out
}

/// Fills `out` with unpredictable bytes derived from OS-seeded [`RandomState`] mixed with a
/// monotonic counter, used for `Sec-WebSocket-Key` nonces and client frame masking keys.
fn fill_entropy(out: &mut [u8]) {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    for chunk in out.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        let bytes = hasher.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
