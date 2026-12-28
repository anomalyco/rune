//! `El::on_scroll_offset` and declarative `ScrollChromeDriver`: telling a scroll viewport's
//! watcher and kit scrollbar where this frame scrolled it, after the frame's scrolling steps and
//! before it draws, so live values set from it show in the same frame.
use super::*;
use crate::machine::Effects;
use crate::runtime::scroll_mode::{self, Event as ModeEvent};

mod end;
use end::{EndWatch, MotionCtx, MotionSnapshot};
use rune_el::runtime::scroll_watch::SCROLL_WATCH_STATE;

/// Inside an [`El::on_scroll_offset`](crate::El::on_scroll_offset) callback: whether a hand
/// moved this viewport's scroll offset (`scrolled`: the wheel, keys, a drag, their momentum or
/// an app's instant jump, but not following its bottom as content grows, a glide such as
/// `Tx::scroll_to_bottom`, or an anchor holding what's on screen), whether this frame ran an instant or settled
/// commit (`instant`), and the runtime's unscaled clock (`now`, the same clock [`Tx::clock`](crate::Tx::clock)
/// publishes).
#[doc(hidden)]
pub fn scroll_watch_state() -> (bool, bool, f64) { rune_el::runtime::scroll_watch::scroll_watch_state() }

enum PendingTell {
    Observer(
        std::rc::Rc<dyn Fn(crate::ScrollPos)>,
        crate::ScrollPos,
        bool,
    ),
    Return(std::rc::Rc<dyn crate::present::ScrollChromeDriver>, crate::ScrollPos, usize),
    Chrome(
        std::rc::Rc<dyn crate::present::ScrollChromeDriver>,
        crate::ScrollPos,
        bool,
        bool,
    ),
}

impl ScrollState {
    /// Destination `[x, y]` of an active glide or notched wheel ease (idle axis uses current
    /// offset), or `None` at rest and during velocity-only momentum.
    #[inline]
    #[doc(hidden)] pub fn active_target(&self) -> Option<[f32; 2]> {
        let tx = match self.x.motion {
            XMotion::Glide { aim, .. } => Some(aim),
            XMotion::Wheel(c) if !c.done() => Some(c.target()),
            _ => None,
        };
        let ty = match self.mode {
            ScrollMode::Glide { to, .. } => Some(to.offset().unwrap_or(self.max)),
            ScrollMode::Wheel { curve, .. } if !curve.done() => Some(curve.target()),
            _ => None,
        };
        if tx.is_none() && ty.is_none() {
            return None;
        }
        Some([
            tx.unwrap_or(self.x.offset) as f32,
            ty.unwrap_or(self.offset + f64::from(self.slack.height())) as f32,
        ])
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn viewport_scroll_pos(
    tree: &types::TreeState,
    n: &Node,
    geom: types::NodeGeom<'_>,
    scene: &Scene,
    offset: [f32; 2],
    max: [f32; 2],
    source: crate::ScrollSource,
    motion: MotionSnapshot,
    held: bool,
) -> crate::ScrollPos {
    let (vw, vh) = geom.size(n); let viewport = [vw, vh];
    // The presented rect is snapped to the pixel grid; only a spring moves it further.
    let drawn = scene_access::presented(scene_access::SceneReadCtx::from_geom(tree, geom, scene), n.id).map_or(viewport, |p| {
        let near = |drawn: f32, target: f32| {
            if (drawn - target).abs() > 0.05 {
                drawn
            } else {
                target
            }
        };
        [near(p.rect.w, viewport[0]), near(p.rect.h, viewport[1])]
    });
    let direction = match n.flow() {
        crate::el::Flow::Ltr => crate::Direction::Ltr,
        crate::el::Flow::Rtl => crate::Direction::Rtl,
    };
    let mut pos = crate::ScrollPos::from_parts(offset, max, viewport, drawn, direction, source);
    pos.target = motion.target;
    pos.velocity = motion.velocity;
    pos.phase = motion.phase;
    pos.held = held;
    pos
}

impl RuntimeCore {
    /// Builds the canonical [`crate::ScrollPos`] reported for scroll viewport node `i` at
    /// `(offset_x, offset_y)` and `source`.
    #[inline]
    #[doc(hidden)] pub fn build_viewport_scroll_pos(
        &self,
        i: usize,
        offset: [f32; 2],
        max: [f32; 2],
        source: crate::ScrollSource,
    ) -> crate::ScrollPos {
        let n = self.tree.node(i);
        let ctx = MotionCtx::of(self);
        let motion = self.scroll.scrolls.get(&n.id).map_or_else(MotionSnapshot::default, |st| end::snapshot(n.id, st, ctx));
        let held = self.scroll.requests.has_hold_id(n.id);
        viewport_scroll_pos(&self.tree, n, self.geom(), &self.scene, offset, max, source, motion, held)
    }

    /// A keep resolves against drawn geometry. Refresh just the thumb before the
    /// compensated draw, without taking scroll input or calling observers again.
    #[doc(hidden)] pub fn project_kept_chrome(&mut self, instant: bool) -> bool {
        let mut changed = false;
        let mctx = MotionCtx::of(self);
        let lists = self.node_lists();
        for &i in &lists.on_scroll_offset {
            let n = self.tree.node(i);
            if n.hidden() { continue; }
            let Some(driver) = n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.scroll_chrome.as_ref()) else { continue };
            let held = self.scroll.requests.has_hold_id(n.id);
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else { continue };
            let prev = st.chrome_watch.told;
            let source = prev.map_or(crate::ScrollSource::None, |old| old.source);
            let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
            let max = [st.x.max as f32, st.max as f32];
            let at = viewport_scroll_pos(&self.tree, n, self.tree.geom(&self.commit.layout), &self.scene, offset, max, source, end::snapshot(n.id, st, mctx), held);
            if prev.is_some_and(|old| same_geometry(old, at)) {
                continue;
            }
            // Drivers without a geometry-only path still need the corrected offset
            // this frame. Fall back per driver, without replaying user callbacks.
            if !driver.project_kept_scroll(at) {
                let prev_ctx = SCROLL_WATCH_STATE.replace((false, instant, self.clock));
                driver.on_normal_scroll(at, false, instant, self.clock);
                SCROLL_WATCH_STATE.set(prev_ctx);
            }
            st.chrome_watch.note_pose_told(at);
            changed = true;
        }
        changed
    }

    // Only needed when the return interrupts a thumb length spring. The
    // binding holds its goal; read the last painted slot relative to its track.
    fn drawn_thumb_slot(&self, viewport: usize) -> Option<[f32; 2]> {
        // The scene already advanced the independent spring this tick. Use
        // the previous paint, matching IDs even if a row just remounted.
        let owner = self.tree.node(viewport).parent()?;
        let path = crate::child_path(&self.tree.node(owner).path, "scroll-bar");
        let painted = |path: &str| {
            let id = self.tree.id_of_path(path)?;
            let i = self.tree.index_of_id(id)?;
            self.tree.built_slot_of_id(i, id)
        };
        let track = painted(&path)?;
        let slot = painted(&crate::child_path(&path, "thumb-slot"))?;
        let a = self.spatial_offset_xywh(track, *self.paint.drawn.get(track)?);
        let b = self.spatial_offset_xywh(slot, *self.paint.drawn.get(slot)?);
        let scale = self.paint.drawn_scale_at(track);
        (scale > 1e-4 && b[3] > 0.0).then(|| [(b[1] - a[1]) / scale, b[3] / scale])
    }

    /// Calls each viewport's `on_scroll_offset` (and declarative `scroll_chrome`) whose offset or
    /// extent moved, that is new, or whose handler/driver is; true when it called any.
    #[doc(hidden)] pub fn tell_scroll_offsets(&mut self, instant: bool) -> bool {
        let now = self.clock;
        let mut noted_tx = false;
        let mut calls: Vec<PendingTell> = Vec::new();
        let mctx = MotionCtx::of(self);
        let coast_id = match mctx.touch {
            Some(super::touch::TouchScroll::Coasting { id, .. }) => Some(id),
            _ => None,
        };
        let lists = self.node_lists();
        for &i in &lists.on_scroll_offset {
            let n = self.tree.node(i);
            if n.hidden() {
                continue;
            }
            let obs = n.handlers.get().and_then(|h| h.on_scroll_offset.as_ref());
            let chrome = n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.scroll_chrome.as_ref());
            if obs.is_none() && chrome.is_none() {
                continue;
            }
            let phased_for_vp = chrome.is_some() && self.scroll.wheel_phased_carries(n.id, now);
            let held = self.scroll.requests.has_hold_id(n.id);
            let Some(st) = self.scroll.scrolls.get_mut(&n.id) else {
                continue;
            };
            let wheel_active = st.mode.wheel().is_some();
            let (by_hand, source) = match scroll_mode::step(&mut st.mode, ModeEvent::Take)
                .into_iter()
                .next()
            {
                Some(scroll_mode::Effect::Tell { by_hand, source }) => (by_hand, source),
                None => (false, crate::ScrollSource::None),
            };
            if n.handlers.get().is_some_and(|h| {
                h.on_scroll_offset_tx.is_some() || h.on_scroll_end.is_some() || h.on_scroll_end_tx.is_some()
            }) {
                st.tx_watch.note_frame_source(source);
                noted_tx |= st.tx_watch.is_active();
            }
            let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
            let max = [st.x.max as f32, st.max as f32];
            let at = viewport_scroll_pos(&self.tree, n, self.tree.geom(&self.commit.layout), &self.scene, offset, max, source, end::snapshot(n.id, st, mctx), held);
            // Preserve canonical delivery order: user `on_scroll_offset` runs strictly before kit chrome.
            if let Some(f) = obs {
                for effect in step(
                    &mut st.watch,
                    Event::Seen {
                        at,
                        handler: Some(f),
                        by_hand,
                    },
                ) {
                    let Effect::Tell { at, scrolled } = effect;
                    calls.push(PendingTell::Observer(f.clone(), at, scrolled));
                }
            }
            if let Some(c) = chrome {
                let suppress_glide = by_hand
                    || wheel_active
                    || phased_for_vp
                    || coast_id == Some(n.id);
                for effect in step_chrome(&mut st.chrome_watch, at, c, by_hand) {
                    let Effect::Tell { at, scrolled } = effect;
                    // This driver follows the viewport directly, including when
                    // a retained layer is armed. It never starts a length spring.
                    if !by_hand && !scrolled && !phased_for_vp && coast_id != Some(n.id)
                        && st.mode.returning_to_end(st.max)
                        && matches!(at.source, crate::ScrollSource::Programmatic | crate::ScrollSource::None)
                    {
                        calls.push(PendingTell::Return(c.clone(), at, i));
                        continue;
                    }
                    calls.push(PendingTell::Chrome(
                        c.clone(),
                        at,
                        scrolled,
                        scrolled || suppress_glide,
                    ));
                }
            }
        }
        if noted_tx {
            self.scroll.has_tx_watch = true;
        }
        for call in &calls {
            match call {
                PendingTell::Observer(f, at, scrolled) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((*scrolled, instant, now));
                    f(*at);
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
                PendingTell::Return(c, at, i) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((false, instant, now));
                    c.on_return_scroll(*at, instant, now, &|| self.drawn_thumb_slot(*i));
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
                PendingTell::Chrome(c, at, scrolled, suppress_glide) => {
                    let prev_ctx = SCROLL_WATCH_STATE.replace((*scrolled, instant, now));
                    c.on_normal_scroll(*at, *suppress_glide, instant, now);
                    SCROLL_WATCH_STATE.set(prev_ctx);
                }
            }
        }
        !calls.is_empty()
    }

    /// Invokes each viewport's `El::on_scroll_offset_state` / `El::on_scroll_offset_handler`
    /// whose scroll geometry changed since it was last reported, passing `States` and `&mut Tx`.
    ///
    /// Returns `true` when any callback triggered a follow-up frame (state mutation commit,
    /// pending `Tx` work, or `Live` wake). When a callback calls `Tx::live_only`, view commits
    /// are skipped while non-view transaction requests (such as `Tx::set_title`) still latch.
    #[doc(hidden)]
    pub fn report_scroll_offset_tx(&mut self, app: &mut dyn AppDriver) -> bool {
        let lists = self.node_lists();
        if lists.on_scroll_offset_tx.is_empty() && !self.scroll.has_tx_watch {
            return false;
        }
        if self.scroll.has_tx_watch {
            // Reset cached delivery state when a viewport detaches its `on_scroll_offset_tx`
            // observer (without resetting ordinary same-viewport closure rebuilds), so later
            // reattachment at an unchanged scroll geometry delivers cleanly.
            let mut still_armed = false;
            for (&id, st) in &mut self.scroll.scrolls {
                if !st.tx_watch.is_active() {
                    continue;
                }
                let (has_tx, has_end) = self
                    .tree
                    .index_of_id(id)
                    .and_then(|idx| self.tree.get_node(idx))
                    .and_then(|n| n.handlers.get())
                    .map_or((false, false), |h| {
                        (h.on_scroll_offset_tx.is_some(), h.on_scroll_end.is_some() || h.on_scroll_end_tx.is_some())
                    });
                if !has_tx { st.tx_watch.clear_offset(); }
                if !has_end { st.tx_watch.end.clear(); }
                if has_tx || has_end {
                    still_armed = true;
                } else {
                    st.tx_watch.clear();
                }
            }
            self.scroll.has_tx_watch = still_armed;
        }
        if lists.on_scroll_offset_tx.is_empty() {
            return false;
        }
        let mctx = MotionCtx::of(self);
        let mut end_sync_calls: Vec<(crate::el::ScrollOffsetFn, crate::ScrollPos)> = Vec::new();
        let mut calls: Vec<(crate::el::ScrollOffsetTxFn, crate::ScrollPos, bool, NodeId)> =
            Vec::new();
        let mut any_tx_active = false;
        for &i in &lists.on_scroll_offset_tx {
            if self.subtree_exiting(i) {
                continue;
            }
            let node_local = self.is_node_local_only(i);
            let n = self.tree.node(i);
            if n.hidden() {
                continue;
            }
            let Some(h) = n.handlers.get() else { continue };
            let (tx_fn, end_fn, end_tx_fn) = (
                h.on_scroll_offset_tx.as_ref(),
                h.on_scroll_end.as_ref(),
                h.on_scroll_end_tx.as_ref(),
            );
            if tx_fn.is_none() && end_fn.is_none() && end_tx_fn.is_none() {
                continue;
            }
            let has_sync_watch = n
                .handlers
                .get()
                .is_some_and(|h| h.on_scroll_offset.is_some())
                || n.cold
                    .get()
                    .and_then(|c| c.rare.get())
                    .is_some_and(|r| r.scroll_chrome.is_some());
            let node_id = n.id;
            let held = self.scroll.requests.has_hold_id(node_id);
            let Some(st) = self.scroll.scrolls.get_mut(&node_id) else {
                continue;
            };
            let frame_source = st.tx_watch.take_frame_source();
            let source = if has_sync_watch {
                // `tell_scroll_offsets` already consumed the pre-keep `ScrollMode` source into
                // `frame_source`. Peek `st.mode.hand().source` non-destructively so a post-`build`
                // `follow_keeps()` adjustment still reports its real source alongside post-keep
                // geometry without stealing `st.mode` from coexisting `on_scroll_offset`.
                scroll_mode::merge_source(frame_source, st.mode.hand().source)
            } else {
                let mode_source = match scroll_mode::step(&mut st.mode, ModeEvent::Take)
                    .into_iter()
                    .next()
                {
                    Some(scroll_mode::Effect::Tell { source, .. }) => source,
                    None => crate::ScrollSource::None,
                };
                scroll_mode::merge_source(frame_source, mode_source)
            };
            let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
            let max = [st.x.max as f32, st.max as f32];
            let at = viewport_scroll_pos(&self.tree, n, self.tree.geom(&self.commit.layout), &self.scene, offset, max, source, end::snapshot(node_id, st, mctx), held);
            if let Some(f) = tx_fn && let Some(at) = step_tx(&mut st.tx_watch, at, f) {
                calls.push((f.clone(), at, node_local, node_id));
            }
            if (end_fn.is_some() || end_tx_fn.is_some())
                && st.tx_watch.end.step(at, st.frame_scroll_motion)
            {
                if let Some(f) = end_fn { end_sync_calls.push((f.clone(), at)); }
                if let Some(f) = end_tx_fn { calls.push((f.clone(), at, node_local, node_id)); }
            }
            any_tx_active |= st.tx_watch.is_active();
        }
        if any_tx_active {
            self.scroll.has_tx_watch = true;
        }
        let mut any_shared = false;
        let mut any_followup = false;
        if !end_sync_calls.is_empty() {
            let now = self.clock;
            for (f, at) in end_sync_calls {
                let prev_ctx = SCROLL_WATCH_STATE.replace((false, false, now));
                f(at);
                SCROLL_WATCH_STATE.set(prev_ctx);
            }
            any_followup |= self.live_pending();
        }
        if calls.is_empty() {
            return any_followup;
        }
        for (f, at, node_local, node_id) in calls {
            let mut one = self.transaction(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(
                    self.panic_location_capture_enabled(),
                );
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    f(app.states(), at, &mut one);
                })) {
                    drop(one);
                    let el_ctx = self
                        .tree
                        .index_of_id(node_id)
                        .and_then(|idx| self.tree.get_node(idx))
                        .map(|n| n.key.as_deref().unwrap_or(n.path.as_str()).to_owned());
                    self.handle_caught_panic_in(
                        app,
                        crate::runtime::panic_recovery::PanicPhase::Handler,
                        el_ctx.as_deref(),
                        payload,
                    );
                    self.commit.dirty = true;
                    self.commit.note_state_mutated();
                    any_shared = true;
                    any_followup = true;
                    break;
                }
            } else {
                f(app.states(), at, &mut one);
            }
            let local_only = std::mem::take(&mut one.local_only) || node_local;
            let live_only = std::mem::take(&mut one.live_only);
            let retained_only = one.take_cold(|cold| &mut cold.retained_only);
            if live_only {
                one.strip_live_only_motion();
                let dirty_before = self.commit.dirty;
                self.latch_requests(app, &mut one);
                self.schedule_tx_wakes(&mut one);
                self.frame.live_only_skips += 1;
                if self.frame.has_live_subscriptions() {
                    self.frame.live.set();
                }
                let had_work =
                    one.frame_work() || one.request_poll || (!dirty_before && self.commit.dirty);
                crate::runtime::input::action::merge(&mut self.frame.pending, one);
                any_followup |= had_work || self.live_pending();
            } else if retained_only {
                let all_owned_here = one.cold().is_some_and(|c| {
                    !c.retained_invalidations.is_empty()
                        && c.retained_invalidations
                            .iter()
                            .all(|t| self.commit.retained.owns_token(t))
                });
                self.latch_requests(app, &mut one);
                self.schedule_tx_wakes(&mut one);
                if !local_only {
                    any_shared = true;
                }
                crate::runtime::input::action::merge(&mut self.frame.pending, one);
                if !all_owned_here {
                    self.commit.dirty = true;
                    self.commit.note_state_mutated();
                } else {
                    self.commit.note_retained_state_mutated();
                }
                any_followup = true;
            } else {
                self.latch_requests(app, &mut one);
                self.schedule_tx_wakes(&mut one);
                if !local_only {
                    any_shared = true;
                }
                crate::runtime::input::action::merge(&mut self.frame.pending, one);
                self.commit.dirty = true;
                self.commit.note_state_mutated();
                any_followup = true;
            }
        }
        if any_shared {
            app.notify_state_changed();
        }
        any_followup
    }
}

/// What a viewport's `El::on_scroll_offset` has been told, and which of its handlers heard it.
#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct Watch {
    /// Where the viewport stood when the handler was last told.
    #[doc(hidden)] pub told: Option<crate::ScrollPos>,
    /// The handler that was told, held weakly: a rebuilt view's new handler hears where the
    /// viewport stands, though it didn't move. A weak reference keeps the old handler's
    /// allocation alive, so a later handler can't be built at its address and pass for it.
    #[doc(hidden)] pub handler: Option<std::rc::Weak<dyn Fn(crate::ScrollPos)>>,
}

/// Delivery state for a viewport's stateful `El::on_scroll_offset_state` /
/// `El::on_scroll_offset_handler` observer.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct TxWatch {
    /// Where the viewport stood when the stateful handler was last told.
    told: Option<crate::ScrollPos>,
    /// Weak pointer to the last handler that was told (tracked alongside `told` without re-firing
    /// on commit-rebuilt closures at an unchanged scroll geometry).
    handler:
        Option<std::rc::Weak<dyn Fn(crate::states::States<'_>, crate::ScrollPos, &mut crate::Tx)>>,
    /// Highest-priority scroll source consumed by `tell_scroll_offsets` earlier in this frame,
    /// preserved when a viewport carries both `on_scroll_offset` / `scroll_chrome` and
    /// `on_scroll_offset_tx`.
    frame_source: crate::ScrollSource,
    /// Settle state for `El::on_scroll_end` / `El::on_scroll_end_state` / `El::on_scroll_end_handler`.
    end: EndWatch,
}

impl std::fmt::Debug for TxWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TxWatch")
            .field("told", &self.told)
            .field("frame_source", &self.frame_source)
            .finish_non_exhaustive()
    }
}

impl TxWatch {
    #[inline]
    #[doc(hidden)]
    pub fn is_active(&self) -> bool {
        self.told.is_some()
            || self.handler.is_some()
            || self.frame_source != crate::ScrollSource::None
            || self.end.is_armed()
    }

    #[inline]
    fn clear_offset(&mut self) {
        self.told = None;
        self.handler = None;
    }

    #[inline]
    fn end_is_armed(&self) -> bool { self.end.is_armed() }

    #[inline]
    fn end_is_active(&self) -> bool { self.end.is_active() }

    #[inline]
    #[doc(hidden)]
    pub fn clear(&mut self) {
        self.told = None;
        self.handler = None;
        self.frame_source = crate::ScrollSource::None;
        self.end.clear();
    }

    #[inline]
    #[doc(hidden)]
    pub fn note_frame_source(&mut self, source: crate::ScrollSource) {
        self.frame_source = scroll_mode::merge_source(self.frame_source, source);
    }

    #[inline]
    #[doc(hidden)]
    pub fn take_frame_source(&mut self) -> crate::ScrollSource {
        std::mem::take(&mut self.frame_source)
    }

    #[inline]
    pub(super) fn told_held(&self) -> Option<bool> {
        self.told.map(|t| t.held)
    }
}

/// Independent delivery state for a viewport's declarative [`crate::present::ScrollChromeDriver`].
#[derive(Clone, Default)]
#[doc(hidden)] pub struct ChromeWatch {
    #[doc(hidden)] pub told: Option<crate::ScrollPos>,
    driver: Option<std::rc::Weak<dyn crate::present::ScrollChromeDriver>>,
}

impl std::fmt::Debug for ChromeWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChromeWatch")
            .field("told", &self.told)
            .finish_non_exhaustive()
    }
}

impl ChromeWatch {
    #[inline]
    #[doc(hidden)] pub fn note_pose_told(&mut self, at: crate::ScrollPos) {
        self.told = Some(at);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_told(&mut self) {
        self.told = None;
    }
}

#[doc(hidden)] pub enum Event<'a> {
    /// The viewport stands at `at`, its handler is `handler` (None when it has none), and a
    /// hand or an app's instant jump moved it since the last tell (`by_hand`).
    Seen {
        at: crate::ScrollPos,
        handler: Option<&'a std::rc::Rc<dyn Fn(crate::ScrollPos)>>,
        by_hand: bool,
    },
}

#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect {
    /// Call the handler with `at`; `scrolled` says a hand moved it since the last tell.
    Tell {
        at: crate::ScrollPos,
        scrolled: bool,
    },
}

/// Whether two scroll observations have the same viewport geometry, ignoring `source`, so
/// settling `source` back to `ScrollSource::None` on an idle frame never triggers an extra wake
/// or callback.
fn same_geometry(a: crate::ScrollPos, b: crate::ScrollPos) -> bool {
    a.offset == b.offset
        && a.max == b.max
        && a.viewport == b.viewport
        && a.drawn == b.drawn
        && a.direction == b.direction
}

/// Calls the handler when where the viewport stands changed, or when it is a new one that has
/// not heard it: the effect says what to tell it.
#[doc(hidden)] pub fn step(watch: &mut Watch, event: Event<'_>) -> Effects<Effect> {
    let Event::Seen {
        at,
        handler,
        by_hand,
    } = event;
    let Some(f) = handler else {
        return Effects::none();
    };
    let prev = watch.told;
    let changed = !prev.is_some_and(|old| same_geometry(old, at) && old.phase == at.phase && old.held == at.held);
    let new_handler = !watch
        .handler
        .as_ref()
        .is_some_and(|by| std::ptr::addr_eq(by.as_ptr(), std::rc::Rc::as_ptr(f)));
    if new_handler {
        watch.handler = Some(std::rc::Rc::downgrade(f));
    }
    if !changed && !new_handler {
        return Effects::none();
    }
    watch.told = Some(at);
    let scrolled = by_hand
        && prev.is_some_and(|old| {
            (old.offset[0] - at.offset[0]).abs() > 0.01
                || (old.offset[1] - at.offset[1]).abs() > 0.01
        });
    Effects::one(Effect::Tell { at, scrolled })
}

fn step_chrome(
    watch: &mut ChromeWatch,
    at: crate::ScrollPos,
    driver: &std::rc::Rc<dyn crate::present::ScrollChromeDriver>,
    by_hand: bool,
) -> Effects<Effect> {
    let prev = watch.told;
    let changed = !prev.is_some_and(|old| same_geometry(old, at));
    let new_driver = !watch
        .driver
        .as_ref()
        .is_some_and(|by| std::ptr::addr_eq(by.as_ptr(), std::rc::Rc::as_ptr(driver)));
    if new_driver {
        watch.driver = Some(std::rc::Rc::downgrade(driver));
    }
    if !changed && !new_driver {
        return Effects::none();
    }
    watch.told = Some(at);
    let scrolled = by_hand
        && prev.is_some_and(|old| {
            (old.offset[0] - at.offset[0]).abs() > 0.01
                || (old.offset[1] - at.offset[1]).abs() > 0.01
        });
    Effects::one(Effect::Tell { at, scrolled })
}

fn step_tx(
    watch: &mut TxWatch,
    at: crate::ScrollPos,
    handler: &crate::el::ScrollOffsetTxFn,
) -> Option<crate::ScrollPos> {
    let changed = !watch.told.is_some_and(|old| same_geometry(old, at) && old.phase == at.phase && old.held == at.held);
    let same_handler = watch
        .handler
        .as_ref()
        .is_some_and(|by| std::ptr::addr_eq(by.as_ptr(), std::rc::Rc::as_ptr(handler)));
    if !same_handler {
        watch.handler = Some(std::rc::Rc::downgrade(handler));
    }
    if !changed {
        return None;
    }
    watch.told = Some(at);
    Some(at)
}
