//! Starts drag sources and services compositor requests for their payloads.

use std::sync::atomic::Ordering;

use rune_wayland::protocol::wl_data_device_manager::DndAction;
use rune_wayland::protocol::wl_data_source::{self, WlDataSource};
use rune_wayland::protocol::wl_surface::{self, WlSurface};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use super::{DndState, Done, DragIconSurfaceTag, LAYER_SEAT_ID, LiveSource};
use rune_transfer::drag_out::{DragImage, DragOutStart, DragOutcome, OnDragAction, report_action};
use crate::platform::layer_shell::{LayerSurface, State};
use crate::platform::wayland::drag_source::icon::{PreparedIcon, prepare_icon_with_viewport};
use crate::platform::wayland::drag_source::icon::shm::build_icon_surface_with_viewport;
use crate::platform::wayland::drag_source::machine::{
    self as src_machine, DragId, Effect as SrcEffect, Event as SrcEvent,
};
use crate::platform::wayland::drag_source::mime::{OfferedMime, dnd_action_mask, session_offers_from_item};
use crate::platform::wayland::drag_source::report_done;
use crate::platform::wayland::pipe_write::unix::ActiveWriter;

impl Dispatch<WlSurface, DragIconSurfaceTag> for State {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wl_surface::Event,
        _: &DragIconSurfaceTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl DndState {
    #[doc(hidden)] pub fn apply_source_effect(&mut self, effect: SrcEffect) {
        match effect {
            SrcEffect::StartDrag { .. } => {}
            SrcEffect::WritePipe { drag_id, fd_id, payload } => {
                let Some(fd) = self.pending_fds.remove(&fd_id) else { return };
                let done_tx = self.writer_done_tx.clone();
                let reply_pending = self.reply_pending.clone();
                let wake = self.wake.clone();
                if let Some(writer) = payload.spawn_writer(
                    "rune-layer-drag-write",
                    fd,
                    move |failed| {
                        done_tx.send((drag_id, failed)).ok();
                    },
                    move || {
                        reply_pending.store(true, Ordering::Release);
                        if let Some(wake) = wake {
                            wake();
                        }
                    },
                ) {
                    if let Some(live) = self.sources.get_mut(&drag_id) {
                        live.writers.push(writer);
                    } else {
                        writer.cancel_and_join();
                    }
                } else {
                    self.writer_done_tx.send((drag_id, true)).ok();
                    self.reply_pending.store(true, Ordering::Release);
                    self.wake();
                }
            }
            SrcEffect::CloseFd { fd_id } => {
                let _ = self.pending_fds.remove(&fd_id);
            }
            SrcEffect::CancelWriters { drag_id } => {
                if let Some(live) = self.sources.get_mut(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                }
            }
            SrcEffect::DestroySource { drag_id } => {
                if let Some(mut live) = self.sources.remove(&drag_id) {
                    ActiveWriter::cancel_and_join_all(&mut live.writers);
                    drop(live.icon);
                    live.source.destroy();
                }
            }
            SrcEffect::ActionChanged { drag_id, action } => {
                if let Some(cb) = self.pending_action.get(&drag_id) {
                    report_action(cb.as_ref(), action);
                }
            }
            SrcEffect::Complete { drag_id, outcome } => {
                self.pending_action.remove(&drag_id);
                if let Some(done) = self.pending_done.remove(&drag_id) {
                    report_done(done, outcome);
                }
            }
            SrcEffect::Flush => {
                self.needs_flush = true;
            }
        }
    }

    pub(super) fn pump_source_writers(&mut self) -> usize {
        let mut reaped = 0usize;
        for _ in 0..64 {
            let Ok((drag_id, failed)) = self.writer_done_rx.try_recv() else {
                break;
            };
            reaped += 1;
            if let Some(live) = self.sources.get_mut(&drag_id) {
                ActiveWriter::reap_done(&mut live.writers);
            }
            let ev = if failed {
                SrcEvent::WriterFailed { drag_id }
            } else {
                SrcEvent::WriterFinished { drag_id }
            };
            let effects = src_machine::step(&mut self.source_state, ev);
            for effect in effects {
                self.apply_source_effect(effect);
            }
            self.sync_muted();
        }
        reaped
    }

    fn on_source_event(&mut self, drag_id: DragId, event: wl_data_source::Event) {
        if self.tearing_down {
            return;
        }
        let ev = match event {
            wl_data_source::Event::Target { mime_type } => SrcEvent::Target { drag_id, mime: mime_type },
            wl_data_source::Event::Action { dnd_action } => {
                let mask = match dnd_action {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                SrcEvent::Action { drag_id, mask }
            }
            wl_data_source::Event::Send { mime_type, fd } => {
                let fd_id = self.next_fd_id;
                self.next_fd_id = self.next_fd_id.wrapping_add(1).max(1);
                self.pending_fds.insert(fd_id, fd);
                SrcEvent::Send { drag_id, mime: mime_type, fd_id }
            }
            wl_data_source::Event::DndDropPerformed => SrcEvent::DropPerformed { drag_id },
            wl_data_source::Event::DndFinished => {
                self.pump_source_writers();
                SrcEvent::Finished { drag_id }
            }
            wl_data_source::Event::Cancelled => {
                self.pump_source_writers();
                SrcEvent::Cancelled { drag_id }
            }
            _ => return,
        };
        let effects = src_machine::step(&mut self.source_state, ev);
        for effect in effects {
            self.apply_source_effect(effect);
        }
        self.sync_muted();
    }
}

impl Dispatch<WlDataSource, DragId> for State {
    fn event(
        state: &mut Self,
        _: &WlDataSource,
        event: wl_data_source::Event,
        drag_id: &DragId,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.dnd.on_source_event(*drag_id, event);
    }
}

impl LayerSurface {
    /// Starts an outgoing Wayland `wl_data_source` drag from this layer-shell surface.
    ///
    /// Invokes `done(DragOutcome::Cancelled)` immediately when the surface is closing, no
    /// `wl_data_device` or press/touch serial is available, or the item offers no MIME data.
    pub fn begin_drag(
        &mut self,
        start: DragOutStart,
        snapshot: Option<DragImage>,
        scale: f32,
        done: Done,
    ) {
        self.begin_drag_with_action(start, snapshot, scale, None, done);
    }

    /// Like [`Self::begin_drag`], also reporting target-chosen action changes to `on_action`.
    pub fn begin_drag_with_action(
        &mut self,
        start: DragOutStart,
        snapshot: Option<DragImage>,
        scale: f32,
        on_action: Option<OnDragAction>,
        done: Done,
    ) {
        if self.state.readiness.closed() || self.state.readiness.closing() {
            report_done(done, DragOutcome::Cancelled);
            return;
        }
        let Some(serial) = self.state.dnd.drag_serial.get() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let Some(manager) = self.globals.data_device_manager() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let Some(device) = self.state.dnd.device() else {
            report_done(done, DragOutcome::Cancelled);
            return;
        };
        let offers: Vec<OfferedMime> = session_offers_from_item(&start.item);
        let actions_mask = dnd_action_mask(start.item.operations());
        let picture = rune_transfer::drag_out::picture(&start.item, snapshot);
        let has_viewporter = self.globals.has_viewporter();
        let mut prepared_icon: Option<PreparedIcon> = picture.as_ref().and_then(|img| {
            prepare_icon_with_viewport(img, start.bounds, start.press, scale, has_viewporter)
        });
        let drag_id = self.state.dnd.next_drag_id;
        self.state.dnd.next_drag_id = self.state.dnd.next_drag_id.wrapping_add(1).max(1);
        self.state.dnd.pending_done.insert(drag_id, done);
        if let Some(cb) = on_action {
            self.state.dnd.pending_action.insert(drag_id, cb);
        }
        let version = manager.version();
        let with_icon = prepared_icon.is_some();
        let origin_surface = self.surface.id().protocol_id();
        let effects = src_machine::step(&mut self.state.dnd.source_state, SrcEvent::Start {
            drag_id,
            seat: LAYER_SEAT_ID,
            origin_surface,
            serial,
            version,
            within_app: start.item.drops_within_app(),
            offers,
            actions_mask,
            with_icon,
        });
        self.state.dnd.sync_muted();
        let qh = self.queue.handle();
        for effect in effects {
            match effect {
                SrcEffect::StartDrag { drag_id, serial, mimes, actions_mask, with_icon, .. } => {
                    let source = manager.create_data_source(&qh, drag_id);
                    for mime in mimes {
                        source.offer(mime);
                    }
                    if let Some(mask) = actions_mask {
                        source.set_actions(DndAction::from_bits_truncate(mask));
                    }
                    let icon_surface = if with_icon
                        && let Some(prep) = prepared_icon.take()
                        && let Some(shm) = self.globals.shm()
                    {
                        let comp = self.globals.compositor();
                        let vp = prep
                            .viewport_destination(comp.version())
                            .and_then(|_| self.globals.viewporter());
                        build_icon_surface_with_viewport(
                            comp,
                            &shm,
                            vp.as_ref(),
                            &qh,
                            &prep,
                            DragIconSurfaceTag,
                        )
                    } else {
                        None
                    };
                    device.start_drag(
                        Some(&source),
                        &self.surface,
                        icon_surface.as_ref().map(|i| &i.surface),
                        serial,
                    );
                    self.state.dnd.sources.insert(drag_id, LiveSource {
                        source,
                        icon: icon_surface,
                        bounds: start.bounds,
                        press: start.press,
                        backing: start.item.backing(),
                        writers: Vec::new(),
                    });
                }
                other => self.state.dnd.apply_source_effect(other),
            }
        }
        if self.state.dnd.needs_flush {
            self.state.dnd.needs_flush = false;
            self.flush_checked();
        }
    }

    /// Replaces the drag-icon buffer of this layer-shell surface's active outgoing drag session.
    /// Returns `false` when no drag is active or the session started without an icon surface.
    pub fn set_drag_image(&mut self, image: &DragImage, scale: f32) -> bool {
        if self.state.readiness.closed() || self.state.readiness.closing() || image.is_deferred() {
            return false;
        }
        let src_machine::State::Active(ref session) = self.state.dnd.source_state else {
            return false;
        };
        let drag_id = session.drag_id;
        let Some(shm) = self.globals.shm() else { return false };
        let has_viewporter = self.globals.has_viewporter();
        let Some(live) = self.state.dnd.sources.get_mut(&drag_id) else { return false };
        let Some(icon_surface) = live.icon.as_mut() else { return false };
        let composited = live.backing.and_then(|bg| image.over(bg));
        let pic = composited.as_ref().unwrap_or(image);
        let Some(prep) = prepare_icon_with_viewport(pic, live.bounds, live.press, scale, has_viewporter) else {
            return false;
        };
        let vp = prep
            .viewport_destination(icon_surface.surface.version())
            .and_then(|_| self.globals.viewporter());
        let qh = self.queue.handle();
        let ok = icon_surface.update(&shm, vp.as_ref(), &qh, &prep);
        if ok {
            self.flush_checked();
        }
        ok
    }
}
