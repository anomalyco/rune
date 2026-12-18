//! Routes shared data-device offers and delivers incoming drops to the matching overlay.

use std::borrow::Cow;
use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_wayland::protocol::wl_data_device::{self, WlDataDevice};
use rune_wayland::protocol::wl_data_device_manager::DndAction;
use rune_wayland::protocol::wl_data_offer::{self, WlDataOffer};
use rune_wayland::protocol::wl_seat::{self, WlSeat};
use rune_wayland::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use super::{ReadReply, SharedDndState};
use crate::machine::Attempt;
use crate::platform::layer_shell::{Input, LayerSurface, State, key_mods};
use crate::platform::layer_shell_machine::dnd::{self as dnd_machine, EnterRouting};
use crate::platform::wayland::drop::machine::{
    self as drop_machine, Effect as DropEffect, Event as DropEvent, OfferId, ReadOutcome,
    ReadPhase, SelectedAction, SurfaceId,
};
use crate::platform::wayland::pipe::unix::{ActiveReader, CancelToken, make_pipe};
use crate::window::FileStep;

impl SharedDndState {
    fn mutes_drop_in(&self) -> bool {
        self.surfaces.values().any(|flags| flags.muted.load(Ordering::Acquire))
    }

    fn destroy_offer(&mut self, offer_id: OfferId) {
        if let Some(offer) = self.offers.remove(&offer_id) {
            offer.destroy();
            self.needs_flush = true;
        }
    }

    fn fail_read(&self, attempt: Attempt) {
        self.read_reply_tx.send(ReadReply { attempt, outcome: ReadOutcome::Error }).ok();
        self.reply_pending.store(true, Ordering::Release);
        self.wakers.wake();
    }

    fn start_read(
        &mut self,
        offer: OfferId,
        mime: Cow<'static, str>,
        max_bytes: usize,
        attempt: Attempt,
        phase: ReadPhase,
    ) {
        let Some(wl_offer) = self.offers.get(&offer) else {
            self.fail_read(attempt);
            return;
        };
        let (Some((read_fd, write_fd)), Some(cancel)) = (make_pipe(), CancelToken::new()) else {
            self.fail_read(attempt);
            return;
        };
        wl_offer.receive(mime.into_owned(), write_fd.as_fd());
        drop(write_fd);
        self.needs_flush = true;

        let cancel = Arc::new(cancel);
        let reply_tx = self.read_reply_tx.clone();
        let reply_pending = self.reply_pending.clone();
        let wakers = self.wakers.clone();
        if let Some(reader) = ActiveReader::spawn(
            "rune-layer-drop-read",
            read_fd,
            cancel,
            max_bytes,
            phase.timeout(),
            move |outcome| {
                if reply_tx.send(ReadReply { attempt, outcome }).is_ok() {
                    reply_pending.store(true, Ordering::Release);
                    wakers.wake();
                }
            },
        ) {
            self.readers.insert(attempt, reader);
        } else {
            self.fail_read(attempt);
        }
    }

    pub(super) fn step_drop(&mut self, event: DropEvent) {
        let effects = drop_machine::step(&mut self.drop_seq, &mut self.drop_state, event);
        for effect in effects {
            match effect {
                DropEffect::AcceptOffer { offer, serial, mime } => {
                    if let Some(wl_offer) = self.offers.get(&offer) {
                        wl_offer.accept(serial, mime.map(Cow::into_owned));
                    }
                }
                DropEffect::SetActions { offer, actions, preferred } => {
                    if let Some(wl_offer) = self.offers.get(&offer)
                        && wl_offer.version() >= 3
                    {
                        wl_offer.set_actions(
                            DndAction::from_bits_truncate(actions),
                            DndAction::from_bits_truncate(preferred),
                        );
                    }
                }
                DropEffect::StartRead { offer, mime, max_bytes, attempt, phase } => {
                    if !self.tearing_down {
                        self.start_read(offer, mime, max_bytes, attempt, phase);
                    }
                }
                DropEffect::CancelRead(attempt) => {
                    if let Some(reader) = self.readers.remove(&attempt) {
                        reader.cancel_and_join();
                    }
                }
                DropEffect::FinishOffer(offer) => {
                    if let Some(wl_offer) = self.offers.get(&offer)
                        && wl_offer.version() >= 3
                    {
                        wl_offer.finish();
                    }
                }
                DropEffect::DestroyOffer(offer) => {
                    self.destroy_offer(offer);
                }
                DropEffect::Flush => {
                    self.needs_flush = true;
                }
                DropEffect::EnqueueStep { surface, token, step } => {
                    if !self.tearing_down
                        && self.windows.push(surface, token, step)
                        && let Some(flags) = self.surfaces.get(&token)
                    {
                        flags.step_pending.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
}

impl State {
    pub(super) fn push_file_step(&mut self, mut step: FileStep) {
        let live_mods = self.xkb.as_ref().map(|xkb| key_mods(xkb, self.xkb_mod_masks)).unwrap_or_default();
        match &mut step {
            FileStep::EnterWith { mods, .. }
            | FileStep::EnterTextWith { mods, .. }
            | FileStep::EnterFilesAndTextWith { mods, .. }
            | FileStep::MoveWith { mods, .. }
            | FileStep::DropWith { mods, .. }
            | FileStep::DropTextWith { mods, .. }
            | FileStep::DropFilesAndTextWith { mods, .. }
                if *mods == crate::Mods::default() => { *mods = live_mods; }
            _ => {}
        }
        match (&step, self.input.last_mut()) {
            (FileStep::Move(pos), Some(Input::FileDrop(FileStep::Move(prev)))) => { *prev = *pos; return; }
            (FileStep::MoveWith { .. }, Some(Input::FileDrop(prev @ FileStep::MoveWith { .. }))) => { *prev = step; return; }
            _ => {}
        }
        self.input.push(Input::FileDrop(step));
    }
}

impl Dispatch<WlSeat, ()> for SharedDndState {
    fn event(_: &mut Self, _: &WlSeat, _: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlDataDevice, ()> for SharedDndState {
    fn event(
        state: &mut Self,
        _: &WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            if let wl_data_device::Event::DataOffer { id } = event {
                id.destroy();
            }
            return;
        }
        match event {
            wl_data_device::Event::DataOffer { id: offer } => {
                let offer_id = offer.id().protocol_id();
                let version = offer.version();
                state.offers.insert(offer_id, offer);
                if let Some(evicted) = state.pending_offers.insert(offer_id, version) {
                    state.destroy_offer(evicted);
                }
            }
            wl_data_device::Event::Enter { serial, surface, x, y, id } => {
                let surface_id: SurfaceId = surface.id().protocol_id();
                let target_token = state.windows.token(surface_id);
                let routing = dnd_machine::classify_enter(
                    target_token.is_some(),
                    true,
                    state.mutes_drop_in(),
                );
                let offer_id = id.as_ref().map(|o| o.id().protocol_id());
                let offer_info = offer_id.and_then(|oid| state.pending_offers.take(oid));
                match routing {
                    EnterRouting::ForeignSurface => {
                        state.step_drop(DropEvent::EnterForeign { offer: offer_info.map(|o| o.id) });
                    }
                    EnterRouting::RejectOwnSurface | EnterRouting::AcceptOwnSurface => {
                        let target = (routing == EnterRouting::AcceptOwnSurface)
                            .then_some(target_token)
                            .flatten();
                        state.step_drop(DropEvent::Enter {
                            serial,
                            surface: surface_id,
                            target,
                            x: x as f32,
                            y: y as f32,
                            offer: offer_info,
                        });
                    }
                }
            }
            wl_data_device::Event::Motion { x, y, .. } => {
                state.step_drop(DropEvent::Motion { x: x as f32, y: y as f32 });
            }
            wl_data_device::Event::Leave => {
                state.step_drop(DropEvent::Leave);
            }
            wl_data_device::Event::Drop => {
                state.step_drop(DropEvent::Drop);
            }
            wl_data_device::Event::Selection { id } => {
                if let Some(offer) = id {
                    let offer_id = offer.id().protocol_id();
                    let _ = state.pending_offers.take(offer_id);
                    if state.offers.contains_key(&offer_id) {
                        state.destroy_offer(offer_id);
                    } else {
                        offer.destroy();
                        state.needs_flush = true;
                    }
                }
            }
            _ => {}
        }
    }

    rune_wayland::event_created_child!(SharedDndState, WlDataDevice, [
        wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ()),
    ]);
}

impl Dispatch<WlDataOffer, ()> for SharedDndState {
    fn event(
        state: &mut Self,
        offer: &WlDataOffer,
        event: wl_data_offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        let offer_id = offer.id().protocol_id();
        match event {
            wl_data_offer::Event::Offer { mime_type } => {
                state.pending_offers.add_mime(offer_id, &mime_type);
            }
            wl_data_offer::Event::Action { dnd_action } => {
                let action = match dnd_action {
                    WEnum::Value(a) => SelectedAction::from_wayland_mask(a.bits()),
                    WEnum::Unknown(_) => SelectedAction::None,
                };
                state.pending_offers.set_action(offer_id, action);
                state.step_drop(DropEvent::OfferAction { offer: offer_id, action });
            }
            wl_data_offer::Event::SourceActions { source_actions } => {
                let bits = match source_actions {
                    WEnum::Value(a) => a.bits(),
                    WEnum::Unknown(v) => v,
                };
                let actions = drop_machine::drag_operations_from_wayland_mask(bits);
                state.pending_offers.set_source_actions(offer_id, actions);
                state.step_drop(DropEvent::OfferSourceActions { offer: offer_id, actions });
            }
            _ => {}
        }
    }
}

impl LayerSurface {
    /// Syncs this layer surface's hovered [`crate::DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
    #[doc(hidden)] pub fn set_drop_feedback(&mut self, feedback: Option<&crate::DropFeedback>) {
        let Some(fb) = feedback else { return };
        let Some((surface, token)) = self.state.dnd.reg.as_ref().map(|r| (r.surface, r.token)) else { return };
        let (actions, preferred) = drop_machine::wayland_actions_from_feedback(fb);
        let accepted = !fb.accepted_operations().is_empty();
        if self.globals.dnd.step_surface(
            DropEvent::SetFeedback { surface, token, accepted, actions, preferred },
            self.globals.is_dead(),
        ) {
            self.flush_checked();
        }
    }

    /// Resolves or cancels a pending Wayland v3 `Ask` drop on this layer surface (`Tx::finish_drop`).
    #[doc(hidden)] pub fn finish_drop(&mut self, action: Option<rune_transfer::drag_out::DragOperation>) {
        let Some((surface, token)) = self.state.dnd.reg.as_ref().map(|r| (r.surface, r.token)) else { return };
        if self.globals.dnd.step_surface(
            DropEvent::FinishAsk { surface, token, action },
            self.globals.is_dead(),
        ) {
            self.flush_checked();
        }
    }
}
