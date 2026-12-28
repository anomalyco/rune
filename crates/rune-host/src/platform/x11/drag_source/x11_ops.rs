//! Low-level X11 server queries and grabs for the XDND v5 drag-source wire driver:
//! atom interning, server timestamp acquisition, Escape keycode discovery, winit pointer ungrab,
//! and window-tree `XdndAware` / `XdndProxy` target lookup.

#![allow(unsafe_code)]

mod grab;

use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::platform::x11::WindowExtX11;
use rune_x11::{
    self as x11, ConnectionError, Event as XEvent, ReplyError, XcbConn,
    xproto::{
        AtomEnum, ClientMessageEvent, EventMask, KeyButMask, MapState, MotionNotifyEvent, PropMode,
        Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
    },
};

use super::icon::window::DragIconWindow;
use super::machine::TargetInfo;
use super::protocol::{XdndAtoms, parse_xds_destination, parse_xdnd_aware_version};
use crate::Mods;
use crate::platform::wayland::pipe::timeout_ms;

#[doc(hidden)] pub use grab::setup_session;

const XK_ESCAPE: u32 = 0xFF1B;
const MAX_TREE_DEPTH: usize = 64;

#[doc(hidden)] pub fn intern_xdnd_atoms(conn: &XcbConn) -> Option<XdndAtoms> {
    let c_aware = conn.intern_atom(false, b"XdndAware").ok()?;
    let c_sel = conn.intern_atom(false, b"XdndSelection").ok()?;
    let c_enter = conn.intern_atom(false, b"XdndEnter").ok()?;
    let c_pos = conn.intern_atom(false, b"XdndPosition").ok()?;
    let c_status = conn.intern_atom(false, b"XdndStatus").ok()?;
    let c_types = conn.intern_atom(false, b"XdndTypeList").ok()?;
    let c_alist = conn.intern_atom(false, b"XdndActionList").ok()?;
    let c_adesc = conn.intern_atom(false, b"XdndActionDescription").ok()?;
    let c_drop = conn.intern_atom(false, b"XdndDrop").ok()?;
    let c_leave = conn.intern_atom(false, b"XdndLeave").ok()?;
    let c_fin = conn.intern_atom(false, b"XdndFinished").ok()?;
    let c_proxy = conn.intern_atom(false, b"XdndProxy").ok()?;
    let c_copy = conn.intern_atom(false, b"XdndActionCopy").ok()?;
    let c_move = conn.intern_atom(false, b"XdndActionMove").ok()?;
    let c_link = conn.intern_atom(false, b"XdndActionLink").ok()?;
    let c_ask = conn.intern_atom(false, b"XdndActionAsk").ok()?;
    let c_priv = conn.intern_atom(false, b"XdndActionPrivate").ok()?;
    let c_targets = conn.intern_atom(false, b"TARGETS").ok()?;
    let c_ts = conn.intern_atom(false, b"TIMESTAMP").ok()?;
    let c_incr = conn.intern_atom(false, b"INCR").ok()?;

    Some(XdndAtoms {
        aware: c_aware.reply().ok()?.atom,
        selection: c_sel.reply().ok()?.atom,
        enter: c_enter.reply().ok()?.atom,
        position: c_pos.reply().ok()?.atom,
        status: c_status.reply().ok()?.atom,
        type_list: c_types.reply().ok()?.atom,
        action_list: c_alist.reply().ok()?.atom,
        action_description: c_adesc.reply().ok()?.atom,
        drop: c_drop.reply().ok()?.atom,
        leave: c_leave.reply().ok()?.atom,
        finished: c_fin.reply().ok()?.atom,
        proxy: c_proxy.reply().ok()?.atom,
        action_copy: c_copy.reply().ok()?.atom,
        action_move: c_move.reply().ok()?.atom,
        action_link: c_link.reply().ok()?.atom,
        action_ask: c_ask.reply().ok()?.atom,
        action_private: c_priv.reply().ok()?.atom,
        targets: c_targets.reply().ok()?.atom,
        timestamp: c_ts.reply().ok()?.atom,
        incr: c_incr.reply().ok()?.atom,
    })
}

/// `poll(2)` `revents` bits that mean the X11 socket is no longer usable.
#[doc(hidden)] pub const DEAD_POLL_REVENTS: libc::c_short =
    libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;

/// Returns `true` when `err` indicates a closed or broken X11 transport socket.
#[inline]
#[doc(hidden)] pub fn is_conn_dead(err: &ConnectionError) -> bool {
    matches!(err, ConnectionError::ConnectionClosed | ConnectionError::IoError(_))
}

#[inline]
#[doc(hidden)] pub fn check_conn<T>(res: Result<T, ConnectionError>) -> bool {
    match res {
        Ok(_) => true,
        Err(ref err) => !is_conn_dead(err),
    }
}

#[doc(hidden)] pub fn send_client_msg(
    conn: &XcbConn,
    window: u32,
    dest: u32,
    type_: u32,
    data: [u32; 5],
) -> bool {
    let ev = ClientMessageEvent::new(32, window, type_, data);
    check_conn(conn.send_event(false, dest, EventMask::NO_EVENT, ev))
}

#[doc(hidden)] pub fn send_selection_notify(
    conn: &XcbConn,
    requestor: u32,
    selection: u32,
    target: u32,
    property: u32,
    time: u32,
) -> bool {
    let notify = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time,
        requestor,
        selection,
        target,
        property,
    };
    check_conn(conn.send_event(false, requestor, EventMask::NO_EVENT, notify))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum StepControl {
    Continue,
    Done,
    Disconnected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DrainOutcome {
    Empty,
    FlushedMotion,
    Done,
    Disconnected,
}

#[doc(hidden)] pub trait DragDriver {
    fn is_finished(&self) -> bool;
    fn is_dragging(&self) -> bool;
    fn poll_event(&mut self) -> Result<Option<XEvent>, Disconnected>;
    fn is_immediate_cancel(&self, ev: &XEvent) -> bool;
    fn on_motion(&mut self, motion: MotionNotifyEvent) -> StepControl;
    fn on_event(&mut self, ev: XEvent) -> StepControl;
    fn check_cancel_and_timeout(&mut self) -> StepControl;
    fn flush_if_needed(&mut self) -> bool;
    fn wait(&mut self) -> PollWait;
    fn on_stop(&mut self);
    fn on_display_lost(&mut self);
}

fn is_relevant_event(ev: &XEvent) -> bool {
    match ev {
        XEvent::ButtonRelease(b) => b.detail == 1,
        XEvent::KeyPress(_) | XEvent::KeyRelease(_) | XEvent::SelectionRequest(_) | XEvent::SelectionClear(_) => true,
        XEvent::ClientMessage(cm) => cm.format == 32,
        XEvent::PropertyNotify(pn) => pn.state == Property::DELETE,
        XEvent::DestroyNotify(_) => true,
        _ => false,
    }
}

/// Drains queued X11 events, coalescing consecutive `MotionNotify` events to the latest sample
/// before calling `on_motion` so 1,000 Hz bursts never issue one target lookup per event.
#[doc(hidden)] pub fn drain_pending_events(driver: &mut impl DragDriver) -> DrainOutcome {
    let mut pending_motion: Option<MotionNotifyEvent> = None;
    loop {
        match driver.poll_event() {
            Ok(Some(XEvent::MotionNotify(m))) => {
                if driver.is_dragging() {
                    pending_motion = Some(m);
                }
            }
            Ok(Some(ev)) if !is_relevant_event(&ev) => {}
            Ok(Some(ev)) => {
                let motion = if driver.is_immediate_cancel(&ev) {
                    pending_motion = None;
                    None
                } else if let XEvent::ButtonRelease(b) = &ev {
                    // Supersede buffered motion with the release's exact `(root_x, root_y, time, state)`.
                    pending_motion = None;
                    driver.is_dragging().then_some(*b)
                } else {
                    pending_motion.take()
                };
                if let Some(m) = motion {
                    match driver.on_motion(m) {
                        StepControl::Continue => {}
                        StepControl::Done => return DrainOutcome::Done,
                        StepControl::Disconnected => return DrainOutcome::Disconnected,
                    }
                }
                match driver.on_event(ev) {
                    StepControl::Continue => {}
                    StepControl::Done => return DrainOutcome::Done,
                    StepControl::Disconnected => return DrainOutcome::Disconnected,
                }
            }
            Ok(None) => {
                let Some(m) = pending_motion.take().filter(|_| driver.is_dragging()) else {
                    return DrainOutcome::Empty;
                };
                return match driver.on_motion(m) {
                    StepControl::Continue => DrainOutcome::FlushedMotion,
                    StepControl::Done => DrainOutcome::Done,
                    StepControl::Disconnected => DrainOutcome::Disconnected,
                };
            }
            Err(Disconnected) => return DrainOutcome::Disconnected,
        }
    }
}

/// Runs the drag drain/wait loop until completion, cancellation, or display disconnect.
/// Re-drains after flushing a trailing coalesced motion because the synchronous target-lookup
/// round-trip may pull newer events into `libxcb`'s internal queue before `poll(2)`.
#[doc(hidden)] pub fn run_drag_loop(driver: &mut impl DragDriver) {
    while !driver.is_finished() {
        let flushed_motion = match drain_pending_events(driver) {
            DrainOutcome::Empty => false,
            DrainOutcome::FlushedMotion => true,
            DrainOutcome::Done => break,
            DrainOutcome::Disconnected => {
                driver.on_display_lost();
                break;
            }
        };
        match driver.check_cancel_and_timeout() {
            StepControl::Continue => {}
            StepControl::Done => break,
            StepControl::Disconnected => {
                driver.on_display_lost();
                break;
            }
        }
        if !driver.flush_if_needed() {
            driver.on_display_lost();
            break;
        }
        if flushed_motion || driver.is_finished() {
            continue;
        }
        match driver.wait() {
            PollWait::Readable | PollWait::Timeout | PollWait::Interrupted => {}
            PollWait::Stop => {
                driver.on_stop();
                break;
            }
            PollWait::Dead => {
                driver.on_display_lost();
                break;
            }
        }
    }
}

/// Normalized outcome of polling the X11 connection fd (and an optional stop fd).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PollWait {
    Readable,
    Stop,
    Dead,
    Timeout,
    Interrupted,
}

/// Classifies one `poll(2)` result for the X11 connection and optional stop fd (`0` when unused).
#[inline]
#[doc(hidden)] pub fn classify_poll(
    ret: libc::c_int,
    interrupted: bool,
    conn_revents: libc::c_short,
    stop_revents: libc::c_short,
) -> PollWait {
    if ret < 0 {
        return if interrupted { PollWait::Interrupted } else { PollWait::Dead };
    }
    if ret == 0 {
        return PollWait::Timeout;
    }
    if conn_revents & DEAD_POLL_REVENTS != 0 {
        return PollWait::Dead;
    }
    if stop_revents != 0 {
        return PollWait::Stop;
    }
    if conn_revents & libc::POLLIN != 0 {
        return PollWait::Readable;
    }
    PollWait::Dead
}

#[doc(hidden)] pub fn acquire_timestamp_with(
    deadline: Instant,
    window: u32,
    prop: u32,
    mut now: impl FnMut() -> Instant,
    mut poll_event: impl FnMut() -> Result<Option<XEvent>, Disconnected>,
    mut wait: impl FnMut(i32) -> PollWait,
) -> u32 {
    loop {
        loop {
            match poll_event() {
                Ok(Some(XEvent::PropertyNotify(pn))) if pn.window == window && pn.atom == prop => {
                    return pn.time;
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(Disconnected) => return x11::CURRENT_TIME,
            }
        }
        let rem = deadline.saturating_duration_since(now());
        if rem.is_zero() {
            return x11::CURRENT_TIME;
        }
        match wait(timeout_ms(rem)) {
            PollWait::Readable | PollWait::Interrupted => {}
            PollWait::Timeout | PollWait::Stop | PollWait::Dead => return x11::CURRENT_TIME,
        }
    }
}

#[doc(hidden)] pub fn acquire_timestamp(conn: &XcbConn, window: u32, prop: u32) -> u32 {
    if conn.change_property8(PropMode::REPLACE, window, prop, AtomEnum::STRING, &[]).is_err() {
        return x11::CURRENT_TIME;
    }
    if conn.flush().is_err() {
        return x11::CURRENT_TIME;
    }
    let fd = conn.as_raw_fd();
    if fd < 0 {
        return x11::CURRENT_TIME;
    }
    let deadline = crate::time::now() + Duration::from_millis(100);
    acquire_timestamp_with(
        deadline,
        window,
        prop,
        crate::time::now,
        || conn.poll_for_event().map_err(|_| Disconnected),
        |ms| {
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: `fd` is the live X11 connection socket owned by `conn`.
            let ret = unsafe { libc::poll(&mut pfd, 1, ms) };
            let interrupted = ret < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
            classify_poll(ret, interrupted, pfd.revents, 0)
        },
    )
}

#[doc(hidden)] pub fn find_escape_keycode(conn: &XcbConn) -> Option<u8> {
    let min = conn.setup().min_keycode;
    let max = conn.setup().max_keycode;
    if max < min {
        return None;
    }
    let count = max - min + 1;
    let reply = conn.get_keyboard_mapping(min, count).ok()?.reply().ok()?;
    let per = usize::from(reply.keysyms_per_keycode);
    if per == 0 {
        return None;
    }
    for (idx, chunk) in reply.keysyms.chunks_exact(per).enumerate() {
        if chunk.contains(&XK_ESCAPE) {
            return u8::try_from(usize::from(min) + idx).ok();
        }
    }
    None
}

#[doc(hidden)] pub fn mods_from_mask(mask: KeyButMask) -> Mods {
    Mods {
        shift: mask.contains(KeyButMask::SHIFT),
        ctrl: mask.contains(KeyButMask::CONTROL),
        alt: mask.contains(KeyButMask::MOD1),
        logo: mask.contains(KeyButMask::MOD4),
        ..Mods::default()
    }
}

/// Releases `rune-window`'s implicit ButtonPress pointer grab synchronously on the primary
/// X11 connection so our drag connection can call `GrabPointer` without `AlreadyGrabbed`.
#[doc(hidden)] pub fn ungrab_winit_pointer(window: &winit::window::Window) {
    window.x11_ungrab_pointer();
}

/// Error marker returned when an X11 query fails because the display connection closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Disconnected;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowGeom {
    #[doc(hidden)] pub x: i16,
    #[doc(hidden)] pub y: i16,
    #[doc(hidden)] pub width: u16,
    #[doc(hidden)] pub height: u16,
    #[doc(hidden)] pub border_width: u16,
}

impl WindowGeom {
    #[inline]
    fn contains(self, px: i16, py: i16) -> bool {
        let x0 = i32::from(self.x);
        let y0 = i32::from(self.y);
        let border = 2 * i32::from(self.border_width);
        let x1 = x0 + i32::from(self.width) + border;
        let y1 = y0 + i32::from(self.height) + border;
        let px = i32::from(px);
        let py = i32::from(py);
        px >= x0 && px < x1 && py >= y0 && py < y1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WindowAttrs {
    #[doc(hidden)] pub viewable: bool,
    #[doc(hidden)] pub input_output: bool,
}

impl WindowAttrs {
    #[inline]
    const fn is_drop_candidate(self) -> bool {
        self.viewable && self.input_output
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TranslatedPoint {
    #[doc(hidden)] pub same_screen: bool,
    #[doc(hidden)] pub child: u32,
    #[doc(hidden)] pub dst_x: i16,
    #[doc(hidden)] pub dst_y: i16,
}

#[doc(hidden)] pub trait TargetLookupOps {
    fn translate_coordinates(
        &mut self,
        src: u32,
        dst: u32,
        src_x: i16,
        src_y: i16,
    ) -> Result<Option<TranslatedPoint>, Disconnected>;
    fn query_tree_children(&mut self, window: u32) -> Result<Option<Vec<u32>>, Disconnected>;
    fn window_attrs(&mut self, window: u32) -> Result<Option<WindowAttrs>, Disconnected>;
    fn window_attrs_and_geom(
        &mut self,
        window: u32,
    ) -> Result<Option<(WindowAttrs, WindowGeom)>, Disconnected>;
    fn query_xdnd_aware(&mut self, window: u32) -> Result<Option<TargetInfo>, Disconnected>;
}

#[inline]
fn map_send<T>(res: Result<T, ConnectionError>) -> Result<Option<T>, Disconnected> {
    match res {
        Ok(val) => Ok(Some(val)),
        Err(err) if is_conn_dead(&err) => Err(Disconnected),
        Err(_) => Ok(None),
    }
}

#[inline]
fn map_reply<T>(res: Result<T, ReplyError>) -> Result<Option<T>, Disconnected> {
    match res {
        Ok(val) => Ok(Some(val)),
        Err(ReplyError::X11Error(_)) => Ok(None),
        Err(ReplyError::ConnectionError(err)) if is_conn_dead(&err) => Err(Disconnected),
        Err(ReplyError::ConnectionError(_)) => Ok(None),
    }
}

struct XcbTargetOps<'a> {
    conn: &'a XcbConn,
    atoms: &'a XdndAtoms,
}

impl TargetLookupOps for XcbTargetOps<'_> {
    fn translate_coordinates(
        &mut self,
        src: u32,
        dst: u32,
        src_x: i16,
        src_y: i16,
    ) -> Result<Option<TranslatedPoint>, Disconnected> {
        let Some(c) = map_send(self.conn.translate_coordinates(src, dst, src_x, src_y))? else {
            return Ok(None);
        };
        Ok(map_reply(c.reply())?.map(|r| TranslatedPoint {
            same_screen: r.same_screen,
            child: r.child,
            dst_x: r.dst_x,
            dst_y: r.dst_y,
        }))
    }

    fn query_tree_children(&mut self, window: u32) -> Result<Option<Vec<u32>>, Disconnected> {
        let Some(c) = map_send(self.conn.query_tree(window))? else { return Ok(None) };
        Ok(map_reply(c.reply())?.map(|r| r.children))
    }

    fn window_attrs(&mut self, window: u32) -> Result<Option<WindowAttrs>, Disconnected> {
        let Some(c) = map_send(self.conn.get_window_attributes(window))? else { return Ok(None) };
        Ok(map_reply(c.reply())?.map(|a| WindowAttrs {
            viewable: a.map_state == MapState::VIEWABLE,
            input_output: a.class == WindowClass::INPUT_OUTPUT,
        }))
    }

    fn window_attrs_and_geom(
        &mut self,
        window: u32,
    ) -> Result<Option<(WindowAttrs, WindowGeom)>, Disconnected> {
        let Some(attr_c) = map_send(self.conn.get_window_attributes(window))? else {
            return Ok(None);
        };
        let Some(geom_c) = map_send(self.conn.get_geometry(window))? else { return Ok(None) };
        let Some(attr) = map_reply(attr_c.reply())? else { return Ok(None) };
        let Some(geom) = map_reply(geom_c.reply())? else { return Ok(None) };
        Ok(Some((
            WindowAttrs {
                viewable: attr.map_state == MapState::VIEWABLE,
                input_output: attr.class == WindowClass::INPUT_OUTPUT,
            },
            WindowGeom {
                x: geom.x,
                y: geom.y,
                width: geom.width,
                height: geom.height,
                border_width: geom.border_width,
            },
        )))
    }

    fn query_xdnd_aware(&mut self, window: u32) -> Result<Option<TargetInfo>, Disconnected> {
        query_xdnd_aware(self.conn, window, self.atoms)
    }
}

/// Walks the X11 window tree from `root` at `(root_x, root_y)` to find the topmost XDND-aware
/// `InputOutput` target window (skipping `source_window`, `icon_window`, unmapped windows, and
/// `InputOnly` barriers), validating `XdndProxy` if set.
#[doc(hidden)] pub fn find_xdnd_target(
    conn: &XcbConn,
    root: u32,
    root_x: i16,
    root_y: i16,
    source_window: u32,
    icon_window: u32,
    atoms: &XdndAtoms,
) -> Result<Option<TargetInfo>, Disconnected> {
    let mut ops = XcbTargetOps { conn, atoms };
    find_xdnd_target_with(&mut ops, root, root_x, root_y, source_window, icon_window)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChildLookup {
    Hit(u32),
    Empty,
    OffScreen,
}

#[doc(hidden)] pub fn find_xdnd_target_with(
    ops: &mut impl TargetLookupOps,
    root: u32,
    root_x: i16,
    root_y: i16,
    source_window: u32,
    icon_window: u32,
) -> Result<Option<TargetInfo>, Disconnected> {
    let mut cur = match topmost_input_output_child(
        ops,
        root,
        root,
        root_x,
        root_y,
        source_window,
        icon_window,
    )? {
        ChildLookup::Hit(win) => win,
        ChildLookup::Empty => return ops.query_xdnd_aware(root),
        ChildLookup::OffScreen => return Ok(None),
    };
    for _ in 0..MAX_TREE_DEPTH {
        if let Some(info) = ops.query_xdnd_aware(cur)? {
            return Ok(Some(info));
        }
        match topmost_input_output_child(
            ops,
            root,
            cur,
            root_x,
            root_y,
            source_window,
            icon_window,
        )? {
            ChildLookup::Hit(next) if next != cur => cur = next,
            _ => break,
        }
    }
    Ok(None)
}

fn topmost_input_output_child(
    ops: &mut impl TargetLookupOps,
    root: u32,
    parent: u32,
    root_x: i16,
    root_y: i16,
    skip_a: u32,
    skip_b: u32,
) -> Result<ChildLookup, Disconnected> {
    let Some(tr) = ops.translate_coordinates(root, parent, root_x, root_y)? else {
        return Ok(ChildLookup::Empty);
    };
    if !tr.same_screen {
        return Ok(ChildLookup::OffScreen);
    }
    let child = tr.child;
    if child == 0 {
        return Ok(ChildLookup::Empty);
    }
    let skipped = child == skip_a || child == skip_b;
    if !skipped && ops.window_attrs(child)?.is_some_and(WindowAttrs::is_drop_candidate) {
        return Ok(ChildLookup::Hit(child));
    }
    // `child` is our source/icon window, an `InputOnly`/non-viewable barrier, or vanished
    // mid-query; walk `parent`'s children top-to-bottom in `parent`-relative coordinates.
    let Some(children) = ops.query_tree_children(parent)? else {
        return Ok(ChildLookup::Empty);
    };
    for &win in children.iter().rev() {
        if win == 0 || win == child || win == skip_a || win == skip_b {
            continue;
        }
        let Some((attrs, geom)) = ops.window_attrs_and_geom(win)? else {
            continue;
        };
        if attrs.is_drop_candidate() && geom.contains(tr.dst_x, tr.dst_y) {
            return Ok(ChildLookup::Hit(win));
        }
    }
    Ok(ChildLookup::Empty)
}

fn read_window_prop32_first(
    conn: &XcbConn,
    window: u32,
    prop: u32,
    ty: AtomEnum,
) -> Result<Option<u32>, Disconnected> {
    let Some(c) = map_send(conn.get_property(false, window, prop, ty, 0, 1))? else {
        return Ok(None);
    };
    let Some(r) = map_reply(c.reply())? else { return Ok(None) };
    Ok(r.value32().and_then(|mut it| it.next()))
}

fn query_xdnd_aware(
    conn: &XcbConn,
    window: u32,
    atoms: &XdndAtoms,
) -> Result<Option<TargetInfo>, Disconnected> {
    // Pipeline XdndProxy and XdndAware reads into one round-trip; check XdndProxy first per
    // XDND v4/v5 (proxy must point back to itself and hold XdndAware).
    let Some(c_proxy) =
        map_send(conn.get_property(false, window, atoms.proxy, AtomEnum::WINDOW, 0, 1))?
    else {
        return Ok(None);
    };
    let Some(c_aware) =
        map_send(conn.get_property(false, window, atoms.aware, AtomEnum::ATOM, 0, 1))?
    else {
        return Ok(None);
    };
    if let Some(r) = map_reply(c_proxy.reply())?
        && r.format == 32
        && let Some(proxy) = r.value32().and_then(|mut it| it.next())
        && proxy != 0
        && proxy != window
        && read_window_prop32_first(conn, proxy, atoms.proxy, AtomEnum::WINDOW)? == Some(proxy)
        && let Some(raw_ver) =
            read_window_prop32_first(conn, proxy, atoms.aware, AtomEnum::ATOM)?
        && let Some(version) = parse_xdnd_aware_version(&[raw_ver])
    {
        return Ok(Some(TargetInfo { window, proxy, version }));
    }
    let Some(r_aware) = map_reply(c_aware.reply())? else { return Ok(None) };
    if r_aware.format != 32 {
        return Ok(None);
    }
    let Some(raw_ver) = r_aware.value32().and_then(|mut it| it.next()) else {
        return Ok(None);
    };
    Ok(parse_xdnd_aware_version(&[raw_ver]).map(|version| TargetInfo {
        window,
        proxy: window,
        version,
    }))
}

#[doc(hidden)] pub struct XdsState {
    #[doc(hidden)] pub xds_atom: u32,
    #[doc(hidden)] pub text_plain_atom: u32,
    #[doc(hidden)] pub promise: rune_transfer::drag_out::PromisedFile,
}

#[doc(hidden)] pub struct SessionSetup {
    #[doc(hidden)] pub conn: XcbConn,
    #[doc(hidden)] pub root: u32,
    #[doc(hidden)] pub source_window: u32,
    #[doc(hidden)] pub atoms: XdndAtoms,
    #[doc(hidden)] pub offers: Vec<(u32, Arc<[u8]>)>,
    #[doc(hidden)] pub lazy_offers: Vec<(u32, crate::platform::wayland::drag_source::mime::LazyPayload)>,
    #[doc(hidden)] pub stream_offers: Vec<(u32, rune_transfer::drag_out::LazyDragData)>,
    #[doc(hidden)] pub xds: Option<XdsState>,
    #[doc(hidden)] pub timestamp: u32,
    #[doc(hidden)] pub max_direct_bytes: usize,
    #[doc(hidden)] pub escape_keycode: Option<u8>,
    #[doc(hidden)] pub icon_window: Option<DragIconWindow>,
    #[doc(hidden)] pub initial_pointer: (i16, i16, Mods),
}

#[doc(hidden)] pub fn cleanup_setup(setup: SessionSetup) {
    setup.conn.ungrab_pointer(x11::CURRENT_TIME).ok();
    setup.conn.ungrab_keyboard(x11::CURRENT_TIME).ok();
    setup.conn.unmap_window(setup.source_window).ok();
    if let Some(icon) = setup.icon_window {
        icon.destroy(&setup.conn);
    }
    setup.conn.destroy_window(setup.source_window).ok();
    setup.conn.flush().ok();
}

/// Handles an XDS (`XdndDirectSave0`) `SelectionRequest` off the UI thread.
///
/// Returns `true` if `sr` targeted XDS and a reply (`"S"` success, `"E"` error, or `"F"` fallback)
/// was sent, `false` otherwise.
#[doc(hidden)] pub fn handle_xds_selection(
    setup: &SessionSetup,
    sr: &SelectionRequestEvent,
) -> bool {
    let Some(xds) = &setup.xds else { return false };
    if sr.selection != setup.atoms.selection || sr.target != xds.xds_atom {
        return false;
    }
    let dest_prop = if sr.property == x11::NONE { sr.target } else { sr.property };
    let status: u8 = setup
        .conn
        .get_property(false, setup.source_window, xds.xds_atom, AtomEnum::ANY, 0, 1024)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|reply| parse_xds_destination(&reply.value))
        .map_or(b'F', |dest| match xds.promise.fulfill_to(&dest) {
            Ok(()) => b'S',
            Err(_) => b'E',
        });
    let write_ok = setup
        .conn
        .change_property8(PropMode::REPLACE, sr.requestor, dest_prop, xds.text_plain_atom, &[status])
        .is_ok();
    let prop = if write_ok { dest_prop } else { x11::NONE };
    send_selection_notify(&setup.conn, sr.requestor, sr.selection, sr.target, prop, sr.time);
    setup.conn.flush().ok();
    true
}

/// If `target_atom` corresponds to a lazy promised-file offer, resolves its bytes now and returns
/// `Some(resolved)`; returns `None` for eager offers.
#[doc(hidden)] pub fn resolve_lazy_offer(
    setup: &SessionSetup,
    target_atom: u32,
) -> Option<Option<Arc<[u8]>>> {
    let (_, producer) = setup.lazy_offers.iter().find(|(a, _)| *a == target_atom)?;
    Some(producer.resolve())
}
