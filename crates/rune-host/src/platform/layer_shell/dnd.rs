//! Wayland `wl_data_device` file drops and `wl_data_source` drag-out for layer-shell overlays.
//!
//! All interactive `LayerSurface`s on a `wl_display` share the display's single
//! `platform::wayland::drop::wire` controller (one `wl_data_device` per `wl_seat` across regular
//! windows, clipboard ownership, and overlays) for incoming file/text drops, while keeping
//! `platform::wayland::drag_source::machine` per surface for outgoing drags. Compositors such as
//! Hyprland and KWin deliver drag-and-drop events only to a client's first `wl_data_device` per
//! seat, while wlroots compositors broadcast to every bound device; sharing one controller delivers
//! drops to every window and overlay exactly once, keeps the device alive when an earlier surface
//! closes, defers v3+ `wl_data_offer.finish` until the target consumes its queued drop (destroying
//! without finishing if the target closes or disables pointer input first), and releases the device
//! once the last window, interactive overlay, and clipboard hold drop. Pipe writes run on bounded,
//! cancellable worker threads so the event loop never blocks, and `wl_shm` is bound lazily only
//! when an outgoing drag renders an icon surface.

mod incoming;
mod outgoing;

use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use rune_core::fx::FxHashMap;
use rune_transfer::drag_out::DragOutcome;
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_data_device::WlDataDevice;
use rune_wayland::protocol::wl_data_source::WlDataSource;

use super::super::layer_shell_machine::dnd::{
    self as dnd_machine, DataDeviceSync, DragSerial, DragSerialEvent,
};
use super::LayerSurface;
use crate::platform::wayland::drag_source::icon::shm::DragIconSurface;
use crate::platform::wayland::drag_source::machine::{
    self as src_machine, DragId, Event as SrcEvent, FdId,
};
use crate::platform::wayland::drag_source::report_done;
use crate::platform::wayland::drop::types::DropInterest;
use crate::platform::wayland::drop::wire::overlay::{self as overlay_drop, OverlayRegistration};
use crate::platform::wayland::pipe_write::unix::ActiveWriter;
use crate::runtime::Waker;

const LAYER_SEAT_ID: u32 = 0;

#[doc(hidden)]
pub type Done = Box<dyn FnOnce(DragOutcome)>;

/// User data tag distinguishing a drag icon's `wl_surface` from the overlay's own surface so
/// `wl_surface.enter` / `leave` / `preferred_buffer_scale` on the icon never mutate overlay state.
#[doc(hidden)]
pub struct DragIconSurfaceTag;

#[doc(hidden)]
pub struct LiveSource {
    source: WlDataSource,
    icon: Option<DragIconSurface>,
    writers: Vec<ActiveWriter>,
}

/// Per-`LayerSurface` Wayland drag-and-drop state embedded in `layer_shell::State`.
#[doc(hidden)]
pub struct DndState {
    reg: Option<OverlayRegistration>,
    interest: DropInterest,
    drag_serial: DragSerial,
    source_state: src_machine::State,
    next_drag_id: DragId,
    next_fd_id: FdId,
    pending_fds: FxHashMap<FdId, OwnedFd>,
    pending_done: FxHashMap<DragId, Done>,
    sources: FxHashMap<DragId, LiveSource>,
    writer_done_tx: mpsc::Sender<DragId>,
    writer_done_rx: mpsc::Receiver<DragId>,
    reply_pending: Arc<AtomicBool>,
    wake: Option<Waker>,
    needs_flush: bool,
    tearing_down: bool,
}

impl Default for DndState {
    fn default() -> Self {
        let (writer_done_tx, writer_done_rx) = mpsc::channel();
        Self {
            reg: None,
            interest: DropInterest::NONE,
            drag_serial: DragSerial::default(),
            source_state: src_machine::State::Idle,
            next_drag_id: 1,
            next_fd_id: 1,
            pending_fds: FxHashMap::default(),
            pending_done: FxHashMap::default(),
            sources: FxHashMap::default(),
            writer_done_tx,
            writer_done_rx,
            reply_pending: Arc::new(AtomicBool::new(false)),
            wake: None,
            needs_flush: false,
            tearing_down: false,
        }
    }
}

impl DndState {
    #[doc(hidden)]
    pub fn set_wake(&mut self, wake: Waker) {
        self.wake = Some(wake);
    }

    #[doc(hidden)]
    pub fn has_pending_replies(&self) -> bool {
        self.reply_pending.load(Ordering::Acquire)
            || self
                .reg
                .as_ref()
                .is_some_and(OverlayRegistration::has_pending)
    }

    #[doc(hidden)]
    pub fn record_pointer_button(&mut self, serial: u32, inside_overlay: bool, pressed: bool) {
        self.drag_serial.step(DragSerialEvent::PointerButton {
            serial,
            inside_overlay,
            pressed,
        });
    }

    #[doc(hidden)]
    pub fn record_touch_down(&mut self, serial: u32, inside_overlay: bool) {
        self.drag_serial.step(DragSerialEvent::TouchDown {
            serial,
            inside_overlay,
        });
    }

    #[doc(hidden)]
    pub fn reset_serial(&mut self) {
        self.drag_serial.step(DragSerialEvent::Reset);
    }

    fn mutes_drop_in(&self) -> bool {
        self.source_state.active_seat_within_app() == Some((LAYER_SEAT_ID, false))
    }

    fn sync_muted(&self) {
        if let Some(reg) = &self.reg {
            reg.set_muted(self.mutes_drop_in());
        }
    }

    fn device(&self) -> Option<WlDataDevice> {
        self.reg.as_ref().and_then(overlay_drop::device)
    }

    fn wake(&self) {
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Cancels every in-flight writer, drag source, and returns the shared-controller registration.
    fn teardown(&mut self, connection_live: bool) -> Option<OverlayRegistration> {
        self.tearing_down = true;
        self.drag_serial.step(DragSerialEvent::Reset);
        self.reply_pending.store(false, Ordering::Release);

        let src_ev = if connection_live {
            SrcEvent::Shutdown
        } else {
            SrcEvent::DisplayLost
        };
        for effect in src_machine::step(&mut self.source_state, src_ev) {
            self.apply_source_effect(effect);
        }
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            drop(live.icon);
            live.source.destroy();
        }
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        let reg = self.reg.take();
        if let Some(reg) = &reg {
            reg.set_muted(false);
        }
        while self.writer_done_rx.try_recv().is_ok() {}
        reg
    }

    /// Stops local DnD worker threads, detaches from the shared controller without touching
    /// `libwayland-client`, and forgets every outgoing Wayland proxy when dropping a
    /// `LayerSurface` on a dead or closed display.
    #[doc(hidden)]
    pub fn abandon_dead_display(&mut self) {
        self.tearing_down = true;
        self.drag_serial.step(DragSerialEvent::Reset);
        self.reply_pending.store(false, Ordering::Release);
        self.pending_fds.clear();
        for (_, mut live) in self.sources.drain() {
            ActiveWriter::cancel_and_join_all(&mut live.writers);
            std::mem::forget(live.icon);
            std::mem::forget(live.source);
        }
        for (_, done) in self.pending_done.drain() {
            report_done(done, DragOutcome::Cancelled);
        }
        if let Some(reg) = self.reg.take() {
            reg.set_muted(false);
            overlay_drop::unregister(reg, false);
        }
        while self.writer_done_rx.try_recv().is_ok() {}
    }
}

impl LayerSurface {
    /// Registers the event loop waker for both outgoing writers and the shared incoming reader pool.
    #[doc(hidden)]
    pub fn set_dnd_wake(&mut self, wake: Waker) {
        if let Some(reg) = &self.state.dnd.reg {
            overlay_drop::set_wake(reg, wake.clone());
        }
        self.state.dnd.set_wake(wake);
    }

    /// Updates which incoming drop payload classes this layer surface inspects on the shared
    /// Wayland `wl_data_device` controller, preserving the value across `set_input` cycles.
    #[doc(hidden)]
    pub fn set_drop_interest(&mut self, interest: DropInterest) {
        if self.state.dnd.interest == interest {
            return;
        }
        self.state.dnd.interest = interest;
        if let Some(reg) = &self.state.dnd.reg {
            overlay_drop::set_interest(reg, interest);
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn drop_interest(&self) -> DropInterest {
        self.state.dnd.interest
    }

    /// Registers or unregisters this layer surface with the display's shared `wl_data_device`
    /// controller to match its input policy and live seat.
    #[doc(hidden)]
    pub fn sync_data_device(&mut self) {
        let surface_live = !self.state.readiness.closed() && !self.state.readiness.closing();
        let has_device = self.state.dnd.reg.is_some();
        let has_seat = self.state.want_overlay_pointer && self.globals.bound_primary_seat().is_some();
        let has_manager = has_device
            || (surface_live
                && !self.globals.is_dead()
                && has_seat
                && self.globals.has_data_device_manager());
        match dnd_machine::sync_data_device(
            has_device,
            self.state.want_overlay_pointer,
            has_seat,
            has_manager,
            surface_live,
        ) {
            DataDeviceSync::Keep => {}
            DataDeviceSync::Create => {
                self.state.dnd.tearing_down = false;
                let surface = self.surface.id().protocol_id();
                let wake = self.state.dnd.wake.clone();
                let muted = self.state.dnd.mutes_drop_in();
                let interest = self.state.dnd.interest;
                if let Some(reg) =
                    overlay_drop::register(self.globals.display, surface, wake, muted, interest)
                {
                    self.state.dnd.reg = Some(reg);
                }
            }
            DataDeviceSync::Destroy => {
                self.teardown_dnd(true);
                self.state.dnd.tearing_down = false;
            }
        }
    }

    /// Reaps finished background pipe writers, pumps the display's shared incoming `wl_data_device`
    /// controller and pipe readers, and delivers any `FileStep`s routed to this surface.
    #[doc(hidden)]
    pub fn pump_dnd(&mut self) {
        self.pump_dnd_inner(true);
    }

    pub(super) fn pump_dnd_inner(&mut self, deliver: bool) {
        self.state.dnd.reply_pending.store(false, Ordering::Release);
        let mut reaped_writers = 0usize;
        for _ in 0..64 {
            let Ok(drag_id) = self.state.dnd.writer_done_rx.try_recv() else {
                break;
            };
            reaped_writers += 1;
            if let Some(live) = self.state.dnd.sources.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut live.writers);
            }
            let effects = src_machine::step(
                &mut self.state.dnd.source_state,
                SrcEvent::WriterFinished { drag_id },
            );
            for effect in effects {
                self.state.dnd.apply_source_effect(effect);
            }
            self.state.dnd.sync_muted();
        }
        if reaped_writers == 64 {
            self.state.dnd.reply_pending.store(true, Ordering::Release);
        }
        let steps = self
            .state
            .dnd
            .reg
            .as_ref()
            .map(|reg| overlay_drop::pump(reg, deliver, self.globals.is_dead()).0)
            .unwrap_or_default();
        for step in steps {
            self.state.push_file_step(step);
        }
        if self.state.dnd.needs_flush {
            self.state.dnd.needs_flush = false;
            self.flush_checked();
        }
    }

    /// Cancels all active DnD resources and unregisters from the shared `wl_data_device`
    /// controller.
    #[doc(hidden)]
    pub fn teardown_dnd(&mut self, connection_live: bool) {
        if let Some(reg) = self.state.dnd.teardown(connection_live) {
            let live = connection_live && !self.globals.is_dead();
            overlay_drop::unregister(reg, live);
        }
    }
}
