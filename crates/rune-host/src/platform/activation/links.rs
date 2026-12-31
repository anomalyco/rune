//! External-link launches: one `xdg_activation_v1` token per queued link, with a bounded fallback.

use rune_wayland::backend::ObjectId;
use rune_wayland::Proxy;
use rune_wayland::protocol::wl_surface::WlSurface;

use crate::machine::Attempt;
use crate::app::shell_hooks::{ExternalLinkEffect, ExternalLinkEvent};
use crate::platform::wayland::activation::{InputContext, begin_token_request};
use crate::platform::wayland::drain_queue;
use crate::time::Instant;

use super::{Activator, ExternalLaunch, TokenOwner, TokenWire, is_fatal_error, is_fatal_wayland_error};

impl ExternalLaunch {
    /// Drains deferred external URL and local-path launches queued on `rt`.
    pub(crate) fn take_pending(rt: &mut crate::runtime::RuntimeCore) -> Vec<Self> {
        let out: Vec<Self> =
            rt.host.take_pending_open_urls().into_iter().map(Self::Link).collect();
        #[cfg(feature = "desktop-shell")]
        let out = {
            let mut out = out;
            out.extend(rt.host.take_pending_open_paths().into_iter().map(Self::Path));
            out
        };
        out
    }

    /// Dispatches this launch with an optional Wayland `xdg_activation_v1` token.
    /// Returns `true` when an `open_url_then` callback was queued synchronously.
    pub(crate) fn dispatch(self, rt: &mut crate::runtime::RuntimeCore, token: Option<&str>) -> bool {
        match self {
            Self::Link(link) => rt.open_url_with_token(link, token),
            #[cfg(feature = "desktop-shell")]
            Self::Path(request) => {
                rt.open_path_with_token(request, token);
                false
            }
        }
    }
}

impl Activator {
    fn destroy_link_token(&mut self, expected: Attempt) {
        let Some(pos) = self.pending_link_tokens.iter().position(|(cur, _)| *cur == expected) else {
            return;
        };
        if self.is_dead() {
            self.dead = true;
            let _ = self.pending_link_tokens.swap_remove(pos);
            return;
        }
        let _ = drain_queue(&mut self.queue, &mut self.state);
        let (_, token) = self.pending_link_tokens.swap_remove(pos);
        token.destroy();
        let _ = drain_queue(&mut self.queue, &mut self.state);
        self.queue.flush().ok();
    }

    fn start_link_token(
        &mut self,
        attempt: Attempt,
        input: Option<(InputContext, Option<ObjectId>)>,
    ) -> bool {
        if !self.can_request_token() {
            return false;
        }
        let (seat, serial, source_surface) = match input {
            Some((ctx, source_obj)) => {
                if let Some(seat) = self.ensure_seat(ctx.seat) {
                    let surface = source_obj
                        .and_then(|id| WlSurface::from_id(&self.conn, id).ok())
                        .unwrap_or_else(|| self.surface.clone());
                    (Some(seat), Some(ctx.serial), surface)
                } else {
                    // Seat was removed before binding: never pass a stale serial.
                    (None, None, self.surface.clone())
                }
            }
            None => (None, None, self.surface.clone()),
        };
        let mut wire = TokenWire {
            conn: &self.conn,
            queue: &mut self.queue,
            state: &mut self.state,
            activation: &self.activation,
            owner: TokenOwner::ExternalLink(attempt),
            seat: seat.as_ref(),
            source_surface: &source_surface,
            token: None,
        };
        // Omit set_app_id for external handlers: we do not know the target browser's app_id.
        let started = begin_token_request(&mut wire, serial, None);
        let token = wire.token.take();
        drop(wire);
        if !started {
            if self.conn.backend().last_error().as_ref().is_some_and(is_fatal_wayland_error) {
                self.dead = true;
            }
            return false;
        }
        if let Some(tok) = token {
            self.pending_link_tokens.push((attempt, tok));
            true
        } else {
            false
        }
    }

    fn apply_link_effects(
        &mut self,
        effects: Vec<ExternalLinkEffect<ExternalLaunch>>,
        mut input: Option<(InputContext, Option<ObjectId>)>,
        ready: &mut Vec<(ExternalLaunch, Option<String>)>,
    ) {
        for effect in effects {
            match effect {
                ExternalLinkEffect::RequestToken { attempt } => {
                    if !self.start_link_token(attempt, input.take()) {
                        let fallback = self.link_queue.step(ExternalLinkEvent::TokenStartFailed { attempt });
                        self.apply_link_effects(fallback, None, ready);
                    }
                }
                ExternalLinkEffect::DestroyToken { attempt } => {
                    self.destroy_link_token(attempt);
                }
                ExternalLinkEffect::Launch { link, token } => {
                    ready.push((link, token));
                }
            }
        }
    }

    /// Starts a non-blocking `xdg_activation_v1` token request for opening an external link, or
    /// returns the link immediately with `None` if async token acquisition is unavailable.
    pub fn request_external_link(
        &mut self,
        link: ExternalLaunch,
        input: Option<(InputContext, Option<ObjectId>)>,
        allow_async_token: bool,
        now: Instant,
    ) -> Vec<(ExternalLaunch, Option<String>)> {
        self.drain_events();
        let can_request_token = allow_async_token && self.can_request_token();
        let effects = self.link_queue.step(ExternalLinkEvent::Enqueue {
            link,
            can_request_token,
            now,
        });
        let mut ready = Vec::new();
        self.apply_link_effects(effects, input, &mut ready);
        ready
    }

    /// Dispatches already-read events without blocking and ticks any pending external-link
    /// deadlines, returning links ready to launch (with their token or `None` on fallback).
    pub fn poll_external_links(&mut self, now: Instant) -> Vec<(ExternalLaunch, Option<String>)> {
        if !self.link_queue.has_pending() {
            return Vec::new();
        }
        self.drain_events();
        let mut ready = Vec::new();
        let completed = std::mem::take(&mut self.state.completed_links);
        for (attempt, token) in completed {
            let effects = self.link_queue.step(ExternalLinkEvent::TokenDone { attempt, token });
            self.apply_link_effects(effects, None, &mut ready);
        }
        if !self.link_queue.has_pending() {
            return ready;
        }
        if !self.is_dead() {
            let flush_err = self.queue.flush().err();
            if is_fatal_error(flush_err.as_ref(), self.conn.backend().last_error().as_ref()) {
                self.dead = true;
            }
        } else {
            self.dead = true;
        }
        let effects = if !self.can_request_token() {
            self.link_queue.step(ExternalLinkEvent::FlushAll)
        } else {
            self.link_queue.step(ExternalLinkEvent::Tick { now })
        };
        self.apply_link_effects(effects, None, &mut ready);
        ready
    }

    /// Drains any already-delivered external-link tokens, then destroys every remaining unanswered
    /// `xdg_activation_token_v1` proxy and returns all remaining links for immediate launch
    /// without a token.
    pub fn flush_external_links(&mut self) -> Vec<(ExternalLaunch, Option<String>)> {
        if !self.link_queue.has_pending() {
            return Vec::new();
        }
        self.drain_events();
        let mut ready = Vec::new();
        let completed = std::mem::take(&mut self.state.completed_links);
        for (attempt, token) in completed {
            let effects = self.link_queue.step(ExternalLinkEvent::TokenDone { attempt, token });
            self.apply_link_effects(effects, None, &mut ready);
        }
        if self.link_queue.has_pending() {
            let effects = self.link_queue.step(ExternalLinkEvent::FlushAll);
            self.apply_link_effects(effects, None, &mut ready);
        }
        ready
    }
}
