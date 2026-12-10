//! Unix-socket-pair mock Wayland compositor and spy `PopupSurfaceOps` for Phase 1b wire tests.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use raw_window_handle::{RawDisplayHandle, WaylandDisplayHandle};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::xdg_surface::{self, XdgSurface};
use wayland_protocols::xdg::shell::client::xdg_wm_base::{self, XdgWmBase};

use super::super::positioner::PopupBufferLayout;
use super::super::surface::{PopupSurfaceFactory, PopupSurfaceOps};
use super::super::wire::{register_display_thread, shutdown};
use crate::platform::wayland::wire_test_support::{
    push_str, push_u32, send_done, send_msg, u32_at,
};
use crate::popup::{PopupFallbackReason, PresentOutcome};
use crate::runtime::RuntimeCore;
use crate::{Color, Env, Runtime, el};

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

fn i32_at(buf: &[u8], off: usize) -> i32 {
    i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}
fn push_i32(buf: &mut Vec<u8>, v: i32) {
    buf.extend_from_slice(&v.to_ne_bytes());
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

pub(super) fn spawn_compositor(
    mut server: UnixStream,
    with_viewporter: bool,
    with_fractional: bool,
) -> MockCompositor {
    let (op_tx, op_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<ServerCmd>();
    let timeline = Arc::new(Mutex::new(Vec::<TimelineEvent>::new()));
    let tl_thread = Arc::clone(&timeline);
    let violations = Arc::new(Mutex::new(Vec::<String>::new()));
    let viol_thread = Arc::clone(&violations);
    server
        .set_read_timeout(Some(Duration::from_millis(20)))
        .ok();

    let thread = std::thread::spawn(move || -> bool {
        let mut emit = |op: WireOp| {
            tl_thread
                .lock()
                .unwrap()
                .push(TimelineEvent::Wire(op.clone()));
            op_tx.send(op).ok();
        };
        let mut registries = HashSet::<u32>::new();
        let mut compositors = HashSet::<u32>::new();
        let mut wm_bases = HashSet::<u32>::new();
        let mut seats = HashSet::<u32>::new();
        let mut viewporters = HashSet::<u32>::new();
        let mut frac_managers = HashSet::<u32>::new();
        let mut live_surfaces = HashSet::<u32>::new();
        let mut live_regions = HashSet::<u32>::new();
        let mut positioners = HashSet::<u32>::new();
        let mut xdg_to_wl = HashMap::<u32, u32>::new();
        let mut popup_to_xdg = HashMap::<u32, u32>::new();
        let mut popup_parent_xdg = HashMap::<u32, u32>::new();
        let mut viewport_to_wl = HashMap::<u32, u32>::new();
        let mut frac_to_wl = HashMap::<u32, u32>::new();
        let mut grab_stack = Vec::<u32>::new();
        let mut header = [0u8; 8];

        loop {
            let mut cmd_closed = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(cmd) => match cmd {
                        ServerCmd::ConfigurePopup {
                            popup,
                            xdg_surface,
                            x,
                            y,
                            w,
                            h,
                            serial,
                        } => {
                            let mut p = Vec::new();
                            push_i32(&mut p, x);
                            push_i32(&mut p, y);
                            push_i32(&mut p, w);
                            push_i32(&mut p, h);
                            send_msg(&mut server, popup, 0, &p).ok();
                            let mut s = Vec::new();
                            push_u32(&mut s, serial);
                            send_msg(&mut server, xdg_surface, 0, &s).ok();
                        }
                        ServerCmd::PopupDone { popup } => {
                            send_msg(&mut server, popup, 1, &[]).ok();
                        }
                        ServerCmd::FrameDone { callback } => {
                            send_done(&mut server, callback, 0).ok();
                        }
                        ServerCmd::PreferredFractionalScale { frac, scale_120 } => {
                            let mut p = Vec::new();
                            push_u32(&mut p, scale_120);
                            send_msg(&mut server, frac, 0, &p).ok();
                        }
                        ServerCmd::PreferredBufferScale { surface, factor } => {
                            let mut p = Vec::new();
                            push_i32(&mut p, factor);
                            send_msg(&mut server, surface, 2, &p).ok();
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        cmd_closed = true;
                        break;
                    }
                }
            }
            match server.read_exact(&mut header) {
                Ok(()) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if cmd_closed {
                        return false;
                    }
                    continue;
                }
                Err(_) => return true,
            }
            let sender = u32_at(&header, 0);
            let w1 = u32_at(&header, 4);
            let (size, opcode) = ((w1 >> 16) as usize, (w1 & 0xffff) as u16);
            if size < 8 {
                return false;
            }
            let mut payload = vec![0u8; size - 8];
            if server.read_exact(&mut payload).is_err() {
                return true;
            }

            if sender == 1 && opcode == 1 && payload.len() >= 4 {
                let reg = u32_at(&payload, 0);
                registries.insert(reg);
                let mut globals = vec![
                    (1u32, "wl_compositor", 6u32),
                    (2, "xdg_wm_base", 5),
                    (3, "wl_seat", 5),
                ];
                if with_viewporter {
                    globals.push((4, "wp_viewporter", 1));
                }
                if with_fractional {
                    globals.push((5, "wp_fractional_scale_manager_v1", 1));
                }
                for (name, iface, ver) in globals {
                    let mut p = Vec::new();
                    push_u32(&mut p, name);
                    push_str(&mut p, iface);
                    push_u32(&mut p, ver);
                    send_msg(&mut server, reg, 0, &p).ok();
                }
            } else if sender == 1 && opcode == 0 && payload.len() >= 4 {
                send_done(&mut server, u32_at(&payload, 0), 0).ok();
            } else if registries.contains(&sender) && opcode == 0 && payload.len() >= 8 {
                let name = u32_at(&payload, 0);
                let off = 8 + ((u32_at(&payload, 4) as usize + 3) & !3) + 4;
                if payload.len() >= off + 4 {
                    let id = u32_at(&payload, off);
                    match name {
                        1 => {
                            compositors.insert(id);
                        }
                        2 => {
                            wm_bases.insert(id);
                        }
                        3 => {
                            seats.insert(id);
                            let mut p = Vec::new();
                            push_u32(&mut p, 3);
                            send_msg(&mut server, id, 0, &p).ok();
                        }
                        4 => {
                            viewporters.insert(id);
                        }
                        5 => {
                            frac_managers.insert(id);
                        }
                        _ => {}
                    }
                }
            } else if compositors.contains(&sender) {
                match opcode {
                    0 if payload.len() >= 4 => {
                        live_surfaces.insert(u32_at(&payload, 0));
                    }
                    1 if payload.len() >= 4 => {
                        let region = u32_at(&payload, 0);
                        live_regions.insert(region);
                        emit(WireOp::CreateRegion(region));
                    }
                    _ => {}
                }
            } else if live_regions.contains(&sender) {
                match opcode {
                    0 => {
                        live_regions.remove(&sender);
                        emit(WireOp::DestroyRegion(sender));
                    }
                    1 if payload.len() >= 16 => {
                        emit(WireOp::RegionAdd(sender));
                    }
                    _ => {}
                }
            } else if viewporters.contains(&sender) {
                match opcode {
                    0 => {
                        if !viewport_to_wl.is_empty() {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push("viewporter destroyed before wp_viewport".into());
                        }
                        viewporters.remove(&sender);
                        emit(WireOp::DestroyViewporter(sender));
                    }
                    1 if payload.len() >= 8 => {
                        let (vp, surf) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        viewport_to_wl.insert(vp, surf);
                        emit(WireOp::GetViewport {
                            viewport: vp,
                            surface: surf,
                        });
                    }
                    _ => {}
                }
            } else if frac_managers.contains(&sender) {
                match opcode {
                    0 => {
                        if !frac_to_wl.is_empty() {
                            viol_thread.lock().unwrap().push(
                                "fractional_manager destroyed before wp_fractional_scale_v1".into(),
                            );
                        }
                        frac_managers.remove(&sender);
                        emit(WireOp::DestroyFractionalManager(sender));
                    }
                    1 if payload.len() >= 8 => {
                        let (frac, surf) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        frac_to_wl.insert(frac, surf);
                        emit(WireOp::GetFractionalScale {
                            frac,
                            surface: surf,
                        });
                    }
                    _ => {}
                }
            } else if viewport_to_wl.contains_key(&sender) {
                match opcode {
                    0 => {
                        viewport_to_wl.remove(&sender);
                        emit(WireOp::DestroyViewport(sender));
                    }
                    2 if payload.len() >= 8 => {
                        emit(WireOp::SetDestination {
                            viewport: sender,
                            w: i32_at(&payload, 0),
                            h: i32_at(&payload, 4),
                        });
                    }
                    _ => {}
                }
            } else if frac_to_wl.contains_key(&sender) && opcode == 0 {
                frac_to_wl.remove(&sender);
                emit(WireOp::DestroyFractionalScale(sender));
            } else if wm_bases.contains(&sender) {
                match opcode {
                    0 => {
                        emit(WireOp::DestroyWmBase(sender));
                    }
                    1 if payload.len() >= 4 => {
                        positioners.insert(u32_at(&payload, 0));
                    }
                    2 if payload.len() >= 8 => {
                        xdg_to_wl.insert(u32_at(&payload, 0), u32_at(&payload, 4));
                    }
                    _ => {}
                }
            } else if positioners.contains(&sender) && opcode == 8 && payload.len() >= 8 {
                emit(WireOp::PositionerParentSize(
                    i32_at(&payload, 0),
                    i32_at(&payload, 4),
                ));
            } else if xdg_to_wl.contains_key(&sender) {
                match opcode {
                    0 => {
                        if popup_to_xdg.values().any(|&x| x == sender) {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push(format!("xdg_surface {sender} destroyed before xdg_popup"));
                        }
                        xdg_to_wl.remove(&sender);
                        emit(WireOp::DestroyXdgSurface(sender));
                    }
                    2 if payload.len() >= 12 => {
                        let (popup, parent) = (u32_at(&payload, 0), u32_at(&payload, 4));
                        popup_to_xdg.insert(popup, sender);
                        popup_parent_xdg.insert(popup, parent);
                        emit(WireOp::GetPopup {
                            xdg_surface: sender,
                            popup,
                            parent,
                        });
                    }
                    3 if payload.len() >= 16 => {
                        emit(WireOp::WindowGeometry {
                            xdg_surface: sender,
                            w: i32_at(&payload, 8),
                            h: i32_at(&payload, 12),
                        });
                    }
                    4 if payload.len() >= 4 => {
                        emit(WireOp::AckConfigure {
                            xdg_surface: sender,
                            serial: u32_at(&payload, 0),
                        });
                    }
                    _ => {}
                }
            } else if popup_to_xdg.contains_key(&sender) {
                match opcode {
                    0 => {
                        let own_xdg = popup_to_xdg[&sender];
                        if popup_parent_xdg
                            .iter()
                            .any(|(&c, &px)| c != sender && px == own_xdg)
                        {
                            viol_thread.lock().unwrap().push(format!(
                                "parent popup {sender} destroyed while child still alive"
                            ));
                        }
                        if grab_stack.contains(&sender) && grab_stack.last() != Some(&sender) {
                            viol_thread
                                .lock()
                                .unwrap()
                                .push(format!("not_the_topmost_popup on destroy({sender})"));
                        }
                        grab_stack.retain(|&p| p != sender);
                        popup_to_xdg.remove(&sender);
                        popup_parent_xdg.remove(&sender);
                        emit(WireOp::DestroyPopup(sender));
                    }
                    1 if payload.len() >= 8 => {
                        grab_stack.push(sender);
                        emit(WireOp::Grab { popup: sender });
                    }
                    _ => {}
                }
            } else if live_surfaces.contains(&sender) {
                match opcode {
                    0 => {
                        if xdg_to_wl.values().any(|&s| s == sender)
                            || viewport_to_wl.values().any(|&s| s == sender)
                            || frac_to_wl.values().any(|&s| s == sender)
                        {
                            viol_thread.lock().unwrap().push(format!(
                                "wl_surface {sender} destroyed before child role/viewport"
                            ));
                        }
                        live_surfaces.remove(&sender);
                        emit(WireOp::DestroyWlSurface(sender));
                    }
                    3 if payload.len() >= 4 => {
                        emit(WireOp::SurfaceFrame {
                            surface: sender,
                            callback: u32_at(&payload, 0),
                        });
                    }
                    5 if payload.len() >= 4 => {
                        let region = u32_at(&payload, 0);
                        if region != 0 && !live_regions.contains(&region) {
                            viol_thread.lock().unwrap().push(format!(
                                "set_input_region on surface {sender} with unknown/destroyed wl_region {region}"
                            ));
                        }
                        emit(WireOp::SetInputRegion {
                            surface: sender,
                            region,
                        });
                    }
                    6 => {
                        emit(WireOp::SurfaceCommit(sender));
                    }
                    8 if payload.len() >= 4 => {
                        emit(WireOp::SetBufferScale {
                            surface: sender,
                            scale: i32_at(&payload, 0),
                        });
                    }
                    _ => {}
                }
            }
        }
    });
    MockCompositor {
        op_rx,
        cmd_tx: Some(cmd_tx),
        timeline,
        violations,
        thread: Some(thread),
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
