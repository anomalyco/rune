//! Isolated scale-override paint pass for compositor targets (`Runtime::paint_at_scale`,
//! `Runtime::paint_rect_at_scale`, `Runtime::paint_subtree_at_scale`, `Frame::paint_at_scale`,
//! `Frame::paint_rect_at_scale`, `Frame::draw_ui_at_scale`, `Frame::draw_ui_rect_at_scale`).
//!
//! Repaints the live window's UI (or a window-point region or keyed subtree) at an app-chosen device-pixel scale without
//! mutating the runtime's `Env::scale`, layout, instances, marks, surfaces, hit regions,
//! `PaintKeep`, or live text-quad caches. Layout in view points and line breaks stay identical;
//! boxes, borders, radii, shadows, clips, vector icons, shapes, grids, and text glyphs rasterize
//! into the shared atlases at the requested scale. When the window uses a subpixel RGB smoothing
//! mode (`ClearType` or `WindfoilRgb`), scaled repaints temporarily switch to its grayscale twin
//! so off-window and tilted 3D-plane textures avoid RGB subpixel fringes.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::fmt;

#[doc(hidden)] pub mod walk;

use super::subtree::{
    MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, SavedNodeScratch, SubtreeCrop, WalkOrder,
    restore_node_scratch, save_node_scratch,
};
use super::*;

/// Minimum target pixel dimension accepted by `paint_at_scale` / `paint_rect_at_scale` /
/// `paint_subtree_at_scale`.
const MIN_SCALE_DIM: f32 = 1.0;
/// Maximum backdrop-blur standard deviation supported by `rune_render_core::backdrop_blur::SIGMAS`.
const MAX_BACKDROP_SIGMA: f32 = 156.2;

pub use crate::runtime::paint::ScaledPaint;

#[cfg(feature = "media")]
#[doc(hidden)] pub type ScaledPaintParts = rune_render_core::ScaledPaintParts<crate::NativeSurface>;
#[cfg(not(feature = "media"))]
#[doc(hidden)] pub type ScaledPaintParts = rune_render_core::ScaledPaintParts;

/// Returns the grayscale twin for a subpixel RGB `FontSmoothing` mode, or `None` when already
/// grayscale.
#[inline]
fn grayscale_twin(mode: crate::text::FontSmoothing) -> Option<crate::text::FontSmoothing> {
    match mode {
        crate::text::FontSmoothing::WindfoilRgb => Some(crate::text::FontSmoothing::WindfoilChromium),
        crate::text::FontSmoothing::ClearType => Some(crate::text::FontSmoothing::DirectWrite),
        _ => None,
    }
}

/// Validates a requested target `scale` and computes `ratio = scale / base_scale`.
pub(super) fn validate_scale(scale: f32, base_scale: f32) -> Result<f32, String> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(format!("scale must be a finite positive number, got {scale}"));
    }
    if !base_scale.is_finite() || base_scale <= 0.0 {
        return Err(format!("runtime env.scale must be finite and positive, got {base_scale}"));
    }
    let ratio = scale / base_scale;
    if !ratio.is_finite() || ratio <= 0.0 {
        return Err(format!("scale {scale} produces invalid ratio over runtime scale {base_scale}"));
    }
    Ok(ratio)
}

/// Validates target pixel extents against non-zero minimums and capture caps.
fn validate_dims(w_f: f32, h_f: f32, label: fmt::Arguments<'_>) -> Result<(u32, u32), String> {
    if !w_f.is_finite() || !h_f.is_finite() || w_f < MIN_SCALE_DIM || h_f < MIN_SCALE_DIM {
        return Err(format!("{label} has zero pixel size ({w_f}x{h_f})"));
    }
    if w_f > MAX_CAPTURE_DIM as f32 || h_f > MAX_CAPTURE_DIM as f32 {
        return Err(format!("{label} ({w_f:.0}x{h_f:.0}) exceeds max capture dimension {MAX_CAPTURE_DIM}"));
    }
    let (w_px, h_px) = (w_f as u32, h_f as u32);
    if u64::from(w_px).saturating_mul(u64::from(h_px)).saturating_mul(4) > MAX_CAPTURE_BYTES {
        return Err(format!("{label} ({w_px}x{h_px}) exceeds max capture size limit"));
    }
    Ok((w_px, h_px))
}

/// Validates a window-point capture `rect` (`[x, y, width, height]`) at `scale` (device pixels
/// per view point) under UI `zoom`, returning its scaled device-pixel origin and validated target
/// dimensions. Window points convert to view points via `rect / zoom` (matching `Runtime::to_window`).
fn validate_rect(rect: [f32; 4], scale: f32, zoom: f32) -> Result<([f32; 2], (u32, u32)), String> {
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return Err(format!("scaled rect must have finite coordinates, got {rect:?}"));
    }
    if w <= 0.0 || h <= 0.0 {
        return Err(format!("scaled rect must have positive width and height, got {rect:?}"));
    }
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    let (vx, vy, vw, vh) = (x / zoom, y / zoom, w / zoom, h / zoom);
    let size = validate_dims(
        (vw * scale).round(),
        (vh * scale).round(),
        format_args!("scaled rect target"),
    )?;
    let ox = if vx == 0.0 { 0.0 } else { vx * scale };
    let oy = if vy == 0.0 { 0.0 } else { vy * scale };
    let x1 = ox + size.0 as f32;
    let y1 = oy + size.1 as f32;
    if !ox.is_finite() || !oy.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Err(format!("scaled rect {rect:?} at scale {scale} exceeds finite pixel bounds"));
    }
    Ok(([ox, oy], size))
}

/// Clamps per-edge backdrop-blur halo padding so the padded offscreen target stays within
/// `MAX_CAPTURE_DIM` and `MAX_CAPTURE_BYTES`.
fn clamp_pad_to_capture_limits(size: (u32, u32), mut pad: [u32; 4]) -> [u32; 4] {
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

/// Computes the tight per-edge backdrop-blur halo required by emitted `Kind::BackdropBlur` records
/// that touch `[0..size.0, 0..size.1]`, bounded by the `max_pad` walked around the crop.
fn tight_backdrop_pad(instances: &[Instance], size: (u32, u32), max_pad: [u32; 4]) -> [u32; 4] {
    if max_pad == [0; 4] {
        return [0; 4];
    }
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

#[derive(Clone, Copy)]
#[doc(hidden)] pub enum IsolatedScaleMode {
    LiveNative,
    Scaled { target_scale: f32, ratio: f32 },
}

impl IsolatedScaleMode {
    #[inline]
    #[doc(hidden)] pub fn is_live(self) -> bool {
        matches!(self, Self::LiveNative)
    }

    #[inline]
    #[doc(hidden)] pub fn ratio(self) -> Option<f32> {
        match self {
            Self::LiveNative => None,
            Self::Scaled { ratio, .. } => Some(ratio),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn target_scale(self, env_scale: f32) -> f32 {
        match self {
            Self::LiveNative => env_scale,
            Self::Scaled { target_scale, .. } => target_scale,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn base_root_inh(self, inh_mods: &mut Vec<inh::InhMod>, mut root: Inh) -> Inh {
        if let Self::Scaled { ratio, .. } = self {
            let mut m = *inh::resolve_inh_mod(&root, inh_mods);
            m.scale = ratio;
            root.mod_id = inh::store_inh_mod_in(inh_mods, root.mod_id, m);
            root.scale_motion = ScaleMotion::Still;
        }
        root
    }

    #[inline]
    #[doc(hidden)] pub fn resolve_node_scale(
        self,
        n: &Node,
        inherited: crate::el::ScreenScale,
        is_flight: bool,
        pinh: &Inh,
        pinh_scale: f32,
        raw_own_sc: f32,
    ) -> (crate::el::ScreenScale, pose::ScreenFit, f32, f32, ScaleMotion) {
        let units = n.vis.resolve_screen_units(inherited);
        let (motion_in, target_ratio) = match self {
            Self::LiveNative => (pinh.scale_motion, 1.0),
            Self::Scaled { ratio, .. } => (ScaleMotion::Still, ratio),
        };
        let (fit, own_sc, sc, motion) = pose::resolve_screen_scale_at(
            n, units, is_flight, pinh_scale, raw_own_sc, motion_in, ScaleMotion::Still, target_ratio,
        );
        (units, fit, own_sc, sc, motion)
    }

    #[doc(hidden)] pub fn validate_subtree_dims(self, w_f: f32, h_f: f32, key: &str) -> Result<(u32, u32), String> {
        if !self.is_live() {
            return validate_dims(w_f, h_f, format_args!("element {key:?}"));
        }
        if !w_f.is_finite() || !h_f.is_finite() || w_f < MIN_SCALE_DIM || h_f < MIN_SCALE_DIM {
            return Err(format!("element {key:?} has zero size"));
        }
        let (w_px, h_px) = (w_f as u32, h_f as u32);
        if w_px > MAX_CAPTURE_DIM
            || h_px > MAX_CAPTURE_DIM
            || u64::from(w_px).saturating_mul(u64::from(h_px)).saturating_mul(4) > MAX_CAPTURE_BYTES
        {
            return Err(format!("element {key:?} ({w_px}x{h_px}) exceeds capture size limit"));
        }
        Ok((w_px, h_px))
    }
}

#[doc(hidden)] pub enum WalkScope<'a> {
    Window { origin_px: [f32; 2], size: (u32, u32), cull_pad_px: [u32; 4] },
    Subtree { key: &'a str, root_idx: usize, root_pinh: Inh, root_pmod: inh::InhMod, root_pcold: InhCold, crop: Option<SubtreeCrop> },
}

/// Snapshot guard keeping every live-frame paint output, cache, per-node scratch entry, and font
/// smoothing setting untouched across an isolated scaled paint pass (including on early return or
/// unwind).
pub(super) struct ScaledGuard<'a> {
    #[doc(hidden)] pub core: &'a mut RuntimeCore,
    #[doc(hidden)] pub instances: Vec<Instance>,
    selection_rect_indices: Vec<usize>,
    surfaces: Vec<crate::render::PaintSurfaceDraw>,
    #[doc(hidden)] pub marks: Vec<u32>,
    text_quads_swapped: bool,
    inh_scratch_swapped: bool,
    side_lens: (usize, usize, usize, usize),
    pub(super) write_drawn: bool,
    text_rows: HashMap<NodeId, (f32, f32)>,
    pending_shape_slot: Option<super::super::content::shape_patch::PendingShapeSlot>,
    node_image: paint_keep::NodeImage,
    caret_blink_seen: bool,
    in_paint_build: bool,
    gpu_caret_blink: bool,
    caret_blink_wake_due: Option<f64>,
    input_scroll: Option<HashMap<String, f32>>,
    stuck: Option<Vec<[f32; 2]>>,
    #[doc(hidden)] pub nodes: Option<SavedNodeScratch>,
    smoothing: (crate::text::FontSmoothing, bool, bool),
    switched_smoothing: bool,
    isolated_scale_ratio: Option<f32>,
}

pub(super) struct ReusableBuffers {
    instances: Vec<Instance>,
    marks: Vec<u32>,
    surfaces: Vec<crate::render::PaintSurfaceDraw>,
}

impl ReusableBuffers {
    #[inline]
    fn take_from(out: &mut ScaledPaint) -> Self {
        let mut instances = std::mem::take(&mut out.instances);
        instances.clear();
        let mut marks = std::mem::take(&mut out.marks);
        marks.clear();
        #[cfg(feature = "media")]
        let surfaces = {
            let mut s = std::mem::take(&mut out.surfaces);
            s.clear();
            s
        };
        #[cfg(not(feature = "media"))]
        let surfaces = Vec::new();
        Self { instances, marks, surfaces }
    }
}

#[inline]
fn replace_or_clear<T>(dst: &mut Vec<T>, src: Vec<T>) {
    if src.is_empty() && src.capacity() == 0 { dst.clear(); } else { *dst = src; }
}

#[inline]
fn store_scaled_paint_parts(dst: &mut ScaledPaint, parts: ScaledPaintParts) {
    replace_or_clear(&mut dst.instances, parts.instances);
    replace_or_clear(&mut dst.marks, parts.marks);
    #[cfg(feature = "media")] replace_or_clear(&mut dst.surfaces, parts.surfaces);
    #[cfg(not(feature = "media"))] let _ = parts.surfaces;
    (dst.size, dst.scale, dst.srgb_blend, dst.fade_stops, dst.grayscale_text, dst.backdrop_pad) =
        (parts.size, parts.scale, parts.srgb_blend, parts.fade_stops, parts.grayscale_text, parts.backdrop_pad);
    replace_or_clear(&mut dst.element_shaders, parts.element_shaders);
    replace_or_clear(&mut dst.layer_masks, parts.layer_masks);
    replace_or_clear(&mut dst.layer_motion_blurs, parts.layer_motion_blurs);
    replace_or_clear(&mut dst.layer_scroll_fade_blurs, parts.layer_scroll_fade_blurs);
    replace_or_clear(&mut dst.layer_drop_shadows, parts.layer_drop_shadows);
    replace_or_clear(&mut dst.backdrop_filters, parts.backdrop_filters);
    replace_or_clear(&mut dst.effect_backdrops, parts.effect_backdrops);
}

impl<'a> ScaledGuard<'a> {
    pub(super) fn enter(
        core: &'a mut RuntimeCore,
        order: WalkOrder<'_>,
        is_window_scope: bool,
        ratio: f32,
        reserve_cap: usize,
        reuse: Option<ReusableBuffers>,
    ) -> Self {
        // Perform allocating snapshots before mutating `core` so any panic leaves `core` untouched.
        let (mut next_instances, next_marks, next_surfaces) = match reuse {
            Some(bufs) => (bufs.instances, bufs.marks, bufs.surfaces),
            None => (Vec::new(), Vec::new(), Vec::new()),
        };
        if next_instances.capacity() < reserve_cap {
            next_instances.reserve_exact(reserve_cap);
        }
        let has_inputs = !core.edit.input_scroll.is_empty()
            || match core.tree.fresh_input_indices() {
                Some(ix) => !ix.inputs.is_empty(),
                None => (0..order.len()).any(|pos| {
                    let idx = order.at(pos, &core.paint.layer_paint_order);
                    core.tree.nodes[idx].input.is_some()
                }),
            };
        let input_scroll = has_inputs.then(|| core.edit.input_scroll.clone());
        let stuck = core.tree.has_sticky.then(|| core.scroll.stuck.clone());
        let prev_req = core.text.font_smoothing();
        let prev_lcd = core.text.atlas.lcd;
        let prev_lcd_wanted = core.text.atlas.lcd_wanted;
        let side_lens = (
            core.paint.inh_clips.len(),
            core.paint.inh_cold.len(),
            core.paint.inh_mods.len(),
            core.paint.turn_scratch.len(),
        );
        let write_drawn = !is_window_scope
            || core.tree.has_above
            || core.tree.has_raise
            || !core.paint.lifted_anchors.is_empty()
            || !core.motion.grows.is_empty();

        // Construct the RAII guard before swapping caches or mutating per-node scratch / font
        // smoothing so any setup panic still unwinds through `Drop` and restores live state.
        let instances = std::mem::replace(&mut core.instances, next_instances);
        let selection_rect_indices = std::mem::take(&mut core.paint.selection_rect_indices);
        let surfaces = std::mem::replace(&mut core.surfaces, next_surfaces);
        let marks = std::mem::replace(&mut core.marks, next_marks);
        let text_rows = std::mem::take(&mut core.paint.text_rows);
        let pending_shape_slot = core.paint.fast.get_mut().and_then(|fast| fast.pending_shape_slot.take());
        let node_image = std::mem::replace(&mut core.paint.node_image, paint_keep::NodeImage::None);
        let caret_blink_seen = core.paint.caret_blink_seen;
        let in_paint_build = std::mem::replace(&mut core.paint.in_paint_build, false);
        let gpu_caret_blink = core.paint.gpu_caret_blink;
        let caret_blink_wake_due = core.paint.caret_blink_wake_due;
        let isolated_scale_ratio = core.paint.fast.or_insert().isolated_scale_ratio.replace(ratio);
        let mut guard = Self {
            core,
            instances,
            selection_rect_indices,
            surfaces,
            marks,
            text_quads_swapped: false,
            inh_scratch_swapped: false,
            side_lens,
            write_drawn,
            text_rows,
            pending_shape_slot,
            node_image,
            caret_blink_seen,
            in_paint_build,
            gpu_caret_blink,
            caret_blink_wake_due,
            input_scroll,
            stuck,
            nodes: None,
            smoothing: (prev_req, prev_lcd, prev_lcd_wanted),
            switched_smoothing: false,
            isolated_scale_ratio,
        };
        // Swap live `text_quads` with persistent `isolated_text_quads` only after `guard` is live
        // so repeated scaled repaints hit warm grayscale glyph quads and always swap back on drop.
        std::mem::swap(&mut guard.core.paint.text_quads, &mut guard.core.paint.isolated_text_quads);
        guard.text_quads_swapped = true;
        if let Some(text_quads) = guard.core.paint.text_quads.get_mut() {
            text_quads.begin_frame();
        }
        if is_window_scope {
            // Window-scope walks visit every ancestor before its descendants, so swapping
            // `inh_scratch` with `isolated_inh_scratch` isolates inheritance in O(1) without
            // copying per-node entries.
            let n_nodes = guard.core.tree.nodes.len();
            if guard.core.paint.isolated_inh_scratch.len() < n_nodes {
                guard.core.paint.isolated_inh_scratch.resize(n_nodes, Inh::default());
            }
            std::mem::swap(&mut guard.core.paint.inh_scratch, &mut guard.core.paint.isolated_inh_scratch);
            guard.inh_scratch_swapped = true;
            if write_drawn {
                // Anchored/raised walks read scaled `drawn[j]`; save & clear `drawn` only.
                guard.nodes = Some(save_node_scratch(&mut guard.core.paint, order, true, false));
            }
        } else {
            // Subtree-scope walks may read outside-subtree ancestor `inh_scratch` (sticky/anchored),
            // so snapshot only the subtree's `inh_scratch` and `drawn` slots.
            guard.nodes = Some(save_node_scratch(&mut guard.core.paint, order, true, true));
        }
        if let Some(gray) = grayscale_twin(prev_req) {
            guard.switched_smoothing = true;
            guard.core.text.set_font_smoothing(gray);
        } else if prev_lcd || prev_lcd_wanted {
            guard.switched_smoothing = true;
            guard.core.text.atlas.lcd = false;
            guard.core.text.atlas.lcd_wanted = false;
        }
        guard
    }
}

impl Drop for ScaledGuard<'_> {
    fn drop(&mut self) {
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
        self.core.paint.caret_blink_seen = self.caret_blink_seen;
        self.core.paint.in_paint_build = self.in_paint_build;
        self.core.paint.gpu_caret_blink = self.gpu_caret_blink;
        self.core.paint.caret_blink_wake_due = self.caret_blink_wake_due;
        if let Some(scroll) = self.input_scroll.take() {
            self.core.edit.input_scroll = scroll;
        }
        if let Some(stuck) = self.stuck.take() {
            self.core.scroll.stuck = stuck;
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

impl PaintBuildScaledCoreExt for RuntimeCore {
    fn empty_scaled_paint_parts(&self, size: (u32, u32), scale: f32) -> ScaledPaintParts {
        ScaledPaintParts {
            instances: Vec::new(),
            marks: Vec::new(),
            surfaces: Vec::new(),
            size,
            scale,
            srgb_blend: self.paint.srgb_blend(),
            fade_stops: self.fade_stops(),
            grayscale_text: true,
            element_shaders: Vec::new(),
            layer_masks: Vec::new(),
            layer_motion_blurs: Vec::new(),
            layer_scroll_fade_blurs: Vec::new(),
            layer_drop_shadows: Vec::new(),
            backdrop_filters: Vec::new(),
            effect_backdrops: Vec::new(),
            backdrop_pad: [0; 4],
        }
    }

    fn empty_scaled_paint(&self, size: (u32, u32), scale: f32) -> ScaledPaint {
        ScaledPaint::from_parts(self.empty_scaled_paint_parts(size, scale))
    }

    /// Repaints the entire last-built window UI into an isolated [`ScaledPaint`] at `scale`
    /// device pixels per view point without modifying `self.env.scale` or live-frame state.
    fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> {
        paint_at_scale_inner(self, scale, None)
            .map(|res| res.expect("unbuffered paint_at_scale returns Some"))
    }

    fn paint_at_scale_into(&mut self, scale: f32, out: &mut ScaledPaint) -> Result<(), String> {
        paint_at_scale_inner(self, scale, Some(out)).map(|_| ())
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the last-built
    /// window UI into an isolated, origin-translated [`ScaledPaint`] at `scale` device pixels per
    /// view point without modifying `self.env.scale` or live-frame state.
    fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> {
        paint_rect_at_scale_inner(self, rect, scale, None)
            .map(|res| res.expect("unbuffered paint_rect_at_scale returns Some"))
    }

    fn paint_rect_at_scale_into(
        &mut self,
        rect: [f32; 4],
        scale: f32,
        out: &mut ScaledPaint,
    ) -> Result<(), String> {
        paint_rect_at_scale_inner(self, rect, scale, Some(out)).map(|_| ())
    }

    /// Computes a bounded window-clamped halo around `(origin_px, size)` when the tree contains
    /// active `El::backdrop_blur` nodes so outside-crop background contributors survive culling
    /// and blur seamlessly into crop edges.
    fn backdrop_blur_crop_pad(&mut self, origin_px: [f32; 2], size: (u32, u32), scale: f32) -> [u32; 4] {
        if !self.host.backdrop_blur_allowed() {
            return [0; 4];
        }
        let win_w = self.viewport.0 * scale;
        let win_h = self.viewport.1 * scale;
        let avail_l = origin_px[0].max(0.0).floor() as u32;
        let avail_t = origin_px[1].max(0.0).floor() as u32;
        let avail_r = (win_w - (origin_px[0] + size.0 as f32)).max(0.0).ceil() as u32;
        let avail_b = (win_h - (origin_px[1] + size.1 as f32)).max(0.0).ceil() as u32;
        if (avail_l | avail_t | avail_r | avail_b) == 0 {
            return [0; 4];
        }
        let key = (self.tree.build_gen, self.tree.nodes_gen(), self.tree.nodes.len());
        let max_sigma_pt = match self.paint.isolated_backdrop_blur {
            Some((bg, ng, len, sigma)) if (bg, ng, len) == key => sigma,
            _ => {
                let mut sigma = 0.0_f32;
                for n in &self.tree.nodes {
                    if !n.hidden() && n.vis.backdrop_blur > 0.0 {
                        sigma = sigma.max(n.vis.backdrop_blur);
                    }
                }
                self.paint.isolated_backdrop_blur = Some((key.0, key.1, key.2, sigma));
                sigma
            }
        };
        if max_sigma_pt <= 0.0 {
            return [0; 4];
        }
        let reach = ((max_sigma_pt * scale).min(MAX_BACKDROP_SIGMA) * 3.0 + 2.0).ceil() as u32;
        clamp_pad_to_capture_limits(
            size,
            [
                reach.min(avail_l),
                reach.min(avail_t),
                reach.min(avail_r),
                reach.min(avail_b),
            ],
        )
    }

    fn paint_window_region_at_scale(
        &mut self,
        origin_px: [f32; 2],
        size: (u32, u32),
        cull_pad_px: [u32; 4],
        scale: f32,
        ratio: f32,
    ) -> Result<ScaledPaint, String> {
        paint_window_region_at_scale_inner(self, origin_px, size, cull_pad_px, scale, ratio, None)
            .map(|res| res.expect("unbuffered paint_window_region_at_scale returns Some"))
    }

    /// Repaints the mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying live-frame state.
    fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
        }
        let ratio = validate_scale(scale, self.env.scale)?;
        let (root_idx, order, mut root_pinh, mut root_pmod, mut root_pcold) = self.resolve_isolated_subtree(key)?;
        root_pmod.scale *= ratio;
        root_pinh.scale_motion = ScaleMotion::Still;
        (root_pcold.anchor, root_pcold.anchor_to) = ([0.0; 2], [0.0; 2]);

        self.run_scaled_walk(WalkOrder::Subtree(&order), scale, ratio, WalkScope::Subtree { key, root_idx, root_pinh, root_pmod, root_pcold, crop: None })
    }

    fn run_scaled_walk(
        &mut self,
        order: WalkOrder<'_>,
        scale: f32,
        ratio: f32,
        scope: WalkScope<'_>,
    ) -> Result<ScaledPaint, String> {
        run_scaled_walk_inner(self, order, scale, ratio, scope, None)
            .map(|res| res.expect("unbuffered run_scaled_walk returns Some"))
    }
}

fn paint_at_scale_inner(
    core: &mut RuntimeCore,
    scale: f32,
    out: Option<&mut ScaledPaint>,
) -> Result<Option<ScaledPaint>, String> {
    if !core.tree.built {
        return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
    }
    let base_scale = core.env.scale;
    let ratio = validate_scale(scale, base_scale)?;
    let size = validate_dims(
        (core.viewport.0 * scale).round(),
        (core.viewport.1 * scale).round(),
        format_args!("scaled window target"),
    )?;
    // Fast path: when `scale` equals the live runtime scale and the live frame already used
    // grayscale glyph masks, clone its outputs without re-walking the tree or re-rasterizing.
    let already_grayscale = !core.text.atlas.lcd && grayscale_twin(core.text.font_smoothing()).is_none();
    if scale.to_bits() == base_scale.to_bits() && already_grayscale {
        if let Some(dst) = out {
            dst.instances.clone_from(&core.instances);
            dst.marks.clone_from(&core.marks);
            #[cfg(feature = "media")] dst.surfaces.clone_from(&core.surfaces);
            (dst.size, dst.scale, dst.srgb_blend, dst.fade_stops, dst.grayscale_text, dst.backdrop_pad) =
                (size, scale, core.paint.srgb_blend(), core.fade_stops(), true, [0; 4]);
            dst.element_shaders.clone_from(&core.paint.element_shaders);
            dst.layer_masks.clone_from(&core.paint.layer_masks);
            dst.layer_motion_blurs.clone_from(&core.paint.layer_motion_blurs);
            dst.layer_scroll_fade_blurs.clone_from(&core.paint.layer_scroll_fade_blurs);
            dst.layer_drop_shadows.clone_from(&core.paint.layer_drop_shadows);
            dst.backdrop_filters.clone_from(&core.paint.backdrop_filters);
            dst.effect_backdrops.clone_from(&core.paint.effect_backdrops);
            return Ok(None);
        }
        return Ok(Some(ScaledPaint::from_parts(ScaledPaintParts {
            instances: core.instances.clone(), marks: core.marks.clone(), surfaces: core.surfaces.clone(),
            element_shaders: core.paint.element_shaders.clone(), layer_masks: core.paint.layer_masks.clone(),
            layer_motion_blurs: core.paint.layer_motion_blurs.clone(),
            layer_scroll_fade_blurs: core.paint.layer_scroll_fade_blurs.clone(),
            layer_drop_shadows: core.paint.layer_drop_shadows.clone(),
            backdrop_filters: core.paint.backdrop_filters.clone(),
            effect_backdrops: core.paint.effect_backdrops.clone(),
            ..core.empty_scaled_paint_parts(size, scale)
        })));
    }
    paint_window_region_at_scale_inner(core, [0.0; 2], size, [0; 4], scale, ratio, out)
}

fn paint_rect_at_scale_inner(core: &mut RuntimeCore, rect: [f32; 4], scale: f32, out: Option<&mut ScaledPaint>) -> Result<Option<ScaledPaint>, String> {
    if !core.tree.built { return Err("frame has not been built yet; call Runtime::frame before painting at scale".into()); }
    let ratio = validate_scale(scale, core.env.scale)?;
    let (origin_px, size) = validate_rect(rect, scale, core.zoom())?;
    let cull_pad_px = core.backdrop_blur_crop_pad(origin_px, size, scale);
    paint_window_region_at_scale_inner(core, origin_px, size, cull_pad_px, scale, ratio, out)
}

fn paint_window_region_at_scale_inner(
    core: &mut RuntimeCore,
    origin_px: [f32; 2],
    size: (u32, u32),
    cull_pad_px: [u32; 4],
    scale: f32,
    ratio: f32,
    out: Option<&mut ScaledPaint>,
) -> Result<Option<ScaledPaint>, String> {
    let order = if !core.paint.layer_paint_order.is_empty() {
        WalkOrder::Indexed(core.paint.layer_paint_order.len())
    } else {
        WalkOrder::Sequential(core.tree.nodes.len())
    };
    if order.is_empty() {
        let empty = core.empty_scaled_paint_parts(size, scale);
        return if let Some(dst) = out {
            store_scaled_paint_parts(dst, empty);
            Ok(None)
        } else {
            Ok(Some(ScaledPaint::from_parts(empty)))
        };
    }
    run_scaled_walk_inner(core, order, scale, ratio, WalkScope::Window { origin_px, size, cull_pad_px }, out)
}

fn run_scaled_walk_inner(
    core: &mut RuntimeCore,
    order: WalkOrder<'_>,
    scale: f32,
    ratio: f32,
    scope: WalkScope<'_>,
    mut out: Option<&mut ScaledPaint>,
) -> Result<Option<ScaledPaint>, String> {
    let max_pad = match scope {
        WalkScope::Window { cull_pad_px, .. } => cull_pad_px,
        WalkScope::Subtree { .. } => [0; 4],
    };
    let reserve_cap = if core.paint.isolated_instance_cap > 0 {
        core.paint.isolated_instance_cap
    } else if matches!(scope, WalkScope::Window { .. }) {
        core.instances.len()
    } else {
        order.len().saturating_mul(2).min(core.instances.len()).max(16)
    };
    let (srgb_blend, fade_stops) = (core.paint.srgb_blend(), core.fade_stops());
    let mode = IsolatedScaleMode::Scaled { target_scale: scale, ratio };
    let is_window_scope = matches!(scope, WalkScope::Window { .. });
    let reuse = out.as_deref_mut().map(ReusableBuffers::take_from);
    let guard = ScaledGuard::enter(core, order, is_window_scope, ratio, reserve_cap, reuse);
    let write_drawn = guard.write_drawn;
    let walk_res = guard.core.run_isolated_paint_walk(order, mode, scope, write_drawn);
    let mut instances = std::mem::take(&mut guard.core.instances);
    let mut marks = std::mem::take(&mut guard.core.marks);
    let mut surfaces = std::mem::take(&mut guard.core.surfaces);
    drop(guard);
    if !instances.is_empty() {
        core.paint.isolated_instance_cap = instances.len();
    }
    let mut walk_out = match walk_res {
        Ok(walk_out) => walk_out,
        Err(err) => {
            if let Some(dst) = out {
                instances.clear();
                marks.clear();
                replace_or_clear(&mut dst.instances, instances);
                replace_or_clear(&mut dst.marks, marks);
                #[cfg(feature = "media")]
                {
                    surfaces.clear();
                    replace_or_clear(&mut dst.surfaces, surfaces);
                }
            }
            return Err(err);
        }
    };
    walk_out.translate_to_origin(&mut instances, &mut surfaces);
    let backdrop_pad = tight_backdrop_pad(&instances, walk_out.size, max_pad);
    let parts = ScaledPaintParts {
        instances, marks, surfaces, size: walk_out.size, scale, srgb_blend, fade_stops,
        grayscale_text: true, element_shaders: walk_out.element_shaders, layer_masks: walk_out.layer_masks,
        layer_motion_blurs: walk_out.layer_motion_blurs, layer_scroll_fade_blurs: walk_out.layer_scroll_fade_blurs,
        layer_drop_shadows: walk_out.layer_drop_shadows, backdrop_filters: walk_out.backdrop_filters,
        effect_backdrops: walk_out.effect_backdrops, backdrop_pad,
    };
    if let Some(dst) = out {
        store_scaled_paint_parts(dst, parts);
        Ok(None)
    } else {
        Ok(Some(ScaledPaint::from_parts(parts)))
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintBuildScaledCoreExt {
    fn empty_scaled_paint_parts(&self, size: (u32, u32), scale: f32) -> ScaledPaintParts;
    fn empty_scaled_paint(&self, size: (u32, u32), scale: f32) -> ScaledPaint;
    fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String>;
    fn paint_at_scale_into(&mut self, scale: f32, out: &mut ScaledPaint) -> Result<(), String>;
    fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String>;
    fn paint_rect_at_scale_into(&mut self, rect: [f32; 4], scale: f32, out: &mut ScaledPaint) -> Result<(), String>;
    fn backdrop_blur_crop_pad(&mut self, origin_px: [f32; 2], size: (u32, u32), scale: f32) -> [u32; 4];
    fn paint_window_region_at_scale(&mut self, origin_px: [f32; 2], size: (u32, u32), cull_pad_px: [u32; 4], scale: f32, ratio: f32) -> Result<ScaledPaint, String>;
    fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String>;
    fn run_scaled_walk(&mut self, order: WalkOrder<'_>, scale: f32, ratio: f32, scope: WalkScope<'_>) -> Result<ScaledPaint, String>;
}
