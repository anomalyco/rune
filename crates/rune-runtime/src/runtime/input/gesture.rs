//! Routes the canvas input of `canvas_input.rs`: wheel deltas to `on_wheel` before scrolling,
//! pinch, rotation and smart magnify, extra mouse buttons to `on_press` and `on_drag`, and key
//! releases to `on_key_up`.
use super::*;
use crate::input::canvas_input::CanvasInput;
use crate::machine::Attempt;
use crate::runtime::scroll_x::WheelOwner;
use crate::{GesturePhase, MagnifyEvent, PointerButton, RotateEvent, WheelEvent};

#[doc(hidden)] pub mod wheel;

/// A trackpad gesture or extra mouse button press at a window point, queued for the handlers under it.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum Gesture {
    /// Handler-only two-finger touchscreen pan (`WheelEvent::touch == true`): never scrolls
    /// scroll views and never touches `WheelLock`.
    TouchWheel(WheelEvent),
    Magnify(MagnifyEvent),
    Rotate(RotateEvent),
    SmartMagnify(f32, f32),
    /// An extra mouse button (`Middle`, `Back`, `Forward`, `Other`) for [`El::on_button`]
    /// handlers; `released` records a same-frame middle release for deferred autoscroll fallback.
    Button { button: PointerButton, x: f32, y: f32, released: Option<(f32, f32)> },
}

impl Gesture {
    /// Prunes a queued phased gesture after a reentrant `cancel_pointer()`, preserving the first
    /// `Ended` for each channel still owning an unended `Began` (for example when both fingers
    /// lifted before frame dispatch) and redirecting it to that owner with `cancelled = true`.
    #[doc(hidden)] pub fn retain_after_cancel(&mut self, chain: &mut Vec<types::NodePath>, unended: Option<&mut capture::GestureOwners>) -> bool {
        let (channel, phase, cancelled) = match self {
            Self::TouchWheel(ev) => (PhasedChannel::TouchWheel, ev.phase, &mut ev.cancelled),
            Self::Rotate(ev) => (PhasedChannel::Rotate, ev.phase, &mut ev.cancelled),
            Self::Magnify(ev) if !ev.wheel => (PhasedChannel::Magnify, ev.phase, &mut ev.cancelled),
            Self::Magnify(_) | Self::SmartMagnify(..) | Self::Button { .. } => return true,
        };
        if phase != GesturePhase::Ended { return false; }
        if *cancelled && !chain.is_empty() { return true; }
        let Some(unended) = unended else { return false };
        let slot = match channel {
            PhasedChannel::Magnify => &mut unended.magnify,
            PhasedChannel::Rotate => &mut unended.rotate,
            PhasedChannel::TouchWheel => &mut unended.touch_wheel,
        };
        let capture::GestureOwner::Owned(owner) = std::mem::take(slot) else { return false };
        *cancelled = true;
        *chain = vec![owner];
        true
    }
}

/// Where a wheel delta's chain starts (`Runtime::chain_start`), when it was already found on the
/// way to scrolling, so one delta looks it up once.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub enum WheelStart {
    Unknown,
    At(Option<usize>),
}

/// Which phased canvas gesture channel owns a `GestureOwner` slot on `PointerState`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PhasedChannel {
    Magnify,
    Rotate,
    TouchWheel,
}

/// Effective phased-gesture state at queue time, taking already-queued actions on the same
/// channel into account ahead of `PointerState::gesture_owners`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum QueuedPhased {
    Idle,
    Active,
    Declined,
}

/// Snapshots `(tx.commit, tx.asked_motion)` before invoking a gesture handler so a declined
/// (`false`) handler calling `tx.instant()`, `tx.settle()`, or `tx.animated()` never leaks commit
/// motion into outer handlers or sibling commits.
fn begin_gesture_motion(tx: &mut Tx) -> (Commit, bool) {
    (tx.commit, std::mem::take(&mut tx.asked_motion))
}

/// Continuous direct-manipulation `Moved` gesture updates snap layout commits by default
/// (matching `on_drag` `Move`) while honouring explicit `Tx::animated()`. When a handler declines
/// (`took == false`), restores the prior `(tx.commit, tx.asked_motion)` snapshot verbatim.
fn finish_gesture_motion(tx: &mut Tx, took: bool, continuous_move: bool, prev: (Commit, bool)) {
    if !took {
        (tx.commit, tx.asked_motion) = prev;
        return;
    }
    if continuous_move && !tx.asked_motion {
        tx.commit = tx.commit.snap(true);
    }
    tx.asked_motion |= prev.1;
}

/// Points of pixel-precise Ctrl + wheel per unit of magnification, where a pinch arrives that way.
#[doc(hidden)] pub const PINCH_WHEEL: f32 = 200.0;
/// Zoom factor per vertical line-delta wheel notch with Ctrl held, matching Chromium's
/// `kTextSizeMultiplierRatio = 1.2` (`third_party/blink/common/page/page_zoom.cc`).
#[doc(hidden)] pub const PINCH_WHEEL_STEP: f32 = 1.2;

impl RuntimeCore {
    /// A wheel or trackpad scroll at window point (`ev.x`, `ev.y`), with its modifiers and
    /// phase. The innermost [`El::on_wheel`] handler there hears it first, bubbling through
    /// every ancestor past scroll views; what none takes scrolls as [`Self::wheel_xy`] does.
    pub fn wheel_event(&mut self, ev: WheelEvent) { self.wheel_event_with_source(ev, false, false); }
    #[doc(hidden)] pub fn wheel_event_with_source(&mut self, ev: WheelEvent, source_known: bool, sub_detent: bool) { self.observe_pointer_scroll(ev.x, ev.y, |rt| rt.wheel_event_inner(ev, source_known, sub_detent)); }
    fn wheel_event_inner(&mut self, ev: WheelEvent, source_known: bool, sub_detent: bool) {
        let (x, y) = self.locked_point(ev.x, ev.y);
        let time = ev.time.filter(|t| t.is_finite()).unwrap_or_else(|| self.event_time_for(ev.touch));
        let ev = { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev.time = Some(time); _ev };
        if ev.touch {
            self.touch_wheel_event_at(ev, (x, y));
            return;
        }
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if ev.phase == GesturePhase::Began && !self.ignores_explicit_host_momentum(ev) { self.wheel_began_with_momentum(ev.explicit_momentum()); }
        let moved = ev.dx != 0.0 || ev.dy != 0.0;
        if moved {
            self.dismiss_help_on_scroll();
            let now = self.now_clock();
            let pending = self.wheel_pending();
            let (dx, dy) = crate::runtime::scroll_x::shift_scroll_delta(ev);
            if self.scroll.wheel_delta(now, dx, dy, ev.mods, pending) { self.trackpad_lost(); }
        }
        // A notch or not is the run's to decide, not each delta's: when an active `Precise` run
        // overrides a mid-swipe notched event, clear `notch`, `ticks`, and `ticks_x` and mark `precise = true`
        // so downstream routing (`wheel_x_from_vertical` / `El::scroll_x_wheel`) keeps treating it
        // as part of the trackpad run.
        let ev = if moved {
            let notched = self.scroll.wheel_notched(self.now_clock(), ev.notch, source_known);
            if ev.notch && !notched {
                { let mut _ev = ev; _ev.notch = false; _ev.precise = true; _ev.ticks = None; _ev.ticks_x = None; _ev }
            } else {
                { let mut _ev = ev; _ev.notch = notched; _ev }
            }
        } else {
            ev
        };
        if moved || ev.phase != GesturePhase::Moved {
            let ev = { let mut _ev = ev; _ev.momentum = ev.explicit_momentum().unwrap_or_else(|| self.scroll.wheel_momentum()); _ev };
            let gesture = self.scroll.wheel_gesture();
            let phased = self.scroll.wheel_phased();
            if !(moved && self.dismiss_modal_on_wheel(gesture, ev, phased, sub_detent))
                && let Some(start) = self.offer_wheel(gesture, ev, sub_detent)
            {
                self.wheel_scroll_for(gesture, ev, phased, start, sub_detent);
            }
        }
        if ev.phase == GesturePhase::Ended {
            if ev.cancelled {
                self.wheel_cancelled();
            } else {
                self.wheel_ended();
            }
        }
    }

    #[doc(hidden)] pub fn modal_wheel_dismiss_target(
        &self,
        gesture: Attempt,
        ev: WheelEvent,
        phased: bool,
    ) -> Option<action::WheelRepostTarget> {
        if ev.momentum { return None; }
        let owner_allows = (matches!(self.scroll.wheel_owner(), WheelOwner::Unpicked { .. })
            && !(phased && self.scroll.wheel_forward_of(gesture).is_some()))
            || (!phased && matches!(self.scroll.wheel_owner(), WheelOwner::Vertical | WheelOwner::Horizontal(_)));
        if !owner_allows { return None; }
        if let Some(i) = self.modal_blocking_point(ev.x, ev.y)
            && self.tree.node(i).handlers.modal.as_ref().is_some_and(|m| m.wheel_outside && !m.wheel_through && m.dismiss.is_some())
        {
            Some(action::WheelRepostTarget::Modal { modal: self.tree.node(i).path.clone(), outer: self.outer_modal_path(i).map(Into::into) })
        } else if let Some(i) = self.chain_start(ev.x, ev.y)
            && self.tree.node(i).focus.get().is_some_and(|f| f.wheel_dismiss)
            && self.tree.node(i).handlers.get().is_some_and(|h| h.on_press.is_some())
            && !self.covered_by_overlay_above(i, ev.x, ev.y)
        {
            let outer = self.active_modal().map(|m| self.tree.node(m).path.clone());
            Some(action::WheelRepostTarget::Scrim { scrim: self.tree.node(i).path.clone(), outer })
        } else {
            None
        }
    }

    /// Dismisses an active modal ([`crate::El::modal_wheel_outside`]) or non-modal scrim
    /// ([`crate::El::wheel_dismiss_below`]) on an outside non-momentum wheel and queues
    /// [`Action::WheelRepost`] so the delta routes beneath once the dismissal commits.
    #[doc(hidden)] pub fn dismiss_modal_on_wheel(&mut self, gesture: Attempt, ev: WheelEvent, phased: bool, sub_detent: bool) -> bool {
        let Some(target) = self.modal_wheel_dismiss_target(gesture, ev, phased) else {
            return false;
        };
        if !matches!(self.scroll.wheel_owner(), WheelOwner::Unpicked { .. }) {
            self.scroll.set_wheel_owner(gesture, WheelOwner::default());
            self.scroll.end_wheel_vertical();
        }
        self.scroll.clear_wheel_forward(gesture);
        self.scroll.wheel_lock.set_forward_curve(gesture, None);
        match &target {
            action::WheelRepostTarget::Modal { modal, .. } => {
                if !self.frame.queue.iter().any(|a| matches!(a, Action::Dismiss(p) if p == modal)) {
                    self.frame.queue.push(Action::Dismiss(modal.as_str().to_owned()));
                }
            }
            action::WheelRepostTarget::Scrim { scrim, .. } => {
                if !self.frame.queue.iter().any(|a| matches!(a, Action::ScrimWheelDismiss(p) if p == scrim)) {
                    self.frame.queue.push(Action::ScrimWheelDismiss(scrim.clone()));
                }
            }
        }
        self.frame.queue.push(Action::WheelRepost(Box::new(action::WheelRepost { target, gesture, ev, phased, sub_detent })));
        true
    }

    /// Same-frame outside-wheel repost: runs after dismissal commits so `ModalScope` and
    /// hit-testing are freshly rebuilt for the post-dismiss tree.
    #[doc(hidden)] pub fn run_wheel_repost(&mut self, app: &mut dyn AppDriver, repost: action::WheelRepost, one: &mut Tx) -> bool {
        let allowed = match &repost.target {
            action::WheelRepostTarget::Modal { modal, outer } => self.repost_allowed(modal, outer.as_deref()),
            action::WheelRepostTarget::Scrim { scrim, outer } => {
                self.tree.find_path(scrim, |i| !self.subtree_exiting(i) && !self.subtree_unmounted(i)).is_none()
                    && self.active_modal().map(|i| self.tree.node(i).path.as_str()) == outer.as_deref()
            }
        };
        if !allowed { return false; }
        if !self.tree.built {
            self.scene.present();
            self.begin_exit_mask();
            self.build();
            self.end_exit_mask();
        }
        self.run_wheel_inner(app, repost.gesture, None, repost.ev, repost.phased, repost.sub_detent, one, false)
    }

    /// Handler-only two-finger touchscreen pan (`WheelEvent::touch == true`): locked to its
    /// accepting `Began` `on_wheel` handler until `Ended`, never falling through to scroll views
    /// or mutating `WheelLock`.
    #[doc(hidden)] pub fn touch_wheel_event_at(&mut self, ev: WheelEvent, hit: (f32, f32)) {
        let time = ev.time.filter(|t| t.is_finite()).unwrap_or_else(|| self.event_time_for(true));
        let ev = { let mut _ev = ev; _ev.touch = true; _ev.time = Some(time); _ev };
        self.offer_phased_gesture(
            PhasedChannel::TouchWheel,
            ev.phase,
            (ev.x, ev.y),
            hit,
            |g| g.wheel.is_some(),
            Gesture::TouchWheel(ev),
        );
    }

    /// A trackpad or touchscreen pinch at window point (`ev.x`, `ev.y`) for the
    /// [`El::on_magnify`] handlers there, innermost first. Phased non-wheel pinches
    /// (`Began` / `Moved` / `Ended`) lock the accepting `Began` handler until `Ended`.
    pub fn magnify_event(&mut self, ev: MagnifyEvent) {
        self.magnify_event_at(ev, (ev.x, ev.y));
    }

    /// Like [`Self::magnify_event`], resolving `Began`'s candidate chain at `hit` while
    /// delivering `(ev.x, ev.y)` in the owning handler's local coordinates.
    #[doc(hidden)] pub fn magnify_event_at(&mut self, ev: MagnifyEvent, hit: (f32, f32)) {
        if ev.wheel {
            self.offer_gesture(ev.x, ev.y, |g| g.magnify.is_some(), Gesture::Magnify(ev));
            return;
        }
        self.offer_phased_gesture(
            PhasedChannel::Magnify,
            ev.phase,
            (ev.x, ev.y),
            hit,
            |g| g.magnify.is_some(),
            Gesture::Magnify(ev),
        );
    }

    /// A two-finger trackpad or touchscreen rotation at window point (`ev.x`, `ev.y`) for the
    /// [`El::on_rotate`] handlers there, innermost first. Phased rotations (`Began` / `Moved` /
    /// `Ended`) lock the accepting `Began` handler until `Ended`.
    pub fn rotate_event(&mut self, ev: RotateEvent) {
        self.rotate_event_at(ev, (ev.x, ev.y));
    }

    /// Like [`Self::rotate_event`], resolving `Began`'s candidate chain at `hit` while
    /// delivering `(ev.x, ev.y)` in the owning handler's local coordinates.
    #[doc(hidden)] pub fn rotate_event_at(&mut self, ev: RotateEvent, hit: (f32, f32)) {
        self.offer_phased_gesture(
            PhasedChannel::Rotate,
            ev.phase,
            (ev.x, ev.y),
            hit,
            |g| g.rotate.is_some(),
            Gesture::Rotate(ev),
        );
    }

    fn gesture_owner(&self, channel: PhasedChannel) -> &capture::GestureOwner {
        match channel {
            PhasedChannel::Magnify => &self.pointer.gesture_owners.magnify,
            PhasedChannel::Rotate => &self.pointer.gesture_owners.rotate,
            PhasedChannel::TouchWheel => &self.pointer.gesture_owners.touch_wheel,
        }
    }

    #[doc(hidden)] pub fn gesture_owner_mut(&mut self, channel: PhasedChannel) -> &mut capture::GestureOwner {
        match channel {
            PhasedChannel::Magnify => &mut self.pointer.gesture_owners.magnify,
            PhasedChannel::Rotate => &mut self.pointer.gesture_owners.rotate,
            PhasedChannel::TouchWheel => &mut self.pointer.gesture_owners.touch_wheel,
        }
    }

    fn offer_phased_gesture(
        &mut self,
        channel: PhasedChannel,
        phase: GesturePhase,
        pos: (f32, f32),
        hit: (f32, f32),
        has: impl Fn(&CanvasInput) -> bool,
        gesture: Gesture,
    ) {
        let (queued_state, has_queued_phased) = self.queued_phased_state(channel);
        match phase {
            GesturePhase::Began => {
                let chain = self.gesture_chain(hit.0, hit.1, has);
                if !chain.is_empty() || has_queued_phased {
                    self.frame.queue.push(Action::Gesture(chain, gesture));
                } else {
                    *self.gesture_owner_mut(channel) = capture::GestureOwner::Declined;
                }
            }
            GesturePhase::Moved => match queued_state {
                QueuedPhased::Active => self.frame.queue.push(Action::Gesture(Vec::new(), gesture)),
                QueuedPhased::Declined => {}
                QueuedPhased::Idle => self.offer_gesture(pos.0, pos.1, has, gesture),
            },
            GesturePhase::Ended => match queued_state {
                QueuedPhased::Active => self.frame.queue.push(Action::Gesture(Vec::new(), gesture)),
                QueuedPhased::Declined => {
                    if has_queued_phased {
                        self.frame.queue.push(Action::Gesture(Vec::new(), gesture));
                    } else {
                        *self.gesture_owner_mut(channel) = capture::GestureOwner::Idle;
                    }
                }
                QueuedPhased::Idle => self.offer_gesture(pos.0, pos.1, has, gesture),
            },
        }
    }

    #[doc(hidden)] pub fn queued_phased_state(&self, channel: PhasedChannel) -> (QueuedPhased, bool) {
        let mut has_queued_phased = false;
        let mut latest = None;
        for action in self.frame.queue.iter() {
            let Some((chain, phase)) = (match (channel, action) {
                (PhasedChannel::Magnify, Action::Gesture(c, Gesture::Magnify(q))) if !q.wheel => Some((c, q.phase)),
                (PhasedChannel::Rotate, Action::Gesture(c, Gesture::Rotate(q))) => Some((c, q.phase)),
                (PhasedChannel::TouchWheel, Action::Gesture(c, Gesture::TouchWheel(q))) => Some((c, q.phase)),
                _ => None,
            }) else {
                continue;
            };
            has_queued_phased = true;
            match phase {
                GesturePhase::Began => {
                    latest = Some(if chain.is_empty() {
                        QueuedPhased::Declined
                    } else {
                        QueuedPhased::Active
                    });
                }
                GesturePhase::Ended => latest = Some(QueuedPhased::Idle),
                GesturePhase::Moved => {}
            }
        }
        let state = latest.unwrap_or(match self.gesture_owner(channel) {
            capture::GestureOwner::Idle => QueuedPhased::Idle,
            capture::GestureOwner::Owned(_) => QueuedPhased::Active,
            capture::GestureOwner::Declined => QueuedPhased::Declined,
        });
        (state, has_queued_phased)
    }

    /// A two-finger double tap at window point (x, y) for the [`El::on_smart_magnify`]
    /// handlers there, innermost first.
    pub fn smart_magnify(&mut self, x: f32, y: f32) {
        self.offer_gesture(x, y, |g| g.smart_magnify.is_some(), Gesture::SmartMagnify(x, y));
    }

    /// A Ctrl + wheel at (x, y), which is how a trackpad pinch reaches Windows, Linux and web
    /// apps, and how Chromium hands any page Ctrl + wheel: a pinch (`MagnifyEvent::wheel`) when
    /// an `on_magnify` handler is there (true), else nothing. For line-delta wheels (`ticks`),
    /// scales by `1.2^ticks - 1.0` (+20% per forward notch, independent of OS scroll-lines
    /// settings, matching Chromium's tick-based `WebContentsImpl::HandleWheelEvent` and
    /// `kTextSizeMultiplierRatio`); for pixel-precise deltas (`None`), scales by `dy / PINCH_WHEEL`.
    /// Positive `ticks` or `dy` moves content down, so the wheel turned away from the user (or the
    /// fingers spread) zooms in, as in a browser.
    #[doc(hidden)] pub fn pinch_wheel(&mut self, x: f32, y: f32, dy: f32, ticks: Option<f32>) -> bool {
        if !dy.is_finite() { return false; }
        let (delta, ticks) = match ticks {
            Some(t) if t.is_finite() && t != 0.0 => (PINCH_WHEEL_STEP.powf(t) - 1.0, Some(t)),
            Some(_) => return false,
            None if dy != 0.0 => (dy / PINCH_WHEEL, None),
            None => return false,
        };
        if !delta.is_finite() || !self.has_gesture_in_chain(x, y, |g| g.magnify.is_some()) {
            return false;
        }
        self.magnify_event(MagnifyEvent::new(delta).at(x, y).wheel(true).ticks(ticks));
        true
    }

    fn offer_gesture(&mut self, x: f32, y: f32, has: impl Fn(&CanvasInput) -> bool, gesture: Gesture) {
        let chain = self.gesture_chain(x, y, has);
        if !chain.is_empty() { self.frame.queue.push(Action::Gesture(chain, gesture)); }
    }

    fn call_magnify(&mut self, app: &mut dyn AppDriver, path: &str, ev: MagnifyEvent, tx: &mut Tx) -> Option<bool> {
        let cancelled_end = !ev.wheel && ev.phase == GesturePhase::Ended && ev.cancelled;
        let (i, f) = self.gesture_handler_at(path, cancelled_end, |g| g.magnify.clone())?;
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let prev = begin_gesture_motion(tx);
        let took = Tx::took(f(app.states(), { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev }, tx), tx);
        finish_gesture_motion(tx, took, ev.phase == GesturePhase::Moved && !ev.wheel, prev);
        if took && self.is_node_local_only(i) { tx.local_only = true; }
        Some(took)
    }

    fn call_rotate(&mut self, app: &mut dyn AppDriver, path: &str, ev: RotateEvent, tx: &mut Tx) -> Option<bool> {
        let cancelled_end = ev.phase == GesturePhase::Ended && ev.cancelled;
        let (i, f) = self.gesture_handler_at(path, cancelled_end, |g| g.rotate.clone())?;
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let prev = begin_gesture_motion(tx);
        let took = Tx::took(f(app.states(), { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev }, tx), tx);
        finish_gesture_motion(tx, took, ev.phase == GesturePhase::Moved, prev);
        if took && self.is_node_local_only(i) { tx.local_only = true; }
        Some(took)
    }

    fn dispatch_phased_chain(
        &mut self,
        app: &mut dyn AppDriver,
        chain: &[types::NodePath],
        tx: &mut Tx,
        call: &impl Fn(&mut Self, &mut dyn AppDriver, &str, &mut Tx) -> Option<bool>,
    ) -> Option<types::NodePath> {
        for path in chain {
            if call(self, app, path, tx) == Some(true) {
                return Some(path.clone());
            }
        }
        None
    }

    fn run_phased_gesture(
        &mut self,
        app: &mut dyn AppDriver,
        channel: PhasedChannel,
        phase: GesturePhase,
        chain: &[types::NodePath],
        tx: &mut Tx,
        call: impl Fn(&mut Self, &mut dyn AppDriver, &str, &mut Tx) -> Option<bool>,
    ) -> bool {
        match phase {
            GesturePhase::Began => {
                if let Some(owner) = self.dispatch_phased_chain(app, chain, tx, &call) {
                    *self.gesture_owner_mut(channel) = capture::GestureOwner::Owned(owner);
                    true
                } else {
                    *self.gesture_owner_mut(channel) = capture::GestureOwner::Declined;
                    false
                }
            }
            GesturePhase::Moved => match self.gesture_owner(channel).clone() {
                capture::GestureOwner::Owned(path) => {
                    if call(self, app, &path, tx) == Some(true) {
                        true
                    } else {
                        *self.gesture_owner_mut(channel) = capture::GestureOwner::Declined;
                        false
                    }
                }
                capture::GestureOwner::Declined => false,
                capture::GestureOwner::Idle => self.dispatch_phased_chain(app, chain, tx, &call).is_some(),
            },
            GesturePhase::Ended => match std::mem::take(self.gesture_owner_mut(channel)) {
                capture::GestureOwner::Owned(path) => call(self, app, &path, tx) == Some(true),
                capture::GestureOwner::Declined => false,
                capture::GestureOwner::Idle => self.dispatch_phased_chain(app, chain, tx, &call).is_some(),
            },
        }
    }

    #[doc(hidden)] pub fn run_gesture(&mut self, app: &mut dyn AppDriver, chain: Vec<types::NodePath>, gesture: Gesture, tx: &mut Tx) -> bool {
        match gesture {
            Gesture::TouchWheel(ev) => {
                let took = self.run_phased_gesture(app, PhasedChannel::TouchWheel, ev.phase, &chain, tx, |rt, app, path, tx| {
                    rt.call_touch_wheel(app, path, ev, tx)
                });
                let handled = if took { rune_present::timing::stage::PointerHandled::Handler } else { rune_present::timing::stage::PointerHandled::None };
                self.emit_observed_scroll(ev.x, ev.y, None, handled);
                return took;
            }
            Gesture::Magnify(ev) if ev.wheel => {
                return self.dispatch_phased_chain(app, &chain, tx, &|rt, app, path, tx| {
                    rt.call_magnify(app, path, ev, tx)
                }).is_some();
            }
            Gesture::Magnify(ev) => {
                return self.run_phased_gesture(app, PhasedChannel::Magnify, ev.phase, &chain, tx, |rt, app, path, tx| {
                    rt.call_magnify(app, path, ev, tx)
                });
            }
            Gesture::Rotate(ev) => {
                return self.run_phased_gesture(app, PhasedChannel::Rotate, ev.phase, &chain, tx, |rt, app, path, tx| {
                    rt.call_rotate(app, path, ev, tx)
                });
            }
            Gesture::SmartMagnify(..) | Gesture::Button { .. } => {}
        }
        if let Gesture::Button { button, x, y, released } = gesture {
            tx.button = button;
            for path in chain {
                let taken = self.gesture_handler(&path, |g| g.button.clone()).map(|(i, f)| {
                    let took = Tx::took(f(app.states(), button, tx), tx);
                    if took && self.is_node_local_only(i) { tx.local_only = true; }
                    took
                });
                if taken == Some(true) { return true; }
            }
            if button == PointerButton::Middle && self.pointer.pos.is_some() && self.autoscroll_down(x, y) {
                if let Some((ux, uy)) = released {
                    self.autoscroll_moved(ux, uy);
                    self.pointer.autoscroll_release(PointerButton::Middle);
                } else if let Some((px, py)) = self.pointer.pos && (px, py) != (x, y) {
                    self.autoscroll_moved(px, py);
                }
            }
            return false;
        }
        for path in chain {
            let taken = match gesture {
                Gesture::SmartMagnify(x, y) => self.gesture_handler(&path, |g| g.smart_magnify.clone()).map(|(i, f)| {
                    let [x, y] = self.to_local(i, x, y);
                    let took = Tx::took(f(app.states(), x, y, tx), tx);
                    if took && self.is_node_local_only(i) { tx.local_only = true; }
                    took
                }),
                Gesture::TouchWheel(_) | Gesture::Magnify(_) | Gesture::Rotate(_) | Gesture::Button { .. } => unreachable!(),
            };
            if taken == Some(true) { return true; }
        }
        false
    }

    /// Whether an allowed, non-exiting element under window point `(x, y)` handles pinch
    /// magnification (`El::on_magnify` / `El::on_magnify_any`) or two-finger rotation
    /// (`El::on_rotate`). Used on Safari/WebKit so `gesturestart` / `gesturechange` only
    /// prevents native browser pinch-zoom when a Rune element actually claims the gesture.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_magnify_or_rotate(&self, x: f32, y: f32) -> bool { self.has_gesture_in_chain(x, y, |g| g.magnify.is_some() || g.rotate.is_some()) }

    /// Whether an allowed, non-exiting element under `(x, y)` has a handler `has` picks.
    #[doc(hidden)] pub fn has_gesture_in_chain(&self, x: f32, y: f32, has: impl Fn(&CanvasInput) -> bool) -> bool { self.has_gesture_in_chain_from(self.chain_start(x, y), has) }

    pub(super) fn has_gesture_in_chain_from(&self, mut at: Option<usize>, has: impl Fn(&CanvasInput) -> bool) -> bool {
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) { break; }
            if !self.node_disabled(i) && self.tree.node(i).handlers.gestures.as_deref().is_some_and(&has) { return true; }
            at = self.tree.node(i).parent();
        }
        false
    }

    /// The elements under window point (x, y) with a handler `has` picks, innermost first,
    /// walking every ancestor up to the root (or open modal) past scroll views.
    #[doc(hidden)] pub fn gesture_chain(&self, x: f32, y: f32, has: impl Fn(&CanvasInput) -> bool) -> Vec<types::NodePath> {
        self.gesture_chain_from(self.chain_start(x, y), has)
    }

    /// [`Self::gesture_chain`] from a start already found.
    #[doc(hidden)] pub fn gesture_chain_from(&self, start: Option<usize>, has: impl Fn(&CanvasInput) -> bool) -> Vec<types::NodePath> {
        let mut chain = Vec::new();
        let mut at = start;
        while let Some(i) = at {
            if self.subtree_exiting(i) || !self.allowed(i) { break; }
            let n = self.tree.node(i);
            if !self.node_disabled(i) && n.handlers.gestures.as_deref().is_some_and(&has) {
                chain.push(n.path.clone());
            }
            at = n.parent();
        }
        chain
    }

    /// Where a wheel or gesture at window point (x, y) starts walking up the tree: the topmost of
    /// what takes input, the scroll views and the painted surfaces there (`wheel_hits`, in paint
    /// order; a row inside a list paints after the list, so it wins). Layers marked with
    /// [`crate::El::wheel_passes_below`] are skipped so scrolling and trackpad gestures fall
    /// through to what lies beneath while clicks and hover stay blocked. Its ancestors are what
    /// Chromium chains a scroll through: a viewport that only lies beneath (the timeline under an
    /// open menu, a popover or a raised panel) is never one of them.
    #[doc(hidden)] pub fn chain_start(&self, x: f32, y: f32) -> Option<usize> {
        self.chain_start_where(x, y, |i| !self.tree.node(i).handlers.wheel_passes_below)
    }

    /// [`Self::chain_start`] without skipping [`crate::El::wheel_passes_below`] layers, used for
    /// non-wheel button clicks, middle-click autoscroll, and edge drags that stay blocked.
    #[doc(hidden)] pub fn raw_chain_start(&self, x: f32, y: f32) -> Option<usize> {
        self.chain_start_where(x, y, |_| true)
    }

    fn chain_start_where(&self, x: f32, y: f32, accept: impl Fn(usize) -> bool) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() { return None; }
        self.find_wheel_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) { return None; }
            let i = self.tree.slot_of_id(id)?;
            (!self.subtree_exiting(i) && self.allowed(i) && accept(i)).then_some(i)
        })
    }

    /// Element `path` (not exiting, unmounted, inert, or disabled) and the handler `pick` takes.
    fn gesture_handler<F>(&self, path: &str, pick: impl Fn(&CanvasInput) -> Option<F>) -> Option<(usize, F)> {
        self.gesture_handler_at(path, false, pick)
    }

    /// Like [`Self::gesture_handler`], bypassing `allowed` (modal/inert) and `node_disabled` when
    /// `allow_blocked` is `true` so cancelled `GesturePhase::Ended` events reach an existing owner.
    fn gesture_handler_at<F>(&self, path: &str, allow_blocked: bool, pick: impl Fn(&CanvasInput) -> Option<F>) -> Option<(usize, F)> {
        let i = self.tree.find_path(path, |i| {
            !self.subtree_exiting(i) && !self.subtree_unmounted(i)
                && (allow_blocked || (self.allowed(i) && !self.node_disabled(i)))
        })?;
        Some((i, pick(self.tree.node(i).handlers.gestures.as_deref()?)?))
    }

    /// A mouse button went down at (x, y). The primary and secondary buttons do what
    /// [`Self::pointer_down`] and [`Self::secondary_down`] do. Another presses the innermost
    /// element there that takes it: one that opted in ([`El::pointer_buttons`]), whose `on_drag`
    /// and `on_press` follow as for the primary button; for the middle button, also a link of a
    /// text with `on_link`, or an element with [`El::on_middle_press`], each clicked when the
    /// button comes up over it.
    #[doc(hidden)] pub fn button_down(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, button: PointerButton) {
        self.button_down_with_primary(app, x, y, button, cfg!(target_os = "linux"));
    }

    /// Queues passive [`El::on_any_press`] observers for a button-down that starts a new
    /// gesture, in reverse tree order (topmost live, allowed, non-exiting observer first), ahead
    /// of that press's normal target actions. Windows without an observer pay one cached boolean
    /// check.
    #[doc(hidden)] pub fn queue_any_press(
        &mut self,
        button: PointerButton,
        x: f32,
        y: f32,
        touch: bool,
        activation: Option<crate::PressActivation>,
    ) {
        if !self.tree.has_any_press { return; }
        let matched: rune_core::SmallVec<usize, 8> = match self.tree.fresh_input_indices() {
            Some(indices) => {
                let mut v: rune_core::SmallVec<usize, 8> = indices.any_press_nodes.iter().copied().filter(|&i| {
                    self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i)
                }).collect();
                if v.len() > 1 {
                    v.sort_unstable_by(|&a, &b| crate::runtime::input::focus::cmp_preorder(&self.tree, b, a));
                }
                v
            }
            None => self.tree.walk_nodes_rev().filter_map(|(i, n)| {
                (n.handlers.get().is_some_and(|h| h.on_any_press.is_some())
                    && self.allowed(i) && !self.subtree_exiting(i) && !self.subtree_unmounted(i)).then_some(i)
            }).collect(),
        };
        for i in matched {
            let mut point = self.pointer_event(i, x, y).with_touch(touch);
            point.pressing = true;
            let path = self.tree.node(i).path.clone();
            self.frame.queue.push_press(Action::AnyPress(path, button, point), activation);
        }
    }

    #[doc(hidden)] pub fn button_down_with_primary(&mut self, app: &mut dyn AppDriver, x: f32, y: f32, button: PointerButton, primary_paste: bool) {
        match button {
            PointerButton::Primary => return self.pointer_down(app, x, y),
            PointerButton::Secondary => return self.secondary_down(x, y),
            _ => {}
        }
        self.cancel_pending_keymap();
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        if self.record_raw_pointer_button(button, true) {
            let _ = self.disarm_space_for_pointer(None);
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.interrupt_scroll_coast(None);
        let starts_gesture = !self.pointer.any_button_down() && !self.pointer.captured();
        self.pointer.note_button_down(button);
        self.queue_press_finish_ime();
        if self.pointer.autoscroll_press(button) { let _ = self.disarm_space_for_pointer(None); self.pointer.clear_press_clicks(); self.pointer.pos = Some((x, y)); return; }
        if self.pointer.press.is_held() { self.pointer.clear_press_clicks(); return; }
        let activation = Some(self.classify_mouse_press());
        let prev_pos = self.pointer.pos;
        self.pointer.pos = Some((x, y));
        if starts_gesture { self.queue_any_press(button, x, y, false, activation); }
        self.release_hover_hold(); self.dismiss_help();
        if button == PointerButton::Middle { self.tint_down(x, y, button); }
        // On Linux a middle click in a text field pastes the primary selection there.
        #[cfg(any(target_os = "linux", any(test, feature = "test-helpers")))]
        if primary_paste && button == PointerButton::Middle && self.primary_paste_down(x, y) { let _ = self.disarm_space_for_pointer(None); self.pointer.clear_press_clicks(); return; }
        #[cfg(not(any(target_os = "linux", any(test, feature = "test-helpers"))))]
        let _ = primary_paste;
        if self.modal_blocking_point(x, y).is_some() { let _ = self.disarm_space_for_pointer(None); self.pointer.clear_press_clicks(); return; }
        let hit = self.top_hit_id_at(x, y).and_then(|id| self.tree.slot_of_id(id));
        self.queue_press_within(button, x, y, None, activation); let middle = button == PointerButton::Middle;
        let target = std::iter::successors(hit, |&i| self.tree.node(i).parent())
            .take_while(|&i| !self.subtree_exiting(i) && self.allowed(i))
            .find_map(|i| {
                if self.node_disabled(i) { return None; }
                let h = &self.tree.node(i).handlers;
                if self.takes_button(i, button) && (h.on_press.is_some() || h.on_drag.is_some()) { return Some((i, None)); }
                if !middle { return None; }
                if let Some(k) = self.middle_link_at(i, x, y) { return Some((i, Some(k))); }
                h.on_middle_press.is_some().then_some((i, None))
            });
        let Some((i, link)) = target else {
            let _ = self.disarm_space_for_pointer(None);
            self.pointer.clear_press_clicks();
            let chain = self.gesture_chain_from(self.raw_chain_start(x, y), |g| g.button.is_some());
            if !chain.is_empty() {
                self.frame.queue.push_press(Action::Gesture(chain, Gesture::Button { button, x, y, released: None }), activation);
            } else if middle {
                self.autoscroll_down(x, y);
            }
            return;
        };
        let now = self.input_clock();
        let path = self.tree.node(i).path.clone();
        let clicks = self.pointer.press_click(&path, button, now, (x, y), self.double_click_interval, false);
        let d = self.down_drag(i, x, y, clicks, false);
        let drag_handler = self.drags_with(i, button).then(|| self.tree.node(i).handlers.on_drag.clone()).flatten();
        let has_drag = drag_handler.is_some();
        let mut held = capture::Held::new(path.to_string(), d, button, (x, y), now, false, None).on_link(link).drag_handler(drag_handler).activation(activation).velocity(self.start_drag_velocity(false));
        held.click_slop = self.tree.node(i).handlers.click_slop;
        self.pointer.hold_press(held);
        self.begin_pressing_observer();
        if has_drag { self.frame.queue.push_press(Action::Drag(path, d, button), activation); }
        if prev_pos.is_some_and(|p| p != (x, y)) {
            self.refresh_hover(x, y);
        }
    }

    /// Element `i` opted in to `button` ([`El::pointer_buttons`]); every element takes the
    /// primary.
    #[doc(hidden)] pub fn takes_button(&self, i: usize, button: PointerButton) -> bool {
        button == PointerButton::Primary || self.tree.node(i).handlers.gestures.as_ref().is_some_and(|g| g.buttons & button.bit() != 0)
    }

    /// Element `i`'s `on_drag` hears a press of `button`.
    #[doc(hidden)] pub fn drags_with(&self, i: usize, button: PointerButton) -> bool {
        let n = self.tree.node(i);
        n.handlers.on_drag.is_some() && !self.drags_out(n) && self.takes_button(i, button)
    }

    /// The link of text `i` under (x, y) that a middle click opens: one its `on_link` hears.
    fn middle_link_at(&self, i: usize, x: f32, y: f32) -> Option<usize> {
        self.tree.node(i).text()?.cold.on_link.as_ref()?;
        self.link_at(i, x, y)
    }

    /// A mouse button came up at (x, y): the release of [`Self::button_down`].
    #[doc(hidden)] pub fn button_up(&mut self, app: &dyn ViewDriver, x: f32, y: f32, button: PointerButton) {
        if !matches!(button, PointerButton::Primary | PointerButton::Secondary)
            && self.record_raw_pointer_button(button, false)
        {
            return;
        }
        let (x, y) = self.locked_point(x, y);
        self.pointer.note_button_up(button);
        self.pointer.release_tint(button);
        if button == PointerButton::Middle { self.frame.queue.note_middle_button_up(x, y); }
        if !matches!(button, PointerButton::Primary | PointerButton::Secondary) && self.pointer.autoscroll_release(button) { self.pointer.pos = Some((x, y)); return; }
        match button {
            PointerButton::Primary => self.pointer_up(app, x, y),
            PointerButton::Secondary => self.secondary_up(app, x, y),
            _ if self.pointer.press.held().is_some_and(|h| h.button == button) => self.release_capture(app, x, y),
            _ => {}
        }
    }

    /// Some reachable element has an `on_wheel` handler.
    #[doc(hidden)] pub fn hears_wheel(&self) -> bool {
        self.tree.walk_nodes().any(|(i, n)| n.handlers.get().is_some_and(|h| h.gestures.as_ref().is_some_and(|g| g.wheel.is_some())) && self.wheel_allowed(i) && !self.node_disabled(i))
    }
}
