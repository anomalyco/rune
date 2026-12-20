//! Render-side motion state and track lifecycle, coordinating loop, reveal, growth and scroll
//! track submodules.
use super::*;

#[doc(hidden)] pub mod growth;
#[doc(hidden)] pub mod loops;
#[doc(hidden)] pub mod reveals;
#[doc(hidden)] pub mod scrolling;
#[doc(hidden)] pub mod wrap_glide;

#[doc(hidden)] pub use loops::{scene_color, shadow_at_in, shadow_loop_alpha_in};
#[doc(hidden)] pub use wrap_glide::{DepartingGlide, DepartingGlides, record_departing_glide};
#[doc(hidden)] pub use scrolling::{
    SCROLL_DECAY, any_virtual_extent_correction, mark_ancestors, scrolled_delta_f64,
    virtual_layout_origin_between_in, virtual_omitted_under_in,
};

/// One `El::matched` handover recorded during a frame, before the frame's paint pass computes
/// `to_id`'s drawn rect.
#[doc(hidden)] pub struct RecordedHandover {
    #[doc(hidden)] pub from_path: String,
    #[doc(hidden)] pub to_path: String,
    #[doc(hidden)] pub to_id: NodeId,
    #[doc(hidden)] pub from_rect: [f32; 4],
    #[doc(hidden)] pub start_rect: [f32; 4],
}

/// Retained render-side motion state: growth stacks, streaming word reveals, matched/launch/text
/// flights, loops and rewind capture. Ordered hot-first under `#[repr(C)]` so `flying`, `flights`,
/// frame flags and `loops` read during the paint walk sit together and first.
/// One shadow removed from a staying element that is still fading out on `P_SHADOWS[slot]`.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct RetreatingShadow {
    #[doc(hidden)] pub slot: u8,
    #[doc(hidden)] pub alpha_cast: bool,
    #[doc(hidden)] pub shadow: crate::el::Shadow,
}

#[repr(C)]
/// Last box width and layout mode (`live = true` while springing, `false` at rest) of a
/// `reflow_motion` text node tracked by `wrap_presented_text`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct ReflowState {
    #[doc(hidden)] pub width: f32,
    #[doc(hidden)] pub live: bool,
}

#[doc(hidden)] pub struct MotionState {
    /// Elements flying from a matched one, with their scene target. They paint last.
    #[doc(hidden)] pub flying: Vec<(NodeId, MRect)>,
    #[doc(hidden)] pub flights: Vec<TextFlight>,
    caught_up: f32,
    slack_dt: Option<f32>,
    /// Opt-in wake-rate cap (Hz) when `El::reveal` word fades are the only active animation (`0.0` = display rate).
    reveal_fps: f32,
    /// Why the last frame was animating, as [`AnimSource`] bits, for traces.
    #[doc(hidden)] pub anim_sources: u16,
    loops_active: bool,
    /// At least one growth stack is moving, growing, or sliding this frame (`place_growth_rows`).
    #[doc(hidden)] pub has_active_growth: bool,
    pub(crate) growth_active: bool,
    /// Some node ran on a scaled clock (`El::time_scale`) at the last commit.
    time_scaled: bool,
    /// Motion has a cause (`Tx::unprompted`): a commit no input in this window caused mounts and
    /// unmounts at once. On for every window an app opens (`tooling::runtime_for`); a bare
    /// `Runtime` keeps every commit's motion.
    #[doc(hidden)] pub motion_needs_cause: bool,
    /// Cached from `TreeState::has_secure_nodes` in `apply_node_flags` so `record_rewind` skips
    /// per-node security checks when the tree contains zero secure nodes.
    #[doc(hidden)] pub has_secure_nodes: bool,
    /// Any animation source other than `AnimSource::TEXT_FILL` (including unflagged sources such
    /// as `build_anim`, `drawn_rect_wrote`, edge scroll, reports, or host keyboard insets) kept
    /// the last frame animating.
    non_text_fill_animating: bool,
    live_latched: bool,
    #[doc(hidden)] pub loops: HashMap<NodeId, rune_motion::LoopTrack>,
    /// Shadows removed from a staying element that are still fading out on `P_SHADOWS[slot]`.
    #[doc(hidden)] pub retreating_shadows: HashMap<NodeId, Vec<RetreatingShadow>>,
    /// Shared host deadline for non-image loops, caret blinks, animated icons, and delayed starts:
    /// unscaled wake time and corresponding animation time.
    loop_wake: Option<(f64, f64)>,
    /// Earliest host deadline armed by animated raster images (`ImageAtlas::place_at*`), tracked
    /// separately so pausing animated images clears only image wakes without disturbing caret
    /// blinks, ambient loops, or animated icons.
    image_wake: Option<(f64, f64)>,
    /// Earliest host deadline armed by scroll hover/nudge holds (`step_nudges`), tracked
    /// separately so active `PoseOnly` wheel bursts slide the hold deadline forward without
    /// disturbing caret blinks, ambient loops, or animated images.
    scroll_hold_wake: Option<(f64, f64)>,
    /// `Tx::launch` flights, waiting for their commit or in the air.
    #[doc(hidden)] pub launches: flights::Launches,
    /// Source-to-destination clip transitions for lifted `El::matched` flights.
    #[doc(hidden)] pub flight_clips: flight_clip::FlightClips,
    #[doc(hidden)] pub grows: HashMap<NodeId, GrowTrack>,
    #[doc(hidden)] pub stacks: HashMap<NodeId, Stack>,
    /// Reusable bottom-up traversal scratch for `step_growth` and `place_growth_rows` (zero per-frame allocs).
    #[doc(hidden)] pub order_scratch: Vec<(usize, NodeId)>,
    /// The header each lifted fold shuts under, by the fold's id, which draws where it's laid out.
    #[doc(hidden)] pub fold_headers: HashMap<NodeId, String>,
    /// Last `El::ride_bottom` vertical shift applied per node id, frozen across exit start so
    /// an exiting child removed mid-ride keeps its offset instead of snapping back to `0.0`.
    #[doc(hidden)] pub ride_dy: HashMap<NodeId, f32>,
    /// Last wrapped width and live-layout flag of text following an active frame spring.
    #[doc(hidden)] pub reflow_widths: HashMap<NodeId, ReflowState>,
    #[doc(hidden)] pub wrap_glides: HashMap<NodeId, wrap_glide::WrapGlide>,
    /// What this frame's commits held at their landing width (`El::hold_landing_width`).
    #[doc(hidden)] pub landing_holds: landing_hold::LandingHolds,
    /// Intentional cuts landed on the current frame while tracing (`--trace`).
    #[doc(hidden)] pub landed: landed::Landed,
    #[doc(hidden)] pub reveals: HashMap<NodeId, RevealPhase>,
    /// The reveal states `reveals` keeps for texts that have left the tree, newest first, at
    /// most `prune::REVEALS_KEPT` of them (see `prune_exited`).
    reveals_kept: Vec<NodeId>,
    /// The newest streamed word of any text, which the next text's words queue behind.
    reveal_chain: RevealChain,
    /// The last commit's `El::matched` ids, one present element each (the last in tree order).
    #[doc(hidden)] pub matched: Vec<(Rc<str>, NodeId)>,
    /// `El::matched` handovers completed during the current frame, cleared when the next frame begins.
    handovers: Vec<RecordedHandover>,
    #[doc(hidden)] pub loop_clock: loop_clock::LoopClock,
    /// `motion_elements`' per-node scratch, kept so a frame doesn't allocate.
    #[doc(hidden)] pub motion_scratch: std::cell::RefCell<Vec<(u32, u16, bool)>>,
    /// The recorder `Tx::record_rewind` attached (`runtime/motion/rewind.rs`).
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub rewind: Option<crate::rewind::Rewind>,
    /// Monotonic per-window writer ID for shared `Rewind` resync tracking.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    rewind_writer_id: u64,
    /// Per-commit sparse `(StableKey, tape_slot)` cache for `record_rewind`.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[doc(hidden)] pub rewind_cache: std::cell::RefCell<rewind::RewindTargetCache>,
    /// One-shot `Tx::on_anim_complete` callbacks and drained `MotionEvent::Completed` events.
    #[doc(hidden)] pub completions: completion::CompletionState,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub matched_warned: HashSet<Rc<str>>,
    /// Candidate nodes inspected by `end_unseen_exits`, for tests.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub unseen_exit_checks: u64,
}

impl MotionState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        let rewind_writer_id = {
            static NEXT_REWIND_WRITER_ID: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1);
            NEXT_REWIND_WRITER_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        };
        Self {
            flying: Vec::new(),
            flights: Vec::new(),
            caught_up: 0.0,
            slack_dt: None,
            reveal_fps: 0.0,
            anim_sources: 0,
            loops_active: false,
            has_active_growth: false,
            growth_active: false,
            time_scaled: false,
            motion_needs_cause: false,
            has_secure_nodes: false,
            non_text_fill_animating: false,
            live_latched: false,
            loops: HashMap::default(),
            retreating_shadows: HashMap::default(),
            loop_wake: None,
            image_wake: None,
            scroll_hold_wake: None,
            launches: Default::default(),
            flight_clips: Default::default(),
            grows: HashMap::default(),
            stacks: HashMap::default(),
            order_scratch: Vec::new(),
            fold_headers: HashMap::default(),
            ride_dy: HashMap::default(),
            reflow_widths: HashMap::default(),
            wrap_glides: HashMap::default(),
            landing_holds: Default::default(),
            landed: Default::default(),
            reveals: HashMap::default(),
            reveals_kept: Vec::new(),
            reveal_chain: RevealChain::default(),
            matched: Vec::new(),
            handovers: Vec::new(),
            loop_clock: Default::default(),
            motion_scratch: Default::default(),
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            rewind: None,
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            rewind_writer_id,
            #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
            rewind_cache: Default::default(),
            completions: Default::default(),
            #[cfg(debug_assertions)]
            matched_warned: HashSet::default(),
            #[cfg(any(test, feature = "test-helpers"))]
            unseen_exit_checks: 0,
        }
    }

    #[doc(hidden)] pub fn rest(&mut self, node_index: &NodeIndex) {
        use crate::runtime::rest::{shrink_clear, shrink_map, shrink_vec};
        shrink_vec(&mut self.flying, 16);
        shrink_vec(&mut self.flights, 16);
        shrink_map(&mut self.loops, 16);
        self.retreating_shadows
            .retain(|id, _| node_index.contains_key(id));
        shrink_map(&mut self.retreating_shadows, 16);
        self.launches.rest();
        self.flight_clips.rest();
        shrink_map(&mut self.grows, 32);
        for stack in self.stacks.values_mut() {
            shrink_vec(&mut stack.order, 16);
            shrink_map(&mut stack.closing, 8);
            shrink_map(&mut stack.tops, 16);
            shrink_map(&mut stack.margins, 16);
            shrink_map(&mut stack.nested_deficits, 8);
            shrink_map(&mut stack.pending_heights, 8);
            shrink_map(&mut stack.layout_slots, 16);
            shrink_map(&mut stack.pinned_after, 16);
            stack.reorder.rest();
            shrink_vec(&mut stack.seams, 8);
            shrink_vec(&mut stack.runs, 8);
            stack.shut_exits.retain(|id| node_index.contains_key(id));
            shrink_vec(&mut stack.shut_exits, 8);
        }
        shrink_map(&mut self.stacks, 16);
        shrink_clear(&mut self.order_scratch, 16);
        self.fold_headers
            .retain(|id, _| node_index.contains_key(id));
        shrink_map(&mut self.fold_headers, 16);
        self.ride_dy.retain(|id, _| node_index.contains_key(id));
        shrink_map(&mut self.ride_dy, 16);
        shrink_map(&mut self.reflow_widths, 16);
        shrink_map(&mut self.wrap_glides, 16);
        self.landing_holds.rest();
        self.landed.rest();
        shrink_map(&mut self.reveals, 32);
        shrink_vec(&mut self.reveals_kept, 16);
        shrink_vec(&mut self.matched, 16);
        shrink_vec(&mut self.handovers, 16);
        self.completions.rest();
        if let Ok(mut scratch) = self.motion_scratch.try_borrow_mut() {
            shrink_clear(&mut scratch, 32);
        }
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        if let Ok(mut cache) = self.rewind_cache.try_borrow_mut() {
            cache.rest();
        }
        #[cfg(debug_assertions)]
        crate::runtime::rest::shrink_set(&mut self.matched_warned, 16);
    }

    /// Active soft trim: O(1) 2× hysteresis slack shrink for the attached `Rewind` tape.
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub fn trim_unused(&mut self) {
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        if let Some(rewind) = &self.rewind {
            rewind.trim_unused();
        }
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn rewind_writer_id(&self) -> u64 {
        self.rewind_writer_id
    }

    #[inline]
    #[doc(hidden)] pub fn set_has_secure_nodes(&mut self, on: bool) {
        self.has_secure_nodes = on;
    }

    /// Retained per-window heap bytes of motion tracks, flights, growth stacks, reveals, and
    /// handover buffers (measured by `.capacity()`). Deliberately excludes `rewind` because a
    /// `Rewind` tape (`Arc<Mutex<Tape>>`) can be shared across windows.
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        #[inline(always)]
        fn vb<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(size_of::<T>())
        }
        #[inline(always)]
        fn mb<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
            m.capacity().saturating_mul(size_of::<(K, V)>() + 1)
        }
        #[cfg(debug_assertions)]
        let dbg = self
            .matched_warned
            .capacity()
            .saturating_mul(size_of::<Rc<str>>() + 1);
        #[cfg(not(debug_assertions))]
        let dbg = 0;
        let mut bytes = vb(&self.flying)
            .saturating_add(vb(&self.flights))
            .saturating_add(mb(&self.loops))
            .saturating_add(mb(&self.retreating_shadows))
            .saturating_add(vb(&self.launches.launches))
            .saturating_add(vb(&self.launches.recent_sources))
            .saturating_add(self.flight_clips.retained_bytes())
            .saturating_add(mb(&self.grows))
            .saturating_add(mb(&self.stacks))
            .saturating_add(mb(&self.fold_headers))
            .saturating_add(mb(&self.ride_dy))
            .saturating_add(mb(&self.reflow_widths))
            .saturating_add(mb(&self.wrap_glides))
            .saturating_add(self.wrap_glides.values().map(|g| g.retained_bytes()).sum::<usize>())
            .saturating_add(mb(&self.reveals))
            .saturating_add(vb(&self.reveals_kept))
            .saturating_add(vb(&self.matched))
            .saturating_add(vb(&self.handovers))
            .saturating_add(self.motion_scratch.try_borrow().map_or(0, |v| vb(&v)))
            .saturating_add({
                #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
                {
                    self.rewind_cache
                        .try_borrow()
                        .map_or(0, |c| c.retained_bytes())
                }
                #[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
                {
                    0
                }
            })
            .saturating_add(dbg);
        for list in self.retreating_shadows.values() {
            bytes = bytes.saturating_add(vb(list));
        }
        for header in self.fold_headers.values() {
            bytes = bytes.saturating_add(header.capacity());
        }
        for rev in self.reveals.values() {
            if let RevealPhase::Fading { words, .. } = rev {
                bytes = bytes.saturating_add(vb(words));
            }
        }
        for h in &self.handovers {
            bytes = bytes
                .saturating_add(h.from_path.capacity())
                .saturating_add(h.to_path.capacity());
        }
        for stack in self.stacks.values() {
            bytes = bytes
                .saturating_add(vb(&stack.order))
                .saturating_add(mb(&stack.closing))
                .saturating_add(mb(&stack.tops))
                .saturating_add(mb(&stack.margins))
                .saturating_add(mb(&stack.pending_heights))
                .saturating_add(mb(&stack.layout_slots))
                .saturating_add(mb(&stack.pinned_after))
                .saturating_add(stack.reorder.estimated_bytes())
                .saturating_add(vb(&stack.seams))
                .saturating_add(vb(&stack.runs))
                .saturating_add(vb(&stack.shut_exits));
        }
        bytes
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn bloat_for_rest_test(
        &mut self,
        live: NodeId,
        live_path: String,
        dead: NodeId,
    ) {
        self.flying.reserve(512);
        self.grows.reserve(512);
        self.reveals.reserve(512);
        self.matched.reserve(512);
        self.fold_headers.reserve(512);
        self.fold_headers.insert(live, live_path);
        self.fold_headers.insert(dead, "dead/header".to_owned());
        self.motion_scratch.borrow_mut().reserve(512);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn rest_test_state(
        &self,
        id: NodeId,
    ) -> (usize, usize, usize, usize, usize, bool) {
        (
            self.flying.capacity(),
            self.grows.capacity(),
            self.reveals.capacity(),
            self.matched.capacity(),
            self.motion_scratch.borrow().capacity(),
            self.fold_headers.contains_key(&id),
        )
    }

    #[inline]
    #[doc(hidden)] pub fn retreating_shadows_of(&self, id: NodeId) -> &[RetreatingShadow] {
        if self.retreating_shadows.is_empty() {
            &[]
        } else {
            self.retreating_shadows.get(&id).map_or(&[], Vec::as_slice)
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_retreating_shadows(&self, id: NodeId) -> bool {
        !self.retreating_shadows.is_empty() && self.retreating_shadows.contains_key(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn flights(&self) -> &[TextFlight] {
        &self.flights
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn text_flight_count(&self) -> usize {
        self.flights.len()
    }

    #[inline]
    #[doc(hidden)] pub fn flights_mut(&mut self) -> &mut Vec<TextFlight> {
        &mut self.flights
    }

    #[inline]
    #[doc(hidden)] pub fn clear_flights(&mut self) {
        self.flights.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn add_caught_up(&mut self, step: f32) {
        self.caught_up += step;
    }

    #[inline]
    #[doc(hidden)] pub fn begin_slack_step(&mut self, step: f32) {
        self.slack_dt = Some(std::mem::take(&mut self.caught_up) + step);
    }

    #[inline]
    #[doc(hidden)] pub fn anim_sources(&self) -> u16 {
        self.anim_sources
    }

    #[inline]
    #[doc(hidden)] pub fn set_anim_sources(&mut self, sources: u16) {
        self.anim_sources = sources;
    }

    #[inline]
    #[doc(hidden)] pub fn add_anim_sources(&mut self, bits: u16) {
        self.anim_sources |= bits;
    }

    #[inline]
    #[doc(hidden)] pub fn set_live_latched(&mut self, live: bool) {
        self.live_latched = live;
    }

    #[inline]
    #[doc(hidden)] pub fn sync_live_anim_source(&mut self, live: bool) {
        if self.live_latched || live {
            self.anim_sources |= crate::runtime::AnimSource::LIVE;
        } else {
            self.anim_sources &= !crate::runtime::AnimSource::LIVE;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn non_text_fill_animating(&self) -> bool {
        self.non_text_fill_animating
    }

    #[inline]
    #[doc(hidden)] pub fn set_non_text_fill_animating(&mut self, animating: bool) {
        self.non_text_fill_animating = animating;
    }

    #[inline]
    #[doc(hidden)] pub fn or_non_text_fill_animating(&mut self, animating: bool) {
        self.non_text_fill_animating |= animating;
    }

    #[inline]
    #[doc(hidden)] pub fn time_scaled(&self) -> bool {
        self.time_scaled
    }

    #[inline]
    #[doc(hidden)] pub fn set_time_scaled(&mut self, scaled: bool) {
        self.time_scaled = scaled;
    }

    #[inline]
    #[doc(hidden)] pub fn enable_motion_needs_cause(&mut self) {
        self.motion_needs_cause = true;
    }

    #[inline]
    #[doc(hidden)] pub fn motion_needs_cause(&self) -> bool {
        self.motion_needs_cause
    }

    #[inline]
    #[doc(hidden)] pub fn launches(&self) -> &flights::Launches {
        &self.launches
    }

    #[inline]
    #[doc(hidden)] pub fn launches_mut(&mut self) -> &mut flights::Launches {
        &mut self.launches
    }

    #[inline]
    #[doc(hidden)] pub fn flight_clips(&self) -> &flight_clip::FlightClips {
        &self.flight_clips
    }

    #[inline]
    #[doc(hidden)] pub fn flight_clips_mut(&mut self) -> &mut flight_clip::FlightClips {
        &mut self.flight_clips
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn take_launch_trace_events(&mut self) -> Vec<flights::LaunchTraceEvent> {
        self.launches.take_trace_events()
    }

    #[inline]
    #[doc(hidden)] pub fn insert_fold_header(&mut self, id: NodeId, header: String) {
        self.fold_headers.insert(id, header);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_landing_holds(&mut self) {
        self.landing_holds.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn holds_landing(&self, id: NodeId) -> bool {
        self.landing_holds.holds(id)
    }

    #[inline]
    #[doc(hidden)] pub fn has_matched(&self) -> bool {
        !self.matched.is_empty()
    }

    #[inline]
    #[doc(hidden)] pub fn clear_handovers(&mut self) {
        self.handovers.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn handovers(&self) -> &[RecordedHandover] {
        &self.handovers
    }

    /// Records a matched handover for the current frame, collapsing chained commits (`A -> B -> C`
    /// into `A -> C`, or dropping `A -> B -> A`) within the same frame.
    #[doc(hidden)] pub fn record_handover(&mut self, h: RecordedHandover) {
        if let Some(pos) = self
            .handovers
            .iter()
            .position(|prev| prev.to_path == h.from_path)
        {
            if self.handovers[pos].from_path == h.to_path {
                self.handovers.remove(pos);
            } else {
                self.handovers[pos].to_path = h.to_path;
                self.handovers[pos].to_id = h.to_id;
                self.handovers[pos].start_rect = h.start_rect;
            }
            return;
        }
        self.handovers.push(h);
    }

    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn set_rewind(&mut self, rewind: Option<crate::rewind::Rewind>) {
        let changed = match (&self.rewind, &rewind) {
            (Some(prev), Some(next)) => !prev.same_tape(next),
            (None, None) => false,
            _ => true,
        };
        if changed {
            if let Some(next) = &rewind {
                next.mark_needs_resync();
            }
            if let Ok(mut cache) = self.rewind_cache.try_borrow_mut() {
                cache.invalidate();
            }
        }
        self.rewind = rewind;
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn matched_ids(&self) -> Vec<NodeId> {
        self.matched.iter().map(|m| m.1).collect()
    }

    /// Drops landed matched/launch flights from `flying` and `launches`; returns
    /// `(any_pruned, any_gate_flipped)`.
    #[inline]
    #[doc(hidden)] pub fn prune_landed_flights(
        &mut self,
        scene: &Scene,
        tracing: bool,
    ) -> (bool, bool) {
        if self.flying.is_empty() {
            return (false, false);
        }
        self.prune_landed_flights_cold(scene, tracing)
    }

    #[cold]
    #[inline(never)]
    fn prune_landed_flights_cold(&mut self, scene: &Scene, tracing: bool) -> (bool, bool) {
        let before = self.flying.len();
        // Screen travel ends once it lands and no ancestor still moves. An exiting flight
        // stays lifted until it's gone.
        self.flying.retain(|(id, _)| {
            scene.store().has(*id, prop::TRAVEL)
                || matches!(scene.phase(*id), Some(PresencePhase::Exiting { .. }))
        });
        if self.flying.len() != before {
            let flipped = self.launches.keep(&self.flying, tracing);
            self.flight_clips.keep(&self.flying);
            (true, flipped)
        } else {
            (false, false)
        }
    }

    /// Prunes loop, reveal, growth-stack, flying and launch entries for detached nodes.
    #[doc(hidden)] pub fn prune_detached(
        &mut self,
        scene: &Scene,
        node_index: &NodeIndex,
        reveals_limit: usize,
        tracing: bool,
    ) {
        if !self.loops.is_empty() {
            self.loops.retain(|id, _| scene.contains(*id));
        }
        if !self.retreating_shadows.is_empty() {
            self.retreating_shadows
                .retain(|id, _| scene.contains(*id) && node_index.contains_key(id));
        }
        self.cap_reveals(node_index, reveals_limit);
        // A growth stack whose container left the window (a closed tab) goes, and its rows'
        // tracks with it, so neither holds their paths' ids. One still drawing its exit stays.
        if !self.stacks.is_empty() {
            let (before, grows) = (self.stacks.len(), &mut self.grows);
            self.stacks.retain(|id, stack| {
                let keep = node_index.contains_key(id) || scene.contains(*id);
                if !keep {
                    for row in stack.order.iter().filter(|row| !node_index.contains_key(row)) { grows.remove(row); }
                }
                keep
            });
            if self.stacks.len() != before {
                self.growth_active = !self.stacks.is_empty();
                for stack in self.stacks.values_mut() { stack.invalidate_prefixes(); }
            }
        }
        if !self.ride_dy.is_empty() {
            self.ride_dy.retain(|id, _| node_index.contains_key(id));
        }
        // A flight that left the tree stays lifted and covered while it exits, so it doesn't pop.
        self.flying.retain(|(id, _)| node_index.contains_key(id));
        self.launches.keep(&self.flying, tracing);
        self.flight_clips.keep(&self.flying);
    }
}
/// Presented `[w_frac, h_frac]` from `El::live_w_frac` / `El::live_h_frac`, clamped `>= 0.0`.
/// Returns `[None, None]` in O(1) without touching the animation store when `n` has neither live
/// bindings nor retired size-fraction tracks.
#[inline(always)]
#[doc(hidden)] pub fn size_frac(scene: &Scene, n: &Node) -> [Option<f32>; 2] {
    let Some(rare) = n.cold.get().and_then(|c| c.rare.get()) else { return [None, None] };
    if rare.live.is_empty() && rare.retired_size_frac == 0 {
        return [None, None];
    }
    let mut mask = rare.retired_size_frac;
    for b in &rare.live {
        match b.property {
            crate::live::Property::WidthFrac => mask |= types::NodeRare::RETIRED_W_FRAC,
            crate::live::Property::HeightFrac => mask |= types::NodeRare::RETIRED_H_FRAC,
            _ => {}
        }
    }
    if mask == 0 {
        return [None, None];
    }
    [
        ((mask & types::NodeRare::RETIRED_W_FRAC) != 0)
            .then(|| scene.get(n.id, P_W_FRAC).unwrap_or(1.0).max(0.0)),
        ((mask & types::NodeRare::RETIRED_H_FRAC) != 0)
            .then(|| scene.get(n.id, P_H_FRAC).unwrap_or(1.0).max(0.0)),
    ]
}

/// Scales `[x0, y0, x1, y1]` along X and/or Y by `frac` (`>= 0.0`) anchored at `origin`
/// (default `[0.5, 0.5]`), leaving unbound axes bit-identical.
#[inline(always)]
#[doc(hidden)] pub fn apply_size_frac(mut edges: [f32; 4], origin: Option<[f32; 2]>, frac: [Option<f32>; 2]) -> [f32; 4] {
    if frac[0].is_none() && frac[1].is_none() {
        return edges;
    }
    let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
    if let Some(wf) = frac[0] {
        let wf = if wf.is_finite() { wf.max(0.0) } else { 0.0 };
        if wf != 1.0 {
            let w = (edges[2] - edges[0]).max(0.0);
            let nw = (w * wf).min(1e15);
            if ox == 0.0 {
                edges[2] = edges[0] + nw;
            } else if ox == 1.0 {
                edges[0] = edges[2] - nw;
            } else {
                let x0 = edges[0] + ox * (w - nw);
                edges[0] = x0;
                edges[2] = x0 + nw;
            }
        }
    }
    if let Some(hf) = frac[1] {
        let hf = if hf.is_finite() { hf.max(0.0) } else { 0.0 };
        if hf != 1.0 {
            let h = (edges[3] - edges[1]).max(0.0);
            let nh = (h * hf).min(1e15);
            if oy == 0.0 {
                edges[3] = edges[1] + nh;
            } else if oy == 1.0 {
                edges[1] = edges[3] - nh;
            } else {
                let y0 = edges[1] + oy * (h - nh);
                edges[1] = y0;
                edges[3] = y0 + nh;
            }
        }
    }
    edges
}

/// Destination transform a lifted matched flight blends into as `prop::TRAVEL` runs from 0 to 1.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct FlightDest {
    #[doc(hidden)]
    pub held: (f32, [f32; 2], [f32; 2]),
    #[doc(hidden)]
    pub dxy: [f32; 2],
    #[doc(hidden)]
    pub anc_off: [f32; 2],
    #[doc(hidden)]
    pub travel: [f32; 2],
    #[doc(hidden)]
    pub root_dy: f32,
}

/// Sum of `prop::OFFSET` (`live_offset` and `El::offset`) across a node's ancestors in `scene`.
#[inline]
#[doc(hidden)] pub fn ancestor_scene_offset(nodes: &[Node], scene: &Scene, parent: Option<usize>) -> [f32; 2] {
    let mut off = [0.0f32; 2];
    let mut cur = parent;
    while let Some(pi) = cur {
        if let Some(o) = scene.get(nodes[pi].id, prop::OFFSET) {
            off[0] += o.x;
            off[1] += o.y;
        }
        cur = nodes[pi].parent();
    }
    off
}

/// Edge delta `rest - end` between where a matched flight lands on screen (under `held` zoom,
/// ancestor scene offsets `anc_off` and scroll/growth `dxy`) and where its scene path ends.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn flight_rest_delta(
    scene: &Scene,
    n: &Node,
    p_rect: rune_motion::Rect,
    own_sc: f32,
    row_h: f32,
    held: (f32, [f32; 2], [f32; 2]),
    dxy: [f32; 2],
    anc_off: [f32; 2],
    root_dy: f32,
) -> [f32; 4] {
    let (k_d, a_d, a_to) = held;
    let frac = size_frac(scene, n);
    if (k_d - 1.0).abs() <= 1e-5
        && a_d == a_to
        && dxy == [0.0, root_dy]
        && anc_off == [0.0; 2]
        && (own_sc - 1.0).abs() <= 1e-5
        && frac == [None, None]
    {
        return [0.0; 4];
    }
    let own_off = scene.get(n.id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
    let (end_rect, anc_off) = match scene.path_end(n.id) {
        Some(r) => (r.translated(own_off), anc_off),
        // Path ended while exiting: `p_rect` already rides `parent_origin` (includes `anc_off`).
        None => (p_rect, [0.0; 2]),
    };
    let mut end = end_rect.edges();
    if row_h >= 0.0 {
        end[3] = end[1] + row_h;
    }
    let rest_raw = apply_size_frac([
        end[0] + anc_off[0] + dxy[0],
        end[1] + anc_off[1] + dxy[1],
        end[2] + anc_off[0] + dxy[0],
        end[3] + anc_off[1] + dxy[1],
    ], n.vis.origin, frac);
    let rest = if (own_sc - 1.0).abs() > 1e-5 {
        let pivot = match n.vis.origin {
            Some([ox, oy]) => [end_rect.x + anc_off[0] + ox * end_rect.w, end_rect.y + anc_off[1] + oy * end_rect.h],
            None => [end_rect.x + anc_off[0] + 0.5 * end_rect.w, end_rect.y + anc_off[1] + 0.5 * end_rect.h],
        };
        let centre = [pivot[0] + dxy[0], pivot[1] + dxy[1]];
        let centre_to = [a_to[0] + (centre[0] - a_d[0]) * k_d, a_to[1] + (centre[1] - a_d[1]) * k_d];
        let full = k_d * own_sc;
        [
            centre_to[0] + (rest_raw[0] - centre[0]) * full,
            centre_to[1] + (rest_raw[1] - centre[1]) * full,
            centre_to[0] + (rest_raw[2] - centre[0]) * full,
            centre_to[1] + (rest_raw[3] - centre[1]) * full,
        ]
    } else if (k_d - 1.0).abs() > 1e-5 || a_d != a_to {
        [
            a_to[0] + (rest_raw[0] - a_d[0]) * k_d,
            a_to[1] + (rest_raw[1] - a_d[1]) * k_d,
            a_to[0] + (rest_raw[2] - a_d[0]) * k_d,
            a_to[1] + (rest_raw[3] - a_d[1]) * k_d,
        ]
    } else {
        rest_raw
    };
    [rest[0] - end[0], rest[1] - (end[1] + root_dy), rest[2] - end[2], rest[3] - (end[3] + root_dy)]
}

impl MotionState {
    #[allow(clippy::too_many_arguments)]
    fn settle_lifted(
        &self,
        node_id: NodeId,
        node_parent: Option<usize>,
        paint: &mut paint_state::PaintState,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
        scale: f32,
        dxy: [f32; 2],
        anchor: [f32; 2],
        anchor_to: [f32; 2],
    ) {
        let [clip, fade, fade_origin]: [[f32; 4]; 3] = if self.launches().flying(node_id) {
            [crate::render::NO_CLIP, [0.0; 4], pcold.fade_origin]
        } else {
            pcold.outer.unwrap_or_else(|| {
                let clip = if paint.inh_mod_of(pinh).turn != 0 { screen_clip_of(node_parent, &paint.inh_scratch, &paint.inh_mods, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch) } else { pinh_clips.0 };
                [clip, pcold.fade, pcold.fade_origin]
            })
        };
        pinh.opacity = 1.0;
        *pinh_clips = (clip, clip);
        paint.update_inh_mod(pinh, |m| { m.paint_opacity = 1.0; m.hit_opacity = 1.0; m.scale = scale; m.turn = 0; });
        pinh.dx = dxy[0];
        pinh.dy = dxy[1];
        pinh.scale_motion = ScaleMotion::Still;
        pinh.set_scale_tracked(false);
        pinh.set_in_cache(false);
        pinh.set_skip_paint(false);
        pcold.fade = fade;
        pcold.fade_origin = fade_origin;
        pcold.paint_fade = fade;
        pcold.paint_fade_origin = fade_origin;
        pcold.rounded = None;
        pcold.group_hidden = false;
        pcold.anchor = anchor;
        pcold.anchor_to = anchor_to;
        pcold.blur = 0.0;
        pcold.brightness = 1.0;
        pcold.color_matrix = None;
        pcold.cover = [0.0; 2];
        pcold.outer = None;
        pcold.scale_target = scale;
        pcold.scale_lands_at_one = (scale - 1.0).abs() <= 1e-5;
        pcold.press_off_by = [0.0; 2];
        pcold.snap_layer = 0;
        pcold.snap_parent = None;
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flight_inh(
        &mut self,
        nodes: &[Node],
        paint: &mut paint_state::PaintState,
        scene: &Scene,
        commit_gen: u64,
        scroll: &crate::runtime::scroll::requests::ScrollTables,
        node_id: NodeId,
        node_parent: Option<usize>,
        lifted: bool,
        presented_y: f32,
        target_y: f32,
        root_dy: f32,
        env_scale: f32,
        clip_scale: f32,
        viewport: (f32, f32),
        live: bool,
        pinh: &mut Inh,
        pinh_clips: &mut ([f32; 4], [f32; 4]),
        pcold: &mut InhCold,
    ) -> Option<FlightDest> {
        let dxy = [pinh.dx - pcold.cover[0], pinh.dy - pcold.cover[1]];
        if lifted && self.launches().launched(node_id) {
            let dest_clip = if paint.inh_mod_of(pinh).turn != 0 {
                screen_clip_of(node_parent, &paint.inh_scratch, &paint.inh_mods, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch)
            } else {
                pinh_clips.0
            };
            let orig_clip_top = dest_clip[1];
            // An ancestor paint layer folds `paint_clip` / `paint_fade` into `clip` / `fade` and
            // resets them, so keep hit-test and paint top fades distinct while falling back cleanly.
            let dest_paint_top = pinh_clips.1[1].max(orig_clip_top);
            let dest_bottom = self.launches().rise_bottom(node_id, node_parent, nodes, paint, env_scale)
                .unwrap_or_else(|| pinh_clips.1[3].min(dest_clip[3]));
            let orig_hit_top_fade = (pcold.fade[1], pcold.fade_origin[1]);
            let orig_paint_top_fade = if pcold.paint_fade[1] != 0.0
                && (pinh_clips.1[1] >= orig_clip_top
                    || pcold.paint_fade_origin[1] + crate::runtime::paint::soft_edges::fade_extent(pcold.paint_fade[1]) > dest_paint_top)
            {
                (pcold.paint_fade[1], pcold.paint_fade_origin[1])
            } else {
                orig_hit_top_fade
            };
            let (scale, anchor, anchor_to) = pcold.still;
            self.settle_lifted(node_id, node_parent, paint, pinh, pinh_clips, pcold, scale, dxy, anchor, anchor_to);
            let raw_dy = pinh.dy;
            let fix = self.launches_mut().offset_fix(scene, node_id, [pinh.dx, pinh.dy], commit_gen, live);
            (pinh.dx, pinh.dy) = (pinh.dx + fix[0], pinh.dy + fix[1]);
            let straight = anchor_to[1] + (presented_y + pinh.dy - anchor[1]) * scale;
            let dest_top_pt = anchor_to[1] + (target_y + raw_dy - anchor[1]) * scale;
            let height = scene.presented(node_id).map_or(0.0, |p| p.rect.h * scale);
            let ([dx, dy], spill) = self.launches_mut().rise_offset(
                scene, node_id, scroll, scale, straight, dest_top_pt, dest_bottom / env_scale - height, live,
            );
            pinh.dx += dx;
            pinh.dy += dy;
            let cur_top_pt = straight + dy * scale;
            let mut clip = self.launches().slot_clip(scene, node_id, cur_top_pt, dest_top_pt, env_scale)
                .unwrap_or(crate::render::NO_CLIP);
            let mut paint_clip = clip;
            if let Some(spill) = spill {
                let edge = dest_bottom + spill * env_scale;
                clip[3] = clip[3].min(edge);
                paint_clip[3] = paint_clip[3].min(edge);
            }
            let slot_top = clip[1];
            let upward = self.launches().source_top(node_id).is_some_and(|st| st * env_scale >= dest_paint_top - 1.0);
            // When launching upward from below the destination's top clip (e.g. a prompt rising
            // from the composer into a timeline under a sticky session header), preserve the
            // destination's top clip and sticky-header paint clip so tall bubbles never paint
            // over header chrome while airborne.
            if upward {
                clip[1] = clip[1].max(orig_clip_top);
                paint_clip[1] = paint_clip[1].max(dest_paint_top);
            }
            // Soften the active top clip edge without popping on handoff or landing: keep the
            // destination's sticky-header fade whenever it reaches at least as deep as the unroll
            // feather, and otherwise slide the 16 pt linear unroll feather from `slot_top` so
            // `pack_fade` glides smoothly under even a hard top clip.
            let feather_max = (16.0 * scale * env_scale).clamp(0.0, 65504.0);
            let hidden_px = self.launches().slot_hidden_top_px(scene, node_id, env_scale);
            let unroll_active = hidden_px > 0.5 && slot_top > crate::render::NO_CLIP[1] + 1.0;
            let unroll_feather = feather_max.min(hidden_px);
            if upward {
                if orig_hit_top_fade.0 != 0.0 {
                    pcold.fade[1] = orig_hit_top_fade.0;
                    pcold.fade_origin[1] = orig_hit_top_fade.1;
                }
                let orig_end = if orig_paint_top_fade.0 != 0.0 {
                    orig_paint_top_fade.1 + crate::runtime::paint::soft_edges::fade_extent(orig_paint_top_fade.0)
                } else {
                    f32::NEG_INFINITY
                };
                if unroll_active && slot_top + unroll_feather > paint_clip[1] && slot_top + unroll_feather > orig_end {
                    pcold.paint_fade[1] = -unroll_feather;
                    pcold.paint_fade_origin[1] = slot_top;
                } else if orig_paint_top_fade.0 != 0.0 {
                    pcold.paint_fade[1] = orig_paint_top_fade.0;
                    pcold.paint_fade_origin[1] = orig_paint_top_fade.1;
                }
            } else if unroll_active {
                pcold.paint_fade[1] = -unroll_feather;
                pcold.paint_fade_origin[1] = slot_top;
                pcold.fade[1] = -unroll_feather;
                pcold.fade_origin[1] = slot_top;
            }
            // Soften the launching slot's bottom clip while the rising element still extends past
            // it, tapering to 0 as its bottom clears the slot.
            if clip[3] < crate::render::NO_CLIP[3] - 1.0
                && let Some(p) = scene.presented(node_id)
            {
                let cur_bot_px = (cur_top_pt + p.rect.h * scale) * env_scale;
                let below_px = (cur_bot_px - clip[3]).max(0.0);
                if below_px > 0.5 {
                    let feather = feather_max.min(below_px);
                    pcold.paint_fade[3] = -feather;
                    pcold.paint_fade_origin[3] = clip[3];
                    pcold.fade[3] = -feather;
                    pcold.fade_origin[3] = clip[3];
                }
            }
            *pinh_clips = (clip, paint_clip);
            return None;
        }
        let held = pcold.held;
        let travel = scene.get(node_id, prop::TRAVEL).map_or([1.0, 1.0], |v| [v.x, v.y]);
        let k_t = (0.5 * (travel[0] + travel[1])).clamp(0.0, 1.0);
        let scale = 1.0 + (held.0 - 1.0) * k_t;
        let anc_off = ancestor_scene_offset(nodes, scene, node_parent);
        if lifted {
            self.settle_lifted(node_id, node_parent, paint, pinh, pinh_clips, pcold, scale, dxy, [0.0; 2], [0.0; 2]);
            self.flight_clips_mut().apply(node_id, travel, clip_scale, viewport, live, pinh_clips, pcold);
        } else {
            paint.update_inh_mod(pinh, |m| m.scale = scale);
            pinh.dx = dxy[0];
            pinh.dy = dxy[1];
            pinh.scale_motion = ScaleMotion::Still;
            pinh.set_scale_tracked(false);
            pcold.anchor = [0.0; 2];
            pcold.anchor_to = [0.0; 2];
            pcold.cover = [0.0; 2];
            pcold.outer = None;
            pcold.scale_target = scale;
            pcold.press_off_by = [0.0; 2];
            pcold.snap_layer = 0;
            pcold.snap_parent = None;
        }
        Some(FlightDest { held, dxy, anc_off, travel, root_dy })
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn schedule_loop_wake(
        &mut self,
        paint: &mut paint_state::PaintState,
        scene: &Scene,
        clock: f64,
        time_scale: f32,
        node_id: NodeId,
        lnow: f64,
        now: f64,
        ambient: &mut Option<f64>,
    ) {
        if let Some(track) = self.loop_track(node_id).copied() {
            let node_k = scene.store().node_time_scale(node_id) as f64;
            let wall_clock = matches!(track.spec().kind, rune_motion::LoopKind::OpacityCycle(_));
            let active = track.active(lnow);
            let running = time_scale > 0.0 && node_k > 0.0;
            let armed_dwell = if active && running && let Some(rem) = track.dwell_remaining(lnow) {
                let window_rem = rem / node_k;
                let window_wake = now + window_rem;
                let wall_rem = window_rem / f64::from(time_scale);
                let wake = clock + wall_rem;
                if wall_rem.is_finite() && wall_rem > 0.0 && window_wake.is_finite() && wake.is_finite() && wake > clock && window_wake > now {
                    paint.note_cycle_other_deadline();
                    self.arm_loop_wake(wake, window_wake);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if armed_dwell {
                // Single timer wake at the end of the flat `Easing::Piecewise` dwell segment.
            } else if let Some(dt) = track.frame_interval().filter(|_| active) {
                if wall_clock || running {
                    *ambient = Some(ambient.map_or(dt, |a| a.min(dt)));
                    let wake = clock + dt;
                    self.arm_loop_wake(wake, now + dt * time_scale as f64);
                }
            } else if running {
                self.mark_loops_active(active);
            }
            if running && let Some(start) = track.pending_start(lnow) {
                let window_start = now + (start - lnow) / node_k;
                // Non-moving sequences preserve their pending start wake in `rearm_loop_wake`,
                // fail closed at `start` in `sequence::plan_opacities_into`, and still block
                // `PoseOnly` deferral in `can_defer_ambient_loop_wake`.
                if !matches!(track.spec().kind, rune_motion::LoopKind::Sequence(seq) if !seq.moves()) {
                    paint.note_cycle_other_deadline();
                }
                let wake = clock + (window_start - now) / time_scale as f64;
                self.arm_loop_wake(wake, window_start);
            }
        }
    }
}

/// Product of node `n`'s active element-state scales (`El::press_scale`, `El::hover_scale`, and
/// `El::group_scale`). Returns `1.0` with zero store lookups when none are set.
#[inline]
#[doc(hidden)] pub fn interaction_scale(scene: &Scene, n: &Node, target: [f32; 4]) -> f32 {
    let has_press = has_uniform_press_scale(scene, n, target);
    let (has_hover, has_group) = n.vis.cold.get().map_or((false, false), |c| {
        (c.hover_scale.is_some(), c.group_scale.is_some())
    });
    if !has_press && !has_hover && !has_group {
        return 1.0;
    }
    let pk = if has_press { scene.get(n.id, P_PRESS_SCALE).unwrap_or(1.0) } else { 1.0 };
    let hk = if has_hover { scene.get(n.id, P_HOVER_SCALE).unwrap_or(1.0) } else { 1.0 };
    let gk = if has_group { scene.get(n.id, P_GROUP_SCALE).unwrap_or(1.0) } else { 1.0 };
    pk * hk * gk
}
