//! Outlined cold helpers for `snapshot::node::snapshot_node_box`.

use std::sync::Arc;

use rune_motion::NodeId;

use super::super::types::{PaintFillFields, PaintOutlineFields};
use super::super::{
    PaintCommand, RoundedBox, SnapshotRecorder, scale_color_alpha, turn_matrix_pt,
    unpremul_to_color,
};
#[cfg(feature = "media")]
use super::super::super::finish::VideoClock;
use crate::color::{Color, over};
use crate::runtime::RuntimeCore;
use crate::runtime::motion::props::{
    P_BORDER, P_BORDER_BOTTOM, P_GRADIENT, P_HOVER_C, P_OUTLINE, P_PRESS_C, P_SHADOWS,
};
use crate::runtime::paint::blend::premul;
use crate::runtime::paint::build::cold::material_box_in_view;
use crate::runtime::paint::paint_ext::{
    PaintBuildSnapshotGridCoreExt, PaintSlotExt, PaintStateBuildSnapshotExt, PaintWebImageCoreExt,
};
use crate::runtime::paint::{pixel_snap, tracks as paint_tracks};

pub(super) struct LayeredSurfaceArgs<'a> {
    pub(super) i: usize,
    pub(super) node_id: NodeId,
    pub(super) key: &'a Option<Arc<str>>,
    pub(super) has_area: bool,
    pub(super) has_grad: bool,
    pub(super) shape: RoundedBox,
    pub(super) resolved_fill: Color,
    pub(super) fill_replace_w: f32,
    pub(super) overlay: [f32; 4],
    pub(super) o: f32,
    pub(super) srgb: bool,
    #[cfg(feature = "media")] pub(super) dims: (f32, f32, f64),
    #[cfg(feature = "media")] pub(super) video_clock: VideoClock,
}

#[cold] #[inline(never)]
pub(super) fn push_fill(rec: &mut SnapshotRecorder, i: usize, key: Option<Arc<str>>, role: &'static str, shape: RoundedBox, color: Color) {
    rec.push(PaintCommand::fill(PaintFillFields {
        element_index: Some(i), key, role, shape, color,
        text_line_index: None, text_bytes: None, decoration_style: None, composition_target: false,
    }));
}

#[cold] #[inline(never)]
pub(super) fn push_wrapped_turn(rt: &mut RuntimeCore, angle: f32, pivot: [f32; 2], inv_s: f32) -> bool {
    let mat = turn_matrix_pt(angle, pivot, inv_s);
    let Some(rec) = rt.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) else { return false };
    rec.push(PaintCommand::PushTransform(mat));
    true
}

#[cold] #[inline(never)]
pub(super) fn pop_wrapped_turn(rt: &mut RuntimeCore) {
    if let Some(rec) = rt.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
        rec.pop_one();
    }
}

#[cold] #[inline(never)]
pub(super) fn warn_system_material(rt: &mut RuntimeCore, (node_id, key): (NodeId, Option<&str>), r: [f32; 4], (clip, hit_clip, vp): ([f32; 4], [f32; 4], [f32; 4]), turn_index: u32) {
    rt.paint.snapshot_warn("system_material", key);
    if material_box_in_view(&rt.paint, r, clip, hit_clip, vp, turn_index, false) {
        rt.paint.material_fallbacks.push(node_id);
    }
}

#[cold] #[inline(never)]
pub(super) fn has_visible_shadow(rt: &RuntimeCore, i: usize, node_id: NodeId, stuck_k: f32, focus_flat: bool) -> bool {
    let n = rt.tree.node(i);
    let stuck: &[crate::el::Shadow] = match &n.sticky {
        Some(st) if stuck_k > 0.0 => &st.shadows,
        _ => &[],
    };
    let n_own = n.vis.shadows.len();
    n.vis.shadows.iter().chain(stuck).enumerate().any(|(k, sh)| {
        if focus_flat && k < n_own { return false; }
        let mut c = if k >= n_own {
            sh.color.alpha(sh.color.a * stuck_k)
        } else if k < P_SHADOWS.len() {
            rt.color(node_id, P_SHADOWS[k], sh.color)
        } else {
            sh.color
        };
        if k < n_own {
            let la = rt.shadow_loop_alpha(node_id, k);
            if la != 1.0 { c = c.alpha(c.a * la); }
        }
        c.a > 0.0
    }) || (!focus_flat && rt.motion.retreating_shadows_of(node_id).iter().any(|rs| {
        rt.color(node_id, P_SHADOWS[rs.slot as usize], rs.shadow.color).a > 0.0
    }))
}

#[cold] #[inline(never)]
pub(super) fn resolve_overlay(rt: &RuntimeCore, i: usize, node_id: NodeId, (focus_flat, srgb): (bool, bool), (hov_v, prs_v): (f32, f32)) -> [f32; 4] {
    let mut overlay = [0.0f32; 4];
    let n = rt.tree.node(i);
    if let Some(c) = n.focus.highlight && rt.highlight_visible(i) {
        overlay = over(premul(c, 1.0, srgb), overlay);
    }
    if let Some(c) = n.focus.fill && rt.focus_ring_visible(i) {
        overlay = over(premul(c, 1.0, srgb), overlay);
    }
    if !focus_flat && (n.vis.hover().a > 0.0 || rt.scene.store().is_animating(node_id, P_HOVER_C)) && hov_v > 0.0 {
        overlay = over(premul(rt.color(node_id, P_HOVER_C, n.vis.hover()), hov_v, srgb), overlay);
    }
    if (n.vis.press().a > 0.0 || rt.scene.store().is_animating(node_id, P_PRESS_C)) && prs_v > 0.0 {
        overlay = over(premul(rt.color(node_id, P_PRESS_C, n.vis.press()), prs_v, srgb), overlay);
    }
    overlay
}

#[cold] #[inline(never)]
pub(super) fn emit_layered_surface(rt: &mut RuntimeCore, a: &LayeredSurfaceArgs<'_>, #[cfg(feature = "media")] video_signature: &mut u64) {
    let base_c = scale_color_alpha(a.resolved_fill, a.o);
    if a.has_area && base_c.a > 0.0005
        && let Some(rec) = rt.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
    {
        push_fill(rec, a.i, a.key.clone(), "surface", a.shape, base_c);
    }
    let grad_keep = (1.0 - a.fill_replace_w).clamp(0.0, 1.0);
    if a.has_area && a.has_grad && grad_keep > 0.0005 {
        let g = rt.tree.node(a.i).vis.gradient.as_deref().copied().unwrap_or_default();
        let top_a = rt.color(a.node_id, P_GRADIENT[0], g[0]).a * a.o * grad_keep;
        let bot_a = rt.color(a.node_id, P_GRADIENT[1], g[1]).a * a.o * grad_keep;
        if top_a > 0.0005 || bot_a > 0.0005 { rt.paint.snapshot_warn("gradient", a.key.as_deref()); }
    }
    if a.has_area && grad_keep > 0.0005 && let Some(rg) = &rt.tree.node(a.i).vis.radial {
        let feat = match rg.geometry {
            crate::el::GradientGeometry::Radial { .. } => "radial_gradient",
            crate::el::GradientGeometry::Linear { .. } => "linear_gradient",
            crate::el::GradientGeometry::Conic { .. } => "conic_gradient",
        };
        rt.paint.snapshot_warn(feat, a.key.as_deref());
    }
    #[cfg(feature = "media")]
    if rt.tree.node(a.i).vis.has_surface() {
        crate::runtime::paint::hooks::snapshot_surface_leaf(rt, a.i, a.dims, a.key.as_deref(), a.video_clock, video_signature);
    }
    let ov = a.overlay.map(|c| c * a.o);
    if a.has_area && ov[3] > 0.0005
        && let Some(rec) = rt.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut())
    {
        push_fill(rec, a.i, a.key.clone(), "surface", a.shape, unpremul_to_color(ov, a.srgb));
    }
}

#[cold] #[inline(never)]
pub(super) fn resolve_border_gradient(rt: &RuntimeCore, i: usize, (node_id, resolved_border): (NodeId, Color), (o, border_replace_w, has_border_linear): (f32, f32, bool), tracks: ((Option<Color>, f32), (Option<Color>, f32), (Option<Color>, f32))) -> (bool, f32) {
    let n = rt.tree.node(i);
    let store = rt.scene.store();
    let springing = store.has(node_id, P_BORDER_BOTTOM) && (store.is_animating(node_id, P_BORDER_BOTTOM) || store.is_animating(node_id, P_BORDER));
    let mut border_bot_a = 0.0f32;
    let has_border_grad = (n.vis.border_bottom.is_some() || springing) && {
        let rest_bot = rt.color(node_id, P_BORDER_BOTTOM, n.vis.border_bottom.unwrap_or(n.vis.border()));
        let bot = paint_tracks::replace_color(rest_bot, tracks.0, tracks.1, tracks.2).0;
        border_bot_a = bot.a * o;
        (n.vis.border_bottom.is_some() && border_replace_w < 1.0) || bot != resolved_border
    };
    if has_border_linear {
        border_bot_a = border_bot_a.max(n.vis.border_linear.as_deref().map_or(0.0, |rg| rg.stops.iter().fold(0.0f32, |m, &(_, c)| m.max(c.a))) * o);
    }
    (has_border_grad, border_bot_a)
}

#[cold] #[inline(never)]
pub(super) fn emit_outline(rt: &mut RuntimeCore, i: usize, (node_id, ol, is_focus_ring): (NodeId, crate::el::Outline, bool), mut ol_shape: RoundedBox, (sc, o): (f32, f32)) {
    let c = if is_focus_ring { ol.color } else { rt.color(node_id, P_OUTLINE, ol.color) };
    let oc = scale_color_alpha(c, o);
    if oc.a > 0.0 && ol.width > 0.0 {
        if is_focus_ring && let Some(rr) = rt.tree.node(i).focus.ring_radius {
            ol_shape.radii = [rr.max(0.0) * sc; 4];
        }
        if let Some(rec) = rt.paint.fast.get_mut().and_then(|fast| fast.snapshot.as_deref_mut()) {
            rec.push(PaintCommand::outline(PaintOutlineFields {
                element_index: Some(i), shape: ol_shape, width: ol.width * sc, offset: ol.offset * sc, color: oc,
            }));
        }
    }
}

#[cold] #[inline(never)]
pub(super) fn emit_grid(rt: &mut RuntimeCore, i: usize, key: &Option<Arc<str>>, (s, sc, inv_s, o): (f32, f32, f32, f32), (r, r_exact, content_clip): ([f32; 4], [f32; 4], [f32; 4])) {
    let grid_s = if sc == 1.0 { s } else { s * sc };
    rt.snapshot_grid(i, key, grid_s, inv_s, r, r_exact, content_clip, o);
}

#[cold] #[inline(never)]
pub(super) fn moving_to_one_exact_off(rigid: [f32; 2], steady: [f32; 2], contain_shift: [f32; 2], pc_corr: [f32; 2], pc_gliding: [bool; 2], (r_exact, r): ([f32; 4], [f32; 4])) -> [f32; 2] {
    let eff_shift = pixel_snap::rigid_shift_px(rigid, pc_corr, pc_gliding);
    let rigid_shift: [f32; 2] = core::array::from_fn(|a| {
        let (rg, st) = (rigid[a], steady[a]);
        (eff_shift[a] - rg) - ((st + 0.5).floor() - st) + contain_shift[a]
    });
    core::array::from_fn(|a| pixel_snap::quantize_px(r_exact[a] - rigid[a]) + rigid[a] - r[a] + rigid_shift[a])
}

#[cold] #[inline(never)]
pub(super) fn record_web_image_warn(rt: &mut RuntimeCore, i: usize, (r, radii, border_inset): ([f32; 4], [f32; 4], [f32; 4]), (pinh_clip, content_clip): ([f32; 4], [f32; 4]), (effective_opacity, turn_index): (f32, u32), key: Option<&str>) {
    rt.record_web_image(i, r, radii, border_inset, effective_opacity, pinh_clip, content_clip, turn_index);
    rt.paint.snapshot_warn("web_image", key);
}
