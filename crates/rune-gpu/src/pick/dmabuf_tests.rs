use std::ffi::OsStr;

use super::can_probe;

#[test]
fn dmabuf_probe_skips_when_wayland_socket_is_set() {
    let display = Some(OsStr::new("wayland-1"));
    let empty = Some(OsStr::new(""));
    let socket = Some(OsStr::new("3"));

    assert!(can_probe(display, None));
    assert!(can_probe(display, empty));
    assert!(!can_probe(display, socket));
    assert!(!can_probe(None, None));
    assert!(!can_probe(empty, None));
    assert!(!can_probe(None, socket));
}
