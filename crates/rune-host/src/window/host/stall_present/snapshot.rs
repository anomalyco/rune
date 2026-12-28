//! Immutable, tree-free snapshot of a committed frame's spatial hierarchy and active motion paths.
//!
//! Holds no `NodeId`, `node_idx`, or reference to `RuntimeCore` / `Scene` / app state. Rows
//! flatten in pre-order into `rune_paint::SpatialNode` values on the helper thread while matching
//! `SpatialTree::flatten_one` and `pixel_snap::round` (`(v + 0.5).floor()`).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        test,
        all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))
    )),
    allow(dead_code)
)]

use rune_core::runtime_pods::frame_clock::MAX_GAP;
use rune_motion::prop;
use rune_paint::{MAX_SPATIAL_NODES, NO_CLIP, SPATIAL_FLAG_EXEMPT_FADE, SpatialNode};
use rune_present::spatial_motion::SpatialMotionPath;

use crate::runtime::RuntimeCore;
use crate::runtime::paint::spatial::{SpatialKind, has_nonzero_fade};
use crate::time::Instant;

/// One committed spatial-tree row without node IDs or tree indices.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CommittedSpatialRow {
    pub parent: u16,
    pub is_rigid: bool,
    pub is_leaf: bool,
    pub snap_int: [bool; 2],
    pub local_clip_px: [f32; 4],
    pub own_bounds_px: [f32; 4],
    pub populated_local_rect: [f32; 4],
    pub flags: u32,
    pub base_opacity: f32,
    pub base_delta_px: [f32; 2],
    pub base_node: SpatialNode,
    pub motion: Option<SpatialMotionPath>,
}

impl CommittedSpatialRow {
    pub(crate) const IDENTITY: Self = Self {
        parent: 0,
        is_rigid: false,
        is_leaf: false,
        snap_int: [true; 2],
        local_clip_px: NO_CLIP,
        own_bounds_px: [0.0; 4],
        populated_local_rect: [0.0; 4],
        flags: 0,
        base_opacity: 1.0,
        base_delta_px: [0.0; 2],
        base_node: SpatialNode::IDENTITY,
        motion: None,
    };
}

/// Result of flattening a [`CommittedSpatialSnapshot`] at a future timestamp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FlattenOutcome {
    /// True when every active motion path has reached its target and settled.
    pub all_settled: bool,
    /// True when `at` reached or exceeded the `MAX_GAP` horizon from `anchor`.
    pub at_horizon: bool,
    /// True when at least one flattened `SpatialNode` differs in bytes from the prior `out` (or
    /// from the committed `base_node` on the first sample).
    pub changed: bool,
    /// Store-clock timestamp sampled for this frame.
    #[cfg_attr(not(test), allow(dead_code))]
    pub store_now: f64,
}

/// Immutable, `Send + Sync` snapshot of a committed frame's spatial rows and active tracks.
#[derive(Clone, Debug)]
pub(crate) struct CommittedSpatialSnapshot {
    #[allow(dead_code)]
    pub revision: u64,
    pub scale: f32,
    pub viewport_px: [f32; 4],
    pub store_now: f64,
    pub time_scale: f64,
    pub anchor: Instant,
    pub rows: Vec<CommittedSpatialRow>,
}

#[inline]
fn snap_round(v: f32) -> f32 {
    (v + 0.5).floor()
}

#[inline]
fn intersect_rect(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

#[inline]
fn translate_clip(clip: [f32; 4], off: [f32; 2]) -> [f32; 4] {
    const OPEN_EDGE: f32 = 1e6 - 1.0;
    if clip == NO_CLIP {
        return NO_CLIP;
    }
    [
        if clip[0] <= -OPEN_EDGE { clip[0] } else { clip[0] + off[0] },
        if clip[1] <= -OPEN_EDGE { clip[1] } else { clip[1] + off[1] },
        if clip[2] >= OPEN_EDGE { clip[2] } else { clip[2] + off[0] },
        if clip[3] >= OPEN_EDGE { clip[3] } else { clip[3] + off[1] },
    ]
}

#[inline]
fn rect_non_empty(r: [f32; 4]) -> bool {
    r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
        && r[2] > r[0]
        && r[3] > r[1]
}

impl CommittedSpatialSnapshot {
    /// Flattens the spatial hierarchy at wall/target instant `at` into `out`.
    ///
    /// Clamps elapsed time to [`MAX_GAP`] so the off-thread pose never runs ahead of the
    /// `FrameClock::advance_core` catch-up step when the app thread returns (preventing any
    /// backward jump). Returns `None` if a delayed segment comes due, a non-identity scale is
    /// sampled (not representable in the 48-byte GPU `SpatialNode` ABI), or moving a scope would
    /// expose content outside its committed `populated_local_rect`.
    pub(crate) fn flatten_at(
        &self,
        at: Instant,
        out: &mut Vec<SpatialNode>,
    ) -> Option<FlattenOutcome> {
        let len = self.rows.len().min(MAX_SPATIAL_NODES);
        if len <= 1 || !(self.scale.is_finite() && self.scale > 0.0) {
            return None;
        }
        let raw_dt = at.saturating_duration_since(self.anchor).as_secs_f64();
        let at_horizon = raw_dt >= MAX_GAP;
        let dt = raw_dt.clamp(0.0, MAX_GAP);
        let store_now = self.store_now + dt * self.time_scale;
        if !store_now.is_finite() {
            return None;
        }

        let had_prev = out.len() == len;
        let mut next = [SpatialNode::IDENTITY; MAX_SPATIAL_NODES];
        let mut moved = [false; MAX_SPATIAL_NODES];
        let mut vis_win = [NO_CLIP; MAX_SPATIAL_NODES];
        let mut fade_parent = [0u16; MAX_SPATIAL_NODES];
        vis_win[0] = self.viewport_px;

        let mut all_settled = true;
        let mut changed = false;

        for sid in 1..len {
            let row = &self.rows[sid];
            let p_idx = usize::from(row.parent).min(sid - 1);
            let is_moved = row.motion.is_some() || moved[p_idx];
            moved[sid] = is_moved;

            let node = if !is_moved {
                let n = row.base_node;
                fade_parent[sid] = ((n.meta >> 8) & 0xFF) as u16;
                vis_win[sid] = intersect_rect(vis_win[p_idx], n.clip);
                n
            } else {
                let p_node = next[p_idx];
                let (delta_px, local_opacity) = if let Some(path) = &row.motion {
                    let (pose, settled) = path.sample_at(store_now)?;
                    if pose.has_non_identity_scale() {
                        return None;
                    }
                    all_settled &= settled;
                    let d = if path.position.is_some() {
                        let rx = pose.position[0] * self.scale;
                        let ry = pose.position[1] * self.scale;
                        [
                            if row.snap_int[0] { snap_round(rx) } else { rx },
                            if row.snap_int[1] { snap_round(ry) } else { ry },
                        ]
                    } else {
                        row.base_delta_px
                    };
                    (d, pose.opacity)
                } else {
                    (row.base_delta_px, row.base_opacity)
                };
                if !(delta_px[0].is_finite() && delta_px[1].is_finite()) {
                    return None;
                }
                let offset = [
                    p_node.offset[0] + delta_px[0] + 0.0,
                    p_node.offset[1] + delta_px[1] + 0.0,
                ];
                let p_has_fade = p_node.fade != [0; 4];
                let (clip, fade, fp) = if row.is_leaf {
                    (p_node.clip, p_node.fade, fade_parent[p_idx])
                } else if row.is_rigid {
                    let win_clip =
                        intersect_rect(p_node.clip, translate_clip(row.local_clip_px, p_node.offset));
                    if p_idx != 0 && p_has_fade && row.local_clip_px != NO_CLIP {
                        (win_clip, [0; 4], p_idx as u16)
                    } else {
                        (win_clip, p_node.fade, fade_parent[p_idx])
                    }
                } else {
                    return None;
                };
                let vw = intersect_rect(vis_win[p_idx], clip);
                if !row.is_leaf && rect_non_empty(vw) && rect_non_empty(row.populated_local_rect) {
                    let vis_local = [
                        vw[0] - offset[0],
                        vw[1] - offset[1],
                        vw[2] - offset[0],
                        vw[3] - offset[1],
                    ];
                    let needed = if rect_non_empty(row.own_bounds_px) {
                        intersect_rect(vis_local, row.own_bounds_px)
                    } else {
                        vis_local
                    };
                    if rect_non_empty(needed) {
                        let pop = row.populated_local_rect;
                        const TOL: f32 = 1.0;
                        if needed[0] < pop[0] - TOL
                            || needed[1] < pop[1] - TOL
                            || needed[2] > pop[2] + TOL
                            || needed[3] > pop[3] + TOL
                        {
                            return None;
                        }
                    }
                }
                fade_parent[sid] = fp;
                vis_win[sid] = vw;
                let mut n = SpatialNode {
                    offset,
                    opacity: (p_node.opacity * local_opacity).clamp(0.0, 1.0),
                    meta: (row.flags & SPATIAL_FLAG_EXEMPT_FADE) | (u32::from(fp) << 8),
                    clip,
                    fade,
                };
                n.meta = n.effective_meta();
                n
            };

            let prev = if had_prev { &out[sid] } else { &row.base_node };
            if bytemuck::bytes_of(&node) != bytemuck::bytes_of(prev) {
                changed = true;
            }
            next[sid] = node;
        }

        out.clear();
        out.extend_from_slice(&next[..len]);
        Some(FlattenOutcome {
            all_settled,
            at_horizon,
            changed,
            store_now,
        })
    }
}

/// Captures a [`CommittedSpatialSnapshot`] from `rt`'s last painted spatial tree when at least one
/// eligible spatial scope has an active analytic motion track.
#[cfg_attr(
    not(all(target_os = "macos", feature = "metal-backend", not(feature = "test-gpu-noop"))),
    allow(dead_code)
)]
pub(crate) fn capture_spatial_snapshot(
    rt: &RuntimeCore,
    anchor: Instant,
    revision: u64,
) -> Option<CommittedSpatialSnapshot> {
    let sp = &rt.paint.spatial;
    let nodes = sp.nodes();
    let len = nodes.len();
    if len <= 1 || len > MAX_SPATIAL_NODES || sp.entries.len() < len {
        return None;
    }
    let scale = rt.env.scale;
    let time_scale = f64::from(rt.time_scale);
    if !(scale.is_finite() && scale > 0.0 && time_scale.is_finite() && time_scale > 0.0) {
        return None;
    }
    let store = rt.scene.store();
    if store.active_len() == 0 || store.has_pending_sets() {
        return None;
    }
    let store_now = store.now();
    if !store_now.is_finite() {
        return None;
    }

    let mut rows = Vec::with_capacity(len);
    rows.push(CommittedSpatialRow::IDENTITY);
    let mut moved = [false; MAX_SPATIAL_NODES];
    let mut any_moving = false;

    for sid in 1..len {
        let e = &sp.entries[sid];
        let p_idx = usize::from(e.parent).min(sid - 1);
        let is_rigid = e.kind == SpatialKind::RigidTranslate;
        let is_leaf = e.kind == SpatialKind::LiveRect;
        let (base_delta_px, motion) = if is_rigid {
            let rs = sp.rigid.scopes.iter().find(|r| r.sid == sid as u16);
            let delta = rs.map_or([0.0; 2], |r| r.delta_px);
            let motion = if rs.is_some_and(|r| r.offset_owned) {
                let position = store.snapshot_moving_vec2(e.node_id, prop::OFFSET);
                let opacity = store.snapshot_moving_f32(e.node_id, prop::OPACITY);
                let scale_track = store.snapshot_moving_f32(e.node_id, prop::SCALE);
                if scale_track.is_some() {
                    // Fail closed until the GPU `SpatialNode` ABI or layer path carries scale.
                    return None;
                }
                let path = SpatialMotionPath {
                    base_position: [e.offset_pt[0] as f32, e.offset_pt[1] as f32],
                    base_opacity: e.opacity,
                    base_scale: 1.0,
                    position,
                    opacity,
                    scale: scale_track,
                };
                path.is_moving().then_some(path)
            } else {
                None
            };
            (delta, motion)
        } else if is_leaf {
            let delta = sp
                .live_rects
                .iter()
                .find_map(|lr| (lr.sid == sid as u16).then_some(lr.delta_px))
                .unwrap_or([0.0; 2]);
            (delta, None)
        } else {
            ([0.0; 2], None)
        };

        let is_moved = motion.is_some() || moved[p_idx];
        if is_moved {
            // Only rigid-translate and live-rect rows without sticky/round-clip/soft-fade extras
            // flatten without repainting.
            if (!is_rigid && !is_leaf)
                || e.sticky.is_some()
                || e.round_clip.is_some()
                || has_nonzero_fade(e.fade.0)
                || sp.has_chained_fade(sid as u16)
            {
                return None;
            }
        }
        moved[sid] = is_moved;
        any_moving |= motion.is_some();

        rows.push(CommittedSpatialRow {
            parent: e.parent,
            is_rigid,
            is_leaf,
            snap_int: e.snap_int,
            local_clip_px: e.local_clip_px,
            own_bounds_px: e.own_bounds_px,
            populated_local_rect: e.populated_local_rect,
            flags: e.flags,
            base_opacity: e.opacity,
            base_delta_px,
            base_node: nodes[sid],
            motion,
        });
    }

    if !any_moving {
        return None;
    }
    Some(CommittedSpatialSnapshot {
        revision,
        scale,
        viewport_px: sp.frame_vp,
        store_now,
        time_scale,
        anchor,
        rows,
    })
}
