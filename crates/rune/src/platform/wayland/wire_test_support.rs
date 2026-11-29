//! Wayland wire-format helpers shared by the tests that drive a mock compositor over a socket pair.

use std::io::Write;
use std::os::unix::net::UnixStream;

use wayland_client::Connection;

pub(crate) fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

pub(crate) fn push_str(buf: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    push_u32(buf, (bytes.len() + 1) as u32);
    buf.extend_from_slice(bytes);
    buf.push(0);
    while buf.len() % 4 != 0 {
        buf.push(0);
    }
}

pub(crate) fn send_msg(stream: &mut UnixStream, sender_id: u32, opcode: u16, payload: &[u8]) -> std::io::Result<()> {
    let total = 8 + payload.len();
    let mut msg = Vec::with_capacity(total);
    push_u32(&mut msg, sender_id);
    push_u32(&mut msg, ((total as u32) << 16) | u32::from(opcode));
    msg.extend_from_slice(payload);
    stream.write_all(&msg)
}

/// Sends `wl_callback.done(serial)` for `callback_id`.
pub(crate) fn send_done(stream: &mut UnixStream, callback_id: u32, serial: u32) -> std::io::Result<()> {
    let mut msg = Vec::with_capacity(12);
    msg.extend_from_slice(&callback_id.to_ne_bytes());
    msg.extend_from_slice(&(12u32 << 16).to_ne_bytes());
    msg.extend_from_slice(&serial.to_ne_bytes());
    stream.write_all(&msg)
}

pub(crate) fn u32_at(buf: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes([buf[offset], buf[offset + 1], buf[offset + 2], buf[offset + 3]])
}

/// Reads whatever the mock compositor has sent into the host connection's queues without blocking
/// on an already-prepared read.
pub(crate) fn host_read_once(host: &Connection) {
    let guard = host.prepare_read().or_else(|| {
        host.backend().dispatch_inner_queue().ok();
        host.prepare_read()
    });
    if let Some(guard) = guard {
        guard.read().ok();
    }
}
