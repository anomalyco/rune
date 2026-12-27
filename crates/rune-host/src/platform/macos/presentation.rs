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
            Effect::RejoinSpaces => rejoin_spaces(panel),
            Effect::OrderIn { clear_alpha } => if !panel.is_visible() {
                if clear_alpha { panel.set_alpha_value(0.0); }
                panel.order_front_regardless();
            },
            Effect::OrderOut => panel.order_out(None),
            Effect::SetAlpha(alpha) => panel.set_alpha_value(alpha),
            Effect::IgnoreMouse => panel.set_ignores_mouse_events(true),
            Effect::DrawOccluded(on) => presence.set(presence.get().with_draws_occluded(on)),
            Effect::Fade { alpha, over } => fade(panel, presence, alpha, over),
            Effect::ResignKey => panel.resign_key_window(),
        }
    }
}

/// Ensures a panel lands on the active Space before it orders in.
///
/// For `CanJoinAllSpaces` panels (overlays and non-launcher floating panels), an
/// activation-policy or full-screen transition can leave the window server tying the panel
/// to one Space while AppKit still reports the old mask, and setting the same mask again
/// changes nothing. Clearing to `Default`, flushing the Core Animation transaction so the
/// window server applies `Default` before the restored mask, and restoring the mask forces
/// the window server to re-add the panel to every Space (ordering out first if the panel is
/// still shown on another Space). Visible panels already on the active Space skip the reset.
///
/// For `MoveToActiveSpace` panels (launchers), a panel still shown on another Space orders
/// out first so `OrderIn` (`orderFrontRegardless`) moves it onto the active Space; an
/// already hidden panel needs no mask reset.
fn apply_rejoin_action(panel: &NSPanel, behavior: usize, action: crate::window::spec::RejoinAction) {
    use crate::window::spec::{RejoinAction, sanitize_collection_behavior};
    use rune_objc::app_kit::NSWindowCollectionBehavior as Behavior;
    match action {
        RejoinAction::None => {}
        RejoinAction::OrderOut => panel.order_out(None),
        RejoinAction::ResetAllSpaces { order_out } => {
            if order_out { panel.order_out(None); }
            let sanitized = Behavior(sanitize_collection_behavior(behavior));
            panel.set_collection_behavior(Behavior::Default);
            super::flush_present_transaction();
            panel.set_collection_behavior(sanitized);
        }
    }
}

fn rejoin_spaces(panel: &NSPanel) {
    use crate::window::spec::rejoin_spaces_action;
    let behavior = panel.collection_behavior().0;
    let action = rejoin_spaces_action(behavior, panel.is_visible(), panel.is_on_active_space());
    apply_rejoin_action(panel, behavior, action);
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

    /// Whether this panel's live `NSWindow.collectionBehavior` includes `CanJoinAllSpaces`.
    pub fn joins_all_spaces(&self) -> bool {
        crate::window::spec::panel_joins_all_spaces(self.panel.collection_behavior().0)
    }

    /// Ensures an already-shown panel is back on the active Space (for `show()` called while
    /// visible). Returns `true` when the panel was rejoined and ordered back in.
    ///
    /// Healthy panels (including those mid-`FadingIn` on the active Space) return `false` without
    /// touching their fade; `self.show(Duration::ZERO)` runs only when the panel is actually
    /// stranded off the active Space, ending any interrupted fade-in cleanly under a new fence.
    pub fn rejoin_shown(&self) -> bool {
        use crate::window::spec::{RejoinAction, rejoin_spaces_action};
        if !self.presence.get().visible() { return false; }
        let behavior = self.panel.collection_behavior().0;
        if rejoin_spaces_action(behavior, self.panel.is_visible(), self.panel.is_on_active_space()) == RejoinAction::None {
            return false;
        }
        self.show(Duration::ZERO);
        true
    }

    /// Restores Space membership for an already-shown `CanJoinAllSpaces` panel left off the
    /// active Space after an active-Space change. Returns `true` when rejoined.
    ///
    /// Like [`Self::rejoin_shown`], `self.show(Duration::ZERO)` runs only when the panel is
    /// stranded off the active Space so healthy panels and active fades are untouched.
    pub fn rejoin_on_active_space_change(&self) -> bool {
        use crate::window::spec::{RejoinAction, active_space_rejoin_action};
        if !self.presence.get().visible() { return false; }
        let behavior = self.panel.collection_behavior().0;
        if active_space_rejoin_action(behavior, self.panel.is_visible(), self.panel.is_on_active_space()) == RejoinAction::None {
            return false;
        }
        self.show(Duration::ZERO);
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
