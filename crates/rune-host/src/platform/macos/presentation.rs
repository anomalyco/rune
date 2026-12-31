//! Native panel presentation: prewarm, sharing, and fenced fades. `Presence` decides; this
//! carries out what it asks of AppKit.

use std::{cell::Cell, rc::Rc, time::Duration};
use rune_objc::app_kit::{NSAnimationContext, NSPanel};
use rune_objc::{RcBlock, Retained};
use crate::machine::{Attempt, Effects};
use super::{Panel, set_sharing};
use super::presence::{Effect, Event, Presence};

#[doc(hidden)] pub struct Prewarm {
    presence: Rc<Cell<Presence>>,
    panel: Retained<NSPanel>,
}
impl Drop for Prewarm {
    fn drop(&mut self) {
        let effects = step(&self.presence, Event::PrewarmEnds);
        carry_out(&self.panel, &self.presence, effects);
    }
}

/// Copied out and back, so nothing is held while AppKit runs: a fade's completion can step it
/// from inside `carry_out`.
fn step(presence: &Cell<Presence>, event: Event) -> Effects<Effect> {
    let mut now = presence.get();
    let effects = now.step(event);
    presence.set(now);
    effects
}

fn carry_out(panel: &Retained<NSPanel>, presence: &Rc<Cell<Presence>>, effects: Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::SetSharing(exclude) => set_sharing(panel, exclude),
            Effect::RejoinSpaces => { rejoin_spaces(panel); }
            Effect::OrderIn { clear_alpha } => if !panel.is_visible() {
                if clear_alpha { panel.set_alpha_value(0.0); }
                panel.order_front_regardless();
            },
            Effect::OrderOut => panel.order_out(None),
            Effect::SetAlpha(alpha) => panel.set_alpha_value(alpha),
            Effect::IgnoreMouse => {
                let _ = rune_transfer::drag_out::macos::hold_mouse_passthrough(panel, true);
                panel.set_ignores_mouse_events(true);
            }
            Effect::DrawOccluded(on) => presence.set(presence.get().with_draws_occluded(on)),
            Effect::Fade { alpha, over } => fade(panel, presence, alpha, over),
            Effect::ResignKey => panel.resign_key_window(),
        }
    }
}

/// Ensures a panel lands on the active Space before it orders in.
///
/// For `CanJoinAllSpaces` panels (overlays and non-launcher floating panels), an
/// activation-policy change (its Dock icon shown or hidden) can leave the window server
/// tying the panel to one Space while AppKit still reports the old mask, and setting the
/// same mask again changes nothing. Clearing to `Default`, flushing the Core Animation
/// transaction so the window server does not coalesce both writes into a no-op, and restoring
/// the mask forces the window server to apply it again, ordering out first if the panel is
/// still shown on another Space.
///
/// For `MoveToActiveSpace` panels (launchers), a panel still shown on another Space orders
/// out first so `OrderIn` (`orderFrontRegardless`) moves it onto the active Space; an
/// already hidden panel needs no mask reset.
///
/// Returns `true` when any rejoin step ran.
fn rejoin_spaces(panel: &NSPanel) -> bool {
    use crate::window::spec::options::{
        RejoinStep, rejoin_spaces_action, rejoin_spaces_steps, sanitize_collection_behavior,
    };
    use rune_objc::app_kit::NSWindowCollectionBehavior as Behavior;
    // An attached child panel inherits its parent window's Space; ordering it out here would
    // break the parent-child link and flicker.
    if panel.parent_window().is_some() {
        return false;
    }
    let behavior = panel.collection_behavior();
    let action = rejoin_spaces_action(behavior.0, panel.is_visible(), panel.is_on_active_space());
    let steps = rejoin_spaces_steps(action);
    if steps.is_empty() {
        return false;
    }
    for &step in steps {
        match step {
            RejoinStep::OrderOut => panel.order_out(None),
            RejoinStep::ClearBehavior => panel.set_collection_behavior(Behavior::Default),
            RejoinStep::FlushTransaction => super::flush_present_transaction(),
            RejoinStep::RestoreBehavior => {
                panel.set_collection_behavior(Behavior(sanitize_collection_behavior(behavior.0)));
            }
        }
    }
    true
}

/// Animates the panel's alpha to `alpha`, replacing any fade in flight. Over a length, its
/// completion reports back under the fence; with none, it lands at once.
#[allow(unsafe_code)]
fn fade(panel: &Retained<NSPanel>, presence: &Rc<Cell<Presence>>, alpha: f64, over: Option<(Duration, Attempt)>) {
    NSAnimationContext::begin_grouping();
    let current = NSAnimationContext::current_context();
    current.set_duration(over.map_or(0.0, |(length, _)| length.as_secs_f64()));
    if let Some((_, fence)) = over {
        let (panel, presence) = (panel.clone(), presence.clone());
        let done = RcBlock::new(move || {
            let effects = step(&presence, Event::FadeEnded { fence });
            carry_out(&panel, &presence, effects);
        });
        // SAFETY: AppKit invokes main-thread `NSAnimationContext` completion handlers on the main
        // thread; `done` owns a `Retained<NSPanel>` and `Rc<Cell<Presence>>` (both `'static`).
        unsafe { current.set_completion_handler(Some(&*done)) };
    }
    panel.animator().set_alpha_value(alpha);
    NSAnimationContext::end_grouping();
    if over.is_none() { panel.set_alpha_value(alpha); }
}

impl Panel {
    /// Reveals the panel, fading its alpha in over `fade` (instantly when zero).
    pub fn show(&self, fade: Duration) {
        self.keep_view();
        let effects = step(&self.presence, Event::Show { fade });
        self.refresh_monitors();
        self.pointer.observe(&self.panel, self.wake.as_ref());
        carry_out(&self.panel, &self.presence, effects);
    }

    /// Re-applies Space membership and orders the panel back in when a shown panel is no longer
    /// on the active Space. Returns `true` when the panel was rejoined; does nothing when the
    /// panel is hidden, already visible on the active Space, or pinned to a single Space.
    pub fn rejoin_if_stranded(&self) -> bool {
        if !self.presence.get().visible() || !rejoin_spaces(&self.panel) {
            return false;
        }
        if !self.panel.is_visible() {
            self.panel.order_front_regardless();
        }
        true
    }

    pub fn prewarm(&self) -> Prewarm {
        debug_assert!(self.options.prewarm);
        let was_visible = self.panel.is_visible();
        let effects = step(&self.presence, Event::PrewarmBegins);
        carry_out(&self.panel, &self.presence, effects);
        // Commit the alpha-zero order-in before `nextDrawable` runs so a hidden frame queued after
        // `order_out` (such as closing a launcher panel) does not stall for the 1 s drawable
        // timeout waiting on an uncommitted Core Animation transaction.
        if !was_visible && self.panel.is_visible() {
            super::flush_present_transaction();
        }
        Prewarm { presence: self.presence.clone(), panel: self.panel.clone() }
    }

    /// Hides the panel, fading its alpha out over `fade` (instantly when zero). Input stops at
    /// once; `show` restores hit-testing through `pointer.observe`.
    pub fn hide(&self, fade: Duration) {
        let effects = step(&self.presence, Event::Hide { fade });
        self.stop_pointer();
        carry_out(&self.panel, &self.presence, effects);
    }

    /// `sharingType` none while shown, or read-only so recorders see the panel again. Hidden,
    /// the panel stays read-only and the request applies at its next show.
    pub fn set_capture_exclusion(&self, exclude: bool) -> crate::OverlaySupport {
        let effects = step(&self.presence, Event::Request { exclude });
        carry_out(&self.panel, &self.presence, effects);
        self.capture_exclusion()
    }
}
