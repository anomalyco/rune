//! Outlined cold helpers for [`super::MotionState`] and [`super`] motion-track utilities.
//!
//! Keeps idle `rest` compaction, `retained_bytes` residency accounting, test-only rest-state
//! fixtures, matched-handover recording, detached-node pruning, `settle_lifted` inheritance
//! resets, `schedule_loop_wake` deadline arming, and slow `size_frac` / `apply_size_frac` /
//! `flight_rest_delta` / `interaction_scale` branches out of line.

use super::*;

pub(super) struct FlightRestArgs {
    pub(super) held: (f32, [f32; 2], [f32; 2]),
    pub(super) dxy: [f32; 2],
    pub(super) anc_off: [f32; 2],
    pub(super) root_dy: f32,
    pub(super) frac: [Option<f32>; 2],
}

pub(super) struct LiftedTarget {
    pub(super) node_id: NodeId,
    pub(super) node_parent: Option<usize>,
}

pub(super) struct LiftedPose {
    pub(super) scale: f32,
    pub(super) dxy: [f32; 2],
    pub(super) anchor: [f32; 2],
    pub(super) anchor_to: [f32; 2],
}

pub(super) struct InhSlot<'a> {
    pub(super) inh: &'a mut Inh,
    pub(super) clips: &'a mut ([f32; 4], [f32; 4]),
    pub(super) cold: &'a mut InhCold,
}

pub(super) struct LoopWakeArgs {
    pub(super) clock: f64,
    pub(super) time_scale: f32,
    pub(super) lnow: f64,
    pub(super) now: f64,
}

#[cold] #[inline(never)]
pub(super) fn rest(motion: &mut MotionState, node_index: &NodeIndex) {
    use crate::runtime::rest::{shrink_clear, shrink_map, shrink_vec};
    shrink_vec(&mut motion.flying, 16);
    shrink_vec(&mut motion.flights, 16);
    shrink_map(&mut motion.loops, 16);
    motion.retreating_shadows.retain(|id, _| node_index.contains_key(id));
    shrink_map(&mut motion.retreating_shadows, 16);
    motion.launches.rest();
    motion.flight_clips.rest();
    shrink_map(&mut motion.grows, 32);
    for stack in motion.stacks.values_mut() {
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
    shrink_map(&mut motion.stacks, 16);
    shrink_clear(&mut motion.order_scratch, 16);
    motion.fold_headers.retain(|id, _| node_index.contains_key(id));
    shrink_map(&mut motion.fold_headers, 16);
    motion.ride_dy.retain(|id, _| node_index.contains_key(id));
    shrink_map(&mut motion.ride_dy, 16);
    motion.ride_phase_base.retain(|id, _| node_index.contains_key(id));
    shrink_map(&mut motion.ride_phase_base, 16);
    shrink_map(&mut motion.reflow_widths, 16);
    shrink_map(&mut motion.wrap_glides, 16);
    motion.landing_holds.rest();
    motion.landed.rest();
    shrink_map(&mut motion.reveals, 32);
    shrink_vec(&mut motion.reveals_kept, 16);
    shrink_vec(&mut motion.matched, 16);
    shrink_vec(&mut motion.handovers, 16);
    motion.completions.rest();
    if let Ok(mut scratch) = motion.motion_scratch.try_borrow_mut() { shrink_clear(&mut scratch, 32); }
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    if let Ok(mut cache) = motion.rewind_cache.try_borrow_mut() { cache.rest(); }
    #[cfg(debug_assertions)]
    crate::runtime::rest::shrink_set(&mut motion.matched_warned, 16);
}

#[cold] #[inline(never)]
pub(super) fn retained_bytes(motion: &MotionState) -> usize {
    #[inline(always)]
    fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }
    #[inline(always)]
    fn mb<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize { m.capacity().saturating_mul(size_of::<(K, V)>() + 1) }
    #[cfg(debug_assertions)]
    let dbg = motion.matched_warned.capacity().saturating_mul(size_of::<Rc<str>>() + 1);
    #[cfg(not(debug_assertions))]
    let dbg = 0;
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    let rewind_bytes = motion.rewind_cache.try_borrow().map_or(0, |c| c.retained_bytes());
    #[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
    let rewind_bytes = 0;
    let mut bytes = vb(&motion.flying)
        .saturating_add(vb(&motion.flights))
        .saturating_add(mb(&motion.loops))
        .saturating_add(mb(&motion.retreating_shadows))
        .saturating_add(vb(&motion.launches.launches))
        .saturating_add(vb(&motion.launches.recent_sources))
        .saturating_add(motion.flight_clips.retained_bytes())
        .saturating_add(mb(&motion.grows))
        .saturating_add(mb(&motion.stacks))
        .saturating_add(mb(&motion.fold_headers))
        .saturating_add(mb(&motion.ride_dy))
        .saturating_add(mb(&motion.ride_phase_base))
        .saturating_add(mb(&motion.reflow_widths))
        .saturating_add(mb(&motion.wrap_glides))
        .saturating_add(motion.wrap_glides.values().map(|g| g.retained_bytes()).sum::<usize>())
        .saturating_add(mb(&motion.reveals))
        .saturating_add(vb(&motion.reveals_kept))
        .saturating_add(vb(&motion.matched))
        .saturating_add(vb(&motion.handovers))
        .saturating_add(motion.motion_scratch.try_borrow().map_or(0, |v| vb(&v)))
        .saturating_add(rewind_bytes)
        .saturating_add(dbg);
    for list in motion.retreating_shadows.values() { bytes = bytes.saturating_add(vb(list)); }
    for header in motion.fold_headers.values() { bytes = bytes.saturating_add(header.capacity()); }
    for rev in motion.reveals.values() {
        if let RevealPhase::Fading { words, .. } = rev { bytes = bytes.saturating_add(vb(words)); }
    }
    for h in &motion.handovers {
        bytes = bytes.saturating_add(h.from_path.capacity()).saturating_add(h.to_path.capacity());
    }
    for stack in motion.stacks.values() {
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
#[cold] #[inline(never)]
pub(super) fn bloat_for_rest_test(motion: &mut MotionState, live: NodeId, live_path: String, dead: NodeId) {
    motion.flying.reserve(512);
    motion.grows.reserve(512);
    motion.reveals.reserve(512);
    motion.matched.reserve(512);
    motion.fold_headers.reserve(512);
    motion.fold_headers.insert(live, live_path);
    motion.fold_headers.insert(dead, "dead/header".to_owned());
    motion.motion_scratch.borrow_mut().reserve(512);
}

#[cfg(any(test, feature = "test-helpers"))]
#[cold] #[inline(never)]
pub(super) fn rest_test_state(motion: &MotionState, id: NodeId) -> (usize, usize, usize, usize, usize, bool) {
    (
        motion.flying.capacity(), motion.grows.capacity(), motion.reveals.capacity(),
        motion.matched.capacity(), motion.motion_scratch.borrow().capacity(), motion.fold_headers.contains_key(&id),
    )
}

#[cold] #[inline(never)]
pub(super) fn record_handover(motion: &mut MotionState, h: RecordedHandover) {
    if let Some(pos) = motion.handovers.iter().position(|prev| prev.to_path == h.from_path) {
        if motion.handovers[pos].from_path == h.to_path {
            motion.handovers.remove(pos);
        } else {
            motion.handovers[pos].to_path = h.to_path;
            motion.handovers[pos].to_id = h.to_id;
            motion.handovers[pos].start_rect = h.start_rect;
        }
        return;
    }
    motion.handovers.push(h);
}

#[cold] #[inline(never)]
pub(super) fn prune_landed_flights(motion: &mut MotionState, scene: &Scene, tracing: bool) -> (bool, bool) {
    let before = motion.flying.len();
    // Screen travel ends once it lands and no ancestor still moves. An exiting flight
    // stays lifted until it's gone.
    motion.flying.retain(|(id, _)| {
        scene.store().has(*id, prop::TRAVEL) || scene_access::is_exiting_phase(scene, *id)
    });
    if motion.flying.len() != before {
        let flipped = motion.launches.keep(&motion.flying, tracing);
        motion.flight_clips.keep(&motion.flying);
        (true, flipped)
    } else {
        (false, false)
    }
}

#[inline(never)]
pub(super) fn prune_detached(
    motion: &mut MotionState, scene: &Scene, node_index: &NodeIndex, reveals_limit: usize, tracing: bool,
) {
    if !motion.loops.is_empty() { motion.loops.retain(|id, _| scene.contains(*id)); }
    if !motion.retreating_shadows.is_empty() {
        motion.retreating_shadows.retain(|id, _| scene.contains(*id) && node_index.contains_key(id));
    }
    motion.cap_reveals(node_index, reveals_limit);
    // A growth stack whose container left the window (a closed tab) goes, and its rows'
    // tracks with it, so neither holds their paths' ids. One still drawing its exit stays.
    if !motion.stacks.is_empty() {
        let (before, grows) = (motion.stacks.len(), &mut motion.grows);
        motion.stacks.retain(|id, stack| {
            let keep = node_index.contains_key(id) || scene.contains(*id);
            if !keep {
                for row in stack.order.iter().filter(|row| !node_index.contains_key(row)) { grows.remove(row); }
            }
            keep
        });
        if motion.stacks.len() != before {
            motion.growth_active = !motion.stacks.is_empty();
            for stack in motion.stacks.values_mut() { stack.invalidate_prefixes(); }
        }
    }
    if !motion.ride_dy.is_empty() { motion.ride_dy.retain(|id, _| node_index.contains_key(id)); }
    if !motion.ride_phase_base.is_empty() { motion.ride_phase_base.retain(|id, _| node_index.contains_key(id)); }
    // A flight that left the tree stays lifted and covered while it exits, so it doesn't pop.
    motion.flying.retain(|(id, _)| node_index.contains_key(id));
    motion.launches.keep(&motion.flying, tracing);
    motion.flight_clips.keep(&motion.flying);
}

#[cold] #[inline(never)]
pub(super) fn size_frac_slow(scene: &Scene, id: NodeId, rare: &types::NodeRare) -> [Option<f32>; 2] {
    let mut mask = rare.retired_size_frac;
    for b in &rare.live {
        match b.property {
            crate::live::Property::WidthFrac => mask |= types::NodeRare::RETIRED_W_FRAC,
            crate::live::Property::HeightFrac => mask |= types::NodeRare::RETIRED_H_FRAC,
            _ => {}
        }
    }
    if mask == 0 { return [None, None]; }
    [
        ((mask & types::NodeRare::RETIRED_W_FRAC) != 0).then(|| scene_access::get_custom(scene, id, P_W_FRAC).unwrap_or(1.0).max(0.0)),
        ((mask & types::NodeRare::RETIRED_H_FRAC) != 0).then(|| scene_access::get_custom(scene, id, P_H_FRAC).unwrap_or(1.0).max(0.0)),
    ]
}

#[inline]
fn scale_axis(lo: f32, hi: f32, origin: f32, frac: f32) -> (f32, f32) {
    let f = if frac.is_finite() { frac.max(0.0) } else { 0.0 };
    if f == 1.0 { return (lo, hi); }
    let span = (hi - lo).max(0.0);
    let next = (span * f).min(1e15);
    if origin == 0.0 {
        (lo, lo + next)
    } else if origin == 1.0 {
        (hi - next, hi)
    } else {
        let start = lo + origin * (span - next);
        (start, start + next)
    }
}

#[cold] #[inline(never)]
pub(super) fn apply_size_frac_slow(mut edges: [f32; 4], origin: Option<[f32; 2]>, frac: [Option<f32>; 2]) -> [f32; 4] {
    let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
    if let Some(wf) = frac[0] { (edges[0], edges[2]) = scale_axis(edges[0], edges[2], ox, wf); }
    if let Some(hf) = frac[1] { (edges[1], edges[3]) = scale_axis(edges[1], edges[3], oy, hf); }
    edges
}

#[cold] #[inline(never)]
pub(super) fn flight_rest_delta_slow(
    scene: &Scene, n: &Node, p_rect: rune_motion::Rect, own_sc: f32, row_h: f32, args: FlightRestArgs,
) -> [f32; 4] {
    let (k_d, a_d, a_to) = args.held;
    let own_off = scene_access::get_offset_or_zero(scene, n.id);
    let (end_rect, anc_off) = match scene.path_end(n.id) {
        Some(r) => (r.translated(own_off), args.anc_off),
        // Path ended while exiting: `p_rect` already rides `parent_origin` (includes `anc_off`).
        None => (p_rect, [0.0; 2]),
    };
    let mut end = end_rect.edges();
    if row_h >= 0.0 { end[3] = end[1] + row_h; }
    let dxy = args.dxy;
    let rest_raw = apply_size_frac(
        [end[0] + anc_off[0] + dxy[0], end[1] + anc_off[1] + dxy[1], end[2] + anc_off[0] + dxy[0], end[3] + anc_off[1] + dxy[1]],
        n.vis.origin, args.frac,
    );
    let rest = if (own_sc - 1.0).abs() > 1e-5 {
        let [ox, oy] = n.vis.origin.unwrap_or([0.5, 0.5]);
        let centre = [end_rect.x + anc_off[0] + ox * end_rect.w + dxy[0], end_rect.y + anc_off[1] + oy * end_rect.h + dxy[1]];
        let centre_to = [a_to[0] + (centre[0] - a_d[0]) * k_d, a_to[1] + (centre[1] - a_d[1]) * k_d];
        let full = k_d * own_sc;
        [
            centre_to[0] + (rest_raw[0] - centre[0]) * full, centre_to[1] + (rest_raw[1] - centre[1]) * full,
            centre_to[0] + (rest_raw[2] - centre[0]) * full, centre_to[1] + (rest_raw[3] - centre[1]) * full,
        ]
    } else if (k_d - 1.0).abs() > 1e-5 || a_d != a_to {
        [
            a_to[0] + (rest_raw[0] - a_d[0]) * k_d, a_to[1] + (rest_raw[1] - a_d[1]) * k_d,
            a_to[0] + (rest_raw[2] - a_d[0]) * k_d, a_to[1] + (rest_raw[3] - a_d[1]) * k_d,
        ]
    } else {
        rest_raw
    };
    [rest[0] - end[0], rest[1] - (end[1] + args.root_dy), rest[2] - end[2], rest[3] - (end[3] + args.root_dy)]
}

#[cold] #[inline(never)]
pub(super) fn settle_lifted(
    motion: &MotionState, target: LiftedTarget, paint: &mut paint_state::PaintState, pose: LiftedPose, slot: InhSlot<'_>,
) {
    let (pinh, pinh_clips, pcold) = (slot.inh, slot.clips, slot.cold);
    let [clip, fade, fade_origin]: [[f32; 4]; 3] = if motion.launches().flying(target.node_id) {
        [crate::render::NO_CLIP, [0.0; 4], pcold.fade_origin]
    } else {
        pcold.outer.unwrap_or_else(|| {
            let clip = if paint.inh_mod_of(pinh).turn != 0 {
                screen_clip_of(target.node_parent, &paint.inh_scratch, &paint.inh_mods, &paint.inh_clips, &paint.inh_cold, &paint.turn_scratch)
            } else {
                pinh_clips.0
            };
            [clip, pcold.fade, pcold.fade_origin]
        })
    };
    pinh.opacity = 1.0;
    *pinh_clips = (clip, clip);
    paint.update_inh_mod(pinh, |m| { m.paint_opacity = 1.0; m.hit_opacity = 1.0; m.scale = pose.scale; m.turn = 0; });
    pinh.dx = pose.dxy[0];
    pinh.dy = pose.dxy[1];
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
    pcold.anchor = pose.anchor;
    pcold.anchor_to = pose.anchor_to;
    pcold.blur = 0.0;
    pcold.brightness = 1.0;
    pcold.color_matrix = None;
    pcold.cover = [0.0; 2];
    pcold.outer = None;
    pcold.scale_target = pose.scale;
    pcold.scale_lands_at_one = (pose.scale - 1.0).abs() <= 1e-5;
    pcold.press_off_by = [0.0; 2];
    pcold.snap_layer = 0;
    pcold.snap_parent = None;
}

#[cold] #[inline(never)]
pub(super) fn schedule_loop_wake(
    motion: &mut MotionState, paint: &mut paint_state::PaintState, scene: &Scene,
    node_id: NodeId, args: LoopWakeArgs, ambient: &mut Option<f64>,
) {
    let Some(track) = motion.loop_track(node_id).copied() else { return };
    let (clock, time_scale, lnow, now) = (args.clock, args.time_scale, args.lnow, args.now);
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
            motion.arm_loop_wake(wake, window_wake);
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
            motion.arm_loop_wake(clock + dt, now + dt * time_scale as f64);
        }
    } else if running {
        motion.mark_loops_active(active);
    }
    if running && let Some(start) = track.pending_start(lnow) {
        let window_start = now + (start - lnow) / node_k;
        // Non-moving sequences preserve their pending start wake in `rearm_loop_wake`,
        // fail closed at `start` in `sequence::plan_opacities_into`, and still block
        // `PoseOnly` deferral in `can_defer_ambient_loop_wake`.
        if !matches!(track.spec().kind, rune_motion::LoopKind::Sequence(seq) if !seq.moves()) {
            paint.note_cycle_other_deadline();
        }
        motion.arm_loop_wake(clock + (window_start - now) / time_scale as f64, window_start);
    }
}

#[cold] #[inline(never)]
pub(super) fn interaction_scale_slow(scene: &Scene, id: NodeId, has_press: bool, has_hover: bool, has_group: bool) -> f32 {
    let pk = if has_press { scene_access::get_custom(scene, id, P_PRESS_SCALE).unwrap_or(1.0) } else { 1.0 };
    let hk = if has_hover { scene_access::get_custom(scene, id, P_HOVER_SCALE).unwrap_or(1.0) } else { 1.0 };
    let gk = if has_group { scene_access::get_custom(scene, id, P_GROUP_SCALE).unwrap_or(1.0) } else { 1.0 };
    pk * hk * gk
}
