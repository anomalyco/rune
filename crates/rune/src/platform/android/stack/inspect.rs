#![forbid(unsafe_code)]

//! [`MobileInspectHost`] adapter exposing Android's in-activity [`PageStack`] to the shared
//! `--inspect-socket` v2 coordinator ([`crate::tooling::inspect_socket::mobile::MobileInspectBridge`]).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::runtime::{AppDriver, RuntimeCore};
use crate::tooling::inspect_socket::mobile::{MobileInspectHost, MobileWindowSummary};
use crate::tooling::inspect_socket::query::AppearancePatch;

use super::PageStack;

/// Ephemeral adapter borrowing [`PageStack`] during one Android UI-thread inspect pump.
pub(crate) struct PageStackInspect<'a> {
    pub(crate) stack: &'a mut PageStack,
    pub(crate) redraw_requested: bool,
}

impl<'a> PageStackInspect<'a> {
    pub(crate) fn new(stack: &'a mut PageStack) -> Self {
        Self {
            stack,
            redraw_requested: false,
        }
    }

    fn slot_for_key(&self, key: &str) -> Option<usize> {
        self.stack
            .slots
            .iter()
            .position(|slot| slot.as_deref().is_some_and(|p| p.key() == key))
    }

    fn slot_is_shown(&self, slot: usize) -> bool {
        self.stack.visible_stack.last().copied() == Some(slot)
    }

    fn slot_is_idle(&self, slot: usize) -> bool {
        let Some(page) = self.stack.slots.get(slot).and_then(Option::as_deref) else {
            return false;
        };
        let presented = page.presented_counter().load(Ordering::Acquire);
        let Some(rt) = page.inspect_rt() else {
            return false;
        };
        presented > 0
            && !rt.animating
            && !rt.stale()
            && !rt.has_pending_input()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_after_presented()
    }
}

impl MobileInspectHost for PageStackInspect<'_> {
    fn windows(&self) -> Vec<MobileWindowSummary> {
        let mut out = Vec::with_capacity(self.stack.slots.len());
        // Report top visible page first so it acts as the default window when none is named.
        let top_slot = self.stack.visible_stack.last().copied();
        if let Some(slot) = top_slot
            && let Some(page) = self.stack.slots.get(slot).and_then(Option::as_deref)
        {
            out.push(MobileWindowSummary {
                key: page.key().to_owned(),
                shown: true,
                presented_frame: page.presented_counter().load(Ordering::Acquire),
                idle: self.slot_is_idle(slot),
                input_denied: false,
            });
        }
        for (slot, page_opt) in self.stack.slots.iter().enumerate() {
            if Some(slot) == top_slot {
                continue;
            }
            let Some(page) = page_opt.as_deref() else {
                continue;
            };
            out.push(MobileWindowSummary {
                key: page.key().to_owned(),
                shown: false,
                presented_frame: page.presented_counter().load(Ordering::Acquire),
                idle: self.slot_is_idle(slot),
                input_denied: false,
            });
        }
        out
    }

    fn with_rt<R>(&self, key: &str, f: impl FnOnce(&RuntimeCore) -> R) -> Option<R> {
        let slot = self.slot_for_key(key)?;
        let page = self.stack.slots.get(slot)?.as_deref()?;
        Some(f(page.inspect_rt()?))
    }

    fn with_rt_driver<R>(
        &mut self,
        key: &str,
        f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
    ) -> Option<R> {
        let slot = self.slot_for_key(key)?;
        let env = self.stack.env.clone();
        let wake = self.stack.waker.clone();
        let page = self.stack.slots.get_mut(slot)?.as_mut()?;
        let mut cb = Some(f);
        let mut result = None;
        page.inspect_with_driver(env, &wake, &mut |rt, driver| {
            if let Some(func) = cb.take() {
                result = Some(func(rt, driver));
            }
        });
        drop(self.stack.pump());
        result
    }

    fn is_shown(&self, key: &str) -> bool {
        self.slot_for_key(key)
            .is_some_and(|slot| self.slot_is_shown(slot))
    }

    fn presented_frame(&self, key: &str) -> u64 {
        self.slot_for_key(key)
            .and_then(|slot| self.stack.slots.get(slot)?.as_deref())
            .map_or(0, |page| page.presented_counter().load(Ordering::Acquire))
    }

    fn is_idle(&self, key: &str) -> bool {
        self.slot_for_key(key)
            .is_some_and(|slot| self.slot_is_idle(slot))
    }

    fn apply_appearance(&mut self, key: &str, patch: AppearancePatch) -> bool {
        let Some(slot) = self.slot_for_key(key) else {
            return false;
        };
        if let Some(scheme) = patch.scheme {
            let color_scheme = scheme.to_color_scheme();
            if let Some(page) = self.stack.slots.get_mut(slot).and_then(Option::as_mut) {
                page.set_color_scheme(color_scheme, self.stack.env.dark);
            }
        }
        if let Some(reduced) = patch.prefer.reduce_motion {
            self.stack.set_reduced_motion(reduced);
        }
        if let Some(reduced) = patch.prefer.reduce_transparency {
            self.stack.set_reduced_transparency(reduced);
        }
        if let Some(increased) = patch.prefer.increase_contrast {
            self.stack.set_increased_contrast(increased);
        }
        if let Some(scale) = patch.text_scale {
            self.stack.set_text_scale(scale);
        }
        true
    }

    fn request_redraw(&mut self) {
        self.redraw_requested = true;
    }

    fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        for page in self.stack.slots.iter_mut().flatten() {
            page.cancel_frame_captures(error.clone());
        }
    }

    fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>> {
        let slot = self.slot_for_key(key)?;
        Some(self.stack.slots.get(slot)?.as_deref()?.presented_counter())
    }
}