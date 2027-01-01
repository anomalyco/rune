//! Requests that outlive a commit: `Tx::keep_on_screen` anchors, a fold's row held below its
//! header, and `Tx::scroll_into_view`/`Tx::scroll_center` reveals. One [`Request`] and one
//! [`Requests::step`] own their life, so which request a viewport keeps, and when it gives way
//! to another, is answered in one place instead of five scans across three files.
//!
//! They are stored in two lanes because they are consumed apart: the paint pass reads only
//! keeps, and the nested commit that remounts virtual rows lifts only the keeps out, leaving
//! the reveals' buffer where it is.
//!
//! Events that test every request on every frame are types of their own, generic over what
//! they measure, so a caller's measurements compile into the loop with no indirect call.
use super::sticky::{Hold, Keep, Reveal};
use super::{AppDriver, Commit, HashMap, NodeId, RuntimeCore, ScrollKeyAnchor, ScrollRequest, ScrollState, Tx, element_path, scroll_x};
use crate::machine::{Attempt, Effects};

/// Per-gesture web wheel claim latched on a gesture's first non-zero delta so browser
/// passthrough (e.g. sideways trackpad Back/Forward swipes) and mid-gesture edge hits stay
/// consistent for the entire gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub enum WebWheelClaim {
    /// Rune owns this gesture (handler, modal, pointer lock, scrollable viewport, or contained overscroll).
    Claimed,
    /// Rune left this gesture to the browser (`horizontal`: x vs y; `positive`: opening delta sign).
    Unclaimed { horizontal: bool, positive: bool },
}

/// Retained scroll viewports, wheel gesture locking, scroll requests and per-frame sticky state.
/// Ordered hot-first under `#[repr(C)]` so per-node sticky vectors and `scrolls` stay contiguous.
#[repr(C)]
#[doc(hidden)] pub struct ScrollTables {
    /// Each node's sticky shift `[dx, dy]` this frame (points), while `has_sticky`.
    #[doc(hidden)] pub stuck: Vec<[f32; 2]>,
    #[doc(hidden)] pub sticky_nodes: super::sticky::StickyIndex,
    /// Per node, what its children stick within: the nearest vertical viewport's top and
    /// bottom, then the node's own content box top and bottom (unscaled points), while
    /// `has_sticky`.
    #[doc(hidden)] pub sticky_frame: crate::runtime::paint::inh::StickyFrameTable,
    /// Containers whose scrolled children fade beside/below stuck siblings (`ScrollFade::below_sticky`),
    /// with the pre-band paint clip edges those stuck children keep.
    #[doc(hidden)] pub sticky_bands: Vec<super::edge::StickyBand>,
    /// Actual section height lost when a fold retargets shut, keyed by (fold, section).
    #[doc(hidden)] pub fold_sections: HashMap<(NodeId, NodeId), f32>,
    #[doc(hidden)] pub scrolls: HashMap<NodeId, ScrollState>,
    /// `Tx::keep_on_screen` across the commit underway, and `Tx::scroll_into_view` requests that
    /// follow their target while growth/layout springs run.
    #[doc(hidden)] pub requests: Requests,
    /// The axis the current wheel or trackpad gesture scrolls (`runtime/scroll/x.rs`).
    #[doc(hidden)] pub wheel_lock: scroll_x::WheelLock,
    /// Phased trackpad pan and release-velocity state machine (`runtime/scroll/trackpad.rs`).
    trackpad: super::trackpad::State,
    /// Frame-paced edge auto-scroll of viewports under an active in-app drag (`runtime/scroll/drag_edge.rs`).
    #[doc(hidden)] pub drag_edge: super::drag_edge::DragEdgeScroll,
    /// Synthesize trackpad rubber-band and release coasting for hosts without OS momentum.
    trackpad_momentum: bool,
    pub(crate) physics: super::physics::PhysicsState,
    pub(crate) key_scroll: crate::KeyScroll, pub(crate) focus_reveal: crate::FocusReveal,
    /// Whole notches of a mouse wheel ease where the platform's browsers do (`Runtime::set_wheel_glide`).
    wheel_glide: bool,
    /// Easing curve used for whole mouse-wheel notches (`App::wheel_curve` / `Tx::set_wheel_curve`).
    wheel_curve: crate::WheelCurve,
    /// Optional override for window points scrolled per mouse-wheel line/notch (`None` = platform default).
    wheel_line: Option<f32>, trackpad_scroll_multiplier: f32,
    /// Active `Tx::forward_wheel_to` target bound to its gesture `Attempt`, so follow-up deltas
    /// (including after a zero-delta `Began`, diagonal slop, edge reversal, or mouse drift past
    /// `RUN_SLOP`) keep resolving from the forwarded viewport instead of `(ev.x, ev.y)`.
    wheel_forward: Option<(Attempt, NodeId)>,
    /// Per-gesture web wheel claim latched on the first non-zero delta of a wheel gesture.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    web_wheel_claim: Option<(Attempt, WebWheelClaim)>,
    /// Opt-in gesture-phase inference for unphased precise browser wheel events.
    pub(crate) web_wheel_phase: super::trackpad::web_phase::WebWheelPhase,
    pub(crate) touch_lift: super::touch::lift::LiftPhase,
    /// Reusable scratch buffers for `SnapPhase` sampling and pinned-reflow row matching.
    #[doc(hidden)] pub snap_scratch: super::drawn::SnapScratch,
    /// `(viewport_id, stop_offset)` pairs for `El::stick_bottom_stop_at` pre-paint re-anchoring.
    #[doc(hidden)] pub stop_reanchor: Vec<(NodeId, f64)>,
    /// Outer-frame ID (`FrameState::last_outer_frame_id`) stamped on any scroll motion or landing.
    #[doc(hidden)] pub scroll_motion_frame: u64,
    #[doc(hidden)] pub clamp_pending: bool,
    #[doc(hidden)] pub has_tx_watch: bool,
    #[doc(hidden)] pub tell_followups: u8,
    #[doc(hidden)] pub scoped_anchors_skipped: bool,
    #[doc(hidden)] pub scoped_anchor_skips: Vec<(crate::runtime::types::NodeSlot, NodeId)>,
}

impl ScrollTables {
    // Single-caller constructor for `RuntimeCore::new`; inlined to preserve paint-walk CGU layout.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            stuck: Vec::new(),
            sticky_nodes: Default::default(),
            sticky_frame: crate::runtime::paint::inh::StickyFrameTable::new(),
            sticky_bands: Vec::new(),
            fold_sections: HashMap::default(),
            scrolls: HashMap::default(),
            requests: Default::default(),
            wheel_lock: Default::default(),
            trackpad: super::trackpad::State::Idle,
            drag_edge: Default::default(),
            trackpad_momentum: false,
            physics: Default::default(), key_scroll: crate::KeyScroll::new(), focus_reveal: crate::FocusReveal::new(),
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None, trackpad_scroll_multiplier: 1.0,
            wheel_forward: None,
            web_wheel_claim: None,
            web_wheel_phase: Default::default(),
            touch_lift: Default::default(),
            snap_scratch: Default::default(),
            stop_reanchor: Vec::new(),
            scroll_motion_frame: 0,
            clamp_pending: false,
            has_tx_watch: false,
            tell_followups: 0,
            scoped_anchors_skipped: false,
            scoped_anchor_skips: Vec::new(),
        }
    }

    /// Whether whole notches of a mouse wheel ease rather than jump.
    #[inline]
    #[doc(hidden)] pub fn wheel_glides(&self, reduced_motion: bool, settled: bool) -> bool {
        self.wheel_glide && !reduced_motion && !settled
    }

    #[inline] #[doc(hidden)] pub fn wheel_glide(&self) -> bool { self.wheel_glide }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_glide(&mut self, on: bool) {
        self.wheel_glide = on;
    }

    #[inline] #[doc(hidden)] pub fn trackpad_momentum(&self) -> bool { self.trackpad_momentum }

    #[inline]
    #[doc(hidden)] pub fn set_trackpad_momentum(&mut self, on: bool) {
        self.trackpad_momentum = on;
    }

    #[inline]
    #[doc(hidden)] pub fn trackpad_state(&self) -> super::trackpad::State {
        self.trackpad
    }

    #[inline]
    #[doc(hidden)] pub fn trackpad_mut(&mut self) -> &mut super::trackpad::State {
        &mut self.trackpad
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_curve(&self) -> crate::WheelCurve {
        self.wheel_curve
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_curve(&mut self, curve: crate::WheelCurve) {
        self.wheel_curve = curve;
    }

    /// Whether any scroll viewport currently has an in-flight notched wheel ease on either axis.
    #[inline]
    #[doc(hidden)] pub fn has_active_wheel_ease(&self) -> bool {
        self.scrolls.values().any(|st| st.mode.wheel().is_some() || matches!(st.x.motion, super::XMotion::Wheel(_)))
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_line(&self) -> Option<f32> {
        self.wheel_line
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_line(&mut self, points: Option<f32>) {
        self.wheel_line = points.and_then(rune_el::runtime_pods::app::normalize_wheel_line);
    }
    #[inline] #[doc(hidden)] pub fn trackpad_scroll_multiplier(&self) -> f32 { self.trackpad_scroll_multiplier }
    #[inline] #[doc(hidden)] pub fn set_trackpad_scroll_multiplier(&mut self, m: f32) { self.trackpad_scroll_multiplier = rune_el::runtime_pods::app::normalize_trackpad_scroll_multiplier(m); }

    #[inline]
    #[doc(hidden)] pub fn wheel_gesture(&self) -> Attempt {
        self.wheel_lock.gesture
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_momentum(&self) -> bool {
        self.wheel_lock.momentum()
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_phased(&self) -> bool {
        self.wheel_lock.phased()
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wheel_active_phased(&self, now: f64) -> bool {
        self.wheel_lock.active_phased(now)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_phased_carries(&self, id: NodeId, now: f64) -> bool {
        self.wheel_lock.phased_carries_viewport(id, now)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_precise_on(&self, id: NodeId, now: f64) -> bool {
        self.wheel_lock.wheel_precise_on(id, now)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_phased_carrying(&self, now: f64) -> bool {
        self.wheel_lock.phased_carrying(now)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_phased_hover_hold_due(&self, now: f64) -> Option<f64> {
        self.wheel_lock.phased_hover_hold_due(now)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_notched(&mut self, now: f64, notch: bool, known: bool) -> bool {
        self.wheel_lock.notched(now, notch, known)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn wheel_would_be_notched(&self, now: f64, notch: bool, known: bool) -> bool {
        self.wheel_lock.would_be_notched(now, notch, known)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_owner(&self) -> &scroll_x::WheelOwner {
        self.wheel_lock.owner()
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_owner_of(&self, gesture: Attempt) -> Option<&scroll_x::WheelOwner> {
        self.wheel_lock.owner_of(gesture)
    }

    #[inline]
    #[doc(hidden)] pub fn sync_wheel_gesture(&mut self, gesture: Attempt) {
        self.wheel_lock.sync_gesture(gesture);
    }

    #[inline]
    #[doc(hidden)] pub fn set_wheel_owner(&mut self, gesture: Attempt, owner: scroll_x::WheelOwner) {
        self.wheel_lock.set_owner(gesture, owner);
    }

    /// Active `Tx::forward_wheel_to` target bound to `gesture`, if any.
    #[inline]
    #[doc(hidden)] pub fn wheel_forward_of(&self, gesture: Attempt) -> Option<NodeId> {
        self.wheel_forward.and_then(|(g, id)| (g == gesture).then_some(id))
    }

    /// Binds `gesture`'s scroll routing to viewport node `id` (`Tx::forward_wheel_to`).
    #[inline]
    #[doc(hidden)] pub fn set_wheel_forward(&mut self, gesture: Attempt, id: NodeId) {
        self.wheel_forward = Some((gesture, id));
    }

    /// Clears any `Tx::forward_wheel_to` target bound to `gesture`.
    #[inline]
    #[doc(hidden)] pub fn clear_wheel_forward(&mut self, gesture: Attempt) {
        if self.wheel_forward.is_some_and(|(g, _)| g == gesture) {
            self.wheel_forward = None;
        }
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn web_wheel_claim_of(&self, gesture: Attempt) -> Option<WebWheelClaim> {
        self.web_wheel_claim.and_then(|(g, claim)| (g == gesture).then_some(claim))
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn set_web_wheel_claim(&mut self, gesture: Attempt, claim: WebWheelClaim) {
        self.web_wheel_claim = Some((gesture, claim));
    }

    #[inline]
    #[doc(hidden)] pub fn clear_web_wheel_claim(&mut self) {
        self.web_wheel_claim = None;
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_vertical_run(&mut self, now: f64, x: f32, y: f32, dy: f32, mods: crate::Mods, phased: bool) -> Option<NodeId> {
        self.wheel_lock.vertical_run(now, x, y, dy, mods, phased)
    }

    #[inline]
    #[doc(hidden)] pub fn end_wheel_vertical(&mut self) {
        self.wheel_lock.end_vertical();
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn ran_wheel_vertical(&mut self, id: NodeId, now: f64, x: f32, y: f32, dy: f32, mods: crate::Mods, phased: bool, moved: bool, held: bool) {
        self.wheel_lock.ran_vertical(id, now, x, y, dy, mods, phased, moved, held);
    }

    /// A user or explicit scroll ends the holds and reveals that would pull the view back.
    #[inline] #[doc(hidden)] pub fn drop_holds(&mut self) { self.requests.step(Event::Cancel); self.clear_scoped_anchor_skips(); }

    /// Whether a `Tx::keep_on_screen` holds a stuck header (`Hold`).
    #[inline]
    #[doc(hidden)] pub fn holding(&self) -> bool {
        self.requests.keeps().any(|k| k.hold.is_some())
    }

    #[inline]
    #[doc(hidden)] pub fn hold_of(&self, path: &str) -> Option<&Hold> {
        if !self.requests.has_keeps() { return None; }
        self.requests.keeps().find_map(|k| k.hold.as_ref().filter(|h| h.path == path))
    }
}

/// One request outliving the commit that made it.
#[doc(hidden)] pub enum Request {
    /// A `Tx::keep_on_screen` element: it and any reveal on its viewport give way to it.
    Capture(Keep),
    /// The row below a fold's header, held where it shows: it takes the viewport's earlier
    /// keeps, while a reveal of the same viewport stays.
    FoldAnchor(Keep),
    /// A `Tx::scroll_into_view` or `Tx::scroll_center` target.
    Reveal(Reveal),
}

#[doc(hidden)] pub use super::reveal::{
    GlideRevealEffect, GlideRevealEvent, GlideRevealState, step_glide_reveal,
};

#[derive(Default, Clone)]
#[doc(hidden)] pub struct Requests {
    #[doc(hidden)] pub keeps: Vec<Keep>,
    #[doc(hidden)] pub reveals: Vec<Reveal>,
    #[doc(hidden)] pub holds: Vec<super::hold::ScrollHold>,
    #[doc(hidden)] pub glide_reveal: GlideRevealState,
}

#[doc(hidden)] pub enum Event<'a> {
    Arrive(Request),
    /// A reveal placed its target: `from` and `to` are its viewport's offset before and after,
    /// and `first` says whether this is the placement that created it.
    Place { first: bool, scope: Option<&'a str>, key: &'a str, highlight: Option<&'a str>,
        viewport: &'a str, center: bool, detach: bool, at_end: bool, from: f64, to: f64 },
    /// A virtual list's last row left the view: an end-pinned reveal follows the row that took
    /// its place.
    NewTail { viewport: &'a str, key: &'a str },
    /// A user or explicit scroll ends every request that would pull the view back.
    Cancel,
    /// Caret-follow or a targeted scroll inside `viewport` drops holds and reveals only on
    /// `viewport`, leaving sibling viewports' holds and reveals intact.
    CancelViewport { viewport: &'a str },
    /// An explicit destination wins over a reveal for its whole lifetime; holds stay.
    Destination,
    /// `Tx::stop_scroll` on `viewport`: drop any pending reveal targeting it, leaving other
    /// viewports' reveals and holds alone.
    Stop { viewport: &'a str },
    /// `Tx::release_stick_bottom` on `viewport`: clear `at_end` and mark any pending reveal on
    /// `viewport` detached so it does not re-pin `stick_bottom`.
    ReleasePin { viewport: &'a str },
}

/// What placing a reveal asks of its viewport.
#[derive(Debug, PartialEq)]
#[doc(hidden)] pub enum Effect { Rest, Move(f64) }

/// A fold starts opening: the keeps on its viewport above its end give way. `index` is a path's
/// position in the commit's nodes.
#[doc(hidden)] pub struct FoldOpens<'a, I> { pub viewport: &'a str, pub end: usize, pub index: I }

/// Folds nearly shut have left their viewports' ends to take over: a keep holding one of the
/// `giving` headers on a `pinned` viewport gives way.
#[doc(hidden)] pub struct EndTakesOver<'a, P> { pub giving: &'a [&'a String], pub pinned: P }

/// Where a keep's element shows, for [`EndClamps`].
#[doc(hidden)] pub enum Shown {
    /// Not in the tree: the keep waits for it.
    Unmounted,
    /// In the tree with no vertical viewport around it.
    Loose,
    /// In a viewport that isn't pinned to its end.
    Free,
    /// This far below the top of a viewport pinned to its end.
    Pinned(f32),
}

/// A frame followed its keeps: one the content's end pushed down, or that lost its viewport,
/// gives way to stick-bottom.
#[doc(hidden)] pub struct EndClamps<F> { pub shown: F }

/// A frame ended: keeps last while their viewport's subtree moves, reveals while their viewport
/// glides or moves with their target mounted in it.
#[doc(hidden)] pub struct Finish<G, A, M> { pub gliding: G, pub animating: A, pub mounted: M }

/// Anything [`Requests::step`] takes.
#[doc(hidden)] pub trait Transition {
    fn apply(self, requests: &mut Requests) -> Effects<Effect>;
}

impl Requests {
    pub fn is_empty(&self) -> bool {
        self.keeps.is_empty() && self.reveals.is_empty() && self.holds.is_empty() && self.glide_reveal.is_idle()
    }
    pub fn has_keeps(&self) -> bool { !self.keeps.is_empty() }
    pub fn keeps(&self) -> impl Iterator<Item = &Keep> { self.keeps.iter() }
    pub fn keeps_mut(&mut self) -> impl Iterator<Item = &mut Keep> { self.keeps.iter_mut() }
    pub fn reveals(&self) -> impl Iterator<Item = &Reveal> { self.reveals.iter() }

    #[inline] #[doc(hidden)] pub fn glide_reveal(&self) -> &GlideRevealState { &self.glide_reveal }
    #[inline] #[doc(hidden)] pub fn glide_reveal_is_idle(&self) -> bool { self.glide_reveal.is_idle() }
    #[inline] #[doc(hidden)] pub fn glide_reveal_viewport(&self) -> Option<NodeId> { self.glide_reveal.viewport_id() }
    #[inline] #[doc(hidden)] pub fn glide_reveal_request(&self) -> Option<&super::reveal::ScrollReveal> { self.glide_reveal.reveal() }
    #[inline] #[doc(hidden)] pub fn glide_reveal_detached(&self) -> bool { self.glide_reveal.detached() }

    #[doc(hidden)] pub fn take_glide_reveal(&mut self) -> Option<(super::reveal::ScrollReveal, bool)> {
        match std::mem::take(&mut self.glide_reveal) {
            GlideRevealState::Idle => None,
            GlideRevealState::Approaching { viewport, reveal, detached, .. }
            | GlideRevealState::SettlingExact { viewport, reveal, detached, .. } => {
                self.reveals.retain(|r| r.viewport != viewport);
                Some((reveal, detached))
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn step_glide_reveal(&mut self, event: GlideRevealEvent<'_>) -> Effects<GlideRevealEffect> {
        step_glide_reveal(&mut self.glide_reveal, event)
    }

    /// Read-only check matching [`Self::cancel_reveal_for_viewport`]: whether `id` (or its
    /// `path`) has an active glide reveal or pending reveal request.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn has_reveal_for_viewport(&self, id: NodeId, path: Option<&str>) -> bool {
        self.glide_reveal.viewport_id() == Some(id)
            || path.is_some_and(|vp| {
                self.glide_reveal.viewport() == Some(vp)
                    || self.reveals.iter().any(|r| r.viewport == vp)
            })
    }

    /// Cancels any active glide reveal and companion `Reveal` targeting viewport `(id, path)`.
    /// Returns whether a `GlideRevealState` was active on that viewport.
    #[doc(hidden)] pub fn cancel_reveal_for_viewport(&mut self, id: NodeId, path: Option<&str>) -> bool {
        self.remove_hold(id, path);
        let was_glide = self.glide_reveal.viewport_id() == Some(id)
            || path.is_some_and(|vp| self.glide_reveal.viewport() == Some(vp));
        if let Some(vp) = path {
            self.reveals.retain(|r| r.viewport != vp);
        } else if let Some(vp) = self.glide_reveal.viewport_of(id) {
            self.reveals.retain(|r| r.viewport != vp);
        }
        if was_glide {
            let _ = step_glide_reveal(&mut self.glide_reveal, GlideRevealEvent::Cancel);
        }
        was_glide
    }

    #[inline]
    #[doc(hidden)] pub fn prune_missing_viewport(&mut self, exists: impl Fn(NodeId) -> bool) {
        if !self.holds.is_empty() { self.holds.retain(|h| exists(h.viewport_id)); }
        if let Some(id) = self.glide_reveal.viewport_id() && !exists(id) {
            if let Some(vp) = self.glide_reveal.viewport() {
                self.reveals.retain(|r| r.viewport != vp);
            }
            let _ = step_glide_reveal(&mut self.glide_reveal, GlideRevealEvent::Cancel);
        }
    }

    /// Keeps some request, of either kind, holds `path` back.
    pub fn owns(&self, path: &str) -> bool {
        self.keeps.iter().any(|k| k.viewport == path)
            || self.reveals.iter().any(|r| r.viewport == path)
            || self.glide_reveal.viewport() == Some(path)
            || self.has_hold(path)
    }

    /// Whether a `Keep` (`keep_on_screen`, `scroll_anchor`, fold anchor) or an active
    /// `GlideReveal` owns `path`'s scroll offset, so virtual-list `anchor_delta()` shifting must
    /// stand aside. A placed `Reveal` (`scroll_into_view` / `scroll_center`) still allows
    /// `anchor_delta()` so offscreen overscan rows measuring above the viewport during the reveal
    /// or a same-frame `on_visible_rows` follow-up commit do not push the revealed row downward
    /// out of alignment.
    pub fn owns_anchor(&self, path: &str) -> bool {
        self.keeps.iter().any(|k| k.viewport == path)
            || self.glide_reveal.viewport() == Some(path)
            || self.has_hold(path)
    }

    /// Lifts the keeps out for the nested commit that remounts virtual rows, which sees no
    /// holds and leaves the reveals in place. No allocation, as no buffer moves.
    pub fn take_keeps(&mut self) -> Vec<Keep> {
        std::mem::take(&mut self.keeps)
    }

    pub fn restore_keeps(&mut self, keeps: Vec<Keep>) {
        self.keeps = keeps;
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.keeps, 8);
        crate::runtime::rest::shrink_vec(&mut self.reveals, 8);
        crate::runtime::rest::shrink_vec(&mut self.holds, 4);
    }

    fn arrive(&mut self, request: Request) {
        match request {
            Request::Capture(k) => {
                self.keeps.retain(|old| old.viewport != k.viewport);
                self.reveals.retain(|old| old.viewport != k.viewport);
                if k.explicit { self.holds.retain(|h| h.viewport != k.viewport); }
                let _ = step_glide_reveal(&mut self.glide_reveal, GlideRevealEvent::Stop { viewport: &k.viewport });
                self.keeps.push(k);
            }
            Request::FoldAnchor(k) => {
                self.keeps.retain(|old| old.viewport != k.viewport);
                self.keeps.push(k);
            }
            Request::Reveal(r) => {
                self.reveals.retain(|old| old.viewport != r.viewport);
                self.holds.retain(|h| h.viewport != r.viewport);
                let _ = step_glide_reveal(&mut self.glide_reveal, GlideRevealEvent::Stop { viewport: &r.viewport });
                self.reveals.push(r);
            }
        }
    }

    pub fn step(&mut self, event: impl Transition) -> Effects<Effect> {
        event.apply(self)
    }
}

impl Transition for Event<'_> {
    #[inline]
    fn apply(self, requests: &mut Requests) -> Effects<Effect> {
        match self {
            Event::Arrive(request) => requests.arrive(request),
            Event::Place { first, scope, key, highlight, viewport, center, detach, at_end, from, to } => {
                if first {
                    requests.arrive(Request::Reveal(Reveal { scope: scope.map(str::to_owned),
                        key: key.to_owned(), highlight: highlight.map(str::to_owned),
                        viewport: viewport.to_owned(), center, align: None, detach, at_end, focus: false }));
                } else if let Some(r) = requests.reveals.iter_mut().find(|r| r.viewport == viewport) {
                    r.detach |= detach;
                    r.at_end = !r.detach && (r.at_end || at_end);
                }
                if (to - from).abs() < 0.5 {
                    if first { return Effects::one(Effect::Rest); }
                } else { return Effects::one(Effect::Move(to)); }
            }
            Event::NewTail { viewport, key } => {
                if let Some(r) = requests.reveals.iter_mut().find(|r| r.viewport == viewport && r.at_end) {
                    r.scope = None;
                    r.key = key.to_owned();
                    r.highlight = None;
                    let _ = step_glide_reveal(&mut requests.glide_reveal, GlideRevealEvent::NewTail { viewport, key });
                }
            }
            Event::Cancel => {
                requests.keeps.clear();
                if let Some(vp) = requests.glide_reveal.viewport() {
                    requests.reveals.retain(|r| r.viewport == vp);
                } else {
                    requests.reveals.clear();
                }
            }
            Event::CancelViewport { viewport } => {
                requests.keeps.retain(|k| k.viewport != viewport);
                requests.reveals.retain(|r| r.viewport != viewport);
                requests.holds.retain(|h| h.viewport != viewport);
                let _ = step_glide_reveal(&mut requests.glide_reveal, GlideRevealEvent::Stop { viewport });
            }
            Event::Destination => {
                if let Some(vp) = requests.glide_reveal.viewport() {
                    requests.reveals.retain(|r| r.viewport == vp);
                } else {
                    requests.reveals.clear();
                }
            }
            Event::Stop { viewport } => {
                requests.reveals.retain(|r| r.viewport != viewport);
                let _ = step_glide_reveal(&mut requests.glide_reveal, GlideRevealEvent::Stop { viewport });
            }
            Event::ReleasePin { viewport } => {
                for r in &mut requests.reveals {
                    if r.viewport == viewport {
                        r.at_end = false;
                        r.detach = true;
                    }
                }
                let _ = step_glide_reveal(&mut requests.glide_reveal, GlideRevealEvent::ReleasePin { viewport });
            }
        }
        Effects::none()
    }
}

impl<I: Fn(&str) -> Option<usize>> Transition for FoldOpens<'_, I> {
    fn apply(self, requests: &mut Requests) -> Effects<Effect> {
        let Self { viewport, end, index } = self;
        requests.keeps.retain(|k| k.viewport != viewport || index(&k.path).is_none_or(|i| i >= end));
        Effects::none()
    }
}

impl<P: Fn(&str) -> bool> Transition for EndTakesOver<'_, P> {
    fn apply(self, requests: &mut Requests) -> Effects<Effect> {
        let Self { giving, pinned } = self;
        requests.keeps.retain(|k| !(k.hold.as_ref().is_some_and(|h| giving.iter().any(|g| g.as_str() == h.path.as_str())) && pinned(&k.viewport)));
        Effects::none()
    }
}

impl<F: Fn(&Keep) -> Shown> Transition for EndClamps<F> {
    fn apply(self, requests: &mut Requests) -> Effects<Effect> {
        requests.keeps.retain(|k| match (self.shown)(k) {
            Shown::Loose => false,
            Shown::Pinned(top) if top > k.was + 0.5 => false,
            _ => true,
        });
        Effects::none()
    }
}

impl<G, A, M> Transition for Finish<G, A, M>
where G: Fn(&str) -> bool, A: Fn(&str) -> bool, M: Fn(&Reveal) -> bool {
    fn apply(self, requests: &mut Requests) -> Effects<Effect> {
        let Self { gliding, animating, mounted } = self;
        requests.keeps.retain(|k| animating(&k.viewport));
        let glide_vp = requests.glide_reveal.viewport();
        requests.reveals.retain(|r| {
            gliding(&r.viewport)
                || glide_vp == Some(r.viewport.as_str())
                || (animating(&r.viewport) && mounted(r))
        });
        Effects::none()
    }
}

impl RuntimeCore {
    /// Resolve stops, reveals and destinations against the tree from the update that requested them.
    #[doc(hidden)] pub fn finish_scroll_requests(&mut self, app: &mut dyn AppDriver, tx: &mut Tx, follow: bool) {
        self.take_pending_reveals(tx);
        let snaps = tx.commit.snaps();
        self.capture_unresolved_shared_scrolls(app, tx, snaps);
        if !tx.cold().is_some_and(|cold| cold.scrolls()) {
            self.finish_caret_scroll(app, follow, None);
            return;
        }
        let cold = tx.cold.as_deref_mut().expect("scrolls checked");
        let global_dest = !cold.scroll_pages.is_empty() || !cold.scroll_flings.is_empty();
        let destination = global_dest || !cold.scroll_bottom.is_empty() || !cold.scroll_offsets.is_empty();
        let holds = std::mem::take(&mut cold.scroll_holds);
        if !cold.scroll_stops.is_empty() { self.stop_scrolls(std::mem::take(&mut cold.scroll_stops)); }
        if !cold.scroll_shifts.is_empty() { self.apply_scroll_shifts(std::mem::take(&mut cold.scroll_shifts)); }
        let released = if cold.scroll_releases.is_empty() { Vec::new() } else {
            let keys = std::mem::take(&mut cold.scroll_releases);
            self.release_stick_bottoms(&keys)
        };
        if !cold.scroll_to.is_empty() || destination || follow || self.edit.reflow_caret.is_some() {
            if global_dest || cold.scroll_to.iter().any(|r| !r.unless_visible) {
                self.drop_scroll_holds();
            } else {
                self.cancel_destination_viewports(&cold.scroll_bottom, &cold.scroll_offsets);
                if follow { self.drop_caret_scroll_holds(); }
            }
            let reveals = std::mem::take(&mut cold.scroll_to);
            if !reveals.is_empty() && self.edit.reflow_caret.is_some() { self.note_reflow_scroll_reveals(&reveals); }
            for r in reveals { self.reveal_row(app, &r, snaps, &released); }
            if destination || follow || self.edit.reflow_caret.is_some() {
                self.finish_caret_scroll(app, follow, Some(&*tx));
                let cold = tx.cold.as_deref_mut().expect("scrolls checked");
                if snaps {
                    for (_, animated) in &mut cold.scroll_bottom { *animated = false; }
                    for r in &mut cold.scroll_offsets { r.glide = None; }
                }
                if !cold.scroll_bottom.is_empty() { self.scroll_to_bottom(app, std::mem::take(&mut cold.scroll_bottom)); }
                if !cold.scroll_pages.is_empty() { self.scroll_pages(app, std::mem::take(&mut cold.scroll_pages), snaps); }
                if !cold.scroll_offsets.is_empty() { self.scroll_to_offsets(app, std::mem::take(&mut cold.scroll_offsets)); }
                if !cold.scroll_flings.is_empty() { self.apply_scroll_flings(std::mem::take(&mut cold.scroll_flings), snaps); }
                if global_dest { self.scroll.requests.step(Event::Destination); }
            }
        }
        if !holds.is_empty() { self.apply_scroll_hold_ops(app, holds); }
    }

    /// Resolves stale offscreen extents on any pending `VirtualList` matching `scope` / `key`
    /// before a scroll-only reveal (`scroll_into_view`, `scroll_center`, `reveal_selected`, or
    /// `A11yAct::ScrollIntoView`), refreshing layout and scroll bounds if any extent changed.
    #[doc(hidden)] pub fn resolve_stale_virtuals_for_reveal(
        &mut self,
        app: &mut dyn AppDriver,
        scope: Option<&str>,
        key: &str,
    ) {
        if !self.commit.virtuals.values().any(|v| v.has_stale_extents()) {
            return;
        }
        let state = app.states_ref();
        let mut changed = false;
        for (path, v) in self.commit.virtuals.iter_mut() {
            if !v.has_stale_extents() {
                continue;
            }
            if !element_path::in_scope(path, scope)
                && !element_path::in_scope(&v.scroll_path, scope)
            {
                continue;
            }
            if let Some(row) = v.resolve_selector_row(path, key) {
                if row.saturating_add(64) >= v.row_count() {
                    changed |= v.resolve_all_stale(state);
                } else {
                    changed |= v.resolve_prefix_through(row, state);
                }
            } else {
                changed |= v.resolve_all_stale(state);
            }
        }
        if changed {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            self.step_scroll(0.0);
        }
    }

    /// Resolves stale offscreen extents on any pending `VirtualList` targeted by `requests`
    /// before `scroll_to_offsets` (`scroll_key_to`, `scroll_to`, `scroll_to_instant_f64`, and
    /// `A11yAct::SetScrollOffset`).
    #[doc(hidden)] pub fn resolve_stale_virtuals_for_offsets(
        &mut self,
        app: &mut dyn AppDriver,
        requests: &[ScrollRequest],
    ) {
        if !self.commit.virtuals.values().any(|v| v.has_stale_extents()) {
            return;
        }
        let state = app.states_ref();
        let mut changed = false;
        for r in requests {
            for (path, v) in self.commit.virtuals.iter_mut() {
                if !v.has_stale_extents() {
                    continue;
                }
                if r.anchor != ScrollKeyAnchor::None {
                    if let Some(row) = v.resolve_selector_row(path, &r.key) {
                        if row.saturating_add(64) >= v.row_count() {
                            changed |= v.resolve_all_stale(state);
                        } else {
                            changed |= v.resolve_prefix_through(row, state);
                        }
                    }
                } else if (if v.horizontal { r.x.is_some() } else { r.y.is_some() })
                    && (crate::el::virtual_list::VirtualList::path_matches_selector(&v.scroll_path, &r.key)
                        || crate::el::virtual_list::VirtualList::path_matches_selector(path, &r.key))
                {
                    changed |= v.resolve_all_stale(state);
                }
            }
        }
        if changed {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            self.step_scroll(0.0);
        }
    }

    /// Resolves all stale offscreen extents on any pending `VirtualList` inside the requested
    /// scroll viewports before `scroll_to_bottom` or `scroll_pages`.
    #[doc(hidden)] pub fn resolve_stale_virtuals_for_viewports<'a>(
        &mut self,
        app: &mut dyn AppDriver,
        keys: impl IntoIterator<Item = &'a str>,
    ) {
        if !self.commit.virtuals.values().any(|v| v.has_stale_extents()) {
            return;
        }
        let state = app.states_ref();
        let mut changed = false;
        for key in keys {
            for (path, v) in self.commit.virtuals.iter_mut() {
                if !v.has_stale_extents() {
                    continue;
                }
                if crate::el::virtual_list::VirtualList::path_matches_selector(&v.scroll_path, key)
                    || crate::el::virtual_list::VirtualList::path_matches_selector(path, key)
                {
                    changed |= v.resolve_all_stale(state);
                }
            }
        }
        if changed {
            self.commit_virtual_scroll(app, &Tx { commit: Commit::Instant, ..Tx::default() });
            self.step_scroll(0.0);
        }
    }
}
