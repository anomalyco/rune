//! Bridges interactive layer-shell overlays onto the display's shared `wl_data_device` controller
//! and defers v3+ `wl_data_offer.finish` / `destroy` until the target surface consumes its queued
//! drop step.

use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_transfer::drag_out::DragOperation;
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_data_device::WlDataDevice;

use super::super::machine::{Event, OfferId, SurfaceId, WindowToken};
use super::super::types::DropInterest;
use super::{CONTROLLERS, Controller, QueueState};
use crate::runtime::Waker;
use crate::window::FileStep;

/// Per-overlay lock-free flags stored inside [`QueueState`] so `LayerSurface::has_pending_events`
/// and `!within_app` outgoing-drag muting stay accurate without re-entering `CONTROLLERS`.
#[doc(hidden)]
pub struct OverlayFlags {
    pub(super) step_pending: Arc<AtomicBool>,
    pub(super) muted: Arc<AtomicBool>,
}

/// Registration handle tying one interactive `LayerSurface` to its display's shared data-device
/// controller.
#[doc(hidden)]
pub struct OverlayRegistration {
    display: usize,
    surface: SurfaceId,
    token: WindowToken,
    step_pending: Arc<AtomicBool>,
    reply_pending: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
}

impl OverlayRegistration {
    #[doc(hidden)]
    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Release);
    }

    /// True when this overlay has queued `FileStep`s, an unreaped pipe-reader reply, or unread
    /// Wayland events waiting on its shared controller queue.
    #[doc(hidden)]
    pub fn has_pending(&self) -> bool {
        self.step_pending.load(Ordering::Acquire)
            || self.reply_pending.load(Ordering::Acquire)
            || has_pending_queue(self.display)
    }
}

/// Tracks whether the current `drop::machine::step` effect batch queued a terminal drop step so
/// `Effect::FinishOffer` and `Effect::DestroyOffer` stay deferred until target delivery (and are
/// skipped if the target was already unregistered).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DropDelivery {
    None,
    Queued(WindowToken),
    Dropped,
}

impl QueueState {
    pub(super) fn overlay_mutes_drop_in(&self) -> bool {
        self.overlays
            .values()
            .any(|flags| flags.muted.load(Ordering::Acquire))
    }

    pub(super) fn enqueue_step(
        &mut self,
        surface: SurfaceId,
        token: WindowToken,
        step: FileStep,
        prev: DropDelivery,
    ) -> DropDelivery {
        let is_drop = matches!(
            step,
            FileStep::Drop(..)
                | FileStep::DropWith { .. }
                | FileStep::DropTextWith { .. }
                | FileStep::DropFilesAndTextWith { .. }
        );
        let pushed = !self.tearing_down && self.windows.push(surface, token, step);
        if pushed && let Some(flags) = self.overlays.get(&token) {
            flags.step_pending.store(true, Ordering::Release);
        }
        if is_drop {
            if pushed {
                DropDelivery::Queued(token)
            } else {
                DropDelivery::Dropped
            }
        } else {
            prev
        }
    }

    pub(super) fn finish_or_defer_offer(&mut self, offer: OfferId, delivery: DropDelivery) {
        match delivery {
            DropDelivery::Queued(token) => {
                if self.offers.get(&offer).is_some_and(|o| o.version() >= 3)
                    && !self.is_deferred_finish(offer)
                {
                    self.pending_finishes.push((token, offer));
                }
            }
            DropDelivery::Dropped => {}
            DropDelivery::None => {
                if let Some(wl_offer) = self.offers.get(&offer)
                    && wl_offer.version() >= 3
                {
                    wl_offer.finish();
                    self.needs_flush = true;
                }
            }
        }
    }

    pub(super) fn is_deferred_finish(&self, offer: OfferId) -> bool {
        self.pending_finishes.iter().any(|&(_, id)| id == offer)
    }

    pub(super) fn complete_pending_finishes(&mut self, token: WindowToken) {
        let ready: Vec<OfferId> = self
            .pending_finishes
            .extract_if(.., |&mut (t, _)| t == token)
            .map(|(_, offer)| offer)
            .collect();
        for offer in ready {
            if let Some(wl_offer) = self.offers.get(&offer)
                && wl_offer.version() >= 3
            {
                wl_offer.finish();
                self.needs_flush = true;
            }
            self.destroy_offer(offer);
        }
    }

    pub(super) fn cancel_pending_finishes(&mut self, token: WindowToken) {
        let stale: Vec<OfferId> = self
            .pending_finishes
            .extract_if(.., |&mut (t, _)| t == token)
            .map(|(_, offer)| offer)
            .collect();
        for offer in stale {
            self.destroy_offer(offer);
        }
    }

    pub(super) fn cancel_seat_pending_finishes(&mut self, seat_name: u32) {
        let stale: Vec<OfferId> = self
            .pending_finishes
            .extract_if(.., |&mut (_, offer)| {
                self.offer_seat.get(&offer) == Some(&seat_name)
            })
            .map(|(_, offer)| offer)
            .collect();
        for offer in stale {
            self.destroy_offer(offer);
        }
    }
}

impl Controller {
    pub(super) fn replace_surface_token(&mut self, surface: SurfaceId) {
        let Some(old) = self.state.windows.token(surface) else {
            return;
        };
        self.state.wakers.remove(old);
        self.state.overlays.remove(&old);
        if self.is_dead() {
            self.state.pending_finishes.retain(|&(t, _)| t != old);
        } else {
            self.state.cancel_pending_finishes(old);
            let _ = self.flush_queue();
        }
    }

    pub(super) fn take_surface(&mut self, surface: SurfaceId) -> Vec<FileStep> {
        let token = self.state.windows.token(surface);
        let steps = self.state.windows.take(surface);
        if let Some(token) = token {
            if let Some(flags) = self.state.overlays.get(&token) {
                flags.step_pending.store(false, Ordering::Release);
            }
            if self.is_dead() {
                self.state.pending_finishes.retain(|&(t, _)| t != token);
            } else {
                self.state.complete_pending_finishes(token);
                let _ = self.flush_queue();
            }
        }
        steps
    }

    fn register_overlay(
        &mut self,
        surface: SurfaceId,
        wake: Option<Waker>,
        muted: bool,
        interest: DropInterest,
    ) -> OverlayRegistration {
        self.replace_surface_token(surface);
        let token = self.state.windows.register_with_interest(surface, interest);
        let step_pending = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(muted));
        self.state.overlays.insert(
            token,
            OverlayFlags {
                step_pending: Arc::clone(&step_pending),
                muted: Arc::clone(&muted),
            },
        );
        if let Some(wake) = wake {
            self.state.wakers.remove(token);
            self.state.wakers.add(token, wake);
        }
        OverlayRegistration {
            display: self.display_ptr,
            surface,
            token,
            step_pending,
            reply_pending: Arc::clone(&self.state.reply_pending),
            muted,
        }
    }

    fn take_overlay(
        &mut self,
        surface: SurfaceId,
        token: WindowToken,
        deliver: bool,
    ) -> Vec<FileStep> {
        let matched = self.state.windows.token(surface) == Some(token);
        let steps = if matched {
            self.state.windows.take(surface)
        } else {
            Vec::new()
        };
        if let Some(flags) = self.state.overlays.get(&token) {
            flags.step_pending.store(false, Ordering::Release);
        }
        if self.is_dead() {
            self.state.pending_finishes.retain(|&(t, _)| t != token);
        } else if matched && deliver {
            self.state.complete_pending_finishes(token);
            let _ = self.flush_queue();
        } else {
            if matched {
                self.state.reject_awaiting_promised_for_surface(surface, token);
            }
            self.state.cancel_pending_finishes(token);
            let _ = self.flush_queue();
        }
        if deliver { steps } else { Vec::new() }
    }
}

fn has_pending_queue(display: usize) -> bool {
    if !super::has_any_controller() {
        return false;
    }
    CONTROLLERS
        .try_with(|map| {
            map.try_borrow()
                .ok()
                .and_then(|m| {
                    m.get(&display)
                        .map(|c| !c.is_dead() && c.queue.prepare_read().is_none())
                })
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Registers an interactive layer-shell surface on `display_ptr`'s shared controller, creating the
/// controller on first use. Returns `None` when `display_ptr` is null, dead, or lacks
/// `wl_data_device_manager`.
#[doc(hidden)]
pub fn register(
    display_ptr: usize,
    surface: SurfaceId,
    wake: Option<Waker>,
    muted: bool,
    interest: DropInterest,
) -> Option<OverlayRegistration> {
    if display_ptr == 0 {
        return None;
    }
    CONTROLLERS
        .try_with(|map| {
            let mut map = map.borrow_mut();
            let controller = match map.entry(display_ptr) {
                Entry::Occupied(entry) => {
                    let c = entry.into_mut();
                    if c.is_dead() {
                        return None;
                    }
                    c
                }
                Entry::Vacant(entry) => {
                    entry.insert(Controller::new(display_ptr as *mut std::ffi::c_void)?)
                }
            };
            Some(controller.register_overlay(surface, wake, muted, interest))
        })
        .ok()
        .flatten()
}

/// Replaces the event-loop waker associated with `reg`.
#[doc(hidden)]
pub fn set_wake(reg: &OverlayRegistration, wake: Waker) {
    if !super::has_any_controller() {
        return;
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(map) = map.try_borrow() else { return };
            if let Some(c) = map.get(&reg.display)
                && c.state.overlays.contains_key(&reg.token)
            {
                c.state.wakers.remove(reg.token);
                c.state.wakers.add(reg.token, wake);
            }
        })
        .ok();
}

/// Updates which incoming drop payload classes `reg`'s registered surface inspects.
#[doc(hidden)]
pub fn set_interest(reg: &OverlayRegistration, interest: DropInterest) {
    if !super::has_any_controller() {
        return;
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return;
            };
            if let Some(c) = map.get_mut(&reg.display)
                && c.state.windows.token(reg.surface) == Some(reg.token)
            {
                c.state.windows.set_interest(reg.surface, interest);
            }
        })
        .ok();
}

/// Unregisters `reg`, cancelling any unconsumed deferred finishes (destroying without `finish` on
/// a live display) and dropping the shared controller once no windows, overlays, or clipboard holds
/// remain.
#[doc(hidden)]
pub fn unregister(reg: OverlayRegistration, live: bool) {
    if !super::has_any_controller() {
        return;
    }
    if !live {
        super::mark_display_dead(reg.display);
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return;
            };
            let remove = map.get_mut(&reg.display).is_some_and(|c| {
                c.unregister(reg.surface, reg.token);
                c.is_empty()
            });
            if remove {
                map.remove(&reg.display);
            }
        })
        .ok();
}

/// Pumps the display's shared controller and either returns `reg`'s queued `FileStep`s (completing
/// any deferred `finish`es) when `deliver` is `true`, or discards them and cancels their deferred
/// `finish`es when `deliver` is `false`.
#[doc(hidden)]
pub fn pump(reg: &OverlayRegistration, deliver: bool, dead: bool) -> (Vec<FileStep>, bool) {
    if !super::has_any_controller() {
        return (Vec::new(), dead);
    }
    if dead {
        super::mark_display_dead(reg.display);
        return (Vec::new(), true);
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return (Vec::new(), false);
            };
            let Some(c) = map.get_mut(&reg.display) else {
                return (Vec::new(), false);
            };
            let lost = c.pump();
            let steps = c.take_overlay(reg.surface, reg.token, deliver && !lost);
            (steps, lost || c.is_dead())
        })
        .unwrap_or((Vec::new(), false))
}

/// Returns the primary seat's shared `wl_data_device` handle for an outgoing overlay drag.
#[doc(hidden)]
pub fn device(reg: &OverlayRegistration) -> Option<WlDataDevice> {
    if !super::has_any_controller() {
        return None;
    }
    CONTROLLERS
        .try_with(|map| {
            let map = map.try_borrow().ok()?;
            let c = map.get(&reg.display).filter(|c| !c.is_dead())?;
            if c.state.windows.token(reg.surface) != Some(reg.token) {
                return None;
            }
            c.state
                .seats
                .iter()
                .min_by_key(|(name, _)| *name)
                .map(|(_, seat_dev)| seat_dev.device.clone())
        })
        .ok()
        .flatten()
}

fn with_overlay_seats(
    reg: &OverlayRegistration,
    dead: bool,
    mut f: impl FnMut(&mut QueueState, u32, SurfaceId, WindowToken),
) {
    if dead || !super::has_any_controller() {
        return;
    }
    CONTROLLERS
        .try_with(|map| {
            let Ok(mut map) = map.try_borrow_mut() else {
                return;
            };
            let Some(c) = map.get_mut(&reg.display).filter(|c| !c.is_dead()) else {
                return;
            };
            if c.state.windows.token(reg.surface) != Some(reg.token) {
                return;
            }
            for &seat in super::super::types::SeatKeys::from_map(&c.state.seats).as_slice() {
                f(&mut c.state, seat, reg.surface, reg.token);
            }
            let _ = c.flush_queue();
        })
        .ok();
}

/// Syncs `reg`'s hovered [`crate::DropFeedback`] to `wl_data_offer.accept` / `set_actions`.
#[doc(hidden)]
pub fn set_feedback(reg: &OverlayRegistration, feedback: Option<&crate::DropFeedback>, dead: bool) {
    with_overlay_seats(reg, dead, |state, seat, surface, token| {
        state.apply_feedback(seat, surface, token, feedback);
    });
}

/// True when `reg` has an active promised-file drag awaiting feedback for its latest position.
#[doc(hidden)]
pub fn has_pending_promised_feedback(reg: &OverlayRegistration, dead: bool) -> bool {
    if dead || !super::has_any_controller() {
        return false;
    }
    CONTROLLERS
        .try_with(|map| {
            let map = map.borrow();
            let Some(c) = map.get(&reg.display).filter(|c| !c.is_dead()) else { return false };
            c.state.windows.token(reg.surface) == Some(reg.token)
                && c.state.surface_has_pending_promised_feedback(reg.surface, reg.token)
        })
        .unwrap_or(false)
}

/// Resolves or cancels a pending Wayland v3 `Ask` drop on `reg`.
#[doc(hidden)]
pub fn finish_drop(reg: &OverlayRegistration, action: Option<DragOperation>, dead: bool) {
    with_overlay_seats(reg, dead, |state, seat, surface, token| {
        state.step_seat(
            seat,
            Event::FinishAsk {
                surface,
                token,
                action,
            },
        );
    });
}
