//! Outlined cold and slow-path helpers for `scaled` paint entrypoints and `ScaledGuard`.
//!
//! Keeps error formatting, backdrop-blur halo clamping and scanning, same-scale output cloning,
//! error-path buffer recovery, and `ScaledGuard` teardown out of line so the hot scaled-paint
//! wrappers stay compact and avoid duplicated unwind landing pads.

use std::fmt;

use super::super::subtree::restore_node_scratch;
use super::*;
use crate::runtime::paint::PaintSlotExt;

/// Maximum backdrop-blur standard deviation supported by `rune_render_core::backdrop_blur::SIGMAS`.
const MAX_BACKDROP_SIGMA: f32 = 156.2;

/// Formats a scaled-paint error message off the validation fast path.
#[cold]
#[inline(never)]
pub(super) fn scaled_err(args: fmt::Arguments<'_>) -> String {
    fmt::format(args)
}

/// Clamps per-edge backdrop-blur halo padding so the padded offscreen target stays within
/// `MAX_CAPTURE_DIM` and `MAX_CAPTURE_BYTES`.
#[cold]
#[inline(never)]
pub(super) fn clamp_pad_to_capture_limits(size: (u32, u32), mut pad: [u32; 4]) -> [u32; 4] {
    let cap_axis = |dim: u32, a: &mut u32, b: &mut u32| {
        let spare = MAX_CAPTURE_DIM.saturating_sub(dim);
        if a.saturating_add(*b) > spare {
            let half = spare / 2;
            *a = (*a).min(half);
            *b = (*b).min(spare - *a);
        }
    };
    let [left, top, right, bottom] = &mut pad;
    cap_axis(size.0, left, right);
    cap_axis(size.1, top, bottom);
    let bytes = |p: [u32; 4]| -> u64 {
        let w = u64::from(size.0) + u64::from(p[0]) + u64::from(p[2]);
        let h = u64::from(size.1) + u64::from(p[1]) + u64::from(p[3]);
        w.saturating_mul(h).saturating_mul(4)
    };
    if bytes(pad) > MAX_CAPTURE_BYTES {
        let mut lo = 0u32;
        let mut hi = pad.into_iter().max().unwrap_or(0);
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            if bytes(pad.map(|v| v.min(mid))) <= MAX_CAPTURE_BYTES {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        pad = pad.map(|v| v.min(lo));
    }
    pad
}

/// Scans emitted `Kind::BackdropBlur` records that touch `[0..size.0, 0..size.1]` for the tight
/// per-edge halo bounded by `max_pad` when at least one edge of `max_pad` is non-zero.
#[cold]
#[inline(never)]
pub(super) fn tight_backdrop_pad_cold(instances: &[Instance], size: (u32, u32), max_pad: [u32; 4]) -> [u32; 4] {
    let (w, h) = (size.0 as f32, size.1 as f32);
    let mut pad = [0u32; 4];
    for inst in instances {
        if inst.kind() != Some(crate::render::Kind::BackdropBlur) {
            continue;
        }
        let rx0 = inst.rect[0].max(inst.clip[0]);
        let ry0 = inst.rect[1].max(inst.clip[1]);
        let rx1 = (inst.rect[0] + inst.rect[2]).min(inst.clip[2]);
        let ry1 = (inst.rect[1] + inst.rect[3]).min(inst.clip[3]);
        if !(rx1 > rx0 && ry1 > ry0 && rx1 > 0.0 && rx0 < w && ry1 > 0.0 && ry0 < h) {
            continue;
        }
        let reach = inst.params[0].clamp(0.0, MAX_BACKDROP_SIGMA) * 3.0 + 2.0;
        let need = [
            (-(inst.rect[0] - reach)).max(0.0).ceil() as u32,
            (-(inst.rect[1] - reach)).max(0.0).ceil() as u32,
            ((inst.rect[0] + inst.rect[2] + reach) - w).max(0.0).ceil() as u32,
            ((inst.rect[1] + inst.rect[3] + reach) - h).max(0.0).ceil() as u32,
        ];
        for k in 0..4 {
            pad[k] = pad[k].max(need[k].min(max_pad[k]));
        }
    }
    pad
}

/// Resolves the cached maximum `El::backdrop_blur` sigma for the current tree and clamps the
/// resulting halo against `avail` and capture size limits.
#[cold]
#[inline(never)]
pub(super) fn backdrop_blur_crop_pad_cold(
    core: &mut RuntimeCore,
    size: (u32, u32),
    scale: f32,
    avail: [u32; 4],
) -> [u32; 4] {
    let key = (core.tree.build_gen, core.tree.nodes_gen(), core.tree.live_len());
    let max_sigma_pt = match core.paint.isolated_backdrop_blur {
        Some((bg, ng, len, sigma)) if (bg, ng, len) == key => sigma,
        _ => {
            let mut sigma = 0.0_f32;
            for (_, n) in core.tree.walk_nodes() {
                if !n.hidden() && n.vis.backdrop_blur > 0.0 {
                    sigma = sigma.max(n.vis.backdrop_blur);
                }
            }
            core.paint.isolated_backdrop_blur = Some((key.0, key.1, key.2, sigma));
            sigma
        }
    };
    if max_sigma_pt <= 0.0 {
        return [0; 4];
    }
    let reach = ((max_sigma_pt * scale).min(MAX_BACKDROP_SIGMA) * 3.0 + 2.0).ceil() as u32;
    clamp_pad_to_capture_limits(
        size,
        [reach.min(avail[0]), reach.min(avail[1]), reach.min(avail[2]), reach.min(avail[3])],
    )
}

impl ScaledGuard<'_> {
    #[inline(never)]
    pub(super) fn drop_inner(&mut self) {
        if let Some(ratio) = self.isolated_scale_ratio {
            self.core.paint.fast.or_insert().isolated_scale_ratio = Some(ratio);
        } else if let Some(fast) = self.core.paint.fast.get_mut() {
            fast.isolated_scale_ratio = None;
        }
        self.core.instances = std::mem::take(&mut self.instances);
        self.core.paint.selection_rect_indices = std::mem::take(&mut self.selection_rect_indices);
        self.core.surfaces = std::mem::take(&mut self.surfaces);
        self.core.marks = std::mem::take(&mut self.marks);
        if self.text_quads_swapped {
            std::mem::swap(&mut self.core.paint.text_quads, &mut self.core.paint.isolated_text_quads);
        }
        self.core.paint.text_rows = std::mem::take(&mut self.text_rows);
        if let Some(pending) = self.pending_shape_slot.take() {
            self.core.paint.fast.or_insert().pending_shape_slot = Some(pending);
        } else if let Some(fast) = self.core.paint.fast.get_mut() {
            fast.pending_shape_slot = None;
        }
        self.core.paint.node_image = self.node_image;
        self.core.paint.cache_pixels = std::mem::take(&mut self.cache_pixels);
        self.core.paint.caret_blink_seen = self.caret_blink_seen;
        self.core.paint.in_paint_build.set(self.in_paint_build);
        self.core.paint.gpu_caret_blink = self.gpu_caret_blink;
        self.core.paint.caret_blink_wake_due = self.caret_blink_wake_due;
        if let Some(scroll) = self.input_scroll.take() {
            self.core.edit.input_scroll = scroll;
        }
        if let Some(stuck) = self.stuck.take() {
            self.core.scroll.stuck = stuck;
        }
        if let Some(sticky_frame) = self.sticky_frame.take() {
            self.core.scroll.sticky_frame = sticky_frame;
        }
        self.core.paint.inh_clips.truncate(self.side_lens.0);
        self.core.paint.inh_cold.truncate(self.side_lens.1);
        self.core.paint.inh_mods.truncate(self.side_lens.2);
        self.core.paint.turn_scratch.truncate(self.side_lens.3);
        if self.inh_scratch_swapped {
            std::mem::swap(&mut self.core.paint.inh_scratch, &mut self.core.paint.isolated_inh_scratch);
        }
        if let Some(nodes) = self.nodes.as_mut() {
            restore_node_scratch(&mut self.core.paint, nodes);
        }
        if self.switched_smoothing {
            let (prev_req, prev_lcd, prev_lcd_wanted) = self.smoothing;
            self.core.text.set_font_smoothing(prev_req);
            self.core.text.atlas.lcd = prev_lcd;
            self.core.text.atlas.lcd_wanted = prev_lcd_wanted;
        }
    }
}

/// Clones the live grayscale frame's paint streams directly when `paint_at_scale` matches `env.scale`.
#[cold]
#[inline(never)]
pub(super) fn clone_same_scale_paint_cold(
    core: &RuntimeCore,
    size: (u32, u32),
    scale: f32,
    out: Option<&mut ScaledPaint>,
) -> Option<ScaledPaint> {
    if let Some(dst) = out {
        dst.instances.clone_from(&core.instances);
        dst.marks.clone_from(&core.marks);
        #[cfg(feature = "media")]
        dst.surfaces.clone_from(&core.surfaces);
        (dst.size, dst.scale, dst.srgb_blend, dst.fade_stops, dst.grayscale_text, dst.backdrop_pad) =
            (size, scale, core.paint.srgb_blend(), core.fade_stops(), true, [0; 4]);
        dst.element_shaders.clone_from(&core.paint.element_shaders);
        dst.layer_masks.clone_from(&core.paint.layer_masks);
        dst.layer_motion_blurs.clone_from(&core.paint.layer_motion_blurs);
        dst.layer_scroll_fade_blurs.clone_from(&core.paint.layer_scroll_fade_blurs);
        dst.layer_drop_shadows.clone_from(&core.paint.layer_drop_shadows);
        dst.layer_render_effects.clone_from(&core.paint.layer_render_effects);
        dst.backdrop_filters.clone_from(&core.paint.backdrop_filters);
        dst.effect_backdrops.clone_from(&core.paint.effect_backdrops);
        return None;
    }
    Some(ScaledPaint::from_parts(ScaledPaintParts {
        instances: core.instances.clone(), marks: core.marks.clone(), surfaces: core.surfaces.clone(),
        element_shaders: core.paint.element_shaders.clone(), layer_masks: core.paint.layer_masks.clone(),
        layer_motion_blurs: core.paint.layer_motion_blurs.clone(),
        layer_scroll_fade_blurs: core.paint.layer_scroll_fade_blurs.clone(),
        layer_drop_shadows: core.paint.layer_drop_shadows.clone(),
        layer_render_effects: core.paint.layer_render_effects.clone(),
        backdrop_filters: core.paint.backdrop_filters.clone(),
        effect_backdrops: core.paint.effect_backdrops.clone(),
        ..core.empty_scaled_paint_parts(size, scale)
    }))
}

/// Clears and returns reusable output buffers after an isolated scaled paint walk fails.
#[cold]
#[inline(never)]
pub(super) fn recover_scaled_walk_err_cold(
    out: Option<&mut ScaledPaint>,
    mut instances: Vec<Instance>,
    mut marks: Vec<u32>,
    surfaces: Vec<crate::render::PaintSurfaceDraw>,
) {
    if let Some(dst) = out {
        instances.clear();
        marks.clear();
        replace_or_clear(&mut dst.instances, instances);
        replace_or_clear(&mut dst.marks, marks);
        #[cfg(feature = "media")]
        {
            let mut surfaces = surfaces;
            surfaces.clear();
            replace_or_clear(&mut dst.surfaces, surfaces);
        }
        #[cfg(not(feature = "media"))]
        drop(surfaces);
    }
}
