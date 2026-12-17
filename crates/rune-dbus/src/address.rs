//! D-Bus transport address parser and session/system bus discovery (`unix:path=` and Linux
//! `unix:abstract=`).

use std::os::unix::net::UnixStream;

use rune_core::env::var;
use rune_core::time::Instant;

use crate::error::{Error, Result};
use crate::sys;

/// Parsed single D-Bus Unix transport endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transport {
    UnixPath(String),
    #[cfg(target_os = "linux")]
    UnixAbstract(Vec<u8>),
}

/// Ordered list of D-Bus transport endpoints parsed from a D-Bus address string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    entries: Vec<Transport>,
}

impl Address {
    /// Resolves the session bus address (`$DBUS_SESSION_BUS_ADDRESS`, `$XDG_RUNTIME_DIR/bus`,
    /// or `/run/user/<euid>/bus`).
    pub fn session() -> Result<Self> {
        if let Some(raw) = var("DBUS_SESSION_BUS_ADDRESS") && !raw.is_empty() {
            return Self::parse(&raw);
        }
        if let Some(dir) = var("XDG_RUNTIME_DIR") && !dir.is_empty() {
            let trimmed = dir.trim_end_matches('/');
            return Ok(Self {
                entries: vec![Transport::UnixPath(format!("{trimmed}/bus"))],
            });
        }
        let uid = sys::geteuid();
        Ok(Self {
            entries: vec![Transport::UnixPath(format!("/run/user/{uid}/bus"))],
        })
    }

    /// Resolves the system bus address (`$DBUS_SYSTEM_BUS_ADDRESS`, or the standard Linux/Unix
    /// system bus socket paths).
    pub fn system() -> Result<Self> {
        if let Some(raw) = var("DBUS_SYSTEM_BUS_ADDRESS") && !raw.is_empty() {
            return Self::parse(&raw);
        }
        Ok(Self {
            entries: vec![
                Transport::UnixPath("/run/dbus/system_bus_socket".into()),
                Transport::UnixPath("/var/run/dbus/system_bus_socket".into()),
            ],
        })
    }

    /// Parses a semicolon-separated D-Bus address string (with `%XX` percent-unescaping).
    pub fn parse(raw: &str) -> Result<Self> {
        let mut entries = Vec::new();
        for part in raw.split(';') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            let Some((transport, params)) = part.split_once(':') else {
                return Err(Error::Protocol(format!("malformed D-Bus address entry: {part:?}")));
            };
            if transport != "unix" {
                continue;
            }
            let mut path: Option<Vec<u8>> = None;
            let mut abstract_name: Option<Vec<u8>> = None;
            for kv in params.split(',') {
                if kv.is_empty() {
                    continue;
                }
                let Some((k, v)) = kv.split_once('=') else {
                    return Err(Error::Protocol(format!("malformed D-Bus address option: {kv:?}")));
                };
                match k {
                    "path" => path = Some(percent_unescape(v)?),
                    "abstract" => abstract_name = Some(percent_unescape(v)?),
                    _ => {}
                }
            }
            if let Some(bytes) = path {
                let s = String::from_utf8(bytes)
                    .map_err(|_| Error::Protocol("non-UTF-8 unix:path in D-Bus address".into()))?;
                entries.push(Transport::UnixPath(s));
            } else if let Some(bytes) = abstract_name {
                #[cfg(target_os = "linux")]
                {
                    entries.push(Transport::UnixAbstract(bytes));
                }
                #[cfg(not(target_os = "linux"))]
                {
                    let _ = bytes;
                }
            }
        }
        if entries.is_empty() {
            return Err(Error::Protocol(format!(
                "no supported unix: transport found in D-Bus address: {raw:?}"
            )));
        }
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[Transport] {
        &self.entries
    }

    /// Connects non-blockingly to the first reachable transport entry before `deadline`.
    pub fn connect(&self, deadline: Instant) -> Result<UnixStream> {
        self.connect_until(Some(deadline))
    }

    /// Connects non-blockingly to the first reachable transport entry before optional `deadline`
    /// (`None` waits without a timeout).
    pub fn connect_until(&self, deadline: Option<Instant>) -> Result<UnixStream> {
        let mut last_err = None;
        for entry in &self.entries {
            let res = match entry {
                Transport::UnixPath(path) => sys::connect_unix_path(path, deadline),
                #[cfg(target_os = "linux")]
                Transport::UnixAbstract(name) => sys::connect_unix_abstract(name, deadline),
            };
            match res {
                Ok(stream) => return Ok(stream),
                Err(Error::TimedOut) => return Err(Error::TimedOut),
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            Error::Io(std::io::Error::new(std::io::ErrorKind::NotConnected, "empty D-Bus address"))
        }))
    }
}

fn percent_unescape(input: &str) -> Result<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(Error::Protocol(format!("truncated percent escape in {input:?}")));
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(Error::Protocol(format!("invalid hex digit in D-Bus address: 0x{b:02x}"))),
    }
}