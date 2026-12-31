//! Lazy per-window binding wrapper around [`Activator`].

use std::time::Duration;

use rune_wayland::backend::ObjectId;
use rune_wayland::Connection;
use rune_wayland::protocol::wl_surface::WlSurface;
use winit::window::Window;

use crate::platform::wayland::activation::InputContext;
use crate::platform::wayland::flash::Latch;
use crate::time::Instant;

use super::bind::{BindPoll, PendingBind, wayland_connection_from_window};
use super::{Activator, ExternalLaunch, Outcome};

/// Per-window Wayland `xdg_activation_v1` slot: unbound until first use, bound asynchronously on
/// `flash(true)` so initial registry discovery stays inside `flash_wait`, then either ready or
/// marked unavailable so compositors without `xdg_activation_v1` never repeat roundtrips.
#[derive(Default)]
#[doc(hidden)] pub enum ActivatorSlot {
    #[default]
    Unbound,
    /// Unbound after an earlier `flash(true)` registry-discovery wait timed out, preserving the
    /// per-window timeout latch until a later request completes or the window is shown again.
    UnboundTimedOut,
    /// Non-blocking `wl_display.get_registry` + `wl_display.sync` discovery in flight for a
    /// bounded `flash(true)` request.
    Binding(Box<PendingBind>),
    Ready(Box<Activator>),
    Unavailable,
}

impl ActivatorSlot {
    const fn unbound_for(latch: Latch) -> Self {
        match latch {
            Latch::Ready => Self::Unbound,
            Latch::TimedOut => Self::UnboundTimedOut,
        }
    }

    fn poll_binding(&mut self, now: Instant, dispatch_flash: bool) {
        if !matches!(self, Self::Binding(_)) {
            return;
        }
        let Self::Binding(pending) = std::mem::replace(self, Self::Unbound) else {
            return;
        };
        *self = match pending.poll(now, dispatch_flash) {
            BindPoll::StillBinding(p) => Self::Binding(Box::new(p)),
            BindPoll::Ready(activator) => Self::Ready(activator),
            BindPoll::Unavailable => Self::Unavailable,
            BindPoll::Aborted(latch) => Self::unbound_for(latch),
        };
    }

    fn ensure(&mut self, window: &Window, now: Instant) -> Option<&mut Activator> {
        self.poll_binding(now, true);
        if matches!(self, Self::Unbound | Self::UnboundTimedOut) {
            let latch = if matches!(self, Self::UnboundTimedOut) {
                Latch::TimedOut
            } else {
                Latch::Ready
            };
            *self = match Activator::new(window) {
                Some(mut activator) => {
                    activator.set_flash_latch(latch);
                    Self::Ready(Box::new(activator))
                }
                None => Self::Unavailable,
            };
        }
        match self {
            Self::Ready(activator) => Some(activator),
            Self::Unbound | Self::UnboundTimedOut | Self::Binding(_) | Self::Unavailable => None,
        }
    }

    #[doc(hidden)] pub fn request_activation(
        &mut self,
        window: &Window,
        token: Option<String>,
        input: Option<(InputContext, Option<ObjectId>)>,
        app_id: Option<&str>,
        allow_async_token: bool,
        now: Instant,
    ) -> Outcome {
        let no_explicit_token = token.is_none();
        let Some(activator) = self.ensure(window, now) else {
            return if no_explicit_token { Outcome::RequestAttention } else { Outcome::Handled };
        };
        activator.request_activation(token, input, app_id, allow_async_token, now)
    }

    #[doc(hidden)] pub fn request_external_link(
        &mut self,
        window: &Window,
        link: ExternalLaunch,
        input: Option<(InputContext, Option<ObjectId>)>,
        allow_async_token: bool,
        now: Instant,
    ) -> Vec<(ExternalLaunch, Option<String>)> {
        if !allow_async_token {
            return vec![(link, None)];
        }
        let Some(activator) = self.ensure(window, now) else {
            return vec![(link, None)];
        };
        activator.request_external_link(link, input, allow_async_token, now)
    }

    fn request_flash_with(
        &mut self,
        owned: bool,
        wait: Duration,
        now: Instant,
        connect: impl FnOnce() -> Option<(Connection, WlSurface)>,
    ) -> bool {
        self.poll_binding(now, false);
        match self {
            Self::Unavailable => false,
            Self::Ready(activator) => activator.request_flash(wait, now),
            Self::Binding(pending) => match pending.restart_flash(wait, now) {
                Ok(blocks) => blocks,
                Err(latch) => {
                    *self = Self::unbound_for(latch);
                    false
                }
            },
            Self::Unbound | Self::UnboundTimedOut => {
                if wait.is_zero() {
                    return false;
                }
                let latch = if matches!(self, Self::UnboundTimedOut) {
                    Latch::TimedOut
                } else {
                    Latch::Ready
                };
                let Some((conn, surface)) = connect() else {
                    *self = Self::Unavailable;
                    return false;
                };
                match PendingBind::start(conn, surface, owned, wait, now, latch) {
                    Some(pending) => {
                        let blocks = pending.flash_blocks_close();
                        *self = Self::Binding(Box::new(pending));
                        blocks
                    }
                    None => {
                        *self = Self::Unavailable;
                        false
                    }
                }
            }
        }
    }

    #[doc(hidden)] pub fn request_flash(&mut self, window: &Window, wait: Duration, now: Instant) -> bool {
        self.request_flash_with(true, wait, now, || wayland_connection_from_window(window))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn request_flash_from_connection(
        &mut self,
        conn: Connection,
        surface: WlSurface,
        wait: Duration,
        now: Instant,
    ) -> bool {
        self.request_flash_with(false, wait, now, || Some((conn, surface)))
    }

    #[doc(hidden)] pub fn poll(&mut self, now: Instant) -> Outcome {
        match self {
            Self::Ready(activator) => activator.poll(now),
            Self::Unbound | Self::UnboundTimedOut | Self::Binding(_) | Self::Unavailable => {
                Outcome::Handled
            }
        }
    }

    #[doc(hidden)] pub fn poll_external_links(&mut self, now: Instant) -> Vec<(ExternalLaunch, Option<String>)> {
        match self {
            Self::Ready(activator) => activator.poll_external_links(now),
            Self::Unbound | Self::UnboundTimedOut | Self::Binding(_) | Self::Unavailable => {
                Vec::new()
            }
        }
    }

    #[doc(hidden)] pub fn poll_flash(&mut self, now: Instant) {
        match self {
            Self::Ready(activator) => activator.poll_flash(now),
            Self::Binding(_) => self.poll_binding(now, true),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => {}
        }
    }

    #[doc(hidden)] pub fn flush_external_links(&mut self) -> Vec<(ExternalLaunch, Option<String>)> {
        match self {
            Self::Ready(activator) => activator.flush_external_links(),
            Self::Unbound | Self::UnboundTimedOut | Self::Binding(_) | Self::Unavailable => {
                Vec::new()
            }
        }
    }

    #[doc(hidden)] pub fn cancel(&mut self) {
        match self {
            Self::Ready(activator) => activator.cancel(),
            Self::Binding(_) => self.cancel_flash(),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => {}
        }
    }

    #[doc(hidden)] pub fn cancel_flash(&mut self) {
        match self {
            Self::Ready(activator) => activator.cancel_flash(),
            Self::Binding(_) => {
                if let Self::Binding(pending) = std::mem::replace(self, Self::Unbound) {
                    *self = Self::unbound_for(pending.cancel());
                }
            }
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => {}
        }
    }

    #[doc(hidden)] pub fn note_flash_shown(&mut self) {
        match self {
            Self::Ready(activator) => activator.note_flash_shown(),
            Self::Binding(pending) => pending.note_flash_shown(),
            Self::UnboundTimedOut => *self = Self::Unbound,
            Self::Unbound | Self::Unavailable => {}
        }
    }

    #[doc(hidden)] pub fn flash_blocks_close(&self) -> bool {
        match self {
            Self::Ready(activator) => activator.flash_blocks_close(),
            Self::Binding(pending) => pending.flash_blocks_close(),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => false,
        }
    }

    #[doc(hidden)] pub fn needs_wake_on_read(&self) -> bool {
        match self {
            Self::Ready(activator) => activator.needs_wake_on_read(),
            Self::Binding(pending) => pending.needs_wake_on_read(),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => false,
        }
    }

    #[doc(hidden)] pub fn has_pending_events(&self) -> bool {
        match self {
            Self::Ready(activator) => activator.has_pending_events(),
            Self::Binding(pending) => pending.has_pending_events(),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => false,
        }
    }

    #[doc(hidden)] pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Ready(activator) => activator.deadline(),
            Self::Binding(pending) => pending.deadline(),
            Self::Unbound | Self::UnboundTimedOut | Self::Unavailable => None,
        }
    }
}