//! Focusing an already-open X11 window with a forwarded `DESKTOP_STARTUP_ID` token.
//!
//! winit 0.30 consumes a startup token only while creating a window; `focus_window` sends
//! `_NET_ACTIVE_WINDOW` with `CurrentTime` (`0`) and no startup-notification `remove:` broadcast.
//! This module parses the token's `_TIME` timestamp and builds the EWMH `_NET_ACTIVE_WINDOW` and
//! Startup Notification `remove: ID=` payloads in platform-independent helpers (tested on every
//! host), then delivers both on the shared X11 connection (`platform::x11::query`).

/// EWMH `_NET_ACTIVE_WINDOW` `data.l[0]` source indication: `1` = normal application
/// (`0` = none/legacy client, `2` = pager / direct user action).
#[doc(hidden)] pub const ACTIVE_WINDOW_SOURCE_APPLICATION: u32 = 1;

/// Which Startup Notification `ClientMessage` atom a 20-byte chunk uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StartupChunkKind {
    /// First 20-byte chunk (`_NET_STARTUP_INFO_BEGIN`).
    Begin,
    /// Continuation chunk (`_NET_STARTUP_INFO`).
    Continue,
}

/// One 20-byte format-8 `ClientMessage` chunk of a Startup Notification broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct StartupChunk {
    #[doc(hidden)] pub kind: StartupChunkKind,
    #[doc(hidden)] pub data: [u8; 20],
}

/// Extracts the X server timestamp (`CARD32`) from the `_TIME<timestamp>` suffix of a
/// `DESKTOP_STARTUP_ID` value (Startup Notification Specification, "Desktop Entry" / "Startup
/// IDs"). Returns `None` when the suffix is missing, empty, non-decimal, or overflows `u32`.
#[doc(hidden)] pub fn parse_startup_timestamp(token: &str) -> Option<u32> {
    let (_, suffix) = token.rsplit_once("_TIME")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

/// Builds the five 32-bit words (`data.l[0..5]`) of an EWMH `_NET_ACTIVE_WINDOW` `ClientMessage`:
/// - `data.l[0]`: source indication (`1` = normal application)
/// - `data.l[1]`: timestamp from `DESKTOP_STARTUP_ID`'s `_TIME` suffix, or `0` (`CurrentTime`)
/// - `data.l[2]`: requestor's currently active window (`0` = none)
/// - `data.l[3..5]`: `0`
#[doc(hidden)] pub fn active_window_data(token: &str) -> [u32; 5] {
    let timestamp = parse_startup_timestamp(token).unwrap_or(0);
    [ACTIVE_WINDOW_SOURCE_APPLICATION, timestamp, 0, 0, 0]
}

/// Formats the NUL-terminated UTF-8 payload for a Startup Notification `remove: ID=<escaped>`
/// message (Startup Notification Specification, "Format of startup notification messages").
///
/// Values containing ASCII whitespace, `"`, or `\` are enclosed in double quotes with `"` and
/// `\` escaped by a leading `\`; plain IDs are emitted unquoted. Returns `None` for empty tokens
/// or tokens containing an embedded NUL byte.
#[doc(hidden)] pub fn remove_message_bytes(token: &str) -> Option<Vec<u8>> {
    if token.is_empty() || token.as_bytes().contains(&0) {
        return None;
    }
    let needs_quoting = token.bytes().any(|b| {
        b.is_ascii_whitespace() || b == 0x0B || b == b'"' || b == b'\\'
    });
    let mut out = Vec::with_capacity("remove: ID=".len() + token.len() + 3);
    out.extend_from_slice(b"remove: ID=");
    if needs_quoting {
        out.push(b'"');
        for b in token.bytes() {
            if b == b'"' || b == b'\\' {
                out.push(b'\\');
            }
            out.push(b);
        }
        out.push(b'"');
    } else {
        out.extend_from_slice(token.as_bytes());
    }
    // Startup Notification messages are terminated by a NUL byte (0x00).
    out.push(0);
    Some(out)
}

/// Splits a `remove: ID=<escaped>` Startup Notification message (including its terminating NUL
/// byte) into 20-byte format-8 `ClientMessage` chunks, NUL-padding the final chunk (Startup
/// Notification Specification, "Sending a startup notification message").
#[doc(hidden)] pub fn remove_message_chunks(token: &str) -> Option<Vec<StartupChunk>> {
    let bytes = remove_message_bytes(token)?;
    let chunks = bytes
        .chunks(20)
        .enumerate()
        .map(|(index, chunk)| {
            let mut data = [0u8; 20];
            data[..chunk.len()].copy_from_slice(chunk);
            let kind = if index == 0 { StartupChunkKind::Begin } else { StartupChunkKind::Continue };
            StartupChunk { kind, data }
        })
        .collect();
    Some(chunks)
}

/// Activates an open X11 window using `token` (`DESKTOP_STARTUP_ID`): sends `_NET_ACTIVE_WINDOW`
/// with the token's `_TIME` timestamp and broadcasts `remove: ID=<escaped>` via
/// `_NET_STARTUP_INFO_BEGIN` / `_NET_STARTUP_INFO`. Returns `false` when the token is invalid,
/// the window has no X11 handle, or the X server cannot be reached.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub fn activate(window: &winit::window::Window, token: &str) -> bool {
    use winit::platform::x11::WindowExtX11;

    let Some(chunks) = remove_message_chunks(token) else { return false };
    let active_data = active_window_data(token);
    let encoded: Vec<(bool, [u8; 20])> = chunks
        .iter()
        .map(|c| (matches!(c.kind, StartupChunkKind::Begin), c.data))
        .collect();
    window.activate_x11_startup(active_data, &encoded)
}
