//! Explicit D-Bus SASL `EXTERNAL` + `NEGOTIATE_UNIX_FD` handshake state machine.

use std::io;
use std::os::fd::BorrowedFd;

use rune_core::time::Instant;

use crate::error::{Error, Result};
use crate::sys::{self, POLLIN, POLLOUT, PollEntry};

const MAX_SASL_LINE_LEN: usize = 4096;

/// Explicit SASL client authentication state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthState {
    /// Sent `\0AUTH EXTERNAL <uid-hex>\r\n`.
    SentExternalWithUid,
    /// Container/rootless fallback after `REJECTED`: sent `AUTH EXTERNAL\r\n`.
    SentExternalEmpty,
    /// Server replied `DATA` to empty `AUTH EXTERNAL`: sent `DATA\r\n`.
    SentEmptyData,
    /// Server replied `OK <guid>`: sent `NEGOTIATE_UNIX_FD\r\n`.
    SentNegotiateUnixFd { guid: String },
    /// Handshake succeeded: `BEGIN\r\n` written; ready for binary framing.
    Authenticated { guid: String, unix_fd: bool },
    /// Handshake failed with a protocol diagnostic.
    Failed(&'static str),
}

/// Output effect returned by [`step`] for the transport driver to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AuthEffect {
    Send(&'static str),
    SendAndDone {
        send: &'static str,
        guid: String,
        unix_fd: bool,
    },
    Fail(&'static str),
}

/// Result of a completed SASL handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AuthResult {
    pub(crate) guid: String,
    pub(crate) unix_fd: bool,
}

/// Encodes a numeric UID as D-Bus SASL lowercase hex ASCII (e.g. `1000` -> `"31303030"`).
pub(crate) fn encode_uid_hex(uid: u32) -> String {
    let dec = uid.to_string();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(dec.len() * 2);
    for b in dec.bytes() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Pure transition function for [`AuthState`].
pub(crate) fn step(state: &mut AuthState, line: &str) -> AuthEffect {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    match core::mem::replace(state, AuthState::Failed("internal transition")) {
        AuthState::SentExternalWithUid => {
            if let Some(guid) = parse_ok_guid(trimmed) {
                *state = AuthState::SentNegotiateUnixFd { guid };
                AuthEffect::Send("NEGOTIATE_UNIX_FD\r\n")
            } else if trimmed.starts_with("REJECTED") || trimmed.starts_with("ERROR") {
                *state = AuthState::SentExternalEmpty;
                AuthEffect::Send("AUTH EXTERNAL\r\n")
            } else {
                *state = AuthState::Failed("unexpected SASL response to AUTH EXTERNAL <uid>");
                AuthEffect::Fail("unexpected SASL response to AUTH EXTERNAL <uid>")
            }
        }
        AuthState::SentExternalEmpty => {
            if let Some(guid) = parse_ok_guid(trimmed) {
                *state = AuthState::SentNegotiateUnixFd { guid };
                AuthEffect::Send("NEGOTIATE_UNIX_FD\r\n")
            } else if trimmed == "DATA" || trimmed.starts_with("DATA ") {
                *state = AuthState::SentEmptyData;
                AuthEffect::Send("DATA\r\n")
            } else {
                *state = AuthState::Failed("SASL EXTERNAL authentication rejected");
                AuthEffect::Fail("SASL EXTERNAL authentication rejected")
            }
        }
        AuthState::SentEmptyData => {
            if let Some(guid) = parse_ok_guid(trimmed) {
                *state = AuthState::SentNegotiateUnixFd { guid };
                AuthEffect::Send("NEGOTIATE_UNIX_FD\r\n")
            } else {
                *state = AuthState::Failed("SASL EXTERNAL empty DATA rejected");
                AuthEffect::Fail("SASL EXTERNAL empty DATA rejected")
            }
        }
        AuthState::SentNegotiateUnixFd { guid } => {
            if trimmed == "AGREE_UNIX_FD" {
                *state = AuthState::Authenticated { guid: guid.clone(), unix_fd: true };
                AuthEffect::SendAndDone { send: "BEGIN\r\n", guid, unix_fd: true }
            } else if trimmed.starts_with("ERROR") {
                *state = AuthState::Authenticated { guid: guid.clone(), unix_fd: false };
                AuthEffect::SendAndDone { send: "BEGIN\r\n", guid, unix_fd: false }
            } else {
                *state = AuthState::Failed("unexpected SASL response to NEGOTIATE_UNIX_FD");
                AuthEffect::Fail("unexpected SASL response to NEGOTIATE_UNIX_FD")
            }
        }
        other => {
            *state = other;
            AuthEffect::Fail("SASL state machine already terminated")
        }
    }
}

fn parse_ok_guid(line: &str) -> Option<String> {
    let guid = line.strip_prefix("OK ")?.trim();
    (!guid.is_empty()).then(|| guid.to_owned())
}

/// Runs the client-side SASL handshake on a non-blocking Unix socket up to `deadline`.
///
/// Server lines are read one byte at a time so zero binary D-Bus frame bytes are ever over-read
/// after `BEGIN\r\n`.
pub(crate) fn authenticate(
    sock: BorrowedFd<'_>,
    uid: u32,
    deadline: Option<Instant>,
) -> Result<AuthResult> {
    let uid_hex = encode_uid_hex(uid);
    let initial = format!("\0AUTH EXTERNAL {uid_hex}\r\n");
    write_all_deadline(sock, initial.as_bytes(), deadline)?;

    let mut state = AuthState::SentExternalWithUid;
    let mut line_buf = Vec::with_capacity(128);
    loop {
        read_line_deadline(sock, &mut line_buf, deadline)?;
        let line = core::str::from_utf8(&line_buf)
            .map_err(|_| Error::Protocol("non-UTF-8 SASL server line".into()))?;
        match step(&mut state, line) {
            AuthEffect::Send(bytes) => write_all_deadline(sock, bytes.as_bytes(), deadline)?,
            AuthEffect::SendAndDone { send, guid, unix_fd } => {
                write_all_deadline(sock, send.as_bytes(), deadline)?;
                return Ok(AuthResult { guid, unix_fd });
            }
            AuthEffect::Fail(msg) => return Err(Error::Protocol(msg.to_owned())),
        }
    }
}

pub(crate) fn write_all_deadline(
    sock: BorrowedFd<'_>,
    mut data: &[u8],
    deadline: Option<Instant>,
) -> Result<()> {
    use std::os::fd::AsRawFd;
    while !data.is_empty() {
        match sys::send_with_fds(sock, data, &[]) {
            Ok(0) => {
                return Err(Error::Io(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "socket closed during SASL write",
                )));
            }
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let timeout_ms = sys::remaining_poll_ms(deadline)?;
                let mut entry = [PollEntry { fd: sock.as_raw_fd(), events: POLLOUT, revents: 0 }];
                match sys::poll_fds(&mut entry, timeout_ms) {
                    Ok(0) => return Err(Error::TimedOut),
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(Error::Io(err)),
                }
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
    Ok(())
}

pub(crate) fn read_line_deadline(
    sock: BorrowedFd<'_>,
    out: &mut Vec<u8>,
    deadline: Option<Instant>,
) -> Result<()> {
    use std::os::fd::AsRawFd;
    out.clear();
    let mut fds = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match sys::recv_with_fds(sock, &mut byte, &mut fds) {
            Ok(n) => {
                if !fds.is_empty() {
                    return Err(Error::Protocol(
                        "unexpected Unix file descriptor received during SASL handshake".into(),
                    ));
                }
                if n == 0 {
                    return Err(Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "EOF during SASL handshake",
                    )));
                }
                out.push(byte[0]);
                if out.ends_with(b"\r\n") {
                    return Ok(());
                }
                if out.len() > MAX_SASL_LINE_LEN {
                    return Err(Error::Protocol("SASL line exceeds 4096 bytes".into()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let timeout_ms = sys::remaining_poll_ms(deadline)?;
                let mut entry = [PollEntry { fd: sock.as_raw_fd(), events: POLLIN, revents: 0 }];
                match sys::poll_fds(&mut entry, timeout_ms) {
                    Ok(0) => return Err(Error::TimedOut),
                    Ok(_) => {}
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                    Err(err) => return Err(Error::Io(err)),
                }
            }
            Err(e) => return Err(Error::Io(e)),
        }
    }
}

/// Minimal server-side SASL acceptor used by in-process `UnixStream::pair()` tests.
#[cfg(test)]
pub(crate) fn accept_test_auth(
    sock: BorrowedFd<'_>,
    allow_unix_fd: bool,
    reject_first_with_data_challenge: bool,
    deadline: Instant,
) -> Result<bool> {
    let deadline = Some(deadline);
    let mut line = Vec::new();
    // Consume leading NUL byte + first AUTH line.
    read_line_deadline(sock, &mut line, deadline)?;
    if line.first() != Some(&0) {
        return Err(Error::Protocol("missing leading NUL byte".into()));
    }
    let mut unix_fd = false;
    let first = core::str::from_utf8(&line[1..])
        .map_err(|_| Error::Protocol("invalid UTF-8".into()))?
        .trim_end_matches(['\r', '\n']);
    if !first.starts_with("AUTH EXTERNAL") {
        write_all_deadline(sock, b"REJECTED EXTERNAL\r\n", deadline)?;
        return Err(Error::Protocol("expected AUTH EXTERNAL".into()));
    }
    if reject_first_with_data_challenge {
        write_all_deadline(sock, b"REJECTED EXTERNAL\r\n", deadline)?;
        read_line_deadline(sock, &mut line, deadline)?;
        write_all_deadline(sock, b"DATA\r\n", deadline)?;
        read_line_deadline(sock, &mut line, deadline)?;
    }
    write_all_deadline(sock, b"OK 0123456789abcdef0123456789abcdef\r\n", deadline)?;
    loop {
        read_line_deadline(sock, &mut line, deadline)?;
        let cmd = core::str::from_utf8(&line)
            .map_err(|_| Error::Protocol("invalid UTF-8".into()))?
            .trim_end_matches(['\r', '\n']);
        if cmd == "NEGOTIATE_UNIX_FD" {
            if allow_unix_fd {
                unix_fd = true;
                write_all_deadline(sock, b"AGREE_UNIX_FD\r\n", deadline)?;
            } else {
                write_all_deadline(sock, b"ERROR not supported\r\n", deadline)?;
            }
        } else if cmd == "BEGIN" {
            return Ok(unix_fd);
        } else {
            return Err(Error::Protocol(format!("unexpected SASL command: {cmd}")));
        }
    }
}