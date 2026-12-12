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

use std::fmt;

mod walk;

use super::subtree::{
    MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, SavedNodeScratch, restore_node_scratch, save_node_scratch,
};
use super::*;

/// Minimum target pixel dimension accepted by `paint_at_scale` / `paint_rect_at_scale` /
/// `paint_subtree_at_scale`.
const MIN_SCALE_DIM: f32 = 1.0;

pub use rune_render::ScaledPaint;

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
fn validate_scale(scale: f32, base_scale: f32) -> Result<f32, String> {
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

/// Validates a window-point capture `rect` (`[x, y, width, height]`) at `scale` and returns
/// its scaled device-pixel origin and validated target dimensions.
fn validate_rect(rect: [f32; 4], scale: f32) -> Result<([f32; 2], (u32, u32)), String> {
    let [x, y, w, h] = rect;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
        return Err(format!("scaled rect must have finite coordinates, got {rect:?}"));
    }
    if w <= 0.0 || h <= 0.0 {
        return Err(format!("scaled rect must have positive width and height, got {rect:?}"));
    }
    let size = validate_dims(
        (w * scale).round(),
        (h * scale).round(),
        format_args!("scaled rect target"),
    )?;
    let ox = if x == 0.0 { 0.0 } else { x * scale };
    let oy = if y == 0.0 { 0.0 } else { y * scale };
    let x1 = ox + size.0 as f32;
    let y1 = oy + size.1 as f32;
    if !ox.is_finite() || !oy.is_finite() || !x1.is_finite() || !y1.is_finite() {
        return Err(format!("scaled rect {rect:?} at scale {scale} exceeds finite pixel bounds"));
    }
    Ok(([ox, oy], size))
}

#[derive(Clone, Copy)]
pub(super) enum IsolatedScaleMode {
    LiveNative,
    Scaled { target_scale: f32, ratio: f32 },
}

impl IsolatedScaleMode {
    #[inline]
    pub(super) fn is_live(self) -> bool {
        matches!(self, Self::LiveNative)
    }

    #[inline]
    pub(super) fn ratio(self) -> Option<f32> {
        match self {
            Self::LiveNative => None,
            Self::Scaled { ratio, .. } => Some(ratio),
        }
    }

    #[inline]
    pub(super) fn target_scale(self, env_scale: f32) -> f32 {
        match self {
            Self::LiveNative => env_scale,
            Self::Scaled { target_scale, .. } => target_scale,
        }
    }

    #[inline]
    pub(super) fn base_root_inh(self, mut root: Inh) -> Inh {
        if let Self::Scaled { ratio, .. } = self {
            root.scale = ratio;
            root.scale_motion = ScaleMotion::Still;
        }
        root
    }

    #[inline]
    pub(super) fn resolve_node_scale(
        self,
        n: &Node,
        inherited: crate::el::ScreenScale,
        is_flight: bool,
        pinh: &Inh,
        raw_own_sc: f32,
    ) -> (crate::el::ScreenScale, pose::ScreenFit, f32, f32, ScaleMotion) {
        let units = n.vis.resolve_screen_units(inherited);
        let (motion_in, target_ratio) = match self {
            Self::LiveNative => (pinh.scale_motion, 1.0),
            Self::Scaled { ratio, .. } => (ScaleMotion::Still, ratio),
        };
        let (fit, own_sc, sc, motion) = pose::resolve_screen_scale_at(
            n, units, is_flight, pinh.scale, raw_own_sc, motion_in, ScaleMotion::Still, target_ratio,
        );
        (units, fit, own_sc, sc, motion)
    }

    pub(super) fn validate_subtree_dims(self, w_f: f32, h_f: f32, key: &str) -> Result<(u32, u32), String> {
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

pub(super) enum WalkScope<'a> {
    Window { origin_px: [f32; 2], size: (u32, u32) },
    Subtree { key: &'a str, root_idx: usize, root_pinh: Inh, root_pcold: InhCold },
}

/// Snapshot guard keeping every live-frame paint output, cache, per-node scratch entry, and font
/// smoothing setting untouched across an isolated scaled paint pass (including on early return or
/// unwind).
struct ScaledGuard<'a> {
    core: &'a mut RuntimeCore,
    instances: Vec<Instance>,
    selection_rect_indices: Vec<usize>,
    surfaces: Vec<crate::render::PaintSurfaceDraw>,
    marks: Vec<u32>,
    text_quads: quads::TextQuads,
    text_rows: HashMap<NodeId, (f32, f32)>,
    pending_shape_slot: Option<super::super::content::shape_patch::PendingShapeSlot>,
    caret_pulse: Option<paint_keep::cycle::CaretPulseSlot>,
    node_image: paint_keep::NodeImage,
    caret_blink_seen: bool,
    input_scroll: Option<HashMap<String, f32>>,
    stuck: Option<Vec<[f32; 2]>>,
    nodes: SavedNodeScratch,
    smoothing: (crate::text::FontSmoothing, bool, bool),
    switched_smoothing: bool,
}

impl<'a> ScaledGuard<'a> {
    fn enter(core: &'a mut RuntimeCore, order: &[usize]) -> Self {
        let instances = std::mem::take(&mut core.instances);
        let selection_rect_indices = std::mem::take(&mut core.paint.selection_rect_indices);
        let surfaces = std::mem::take(&mut core.surfaces);
        let marks = std::mem::take(&mut core.marks);
        let text_quads = std::mem::replace(&mut core.paint.text_quads, quads::TextQuads::new());
        let text_rows = std::mem::take(&mut core.paint.text_rows);
        let pending_shape_slot = core.paint.fast.pending_shape_slot.take();
        let caret_pulse = core.paint.keep.cycles.caret_pulse.take();
        let node_image = std::mem::replace(&mut core.paint.node_image, paint_keep::NodeImage::None);
        let caret_blink_seen = core.paint.caret_blink_seen;
        let has_inputs = !core.edit.input_scroll.is_empty()
            || order.iter().any(|&idx| core.tree.nodes[idx].input.is_some());
        let input_scroll = has_inputs.then(|| core.edit.input_scroll.clone());
        let stuck = core.tree.has_sticky.then(|| core.scroll.stuck.clone());
        // Clear `drawn` for nodes about to be painted so forward anchor lookups fall back to
        // scaled layout coordinates instead of mixing unscaled live-frame rects.
        let nodes = save_node_scratch(&mut core.paint, order, true);
        let prev_req = core.text.font_smoothing();
        let prev_lcd = core.text.atlas.lcd;
        let prev_lcd_wanted = core.text.atlas.lcd_wanted;
        let switched_smoothing = if let Some(gray) = grayscale_twin(prev_req) {
            core.text.set_font_smoothing(gray);
            true
        } else if prev_lcd || prev_lcd_wanted {
            core.text.atlas.lcd = false;
            core.text.atlas.lcd_wanted = false;
            true
        } else {
            false
        };
        Self {
            core,
            instances,
            selection_rect_indices,
            surfaces,
            marks,
            text_quads,
            text_rows,
            pending_shape_slot,
            caret_pulse,
            node_image,
            caret_blink_seen,
            input_scroll,
            stuck,
            nodes,
            smoothing: (prev_req, prev_lcd, prev_lcd_wanted),
            switched_smoothing,
        }
    }

}

impl Drop for ScaledGuard<'_> {
    fn drop(&mut self) {
        self.core.instances = std::mem::take(&mut self.instances);
        self.core.paint.selection_rect_indices = std::mem::take(&mut self.selection_rect_indices);
        self.core.surfaces = std::mem::take(&mut self.surfaces);
        self.core.marks = std::mem::take(&mut self.marks);
        self.core.paint.text_quads = std::mem::replace(&mut self.text_quads, quads::TextQuads::new());
        self.core.paint.text_rows = std::mem::take(&mut self.text_rows);
        self.core.paint.fast.pending_shape_slot = self.pending_shape_slot;
        self.core.paint.keep.cycles.caret_pulse = self.caret_pulse.take();
        self.core.paint.node_image = self.node_image;
        self.core.paint.caret_blink_seen = self.caret_blink_seen;
        if let Some(scroll) = self.input_scroll.take() {
            self.core.edit.input_scroll = scroll;
        }
        if let Some(stuck) = self.stuck.take() {
            self.core.scroll.stuck = stuck;
        }
        restore_node_scratch(&mut self.core.paint, &self.nodes);
        if self.switched_smoothing {
            let (prev_req, prev_lcd, prev_lcd_wanted) = self.smoothing;
            self.core.text.set_font_smoothing(prev_req);
            self.core.text.atlas.lcd = prev_lcd;
            self.core.text.atlas.lcd_wanted = prev_lcd_wanted;
        }
    }
}

impl RuntimeCore {
    fn empty_scaled_paint_parts(&self, size: (u32, u32), scale: f32) -> rune_render::ScaledPaintParts {
        rune_render::ScaledPaintParts {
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
        }
    }

    fn empty_scaled_paint(&self, size: (u32, u32), scale: f32) -> ScaledPaint {
        ScaledPaint::from_parts(self.empty_scaled_paint_parts(size, scale))
    }

    /// Repaints the entire last-built window UI into an isolated [`ScaledPaint`] at `scale`
    /// device pixels per view point without modifying `self.env.scale` or live-frame state.
    pub(crate) fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
        }
        let base_scale = self.env.scale;
        let ratio = validate_scale(scale, base_scale)?;
        let size = validate_dims(
            (self.viewport.0 * scale).round(),
            (self.viewport.1 * scale).round(),
            format_args!("scaled window target"),
        )?;

        // Fast path: when `scale` equals the live runtime scale and the live frame already used
        // grayscale glyph masks, clone its outputs without re-walking the tree or re-rasterizing.
        let already_grayscale = !self.text.atlas.lcd && grayscale_twin(self.text.font_smoothing()).is_none();
        if scale.to_bits() == base_scale.to_bits() && already_grayscale {
            return Ok(ScaledPaint::from_parts(rune_render::ScaledPaintParts {
                instances: self.instances.clone(),
                marks: self.marks.clone(),
                surfaces: self.surfaces.clone(),
                element_shaders: self.paint.element_shaders.clone(),
                layer_masks: self.paint.layer_masks.clone(),
                layer_motion_blurs: self.paint.layer_motion_blurs.clone(),
                layer_scroll_fade_blurs: self.paint.layer_scroll_fade_blurs.clone(),
                layer_drop_shadows: self.paint.layer_drop_shadows.clone(),
                backdrop_filters: self.paint.backdrop_filters.clone(),
                ..self.empty_scaled_paint_parts(size, scale)
            }));
        }

        self.paint_window_region_at_scale([0.0; 2], size, scale, ratio)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the last-built
    /// window UI into an isolated, origin-translated [`ScaledPaint`] at `scale` device pixels per
    /// view point without modifying `self.env.scale` or live-frame state.
    pub(crate) fn paint_rect_at_scale(
        &mut self,
        rect: [f32; 4],
        scale: f32,
    ) -> Result<ScaledPaint, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
        }
        let ratio = validate_scale(scale, self.env.scale)?;
        let (origin_px, size) = validate_rect(rect, scale)?;
        self.paint_window_region_at_scale(origin_px, size, scale, ratio)
    }

    fn paint_window_region_at_scale(
        &mut self,
        origin_px: [f32; 2],
        size: (u32, u32),
        scale: f32,
        ratio: f32,
    ) -> Result<ScaledPaint, String> {
        let order: Vec<usize> = if !self.paint.layer_paint_order.is_empty() {
            self.paint.layer_paint_order.iter().map(|&idx| idx as usize).collect()
        } else {
            (0..self.tree.nodes.len()).collect()
        };
        if order.is_empty() {
            return Ok(self.empty_scaled_paint(size, scale));
        }

        self.run_scaled_walk(&order, scale, ratio, WalkScope::Window { origin_px, size })
    }

    /// Repaints the mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying live-frame state.
    pub(crate) fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
        }
        let ratio = validate_scale(scale, self.env.scale)?;
        let (root_idx, order, mut root_pinh, mut root_pcold) = self.resolve_isolated_subtree(key)?;
        root_pinh.scale *= ratio;
        root_pinh.scale_motion = ScaleMotion::Still;
        (root_pcold.anchor, root_pcold.anchor_to) = ([0.0; 2], [0.0; 2]);

        self.run_scaled_walk(&order, scale, ratio, WalkScope::Subtree { key, root_idx, root_pinh, root_pcold })
    }

    fn run_scaled_walk(
        &mut self,
        order: &[usize],
        scale: f32,
        ratio: f32,
        scope: WalkScope<'_>,
    ) -> Result<ScaledPaint, String> {
        let (srgb_blend, fade_stops) = (self.paint.srgb_blend(), self.fade_stops());
        let mode = IsolatedScaleMode::Scaled { target_scale: scale, ratio };
        let guard = ScaledGuard::enter(self, order);
        let walk_res = guard.core.run_isolated_paint_walk(order, mode, scope);
        let mut instances = std::mem::take(&mut guard.core.instances);
        let marks = std::mem::take(&mut guard.core.marks);
        let mut surfaces = std::mem::take(&mut guard.core.surfaces);
        drop(guard);

        let mut out = walk_res?;
        out.translate_to_origin(&mut instances, &mut surfaces);

        Ok(ScaledPaint::from_parts(rune_render::ScaledPaintParts {
            instances,
            marks,
            surfaces,
            size: out.size,
            scale,
            srgb_blend,
            fade_stops,
            grayscale_text: true,
            element_shaders: out.element_shaders,
            layer_masks: out.layer_masks,
            layer_motion_blurs: out.layer_motion_blurs,
            layer_scroll_fade_blurs: out.layer_scroll_fade_blurs,
            layer_drop_shadows: out.layer_drop_shadows,
            backdrop_filters: out.backdrop_filters,
        }))
    }
}

impl<S: 'static> Runtime<S> {
    /// Repaints the entire last-built window UI into an isolated [`ScaledPaint`] at `scale`
    /// device pixels per view point (matching [`Env::new`](crate::Env::new) /
    /// [`Runtime::input_scale`]) without modifying the window's scale, instances, marks, surfaces,
    /// hit regions, `PaintKeep`, or text-quad cache.
    ///
    /// Layout in view points and line breaks stay identical to the live window while boxes,
    /// borders, radii, shadows, vector icons, shapes, grids, and text glyphs are rasterized at
    /// `scale`. Subpixel RGB font smoothing (`ClearType`, `WindfoilRgb`) temporarily uses its
    /// grayscale twin so off-window and tilted 3D-plane textures avoid RGB fringes. When `scale`
    /// equals `self.env.scale` and the live frame already used grayscale glyphs, the live stream
    /// is cloned directly without re-painting.
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, or the
    /// resulting pixel target is empty or exceeds capture limits.
    pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_at_scale(scale)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) of the last-built
    /// window UI into an isolated, origin-translated [`ScaledPaint`] at `scale` device pixels per
    /// view point without modifying the window's scale or live-frame state.
    ///
    /// Unlike [`Self::paint_at_scale`], capture size limits are checked against the cropped
    /// region's pixel size (`(rect[2] * scale, rect[3] * scale)`) rather than the full window,
    /// allowing high-scale macro shots of small regions of large windows. Unlike
    /// [`Self::paint_subtree_at_scale`], ancestor clips, rounded masks, surrounding siblings,
    /// anchored overlays, and backdrop effects are preserved while geometry completely outside
    /// `rect` is culled. The painted stream is translated so `rect`'s top-left sits at `(0, 0)`
    /// within [`ScaledPaint::size`].
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, `rect`
    /// has non-finite coordinates or non-positive size, or the cropped pixel target is empty or
    /// exceeds capture limits.
    pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_rect_at_scale(rect, scale)
    }

    /// Repaints the live mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying the live frame.
    ///
    /// Only the element named `key` and its descendants are painted, translated so the element's
    /// top-left sits at `(0, 0)` within [`ScaledPaint::size`]. Surrounding siblings, ancestor
    /// clips, and overlays outside the subtree are excluded.
    ///
    /// Returns `Err` if no frame has been built yet, `scale` is not finite and positive, `key` is
    /// not mounted, or the resulting pixel target is empty or exceeds capture limits.
    pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        self.core_mut().paint_subtree_at_scale(key, scale)
    }
}

#[cfg(test)]
#[path = "scaled_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "scaled_screen_scale_tests.rs"]
mod screen_scale_tests;
