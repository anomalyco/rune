//! Wheel ownership routing for [`El::on_wheel`]: offering arriving deltas, running the locked
//! owner or live hit chain, and honouring per-call [`Tx::forward_wheel_to`] and
//! [`Tx::release_wheel_owner`] directives.
use super::*;
use crate::input::canvas_input::WheelRoute;

/// Continuous direct-manipulation wheel updates (`Moved`, precise or two-finger touch, non-notch)
/// snap layout commits by default.
fn wheel_snaps(ev: WheelEvent) -> bool {
    ev.phase == GesturePhase::Moved && (ev.precise || ev.touch) && !ev.notch
}

fn clear_wheel_forward_tx(tx: &mut Tx) {
    let Some(cold) = tx.cold.as_deref_mut() else {
        return;
    };
    cold.wheel_route = None;
    cold.wheel_forward_event = None;
    cold.wheel_forward_curve = None;
    cold.wheel_forward_keep_handler = false;
}

impl crate::runtime::scroll_x::WheelLock {
    /// Returns the scoped `WheelCurve` bound to `gesture` by [`Tx::forward_wheel_with`], if any.
    #[inline]
    pub(crate) fn forward_curve_of(&self, gesture: Attempt) -> Option<crate::WheelCurve> {
        self.forward_curves.iter().flatten().find(|(g, _)| *g == gesture).map(|(_, c)| *c)
    }

    /// Sets or clears the scoped `WheelCurve` bound to `gesture` ([`Tx::forward_wheel_with`]).
    pub(crate) fn set_forward_curve(&mut self, gesture: Attempt, curve: Option<crate::WheelCurve>) {
        let waiting = match &self.run {
            crate::runtime::scroll_x::lock::WheelRun::Waiting { gesture: g, .. } => Some(*g),
            crate::runtime::scroll_x::lock::WheelRun::Arriving(_) => None,
        };
        let mut free: Option<usize> = None;
        for (i, slot) in self.forward_curves.iter_mut().enumerate() {
            if slot.is_some_and(|(g, _)| g == gesture || (g != self.gesture && Some(g) != waiting)) {
                *slot = None;
            }
            if slot.is_none() && free.is_none() {
                free = Some(i);
            }
        }
        if let (Some(curve), Some(i)) = (curve, free) {
            self.forward_curves[i] = Some((gesture, curve));
        }
    }
}

/// Outcome of calling a single element's `on_wheel` handler.
enum WheelCall {
    /// Element unmounted, started exiting, or became inert before dispatch.
    Gone,
    /// Handler returned `true` without setting a [`WheelRoute`] override.
    Took,
    /// Handler returned `false` without setting a [`WheelRoute`] override.
    Declined,
    /// Handler called [`Tx::forward_wheel_to`], [`Tx::forward_wheel_event_to`], or
    /// [`Tx::forward_wheel_with`].
    Forward {
        from: usize,
        key: String,
        event: Option<Box<WheelEvent>>,
        curve: Option<crate::WheelCurve>,
        keep_handler: bool,
    },
    /// Handler called [`Tx::release_wheel_owner`].
    Release,
}

/// How [`RuntimeCore::run_wheel`] finishes routing the event once handler dispatch ends.
enum WheelOutcome {
    /// A handler claimed the event and owns `gesture`.
    Taken(Option<usize>),
    /// Route to native scrolling starting at `WheelStart` (`Unknown` resolves under `(ev.x, ev.y)`,
    /// `At(Some(i))` starts from a resolved `Tx::forward_wheel_to` target).
    Scroll {
        start: WheelStart,
        event: Option<Box<WheelEvent>>,
        policy: Option<(String, crate::NodeId)>,
    },
    /// A handler forwarded to a missing, exiting, or modal-blocked key: quiet no-op.
    Drop,
}

/// Tracks merged `changed` / `live_only` / `local_only` / `retained_only` across multiple
/// `on_wheel` handlers invoked for one event (e.g. an owning handler that mutates state, calls
/// [`Tx::release_wheel_owner`], and hands off to another handler that uses [`Tx::live_only`]).
#[derive(Default)]
struct WheelCommit(u8);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<WheelCommit>() == 1);

impl WheelCommit {
    const CHANGED: u8 = 1 << 0;
    const ALL_LIVE_ONLY: u8 = 1 << 1;
    const ALL_LOCAL_ONLY: u8 = 1 << 2;
    const ALL_RETAINED_ONLY: u8 = 1 << 3;

    fn note(&mut self, changed: bool, live_only: bool, local_only: bool, retained_only: bool) {
        if !changed {
            return;
        }
        if self.0 & Self::CHANGED == 0 {
            let mut bits = Self::CHANGED;
            if live_only {
                bits |= Self::ALL_LIVE_ONLY;
            }
            if local_only {
                bits |= Self::ALL_LOCAL_ONLY;
            }
            if retained_only {
                bits |= Self::ALL_RETAINED_ONLY;
            }
            self.0 = bits;
        } else {
            if !live_only {
                self.0 &= !Self::ALL_LIVE_ONLY;
            }
            if !local_only {
                self.0 &= !Self::ALL_LOCAL_ONLY;
            }
            if !retained_only {
                self.0 &= !Self::ALL_RETAINED_ONLY;
            }
        }
    }

    fn apply(self, tx: &mut Tx) -> bool {
        let changed = self.0 & Self::CHANGED != 0;
        tx.live_only = changed && (self.0 & Self::ALL_LIVE_ONLY != 0);
        tx.local_only = changed && (self.0 & Self::ALL_LOCAL_ONLY != 0);
        if changed && !tx.live_only && (self.0 & Self::ALL_RETAINED_ONLY != 0) {
            tx.cold_mut().retained_only = true;
        } else if let Some(cold) = tx.cold.as_deref_mut() {
            cold.retained_only = false;
        }
        changed
    }
}

impl RuntimeCore {
    /// Web host entry point for wheel / trackpad deltas: evaluates whether Rune claims the
    /// gesture, latches the claim (`Claimed` or `Unclaimed`) for the duration of the gesture,
    /// dispatches claimed deltas through the standard wheel pipeline, and returns
    /// `(redraw, claimed)` so `bridge.js` leaves unclaimed sideways swipes and overscroll
    /// un-prevented for the browser.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn web_wheel_event(&mut self, ev: WheelEvent) -> (bool, bool) { self.web_wheel_event_with_source(ev, false, false) }
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn web_wheel_event_with_source(&mut self, ev: WheelEvent, source_known: bool, sub_detent: bool) -> (bool, bool) {
        use crate::runtime::requests::WebWheelClaim;

        let (x, y) = self.locked_point(ev.x, ev.y);
        let time = ev
            .time
            .filter(|t| t.is_finite())
            .unwrap_or_else(|| self.event_time_for(ev.touch));
        let ev = { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev.time = Some(time); _ev };
        if ev.touch {
            self.touch_wheel_event_at(ev, (x, y));
            return (true, true);
        }
        let ev = self.scale_trackpad_wheel(ev);
        if !self.pointer.is_touch_input() {
            self.sync_primary_pointer(cx::PrimaryPointer::Hover);
        }
        let ev = self.infer_web_wheel_phase(ev, self.now_clock(), source_known);
        if ev.phase == GesturePhase::Began {
            self.wheel_began_with_momentum(ev.explicit_momentum());
        }
        let moved = ev.dx != 0.0 || ev.dy != 0.0;
        if !moved {
            let gesture = self.scroll.wheel_gesture();
            let claimed = match self.scroll.web_wheel_claim_of(gesture) {
                Some(WebWheelClaim::Claimed) => true,
                Some(WebWheelClaim::Unclaimed { .. }) => false,
                None => self.active_modal().is_some() || self.pointer_locked(),
            };
            let redraw = if claimed && ev.phase != GesturePhase::Moved {
                let ev = { let mut _ev = ev; _ev.momentum = ev.explicit_momentum().unwrap_or_else(|| self.scroll.wheel_momentum()); _ev };
                let phased = self.scroll.wheel_phased();
                if let Some(start) = self.offer_wheel(gesture, ev, sub_detent) {
                    self.wheel_scroll_for(gesture, ev, phased, start, sub_detent);
                }
                true
            } else {
                false
            };
            self.finish_web_wheel_phase(ev, claimed);
            return (redraw, claimed);
        }

        let now = self.now_clock();
        let pending = self.wheel_pending();
        let (dx, dy) = crate::runtime::scroll_x::shift_scroll_delta(ev);
        // Continuous trackpad wobble (`!ev.notch`) on the perpendicular axis must not reset
        // `WheelLock` mid-gesture; only a discrete perpendicular notch (`ev.notch`) flips axes.
        if self.scroll.web_wheel_delta(now, dx, dy, ev.mods, pending, ev.notch) {
            self.trackpad_lost();
        }
        let mut gesture = self.scroll.wheel_gesture();
        let phased = self.scroll.wheel_phased();

        match self.scroll.web_wheel_claim_of(gesture) {
            Some(WebWheelClaim::Claimed) => {
                let locked_axis_wobble = !phased
                    && !ev.notch
                    && self
                        .scroll
                        .wheel_owner()
                        .horizontal()
                        .is_some_and(|h| if h { dx == 0.0 } else { dy == 0.0 });
                if locked_axis_wobble {
                    let _ = self.scroll.wheel_notched(now, false, source_known);
                    self.finish_web_wheel_phase(ev, true);
                    return (false, true);
                }
                self.dispatch_claimed_web_wheel(gesture, ev, now, phased, source_known, sub_detent);
                return (true, true);
            }
            Some(WebWheelClaim::Unclaimed { horizontal, positive }) => {
                let perp_notch = ev.notch
                    && ((horizontal && dx == 0.0 && dy != 0.0)
                        || (!horizontal && dy == 0.0 && dx != 0.0));
                let vertical_reverse = !horizontal && dy != 0.0 && (dy > 0.0) != positive;
                if !perp_notch && !vertical_reverse {
                    self.finish_web_wheel_phase(ev, false);
                    return (false, false);
                }
                self.scroll.restart_wheel_unphased(now, ev.mods, pending);
                gesture = self.scroll.wheel_gesture();
            }
            None => {}
        }

        let start_node = self.wheel_chain_start(ev.x, ev.y);
        let start = WheelStart::At(start_node);
        if self.should_claim_web_wheel(gesture, ev, dx, dy, now, phased, start_node, source_known) {
            self.scroll.set_web_wheel_claim(gesture, WebWheelClaim::Claimed);
            self.dispatch_claimed_web_wheel(gesture, ev, now, phased, source_known, sub_detent);
            (true, true)
        } else {
            let horizontal = dx.abs() > dy.abs();
            if !horizontal && !ev.notch && self.scroll_at_axis_from(ev.x, ev.y, false, start).is_some() {
                let _ = self.scroll.wheel_notched(now, false, source_known);
            }
            self.scroll.set_web_wheel_claim(
                gesture,
                WebWheelClaim::Unclaimed {
                    horizontal,
                    positive: if horizontal { dx > 0.0 } else { dy > 0.0 },
                },
            );
            self.finish_web_wheel_phase(ev, false);
            (false, false)
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[allow(clippy::too_many_arguments)]
    fn should_claim_web_wheel(
        &mut self,
        gesture: Attempt,
        ev: WheelEvent,
        dx: f32,
        dy: f32,
        now: f64,
        phased: bool,
        start_node: Option<usize>, source_known: bool,
    ) -> bool {
        if self.pointer_locked() || self.active_modal().is_some() {
            return true;
        }
        let would_notch = self.scroll.wheel_would_be_notched(now, ev.notch, source_known);
        let check_ev = if ev.notch && !would_notch {
            { let mut _ev = ev; _ev.notch = false; _ev.precise = true; _ev.ticks = None; _ev.ticks_x = None; _ev }
        } else {
            { let mut _ev = ev; _ev.notch = would_notch; _ev }
        };
        let check_ev = { let mut _ev = check_ev; _ev.momentum = check_ev.explicit_momentum().unwrap_or_else(|| self.scroll.wheel_momentum()); _ev };
        if self.modal_wheel_dismiss_target(gesture, check_ev, phased).is_some()
            || matches!(self.scroll.wheel_owner(), WheelOwner::Handler(_))
            || self.scroll.wheel_forward_of(gesture).is_some()
            || self.wheel_queued(Some(gesture))
            || self.has_gesture_in_chain_from(start_node, |g| g.wheel.is_some())
        {
            return true;
        }
        let start = WheelStart::At(start_node);
        if !phased && self.wheel_x_from_vertical(check_ev, start).is_some() {
            return true;
        }
        if dx.abs() > dy.abs() {
            return self.wheel_x_target(ev.x, ev.y, dx, dy, start).is_some()
                || self.scroll_chain_contained(ev.x, ev.y, true, start);
        }
        let has_vertical_run = self
            .scroll
            .wheel_vertical_run(now, ev.x, ev.y, dy, ev.mods, phased)
            .is_some_and(|id| {
                self.tree
                    .slot_of_id(id)
                    .is_some_and(|i| self.is_wheel_scroll_viewport(i, false))
            });
        has_vertical_run
            || self.wheel_target(ev.x, ev.y, dy, start).is_some()
            || self.has_vertical_wheel_edge_hook(ev.x, ev.y, dy, start)
            || self.scroll_chain_contained(ev.x, ev.y, false, start)
            || self.can_web_trackpad_bounce_y(ev.x, ev.y, check_ev, phased, start)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn dispatch_claimed_web_wheel(
        &mut self,
        gesture: Attempt,
        ev: WheelEvent,
        now: f64,
        phased: bool, source_known: bool, sub_detent: bool,
    ) {
        self.dismiss_help_on_scroll();
        let notched = self.scroll.wheel_notched(now, ev.notch, source_known);
        let ev = if ev.notch && !notched {
            { let mut _ev = ev; _ev.notch = false; _ev.precise = true; _ev.ticks = None; _ev.ticks_x = None; _ev }
        } else {
            { let mut _ev = ev; _ev.notch = notched; _ev }
        };
        let ev = { let mut _ev = ev; _ev.momentum = ev.explicit_momentum().unwrap_or_else(|| self.scroll.wheel_momentum()); _ev };
        if !self.dismiss_modal_on_wheel(gesture, ev, phased, sub_detent)
            && let Some(start) = self.offer_wheel(gesture, ev, sub_detent)
        {
            self.wheel_scroll_for(gesture, ev, phased, start, sub_detent);
        }
        self.finish_web_wheel_phase(ev, true);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    fn finish_web_wheel_phase(&mut self, ev: WheelEvent, _claimed: bool) {
        if ev.phase == GesturePhase::Ended {
            if ev.cancelled {
                self.wheel_cancelled();
            } else {
                self.wheel_ended();
            }
        }
    }

    /// Effective notch-easing curve for `gesture`: the scoped [`Tx::forward_wheel_with`] curve
    /// when active on `gesture`, otherwise the runtime-wide `ScrollTables::wheel_curve`.
    #[inline]
    pub(crate) fn wheel_curve_for(&self, gesture: Attempt) -> crate::WheelCurve {
        self.scroll
            .wheel_lock
            .forward_curve_of(gesture)
            .unwrap_or_else(|| self.scroll.wheel_curve())
    }

    /// Resolves an active [`Tx::forward_wheel_to`] target bound to `gesture` into a live
    /// [`WheelStart`]. Returns `None` when `gesture` has not been forwarded; returns
    /// `Some(WheelStart::At(None))` when the forwarded node unmounted, started exiting, or became
    /// blocked by a modal mid-gesture so follow-up deltas never leak onto `(ev.x, ev.y)`.
    #[doc(hidden)] pub fn wheel_forward_start(&self, gesture: Attempt) -> Option<WheelStart> {
        let id = self.scroll.wheel_forward_of(gesture)?;
        let node = self
            .tree
            .slot_of_id(id)
            .filter(|&i| !self.subtree_exiting(i) && self.wheel_allowed(i));
        Some(WheelStart::At(node))
    }

    /// `on_wheel` handlers walking up from `start`, honoring [`crate::El::modal_wheel_through`] for
    /// outside starts without ever bubbling out of a modal's own surface.
    fn wheel_gesture_chain_from(&self, start: Option<usize>) -> Vec<types::NodePath> {
        let stay_in_modal = start.is_some_and(|s| self.modal_member(s));
        let mut chain = Vec::new();
        let mut at = start;
        while let Some(i) = at {
            let ok = if stay_in_modal { self.allowed(i) } else { self.wheel_allowed(i) };
            if self.subtree_exiting(i) || !ok { break; }
            let n = self.tree.node(i);
            if !self.node_disabled(i) && n.handlers.gestures.as_deref().is_some_and(|g| g.wheel.is_some()) {
                chain.push(n.path.clone());
            }
            if n.handlers.get().is_some_and(|h| h.modal.is_some()) { break; }
            at = n.parent();
        }
        chain
    }

    /// Queues `ev` for the `on_wheel` handlers it may go to (`None`), or leaves it to scrolling
    /// now, with where its chain starts when that was already found on the way.
    #[doc(hidden)] pub fn offer_wheel(&mut self, gesture: Attempt, ev: WheelEvent, sub_detent: bool) -> Option<WheelStart> {
        // A delta queued this frame may yet be taken: later ones wait their turn behind it.
        let pending = self.wheel_queued(Some(gesture));
        if !pending && let Some(start) = self.wheel_forward_start(gesture) {
            return Some(start);
        }
        let (scrolls, handled) = match self.scroll.wheel_owner() {
            WheelOwner::Vertical | WheelOwner::Horizontal(_) => (true, false),
            WheelOwner::Handler(_) => (false, true),
            WheelOwner::Unpicked { .. } => (false, false),
        };
        if scrolls && !pending {
            return Some(WheelStart::Unknown);
        }
        let start = if handled {
            WheelStart::Unknown
        } else {
            WheelStart::At(self.wheel_chain_start(ev.x, ev.y))
        };
        let chain = match start {
            WheelStart::At(s) => Some(self.wheel_gesture_chain_from(s)),
            WheelStart::Unknown => None,
        };
        if chain.as_ref().is_some_and(Vec::is_empty) && !handled && !pending {
            return Some(start);
        }
        let phased = self.scroll.wheel_phased();
        self.frame.queue.push(Action::Wheel(Box::new(crate::runtime::input::action::WheelAction {
            gesture,
            chain,
            ev,
            phased, sub_detent,
        })));
        None
    }

    /// A queued wheel delta: a forwarded gesture routes straight to its target viewport;
    /// otherwise the handler holding its gesture hears it, else each handler under the pointer
    /// until one takes it, else it scrolls. If the owning handler declines (returns `false`)
    /// without calling [`Tx::release_wheel_owner`], the delta bubbles up its ancestors and then
    /// scrolls as usual; calling [`Tx::release_wheel_owner`] re-dispatches against the live hit
    /// chain at `(ev.x, ev.y)`; calling [`Tx::forward_wheel_to`] hands the event and gesture
    /// ownership to the nearest-scope viewport named by `key`. Each queued delta keeps its own
    /// gesture's turn and axis policy, so one queued before a newer gesture began still reaches
    /// the owner its own gesture picked.
    #[doc(hidden)] pub fn run_wheel(
        &mut self,
        app: &mut dyn AppDriver,
        gesture: Attempt,
        chain: Option<Vec<types::NodePath>>,
        ev: WheelEvent,
        phased: bool, sub_detent: bool,
        tx: &mut Tx,
    ) -> bool {
        self.run_wheel_inner(app, gesture, chain, ev, phased, sub_detent, tx, true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_wheel_inner(
        &mut self,
        app: &mut dyn AppDriver,
        gesture: Attempt,
        chain: Option<Vec<types::NodePath>>,
        ev: WheelEvent,
        phased: bool, sub_detent: bool,
        tx: &mut Tx,
        observe: bool,
    ) -> bool {
        use rune_present::timing::stage::PointerHandled;

        self.scroll.sync_wheel_gesture(gesture);
        if let Some(start) = self.wheel_forward_start(gesture) {
            self.apply_wheel_prefs(tx);
            let scroll_fp = observe.then(|| self.scroll_obs_fingerprint()).flatten();
            self.wheel_scroll_for(gesture, ev, phased, start, sub_detent);
            if let Some(fp) = scroll_fp {
                let handled = if self.scroll_obs_fingerprint() != Some(fp) {
                    PointerHandled::BuiltIn
                } else {
                    PointerHandled::None
                };
                self.emit_observed_scroll(ev.x, ev.y, None, handled);
            }
            return false;
        }
        let mut commit = WheelCommit::default();
        let mut visited: Vec<types::NodePath> = Vec::new();
        let outcome = match self.scroll.wheel_owner_of(gesture).cloned() {
            Some(WheelOwner::Handler(path)) => {
                match self.call_wheel(app, &path, ev, tx, &mut commit) {
                    WheelCall::Took => {
                        self.scroll.wheel_lock.clear_policy_owner(gesture);
                        self.scroll.wheel_lock.set_forward_curve(gesture, None);
                        let target = self
                            .has_window_pointer_hook()
                            .then(|| self.live_index(&path))
                            .flatten();
                        WheelOutcome::Taken(target)
                    }
                    WheelCall::Forward { from, key, event, curve, keep_handler } => {
                        self.forward_wheel_target(gesture, from, &path, &key, ev, event, curve, keep_handler, phased)
                    }
                    WheelCall::Release => {
                        visited.push(path.into());
                        self.reset_released_wheel(gesture);
                        let live = self.wheel_gesture_chain_from(self.wheel_chain_start(ev.x, ev.y));
                        self.dispatch_wheel_chain(
                            app,
                            gesture,
                            live,
                            ev,
                            phased,
                            tx,
                            &mut commit,
                            &mut visited,
                        )
                    }
                    WheelCall::Declined => {
                        visited.push(path.as_str().into());
                        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
                        self.scroll.wheel_lock.set_forward_curve(gesture, None);
                        let parent = self.live_index(&path).and_then(|i| {
                            let n = self.tree.node(i);
                            if n.handlers.get().is_some_and(|h| h.modal.is_some()) { return None; }
                            let p = n.parent()?;
                            (!self.modal_member(i) || self.modal_member(p)).then_some(p)
                        });
                        let rest = self.wheel_gesture_chain_from(parent);
                        self.dispatch_wheel_chain(
                            app,
                            gesture,
                            rest,
                            ev,
                            phased,
                            tx,
                            &mut commit,
                            &mut visited,
                        )
                    }
                    WheelCall::Gone => {
                        self.reset_released_wheel(gesture);
                        if phased && gesture == self.scroll.wheel_gesture() {
                            self.trackpad_lost();
                        }
                        let live = self.wheel_gesture_chain_from(self.wheel_chain_start(ev.x, ev.y));
                        self.dispatch_wheel_chain(
                            app,
                            gesture,
                            live,
                            ev,
                            phased,
                            tx,
                            &mut commit,
                            &mut visited,
                        )
                    }
                }
            }
            Some(WheelOwner::Unpicked { .. }) => {
                let chain =
                    chain.unwrap_or_else(|| self.wheel_gesture_chain_from(self.wheel_chain_start(ev.x, ev.y)));
                self.dispatch_wheel_chain(
                    app,
                    gesture,
                    chain,
                    ev,
                    phased,
                    tx,
                    &mut commit,
                    &mut visited,
                )
            }
            _ => WheelOutcome::Scroll { start: WheelStart::Unknown, event: None, policy: None },
        };
        let (handled, target_idx) = match outcome {
            WheelOutcome::Scroll { start, event, policy } => {
                self.apply_wheel_prefs(tx);
                let scroll_fp = observe.then(|| self.scroll_obs_fingerprint()).flatten();
                // Queued from an earlier frame: what lies under the pointer may have moved since.
                let scroll_ev = event.as_deref().copied().unwrap_or(ev);
                self.wheel_scroll_for(gesture, scroll_ev, phased, start, sub_detent);
                if let Some((handler_path, target_id)) = policy {
                    self.scroll.wheel_lock.set_forward_curve(gesture, None);
                    self.scroll.wheel_lock.park_policy_handler(gesture, target_id, handler_path);
                }
                let scrolled = scroll_fp.is_some_and(|fp| self.scroll_obs_fingerprint() != Some(fp));
                let handled = if scrolled { PointerHandled::BuiltIn } else { PointerHandled::None };
                (handled, None)
            }
            WheelOutcome::Taken(target) => {
                self.finish_taken_wheel_momentum(ev);
                (PointerHandled::Handler, target)
            }
            WheelOutcome::Drop => {
                self.finish_taken_wheel_momentum(ev);
                (PointerHandled::None, None)
            }
        };
        if observe {
            self.emit_observed_scroll(ev.x, ev.y, target_idx, handled);
        }
        commit.apply(tx)
    }

    fn finish_taken_wheel_momentum(&mut self, ev: WheelEvent) {
        if ev.phase == GesturePhase::Ended && (self.scroll.trackpad_momentum() || self.scroll.trackpad_state().is_active()) {
            if ev.cancelled {
                self.trackpad_lost();
            } else {
                self.trackpad_ended(self.now_clock());
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_wheel_chain(
        &mut self,
        app: &mut dyn AppDriver,
        gesture: Attempt,
        mut chain: Vec<types::NodePath>,
        ev: WheelEvent,
        phased: bool,
        tx: &mut Tx,
        commit: &mut WheelCommit,
        visited: &mut Vec<types::NodePath>,
    ) -> WheelOutcome {
        loop {
            let mut restarted = false;
            for path in chain {
                if visited.iter().any(|seen| seen == &path) {
                    continue;
                }
                match self.call_wheel(app, &path, ev, tx, commit) {
                    WheelCall::Took => {
                        let target = self
                            .has_window_pointer_hook()
                            .then(|| self.live_index(&path))
                            .flatten();
                        self.scroll
                            .set_wheel_owner(gesture, WheelOwner::Handler(path.into()));
                        return WheelOutcome::Taken(target);
                    }
                    WheelCall::Forward { from, key, event, curve, keep_handler } => {
                        return self.forward_wheel_target(gesture, from, &path, &key, ev, event, curve, keep_handler, phased);
                    }
                    WheelCall::Release => {
                        visited.push(path);
                        self.reset_released_wheel(gesture);
                        restarted = true;
                        break;
                    }
                    WheelCall::Declined => visited.push(path),
                    WheelCall::Gone => {}
                }
            }
            if !restarted {
                return WheelOutcome::Scroll { start: WheelStart::Unknown, event: None, policy: None };
            }
            chain = self.wheel_gesture_chain_from(self.wheel_chain_start(ev.x, ev.y));
        }
    }

    fn reset_released_wheel(&mut self, gesture: Attempt) {
        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
        self.scroll.clear_wheel_forward(gesture);
        self.scroll.wheel_lock.set_forward_curve(gesture, None);
        self.scroll.end_wheel_vertical();
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_wheel_target(
        &mut self,
        gesture: Attempt,
        from: usize,
        handler_path: &str,
        key: &str,
        ev: WheelEvent,
        custom: Option<Box<WheelEvent>>,
        curve: Option<crate::WheelCurve>,
        keep_handler: bool,
        phased: bool,
    ) -> WheelOutcome {
        self.scroll.clear_wheel_forward(gesture);
        self.scroll.wheel_lock.set_forward_curve(gesture, None);
        let Some(target) = self.wheel_scroll_viewport(from, key) else {
            self.scroll.set_wheel_owner(gesture, WheelOwner::default());
            return WheelOutcome::Drop;
        };
        let target_id = self.tree.node(target).id;
        let prev_owner = self
            .scroll
            .wheel_lock
            .take_policy_owner(gesture, target_id)
            .unwrap_or_default();
        self.scroll.set_wheel_owner(gesture, prev_owner);
        let custom = custom.map(|mut c| {
            c.x = ev.x;
            c.y = ev.y;
            c
        });
        let routed = custom.as_deref().copied().unwrap_or(ev);
        let (_, dy) = crate::runtime::scroll_x::shift_scroll_delta(routed);
        let now = self.now_clock();
        if self
            .scroll
            .wheel_vertical_run(now, routed.x, routed.y, dy, routed.mods, phased)
            != Some(target_id)
        {
            self.scroll.end_wheel_vertical();
        }
        self.scroll.wheel_lock.set_forward_curve(gesture, curve);
        let policy = if keep_handler {
            // Keep handler ownership on the gesture so subsequent deltas also pass through the
            // caller's policy instead of short-circuiting via wheel_forward.
            Some((handler_path.to_owned(), target_id))
        } else {
            self.scroll.set_wheel_forward(gesture, target_id);
            None
        };
        WheelOutcome::Scroll { start: WheelStart::At(Some(target)), event: custom, policy }
    }

    fn apply_wheel_prefs(&mut self, tx: &mut Tx) {
        if let Some(on) = tx.take_cold(|cold| &mut cold.wheel_glide) {
            self.set_wheel_glide(on);
        }
        if let Some(curve) = tx.take_cold(|cold| &mut cold.wheel_curve) {
            self.set_wheel_curve(curve);
        }
        if let Some(on) = tx.take_cold(|cold| &mut cold.trackpad_momentum) {
            self.set_trackpad_momentum(on);
        }
        if let Some(m) = tx.take_cold(|cold| &mut cold.trackpad_scroll_multiplier) { self.set_trackpad_scroll_multiplier(m); }
    }

    /// Element `path`'s `on_wheel` on `ev`, in its own points; [`WheelCall::Gone`] when gone.
    fn call_wheel(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        ev: WheelEvent,
        tx: &mut Tx,
        commit: &mut WheelCommit,
    ) -> WheelCall {
        let Some((i, f)) = self.tree.find_path(path, |i| {
            !self.subtree_exiting(i) && !self.subtree_unmounted(i) && self.wheel_allowed(i) && !self.node_disabled(i)
        }).and_then(|i| Some((i, self.tree.node(i).handlers.gestures.as_deref()?.wheel.clone()?))) else {
            return WheelCall::Gone;
        };
        tx.live_only = false;
        tx.local_only = false;
        let _ = tx.take_cold(|cold| &mut cold.retained_only);
        clear_wheel_forward_tx(tx);
        let prev = begin_gesture_motion(tx);
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let changed = Tx::took(f(app.states(), { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev }, tx), tx);
        finish_gesture_motion(tx, changed, wheel_snaps(ev), prev);
        if changed && self.is_node_local_only(i) {
            tx.local_only = true;
        }
        let (route, custom_ev, curve, keep_handler, retained_only) = match tx.cold.as_deref_mut() {
            Some(cold) => (
                cold.wheel_route.take(),
                cold.wheel_forward_event.take(),
                cold.wheel_forward_curve.take(),
                std::mem::take(&mut cold.wheel_forward_keep_handler),
                !tx.live_only && cold.retained_only,
            ),
            None => (None, None, None, false, false),
        };
        commit.note(changed, tx.live_only, tx.local_only, retained_only);
        match route {
            Some(WheelRoute::ForwardTo(key)) => {
                WheelCall::Forward { from: i, key, event: custom_ev, curve, keep_handler }
            }
            Some(WheelRoute::Release) => WheelCall::Release,
            None if changed => WheelCall::Took,
            None => WheelCall::Declined,
        }
    }

    /// Handler-only two-finger touchscreen pan (`WheelEvent::touch == true`): consumes any
    /// per-call [`WheelRoute`] without touching `WheelLock` or scrolling viewports.
    #[doc(hidden)] pub fn call_touch_wheel(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        ev: WheelEvent,
        tx: &mut Tx,
    ) -> Option<bool> {
        let cancelled_end = ev.phase == crate::GesturePhase::Ended && ev.cancelled;
        let (i, f) = self.gesture_handler_at(path, cancelled_end, |g| g.wheel.clone())?;
        clear_wheel_forward_tx(tx);
        let prev = begin_gesture_motion(tx);
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let raw = f(app.states(), { let mut _ev = ev; _ev.x = x; _ev.y = y; _ev }, tx);
        let route = tx.take_cold(|cold| &mut cold.wheel_route);
        clear_wheel_forward_tx(tx);
        let took = Tx::took(raw && !matches!(route, Some(WheelRoute::Release)), tx);
        finish_gesture_motion(tx, took, wheel_snaps(ev), prev);
        if took && self.is_node_local_only(i) {
            tx.local_only = true;
        }
        Some(took)
    }
}
