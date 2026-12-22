//! Render-side motion state and track lifecycle, coordinating loop, reveal, growth and scroll
//! track submodules.
use super::*;

#[doc(hidden)] pub mod growth;
#[doc(hidden)] pub mod loops;
#[doc(hidden)] pub mod reveals;
#[doc(hidden)] pub mod scrolling;
#[doc(hidden)] pub mod wrap_glide;
mod cold;

#[doc(hidden)] pub use loops::{scene_color, shadow_at_in, shadow_loop_alpha_in};
#[doc(hidden)] pub use wrap_glide::{DepartingGlide, DepartingGlides, record_departing_glide};
#[doc(hidden)] pub use scrolling::{
    SCROLL_DECAY, any_virtual_extent_correction, mark_ancestors, mark_ancestors_tree,
    scrolled_delta_f64, scrolled_delta_f64_tree, virtual_layout_origin_between_in,
    virtual_layout_origin_between_tree, virtual_omitted_under_in, virtual_omitted_under_path,
    virtual_omitted_under_tree,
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

    #[inline]
    #[doc(hidden)] pub fn rest(&mut self, node_index: &NodeIndex) {
        cold::rest(self, node_index);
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
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        cold::retained_bytes(self)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn bloat_for_rest_test(&mut self, live: NodeId, live_path: String, dead: NodeId) {
        cold::bloat_for_rest_test(self, live, live_path, dead);
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn rest_test_state(&self, id: NodeId) -> (usize, usize, usize, usize, usize, bool) {
        cold::rest_test_state(self, id)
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
    #[inline]
    #[doc(hidden)] pub fn record_handover(&mut self, h: RecordedHandover) {
        cold::record_handover(self, h);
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
        cold::prune_landed_flights(self, scene, tracing)
    }

    /// Prunes loop, reveal, growth-stack, flying and launch entries for detached nodes.
    #[inline]
    #[doc(hidden)] pub fn prune_detached(&mut self, scene: &Scene, node_index: &NodeIndex, reveals_limit: usize, tracing: bool) {
        cold::prune_detached(self, scene, node_index, reveals_limit, tracing);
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
    cold::size_frac_slow(scene, n.id, rare)
}

/// Scales `[x0, y0, x1, y1]` along X and/or Y by `frac` (`>= 0.0`) anchored at `origin`
/// (default `[0.5, 0.5]`), leaving unbound axes bit-identical.
#[inline(always)]
#[doc(hidden)] pub fn apply_size_frac(edges: [f32; 4], origin: Option<[f32; 2]>, frac: [Option<f32>; 2]) -> [f32; 4] {
    if frac[0].is_none() && frac[1].is_none() {
        return edges;
    }
    cold::apply_size_frac_slow(edges, origin, frac)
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

#[inline]
#[doc(hidden)] pub fn ancestor_scene_offset_tree(tree: &types::TreeState, scene: &Scene, parent: Option<usize>) -> [f32; 2] {
    let mut off = [0.0f32; 2];
    let mut cur = parent;
    while let Some(pi) = cur {
        let n = tree.node(pi);
        if let Some(o) = scene.get(n.id, prop::OFFSET) {
            off[0] += o.x;
            off[1] += o.y;
        }
        cur = n.parent();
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
    cold::flight_rest_delta_slow(scene, n, p_rect, own_sc, row_h, cold::FlightRestArgs { held, dxy, anc_off, root_dy, frac })
}

#[derive(Clone, Copy)]
enum FlightNodes<'a> { Tree(&'a types::TreeState), Slice(&'a [Node]) }

impl MotionState {

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flight_inh(
        &mut self, nodes: &[Node], paint: &mut paint_state::PaintState, scene: &Scene, commit_gen: u64,
        scroll: &crate::runtime::scroll::requests::ScrollTables, node_id: NodeId, node_parent: Option<usize>,
        lifted: bool, presented_y: f32, target_y: f32, root_dy: f32, env_scale: f32, clip_scale: f32,
        viewport: (f32, f32), live: bool, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold: &mut InhCold,
    ) -> Option<FlightDest> {
        self.flight_inh_with(FlightNodes::Slice(nodes), paint, scene, commit_gen, scroll, node_id, node_parent, lifted, presented_y, target_y, root_dy, env_scale, clip_scale, viewport, live, pinh, pinh_clips, pcold)
    }

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn flight_inh_tree(
        &mut self, tree: &types::TreeState, paint: &mut paint_state::PaintState, scene: &Scene, commit_gen: u64,
        scroll: &crate::runtime::scroll::requests::ScrollTables, node_id: NodeId, node_parent: Option<usize>,
        lifted: bool, presented_y: f32, target_y: f32, root_dy: f32, env_scale: f32, clip_scale: f32,
        viewport: (f32, f32), live: bool, pinh: &mut Inh, pinh_clips: &mut ([f32; 4], [f32; 4]), pcold: &mut InhCold,
    ) -> Option<FlightDest> {
        self.flight_inh_with(FlightNodes::Tree(tree), paint, scene, commit_gen, scroll, node_id, node_parent, lifted, presented_y, target_y, root_dy, env_scale, clip_scale, viewport, live, pinh, pinh_clips, pcold)
    }

    #[allow(clippy::too_many_arguments)]
    fn flight_inh_with(
        &mut self,
        nodes: FlightNodes<'_>,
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
            let dest_bottom = match nodes {
                FlightNodes::Tree(t) => self.launches().rise_bottom_tree(node_id, node_parent, t, paint, env_scale),
                FlightNodes::Slice(ns) => self.launches().rise_bottom(node_id, node_parent, ns, paint, env_scale),
            }.unwrap_or_else(|| pinh_clips.1[3].min(dest_clip[3]));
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
            cold::settle_lifted(self, cold::LiftedTarget { node_id, node_parent }, paint, cold::LiftedPose { scale, dxy, anchor, anchor_to }, cold::InhSlot { inh: pinh, clips: pinh_clips, cold: pcold });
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
        let anc_off = match nodes {
            FlightNodes::Tree(t) => ancestor_scene_offset_tree(t, scene, node_parent),
            FlightNodes::Slice(ns) => ancestor_scene_offset(ns, scene, node_parent),
        };
        if lifted {
            cold::settle_lifted(self, cold::LiftedTarget { node_id, node_parent }, paint, cold::LiftedPose { scale, dxy, anchor: [0.0; 2], anchor_to: [0.0; 2] }, cold::InhSlot { inh: pinh, clips: pinh_clips, cold: pcold });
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

    #[inline]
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
        cold::schedule_loop_wake(self, paint, scene, node_id, cold::LoopWakeArgs { clock, time_scale, lnow, now }, ambient);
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
    cold::interaction_scale_slow(scene, n.id, has_press, has_hover, has_group)
}
