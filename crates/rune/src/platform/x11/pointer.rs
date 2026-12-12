//! XI2 raw motion on a private connection. Idle overlays have no polling deadline.

#![allow(unsafe_code)]

use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use x11rb::{connection::Connection, protocol::{Event, xinput::{ConnectionExt as _, Device, EventMask, XIEventMask}, randr::ConnectionExt as _, xproto::ConnectionExt as _}, rust_connection::RustConnection};

pub(crate) struct MouseWatch {
    connection: Arc<RustConnection>,
    observer: Arc<crate::input::pointer_observer::Observer>,
    running: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    root: u32,
}
impl MouseWatch {
    pub fn new(wake: Option<crate::Waker>) -> Option<Self> {
        let (connection, screen) = x11rb::connect(None).ok()?;
        let root = connection.setup().roots.get(screen)?.root;
        connection.xinput_xi_query_version(2, 0).ok()?.reply().ok()?;
        connection.xinput_xi_select_events(root, &[EventMask { deviceid: Device::ALL_MASTER.into(), mask: vec![XIEventMask::RAW_MOTION] }]).ok()?.check().ok()?;
        connection.flush().ok()?;
        let connection = Arc::new(connection);
        let observer = Arc::new(crate::input::pointer_observer::Observer::new(wake));
        let running = Arc::new(AtomicBool::new(true));
        let (reader, sample, active) = (connection.clone(), observer.clone(), running.clone());
        let thread = std::thread::spawn(move || {
            while let Ok(event) = reader.wait_for_event() {
                if matches!(event, Event::XinputRawMotion(_))
                    && let Ok(cookie) = reader.query_pointer(root) && let Ok(p) = cookie.reply() && p.same_screen {
                    sample.observe((i32::from(p.root_x), i32::from(p.root_y)));
                }
            }
            active.store(false, Ordering::Release);
        });
        Some(Self { connection, observer, running, thread: Some(thread), root })
    }
    pub fn supported(&self) -> bool { self.running.load(Ordering::Acquire) }
    pub fn take(&self) -> Option<(i32, i32)> { self.observer.take() }
    pub fn geometry(&self, canvas: [i32; 4], follow: crate::input::pointer_observer::FollowMode) {
        if !self.observer.needs_geometry(canvas, follow) { return; }
        let displays = if follow.needs_displays() {
            self.connection.randr_get_monitors(self.root, true).ok().and_then(|r| r.reply().ok()).map(|r| {
                r.monitors.iter().map(|m| [i32::from(m.x), i32::from(m.y), i32::from(m.x) + i32::from(m.width), i32::from(m.y) + i32::from(m.height)]).collect()
            }).unwrap_or_default()
        } else { Vec::new() };
        self.observer.configure(canvas, displays, follow);
        if let Ok(cookie) = self.connection.query_pointer(self.root) && let Ok(p) = cookie.reply() && p.same_screen {
            self.observer.observe((i32::from(p.root_x), i32::from(p.root_y)));
        }
    }
}
fn shutdown_connection(connection: &RustConnection) {
    use std::os::fd::AsRawFd;
    unsafe extern "C" {
        fn shutdown(fd: std::ffi::c_int, how: std::ffi::c_int) -> std::ffi::c_int;
    }
    // This private connection stays owned here until the reader exits. Shutdown wakes
    // wait_for_event without touching winit's display or waiting for another input event.
    // SAFETY: `connection` owns a live open socket FD until `Drop` finishes (`SHUT_RDWR == 2`).
    unsafe {
        shutdown(connection.stream().as_raw_fd(), 2);
    }
}

impl Drop for MouseWatch {
    fn drop(&mut self) {
        shutdown_connection(&self.connection);
        if let Some(thread) = self.thread.take() { thread.join().ok(); }
    }
}

/// Private XInput2 (`XI2`) raw pointer observer for desktop-wide motion and mouse buttons.
pub(crate) struct DesktopMouseWatch {
    connection: Arc<RustConnection>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DesktopMouseWatch {
    pub(crate) fn new(
        on_sample: impl Fn(i32, i32, crate::desktop_pointer::DesktopPointerKind) + Send + 'static,
    ) -> Result<Self, String> {
        let (connection, screen) =
            x11rb::connect(None).map_err(|e| format!("X11 connect failed: {e}"))?;
        let root = connection
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| "X11 default screen missing".to_owned())?
            .root;
        connection
            .xinput_xi_query_version(2, 0)
            .map_err(|e| format!("XI2 query failed: {e}"))?
            .reply()
            .map_err(|e| format!("XI2 unavailable: {e}"))?;
        let mask = XIEventMask::RAW_MOTION
            | XIEventMask::RAW_BUTTON_PRESS
            | XIEventMask::RAW_BUTTON_RELEASE;
        connection
            .xinput_xi_select_events(
                root,
                &[EventMask { deviceid: Device::ALL_MASTER.into(), mask: vec![mask] }],
            )
            .map_err(|e| format!("XI2 select events failed: {e}"))?
            .check()
            .map_err(|e| format!("XI2 select events rejected: {e}"))?;
        connection.flush().map_err(|e| format!("X11 flush failed: {e}"))?;

        // Seed the cached root position once on connect. XI2 raw events (`XIRawEvent`) do not
        // include `root_x` / `root_y` in the XInput2 protocol; refreshing on `RAW_MOTION` and
        // reusing the cached root position on `RAW_BUTTON_PRESS` / `RAW_BUTTON_RELEASE` avoids a
        // post-click `QueryPointer` roundtrip race when the pointer moves immediately after a click.
        let initial_root = connection
            .query_pointer(root)
            .ok()
            .and_then(|c| c.reply().ok())
            .filter(|p| p.same_screen)
            .map(|p| (i32::from(p.root_x), i32::from(p.root_y)));

        let connection = Arc::new(connection);
        let reader = connection.clone();
        let thread = std::thread::Builder::new()
            .name("rune-x11-pointer".into())
            .spawn(move || {
                let mut last_root = initial_root;
                let query_root = |conn: &RustConnection| -> Option<(i32, i32)> {
                    conn.query_pointer(root)
                        .ok()
                        .and_then(|c| c.reply().ok())
                        .filter(|p| p.same_screen)
                        .map(|p| (i32::from(p.root_x), i32::from(p.root_y)))
                };
                while let Ok(event) = reader.wait_for_event() {
                    match event {
                        Event::XinputRawMotion(_) => {
                            if let Some((rx, ry)) = query_root(&reader) {
                                last_root = Some((rx, ry));
                                on_sample(rx, ry, crate::desktop_pointer::DesktopPointerKind::Move);
                            }
                        }
                        Event::XinputRawButtonPress(ev) => {
                            if let Some(btn) = crate::desktop_pointer::x11_button(ev.detail) {
                                let pos = last_root.or_else(|| {
                                    let p = query_root(&reader);
                                    last_root = p;
                                    p
                                });
                                if let Some((rx, ry)) = pos {
                                    on_sample(
                                        rx,
                                        ry,
                                        crate::desktop_pointer::DesktopPointerKind::Down(btn),
                                    );
                                }
                            }
                        }
                        Event::XinputRawButtonRelease(ev) => {
                            if let Some(btn) = crate::desktop_pointer::x11_button(ev.detail) {
                                let pos = last_root.or_else(|| {
                                    let p = query_root(&reader);
                                    last_root = p;
                                    p
                                });
                                if let Some((rx, ry)) = pos {
                                    on_sample(
                                        rx,
                                        ry,
                                        crate::desktop_pointer::DesktopPointerKind::Up(btn),
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
            })
            .map_err(|e| format!("failed to spawn X11 pointer thread: {e}"))?;
        Ok(Self { connection, thread: Some(thread) })
    }
}

impl Drop for DesktopMouseWatch {
    fn drop(&mut self) {
        shutdown_connection(&self.connection);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}
