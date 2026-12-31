//! Rigid-glide stepping for the `SpatialNode` pure-scroll fast path, including cumulative
//! ancestor scroll offsets and parent glide handoff for nested scrollports.

#![forbid(unsafe_code)]

use super::*;

const MAX_FAST_RIGID_TRACKS: usize = 32;

fn spatial_rigid_input(e: &SpatialEntry, offset_pt: [f64; 2], s: f32) -> ([f32; 2], InhCold) {
    let phase_y = e.snap_phase_px[1] + spatial::base_frac_px(e.base_y_pt, s);
    let sp = phase_y as f32;
    let mut cold = InhCold {
        snap_phase: sp,
        snap_phase_err: phase_y - f64::from(sp),
        ..InhCold::DEFAULT
    };
    let mut rigid = e.pre_rigid_pt;
    if e.has_scroll_y_state {
        let drawn_y = e.base_y_pt - offset_pt[1];
        let drawn32 = drawn_y as f32;
        if drawn_y != f64::from(drawn32)
            || drawn_y.abs() >= crate::el::virtual_list::VIRTUAL_REBASE_THRESHOLD
        {
            scroll_pose::add_f64_err(&mut rigid[1], &mut cold.scroll_rigid_err, -drawn_y);
        } else {
            rigid[1] -= drawn32;
        }
        cold.in_scroll = true;
    }
    if e.scroll_axes[0] {
        rigid[0] -= (-offset_pt[0]) as f32;
    }
    (rigid, cold)
}

pub(super) fn spatial_rigid_raw(
    entries: &[SpatialEntry],
    e: &SpatialEntry,
    offset_pt: [f64; 2],
    s: f32,
) -> [f32; 2] {
    let (mut rigid, mut cold) = spatial_rigid_input(e, offset_pt, s);
    if e.parent != 0
        && let Some(anc) = scroll_pose::spatial_ancestor_scroll_rigid(entries, e.parent)
    {
        let mut pcold = InhCold::DEFAULT;
        scroll_pose::apply_spatial_ancestor_rigid(&mut pcold, &mut cold, &mut rigid, anc);
    }
    [
        pixel_snap::quantize_px(rigid[0] * s),
        scroll_pose::quantize_rigid_y(rigid[1], cold.scroll_rigid_err, cold.snap_phase, cold.snap_phase_err, s),
    ]
}

#[inline(never)]
#[allow(clippy::type_complexity)]
pub(super) fn try_commit_spatial_rigid_scroll(
    rt: &mut RuntimeCore,
    len: usize,
    s: f32,
    vp: [f32; 4],
    next_offsets: &[[f64; 2]; MAX_SPATIAL_NODES],
    (fade_sids, fades, fade_len): (&[u16; MAX_SPATIAL_NODES], &[([f32; 4], [f32; 4]); MAX_SPATIAL_NODES], usize),
) -> bool {
    let mut saved: [Option<(NodeId, Option<pixel_snap::rigid::RigidTrack>)>; MAX_FAST_RIGID_TRACKS] =
        [None; MAX_FAST_RIGID_TRACKS];
    let mut saved_len = 0usize;
    let frame_snap = rt.paint.pixel_snap.or_insert().begin_rigid_frame(
        rt.t, [vp[2], vp[3]], rt.settled, rt.reduced_motion, rt.host.renderer_kind.is_cpu(),
    );
    let draws_outline = rt.text.draws_outline_glides();
    let locks_y = rt.reduced_motion || rt.snaps_scroll_y(s);
    let mut cum_off = [[0.0f64; 2]; MAX_SPATIAL_NODES];
    let mut cum_phase_y = [0.0f64; MAX_SPATIAL_NODES];
    let mut has_anc_scroll = [false; MAX_SPATIAL_NODES];
    let mut next_gliding = [[false; 2]; MAX_SPATIAL_NODES];
    let mut next_rigid_corr = [[0.0f32; 2]; MAX_SPATIAL_NODES];
    let mut ok = true;
    for sid in 1..len {
        let e = rt.paint.spatial.entries[sid];
        let p = usize::from(e.parent).min(sid - 1);
        let own_off = if e.is_sticky() { e.offset_pt } else { [next_offsets[sid][0], next_offsets[sid][1] - e.base_y_pt] };
        cum_off[sid] = [cum_off[p][0] + own_off[0], cum_off[p][1] + own_off[1]];
        cum_phase_y[sid] = cum_phase_y[p] + e.snap_phase_px[1] + if e.is_scroll() { spatial::base_frac_px(e.base_y_pt, s) } else { 0.0 };
        if !e.is_scroll() {
            has_anc_scroll[sid] = has_anc_scroll[p];
            next_gliding[sid] = next_gliding[p];
            next_rigid_corr[sid] = next_rigid_corr[p];
            continue;
        }
        has_anc_scroll[sid] = true;
        if saved_len >= MAX_FAST_RIGID_TRACKS { ok = false; break; }
        saved[saved_len] = Some((e.node_id, rt.paint.pixel_snap.or_init().rigid_track(e.node_id)));
        saved_len += 1;
        let (mut next_rigid, mut next_cold) = spatial_rigid_input(&e, next_offsets[sid], s);
        let mut pcold = InhCold::DEFAULT;
        if has_anc_scroll[p] {
            scroll_pose::apply_spatial_ancestor_rigid(
                &mut pcold,
                &mut next_cold,
                &mut next_rigid,
                (cum_off[p], cum_phase_y[p], next_gliding[p], next_rigid_corr[p]),
            );
        }
        let scroll_y = (e.has_scroll_y_state.then_some(e.base_y_pt - next_offsets[sid][1]), false);
        rt.step_node_rigid_glide(e.node_idx, &pcold, &mut next_cold, next_rigid, scroll_y, s);
        let next_snap_int = [!next_cold.rigid_gliding[0], !next_cold.rigid_gliding[1] || locks_y];
        let next_outline_glide = (!next_snap_int[0] || !next_snap_int[1]) && draws_outline;
        if next_snap_int != e.snap_int || next_outline_glide != e.outline_glide { ok = false; break; }
        next_gliding[sid] = [!next_snap_int[0], !next_snap_int[1]];
        next_rigid_corr[sid] = [
            if !next_snap_int[0] { next_cold.rigid_corr[0] } else { 0.0 },
            if !next_snap_int[1] { next_cold.rigid_corr[1] } else { 0.0 },
        ];
    }
    if ok {
        for sid in 1..len {
            let e = &mut rt.paint.spatial.entries[sid];
            if !e.is_sticky() { e.offset_pt = next_offsets[sid]; }
            e.rigid_corr_px = next_rigid_corr[sid];
        }
        for k in 0..fade_len {
            rt.paint.spatial.entries[usize::from(fade_sids[k])].fade = fades[k];
        }
        ok = rt.paint.spatial.flatten_within_populated(s, vp);
    }
    if !ok {
        let ps = rt.paint.pixel_snap.or_insert();
        for k in (0..saved_len).rev() {
            if let Some((id, prev_tr)) = saved[k] { ps.restore_rigid_track(id, prev_tr); }
        }
        ps.restore_rigid_frame(frame_snap);
    }
    ok
}
