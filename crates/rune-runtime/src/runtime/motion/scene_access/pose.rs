//! Bit-exact resting pose synthesis and top-down pose helpers for implicit-static nodes.

#![forbid(unsafe_code)]

use rune_motion::{
    AncestorPose, Animatable, Color, Corners, MAX_LANES, Mask, NodeId, Phase as PresencePhase,
    Presented, Prop, Rect as MRect, RigidChildPose, SCENE_NONE, Scene, Transform, Vec2, flags, prop,
};

use crate::runtime::types::{Node, NodeGeom, TreeState};

use super::{SceneReadCtx, implicit_local_rect, is_implicit_slot};

#[derive(Clone, Copy)]
pub(super) struct ImplicitPose {
    pub(super) frame: MRect,
    pub(super) parent_id: Option<NodeId>,
    pub(super) origin_x64: f64,
    pub(super) origin_y64: f64,
    pub(super) rest_x64: f64,
    pub(super) rest_y64: f64,
    pub(super) moving: bool,
    pub(super) anc_moving: bool,
    pub(super) anc_intent: u32,
}

#[inline(always)]
pub(super) fn ancestor_pose_at(tree: &TreeState, scene: &Scene, slot: usize) -> Option<AncestorPose> {
    let ext = slot as u32;
    if scene.slot_raw(ext) != SCENE_NONE {
        debug_assert!(scene.ancestor_pose_by_slot(ext).is_none_or(|ap| ap.parent_id == tree.node(slot).id));
        scene.ancestor_pose_by_slot(ext)
    } else {
        scene.ancestor_pose(tree.node(slot).id)
    }
}

#[inline(always)]
pub(super) fn is_scene_presented_at(tree: &TreeState, scene: &Scene, slot: usize) -> bool {
    let ext = slot as u32;
    if scene.slot_raw(ext) != SCENE_NONE { scene.is_presented_by_slot(ext) } else { scene.is_presented(tree.node(slot).id) }
}

#[inline(always)]
pub(super) fn implicit_is_presented(tree: &TreeState, scene: &Scene, slot: usize) -> bool {
    if tree.is_implicit_unpresented(slot, scene.present_gen()) { return false; }
    if scene.is_empty() { return true; }
    let mut parent = tree.node(slot).parent();
    while let Some(p) = parent {
        if !tree.is_alive(p) { return false; }
        if tree.is_implicit_static(p) { parent = tree.node(p).parent(); } else { return is_scene_presented_at(tree, scene, p); }
    }
    true
}

#[inline]
pub(super) fn resolve_implicit_pose(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize) -> Option<ImplicitPose> {
    if tree.is_implicit_unpresented(slot, scene.present_gen()) { return None; }
    let f = implicit_local_rect(geom, tree, slot);
    match tree.node(slot).parent() {
        None => {
            let (ox, oy) = (0.0 + f64::from(f.x), 0.0 + f64::from(f.y));
            Some(ImplicitPose { frame: f, parent_id: None, origin_x64: ox, origin_y64: oy, rest_x64: ox, rest_y64: oy, moving: false, anc_moving: false, anc_intent: 0 })
        }
        Some(p) if !tree.is_alive(p) => None,
        Some(p) if !tree.is_implicit_static(p) => {
            let ap = ancestor_pose_at(tree, scene, p)?;
            let (fx, fy) = (f64::from(f.x), f64::from(f.y));
            let (ox, oy) = (ap.origin[0] + fx, ap.origin[1] + fy);
            let (rx, ry, moving) = if ap.anc_moving {
                let (rx, ry) = (ap.rest[0] + fx, ap.rest[1] + fy);
                (rx, ry, (rx as f32) != (ox as f32) || (ry as f32) != (oy as f32))
            } else { (ox, oy, false) };
            Some(ImplicitPose { frame: f, parent_id: Some(ap.parent_id), origin_x64: ox, origin_y64: oy, rest_x64: rx, rest_y64: ry, moving, anc_moving: ap.anc_moving, anc_intent: ap.anc_intent })
        }
        Some(p) => resolve_implicit_pose_chain(tree, geom, scene, slot, f, p),
    }
}

#[inline(never)]
fn resolve_implicit_pose_chain(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize, frame: MRect, first_parent: usize) -> Option<ImplicitPose> {
    let mut stack = [0usize; 32];
    stack[0] = slot;
    let mut len = 1usize;
    let mut overflow: Vec<usize> = Vec::new();
    let parent_id = Some(tree.node(first_parent).id);
    let mut cur = first_parent;
    let mat_anc = loop {
        if len < stack.len() { stack[len] = cur; len += 1; } else { overflow.push(cur); }
        match tree.node(cur).parent() {
            None => break None,
            Some(p) if !tree.is_alive(p) => return None,
            Some(p) if tree.is_implicit_static(p) => cur = p,
            Some(p) => break Some(p),
        }
    };
    let (mut ox, mut oy, mut rx, mut ry, anc_moving, anc_intent) = match mat_anc {
        None => (0.0, 0.0, 0.0, 0.0, false, 0),
        Some(a) => {
            let ap = ancestor_pose_at(tree, scene, a)?;
            (ap.origin[0], ap.origin[1], ap.rest[0], ap.rest[1], ap.anc_moving, ap.anc_intent)
        }
    };
    let mut step = |fx: f64, fy: f64| {
        ox += fx; oy += fy;
        if anc_moving { rx += fx; ry += fy; }
    };
    for &s in overflow.iter().rev() { let sf = implicit_local_rect(geom, tree, s); step(f64::from(sf.x), f64::from(sf.y)); }
    for &s in stack[1..len].iter().rev() { let sf = implicit_local_rect(geom, tree, s); step(f64::from(sf.x), f64::from(sf.y)); }
    step(f64::from(frame.x), f64::from(frame.y));
    if !anc_moving { rx = ox; ry = oy; }
    let moving = anc_moving && ((rx as f32) != (ox as f32) || (ry as f32) != (oy as f32));
    Some(ImplicitPose { frame, parent_id, origin_x64: ox, origin_y64: oy, rest_x64: rx, rest_y64: ry, moving, anc_moving, anc_intent })
}

#[inline(always)]
pub(super) fn implicit_flags(anc_intent: u32) -> u32 {
    if anc_intent != 0 { flags::ANCESTOR_ANIMATED | (anc_intent << 16) } else { flags::ANIMATED }
}

#[inline(always)]
pub(super) fn build_presented_implicit(scene: &Scene, n: &Node, parent: Option<NodeId>, frame: MRect, ox64: f64, oy64: f64, anc_intent: u32) -> Presented {
    let shown = MRect::new(ox64 as f32, oy64 as f32, frame.w, frame.h);
    Presented {
        node: n.id, parent,
        rect: scene.presented_snap().snap_rect(shown),
        opacity: n.vis.opacity.clamp(0.0, 1.0),
        transform: Transform { translate: Vec2::ZERO, scale: Vec2::new(1.0, 1.0), rotate: 0.0 },
        anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
        blur: 0.0, radius: Corners(n.vis.radii()), fill: Color::TRANSPARENT, mask: Mask::default(),
        phase: PresencePhase::Present, in_flow: true, flags: implicit_flags(anc_intent), draw: 1.0,
    }
}

#[inline]
pub(super) fn implicit_presented(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize) -> Option<Presented> {
    let pose = resolve_implicit_pose(tree, geom, scene, slot)?;
    Some(build_presented_implicit(scene, tree.node(slot), pose.parent_id, pose.frame, pose.origin_x64, pose.origin_y64, pose.anc_intent))
}

#[inline]
pub(super) fn implicit_base<T: Animatable>(n: &Node, frame: impl FnOnce() -> MRect, prop: Prop<T>) -> Option<T> {
    let mut l = [0.0f32; MAX_LANES];
    match prop.id {
        x if x == prop::OPACITY.id => l[0] = n.vis.opacity,
        x if x == prop::SCALE.id || x == prop::PRESENCE.id || x == prop::PRESENCE_OPACITY.id => l[0] = 1.0,
        x if x == prop::FRAME.id => l[..4].copy_from_slice(&frame().edges()),
        x if x == prop::RADIUS.id => l[..4].copy_from_slice(&n.vis.radii()),
        x if x == prop::FILL.id => Color::TRANSPARENT.write_lanes(&mut l[..4]),
        x if x == prop::OFFSET.id || x == prop::ROTATION.id || x == prop::BLUR.id || x == prop::MASK.id => {}
        _ => return None,
    }
    Some(T::read_lanes(&l[..T::LANES]))
}

#[inline(always)]
pub(super) fn implicit_rest(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize) -> Option<MRect> {
    if scene.is_all_resting() { return None; }
    let pose = resolve_implicit_pose(tree, geom, scene, slot)?;
    if !pose.moving { return None; }
    let shown = MRect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, pose.frame.w, pose.frame.h);
    let rest_r = MRect::new(pose.rest_x64 as f32, pose.rest_y64 as f32, pose.frame.w, pose.frame.h);
    let snap = scene.presented_snap();
    let target = snap.snap_rect(rest_r);
    (target != snap.snap_rect(shown)).then_some(target)
}

#[inline(always)]
pub(super) fn implicit_exact_rest(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize) -> Option<(MRect, f64)> {
    if scene.is_all_resting() { return None; }
    let pose = resolve_implicit_pose(tree, geom, scene, slot)?;
    pose.moving.then(|| (MRect::new(pose.rest_x64 as f32, pose.rest_y64 as f32, pose.frame.w, pose.frame.h), pose.rest_y64))
}

/// Compact pose returned by [`shift_pose_with_parent_origin`] for rigid layout-shift planning
/// without constructing or copying a full `Presented` on implicit-static nodes.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ShiftPose {
    #[doc(hidden)] pub rect: MRect,
    #[doc(hidden)] pub opacity: f32,
    #[doc(hidden)] pub flags: u32,
}

#[cold]
#[inline(never)]
fn resolve_implicit_pose_cold(tree: &TreeState, geom: NodeGeom<'_>, scene: &Scene, slot: usize) -> Option<ImplicitPose> {
    resolve_implicit_pose(tree, geom, scene, slot)
}

#[inline(always)]
fn implicit_parent_origin(
    ctx: SceneReadCtx<'_>, slot: usize, n: &Node, f: MRect,
    parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32,
) -> Option<(Option<NodeId>, f64, f64, u32)> {
    match n.parent() {
        None => Some((None, 0.0 + f64::from(f.x), 0.0 + f64::from(f.y), 0)),
        Some(p) if parent_id == Some(ctx.tree.node(p).id) && ctx.tree.is_alive(p) => {
            Some((parent_id, parent_origin_f64[0] + f64::from(f.x), parent_origin_f64[1] + f64::from(f.y), parent_anc_intent))
        }
        Some(p) if !ctx.tree.is_alive(p) => None,
        Some(_) => {
            let pose = resolve_implicit_pose_cold(ctx.tree, ctx.geom, ctx.scene, slot)?;
            Some((pose.parent_id, pose.origin_x64, pose.origin_y64, pose.anc_intent))
        }
    }
}

#[inline(never)]
fn presented_materialized_with_parent_origin(scene: &Scene, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32) -> Option<(Presented, [f64; 2], u32)> {
    let ext = slot as u32;
    if scene.slot_raw(ext) != SCENE_NONE { scene.presented_with_parent_origin_by_slot(ext, parent_id, parent_origin_f64, parent_anc_intent) }
    else { scene.presented_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent) }
}

#[inline(never)]
fn offscreen_materialized_with_parent_origin(scene: &Scene, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32) -> Option<([f32; 4], [f64; 2], u32)> {
    let ext = slot as u32;
    if scene.slot_raw(ext) != SCENE_NONE { scene.offscreen_rect_with_parent_origin_by_slot(ext, parent_id, parent_origin_f64, parent_anc_intent) }
    else { scene.offscreen_rect_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent) }
}

/// Cached exact `f64` origin and rest origin returned alongside `Presented` for an
/// implicit-static node so paint can resolve rest rects and `exact_scroll_pose` in `O(1)`
/// without re-walking `resolve_implicit_pose_chain`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct ImplicitPresentedPose {
    #[doc(hidden)] pub origin: [f64; 2],
    #[doc(hidden)] pub rest: [f64; 2],
    #[doc(hidden)] pub size: [f32; 2],
    #[doc(hidden)] pub anc_moving: bool,
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn resolve_implicit_with_parent_rest(
    ctx: SceneReadCtx<'_>, slot: usize, n: &Node, f: MRect,
    parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32,
    parent_rest: Option<([f64; 2], bool)>,
) -> Option<(Option<NodeId>, ImplicitPresentedPose, u32, Option<([f64; 2], bool)>)> {
    let (fx, fy) = (f64::from(f.x), f64::from(f.y));
    match n.parent() {
        None => {
            let origin = [0.0 + fx, 0.0 + fy];
            Some((None, ImplicitPresentedPose { origin, rest: origin, size: [f.w, f.h], anc_moving: false }, 0, None))
        }
        Some(p) if !ctx.tree.is_alive(p) => None,
        Some(p) => {
            if let Some((pr_rest, pr_moving)) = parent_rest && parent_id == Some(ctx.tree.node(p).id) {
                let origin = [parent_origin_f64[0] + fx, parent_origin_f64[1] + fy];
                let rest = if pr_moving { [pr_rest[0] + fx, pr_rest[1] + fy] } else { origin };
                return Some((parent_id, ImplicitPresentedPose { origin, rest, size: [f.w, f.h], anc_moving: pr_moving }, parent_anc_intent, None));
            }
            if !ctx.tree.is_implicit_static(p) {
                let ap = ancestor_pose_at(ctx.tree, ctx.scene, p)?;
                let origin = [ap.origin[0] + fx, ap.origin[1] + fy];
                let rest = if ap.anc_moving { [ap.rest[0] + fx, ap.rest[1] + fy] } else { origin };
                let backfill = (parent_id == Some(ap.parent_id)).then_some((ap.rest, ap.anc_moving));
                return Some((Some(ap.parent_id), ImplicitPresentedPose { origin, rest, size: [f.w, f.h], anc_moving: ap.anc_moving }, ap.anc_intent, backfill));
            }
            let pose = resolve_implicit_pose_cold(ctx.tree, ctx.geom, ctx.scene, slot)?;
            Some((
                pose.parent_id,
                ImplicitPresentedPose {
                    origin: [pose.origin_x64, pose.origin_y64],
                    rest: [pose.rest_x64, pose.rest_y64],
                    size: [f.w, f.h],
                    anc_moving: pose.anc_moving,
                },
                pose.anc_intent,
                None,
            ))
        }
    }
}

#[inline(always)]
#[doc(hidden)]
pub fn presented_with_parent_origin(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32) -> Option<(Presented, [f64; 2], u32)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (parent, ox64, oy64, anc_intent) = implicit_parent_origin(ctx, slot, n, f, parent_id, parent_origin_f64, parent_anc_intent)?;
        return Some((build_presented_implicit(ctx.scene, n, parent, f, ox64, oy64, anc_intent), [ox64, oy64], anc_intent));
    }
    presented_materialized_with_parent_origin(ctx.scene, slot, id, parent_id, parent_origin_f64, parent_anc_intent)
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub fn presented_with_parent_origin_rest(
    ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2], parent_anc_intent: u32, parent_rest: Option<([f64; 2], bool)>,
) -> Option<(Presented, [f64; 2], u32, Option<ImplicitPresentedPose>, Option<([f64; 2], bool)>)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (parent, ip, anc_intent, backfill) = resolve_implicit_with_parent_rest(
            ctx, slot, n, f, parent_id, parent_origin_f64, parent_anc_intent, parent_rest,
        )?;
        return Some((build_presented_implicit(ctx.scene, n, parent, f, ip.origin[0], ip.origin[1], anc_intent), ip.origin, anc_intent, Some(ip), backfill));
    }
    let (p, origin, anc_intent) = presented_materialized_with_parent_origin(ctx.scene, slot, id, parent_id, parent_origin_f64, parent_anc_intent)?;
    Some((p, origin, anc_intent, None, None))
}

#[inline(always)]
#[doc(hidden)]
pub fn shift_pose_with_parent_origin(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32, check_scale_y: bool) -> Option<(ShiftPose, [f64; 2], u32)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (_, ox64, oy64, anc_intent) = implicit_parent_origin(ctx, slot, n, f, parent_id, parent_origin_f64, parent_anc_intent)?;
        let shown = MRect::new(ox64 as f32, oy64 as f32, f.w, f.h);
        return Some((ShiftPose { rect: ctx.scene.presented_snap().snap_rect(shown), opacity: n.vis.opacity.clamp(0.0, 1.0), flags: implicit_flags(anc_intent) }, [ox64, oy64], anc_intent));
    }
    let (p, origin, anc_intent) = presented_materialized_with_parent_origin(ctx.scene, slot, id, parent_id, parent_origin_f64, parent_anc_intent)?;
    if p.phase != PresencePhase::Present || p.blur != 0.0 || p.transform.rotate != 0.0 || p.transform.scale.x != 1.0 || (check_scale_y && p.transform.scale.y != 1.0) || !p.mask.is_none() {
        return None;
    }
    Some((ShiftPose { rect: p.rect, opacity: p.opacity, flags: p.flags }, origin, anc_intent))
}

#[inline(always)]
#[doc(hidden)]
pub fn offscreen_rect_with_parent_origin(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32) -> Option<([f32; 4], [f64; 2], u32)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        let n = ctx.tree.node(slot);
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) || n.vis.opacity.clamp(0.0, 1.0) != 1.0 { return None; }
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (_, ox64, oy64, anc_intent) = implicit_parent_origin(ctx, slot, n, f, parent_id, parent_origin_f64, parent_anc_intent)?;
        let shown = MRect::new(ox64 as f32, oy64 as f32, f.w, f.h);
        return Some((ctx.scene.presented_snap().snap_edges_raw(shown.edges()), [ox64, oy64], anc_intent));
    }
    offscreen_materialized_with_parent_origin(ctx.scene, slot, id, parent_id, parent_origin_f64, parent_anc_intent)
}

#[inline(always)]
#[doc(hidden)]
pub fn rigid_child_pose_with_parent_origin(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2], parent_anc_intent: u32, parent_anc_moving: bool) -> Option<(RigidChildPose, [f64; 2], u32, bool)> {
    let (pose, origin, anc_intent, anc_moving, _, _) = rigid_child_pose_with_parent_rest(ctx, slot, id, parent_id, parent_origin_f64, parent_anc_intent, parent_anc_moving, None)?;
    Some((pose, origin, anc_intent, anc_moving))
}

#[inline(always)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub fn rigid_child_pose_with_parent_rest(
    ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>,
    parent_origin_f64: [f64; 2], parent_anc_intent: u32, parent_anc_moving: bool,
    parent_rest: Option<([f64; 2], bool)>,
) -> Option<(RigidChildPose, [f64; 2], u32, bool, Option<[f64; 2]>, Option<([f64; 2], bool)>)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (_, ip, anc_intent, backfill) = resolve_implicit_with_parent_rest(
            ctx, slot, n, f, parent_id, parent_origin_f64, parent_anc_intent, parent_rest,
        )?;
        let shown = MRect::new(ip.origin[0] as f32, ip.origin[1] as f32, f.w, f.h);
        let snap = ctx.scene.presented_snap();
        let rect = snap.snap_rect(shown);
        let has_rest = ip.anc_moving
            && ((ip.rest[0] as f32) != shown.x || (ip.rest[1] as f32) != shown.y)
            && snap.snap_rect(MRect::new(ip.rest[0] as f32, ip.rest[1] as f32, f.w, f.h)) != rect;
        return Some((
            RigidChildPose {
                rect,
                anchor: Vec2::new(shown.x + 0.5 * shown.w, shown.y + 0.5 * shown.h),
                opacity: n.vis.opacity.clamp(0.0, 1.0),
                radius: Corners(n.vis.radii()),
                fill: Color::TRANSPARENT,
                flags: implicit_flags(anc_intent),
                has_rest,
                is_resting: true,
            },
            ip.origin,
            anc_intent,
            ip.anc_moving,
            Some(ip.rest),
            backfill,
        ));
    }
    let ext = slot as u32;
    let (pose, origin, anc_intent, anc_moving) = if ctx.scene.slot_raw(ext) != SCENE_NONE {
        ctx.scene.rigid_child_pose_with_parent_origin_by_slot(ext, parent_id, parent_origin_f64, parent_anc_intent, parent_anc_moving)?
    } else {
        ctx.scene.rigid_child_pose_with_parent_origin(id, parent_id, parent_origin_f64, parent_anc_intent, parent_anc_moving)?
    };
    Some((pose, origin, anc_intent, anc_moving, (!anc_moving).then_some(origin), None))
}

#[inline(always)]
#[doc(hidden)]
pub fn presented_stationary_top_down(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_origin_f64: [f64; 2]) -> Option<(Presented, [f64; 2], [f32; 2])> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (fx, fy) = (f64::from(f.x), f64::from(f.y));
        let (ox64, oy64) = match n.parent() {
            None if parent_id.is_none() => (0.0 + fx, 0.0 + fy),
            Some(p) if ctx.tree.is_alive(p) && parent_id == Some(ctx.tree.node(p).id) => {
                if ctx.tree.is_implicit_static(p) { (parent_origin_f64[0] + fx, parent_origin_f64[1] + fy) }
                else { let ap = ancestor_pose_at(ctx.tree, ctx.scene, p)?; if !ap.settled_stationary { return None; } (ap.origin[0] + fx, ap.origin[1] + fy) }
            }
            _ => return None,
        };
        if !ox64.is_finite() || !oy64.is_finite() || !f.w.is_finite() || !f.h.is_finite() { return None; }
        return Some((build_presented_implicit(ctx.scene, n, parent_id, f, ox64, oy64, 0), [ox64, oy64], [f.w, f.h]));
    }
    let ext = slot as u32;
    if ctx.scene.slot_raw(ext) != SCENE_NONE { ctx.scene.presented_stationary_top_down_by_slot(ext, parent_id, parent_origin_f64) }
    else { ctx.scene.presented_stationary_top_down(id, parent_id, parent_origin_f64) }
}

#[inline(always)]
#[doc(hidden)]
pub fn resting_child_world_pose(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_id: Option<NodeId>, parent_world_origin: (f64, f64)) -> Option<(MRect, f64, f32)> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        match (n.parent(), parent_id) {
            (None, _) => { let (ox, oy) = (0.0 + f64::from(f.x), 0.0 + f64::from(f.y)); return Some((MRect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5)); }
            (Some(p), Some(pid)) if ctx.tree.is_alive(p) && ctx.tree.node(p).id == pid => {
                let p_pres = if ctx.tree.is_implicit_static(p) { !ctx.tree.is_implicit_unpresented(p, ctx.scene.present_gen()) } else { is_scene_presented_at(ctx.tree, ctx.scene, p) };
                if !p_pres { return None; }
                let (ox, oy) = (parent_world_origin.0 + f64::from(f.x), parent_world_origin.1 + f64::from(f.y));
                return Some((MRect::new(ox as f32, oy as f32, f.w, f.h), oy, 0.5));
            }
            _ => {}
        }
        let pose = resolve_implicit_pose(ctx.tree, ctx.geom, ctx.scene, slot)?;
        return Some((MRect::new(pose.origin_x64 as f32, pose.origin_y64 as f32, pose.frame.w, pose.frame.h), pose.origin_y64, 0.5));
    }
    ctx.scene.resting_child_world_pose(id, parent_id, parent_world_origin)
}

#[inline(always)]
#[doc(hidden)]
pub fn presented_resting_with_parent_origin(ctx: SceneReadCtx<'_>, slot: usize, id: NodeId, parent_origin_f64: [f64; 2]) -> Option<(Presented, [f64; 2])> {
    if is_implicit_slot(ctx.tree, slot, id) {
        if ctx.tree.is_implicit_unpresented(slot, ctx.scene.present_gen()) { return None; }
        let n = ctx.tree.node(slot);
        let f = implicit_local_rect(ctx.geom, ctx.tree, slot);
        let (parent, ox64, oy64) = match n.parent() {
            None => (None, 0.0 + f64::from(f.x), 0.0 + f64::from(f.y)),
            Some(p) if ctx.tree.is_alive(p) => {
                let pid = ctx.tree.node(p).id;
                let p_resting = ctx.tree.is_implicit_static(p) || if ctx.scene.slot_raw(p as u32) != SCENE_NONE { ctx.scene.is_resting_by_slot(p as u32) } else { ctx.scene.is_resting(pid) };
                if !p_resting { return None; }
                (Some(pid), parent_origin_f64[0] + f64::from(f.x), parent_origin_f64[1] + f64::from(f.y))
            }
            Some(_) => return None,
        };
        return Some((build_presented_implicit(ctx.scene, n, parent, f, ox64, oy64, 0), [ox64, oy64]));
    }
    ctx.scene.presented_resting_with_parent_origin(id, parent_origin_f64)
}