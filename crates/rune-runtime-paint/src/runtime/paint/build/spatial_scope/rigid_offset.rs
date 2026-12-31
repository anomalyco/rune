//! Combined `prop::OFFSET` and pure-offset `prop::PRESENCE` helpers for `RigidTranslate` scopes.

#![forbid(unsafe_code)]

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_motion::{NodeId, Scene, Vec2, prop};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::state::pixel_snap as snap;

/// Combined own-offset (`prop::OFFSET`) and pure-offset presence (`Transition::offset` /
/// `Transition::move_edge` at full opacity and unit scale) pose in points.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy, Debug)]
pub(super) struct OffsetScopePose {
    pub cur: Vec2,
    pub target: Vec2,
    pub origin: Vec2,
    pub anim: bool,
    pub has_presence: bool,
}

/// Resolves the combined `prop::OFFSET` + pure-offset `prop::PRESENCE` pose for `id`, returning
/// `None` when neither is animating nor non-zero.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
pub(super) fn resolve_offset_pose(scene: &Scene, id: NodeId) -> Option<OffsetScopePose> {
    let store = scene.store();
    let own = store.get(id, prop::OFFSET);
    let own_anim = store.is_animating(id, prop::OFFSET);
    let own_cur = own.unwrap_or(Vec2::ZERO);
    let pres = scene.active_pure_presence_offset(id);
    let has_own = own_anim || own_cur.x != 0.0 || own_cur.y != 0.0;
    if !has_own && pres.is_none() {
        return None;
    }
    let own_tgt = store.target(id, prop::OFFSET).unwrap_or(own_cur);
    let own_orig = store.origin(id, prop::OFFSET).unwrap_or(own_cur);
    let (p_cur, p_tgt, p_orig, p_anim) = pres.unwrap_or((Vec2::ZERO, Vec2::ZERO, Vec2::ZERO, false));
    Some(OffsetScopePose {
        cur: Vec2::new(own_cur.x + p_cur.x, own_cur.y + p_cur.y),
        target: Vec2::new(own_tgt.x + p_tgt.x, own_tgt.y + p_tgt.y),
        origin: Vec2::new(own_orig.x + p_orig.x, own_orig.y + p_orig.y),
        anim: own_anim || p_anim,
        has_presence: pres.is_some(),
    })
}

/// Returns `id`'s current combined `prop::OFFSET` + presence translation offset in points.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
pub(super) fn current_total_offset(scene: &Scene, id: NodeId) -> Vec2 {
    let own = scene.store().get(id, prop::OFFSET).unwrap_or(Vec2::ZERO);
    let pres = scene.current_presence_offset(id);
    Vec2::new(own.x + pres.x, own.y + pres.y)
}

/// Returns `true` when a gliding offset scope's resting endpoint lands off the device-pixel grid.
///
/// Presence-offset entrances (such as sheets and drawers) launch from an offscreen edge whose
/// extent may be fractional, so only their resting `target` is checked.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
pub(super) fn has_frac_endpoint(pose: Option<OffsetScopePose>, promoted: bool, s: f32) -> bool {
    let Some(p) = pose else { return false };
    snap::offset_delta_px(p.target.x, s) != 0.0
        || snap::offset_delta_px(p.target.y, s) != 0.0
        || (!promoted
            && !p.has_presence
            && (snap::offset_delta_px(p.origin.x, s) != 0.0
                || snap::offset_delta_px(p.origin.y, s) != 0.0))
}

/// Returns `true` when any descendant of `root` is a scroll container, so a gliding
/// `RigidTranslate` scope stays whole-pixel snapped and nests its child `Scroll` scope cleanly.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
pub(super) fn descendants_have_scroll(
    tree: &crate::runtime::types::TreeState,
    root: usize,
    sub_len: usize,
    dense: bool,
) -> bool {
    let want = sub_len.saturating_sub(1);
    if want == 0 {
        return false;
    }
    if dense {
        let start = root.saturating_add(1);
        return (start..start.saturating_add(want)).any(|c| {
            tree.get_node(c)
                .is_some_and(|cn| cn.scroll.is_some() || cn.scroll_axes.x())
        });
    }
    let mut walk = crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, root);
    while let Some(c) = walk.next(tree) {
        let cn = tree.node(c);
        if cn.scroll.is_some() || cn.scroll_axes.x() {
            return true;
        }
    }
    false
}
