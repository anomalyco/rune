//! Shared connection slot for X11 queries and one-shot client messages (`pointer_position`,
//! `output_crtc` and `activation::activate`). Kept free of `x11rb` except for the shared
//! connection wrapper and error classification so its reuse and reconnect tests run on every host.

use std::sync::Mutex;

/// The outcome of running one query on a cached X11 connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryOutcome<T> {
    /// The server answered with a value; keep the connection.
    Answer(T),
    /// The connection is still healthy, but the query had no answer (pointer on another screen,
    /// output with no CRTC, X11 protocol error, or unsupported extension); keep the connection.
    NoAnswer,
    /// The connection itself failed; drop it and reconnect.
    Disconnected,
}

/// One lazily-opened connection shared across X11 queries.
pub(crate) struct QueryCache<C> {
    connection: Mutex<Option<C>>,
}

impl<C> QueryCache<C> {
    pub(crate) const fn new() -> Self {
        Self { connection: Mutex::new(None) }
    }

    pub(crate) fn query<T>(
        &self,
        mut connect: impl FnMut() -> Option<C>,
        mut run: impl FnMut(&C) -> QueryOutcome<T>,
    ) -> Option<T> {
        let mut slot = self.connection.lock().unwrap_or_else(|poisoned| {
            let mut guard = poisoned.into_inner();
            *guard = None;
            guard
        });
        let reused = slot.is_some();
        if !reused {
            *slot = connect();
        }
        let conn = slot.as_ref()?;
        match run(conn) {
            QueryOutcome::Answer(value) => Some(value),
            QueryOutcome::NoAnswer => None,
            QueryOutcome::Disconnected => {
                *slot = None;
                if !reused {
                    return None;
                }
                *slot = connect();
                let conn = slot.as_ref()?;
                match run(conn) {
                    QueryOutcome::Answer(value) => Some(value),
                    QueryOutcome::NoAnswer => None,
                    QueryOutcome::Disconnected => {
                        *slot = None;
                        None
                    }
                }
            }
        }
    }
}

/// Maps an `x11rb` query result into `QueryOutcome`: X11 protocol errors and missing extensions
/// leave the connection healthy, while transport errors mean the connection must be dropped.
#[cfg(x11)]
pub(crate) fn classify_reply<T>(result: Result<Option<T>, x11rb::errors::ReplyError>) -> QueryOutcome<T> {
    use x11rb::errors::{ConnectionError, ReplyError};
    match result {
        Ok(Some(value)) => QueryOutcome::Answer(value),
        Ok(None)
        | Err(ReplyError::X11Error(_))
        | Err(ReplyError::ConnectionError(ConnectionError::UnsupportedExtension)) => QueryOutcome::NoAnswer,
        Err(ReplyError::ConnectionError(_)) => QueryOutcome::Disconnected,
    }
}

/// Maps an `x11rb` result that may also allocate an XID into `QueryOutcome`: X11 protocol
/// errors and missing extensions leave the connection healthy, while transport errors or an
/// exhausted XID range mean the connection must be dropped.
#[cfg(x11)]
pub(crate) fn classify_reply_or_id<T>(result: Result<Option<T>, x11rb::errors::ReplyOrIdError>) -> QueryOutcome<T> {
    use x11rb::errors::{ConnectionError, ReplyOrIdError};
    match result {
        Ok(Some(value)) => QueryOutcome::Answer(value),
        Ok(None)
        | Err(ReplyOrIdError::X11Error(_))
        | Err(ReplyOrIdError::ConnectionError(ConnectionError::UnsupportedExtension)) => QueryOutcome::NoAnswer,
        Err(ReplyOrIdError::ConnectionError(_) | ReplyOrIdError::IdsExhausted) => QueryOutcome::Disconnected,
    }
}

#[cfg(x11)]
pub(super) struct X11Connection {
    pub(super) connection: x11rb::rust_connection::RustConnection,
    pub(super) screen: usize,
    pub(super) root: u32,
    /// Cached EWMH/GTK atoms interned once per X11 connection for `wm_state` queries.
    /// Dropped automatically when the connection resets after a transport error.
    pub(super) wm_state_atoms: std::sync::OnceLock<super::wm_state::WmStateAtoms>,
    /// Cached KDE/Canonical AppMenu atoms interned once per X11 connection.
    /// Dropped automatically when the connection resets after a transport error.
    #[cfg_attr(not(any(test, all(target_os = "linux", feature = "dbus"))), allow(dead_code))]
    pub(super) appmenu_atoms: std::sync::OnceLock<super::appmenu::AppMenuAtoms>,
}

#[cfg(x11)]
impl X11Connection {
    fn connect() -> Option<Self> {
        use x11rb::connection::Connection as _;
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        Some(Self {
            connection,
            screen,
            root,
            wm_state_atoms: std::sync::OnceLock::new(),
            appmenu_atoms: std::sync::OnceLock::new(),
        })
    }

    pub(super) fn screen_info(&self, screen: Option<usize>) -> Option<&x11rb::protocol::xproto::Screen> {
        use x11rb::connection::Connection as _;
        let roots = &self.connection.setup().roots;
        screen.and_then(|s| roots.get(s)).or_else(|| roots.get(self.screen))
    }
}

#[cfg(x11)]
static SHARED: QueryCache<X11Connection> = QueryCache::new();

/// Runs one X11 request on the process's shared lazily-opened X11 connection, dropping and
/// reconnecting once on a transport error.
#[cfg(x11)]
pub(super) fn with_connection<T>(run: impl FnMut(&X11Connection) -> QueryOutcome<T>) -> Option<T> {
    SHARED.query(X11Connection::connect, run)
}

/// Parses `Xft.dpi: <value>` from an X11 `RESOURCE_MANAGER` database string.
/// When multiple valid entries appear, the last one wins (matching Xrm precedence).
/// Returns `None` when absent, unparsable, non-positive, or non-finite.
pub(crate) fn parse_xft_dpi(resources: &str) -> Option<f64> {
    resources.lines().rev().find_map(|line| {
        let rest = line.trim_start().strip_prefix("Xft.dpi:")?;
        let dpi = rest.trim().parse::<f64>().ok()?;
        (dpi.is_finite() && dpi > 0.0).then_some(dpi)
    })
}

/// Parses `Xft/DPI` (integer setting, scaled by 1024) from a raw freedesktop `_XSETTINGS_SETTINGS`
/// property blob (spec v0.5, little- or big-endian). Returns `None` on missing key, non-positive
/// value (such as GTK's `-1` unset sentinel), or malformed input.
pub(crate) fn parse_xsettings_dpi(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 12 {
        return None;
    }
    let little = match bytes[0] {
        b'l' => true,
        b'B' => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    };
    let read_i32 = |off: usize| -> Option<i32> {
        let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little { i32::from_le_bytes(s) } else { i32::from_be_bytes(s) })
    };
    let pad4 = |n: usize| -> Option<usize> {
        let rem = n & 3;
        if rem == 0 { Some(n) } else { n.checked_add(4 - rem) }
    };

    let n_settings = read_u32(8)? as usize;
    let mut off = 12usize;
    let max_records = (bytes.len() - off) / 12;
    let count = n_settings.min(max_records);

    for _ in 0..count {
        let kind = *bytes.get(off)?;
        let name_len = usize::from(read_u16(off.checked_add(2)?)?);
        let name_start = off.checked_add(4)?;
        let name_end = name_start.checked_add(name_len)?;
        let name = bytes.get(name_start..name_end)?;
        let serial_off = name_start.checked_add(pad4(name_len)?)?;
        let val_off = serial_off.checked_add(4)?;
        match kind {
            // XSettingsTypeInteger: 4-byte signed integer.
            0 => {
                let raw = read_i32(val_off)?;
                if name == b"Xft/DPI" {
                    return (raw > 0).then(|| f64::from(raw) / 1024.0);
                }
                off = val_off.checked_add(4)?;
                if off > bytes.len() {
                    return None;
                }
            }
            // XSettingsTypeString: u32 len + bytes padded to 4.
            1 => {
                let val_len = read_u32(val_off)? as usize;
                let str_start = val_off.checked_add(4)?;
                let str_end = str_start.checked_add(val_len)?;
                if str_end > bytes.len() {
                    return None;
                }
                off = str_start.checked_add(pad4(val_len)?)?;
                if off > bytes.len() {
                    return None;
                }
            }
            // XSettingsTypeColor: four u16 channels (8 bytes).
            2 => {
                off = val_off.checked_add(8)?;
                if off > bytes.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

/// Queries an Xft setting from XSETTINGS (`_XSETTINGS_SETTINGS`) first, falling back to the root
/// window's `RESOURCE_MANAGER` database.
#[cfg(x11)]
fn query_xft_setting<T>(
    screen: Option<usize>,
    from_xsettings: impl Fn(&[u8]) -> Option<T>,
    from_resources: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
    with_connection(|q| {
        let Some(info) = q.screen_info(screen) else { return QueryOutcome::NoAnswer };
        let screen_idx = screen.unwrap_or(q.screen);
        let root = info.root;
        let query = || -> Result<Option<T>, x11rb::errors::ReplyError> {
            let sel_name = format!("_XSETTINGS_S{screen_idx}");
            let sel_atom = q.connection.intern_atom(true, sel_name.as_bytes())?.reply()?.atom;
            let prop_atom = q.connection.intern_atom(true, b"_XSETTINGS_SETTINGS")?.reply()?.atom;
            if sel_atom != x11rb::NONE && prop_atom != x11rb::NONE {
                let owner = q.connection.get_selection_owner(sel_atom)?.reply()?.owner;
                if owner != x11rb::NONE {
                    let reply = q.connection.get_property(false, owner, prop_atom, AtomEnum::ANY, 0, 1 << 16)?.reply()?;
                    if let Some(value) = from_xsettings(&reply.value) {
                        return Ok(Some(value));
                    }
                }
            }
            let reply = q.connection.get_property(false, root, AtomEnum::RESOURCE_MANAGER, AtomEnum::STRING, 0, 1 << 16)?.reply()?;
            Ok(from_resources(&String::from_utf8_lossy(&reply.value)))
        };
        classify_reply(query())
    })
}

/// Reads the desktop's horizontal LCD subpixel order from X11 XSETTINGS (`Xft/RGBA`), falling
/// back to the root window's `RESOURCE_MANAGER` database (`Xft.rgba`).
#[cfg(x11)]
pub(crate) fn subpixel_order(screen: Option<usize>) -> Option<crate::text::SubpixelOrder> {
    query_xft_setting(
        screen,
        crate::text::subpixel::parse_xsettings_rgba,
        crate::text::subpixel::parse_xft_rgba,
    )
}

/// Reads the active X11 DPI from XSETTINGS (`Xft/DPI`), falling back to the root window's
/// `RESOURCE_MANAGER` database (`Xft.dpi`), matching `winit`'s `XConnection::get_xft_dpi`.
#[cfg(x11)]
#[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
pub(crate) fn xft_dpi(screen: Option<usize>) -> Option<f64> {
    query_xft_setting(screen, parse_xsettings_dpi, parse_xft_dpi)
}

#[cfg(test)]
#[path = "query_tests.rs"]
mod tests;
