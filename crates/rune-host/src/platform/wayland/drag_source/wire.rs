//! Wayland wire driver for `wl_data_source` sharing `platform::wayland::drop`'s per-display
//! `wl_data_device` per `wl_seat`.

use std::os::fd::OwnedFd;
use std::sync::mpsc;

use rune_core::fx::FxHashMap;
use rune_wayland::globals::GlobalList;
use rune_wayland::protocol::wl_buffer::WlBuffer;
use rune_wayland::protocol::wl_compositor::WlCompositor;
use rune_wayland::protocol::wl_data_device::WlDataDevice;
use rune_wayland::protocol::wl_data_device_manager::{DndAction, WlDataDeviceManager};
use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
use rune_wayland::protocol::wl_shm::WlShm;
use rune_wayland::protocol::wl_shm_pool::WlShmPool;
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use rune_wayland::wp::viewporter::client::wp_viewport::WpViewport;
use rune_wayland::wp::viewporter::client::wp_viewporter::WpViewporter;

use super::icon::PreparedIcon;
use super::icon::shm::{DragIconSurface, build_icon_surface_with_viewport};
use super::machine::{self, DragId, Effect, Event, FdId};
use super::mime::OfferedMime;
use super::report_done;
use rune_core::color::Color;
use rune_transfer::drag_out::{DragOutcome, OnDragAction, report_action};
use crate::platform::wayland::drop::machine::SurfaceId;
use crate::platform::wayland::drop::watch::WakePool;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;

#[doc(hidden)] pub type Done = Box<dyn FnOnce(DragOutcome)>;

#[doc(hidden)] pub struct LiveSource {
    source: WlDataSource,
    icon: Option<DragIconSurface>,
    bounds: [f32; 4],
    press: (f32, f32),
    backing: Option<Color>,
    writers: Vec<ActiveWriter>,
}

/// Drag-source wire state embedded in the per-display `drop::wire::QueueState`.
#[doc(hidden)] pub struct DragSourceWire {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    state: machine::State,
    next_drag_id: DragId,
    next_fd_id: FdId,
    pending_fds: FxHashMap<FdId, OwnedFd>,
    pending_done: FxHashMap<DragId, Done>,
    pending_action: FxHashMap<DragId, OnDragAction>,
    sources: FxHashMap<DragId, LiveSource>,
    writer_done_tx: mpsc::Sender<(DragId, bool)>,
    writer_done_rx: mpsc::Receiver<(DragId, bool)>,
}

impl DragSourceWire {
    #[doc(hidden)] pub fn new() -> Self {
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        Self {
            compositor: None,
            shm: None,
            state: machine::State::Idle,
            next_drag_id: 1,
            next_fd_id: 1,
            pending_fds: FxHashMap::default(),
            pending_done: FxHashMap::default(),
            pending_action: FxHashMap::default(),
            sources: FxHashMap::default(),
            writer_done_tx,
            writer_done_rx,
        }
    }

    /// True while our own outgoing drag on `seat` forbids dropping onto this app's windows.
    #[inline]
    #[doc(hidden)] pub fn mutes_drop_in(&self, seat: u32) -> bool {
        self.state.active_seat_within_app() == Some((seat, false))
    }

    /// True while a drag source is active or awaiting `dnd_finished` on this display.
    #[inline]
    #[doc(hidden)] pub fn is_active(&self) -> bool {
        self.state.active_drag_id().is_some()
    }

    /// Starts a new Wayland `wl_data_source` drag session on `device`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn start_drag<D>(
        &mut self,
        manager: &WlDataDeviceManager,
        globals: Option<&GlobalList>,
        device: &WlDataDevice,
        origin_wl_surface: &WlSurface,
        origin_surface: SurfaceId,
        seat: u32,
        serial: u32,
        within_app: bool,
        offers: Vec<OfferedMime>,
        actions_mask: u32,
        mut icon: Option<PreparedIcon>,
        icon_meta: ([f32; 4], (f32, f32), Option<Color>),
        on_action: Option<OnDragAction>,
        done: Done,
        qh: &QueueHandle<D>,
        wakers: &WakePool,
        needs_flush: &mut bool,
    ) where
        D: Dispatch<WlDataSource, DragId>
            + Dispatch<WlCompositor, ()>
            + Dispatch<WlShm, ()>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ()>
            + Dispatch<WlSurface, ()>
            + Dispatch<WpViewporter, ()>
            + Dispatch<WpViewport, ()>
            + 'static,
    {
        let drag_id = self.next_drag_id;
        self.next_drag_id = self.next_drag_id.wrapping_add(1).max(1);
        self.pending_done.insert(drag_id, done);
        if let Some(cb) = on_action {
            self.pending_action.insert(drag_id, cb);
        }
        let version = manager.version();
        let with_icon = icon.is_some();
        let effects = machine::step(&mut self.state, Event::Start {
            drag_id,
            seat,
            origin_surface,
            serial,
            version,
            within_app,
            offers,
            actions_mask,
            with_icon,
        });
        for effect in effects {
            match effect {
                Effect::StartDrag {
                    drag_id,
                    serial,
                    mimes,
                    actions_mask,
                    with_icon,
                    ..
                } => {
                    let source = manager.create_data_source(qh, drag_id);
                    for mime in mimes {
                        source.offer(mime);
                    }
                    if let Some(mask) = actions_mask {
                        source.set_actions(DndAction::from_bits_truncate(mask));
                    }
                    let icon_surface = if with_icon && let Some(prep) = icon.take() {
                        self.build_icon(globals, qh, &prep)
                    } else {
                        None
                    };
                    device.start_drag(
                        Some(&source),
                        origin_wl_surface,
                        icon_surface.as_ref().map(|i| &i.surface),
                        serial,
                    );
                    self.sources.insert(drag_id, LiveSource {
                        source,
                        icon: icon_surface,
                        bounds: icon_meta.0,
                        press: icon_meta.1,
                        backing: icon_meta.2,
                        writers: Vec::new(),
                    });
                }
                other => self.apply_effect(other, wakers, needs_flush),
            }
        }
    }

    #[doc(hidden)] pub fn build_icon<D>(
        &mut self,
        globals: Option<&GlobalList>,
        qh: &QueueHandle<D>,
        icon: &PreparedIcon,
    ) -> Option<DragIconSurface>
    where
        D: Dispatch<WlCompositor, ()>
            + Dispatch<WlShm, ()>
            + Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ()>
            + Dispatch<WlSurface, ()>
            + Dispatch<WpViewporter, ()>
            + Dispatch<WpViewport, ()>
            + 'static,
    {
        let globals = globals?;
        if self.compositor.is_none() {
            self.compositor = globals.bind::<WlCompositor, _, _>(qh, 1..=6, ()).ok();
        }
        if self.shm.is_none() {
            self.shm = globals.bind::<WlShm, _, _>(qh, 1..=1, ()).ok();
        }
        let (Some(comp), Some(shm)) = (&self.compositor, &self.shm) else {
            return None;
        };
        let vp_mgr = icon
            .viewport_destination(comp.version())
            .and_then(|_| globals.bind::<WpViewporter, _, _>(qh, 1..=1, ()).ok());
        let surface = build_icon_surface_with_viewport(comp, shm, vp_mgr.as_ref(), qh, icon, ());
        if let Some(vp_mgr) = vp_mgr {
            vp_mgr.destroy();
        }
        surface
    }

    /// Replaces the drag-icon buffer of the active session owned by `origin_surface`, if any.
    /// Returns `false` when no active session belongs to `origin_surface` or the session started
    /// without an icon surface.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn update_icon<D>(
        &mut self,
        origin_surface: SurfaceId,
        globals: Option<&GlobalList>,
        qh: &QueueHandle<D>,
        image: &rune_transfer::drag_out::DragImage,
        scale: f32,
        has_viewporter: bool,
        needs_flush: &mut bool,
    ) -> bool
    where
        D: Dispatch<WlShmPool, ()>
            + Dispatch<WlBuffer, ()>
            + Dispatch<WpViewporter, ()>
            + Dispatch<WpViewport, ()>
            + 'static,
    {
        let machine::State::Active(ref session) = self.state else { return false };
        if session.origin_surface != origin_surface {
            return false;
        }
        let drag_id = session.drag_id;
        let Some(shm) = &self.shm else { return false };
        let Some(live) = self.sources.get_mut(&drag_id) else { return false };
        let Some(icon_surface) = live.icon.as_mut() else { return false };
        let composited = live.backing.and_then(|bg| image.over(bg));
        let pic = composited.as_ref().unwrap_or(image);
        let Some(prep) = super::icon::prepare_icon_with_viewport(
            pic,
            live.bounds,
            live.press,
            scale,
            has_viewporter,
        ) else {
            return false;
        };
        let vp_mgr = prep
            .viewport_destination(icon_surface.surface.version())
            .and_then(|_| globals?.bind::<WpViewporter, _, _>(qh, 1..=1, ()).ok());
        let ok = icon_surface.update(shm, vp_mgr.as_ref(), qh, &prep);
        if let Some(vp_mgr) = vp_mgr {
            vp_mgr.destroy();
        }
        if ok {
            *needs_flush = true;
        }
        ok
    }

    /// Handles one `wl_data_source` event dispatched on the shared Wayland event queue.
    #[doc(hidden)] pub fn on_source_event(
        &mut self,
        drag_id: DragId,
        event: wl_data_source::Event,
        wakers: &WakePool,
        needs_flush: &mut bool,
    ) {
        let ev = match event {
            wl_data_source::Event::Target { mime_type } => Event::Target { drag_id, mime: mime_type },
            wl_data_source::Event::Action { dnd_action } => {
                let mask = match dnd_action {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                Event::Action { drag_id, mask }
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                let fd_id = self.next_fd_id;
                self.next_fd_id = self.next_fd_id.wrapping_add(1).max(1);
                self.pending_fds.insert(fd_id, fd);
                Event::Send { drag_id, mime: mime_type, fd_id }
            }
            wl_data_source::Event::DndDropPerformed => Event::DropPerformed { drag_id },
            wl_data_source::Event::DndFinished => {
                self.pump_writers(wakers, needs_flush);
                Event::Finished { drag_id }
            }
            wl_data_source::Event::Cancelled => {
                self.pump_writers(wakers, needs_flush);
                Event::Cancelled { drag_id }
            }
            _ => return,
        };
        let effects = machine::step(&mut self.state, ev);
        for effect in effects {
            self.apply_effect(effect, wakers, needs_flush);
        }
    }

    /// Reaps finished background pipe-writer threads and updates writer slot accounting.
    #[doc(hidden)] pub fn pump_writers(&mut self, wakers: &WakePool, needs_flush: &mut bool) {
        for _ in 0..64 {
            let Ok((drag_id, failed)) = self.writer_done_rx.try_recv() else {
                break;
            };
            if let Some(live) = self.sources.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut live.writers);
            }
            let ev = if failed {
                Event::WriterFailed { drag_id }
            } else {
                Event::WriterFinished { drag_id }
            };
            let effects = machine::step(&mut self.state, ev);
            for effect in effects {
                self.apply_effect(effect, wakers, needs_flush);
            }
        }
    }

    #[doc(hidden)] pub fn on_window_closed(
        &mut self,
        surface: SurfaceId,
        wakers: &WakePool,
        needs_flush: &mut bool,
    ) {
        let effects = machine::step(&mut self.state, Event::WindowClosed { surface });
        for effect in effects {
            self.apply_effect(effect, wakers, needs_flush);
        }
    }

    /// Abandons any active drag source after the display connection fails without emitting wire
    /// `.destroy()` requests against a dead `libwayland-client` display.
    #[doc(hidden)] pub fn on_display_lost(&mut self) {
        self.abandon_dead_display();
    }

    /// Resets state to idle, stops writer threads, and forgets every Wayland proxy without touching
    /// `libwayland-client`, used when the foreign display connection has already failed or closed.
    #[doc(hidden)] pub fn abandon_dead_display(&mut self) {
        self.state = machine::State::Idle;
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            std::mem::forget(live.icon);
            std::mem::forget(live.source);
        }
        self.pending_action.clear();
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        std::mem::forget(self.shm.take());
        std::mem::forget(self.compositor.take());
    }

    #[doc(hidden)] pub fn on_shutdown(
        &mut self,
        conn: &Connection,
        wakers: &WakePool,
        needs_flush: &mut bool,
    ) {
        if crate::platform::wayland::foreign_connection_is_dead(conn) {
            self.abandon_dead_display();
            return;
        }
        let effects = machine::step(&mut self.state, Event::Shutdown);
        for effect in effects {
            self.apply_effect(effect, wakers, needs_flush);
        }
        // Drain any remaining sources or pending fds/callbacks defensively.
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            drop(live.icon);
            live.source.destroy();
        }
        self.pending_action.clear();
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        let backend = conn.backend();
        if let Some(shm) = self.shm.take() {
            backend.destroy_object(&shm.id()).ok();
        }
        if let Some(comp) = self.compositor.take() {
            backend.destroy_object(&comp.id()).ok();
        }
    }

    fn apply_effect(&mut self, effect: Effect, wakers: &WakePool, needs_flush: &mut bool) {
        match effect {
            Effect::StartDrag { .. } => {}
            Effect::WritePipe { drag_id, fd_id, payload } => {
                let Some(fd) = self.pending_fds.remove(&fd_id) else { return };
                let done_tx = self.writer_done_tx.clone();
                let wake_pool = wakers.clone();
                if let Some(writer) = payload.spawn_writer(
                    "rune-wayland-drag-write",
                    fd,
                    move |failed| {
                        done_tx.send((drag_id, failed)).ok();
                    },
                    move || wake_pool.wake(),
                ) {
                    if let Some(live) = self.sources.get_mut(&drag_id) {
                        live.writers.push(writer);
                    } else {
                        writer.cancel_and_join();
                    }
                } else {
                    self.writer_done_tx.send((drag_id, true)).ok();
                    wakers.wake();
                }
            }
            Effect::CloseFd { fd_id } => {
                let _ = self.pending_fds.remove(&fd_id);
            }
            Effect::CancelWriters { drag_id } => {
                if let Some(live) = self.sources.get_mut(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                }
            }
            Effect::DestroySource { drag_id } => {
                if let Some(mut live) = self.sources.remove(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                    drop(live.icon);
                    live.source.destroy();
                }
            }
            Effect::ActionChanged { drag_id, action } => {
                if let Some(cb) = self.pending_action.get(&drag_id) {
                    report_action(cb.as_ref(), action);
                }
            }
            Effect::Complete { drag_id, outcome } => {
                self.pending_action.remove(&drag_id);
                if let Some(done) = self.pending_done.remove(&drag_id) {
                    report_done(done, outcome);
                }
            }
            Effect::Flush => {
                *needs_flush = true;
            }
        }
    }
}
