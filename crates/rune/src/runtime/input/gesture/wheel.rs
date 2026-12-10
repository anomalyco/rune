//! Wheel ownership routing for [`El::on_wheel`]: offering arriving deltas, running the locked
//! owner or live hit chain, and honouring per-call [`Tx::forward_wheel_to`] and
//! [`Tx::release_wheel_owner`] directives.
use super::*;
use crate::input::canvas_input::WheelRoute;

/// Outcome of calling a single element's `on_wheel` handler.
enum WheelCall {
    /// Element unmounted, started exiting, or became inert before dispatch.
    Gone,
    /// Handler returned `true` without setting a [`WheelRoute`] override.
    Took,
    /// Handler returned `false` without setting a [`WheelRoute`] override.
    Declined,
    /// Handler called [`Tx::forward_wheel_to`].
    Forward { from: usize, key: String },
    /// Handler called [`Tx::release_wheel_owner`].
    Release,
}

/// How [`RuntimeCore::run_wheel`] finishes routing the event once handler dispatch ends.
enum WheelOutcome {
    /// A handler claimed the event and owns `gesture`.
    Taken,
    /// Route to native scrolling starting at `WheelStart` (`Unknown` resolves under `(ev.x, ev.y)`,
    /// `At(Some(i))` starts from a resolved `Tx::forward_wheel_to` target).
    Scroll(WheelStart),
    /// A handler forwarded to a missing, exiting, or modal-blocked key: quiet no-op.
    Drop,
}

/// Tracks merged `changed` / `live_only` / `local_only` across multiple `on_wheel` handlers
/// invoked for one event (e.g. an owning handler that mutates state, calls
/// [`Tx::release_wheel_owner`], and hands off to another handler that uses [`Tx::live_only`]).
#[derive(Default)]
struct WheelCommit(u8);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<WheelCommit>() == 1);

impl WheelCommit {
    const CHANGED: u8 = 1 << 0;
    const ALL_LIVE_ONLY: u8 = 1 << 1;
    const ALL_LOCAL_ONLY: u8 = 1 << 2;

    fn note(&mut self, changed: bool, live_only: bool, local_only: bool) {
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
            self.0 = bits;
        } else {
            if !live_only {
                self.0 &= !Self::ALL_LIVE_ONLY;
            }
            if !local_only {
                self.0 &= !Self::ALL_LOCAL_ONLY;
            }
        }
    }

    fn apply(self, tx: &mut Tx) -> bool {
        let changed = self.0 & Self::CHANGED != 0;
        tx.live_only = changed && (self.0 & Self::ALL_LIVE_ONLY != 0);
        tx.local_only = changed && (self.0 & Self::ALL_LOCAL_ONLY != 0);
        changed
    }
}

impl RuntimeCore {
    /// Resolves an active [`Tx::forward_wheel_to`] target bound to `gesture` into a live
    /// [`WheelStart`]. Returns `None` when `gesture` has not been forwarded; returns
    /// `Some(WheelStart::At(None))` when the forwarded node unmounted, started exiting, or became
    /// blocked by a modal mid-gesture so follow-up deltas never leak onto `(ev.x, ev.y)`.
    pub(super) fn wheel_forward_start(&self, gesture: Attempt) -> Option<WheelStart> {
        let id = self.scroll.wheel_forward_of(gesture)?;
        let node = self
            .tree
            .node_index
            .get(&id)
            .copied()
            .filter(|&i| !self.subtree_exiting(i) && self.allowed(i));
        Some(WheelStart::At(node))
    }

    /// Queues `ev` for the `on_wheel` handlers it may go to (`None`), or leaves it to scrolling
    /// now, with where its chain starts when that was already found on the way.
    pub(super) fn offer_wheel(&mut self, gesture: Attempt, ev: WheelEvent) -> Option<WheelStart> {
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
            WheelStart::At(self.chain_start(ev.x, ev.y))
        };
        let chain = match start {
            WheelStart::At(s) => Some(self.gesture_chain_from(s, |g| g.wheel.is_some())),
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
            phased,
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
    pub(in crate::runtime) fn run_wheel(
        &mut self,
        app: &mut dyn AppDriver,
        gesture: Attempt,
        chain: Option<Vec<String>>,
        ev: WheelEvent,
        phased: bool,
        tx: &mut Tx,
    ) -> bool {
        self.scroll.sync_wheel_gesture(gesture);
        if let Some(start) = self.wheel_forward_start(gesture) {
            self.apply_wheel_prefs(tx);
            self.wheel_scroll_for(gesture, ev, phased, start);
            return false;
        }
        let mut commit = WheelCommit::default();
        let mut visited: Vec<String> = Vec::new();
        let outcome = match self.scroll.wheel_owner_of(gesture).cloned() {
            Some(WheelOwner::Handler(path)) => {
                match self.call_wheel(app, &path, ev, tx, &mut commit) {
                    WheelCall::Took => WheelOutcome::Taken,
                    WheelCall::Forward { from, key } => {
                        self.forward_wheel_target(gesture, from, &key, ev, phased)
                    }
                    WheelCall::Release => {
                        visited.push(path);
                        self.reset_released_wheel(gesture);
                        let live = self.gesture_chain(ev.x, ev.y, |g| g.wheel.is_some());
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
                        visited.push(path.clone());
                        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
                        let parent = self
                            .live_index(&path)
                            .and_then(|i| self.tree.nodes[i].parent());
                        let rest = self.gesture_chain_from(parent, |g| g.wheel.is_some());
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
                        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
                        let live = self.gesture_chain(ev.x, ev.y, |g| g.wheel.is_some());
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
                    chain.unwrap_or_else(|| self.gesture_chain(ev.x, ev.y, |g| g.wheel.is_some()));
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
            _ => WheelOutcome::Scroll(WheelStart::Unknown),
        };
        match outcome {
            WheelOutcome::Scroll(start) => {
                self.apply_wheel_prefs(tx);
                // Queued from an earlier frame: what lies under the pointer may have moved since.
                self.wheel_scroll_for(gesture, ev, phased, start);
            }
            WheelOutcome::Taken | WheelOutcome::Drop => {
                if ev.phase == GesturePhase::Ended && self.scroll.trackpad_momentum() {
                    if ev.cancelled {
                        self.trackpad_lost();
                    } else {
                        self.trackpad_ended(self.now_clock());
                    }
                }
            }
        }
        commit.apply(tx)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_wheel_chain(
        &mut self,
        app: &mut dyn AppDriver,
        gesture: Attempt,
        mut chain: Vec<String>,
        ev: WheelEvent,
        phased: bool,
        tx: &mut Tx,
        commit: &mut WheelCommit,
        visited: &mut Vec<String>,
    ) -> WheelOutcome {
        loop {
            let mut restarted = false;
            for path in chain {
                if visited.iter().any(|seen| seen == &path) {
                    continue;
                }
                match self.call_wheel(app, &path, ev, tx, commit) {
                    WheelCall::Took => {
                        self.scroll
                            .set_wheel_owner(gesture, WheelOwner::Handler(path));
                        return WheelOutcome::Taken;
                    }
                    WheelCall::Forward { from, key } => {
                        return self.forward_wheel_target(gesture, from, &key, ev, phased);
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
                return WheelOutcome::Scroll(WheelStart::Unknown);
            }
            chain = self.gesture_chain(ev.x, ev.y, |g| g.wheel.is_some());
        }
    }

    fn reset_released_wheel(&mut self, gesture: Attempt) {
        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
        self.scroll.clear_wheel_forward(gesture);
        self.scroll.end_wheel_vertical();
    }

    fn forward_wheel_target(
        &mut self,
        gesture: Attempt,
        from: usize,
        key: &str,
        ev: WheelEvent,
        phased: bool,
    ) -> WheelOutcome {
        self.scroll.set_wheel_owner(gesture, WheelOwner::default());
        self.scroll.clear_wheel_forward(gesture);
        let Some(target) = self.wheel_scroll_viewport(from, key) else {
            return WheelOutcome::Drop;
        };
        let target_id = self.tree.nodes[target].id;
        let (_, dy) = crate::runtime::scroll_x::shift_scroll_delta(ev);
        let now = self.now_clock();
        if self
            .scroll
            .wheel_vertical_run(now, ev.x, ev.y, dy, ev.mods, phased)
            != Some(target_id)
        {
            self.scroll.end_wheel_vertical();
        }
        self.scroll.set_wheel_forward(gesture, target_id);
        WheelOutcome::Scroll(WheelStart::At(Some(target)))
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
        let Some((i, f)) = self.gesture_handler(path, |g| g.wheel.clone()) else {
            return WheelCall::Gone;
        };
        tx.live_only = false;
        tx.local_only = false;
        drop(tx.take_cold(|cold| &mut cold.wheel_route));
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let changed = Tx::took(f(app.states(), WheelEvent { x, y, ..ev }, tx), tx);
        if changed && self.is_node_local_only(i) {
            tx.local_only = true;
        }
        let route = tx.take_cold(|cold| &mut cold.wheel_route);
        commit.note(changed, tx.live_only, tx.local_only);
        match route {
            Some(WheelRoute::ForwardTo(key)) => WheelCall::Forward { from: i, key },
            Some(WheelRoute::Release) => WheelCall::Release,
            None if changed => WheelCall::Took,
            None => WheelCall::Declined,
        }
    }

    /// Handler-only two-finger touchscreen pan (`WheelEvent::touch == true`): consumes any
    /// per-call [`WheelRoute`] without touching `WheelLock` or scrolling viewports.
    pub(super) fn call_touch_wheel(
        &mut self,
        app: &mut dyn AppDriver,
        path: &str,
        ev: WheelEvent,
        tx: &mut Tx,
    ) -> Option<bool> {
        let (i, f) = self.gesture_handler(path, |g| g.wheel.clone())?;
        drop(tx.take_cold(|cold| &mut cold.wheel_route));
        let [x, y] = self.to_local(i, ev.x, ev.y);
        let raw = f(app.states(), WheelEvent { x, y, ..ev }, tx);
        let route = tx.take_cold(|cold| &mut cold.wheel_route);
        let took = Tx::took(raw && !matches!(route, Some(WheelRoute::Release)), tx);
        if took && self.is_node_local_only(i) {
            tx.local_only = true;
        }
        Some(took)
    }
}

#[cfg(test)]
#[path = "wheel_tests.rs"]
mod tests;
