//! The runtime's own animated properties beside `rune_motion::prop`: their ids, trace names and settle time.
use super::*;

#[doc(hidden)] pub const P_FILL: Prop<Color> = Prop::custom(64, PropClass::Color);
#[doc(hidden)] pub const P_BORDER: Prop<Color> = Prop::custom(65, PropClass::Color);
#[doc(hidden)] pub const P_TEXT: Prop<Color> = Prop::custom(66, PropClass::Color);
#[doc(hidden)] pub const P_HOVER_C: Prop<Color> = Prop::custom(67, PropClass::Color);
#[doc(hidden)] pub const P_PRESS_C: Prop<Color> = Prop::custom(68, PropClass::Color);
#[doc(hidden)] pub const P_SHADOWS: [Prop<Color>; 4] = [
    Prop::custom(69, PropClass::Color),
    Prop::custom(70, PropClass::Color),
    Prop::custom(71, PropClass::Color),
    Prop::custom(72, PropClass::Color),
];
#[doc(hidden)] pub const P_HOVER: Prop<f32> = Prop::custom(73, PropClass::Opacity);
#[doc(hidden)] pub const P_PRESS: Prop<f32> = Prop::custom(74, PropClass::Opacity);
#[doc(hidden)] pub const P_GRADIENT: [Prop<Color>; 2] = [Prop::custom(75, PropClass::Color), Prop::custom(76, PropClass::Color)];
#[doc(hidden)] pub const P_OUTLINE: Prop<Color> = Prop::custom(77, PropClass::Color);
#[doc(hidden)] pub const P_BORDER_BOTTOM: Prop<Color> = Prop::custom(78, PropClass::Color);
/// `El::press_scale` / `El::press_scale_xy`'s presented X (or uniform) factor.
#[doc(hidden)] pub const P_PRESS_SCALE: Prop<f32> = Prop::custom(79, PropClass::Scale);
/// `El::press_scale_xy`'s presented Y factor when non-uniform (`sx != sy`).
#[doc(hidden)] pub const P_PRESS_SCALE_Y: Prop<f32> = Prop::custom(114, PropClass::Scale);
/// `El::hover_scale`'s presented factor, multiplied into the element's own scale.
#[doc(hidden)] pub const P_HOVER_SCALE: Prop<f32> = Prop::custom(105, PropClass::Scale);
/// `El::group_scale`'s presented factor, multiplied into the element's own scale.
#[doc(hidden)] pub const P_GROUP_SCALE: Prop<f32> = Prop::custom(106, PropClass::Scale);
/// `El::press_offset`'s presented horizontal and vertical shift in points.
#[doc(hidden)] pub const P_PRESS_OX: Prop<f32> = Prop::custom(96, PropClass::Spatial);
#[doc(hidden)] pub const P_PRESS_OY: Prop<f32> = Prop::custom(97, PropClass::Spatial);
#[doc(hidden)] pub const P_RADIAL: [Prop<Color>; 8] = [
    Prop::custom(80, PropClass::Color),
    Prop::custom(81, PropClass::Color),
    Prop::custom(82, PropClass::Color),
    Prop::custom(83, PropClass::Color),
    Prop::custom(84, PropClass::Color),
    Prop::custom(85, PropClass::Color),
    Prop::custom(86, PropClass::Color),
    Prop::custom(87, PropClass::Color),
];
/// A property's name in traces.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn prop_name(id: u16) -> &'static str {
    const BUILTIN: [&str; 12] = ["opacity", "frame", "offset", "scale", "rotation", "blur", "radius", "fill", "mask", "scroll", "presence", "travel"];
    match id {
        0..12 => BUILTIN[id as usize],
        64 => "fill-color",
        65 => "border-color",
        66 => "text-color",
        67 => "hover-color",
        68 => "press-color",
        69..=72 => "shadow-color",
        73 => "hover",
        74 => "press",
        75 | 76 => "gradient-color",
        77 => "outline-color",
        78 => "border-bottom-color",
        79 => "press-scale",
        80..=87 => "radial-color",
        88 => "icon-turn",
        89 => "scale",
        90..=93 => "shadow",
        94 => "group-rest",
        95 => "trim",
        96 => "press-offset-x",
        97 => "press-offset-y",
        98 => "group-lit",
        99 => "icon-progress",
        100 => "brightness",
        101 => "w-frac",
        102 => "h-frac",
        105 => "hover-scale",
        106 => "group-scale",
        107 => "rotate-y",
        108 => "motion-blur",
        109 => "motion-blur-affine",
        110 => "conic-angle",
        111 => "dash-phase",
        112 => "rotate-x",
        113 => "shape-mix",
        114 => "press-scale-y",
        115..=118 => "effect-data",
        384..=447 => "cutout-circle",
        _ => "custom",
    }
}

/// `El::icon_rotation`'s presented turn, in radians.
#[doc(hidden)] pub const P_ICON_TURN: Prop<f32> = Prop::custom(88, PropClass::Rotation);
/// `El::scale`'s presented factor. `prop::SCALE` belongs to `live_scale`; they multiply.
#[doc(hidden)] pub const P_SCALE: Prop<f32> = Prop::custom(89, PropClass::Scale);
/// `El::group_opacity`'s presented rest level, so a new rest fades in rather than cutting.
#[doc(hidden)] pub const P_GROUP_REST: Prop<f32> = Prop::custom(94, PropClass::Opacity);
/// How lit (0 to 1) the group styles of an element with curves of its own are
/// (`El::group_motion`): its own track, in place of its hover group's `P_HOVER`.
#[doc(hidden)] pub const P_GROUP_LIT: Prop<f32> = Prop::custom(98, PropClass::Opacity);
/// `El::live_trim`'s presented span of a shape's strokes, start and end as 0…1 fractions.
#[doc(hidden)] pub const P_TRIM: Prop<rune_motion::Vec2> = Prop::custom(95, PropClass::Other);
/// `El::live_icon_progress`'s presented normalized clip progress (0…1).
#[doc(hidden)] pub const P_ICON_PROGRESS: Prop<f32> = Prop::custom(99, PropClass::Other);
/// `El::brightness`'s presented sRGB brightness multiplier (default `1.0`).
#[doc(hidden)] pub const P_BRIGHTNESS: Prop<f32> = Prop::custom(100, PropClass::Opacity);
/// `El::live_w_frac`'s presented width fraction (clamped `>= 0.0`, default `1.0`).
#[doc(hidden)] pub const P_W_FRAC: Prop<f32> = Prop::custom(101, PropClass::Scale);
/// `El::live_h_frac`'s presented height fraction (clamped `>= 0.0`, default `1.0`).
#[doc(hidden)] pub const P_H_FRAC: Prop<f32> = Prop::custom(102, PropClass::Scale);
/// `El::live_width`'s smoothed layout width in logical points (used only when smoothed).
#[doc(hidden)] pub const P_LIVE_W: Prop<f32> = Prop::custom(103, PropClass::Shape);
/// `El::live_height`'s smoothed layout height in logical points (used only when smoothed).
#[doc(hidden)] pub const P_LIVE_H: Prop<f32> = Prop::custom(104, PropClass::Shape);
/// `El::rotate_y` / `El::live_rotate_y`'s presented perspective rotation about Y, in radians.
#[doc(hidden)] pub const P_ROTATE_Y: Prop<f32> = Prop::custom(107, PropClass::Rotation);
/// `El::rotate_x` / `El::live_rotate_x`'s presented perspective rotation about X, in radians.
#[doc(hidden)] pub const P_ROTATE_X: Prop<f32> = Prop::custom(112, PropClass::Rotation);
/// `El::live_motion_blur`'s presented directional smear `[dx, dy]` in logical points.
#[doc(hidden)] pub const P_MOTION_BLUR: Prop<rune_motion::Vec2> = Prop::custom(108, PropClass::Other);
/// `El::live_motion_blur_affine`'s presented affine smear `[dx, dy, d_angle, d_scale]`.
#[doc(hidden)] pub const P_MOTION_BLUR_AFFINE: Prop<rune_motion::Corners> = Prop::custom(109, PropClass::Other);
/// `El::live_conic_angle`'s presented conic-gradient start angle, in radians.
#[doc(hidden)] pub const P_CONIC_ANGLE: Prop<f32> = Prop::custom(110, PropClass::Rotation);
/// `El::live_dash_phase`'s presented dashed-border phase, in logical points.
#[doc(hidden)] pub const P_DASH_PHASE: Prop<f32> = Prop::custom(111, PropClass::Spatial);
/// A linked shape's keyed pose, in fractions of the route to its goal.
#[doc(hidden)] pub const P_SHAPE_MIX: Prop<f32> = Prop::custom(113, PropClass::Scale);
/// `El::live_effect_data`'s presented payload lanes (`0..4`). Uses `PropClass::Scale` (like
/// `p_shader_f32`) for tight `1e-5` settling and instant landing under Reduce Motion.
#[doc(hidden)] pub const P_EFFECT_DATA: [Prop<f32>; 4] = [
    Prop::custom(115, PropClass::Scale),
    Prop::custom(116, PropClass::Scale),
    Prop::custom(117, PropClass::Scale),
    Prop::custom(118, PropClass::Scale),
];
/// Smoothed `ElementShader` `live_f32` uniform slot (`offset` in `0..64`). Uses `PropClass::Scale`
/// (like `P_SHAPE_MIX`) for tight `1e-5` settling and instant landing under Reduce Motion.
#[inline]
#[doc(hidden)] pub const fn p_shader_f32(offset: u8) -> Prop<f32> {
    Prop::custom(128 + (offset & 63) as u16, PropClass::Scale)
}
/// Smoothed `ElementShader` `live_vec2` uniform slot (`offset` in `0..64`).
#[inline]
#[doc(hidden)] pub const fn p_shader_vec2(offset: u8) -> Prop<rune_motion::Vec2> {
    Prop::custom(192 + (offset & 63) as u16, PropClass::Scale)
}
/// Smoothed `ElementShader` `live_vec4` uniform slot (`offset` in `0..64`).
#[inline]
#[doc(hidden)] pub const fn p_shader_vec4(offset: u8) -> Prop<rune_motion::Corners> {
    Prop::custom(256 + (offset & 63) as u16, PropClass::Scale)
}
/// Smoothed `ElementShader` `live_color` uniform slot (`offset` in `0..64`).
#[inline]
#[doc(hidden)] pub const fn p_shader_color(offset: u8) -> Prop<Color> {
    Prop::custom(320 + (offset & 63) as u16, PropClass::Color)
}
/// `El::live_cutout_circle`'s presented `[x, y, inner, outer]` slot (`slot` in `0..64`), in
/// logical points. Uses `PropClass::Shape` for sub-pixel settling and instant Reduce Motion.
#[inline]
#[doc(hidden)] pub const fn p_cutout_circle(slot: u8) -> Prop<rune_motion::Corners> {
    Prop::custom(384 + (slot & 63) as u16, PropClass::Shape)
}

/// Finite coordinate/radius ceiling for `El::live_cutout_circle` (logical points), keeping
/// `c * scale` and shader `inner + outer` finite even when `Live` clamps `±inf` to `±f32::MAX`.
const MAX_CUTOUT_COORD: f32 = 1e9;

/// Normalizes a live circular cutout `[x, y, inner, outer]` in logical points: non-finite lanes
/// collapse to `[0.0; 4]`, coordinates/radii clamp to `±1e9`, `inner >= 0.0`, and `outer >= inner`.
#[inline]
#[doc(hidden)] pub fn sanitize_cutout(c: [f32; 4]) -> [f32; 4] {
    if !c[0].is_finite() || !c[1].is_finite() || !c[2].is_finite() || !c[3].is_finite() {
        return [0.0; 4];
    }
    let x = c[0].clamp(-MAX_CUTOUT_COORD, MAX_CUTOUT_COORD) + 0.0;
    let y = c[1].clamp(-MAX_CUTOUT_COORD, MAX_CUTOUT_COORD) + 0.0;
    let inner = c[2].clamp(0.0, MAX_CUTOUT_COORD) + 0.0;
    let outer = c[3].clamp(inner, MAX_CUTOUT_COORD) + 0.0;
    [x, y, inner, outer]
}

/// Resolves cutout slot `idx` in logical points, overlaying any active `El::live_cutout_circle`
/// track onto the authored static `fallback`.
#[inline]
#[doc(hidden)] pub fn resolve_cutout(scene: &Scene, id: NodeId, idx: usize, fallback: [f32; 4]) -> [f32; 4] {
    if idx < crate::live::MAX_LIVE_CUTOUTS
        && let Some(v) = scene_access::get_custom(scene, id, p_cutout_circle(idx as u8))
    {
        return sanitize_cutout(v.0);
    }
    fallback
}

/// Resolves cutout slot `idx` into device-pixel `Kind::Layer` `radii` (`[cx, cy, inner, outer]`).
/// Live slots with `outer <= 0.0` (or overflowing device-pixel coordinates) emit `[0.0; 4]` so
/// an empty bound hole keeps its layer marker without storing an untranslated centre.
#[inline]
#[doc(hidden)] pub fn resolve_cutout_radii(
    scene: &Scene,
    id: NodeId,
    idx: usize,
    fallback: [f32; 4],
    r: [f32; 4],
    k: f32,
) -> [f32; 4] {
    if idx < crate::live::MAX_LIVE_CUTOUTS
        && let Some(v) = scene_access::get_custom(scene, id, p_cutout_circle(idx as u8))
    {
        let c = sanitize_cutout(v.0);
        if c[3] <= 0.0 {
            return [0.0; 4];
        }
        let out = [r[0] + c[0] * k, r[1] + c[1] * k, c[2] * k, c[3] * k];
        return if out.iter().all(|x| x.is_finite()) { out } else { [0.0; 4] };
    }
    [r[0] + fallback[0] * k, r[1] + fallback[1] * k, fallback[2] * k, fallback[3] * k]
}

/// Hashes any presented `El::live_cutout_circle` tracks on `id` for `El::cache` invalidation.
/// Returns `None` when `id` has no live cutout tracks.
#[doc(hidden)] pub fn live_cutouts_hash(scene: &Scene, id: NodeId, count: usize) -> Option<u64> {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut any = false;
    for slot in 0..count.min(crate::live::MAX_LIVE_CUTOUTS) {
        if let Some(v) = scene_access::get_custom(scene, id, p_cutout_circle(slot as u8)) {
            any = true;
            let c = sanitize_cutout(v.0);
            h = (h ^ slot as u64).wrapping_mul(0x100_0000_01b3);
            for lane in c {
                h = (h ^ u64::from(lane.to_bits())).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    any.then_some(h)
}

/// Copies presented `El::live_cutout_circle` tracks (or initial resting values for a custom
/// preview element) onto a drag-preview `Scene`.
#[doc(hidden)] pub fn copy_live_cutouts(
    src: Option<(&Scene, NodeId)>,
    n: &Node,
    dst: &mut Scene,
) {
    if let Some((s, id)) = src {
        for slot in 0..n.vis.cutouts.len().min(crate::live::MAX_LIVE_CUTOUTS) {
            let p = p_cutout_circle(slot as u8);
            if let Some(v) = scene_access::get_custom(s, id, p) {
                dst.set(n.id, p, v);
            }
        }
    } else {
        for b in n.live.iter() {
            if let crate::live::Property::CutoutCircle(slot) = b.property
                && let Some(v) = b.peek_vec4()
            {
                dst.set(n.id, p_cutout_circle(slot), rune_motion::Corners(sanitize_cutout(v)));
            }
        }
    }
}
/// The first four shadows' geometry: x, y, blur and spread in a rect's lanes.
#[doc(hidden)] pub const P_SHADOW_GEO: [Prop<rune_motion::Rect>; 4] = [
    Prop::custom(90, PropClass::Shape),
    Prop::custom(91, PropClass::Shape),
    Prop::custom(92, PropClass::Shape),
    Prop::custom(93, PropClass::Shape),
];
/// Whether `prop_id` can move, resize, or rescale an element's drawn bounds.
#[inline]
#[doc(hidden)] pub fn is_spatial_prop(prop_id: rune_motion::PropId) -> bool {
    use rune_motion::prop;
    prop_id == prop::FRAME.id
        || prop_id == prop::OFFSET.id
        || prop_id == prop::SCALE.id
        || prop_id == prop::SCROLL.id
        || prop_id == prop::PRESENCE.id
        || prop_id == prop::TRAVEL.id
        || prop_id == P_PRESS_SCALE.id
        || prop_id == P_PRESS_SCALE_Y.id
        || prop_id == P_HOVER_SCALE.id
        || prop_id == P_GROUP_SCALE.id
        || prop_id == P_PRESS_OX.id
        || prop_id == P_PRESS_OY.id
        || prop_id == P_SCALE.id
        || prop_id == P_W_FRAC.id
        || prop_id == P_H_FRAC.id
        || prop_id == P_LIVE_W.id
        || prop_id == P_LIVE_H.id
}

/// Whether a shadow colour or geometry spring, icon turn/progress, linked pose, conic angle, or dash phase is moving node `id`.
#[doc(hidden)] pub fn paint_pose_springing(store: &rune_motion::AnimationStore, id: NodeId) -> bool {
    store.is_animating(id, P_ICON_TURN)
        || store.is_animating(id, P_ICON_PROGRESS)
        || store.is_animating(id, P_BRIGHTNESS)
        || store.is_animating(id, P_CONIC_ANGLE)
        || store.is_animating(id, P_DASH_PHASE)
        || store.is_animating(id, P_SHAPE_MIX)
        || P_EFFECT_DATA.iter().any(|&p| store.is_animating(id, p))
        || P_SHADOWS.iter().any(|&p| store.is_animating(id, p))
        || P_SHADOW_GEO.iter().any(|&p| store.is_animating(id, p))
}
/// Seconds a changed `El::scale` holds still before its text rasterizes at that size.
#[doc(hidden)] pub const STATIC_SCALE_SETTLE: f64 = 0.1;

/// Moves node `id`'s group-opacity rest to `group`'s on its opacity motion (the
/// transaction's spring without one), or lands it when `quiet`: an instant change or motion,
/// a mount, reduced motion. No group opacity draws at full, so an element that takes one on
/// or drops it fades from or to 1. Returns whether a dropped one is still fading to full.
#[doc(hidden)] pub fn set_group_rest(
    scene: &mut Scene,
    id: NodeId,
    group: Option<[f32; 2]>,
    motion: Option<Anim>,
    spring: Spring,
    quiet: bool,
    keep_active: bool,
) -> bool {
    let store = scene.store();
    let had = store.has(id, P_GROUP_REST);
    let motion = motion.unwrap_or_else(|| spring.into());
    let quiet = quiet || matches!(motion.curve, rune_motion::Curve::Instant);
    let settled = !store.is_animating(id, P_GROUP_REST) && store.get(id, P_GROUP_REST) == Some(1.0);
    let to = group.map_or(1.0, |g| g[0]);
    if keep_active && store.is_animating(id, P_GROUP_REST) && store.target(id, P_GROUP_REST) == Some(to) {
        return group.is_none();
    }
    if group.is_none() && (!had || quiet || settled) {
        if had { scene.store_mut().remove(id, P_GROUP_REST); }
        return false;
    }
    if quiet {
        scene_access::set_mounted(scene, id, P_GROUP_REST, to);
    } else if !had {
        scene_access::set_mounted(scene, id, P_GROUP_REST, 1.0);
        scene_access::animate_mounted(scene, id, P_GROUP_REST, to, motion);
    } else if store.target(id, P_GROUP_REST) != Some(to) {
        scene_access::animate_mounted(scene, id, P_GROUP_REST, to, motion);
    }
    group.is_none()
}

/// Drops the rest track of each dropped group opacity whose fade to full landed this frame.
#[inline]
#[doc(hidden)] pub fn land_group_fades(scene: &mut Scene, nodes: &mut [Node], node_index: &NodeIndex) {
    if scene.store().events().is_empty() {
        return;
    }
    land_group_fades_cold(scene, nodes, node_index);
}

/// [`land_group_fades`] backed by `TreeState` slot helpers.
#[inline]
#[doc(hidden)] pub fn land_group_fades_tree(scene: &mut Scene, tree: &mut types::TreeState) {
    if scene.store().events().is_empty() {
        return;
    }
    land_group_fades_tree_cold(scene, tree);
}

#[cold]
#[inline(never)]
fn land_group_fades_cold(scene: &mut Scene, nodes: &mut [Node], node_index: &NodeIndex) {
    let landed: Vec<usize> = scene.store().events().iter()
        .filter_map(|e| match *e {
            rune_motion::MotionEvent::Settled { node, prop, .. } if prop == P_GROUP_REST.id => node_index.get(&node),
            _ => None,
        })
        .filter(|&i| nodes[i].group_fade() && !scene.store().is_animating(nodes[i].id, P_GROUP_REST))
        .collect();
    for i in landed {
        nodes[i].set_group_fade(false);
        scene.store_mut().remove(nodes[i].id, P_GROUP_REST);
    }
}

#[cold]
#[inline(never)]
fn land_group_fades_tree_cold(scene: &mut Scene, tree: &mut types::TreeState) {
    let landed: Vec<usize> = scene.store().events().iter()
        .filter_map(|e| match *e {
            rune_motion::MotionEvent::Settled { node, prop, .. } if prop == P_GROUP_REST.id => tree.slot_of_id(node),
            _ => None,
        })
        .filter(|&i| {
            let n = tree.node(i);
            n.group_fade() && !scene.store().is_animating(n.id, P_GROUP_REST)
        })
        .collect();
    for i in landed {
        let n = tree.node_mut(i);
        n.set_group_fade(false);
        let id = n.id;
        scene.store_mut().remove(id, P_GROUP_REST);
    }
}

/// Drops retreating shadows whose colour fade to transparent has settled (or whose node left
/// the tree), removing their scene tracks and returning the node ids that changed so paint keep
/// repaints them clean.
#[inline]
#[doc(hidden)] pub fn land_shadow_fades(
    scene: &mut Scene,
    retreating: &mut HashMap<NodeId, Vec<super::tracks::RetreatingShadow>>,
    node_index: &NodeIndex,
) -> Vec<NodeId> {
    if retreating.is_empty() {
        return Vec::new();
    }
    land_shadow_fades_cold(scene, retreating, node_index)
}

#[cold]
#[inline(never)]
fn land_shadow_fades_cold(
    scene: &mut Scene,
    retreating: &mut HashMap<NodeId, Vec<super::tracks::RetreatingShadow>>,
    node_index: &NodeIndex,
) -> Vec<NodeId> {
    let mut changed = Vec::new();
    retreating.retain(|&id, list| {
        if !node_index.contains_key(&id) {
            for rs in list.iter() {
                let k = rs.slot as usize;
                scene.store_mut().remove(id, P_SHADOWS[k]);
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
            }
            return false;
        }
        let before = list.len();
        list.retain(|rs| {
            let k = rs.slot as usize;
            if scene.store().is_animating(id, P_SHADOWS[k]) {
                true
            } else {
                scene.store_mut().remove(id, P_SHADOWS[k]);
                scene.store_mut().remove(id, P_SHADOW_GEO[k]);
                false
            }
        });
        if list.len() != before {
            changed.push(id);
        }
        !list.is_empty()
    });
    changed
}

/// The opacity factor `El::group_opacity` gives node `n` under a hover group at `group`.
/// A dropped one fading to full shows at full under the hover.
#[inline]
#[doc(hidden)] pub fn group_factor(
    scene: &Scene,
    focus_keyboard: bool,
    focus_path: Option<&str>,
    n: &Node,
    group: f32,
) -> f32 {
    let [rest, hovered] = match n.vis.group_opacity {
        Some(g) => g,
        None if n.group_fade() => [1.0, 1.0],
        None => return 1.0,
    };
    let rest = scene_access::get_custom(scene, n.id, P_GROUP_REST).unwrap_or(rest);
    // A control the keyboard reached shows as if hovered, as CSS reveals a hover-only button
    // on `:focus-visible` (or `:focus-within` around it): focus is never on something unseen.
    // An element with curves of its own has the focus in its track already (`group_lit`).
    let focused = n.vis.group_motion.is_none() && group_focused(focus_keyboard, focus_path, n);
    let group = if focused { 1.0 } else { group };
    rest + (hovered - rest) * group
}

/// How lit node `n`'s group styles are, 0 to 1: its own track when it has curves of its own
/// (`El::group_motion`), else its hover group's `group`.
#[inline]
#[doc(hidden)] pub fn group_lit(scene: &Scene, n: &Node, group: f32) -> f32 {
    if n.vis.group_motion.is_some() { scene_access::get_custom(scene, n.id, P_GROUP_LIT).unwrap_or(0.0).clamp(0.0, 1.0) } else { group }
}

/// Effective group-lit weight (0 to 1) for `El::group_fill` and `El::group_border`: uses the
/// node's own `P_GROUP_LIT` track when `El::group_motion` is set (which already incorporates
/// `group_focused`), `1.0` while keyboard focus triggers `group_focused`, else the nearest
/// ancestor hover group's `group`.
#[inline]
#[doc(hidden)] pub fn group_paint_lit(
    scene: &Scene,
    focus_keyboard: bool,
    focus_path: Option<&str>,
    n: &Node,
    group: f32,
) -> f32 {
    if n.vis.group_motion.is_some() {
        scene_access::get_custom(scene, n.id, P_GROUP_LIT).unwrap_or(0.0).clamp(0.0, 1.0)
    } else if group_focused(focus_keyboard, focus_path, n) {
        1.0
    } else {
        group
    }
}

/// Whether keyboard focus shows node `n`'s group styles: focus on it or inside it, or on or
/// inside the ancestor `El::group_focus_within` names.
#[doc(hidden)] pub fn group_focused(focus_keyboard: bool, focus_path: Option<&str>, n: &Node) -> bool {
    let within = |f: &str, p: &str| f.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    focus_keyboard && focus_path.is_some_and(|f| within(f, n.path.as_str()) || group_focus_path(n).is_some_and(|p| within(f, p)))
}

/// The path of the ancestor `El::group_focus_within` names: `n`'s path up to its nearest
/// ancestor's segment that is that key.
fn group_focus_path(n: &Node) -> Option<&str> {
    let key = n.vis.group_focus.as_deref()?;
    let path = n.path.as_str();
    // Its own segment is not an ancestor's.
    let mut end = path.rfind('/')?;
    loop {
        let start = path[..end].rfind('/').map_or(0, |i| i + 1);
        if &path[start..end] == key {
            return Some(&path[..end]);
        }
        if start == 0 {
            return None;
        }
        end = start - 1;
    }
}
