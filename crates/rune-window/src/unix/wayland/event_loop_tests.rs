//! Unit tests for Wayland event-loop fatal flush error handling.

use std::io::{Error, ErrorKind};

use rune_wayland::{ProtocolError, WaylandError};

use crate::event_loop::EventLoopError;

use super::event_loop::check_wayland_flush;

#[test]
fn check_wayland_flush_ignores_would_block_and_surfaces_fatal_errors() {
    assert!(check_wayland_flush(Ok(())).is_ok());
    assert!(
        check_wayland_flush(Err(WaylandError::Io(Error::from(ErrorKind::WouldBlock)))).is_ok()
    );

    let pipe_err = check_wayland_flush(Err(WaylandError::Io(Error::from(ErrorKind::BrokenPipe))))
        .expect_err("broken pipe must fail the event loop");
    assert!(matches!(pipe_err, EventLoopError::Os(_)));

    let proto = ProtocolError {
        code: 7,
        object_id: 42,
        object_interface: "zwp_linux_buffer_params_v1".to_owned(),
        message: "importing the supplied dmabufs failed".to_owned(),
    };
    let proto_err = check_wayland_flush(Err(WaylandError::Protocol(proto)))
        .expect_err("protocol error must fail the event loop");
    let EventLoopError::Os(os_err) = proto_err else {
        panic!("expected EventLoopError::Os");
    };
    assert!(os_err.message().contains("importing the supplied dmabufs failed"));
}
