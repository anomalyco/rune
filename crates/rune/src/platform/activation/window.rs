//! Window activation: an explicit token, or a non-blocking `xdg_activation_v1` token request.

use rune_core::linux_wayland::backend::ObjectId;
use rune_core::linux_wayland::Proxy;
use rune_core::linux_wayland::protocol::wl_surface::WlSurface;

use crate::machine::{Attempt, Effects};
use crate::platform::wayland::activation::{
    self, Effect, Event, InputContext, begin_token_request,
};
use crate::platform::wayland::drain_queue;
use crate::time::Instant;

use super::{Activator, Outcome, TokenOwner, TokenWire, is_fatal_error, is_fatal_wayland_error};

impl Activator {
    fn destroy_pending_token(&mut self, expected: Attempt) {
        if !self.pending_token.as_ref().is_some_and(|(cur, _)| *cur == expected) {
            return;
        }
        if self.is_dead() {
            self.dead = true;
            self.pending_token = None;
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        if let Some((_, token)) = self.pending_token.take() {
            token.destroy();
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }

    fn start_token(
        &mut self,
        attempt: Attempt,
        input: InputContext,
        source_obj: Option<ObjectId>,
        app_id: Option<&str>,
    ) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let Some(seat) = self.ensure_seat(input.seat) else {
            return false;
        };
        let source_surface = source_obj
            .and_then(|id| WlSurface::from_id(&self.conn, id).ok())
            .unwrap_or_else(|| self.surface.clone());
        let mut wire = TokenWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            owner: TokenOwner::Window(attempt),
            seat: Some(&seat),
            source_surface: &source_surface,
            token: None,
        };
        let started = begin_token_request(&mut wire, Some(input.serial), app_id);
        let token = wire.token.take();
        drop(wire);
        if !started {
            if self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
                self.dead = true;
            }
            return false;
        }
        self.pending_token = token.map(|tok| (attempt, tok));
        self.pending_token.is_some()
    }

    fn apply_effects(
        &mut self,
        effects: Effects<Effect>,
        mut source_obj: Option<ObjectId>,
        app_id: Option<&str>,
    ) -> Outcome {
        let mut outcome = Outcome::Handled;
        for effect in effects {
            match effect {
                Effect::DestroyToken { attempt } => {
                    self.destroy_pending_token(attempt);
                }
                Effect::RequestToken { attempt, input } => {
                    if !self.start_token(attempt, input, source_obj.take(), app_id) {
                        let fallback = activation::step(
                            &mut self.seq,
                            &mut self.machine,
                            Event::TokenFailed { attempt },
                        );
                        if self.apply_effects(fallback, None, None) == Outcome::RequestAttention {
                            outcome = Outcome::RequestAttention;
                        }
                    }
                }
                Effect::Activate { token } => {
                    if !self.is_dead() && self.state.activation_global_name.is_some() {
                        self.activation.activate(token, &self.surface);
                        let flush_err = self.queue.flush().err();
                        if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
                            self.dead = true;
                        }
                    }
                }
                Effect::RequestAttention => {
                    outcome = Outcome::RequestAttention;
                }
            }
        }
        outcome
    }

    /// Activates the window with an explicit token, or starts a non-blocking `xdg_activation_v1`
    /// token request using `input`.
    pub fn request_activation(
        &mut self,
        token: Option<String>,
        input: Option<(InputContext, Option<ObjectId>)>,
        app_id: Option<&str>,
        allow_async_token: bool,
        now: Instant,
    ) -> Outcome {
        self.drain_events();
        let (input_ctx, source_obj) = match input {
            Some((ctx, obj)) => (Some(ctx), obj),
            None => (None, None),
        };
        let can_request_token = allow_async_token && self.can_request_token();
        let effects = activation::step(
            &mut self.seq,
            &mut self.machine,
            Event::Activate {
                token,
                input: input_ctx,
                can_request_token,
                now,
            },
        );
        self.apply_effects(effects, source_obj, app_id)
    }

    /// Dispatches already-read events without blocking and ticks any pending timeout deadline.
    pub fn poll(&mut self, now: Instant) -> Outcome {
        if !self.machine.is_pending() {
            return Outcome::Handled;
        }
        self.drain_events();
        let completed = std::mem::take(&mut self.state.completed_window);
        for (attempt, token) in completed {
            let effects = activation::step(
                &mut self.seq,
                &mut self.machine,
                Event::TokenDone { attempt, token },
            );
            let outcome = self.apply_effects(effects, None, None);
            if outcome == Outcome::RequestAttention {
                return Outcome::RequestAttention;
            }
        }
        if !self.machine.is_pending() {
            return Outcome::Handled;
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
            if let Some(attempt) = self.machine.attempt() {
                let effects = activation::step(
                    &mut self.seq,
                    &mut self.machine,
                    Event::TokenFailed { attempt },
                );
                return self.apply_effects(effects, None, None);
            }
            return Outcome::Handled;
        }
        let effects = activation::step(&mut self.seq, &mut self.machine, Event::Tick { now });
        self.apply_effects(effects, None, None)
    }

    /// Cancels any in-flight activation or flash request without requesting user attention.
    pub fn cancel(&mut self) {
        self.cancel_flash();
        if !self.machine.is_pending() {
            return;
        }
        let effects = activation::step(&mut self.seq, &mut self.machine, Event::Cancel);
        let _ = self.apply_effects(effects, None, None);
    }
}
