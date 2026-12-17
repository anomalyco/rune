//! Which errors on a layer surface's Wayland connection mean the display is gone, and the
//! words a dead connection is reported with.

use rune_core::linux_wayland::backend::WaylandError;
use rune_core::linux_wayland::DispatchError;

use super::connection;

fn wayland_error_kind(err: &WaylandError) -> connection::ErrorKind {
    match err {
        WaylandError::Protocol(_) => connection::ErrorKind::Protocol,
        WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock => connection::ErrorKind::WouldBlock,
        WaylandError::Io(_) => connection::ErrorKind::Io,
    }
}

pub(super) fn format_wayland_error(err: &WaylandError) -> Option<String> {
    if !connection::is_fatal(wayland_error_kind(err)) { return None; }
    Some(match err {
        WaylandError::Protocol(protocol) => protocol.to_string(),
        WaylandError::Io(io) => io.to_string(),
    })
}

pub(crate) fn classify_turn_error(
    dispatch: Option<DispatchError>,
    flush: Option<WaylandError>,
    last: Option<WaylandError>,
) -> (Option<connection::ErrorKind>, Option<String>) {
    if let Some(err) = last {
        let kind = wayland_error_kind(&err);
        if connection::is_fatal(kind) { return (Some(kind), format_wayland_error(&err)); }
    }
    if let Some(err) = dispatch {
        return match err {
            DispatchError::Backend(err) => (Some(wayland_error_kind(&err)), format_wayland_error(&err)),
            other => (Some(connection::ErrorKind::Protocol), Some(other.to_string())),
        };
    }
    if let Some(err) = flush {
        return (Some(wayland_error_kind(&err)), format_wayland_error(&err));
    }
    (None, None)
}
