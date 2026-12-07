//! Lazy per-window binding wrapper around [`Activator`].

use std::time::Duration;

use wayland_backend::client::ObjectId;
use winit::window::Window;

use crate::open_url::Link;
use crate::platform::wayland::activation::InputContext;
use crate::time::Instant;

use super::{Activator, Outcome};

/// Per-window Wayland `xdg_activation_v1` slot: unbound until first activation, then either
/// bound or marked unavailable so compositors without `xdg_activation_v1` never repeat roundtrips.
#[derive(Default)]
pub(crate) enum ActivatorSlot {
    #[default]
    Unbound,
    Ready(Box<Activator>),
    Unavailable,
}

impl ActivatorSlot {
    fn ensure(&mut self, window: &Window) -> Option<&mut Activator> {
        if matches!(self, Self::Unbound) {
            *self = match Activator::new(window) {
                Some(activator) => Self::Ready(Box::new(activator)),
                None => Self::Unavailable,
            };
        }
        match self {
            Self::Ready(activator) => Some(activator),
            Self::Unbound | Self::Unavailable => None,
        }
    }

    pub(crate) fn request_activation(
        &mut self,
        window: &Window,
        token: Option<String>,
        input: Option<(InputContext, Option<ObjectId>)>,
        app_id: Option<&str>,
        allow_async_token: bool,
        now: Instant,
    ) -> Outcome {
        let no_explicit_token = token.is_none();
        let Some(activator) = self.ensure(window) else {
            return if no_explicit_token { Outcome::RequestAttention } else { Outcome::Handled };
        };
        activator.request_activation(token, input, app_id, allow_async_token, now)
    }

    pub(crate) fn request_external_link(
        &mut self,
        window: &Window,
        link: Link,
        input: Option<(InputContext, Option<ObjectId>)>,
        allow_async_token: bool,
        now: Instant,
    ) -> Vec<(Link, Option<String>)> {
        if !allow_async_token {
            return vec![(link, None)];
        }
        let Some(activator) = self.ensure(window) else {
            return vec![(link, None)];
        };
        activator.request_external_link(link, input, allow_async_token, now)
    }

    pub(crate) fn request_flash(&mut self, window: &Window, wait: Duration, now: Instant) -> bool {
        let Some(activator) = self.ensure(window) else {
            return false;
        };
        activator.request_flash(wait, now)
    }

    pub(crate) fn poll(&mut self, now: Instant) -> Outcome {
        match self {
            Self::Ready(activator) => activator.poll(now),
            Self::Unbound | Self::Unavailable => Outcome::Handled,
        }
    }

    pub(crate) fn poll_external_links(&mut self, now: Instant) -> Vec<(Link, Option<String>)> {
        match self {
            Self::Ready(activator) => activator.poll_external_links(now),
            Self::Unbound | Self::Unavailable => Vec::new(),
        }
    }

    pub(crate) fn poll_flash(&mut self, now: Instant) {
        if let Self::Ready(activator) = self {
            activator.poll_flash(now);
        }
    }

    pub(crate) fn flush_external_links(&mut self) -> Vec<(Link, Option<String>)> {
        match self {
            Self::Ready(activator) => activator.flush_external_links(),
            Self::Unbound | Self::Unavailable => Vec::new(),
        }
    }

    pub(crate) fn cancel(&mut self) {
        if let Self::Ready(activator) = self {
            activator.cancel();
        }
    }

    pub(crate) fn cancel_flash(&mut self) {
        if let Self::Ready(activator) = self {
            activator.cancel_flash();
        }
    }

    pub(crate) fn note_flash_shown(&mut self) {
        if let Self::Ready(activator) = self {
            activator.note_flash_shown();
        }
    }

    pub(crate) fn flash_blocks_close(&self) -> bool {
        matches!(self, Self::Ready(activator) if activator.flash_blocks_close())
    }

    pub(crate) fn needs_wake_on_read(&self) -> bool {
        matches!(self, Self::Ready(activator) if activator.needs_wake_on_read())
    }

    pub(crate) fn has_pending_events(&self) -> bool {
        matches!(self, Self::Ready(activator) if activator.has_pending_events())
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Ready(activator) => activator.deadline(),
            Self::Unbound | Self::Unavailable => None,
        }
    }
}