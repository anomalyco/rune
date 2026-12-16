//! Native panel presentation: prewarm, sharing, and fenced fades. `Presence` decides; this
//! carries out what it asks of AppKit.

use std::{cell::Cell, rc::Rc, time::Duration};
use rune_objc::app_kit::{NSAnimationContext, NSPanel};
use rune_objc::{BOOL, RcBlock, Retained, from_objc_bool, msg_send};
use crate::machine::{Attempt, Effects};
use super::{Panel, set_sharing};
use super::presence::{Effect, Event, Presence};

// TODO(rune-objc): Remove once `Panel::panel` in `platform/macos.rs` uses `rune_objc::Retained<NSPanel>`.
#[allow(unsafe_code)]
fn retain_objc2_panel(panel: &objc2_app_kit::NSPanel) -> Retained<NSPanel> {
    let raw = std::ptr::from_ref(panel).cast_mut().cast::<NSPanel>();
    // SAFETY: `panel` is a live `NSPanel`; `retain_raw` adds a balanced `+1` retain count.
    unsafe { Retained::retain_raw(raw) }.expect("live NSPanel pointer was null")
}

pub(crate) struct Prewarm {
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

#[allow(unsafe_code)]
fn carry_out(panel: &Retained<NSPanel>, presence: &Rc<Cell<Presence>>, effects: Effects<Effect>) {
    for effect in effects {
        match effect {
            Effect::SetSharing(exclude) => {
                // TODO(rune-objc): Drop cast once `super::set_sharing` takes `&rune_objc::app_kit::NSWindow`.
                // SAFETY: `NSPanel` inherits from `NSWindow`; both wrappers are align-1 opaque ZSTs.
                let win = unsafe { &*panel.as_ptr().cast::<objc2_app_kit::NSWindow>() };
                set_sharing(win, exclude);
            }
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
/// activation-policy change (its Dock icon shown or hidden) can leave the window server
/// tying the panel to one Space while AppKit still reports the old mask, and setting the
/// same mask again changes nothing. Clearing to `Default` and restoring the mask forces
/// the window server to apply it again, ordering out first if the panel is still shown on
/// another Space.
///
/// For `MoveToActiveSpace` panels (launchers), a panel still shown on another Space orders
/// out first so `OrderIn` (`orderFrontRegardless`) moves it onto the active Space; an
/// already hidden panel needs no mask reset.
#[allow(unsafe_code)]
fn rejoin_spaces(panel: &NSPanel) {
    use crate::window::spec::{RejoinAction, rejoin_spaces_action, sanitize_collection_behavior};
    use rune_objc::app_kit::NSWindowCollectionBehavior as Behavior;
    let behavior = panel.collection_behavior();
    // SAFETY: `panel` is a live `NSPanel` on the main thread; `isOnActiveSpace` returns `BOOL`.
    let on_active: BOOL = unsafe { msg_send![panel, isOnActiveSpace] };
    let on_active = from_objc_bool(on_active);
    match rejoin_spaces_action(behavior.0, panel.is_visible(), on_active) {
        RejoinAction::None => {}
        RejoinAction::OrderOut => panel.order_out(None),
        RejoinAction::ResetAllSpaces { order_out } => {
            if order_out { panel.order_out(None); }
            let sanitized = Behavior(sanitize_collection_behavior(behavior.0));
            panel.set_collection_behavior(Behavior::Default);
            panel.set_collection_behavior(sanitized);
        }
    }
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
        let panel = retain_objc2_panel(&self.panel);
        carry_out(&panel, &self.presence, effects);
    }

    pub fn prewarm(&self) -> Prewarm {
        debug_assert!(self.options.prewarm);
        let effects = step(&self.presence, Event::PrewarmBegins);
        let panel = retain_objc2_panel(&self.panel);
        carry_out(&panel, &self.presence, effects);
        Prewarm { presence: self.presence.clone(), panel }
    }

    /// Hides the panel, fading its alpha out over `fade` (instantly when zero). Input stops at
    /// once; `show` restores hit-testing through `pointer.observe`.
    pub fn hide(&self, fade: Duration) {
        let effects = step(&self.presence, Event::Hide { fade });
        self.stop_pointer();
        let panel = retain_objc2_panel(&self.panel);
        carry_out(&panel, &self.presence, effects);
    }

    /// `sharingType` none while shown, or read-only so recorders see the panel again. Hidden,
    /// the panel stays read-only and the request applies at its next show.
    pub fn set_capture_exclusion(&self, exclude: bool) -> crate::OverlaySupport {
        let effects = step(&self.presence, Event::Request { exclude });
        let panel = retain_objc2_panel(&self.panel);
        carry_out(&panel, &self.presence, effects);
        self.capture_exclusion()
    }
}
