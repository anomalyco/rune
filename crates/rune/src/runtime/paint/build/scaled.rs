//! Isolated scale-override paint pass for compositor targets (`Runtime::paint_at_scale`,
//! `Runtime::paint_subtree_at_scale`, `Frame::paint_at_scale`, `Frame::draw_ui_at_scale`).
//!
//! Repaints the live window's UI (or a keyed subtree) at an app-chosen device-pixel scale without
//! mutating the runtime's `Env::scale`, layout, instances, marks, surfaces, hit regions,
//! `PaintKeep`, or live text-quad caches. Layout in view points and line breaks stay identical;
//! boxes, borders, radii, shadows, clips, vector icons, shapes, grids, and text glyphs rasterize
//! into the shared atlases at the requested scale. When the window uses a subpixel RGB smoothing
//! mode (`ClearType` or `WindfoilRgb`), scaled repaints temporarily switch to its grayscale twin
//! so off-window and tilted 3D-plane textures avoid RGB subpixel fringes.

use std::ops::{Deref, DerefMut};

mod walk;

use super::subtree::{
    MAX_CAPTURE_BYTES, MAX_CAPTURE_DIM, collect_subtree_order, isolated_root_inh,
    translate_layer_draws,
};
use super::*;

/// Minimum target pixel dimension accepted by `paint_at_scale` / `paint_subtree_at_scale`.
const MIN_SCALE_DIM: f32 = 1.0;

/// Isolated, device-pixel UI paint stream built at an explicit scale factor
/// ([`Runtime::paint_at_scale`], [`Runtime::paint_subtree_at_scale`],
/// [`Frame::paint_at_scale`](crate::Frame::paint_at_scale)).
///
/// The layout stays in the runtime's existing point geometry (identical line breaks and element
/// bounds) while boxes, borders, radii, shadows, clips, vector icons, shapes, and text glyphs
/// rasterize into the shared atlases at [`Self::scale`]. Subpixel RGB smoothing modes
/// (`ClearType`, `WindfoilRgb`) fall back to their grayscale twins so off-window and tilted
/// 3D-plane textures avoid RGB subpixel fringes.
///
/// Draw directly into an app-owned texture with
/// [`Frame::draw_ui_at_scale`](crate::Frame::draw_ui_at_scale),
/// [`Frame::draw_scaled_range_with`](crate::Frame::draw_scaled_range_with), or
/// [`Renderer::draw_scaled_target_range_with`](crate::render::Renderer::draw_scaled_target_range_with),
/// or pass [`Self::instances`] and [`Self::size`] to
/// [`Renderer::prepare_scaled`](crate::render::Renderer::prepare_scaled) /
/// [`Renderer::prepare_lists`](crate::render::Renderer::prepare_lists).
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct ScaledPaint {
    /// Balanced device-pixel `Instance` stream (including any layer begin/end markers) for
    /// [`Self::scale`].
    pub instances: Vec<Instance>,
    /// Per-instance compositor marks (`El::mark`), parallel to [`Self::instances`] when
    /// `Runtime::track_marks` is enabled; empty otherwise.
    pub marks: Vec<u32>,
    /// Native video / external surface draws recorded in painter order, with device-pixel rects
    /// at [`Self::scale`].
    pub surfaces: Vec<crate::native_surface::SurfaceDraw>,
    /// Target size in device pixels (`(width, height)`), at least `(1, 1)`.
    pub size: (u32, u32),
    /// Scale factor (device pixels per view point) this stream was painted at.
    pub scale: f32,
    /// Whether instances carry sRGB-encoded premultiplied colors.
    pub srgb_blend: bool,
    /// Packed explicit scroll-fade stops matching this stream.
    pub fade_stops: [f32; 2],
    /// Whether glyph instances were rasterized as grayscale masks (true for offscreen scaled
    /// repaints, instructing the renderer to set `lcd_frame = false`).
    pub grayscale_text: bool,
    /// Element shader draws attached to `El::shader` layers inside [`Self::instances`].
    pub(crate) element_shaders: Vec<crate::render::ElementShaderDraw>,
    /// Linear-gradient alpha masks attached to `El::mask_linear` layers inside [`Self::instances`].
    pub(crate) layer_masks: Vec<crate::render::LayerMaskDraw>,
    /// Shutter motion-blur draws attached to motion-blurred layers inside [`Self::instances`].
    pub(crate) layer_motion_blurs: Vec<crate::render::LayerMotionBlurDraw>,
    pub(crate) layer_scroll_fade_blurs: Vec<crate::render::LayerScrollFadeBlurDraw>,
}

impl ScaledPaint {
    /// Full instance range `0..self.instances.len() as u32` for `draw_target_range_with` or
    /// `Frame::draw_scaled_range_with`.
    #[inline]
    pub fn instance_range(&self) -> std::ops::Range<u32> {
        0..self.instances.len() as u32
    }

    /// Iterates every `El::effect` slot in [`Self::instances`], in painter order, with rects and
    /// scales matching [`Self::scale`].
    pub fn effect_slots(&self) -> impl Iterator<Item = crate::compose::EffectSlot<'_>> {
        crate::compose::effect_slots_in(&self.instances)
    }

    /// Finds the first `El::effect` slot in [`Self::instances`] tagged `mark`, in painter order.
    pub fn effect_slot(&self, mark: u32) -> Option<crate::compose::EffectSlot<'_>> {
        self.effect_slots().find(|slot| slot.mark == mark)
    }
}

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
fn validate_dims(w_f: f32, h_f: f32, label: &str) -> Result<(u32, u32), String> {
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

enum WalkScope<'a> {
    Window { size: (u32, u32) },
    Subtree { key: &'a str, root_idx: usize, root_pinh: Inh, root_pcold: InhCold },
}

/// Snapshot guard keeping every live-frame paint output, cache, per-node scratch entry, and font
/// smoothing setting untouched across an isolated scaled paint pass (including on early return or
/// unwind).
struct ScaledGuard<'a> {
    core: &'a mut RuntimeCore,
    instances: Vec<Instance>,
    surfaces: Vec<crate::native_surface::SurfaceDraw>,
    marks: Vec<u32>,
    text_quads: quads::TextQuads,
    text_rows: HashMap<NodeId, (f32, f32)>,
    pending_shape_slot: Option<super::super::content::shape_patch::PendingShapeSlot>,
    node_image: paint_keep::NodeImage,
    caret_blink_seen: bool,
    input_scroll: Option<HashMap<String, f32>>,
    stuck: Option<Vec<[f32; 2]>>,
    nodes: Vec<(usize, Inh, [f32; 4], f32, bool)>,
    smoothing: (crate::text::FontSmoothing, bool, bool),
    switched_smoothing: bool,
}

impl<'a> ScaledGuard<'a> {
    fn enter(core: &'a mut RuntimeCore, order: &[usize]) -> Self {
        let instances = std::mem::take(&mut core.instances);
        let surfaces = std::mem::take(&mut core.surfaces);
        let marks = std::mem::take(&mut core.marks);
        let text_quads = std::mem::replace(&mut core.paint.text_quads, quads::TextQuads::new());
        let text_rows = std::mem::take(&mut core.paint.text_rows);
        let pending_shape_slot = core.paint.fast.pending_shape_slot.take();
        let node_image = std::mem::replace(&mut core.paint.node_image, paint_keep::NodeImage::None);
        let caret_blink_seen = core.paint.caret_blink_seen;
        let has_inputs = !core.edit.input_scroll.is_empty()
            || order.iter().any(|&idx| core.tree.nodes[idx].input.is_some());
        let input_scroll = has_inputs.then(|| core.edit.input_scroll.clone());
        let stuck = core.tree.has_sticky.then(|| core.scroll.stuck.clone());
        let mut nodes = Vec::with_capacity(order.len());
        for &idx in order {
            nodes.push((
                idx,
                core.paint.inh_scratch[idx],
                core.paint.drawn[idx],
                core.paint.drawn_scale[idx],
                core.paint.seen[idx],
            ));
            // Clear `drawn` for nodes about to be painted so forward anchor lookups fall back to
            // scaled layout coordinates instead of mixing unscaled live-frame rects.
            core.paint.drawn[idx] = [0.0; 4];
        }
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
            surfaces,
            marks,
            text_quads,
            text_rows,
            pending_shape_slot,
            node_image,
            caret_blink_seen,
            input_scroll,
            stuck,
            nodes,
            smoothing: (prev_req, prev_lcd, prev_lcd_wanted),
            switched_smoothing,
        }
    }

    fn take_outputs(&mut self) -> (Vec<Instance>, Vec<u32>, Vec<crate::native_surface::SurfaceDraw>) {
        (
            std::mem::take(&mut self.core.instances),
            std::mem::take(&mut self.core.marks),
            std::mem::take(&mut self.core.surfaces),
        )
    }
}

impl Deref for ScaledGuard<'_> {
    type Target = RuntimeCore;
    #[inline]
    fn deref(&self) -> &RuntimeCore {
        self.core
    }
}

impl DerefMut for ScaledGuard<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut RuntimeCore {
        self.core
    }
}

impl Drop for ScaledGuard<'_> {
    fn drop(&mut self) {
        self.core.instances = std::mem::take(&mut self.instances);
        self.core.surfaces = std::mem::take(&mut self.surfaces);
        self.core.marks = std::mem::take(&mut self.marks);
        self.core.paint.text_quads = std::mem::replace(&mut self.text_quads, quads::TextQuads::new());
        self.core.paint.text_rows = std::mem::take(&mut self.text_rows);
        self.core.paint.fast.pending_shape_slot = self.pending_shape_slot;
        self.core.paint.node_image = self.node_image;
        self.core.paint.caret_blink_seen = self.caret_blink_seen;
        if let Some(scroll) = self.input_scroll.take() {
            self.core.edit.input_scroll = scroll;
        }
        if let Some(stuck) = self.stuck.take() {
            self.core.scroll.stuck = stuck;
        }
        for &(idx, inh, drawn, drawn_scale, seen) in &self.nodes {
            (
                self.core.paint.inh_scratch[idx],
                self.core.paint.drawn[idx],
                self.core.paint.drawn_scale[idx],
                self.core.paint.seen[idx],
            ) = (inh, drawn, drawn_scale, seen);
        }
        if self.switched_smoothing {
            let (prev_req, prev_lcd, prev_lcd_wanted) = self.smoothing;
            self.core.text.set_font_smoothing(prev_req);
            self.core.text.atlas.lcd = prev_lcd;
            self.core.text.atlas.lcd_wanted = prev_lcd_wanted;
        }
    }
}

impl RuntimeCore {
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
            "scaled window target",
        )?;

        // Fast path: when `scale` equals the live runtime scale and the live frame already used
        // grayscale glyph masks, clone its outputs without re-walking the tree or re-rasterizing.
        let already_grayscale = !self.text.atlas.lcd && grayscale_twin(self.text.font_smoothing()).is_none();
        if scale.to_bits() == base_scale.to_bits() && already_grayscale {
            return Ok(ScaledPaint {
                instances: self.instances.clone(),
                marks: self.marks.clone(),
                surfaces: self.surfaces.clone(),
                size,
                scale,
                srgb_blend: self.paint.srgb_blend(),
                fade_stops: self.fade_stops(),
                grayscale_text: true,
                element_shaders: self.paint.element_shaders.clone(),
                layer_masks: self.paint.layer_masks.clone(),
                layer_motion_blurs: self.paint.layer_motion_blurs.clone(),
                layer_scroll_fade_blurs: self.paint.layer_scroll_fade_blurs.clone(),
            });
        }

        let order: Vec<usize> = if !self.paint.layer_paint_order.is_empty() {
            self.paint.layer_paint_order.clone()
        } else {
            (0..self.tree.nodes.len()).collect()
        };
        if order.is_empty() {
            return Ok(ScaledPaint {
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
            });
        }

        self.run_scaled_walk(&order, scale, ratio, WalkScope::Window { size })
    }

    /// Repaints the mounted element subtree named `key` into an isolated, origin-translated
    /// [`ScaledPaint`] at `scale` device pixels per view point without modifying live-frame state.
    pub(crate) fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        if !self.tree.built {
            return Err("frame has not been built yet; call Runtime::frame before painting at scale".into());
        }
        let base_scale = self.env.scale;
        let ratio = validate_scale(scale, base_scale)?;
        let Some(root_idx) = self.live_named(None, key) else {
            return Err(format!("no mounted element with key {key:?}"));
        };
        let order = collect_subtree_order(&self.tree.nodes, &self.paint.layer_paint_order, root_idx);
        if order.is_empty() {
            return Err(format!("no mounted element with key {key:?}"));
        }
        let (mut root_pinh, mut root_pcold) = isolated_root_inh(self, root_idx);
        root_pinh.scale *= ratio;
        root_pinh.scale_motion = ScaleMotion::Still;
        root_pcold.anchor = [0.0; 2];
        root_pcold.anchor_to = [0.0; 2];

        self.run_scaled_walk(&order, scale, ratio, WalkScope::Subtree { key, root_idx, root_pinh, root_pcold })
    }

    fn run_scaled_walk(
        &mut self,
        order: &[usize],
        scale: f32,
        ratio: f32,
        scope: WalkScope<'_>,
    ) -> Result<ScaledPaint, String> {
        let srgb_blend = self.paint.srgb_blend();
        let fade_stops = self.fade_stops();
        let off_mode = if self.paint.passive_shape_mode == crate::el::PassiveShapeMode::Hold {
            crate::el::PassiveShapeMode::Hold
        } else {
            crate::el::PassiveShapeMode::Peek
        };

        let mut guard = ScaledGuard::enter(self, order);
        let (walk_res, mut element_shaders, mut layer_masks, mut layer_motion_blurs, mut layer_scroll_fade_blurs) = RuntimeCore::with_passive_shape_mode_in(&mut *guard, |rt| rt, off_mode, |rt| {
            let shader_base = rt.paint.element_shaders.len();
            let mask_base = rt.paint.layer_masks.len();
            let mb_base = rt.paint.layer_motion_blurs.len();
            let sfb_base = rt.paint.layer_scroll_fade_blurs.len();
            let mut carry = rt.carry_paint(false);
            let res = carry.paint_scaled_nodes(order, scale, ratio, scope);
            let (shaders, masks, motion_blurs, sfb) = if res.is_ok() {
                (
                    carry.paint.element_shaders.split_off(shader_base),
                    carry.paint.layer_masks.split_off(mask_base),
                    carry.paint.layer_motion_blurs.split_off(mb_base),
                    carry.paint.layer_scroll_fade_blurs.split_off(sfb_base),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new(), Vec::new())
            };
            (res, shaders, masks, motion_blurs, sfb)
        });
        let (mut instances, marks, mut surfaces) = guard.take_outputs();
        drop(guard);

        let (origin_px, size) = walk_res?;
        if origin_px != [0.0, 0.0] {
            for inst in &mut instances {
                inst.translate(-origin_px[0], -origin_px[1]);
            }
            for surf in &mut surfaces {
                surf.rect[0] -= origin_px[0];
                surf.rect[1] -= origin_px[1];
                if surf.clip[0].is_finite() { surf.clip[0] -= origin_px[0]; }
                if surf.clip[1].is_finite() { surf.clip[1] -= origin_px[1]; }
                if surf.clip[2].is_finite() { surf.clip[2] -= origin_px[0]; }
                if surf.clip[3].is_finite() { surf.clip[3] -= origin_px[1]; }
            }
            translate_layer_draws(
                &mut instances,
                &mut element_shaders,
                &mut layer_masks,
                &mut layer_motion_blurs,
                &mut layer_scroll_fade_blurs,
                -origin_px[0],
                -origin_px[1],
            );
        }

        Ok(ScaledPaint {
            instances,
            marks,
            surfaces,
            size,
            scale,
            srgb_blend,
            fade_stops,
            grayscale_text: true,
            element_shaders,
            layer_masks,
            layer_motion_blurs,
            layer_scroll_fade_blurs,
        })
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
