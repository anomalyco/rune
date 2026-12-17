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
            time_scaled: false,
            motion_needs_cause: false,
            has_secure_nodes: false,
            non_text_fill_animating: false,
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
            let grows = &mut self.grows;
            self.stacks.retain(|id, stack| {
                let keep = node_index.contains_key(id) || scene.contains(*id);
                if !keep {
                    for row in stack
                        .order
                        .iter()
                        .filter(|row| !node_index.contains_key(row))
                    {
                        grows.remove(row);
                    }
                }
                keep
            });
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
