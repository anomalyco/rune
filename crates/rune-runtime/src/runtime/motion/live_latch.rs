//! Live values bound to elements: subscribing to their sources, the wake lane, and latching
//! what they publish into the scene each frame.
use super::*;
use std::sync::atomic::Ordering;

#[doc(hidden)] pub mod latch;

/// Whether a window has live work, as one state: hidden or visible, whether a value waits for the
/// next frame, and whether a frame is reading the sources.
///
/// The shared [`crate::live::Wake`] is the other thread's half: publication and visibility
/// changes share an atomic so only one writer wakes the host. [`LiveLane`] owns that wake
/// beside this state, and reads it only when a step asks
/// (at the frame boundary), so the state never has to be written by another thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LiveWake {
    /// Hidden: no frame latches or draws. `dirty` is work kept for the frame after showing.
    Hidden { dirty: bool },
    /// Visible, and nothing waits.
    Idle,
    /// Visible, with a value waiting for the next frame.
    Pending,
    /// A frame has taken the shared wake and is reading what it published. `dirty` is work that
    /// landed after the take, or a value still moving, kept for the next frame.
    Latching { dirty: bool },
}

/// Something that changes whether a window has live work to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LiveEvent {
    /// The window showed or hid (`Runtime::set_live_visible`).
    Show,
    Hide,
    /// A commit re-derived the bound sources; `sampled` says the scene binds a value to read.
    Subscribe { sampled: bool },
    /// A prune re-derived them; `keep` is whether a value was waiting before it.
    Prune { keep: bool },
    /// A live-only event published without a commit.
    Set,
    /// The frame is reading the sources now, after `LiveLane::latch_begin` found work.
    LatchBegin,
    /// The latch read the sources; `active` says one is still moving.
    LatchEnd { active: bool },
    /// A visible frame had no bound sources to read, so any pending wake is cleared.
    Clear,
}

impl LiveWake {
    /// Work kept for a later frame.
    #[doc(hidden)] pub fn dirty(self) -> bool {
        match self {
            LiveWake::Hidden { dirty } | LiveWake::Latching { dirty } => dirty,
            LiveWake::Pending => true,
            LiveWake::Idle => false,
        }
    }

    /// One transition. Only a frame with work to do reaches this; the empty and hidden fast
    /// paths return first. Returns the next state and the event's answer: whether the latch
    /// should read, or whether a read value is still moving.
    #[doc(hidden)] pub fn step(self, event: LiveEvent) -> (LiveWake, bool) {
        use LiveWake::{Hidden, Idle, Latching, Pending};
        match (self, event) {
            // A hidden window keeps a value for its first visible frame.
            (Hidden { dirty }, LiveEvent::Show) => (if dirty { Pending } else { Idle }, dirty),
            (_, LiveEvent::Show) => (self, self.dirty()),
            (s, LiveEvent::Hide) => (Hidden { dirty: s.dirty() }, false),
            // A commit resets the waiting bit to whether the scene bound a value.
            (Hidden { .. }, LiveEvent::Subscribe { sampled }) => (Hidden { dirty: sampled }, sampled),
            (_, LiveEvent::Subscribe { sampled }) => (if sampled { Pending } else { Idle }, sampled),
            // A prune keeps only work the state already had.
            (s, LiveEvent::Prune { keep }) => {
                let dirty = s.dirty() && keep;
                let next = match s {
                    Hidden { .. } => Hidden { dirty },
                    _ if dirty => Pending,
                    _ => Idle,
                };
                (next, dirty)
            }
            // A live-only event published a value without a commit: one is owed next frame.
            (Hidden { .. }, LiveEvent::Set) => (Hidden { dirty: true }, true),
            (_, LiveEvent::Set) => (Pending, true),
            // The frame reads what it took; a hidden window or one with no sources never gets here.
            (_, LiveEvent::LatchBegin) => (Latching { dirty: false }, true),
            // A value still moving after the read keeps the next frame due.
            (Hidden { dirty }, LiveEvent::LatchEnd { active }) => (Hidden { dirty: dirty || active }, active),
            (_, LiveEvent::LatchEnd { active }) => (if active { Pending } else { Idle }, active),
            // A visible frame with no bound sources has nothing to read, so any pending wake is spent.
            (Hidden { .. }, LiveEvent::Clear) => (self, false),
            (_, LiveEvent::Clear) => (Idle, false),
        }
    }
}

/// Maximum distinct `Property::RangeValue` nodes tracked inline for the `O(dirty)` accessibility
/// fast path before falling back to a full or incremental walk.
#[doc(hidden)] pub const MAX_DIRTY_RANGE_NODES: usize = 16;

/// Order-independent modular tag for one node's `Range::value`, shared between `latch_live` and
/// accessibility stamp hashing so `RangeValue`-only updates stay `O(1)`.
#[inline]
#[doc(hidden)] pub const fn range_value_tag(id: u64, value: f64) -> u64 {
    let h = ((id ^ 0xA076_1D64_78BD_642F).rotate_left(5) ^ value.to_bits())
        .wrapping_mul(0x517c_c1b7_2722_0a95);
    h ^ (h >> 32)
}

/// Fixed-box (zero-layout) `LiveText` mutations recorded by the latest `latch_live` pass so
/// `try_skip_idle_build` can splice replacement glyph instances in place without `build()`.
#[derive(Default)]
#[doc(hidden)] pub struct LiveTextLatch {
    /// True when every visual mutation in the latest `latch_live` was a fixed-box, non-reflowing
    /// `LiveText` update on a present node without inline boxes.
    #[doc(hidden)] pub only: bool,
    /// True during `step_motion` when `frame_step` permits in-place `LiveText` splicing.
    #[doc(hidden)] pub candidate: bool,
    /// Distinct `(node_idx, node_id)` entries mutated by fixed-box `LiveText`, sorted by `NodeId`.
    #[doc(hidden)] pub nodes: Vec<(usize, NodeId)>,
}

impl LiveTextLatch {
    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.only = false;
        self.candidate = false;
        self.nodes.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn rest(&mut self) {
        self.clear();
        crate::runtime::rest::shrink_vec(&mut self.nodes, 8);
    }
}

/// A window's live wake: the state above and the shared [`crate::live::Wake`] publishers notify.
#[doc(hidden)] pub struct LiveLane {
    #[doc(hidden)] pub wake: Arc<crate::live::Wake>,
    #[doc(hidden)] pub state: LiveWake,
    #[doc(hidden)] pub text_latch: LiveTextLatch,
    dirty_ranges: [NodeId; MAX_DIRTY_RANGE_NODES],
    dirty_range_len: u8,
    dirty_range_overflow: bool,
    draws_while_covered: bool,
    range_hash_delta: u64,
}

impl LiveLane {
    #[doc(hidden)] pub fn new(waker: Waker) -> Self {
        Self {
            wake: crate::live::Wake::new(waker),
            state: LiveWake::Idle,
            text_latch: LiveTextLatch::default(),
            dirty_ranges: [NodeId(0); MAX_DIRTY_RANGE_NODES],
            dirty_range_len: 0,
            dirty_range_overflow: false,
            draws_while_covered: false,
            range_hash_delta: 0,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn record_range_change(
        &mut self,
        id: NodeId,
        old_value: f64,
        new_value: f64,
        in_scene: bool,
        a11y_active: bool,
    ) {
        self.range_hash_delta = self
            .range_hash_delta
            .wrapping_sub(range_value_tag(id.0, old_value))
            .wrapping_add(range_value_tag(id.0, new_value));
        if !in_scene || !a11y_active || self.dirty_range_overflow {
            return;
        }
        let len = self.dirty_range_len as usize;
        if self.dirty_ranges[..len].contains(&id) {
            return;
        }
        if len < MAX_DIRTY_RANGE_NODES {
            self.dirty_ranges[len] = id;
            self.dirty_range_len = (len + 1) as u8;
        } else {
            self.dirty_range_overflow = true;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn dirty_ranges(&self) -> &[NodeId] {
        &self.dirty_ranges[..self.dirty_range_len as usize]
    }

    #[inline]
    #[doc(hidden)] pub fn dirty_range_overflow(&self) -> bool {
        self.dirty_range_overflow
    }

    #[inline]
    #[doc(hidden)] pub fn range_hash_delta(&self) -> u64 {
        self.range_hash_delta
    }

    #[inline]
    #[doc(hidden)] pub fn clear_dirty_ranges(&mut self) {
        self.dirty_range_len = 0;
        self.dirty_range_overflow = false;
    }

    /// The shared wake, for a source to subscribe to and a video to notify.
    #[doc(hidden)] pub fn waker(&self) -> &Arc<crate::live::Wake> { &self.wake }

    /// Install a new wake lane, keeping the visibility and the work the last one held.
    #[doc(hidden)] pub fn replace_waker(&mut self, waker: Waker) {
        self.wake = crate::live::Wake::new(waker);
        self.wake.visible(self.visible());
    }

    #[doc(hidden)] pub fn visible(&self) -> bool { !matches!(self.state, LiveWake::Hidden { .. }) }

    #[inline]
    #[doc(hidden)] pub fn draws_while_covered(&self) -> bool { self.draws_while_covered }

    #[inline]
    #[doc(hidden)] pub fn set_draws_while_covered(&mut self, draws: bool) {
        self.draws_while_covered = draws;
    }

    #[doc(hidden)] pub fn dirty(&self) -> bool { self.state.dirty() }

    /// Whether a value waits for this window. Hidden windows keep their wake for show, and a
    /// step's own dirty bit is checked before the shared atomic, as published values always were.
    #[doc(hidden)] pub fn pending(&self) -> bool {
        match self.state {
            LiveWake::Hidden { .. } => false,
            LiveWake::Pending => true,
            LiveWake::Idle => self.wake.visible_pending(),
            LiveWake::Latching { dirty } => dirty || self.wake.visible_pending(),
        }
    }

    #[doc(hidden)] pub fn set_visible(&mut self, visible: bool) {
        self.wake.visible(visible);
        self.apply(if visible { LiveEvent::Show } else { LiveEvent::Hide });
    }

    /// A source published on another thread.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn publish(&self) { self.wake.notify(); }

    #[doc(hidden)] pub fn subscribed(&mut self, sampled: bool) { self.apply(LiveEvent::Subscribe { sampled }); }

    #[doc(hidden)] pub fn pruned(&mut self, keep: bool) { self.apply(LiveEvent::Prune { keep }); }

    /// A live-only event published a value without a commit.
    #[doc(hidden)] pub fn set(&mut self) { self.apply(LiveEvent::Set); }

    /// Take the shared wake for this frame; a hidden window keeps it for show. The take never
    /// changes what the UI thread holds, so a visible frame with nothing pending does no work
    /// beyond dev's visibility test and swap.
    #[doc(hidden)] pub fn take(&mut self) -> bool {
        if !self.visible() { return false; }
        self.wake.take_visible()
    }

    /// Whether the frame should read its sources now. A hidden or clean frame returns before
    /// any transition. A visible frame with no bound sources has nothing to read, so any
    /// pending wake is cleared rather than keeping the window redrawing until the next commit.
    #[doc(hidden)] pub fn latch_begin(&mut self, can: bool, has_subs: bool) -> bool {
        if !self.visible() { return false; }
        if !has_subs {
            if self.state.dirty() { self.apply(LiveEvent::Clear); }
            return false;
        }
        if !can && !self.state.dirty() { return false; }
        self.apply1(LiveEvent::LatchBegin)
    }

    /// Whether a read value is still moving.
    #[doc(hidden)] pub fn latch_end(&mut self, active: bool) -> bool {
        self.apply1(LiveEvent::LatchEnd { active })
    }

    fn apply(&mut self, event: LiveEvent) { let (state, _) = self.state.step(event); self.state = state; }

    fn apply1(&mut self, event: LiveEvent) -> bool {
        let (state, answer) = self.state.step(event);
        self.state = state;
        answer
    }
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SOURCE_KEY_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Key for `FrameState::live_subscriptions`. Compiles to a plain `u64` outside tests; in tests,
/// equality comparisons count lookups so regression tests prove `subscribe_live` is linear.
#[derive(Clone, Copy, Debug, Eq)]
#[repr(transparent)]
#[doc(hidden)] pub struct SourceKey(#[doc(hidden)] pub u64);

impl std::hash::Hash for SourceKey {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.0.hash(state); }
}

#[cfg(not(any(test, feature = "test-helpers")))]
impl PartialEq for SourceKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool { self.0 == other.0 }
}

#[cfg(any(test, feature = "test-helpers"))]
impl PartialEq for SourceKey {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        SOURCE_KEY_COMPARISONS.with(|c| c.set(c.get() + 1));
        self.0 == other.0
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn take_source_key_comparisons() -> usize {
    SOURCE_KEY_COMPARISONS.with(|c| c.replace(0))
}

impl timer_wake::FrameState {
    #[doc(hidden)] pub fn subscribe_live(
        &mut self,
        tree: &mut types::TreeState,
        live: &[usize],
        live_sources: &[usize],
        scene: &Scene,
        clock: f64,
    ) {
        for &i in live {
            if let Some(node) = tree.get_node_mut(i) {
                let node_id = node.id;
                let mut collapse = false;
                if let Some(rare) = node
                    .cold
                    .get_mut_if_some()
                    .and_then(|c| c.rare.get_mut_if_some())
                {
                    for bound in &mut rare.live {
                        bound.attach(&self.live_clock, clock);
                        if bound.mode() == crate::live::Bound::MODE_AUTO_CLOSED
                            || (bound.is_auto_open()
                                && scene.store().is_animating(node_id, P_LIVE_H))
                        {
                            collapse = true;
                        }
                    }
                }
                if collapse && !node.collapsing() {
                    node.set_collapsing(true);
                    node.epoch = crate::runtime::paint::state::next_epoch();
                }
            }
        }
        if live_sources.is_empty() && self.live_subscriptions.is_empty() {
            self.live.subscribed(false);
            return;
        }
        for sub in self.live_subscriptions.values() { sub.active.store(false, Ordering::Release); }
        // Pixels only wake: each frame's build uploads their current image, so unlike bound
        // values they leave nothing to sample on a later visible frame.
        let mut sampled = false;
        let mut visit = |node: &Node| {
            let tc = node.text().and_then(|t| t.cold.get());
            let text = tc.and_then(|c| c.live.as_ref()).map(|t| &t.source);
            let vc = node.vis.cold.get();
            let pixels = vc.and_then(|v| v.pixels.as_ref()).map(|p| &p.source);
            let shape_live = vc.and_then(|v| v.shape_builder.as_ref()).and_then(|sb| sb.live_source());
            let has_shader_live = vc
                .and_then(|v| v.shader.as_ref())
                .is_some_and(|s| s.has_live() || s.has_textures());
            let has_live = node.cold.get().is_some_and(|c| !c.live.is_empty());
            let has_pill_pixels = tc.is_some_and(|c| c.pills.iter().any(crate::text::PillChip::has_image));
            if !has_live && !has_shader_live && text.is_none() && pixels.is_none() && shape_live.is_none() && !has_pill_pixels {
                return;
            }
            // An element removed outright leaves the scene now but `nodes` only at the next
            // prune. Exiting elements and their children are still drawn, so their text and
            // pixels keep waking until the exit ends (commit already dropped their bindings).
            if !node.is_implicit_static() && !scene.contains(node.id) { return; }
            sampled |= text.is_some() || has_live;
            let pill_pixels = tc
                .into_iter()
                .flat_map(|c| c.pills.iter())
                .filter_map(|p| p.image.as_ref().or_else(|| p.bare.as_deref().and_then(|b| b.image.as_ref())).map(|px| &px.source));
            let shader_live = vc
                .and_then(|v| v.shader.as_ref())
                .into_iter()
                .flat_map(|s| s.live_sources().chain(s.texture_sources()));
            for source in node.live.iter().map(|b| &b.source).chain(text).chain(pixels).chain(shape_live).chain(pill_pixels).chain(shader_live) {
                self.live_subscriptions
                    .entry(SourceKey(source.id()))
                    .and_modify(|sub| sub.active.store(true, Ordering::Release))
                    .or_insert_with(|| source.subscribe(self.live.waker()));
            }
        };
        for &i in live_sources {
            if let Some(node) = tree.get_node(i) { visit(node); }
        }
        self.live_subscriptions.retain(|_, s| s.active.load(Ordering::Acquire));
        self.live.subscribed(sampled);
    }
}

impl RuntimeCore {
    /// The window's live wake: another thread tells it to get the window's next frame drawn.
    #[inline]
    #[doc(hidden)] pub fn live_wake(&self) -> &Arc<crate::live::Wake> { self.frame.live.waker() }

    /// Install before the first frame. Live updates use this separate coalesced wake lane.
    #[doc(hidden)] pub fn set_live_waker(&mut self, waker: Waker) {
        for sub in self.frame.live_subscriptions.values() { sub.active.store(false, Ordering::Release); }
        self.frame.live_subscriptions.clear();
        self.frame.live.replace_waker(waker);
        self.commit.retained.refresh_waker(self.frame.live.waker());
        if self.text.async_fallbacks_enabled() {
            self.enable_async_system_fallbacks();
        }
        self.subscribe_live();
    }

    #[doc(hidden)] pub fn set_live_visible(&mut self, app: &mut dyn AppDriver, visible: bool) {
        let changed = visible != self.frame.live.visible();
        self.frame.live.set_draws_while_covered(false);
        self.frame.live.set_visible(visible);
        if visible {
            self.host.covered_a11y.reset();
        } else {
            self.motion.clear_loop_wake();
            self.edit.caret_blink.deactivate();
        }
        // The window's own setup shows and hides it before the first frame; the app hears the
        // changes after that (`App::on_visibility`), and its poll runs once to read
        // `Tx::window_visible`, which a window that stops drawing wouldn't otherwise run.
        if changed && self.commit.commits > 0 && app.has_poll() { self.schedule_wakes([std::time::Duration::ZERO]); }
        if changed && self.commit.commits > 0 && app.has_on_visibility() {
            let (mut one, stall) = self.begin_update(app);
            if self.panic_recovery_enabled() {
                let _loc = crate::runtime::panic_recovery::LocationScopeGuard::enter(self.panic_location_capture_enabled());
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.on_visibility(visible, &mut one))) {
                    Ok(()) => { self.finish_update(app, stall, one, true, false); }
                    Err(payload) => {
                        drop(one);
                        stall.end_named("on_visibility");
                        self.handle_caught_panic(app, panic_recovery::PanicPhase::Handler, payload);
                    }
                }
            } else {
                app.on_visibility(visible, &mut one);
                self.finish_update(app, stall, one, true, false);
            }
        }
    }
    /// What asks for this runtime's next frame as a live value does, from any thread.
    #[inline]
    #[doc(hidden)] pub fn live_notifier(&self) -> impl FnOnce() + Send + 'static {
        let wake = self.frame.live.waker().clone();
        move || wake.notify()
    }
    #[inline]
    #[doc(hidden)] pub fn live_visible(&self) -> bool { self.frame.live.visible() }
    /// Records whether the host still draws settled frames after state changes while
    /// `!live_visible()` (Windows `CoveredDraw` for a shown, unminimized window covered only by
    /// other windows). Cleared automatically by [`Self::set_live_visible`].
    #[inline]
    #[doc(hidden)] pub fn set_draws_while_covered(&mut self, draws: bool) {
        self.frame.live.set_draws_while_covered(draws);
    }
    /// Whether a state change should drop retained image handles immediately without waiting for
    /// a view rebuild. True while `!live_visible()` unless the host still draws settled covered
    /// frames, where the upcoming rebuild drops removed images and keeps still-displayed
    /// `ImageCache` entries alive.
    #[inline]
    #[doc(hidden)] pub fn drops_images_on_state_change(&self) -> bool {
        !self.frame.live.visible() && !self.frame.live.draws_while_covered()
    }
    #[inline]
    pub fn live_pending(&self) -> bool {
        self.frame.live.pending()
    }

    #[inline]
    #[doc(hidden)] pub fn subscribe_live(&mut self) {
        let lists = self.tree.node_lists(self.commit.commit_gen());
        self.frame.subscribe_live(&mut self.tree, &lists.live, &lists.live_sources, &self.scene, self.clock);
    }

    /// Clear before this frame reads anything a source publishes (a picture's size for layout,
    /// a bound value): a concurrent publication either lands in this frame or keeps a wake for
    /// the next. Never clear after reading (lost wake race). Hidden hosts keep the wake for show.
    #[inline]
    #[doc(hidden)] pub fn take_live_wake(&mut self) -> bool { self.frame.live.take() }

    #[inline]
    #[doc(hidden)] pub fn latch_live(&mut self, pending: bool) -> bool {
        self.latch_live_with_lead(pending, 0.0)
    }

    #[inline]
    #[doc(hidden)] pub fn latch_live_with_lead(&mut self, pending: bool, delay_lead: f64) -> bool {
        let lists = self.node_lists();
        let a11y_active = self.host.a11y_slot().is_some();
        self.frame.latch_live(
            &mut self.tree, &lists.live, &self.edit.selectable.frozen_texts,
            &mut self.scene, &mut self.text, &mut self.commit.layout,
            self.env.scale, self.clock, pending, delay_lead.max(0.0), a11y_active,
        )
    }
}
