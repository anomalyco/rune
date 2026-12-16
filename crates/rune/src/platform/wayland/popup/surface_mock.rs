//! Unix-socket-pair mock Wayland compositor and spy `PopupSurfaceOps` for Phase 1b wire tests.

use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
use rune_core::linux_wayland::globals::{GlobalList, GlobalListContents, registry_queue_init};
use rune_core::linux_wayland::protocol::wl_compositor::WlCompositor;
use rune_core::linux_wayland::protocol::wl_registry::{self, WlRegistry};
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;
use rune_core::linux_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_core::linux_wayland::xdg::shell::client::xdg_surface::{self, XdgSurface};
use rune_core::linux_wayland::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::super::positioner::PopupBufferLayout;
use super::super::surface::{PopupSurfaceFactory, PopupSurfaceOps};
use super::super::wire::{register_display_thread, shutdown};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::runtime::RuntimeCore;
use crate::{Color, Env, Runtime, el};

#[path = "surface_mock/compositor.rs"]
mod compositor;
pub(super) use compositor::spawn_compositor;

#[derive(Default)]
struct HostState;
impl Dispatch<WlRegistry, GlobalListContents> for HostState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlCompositor, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: <WlCompositor as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<WlSurface, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: <WlSurface as Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<XdgWmBase, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &XdgWmBase,
        _: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<XdgSurface, ()> for HostState {
    fn event(
        _: &mut Self,
        _: &XdgSurface,
        _: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WireOp {
    PositionerParentSize(i32, i32),
    GetPopup {
        xdg_surface: u32,
        popup: u32,
        parent: u32,
    },
    Grab {
        popup: u32,
    },
    AckConfigure {
        xdg_surface: u32,
        serial: u32,
    },
    WindowGeometry {
        xdg_surface: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    },
    SetBufferScale {
        surface: u32,
        scale: i32,
    },
    GetViewport {
        viewport: u32,
        surface: u32,
    },
    SetDestination {
        viewport: u32,
        w: i32,
        h: i32,
    },
    DestroyViewport(u32),
    DestroyViewporter(u32),
    GetFractionalScale {
        frac: u32,
        surface: u32,
    },
    DestroyFractionalScale(u32),
    DestroyFractionalManager(u32),
    CreateRegion(u32),
    RegionAdd(u32),
    DestroyRegion(u32),
    SetInputRegion {
        surface: u32,
        region: u32,
    },
    SurfaceFrame {
        surface: u32,
        callback: u32,
    },
    SurfaceCommit(u32),
    DestroyPopup(u32),
    DestroyXdgSurface(u32),
    DestroyWlSurface(u32),
    DestroyWmBase(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TimelineEvent {
    SurfaceCreated {
        surface_id: u32,
    },
    SurfacePresented {
        surface_id: u32,
        layout: PopupBufferLayout,
        instances: usize,
    },
    SurfaceTeardown {
        surface_id: u32,
        display_dead: bool,
    },
    Wire(WireOp),
}

pub(super) enum ServerCmd {
    ConfigurePopup {
        popup: u32,
        xdg_surface: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        serial: u32,
    },
    PopupDone {
        popup: u32,
    },
    FrameDone {
        callback: u32,
    },
    PreferredFractionalScale {
        frac: u32,
        scale_120: u32,
    },
    PreferredBufferScale {
        surface: u32,
        factor: i32,
    },
}

struct SpySurface {
    surface_id: u32,
    pub(super) timeline: Arc<Mutex<Vec<TimelineEvent>>>,
    fail_present: Option<PopupFallbackReason>,
}

impl PopupSurfaceOps for SpySurface {
    fn max_texture_dim(&self) -> u32 {
        8192
    }

    fn configure_and_present(
        &mut self,
        layout: PopupBufferLayout,
        rt: &mut RuntimeCore,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        if let Some(err) = self.fail_present {
            return Err(err);
        }
        before_present();
        self.timeline
            .lock()
            .unwrap()
            .push(TimelineEvent::SurfacePresented {
                surface_id: self.surface_id,
                layout,
                instances: rt.instances.len(),
            });
        Ok(PresentOutcome::Presented)
    }

    fn teardown(self: Box<Self>, display_dead: bool) {
        self.timeline
            .lock()
            .unwrap()
            .push(TimelineEvent::SurfaceTeardown {
                surface_id: self.surface_id,
                display_dead,
            });
    }
}

pub(super) fn spy_factory(
    timeline: Arc<Mutex<Vec<TimelineEvent>>>,
    fail_present: Option<PopupFallbackReason>,
) -> PopupSurfaceFactory {
    Box::new(move |_display_ptr, _wl_surface, surface_id| {
        timeline
            .lock()
            .unwrap()
            .push(TimelineEvent::SurfaceCreated { surface_id });
        Ok(Box::new(SpySurface {
            surface_id,
            timeline,
            fail_present,
        }))
    })
}

pub(super) fn sample_rt() -> Runtime<()> {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| el().w_full().h_full().fill(Color::WHITE),
        (180.0, 120.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    rt
}

fn display_handle(host: &Connection) -> RawDisplayHandle {
    RawDisplayHandle::Wayland(WaylandDisplayHandle::new(
        NonNull::new(host.display().id().as_ptr().cast()).expect("wl_display ptr"),
    ))
}

/// Owns the client-side Wayland `Connection`, `EventQueue`, `GlobalList`, and parent proxies
/// so `shutdown()` always runs before `Connection` drops and every connection clone drops
/// before `MockCompositor` joins (including while unwinding from a panic).
pub(super) struct TestHost {
    _parent_xdg: XdgSurface,
    _parent_wl: WlSurface,
    _wm_base: XdgWmBase,
    _compositor: WlCompositor,
    _qh: QueueHandle<HostState>,
    _globals: GlobalList,
    _queue: EventQueue<HostState>,
    pub(super) conn: Connection,
    pub(super) display_ptr: usize,
    pub(super) parent_ptr: NonNull<std::ffi::c_void>,
}

impl TestHost {
    pub(super) fn new(client: UnixStream) -> Self {
        let conn = Connection::from_socket(client).expect("socket");
        let display_ptr = conn.display().id().as_ptr() as usize;
        register_display_thread(display_ptr);
        let (globals, queue) = registry_queue_init::<HostState>(&conn).expect("globals");
        let qh = queue.handle();
        let compositor = globals
            .bind::<WlCompositor, _, _>(&qh, 1..=6, ())
            .expect("compositor");
        let wm_base = globals
            .bind::<XdgWmBase, _, _>(&qh, 1..=5, ())
            .expect("wm_base");
        let parent_wl = compositor.create_surface(&qh, ());
        let parent_xdg = wm_base.get_xdg_surface(&parent_wl, &qh, ());
        let parent_ptr = NonNull::new(parent_xdg.id().as_ptr().cast()).expect("parent xdg ptr");
        conn.flush().ok();
        Self {
            _parent_xdg: parent_xdg,
            _parent_wl: parent_wl,
            _wm_base: wm_base,
            _compositor: compositor,
            _qh: qh,
            _globals: globals,
            _queue: queue,
            conn,
            display_ptr,
            parent_ptr,
        }
    }

    pub(super) fn display_handle(&self) -> RawDisplayHandle {
        display_handle(&self.conn)
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        shutdown();
    }
}

pub(super) struct MockCompositor {
    pub(super) op_rx: mpsc::Receiver<WireOp>,
    cmd_tx: Option<mpsc::Sender<ServerCmd>>,
    pub(super) timeline: Arc<Mutex<Vec<TimelineEvent>>>,
    pub(super) violations: Arc<Mutex<Vec<String>>>,
    thread: Option<std::thread::JoinHandle<bool>>,
}

impl MockCompositor {
    pub(super) fn send(&self, cmd: ServerCmd) {
        if let Some(tx) = self.cmd_tx.as_ref() {
            tx.send(cmd).ok();
        }
    }

    pub(super) fn finish(mut self) {
        drop(self.cmd_tx.take());
        if let Some(thread) = self.thread.take() {
            let saw_eof = thread.join().expect("mock compositor thread panicked");
            assert!(
                saw_eof,
                "mock compositor exited via channel close while client socket was still open"
            );
        }
    }
}

impl Drop for MockCompositor {
    fn drop(&mut self) {
        drop(self.cmd_tx.take());
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

pub(super) fn wait_for(rx: &mpsc::Receiver<WireOp>, pred: impl Fn(&WireOp) -> bool) -> Vec<WireOp> {
    let mut out = Vec::new();
    loop {
        let op = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected wire op");
        let done = pred(&op);
        out.push(op);
        if done {
            return out;
        }
    }
}
