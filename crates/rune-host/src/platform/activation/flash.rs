//! Non-blocking Wayland `WindowHandle::flash(true)` routing over [`Activator`]:
//! `get_activation_token` -> `set_surface` -> `commit` -> `done` ->
//! `xdg_activation_v1.activate` -> `wl_display.sync` -> `wl_callback.done`.

use std::time::Duration;

use rune_wayland::protocol::wl_callback::{self, WlCallback};
use rune_wayland::protocol::wl_surface::WlSurface;
use rune_wayland::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use rune_wayland::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;

use crate::machine::{Attempt, Effects};
use crate::platform::wayland::activation::{StartFlush, begin_token_request};
use crate::platform::wayland::drain_queue;
use crate::platform::wayland::flash::{
    self, Effect as FlashEffect, Event as FlashEvent, SyncWire, activate_and_sync,
};
use crate::time::Instant;

use super::{Activator, QueueState, TokenOwner, TokenWire, is_fatal_error, is_fatal_wayland_error};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FlashSyncTag(Attempt);

impl Dispatch<WlCallback, FlashSyncTag> for QueueState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        tag: &FlashSyncTag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.tearing_down {
            return;
        }
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.completed_flash_syncs.push(tag.0);
        }
    }
}

struct FlashSyncWire<'a> {
    conn: &'a Connection,
    queue: &'a mut EventQueue<QueueState>,
    state: &'a mut QueueState,
    activation: &'a XdgActivationV1,
    surface: &'a WlSurface,
    attempt: Attempt,
    callback: Option<WlCallback>,
    fatal: bool,
}

impl SyncWire for FlashSyncWire<'_> {
    fn activate(&mut self, token: String) {
        self.activation.activate(token, self.surface);
    }

    fn display_sync(&mut self) {
        self.callback = Some(
            self.conn
                .display()
                .sync(&self.queue.handle(), FlashSyncTag(self.attempt)),
        );
    }

    fn flush_sync(&mut self) -> StartFlush {
        let flush_err = self.queue.flush().err();
        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
            self.fatal = true;
            StartFlush::Fatal
        } else {
            StartFlush::Sent
        }
    }

    fn destroy_sync(&mut self) {
        if let Some(cb) = self.callback.take()
            && cb.is_alive()
        {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
    }

    fn drain_pending(&mut self) {
        if !drain_queue(self.queue, self.state) {
            self.fatal = true;
        }
    }

    fn flush(&mut self) {
        self.queue.flush().ok();
    }
}

impl Activator {
    fn destroy_pending_flash_token(&mut self, expected: Attempt) {
        if !self.pending_flash_token.as_ref().is_some_and(|(cur, _)| *cur == expected) {
            return;
        }
        if self.is_dead() {
            self.dead = true;
            self.pending_flash_token = None;
            return;
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
        }
        if let Some((_, token)) = self.pending_flash_token.take() {
            token.destroy();
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
        }
        self.queue.flush().ok();
    }

    fn destroy_pending_flash_sync(&mut self, expected: Attempt) {
        if !self.pending_flash_sync.as_ref().is_some_and(|(cur, _)| *cur == expected) {
            return;
        }
        if self.is_dead() {
            self.dead = true;
            self.pending_flash_sync = None;
            return;
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
        }
        let answered = self.state.completed_flash_syncs.contains(&expected);
        if let Some((_, cb)) = self.pending_flash_sync.take()
            && !answered
            && cb.is_alive()
        {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
        if !drain_queue(&mut self.queue, &mut self.state) {
            self.dead = true;
        }
        self.queue.flush().ok();
    }

    fn start_flash_token(&mut self, attempt: Attempt) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let mut wire = TokenWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            owner: TokenOwner::Flash(attempt),
            seat: None,
            source_surface: &self.surface,
            token: None,
        };
        let started = begin_token_request(&mut wire, None, None);
        let token = wire.token.take();
        drop(wire);
        if !started {
            if self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
                self.dead = true;
            }
            return false;
        }
        self.pending_flash_token = token.map(|tok| (attempt, tok));
        self.pending_flash_token.is_some()
    }

    fn activate_and_sync_flash(&mut self, attempt: Attempt, token: String) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let mut wire = FlashSyncWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            surface: &self.surface,
            attempt,
            callback: None,
            fatal: false,
        };
        let started = activate_and_sync(&mut wire, token);
        let callback = wire.callback.take();
        let fatal = wire.fatal;
        drop(wire);
        if fatal || !started {
            if fatal
                || self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error)
            {
                self.dead = true;
            }
            return false;
        }
        self.pending_flash_sync = callback.map(|cb| (attempt, cb));
        self.pending_flash_sync.is_some()
    }

    fn apply_flash_effects(&mut self, effects: Effects<FlashEffect>) {
        for effect in effects {
            match effect {
                // Registry discovery is owned by `PendingBind` before `Activator` is promoted.
                FlashEffect::BeginRegistry { .. } | FlashEffect::DestroyRegistry { .. } => {}
                FlashEffect::DestroyToken { attempt } => self.destroy_pending_flash_token(attempt),
                FlashEffect::RequestToken { attempt } => {
                    if !self.start_flash_token(attempt) {
                        let fallback = flash::step(
                            &mut self.seq,
                            &mut self.flash_machine,
                            FlashEvent::Failed { attempt },
                        );
                        self.apply_flash_effects(fallback);
                    }
                }
                FlashEffect::ActivateAndSync { attempt, token } => {
                    if !self.activate_and_sync_flash(attempt, token) {
                        let fallback = flash::step(
                            &mut self.seq,
                            &mut self.flash_machine,
                            FlashEvent::Failed { attempt },
                        );
                        self.apply_flash_effects(fallback);
                    }
                }
                FlashEffect::ClearSync { attempt } => {
                    if self.pending_flash_sync.as_ref().is_some_and(|(cur, _)| *cur == attempt) {
                        self.pending_flash_sync = None;
                    }
                }
                FlashEffect::DestroySync { attempt } => self.destroy_pending_flash_sync(attempt),
            }
        }
    }

    /// Advances a queued `flash(true)` request right after asynchronous registry discovery binds
    /// `xdg_activation_v1`, sharing the original `flash_wait` deadline.
    #[doc(hidden)] pub fn finish_flash_registry_bound(&mut self, now: Instant) {
        let effects = flash::step(
            &mut self.seq,
            &mut self.flash_machine,
            FlashEvent::RegistryDone { supported: true, now },
        );
        self.apply_flash_effects(effects);
        if !self.is_dead() {
            let flush_err = self.queue.flush().err();
            if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
                self.dead = true;
            }
        } else {
            self.dead = true;
        }
    }

    /// Restores a preserved per-window timeout latch when binding an idle `Activator`.
    #[doc(hidden)] pub fn set_flash_latch(&mut self, latch: crate::platform::wayland::flash::Latch) {
        if !self.flash_machine.is_pending() {
            self.flash_machine = crate::platform::wayland::flash::State::idle_for(latch);
        }
    }

    /// Starts a non-blocking `flash(true)` token + `activate` + `wl_display.sync` request bounded
    /// by `wait`. Returns `true` when programmatic closes/quits should wait for its confirmation.
    #[doc(hidden)] pub fn request_flash(&mut self, wait: Duration, now: Instant) -> bool {
        self.drain_events();
        let can_request = self.can_request_token();
        let effects = flash::step(
            &mut self.seq,
            &mut self.flash_machine,
            FlashEvent::Start { can_request, wait, now },
        );
        self.apply_flash_effects(effects);
        self.flash_machine.blocks_close()
    }

    /// Dispatches already-read Wayland events for any in-flight `flash(true)` request and ticks
    /// its deadline without blocking.
    #[doc(hidden)] pub fn poll_flash(&mut self, now: Instant) {
        if !self.flash_machine.is_pending() {
            self.state.completed_flash_tokens.clear();
            self.state.completed_flash_syncs.clear();
            return;
        }
        self.drain_events();
        let tokens = std::mem::take(&mut self.state.completed_flash_tokens);
        for (attempt, token) in tokens {
            let effects = flash::step(
                &mut self.seq,
                &mut self.flash_machine,
                FlashEvent::TokenDone { attempt, token },
            );
            self.apply_flash_effects(effects);
        }
        let syncs = std::mem::take(&mut self.state.completed_flash_syncs);
        for attempt in syncs {
            let effects = flash::step(
                &mut self.seq,
                &mut self.flash_machine,
                FlashEvent::SyncDone { attempt },
            );
            self.apply_flash_effects(effects);
        }
        if !self.flash_machine.is_pending() {
            return;
        }
        if !self.is_dead() {
            let flush_err = self.queue.flush().err();
            if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
                self.dead = true;
            }
        } else {
            self.dead = true;
        }
        if !self.can_request_token() {
            if let Some(attempt) = self.flash_machine.attempt() {
                let effects = flash::step(
                    &mut self.seq,
                    &mut self.flash_machine,
                    FlashEvent::Failed { attempt },
                );
                self.apply_flash_effects(effects);
            }
            return;
        }
        let effects = flash::step(&mut self.seq, &mut self.flash_machine, FlashEvent::Tick { now });
        self.apply_flash_effects(effects);
    }

    /// Cancels any in-flight `flash(true)` token or sync without clearing an existing timeout latch.
    #[doc(hidden)] pub fn cancel_flash(&mut self) {
        if !self.flash_machine.is_pending() {
            return;
        }
        let effects = flash::step(&mut self.seq, &mut self.flash_machine, FlashEvent::Cancel);
        self.apply_flash_effects(effects);
    }

    /// Clears the per-window timeout latch when the window is shown again.
    #[doc(hidden)] pub fn note_flash_shown(&mut self) {
        let effects = flash::step(&mut self.seq, &mut self.flash_machine, FlashEvent::Shown);
        self.apply_flash_effects(effects);
    }

    /// True when this window has a live, non-latched `flash(true)` confirmation in flight.
    #[doc(hidden)] pub fn flash_blocks_close(&self) -> bool {
        !self.is_dead() && self.flash_machine.blocks_close()
    }

    #[doc(hidden)] pub fn drop_flash_proxies(&mut self) {
        if let Some((_, token)) = self.pending_flash_token.take() {
            token.destroy();
        }
        if let Some((_, cb)) = self.pending_flash_sync.take()
            && cb.is_alive()
        {
            self.conn.backend().destroy_object(&cb.id()).ok();
        }
    }
}