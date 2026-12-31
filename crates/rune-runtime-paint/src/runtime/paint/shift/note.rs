//! Per-node `ShiftRec` and `PaintKeep` instance classification recorded after painting a node
//! (`note_painted`).

use rune_paint::{Instance, Kind, pack_kind_spatial};

use crate::runtime::paint::PaintSlotExt;

use super::*;

/// Single-pass per-node summary returned by [`note_painted`] to `keep_painted`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct NotePainted {
    #[doc(hidden)] pub layout_vis: bool,
    #[doc(hidden)] pub inst_keep_ok: bool,
    #[doc(hidden)] pub has_marker: bool,
    #[doc(hidden)] pub img_insts: usize,
    #[doc(hidden)] pub has_outlines: bool,
}

impl NotePainted {
    #[doc(hidden)] pub const EMPTY: Self = Self {
        layout_vis: false,
        inst_keep_ok: true,
        has_marker: false,
        img_insts: 0,
        has_outlines: false,
    };
}

#[inline(always)]
fn atlas_glyph_texels(q: &Instance) -> u32 {
    (q.rect[2] * if q.radii[0] == 1.0 { 3.0 } else { 1.0 } * q.rect[3]) as u32
}

#[cold]
#[inline(never)]
fn flush_atlas_page(pages: &mut Vec<(u16, u32)>, pages_from: usize, page: u16, texels: u32) {
    match pages[pages_from..].iter_mut().find(|p| p.0 == page) {
        Some(p) => p.1 += texels,
        None => pages.push((page, texels)),
    }
}

#[inline(always)]
fn bump_atlas_page(
    pages: &mut Vec<(u16, u32)>,
    pages_from: usize,
    last_page: &mut u32,
    last_texels: &mut u32,
    page: u16,
    texels: u32,
) {
    let page_key = u32::from(page);
    if page_key == *last_page {
        *last_texels += texels;
        return;
    }
    if *last_page != u32::MAX {
        flush_atlas_page(pages, pages_from, *last_page as u16, *last_texels);
    }
    *last_page = page_key;
    *last_texels = texels;
}

/// Populates `ShiftRec` and classifies emitted instances for node `i` in a single pass.
#[doc(hidden)] pub fn note_painted(
    rt: &mut RuntimeCore,
    i: usize,
    info: ShiftNode,
    shape_flags: crate::runtime::paint::shape::ShapeEmitFlags,
    pages_from: usize,
    start: usize,
    capture_slot: u8,
) -> NotePainted {
    let s = rt.env.scale;
    let n = rt.tree.node(i);
    let cull = [
        info.screen_r[0] - info.m,
        info.screen_r[1] - info.m,
        info.screen_r[2] + info.m,
        info.screen_r[3] + info.m,
    ];
    let mut bounds = union_bounds(
        cull,
        [
            info.r[0].min(info.r[2]),
            info.r[1].min(info.r[3]),
            info.r[0].max(info.r[2]),
            info.r[1].max(info.r[3]),
        ],
    );
    bounds = union_bounds(bounds, info.rect_pt.map(|v| v * s));
    if info.visible
        && let Some(slop) = n.handlers.get().and_then(|h| h.rare_get()).map(|r| r.hit_slop).filter(|&e| e != [0.0; 4])
    {
        bounds = union_bounds(
            bounds,
            [
                (info.rect_pt[0] - slop[3]) * s,
                (info.rect_pt[1] - slop[0]) * s,
                (info.rect_pt[2] + slop[1]) * s,
                (info.rect_pt[3] + slop[2]) * s,
            ],
        );
    }

    let has_round = n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some();
    let inh_i = rt.paint.inh_scratch[i];
    // Borrow `inh_cold` directly so `c` stays live across `&mut rt.paint.keep` below.
    let c = if inh_i.cold == 0 {
        &InhCold::DEFAULT
    } else {
        rt.paint.inh_cold.get(inh_i.cold as usize - 1).unwrap_or(&InhCold::DEFAULT)
    };
    let growth_card_reached = n.vis.cold.get().and_then(|v| v.growth_card).is_some_and(|[inset_b, _]| {
        if n.instant_changes() {
            return false;
        }
        let reach_b = info.unclamped_r3 + inset_b * info.sc * s + 1.0;
        bounds[3] = bounds[3].max(reach_b);
        c.growth_bottom.is_some_and(|gb| !gb.is_finite() || gb <= reach_b)
    });
    // Hidden hover owners (e.g. `hover_group_pointer` inside `.group_opacity(0.0, 1.0)`) stay
    // eligible here: `build/finish` intersects `group_rect`/`hit_rect` only under `group_hidden`,
    // and `shift::plan`, `siblings`, `plan_layout_shift`, and `cycle::scroll` all reject non-rigid
    // outer `group_rect`s whenever `group_hidden` or `INNER_GROUP_HIDDEN` is set.
    let base_common_ok = n.vis.cutouts.is_empty()
        && info.unmasked
        && !n.collapsing()
        && n.vis.clip.is_none_or(|f| f == [0.0; 4])
        && n.vis.cold.get().is_none_or(|c| c.mask.is_none() && c.motion_blur.is_none() && c.render_effect.is_none())
        && n.growth.is_none()
        && !(n.virtual_list()
            && (rt.paint.row_dy_at(i) != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        && c.scroll_dy_err.is_finite()
        && c.scroll_rigid_err.is_finite()
        && c.snap_phase_err.is_finite()
        && !growth_card_reached;
    let common_ok = base_common_ok
        && !(rt.paint.row_phase_pt_at(i) != 0.0
            && n.parent().is_none_or(|p| rt.tree.node(p).growth.is_none()));

    let snapped_grid = (info.r[2] - info.r[0]).fract() == 0.0
        && (info.r[3] - info.r[1]).fract() == 0.0
        && info.r.iter().all(|&v| pixel_snap::quantize_px(v) == v);
    let base_vis_ok = !shape_flags.unquantized_tri
        && info.can_snap
        && (!info.isolate || info.visible)
        && (!has_round || (info.visible && snapped_grid))
        && n.vis.grid.is_none()
        && !(rt.paint.native_dot_cycles
            && n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()))
        && !n.cold.get().is_some_and(|c| c.help_open)
        && !matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let mut shift_vis = common_ok && base_vis_ok && !info.gliding && !n.deferred_offscreen();
    let mut layout_vis = base_common_ok
        && base_vis_ok
        && !n.vis_flags.no_pixel_snap()
        && !n.cold.get().is_some_and(|nc| nc.rare.get().is_some_and(crate::runtime::paint::keep::scan::invalidation::has_size_frac))
        && !(n.vis.tracks_press() && rt.scene_get(n.id, P_PRESS).unwrap_or(0.0) != 0.0)
        && (rt.scene.store().active_len() == 0 || !rt.scene.store().is_node_animating(n.id));
    let mut shift_off = common_ok
        && !info.isolate
        && (!has_round
            || (n.text().is_none()
                && info.r == info.screen_r
                && c.rounded.is_none()));

    if info.visible
        && let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout())
    {
        let em = spec
            .spans
            .iter()
            .filter_map(|sp| sp.size)
            .fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let sc = if info.sc.is_finite() && info.sc > 0.0 { info.sc } else { 1.0 };
        let bleed = spec.paint_bleed_pt() * sc * s;
        let pad_x = 2.0 + bleed;
        let pad_y = 2.0 * em * sc * s + 2.0 + bleed;
        let flow = laid.view();
        let full_w = flow.full_width() * sc;
        let full_h = text_height(spec, flow, s) * sc;
        let er = crate::runtime::paint::content::clip::expand_text_line_layout_x(
            n,
            rt.node_inset(n),
            info.r,
            sc,
            s,
        );
        let tb = [
            er[0].min(info.r[2] - full_w) - pad_x,
            info.r[1].min(info.r[3] - full_h) - pad_y,
            er[2].max(info.r[0] + full_w) + pad_x,
            info.r[3].max(info.r[1] + full_h) + pad_y,
        ];
        bounds = union_bounds(bounds, tb);
    }

    let mut self_layer = false;
    let mut has_atlas_glyph = false;
    let mut has_outline_glyph = false;
    let mut inst_keep_ok = true;
    let mut has_marker = false;
    let mut img_insts = 0usize;
    let mut has_outlines = false;
    let mut has_clipped_shadow = false;
    let has_outer_shadow =
        !n.vis.shadows.is_empty() || rt.motion.has_retreating_shadows(n.id) || n.sticky.is_some();
    // Unboxed `Op::Rect` / `Op::RectGradient` shapes, expanded strokes, gradient meshes, and
    // off-grid local shape coordinates are classified in `push_shape` before adding world origin;
    // clean grid-quantized `Segment`/`Triangle` and grid-aligned view-boxed shapes shift rigidly.
    let unboxed_shape = shape_flags.unshiftable && rt.instances.len() > start;
    let linear_gliding_icon = shift_vis
        && info.visible
        && capture_slot == 0
        && rt.instances.len() > start
        && (info.sc - 1.0).abs() < 1e-5
        && inh_i.scale_motion == ScaleMotion::Still
        && !inh_i.snap_off()
        && !inh_i.in_cache()
        && c.cover == [0.0; 2]
        && (c.rigid_gliding[0] || c.rigid_gliding[1])
        && c.rigid_corr[0].is_finite()
        && c.rigid_corr[1].is_finite()
        && pixel_snap::quantize_px(c.rigid_corr[0]) == c.rigid_corr[0]
        && pixel_snap::quantize_px(c.rigid_corr[1]) == c.rigid_corr[1]
        && (info.r[2] - info.r[0]).min(info.r[3] - info.r[1]) > 1e-4
        && (info.rect_pt[2] - info.rect_pt[0]).min(info.rect_pt[3] - info.rect_pt[1]) * s > 1.0 / 64.0
        && n.text().is_none()
        && n.scroll.is_none()
        && !n.scroll_axes.x()
        && n.looping.is_none()
        && !n.vis_flags.no_pixel_snap()
        && n.vis.cold.get().is_none_or(|vc| !vc.hairline && vc.growth_card.is_none())
        && rt.text.draws_outline_glides()
        && n.vis.icon.as_ref().is_some_and(|(ic, _)| {
            rt.text.icon_kind_source(ic) == crate::text::IconKind::Mono
        });
    let insts = &rt.instances[start..];
    if !insts.is_empty() {
        let cur_sid = rt.paint.spatial.cur_sid();
        let glyph_bits = pack_kind_spatial(Kind::Glyph, cur_sid).to_bits();
        let rect_bits = pack_kind_spatial(Kind::Rect, cur_sid).to_bits();
        let pages = &mut rt.paint.keep.or_insert().pages;
        let mut last_page = u32::MAX;
        let mut last_texels = 0u32;
        // `NaN` is the exact identity for IEEE 754 `f32::min`/`f32::max`, preserving any `NaN`
        // lane already in `bounds` when no finite unturned glyph is seen.
        let mut glyph_bounds = [f32::NAN; 4];
        for q in insts {
            let kind_bits = q.params[1].to_bits();
            if kind_bits == glyph_bits
                && q.radii[3] == 0.0
                && q.params[0] == 0.0
                && !linear_gliding_icon
            {
                has_atlas_glyph = true;
                bump_atlas_page(
                    pages,
                    pages_from,
                    &mut last_page,
                    &mut last_texels,
                    q.params[2] as u16,
                    atlas_glyph_texels(q),
                );
                let r = q.rect;
                glyph_bounds = union_bounds(glyph_bounds, [r[0], r[1], r[0] + r[2], r[1] + r[3]]);
                continue;
            }
            if kind_bits == rect_bits
                && !has_outer_shadow
                && q.params[2] == 0.0
                && !(q.uv[2] < 0.0)
            {
                let r = q.rect;
                bounds = union_bounds(
                    bounds,
                    [r[0] - 2.0, r[1] - 2.0, r[0] + r[2] + 2.0, r[1] + r[3] + 2.0],
                );
                continue;
            }
            let kind = q.kind();
            if kind == Some(Kind::LayerEnd) {
                continue;
            }
            if kind == Some(Kind::Layer) {
                self_layer = true;
                if !layers::shift_layer_ok(q) {
                    shift_vis = false;
                    layout_vis = false;
                }
            } else if kind == Some(Kind::Image) {
                img_insts += 1;
            } else if kind == Some(Kind::Effect) {
                has_marker = true;
                if capture_slot != 0 {
                    inst_keep_ok = false;
                }
            } else if kind == Some(Kind::BackdropBlur) {
                inst_keep_ok = false;
            } else if kind == Some(Kind::Shadow)
                && q.uv[2] >= 96.0
                && q.uv[3] >= 96.0
                && q.fade == [0; 4]
                && (q.clip[0] > info.r[0] - 1.0
                    || q.clip[1] > info.r[1] - 1.0
                    || q.clip[2] < info.r[2] + 1.0
                    || q.clip[3] < info.r[3] + 1.0)
            {
                // Clip-framed cutout shadows (`bands::push_shadow_hole`) encode whole-pixel frame
                // edges in `q.clip`; repaint on shift so those edges stay aligned with `q.rect`.
                has_clipped_shadow = true;
                shift_vis = false;
                layout_vis = false;
            } else if (kind == Some(Kind::Shadow)
                || (has_outer_shadow
                    && kind == Some(Kind::Rect)
                    && q.params[0] == 0.0
                    && q.border == [0.0; 4]))
                && q.fade == [0; 4]
                && q.uv[2] <= 0.0
                && (q.uv[2] < 0.0
                    || ((info.r[2] - info.r[0]) >= 96.0 && (info.r[3] - info.r[1]) >= 96.0))
                && (q.clip[0] > info.r[0] - 1.0
                    || q.clip[1] > info.r[1] - 1.0
                    || q.clip[2] < info.r[2] + 1.0
                    || q.clip[3] < info.r[3] + 1.0)
            {
                has_clipped_shadow = true;
            } else if kind == Some(Kind::Glyph) {
                if q.radii[3] > 0.0 {
                    has_outline_glyph = true;
                    if q.radii[3] == 1.0 {
                        has_outlines = true;
                    } else {
                        inst_keep_ok = false;
                    }
                } else {
                    // Resting static monochrome SVG icons (`paint_leaf_icon` -> `icon_on_grid`) add
                    // `eff_shift` linearly without baking sub-pixel phase into their atlas entry.
                    // Once `icon_inst` emits the 1-texel filtered apron (`uv[2] > 0.0`), record them
                    // under `HAS_OUTLINE_GLYPH` (leaving `has_outlines` false) so fractional
                    // `rigid_gliding` shifts reuse the subtree while whole-pixel transitions
                    // (`!next_subpx`) still repaint cleanly onto the unfiltered quad.
                    if linear_gliding_icon
                        && q.params[0] == 0.0
                        && q.uv[2] > 0.0
                        && q.rect[2] == q.uv[2]
                        && q.rect[3] == q.uv[3]
                        && pixel_snap::quantize_px(q.rect[0]) == q.rect[0]
                        && pixel_snap::quantize_px(q.rect[1]) == q.rect[1]
                    {
                        has_outline_glyph = true;
                    } else {
                        has_atlas_glyph = true;
                    }
                    bump_atlas_page(
                        pages,
                        pages_from,
                        &mut last_page,
                        &mut last_texels,
                        q.params[2] as u16,
                        atlas_glyph_texels(q),
                    );
                }
                if q.params[0] == 0.0 {
                    let r = q.rect;
                    glyph_bounds =
                        union_bounds(glyph_bounds, [r[0], r[1], r[0] + r[2], r[1] + r[3]]);
                    continue;
                }
            }
            bounds = union_bounds(bounds, reach_with_kind(q, kind));
        }
        if last_page != u32::MAX {
            flush_atlas_page(pages, pages_from, last_page as u16, last_texels);
        }
        bounds = union_bounds(
            bounds,
            [
                glyph_bounds[0] - 2.0,
                glyph_bounds[1] - 2.0,
                glyph_bounds[2] + 2.0,
                glyph_bounds[3] + 2.0,
            ],
        );
    }
    if !has_marker
        && rt.track_marks
        && rt.instances.len() > start
        && rt.paint.inh_mod_of(&inh_i).mark != 0
    {
        has_marker = true;
    }
    if has_marker || shape_flags.clip_culled {
        shift_vis = false;
        shift_off = false;
        layout_vis = false;
    }

    let n = rt.tree.node(i);
    let has_text_fade = n.text().is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
    let inner_clip = n.vis.clip.is_some()
        || n.scroll.is_some()
        || has_round
        || n.elided.is_some()
        || has_text_fade
        || n.text().is_some_and(|t| t.truncate)
        || n.input.as_ref().is_some_and(|i| i.single_line);
    let has_press_oy = n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        && rt.scene_get(n.id, crate::runtime::motion::props::P_PRESS_OY).unwrap_or(0.0) != 0.0;
    let is_hairline = n.vis.cold.get().is_some_and(|vc| vc.hairline);
    let sub_half_px_box = info.visible
        && (rt.instances.len() > start || inner_clip)
        && ((info.r[2] - info.r[0]) <= 0.5
            || (info.r[3] - info.r[1]) <= 0.5
            || (is_hairline
                && ((info.rect_pt[2] - info.rect_pt[0]) * info.sc * s < 0.5
                    || (info.rect_pt[3] - info.rect_pt[1]) * info.sc * s < 0.5)));
    let has_virtual_sub_err = rt.virtual_child_sub_err(i) != 0.0;
    let non_uniform_scroll = n.scroll.is_some()
        || rt.paint.row_dy_at(i) != 0.0
        || has_press_oy
        || sub_half_px_box;
    let mut flags = 0u16;
    if info.visible { flags |= ANY_SEEN; }
    if shift_vis { flags |= SHIFT_VIS; }
    if shift_off { flags |= SHIFT_OFF; }
    if inner_clip { flags |= INNER_CLIP; }
    if info.hover_owner { flags |= INNER_HOVER; }
    if info.group_hidden { flags |= INNER_GROUP_HIDDEN; }
    if self_layer { flags |= HAS_LAYER | SELF_LAYER; }
    if has_round { flags |= INNER_ROUND; }
    if has_text_fade { flags |= HAS_TEXT_FADE; }
    if unboxed_shape { flags |= HAS_UNBOXED_SHAPE; }
    if non_uniform_scroll { flags |= HAS_NON_UNIFORM_SCROLL_CHILD; }
    if has_atlas_glyph { flags |= HAS_ATLAS_GLYPH; }
    if has_outline_glyph { flags |= HAS_OUTLINE_GLYPH; }
    let mut extra_flags = 0u8;
    if has_clipped_shadow { extra_flags |= HAS_CLIPPED_SHADOW; }
    if has_outlines { extra_flags |= HAS_TRUE_OUTLINE; }
    if sub_half_px_box { extra_flags |= HAS_SUB_HALF_PX; }
    let (has_own_inh, own_opacity_or_mod) = match n.parent() {
        Some(p) => {
            let ph = rt.paint.inh_scratch[p];
            let own_mod = inh_i.mod_id != ph.mod_id;
            (
                inh_i.cold != ph.cold || inh_i.clip_id != ph.clip_id || own_mod,
                inh_i.opacity.to_bits() != ph.opacity.to_bits() || own_mod,
            )
        }
        None => {
            let own_mod = inh_i.mod_id != 0;
            (
                inh_i.cold != 0 || inh_i.clip_id != inh::CLIP_DEFAULT || own_mod,
                inh_i.opacity.to_bits() != 1.0_f32.to_bits() || own_mod,
            )
        }
    };
    if has_own_inh { extra_flags |= HAS_OWN_INH_HANDLE; }
    let eff_opacity_sensitive = own_opacity_or_mod
        || info.group_hidden
        || n.group_fade()
        || n.vis.cold.get().is_some_and(|vc| {
            vc.layer_opacity.to_bits() != 1.0_f32.to_bits()
                || vc.paint_alpha.to_bits() != 1.0_f32.to_bits()
                || vc.group_opacity.is_some()
                || vc.dot_cycle.is_some()
                || vc.effect.is_some()
        })
        || (rt.tree.has_dissolve
            && (rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false)
                || n.parent().is_some_and(|p| rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false))));
    if eff_opacity_sensitive { extra_flags |= HAS_EFF_OPACITY_SENSITIVE; }

    let contain = contain::classify_node(rt, i, info, c);
    let k = rt.paint.keep.or_insert();
    k.recs[i].set_sub_err(has_virtual_sub_err);
    let sr = &mut k.shift[i];
    sr.bounds = bounds;
    sr.cull = cull;
    sr.flags = flags;
    sr.contain = contain;
    sr.extra_flags = extra_flags;

    NotePainted {
        layout_vis,
        inst_keep_ok,
        has_marker,
        img_insts,
        has_outlines,
    }
}
