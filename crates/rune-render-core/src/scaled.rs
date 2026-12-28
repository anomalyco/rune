//! Owned scale-override paint payload (`ScaledPaint`), effect-slot inspection (`EffectSlot`),
//! offscreen frame preparation, and borrowed GPU subtree readback (`SubtreeCapture`).

use rune_image::pixels::ImageAtlas;
#[cfg(not(target_arch = "wasm32"))]
use rune_image::pixels::Pixels;
#[cfg(feature = "media")]
use rune_image::place::SurfaceDraw;
use rune_paint::atlas::GlyphAtlas;

#[cfg(not(feature = "media"))]
use crate::PaintSurfaceDraw as DefaultScaledSurface;
#[cfg(feature = "media")]
use crate::surface_hooks::DefaultSurface as DefaultScaledSurface;

#[cfg(feature = "media")]
#[doc(hidden)]
pub use rune_image::place::SurfaceRevision as ScaledSurface;

#[cfg(not(feature = "media"))]
#[doc(hidden)]
pub trait ScaledSurface: Clone {}

#[cfg(not(feature = "media"))]
impl<S: Clone> ScaledSurface for S {}

use rune_paint::backdrop_math::{BackdropFilterDraw, EffectBackdropDraw};
use crate::{
    EffectBackdropHook, ElementShaderDraw, Globals, Instance, Kind, LayerDropShadowDraw,
    LayerRenderEffectDraw,
    LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerSpec, NO_CLIP,
    OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer, pack_u64_f32,
};

/// One `El::effect` slot inspected in a laid-out `Instance` stream.
#[non_exhaustive]
#[derive(Clone, Copy, Debug)]
pub struct EffectSlot<'a> {
    /// The slot's position in `Runtime::instances` (matches `EffectSite::index`).
    pub index: u32,
    /// The slot's `KIND_EFFECT` record: `rect`, `radii`, `clip` and `fade`.
    pub instance: &'a Instance,
    /// The slot's `El::effect` tag (`Instance::effect_mark`, matches `EffectSite::mark`).
    pub mark: u32,
    /// The slot's `El::effect_data` payload, bit for bit (matches `EffectSite::data`).
    pub data: [f32; 4],
    /// The slot's device-pixel rectangle `[x, y, width, height]` (`instance.rect`).
    pub rect: [f32; 4],
    /// Device pixels per point at this slot (`instance.params[3]`, matches `EffectSite::scale`).
    pub scale: f32,
    /// Paint opacity this slot's compositor should apply (`0.0..=1.0`, `instance.fill[3]`,
    /// matches `EffectSite::opacity`). Always `1.0` unless `El::effect_applies_opacity(true)`
    /// was set on a self-fading slot.
    pub opacity: f32,
    /// Tangent of the slot's horizontal box slant (`El::slant(radians).tan()`,
    /// `instance.border[2]`, matches `EffectSite::slant`), positive leaning the top edge right
    /// and `0.0` when upright. Pass directly to `sd_slanted` in [`CLIP_WGSL`](crate::CLIP_WGSL).
    pub slant: f32,
    /// Bleed past `rect` in device pixels (`El::effect_bleed`, `instance.params[2]`).
    pub bleed: f32,
    /// Whether the slot requested a backdrop copy (`El::effect_backdrop(true)`).
    pub backdrop: bool,
}

/// Iterates every `El::effect` slot in `instances`, in painter order.
pub fn effect_slots_in(instances: &[Instance]) -> impl Iterator<Item = EffectSlot<'_>> {
    instances
        .iter()
        .enumerate()
        .filter_map(|(index, instance)| {
            let mark = instance.effect_mark()?;
            Some(EffectSlot {
                index: index as u32,
                instance,
                mark,
                data: instance.uv,
                rect: instance.rect,
                scale: instance.params[3],
                opacity: instance.fill[3],
                slant: instance.border[2],
                bleed: instance.params[2],
                backdrop: instance.params[0] != 0.0,
            })
        })
}

/// Owned construction inputs transferred without cloning into [`ScaledPaint::from_parts`].
#[doc(hidden)]
pub struct ScaledPaintParts<S = DefaultScaledSurface> {
    pub instances: Vec<Instance>,
    pub marks: Vec<u32>,
    #[cfg(feature = "media")]
    pub surfaces: Vec<SurfaceDraw<S>>,
    #[cfg(not(feature = "media"))]
    pub surfaces: Vec<S>,
    pub size: (u32, u32),
    pub scale: f32,
    pub srgb_blend: bool,
    pub fade_stops: [f32; 2],
    pub grayscale_text: bool,
    pub element_shaders: Vec<ElementShaderDraw>,
    pub layer_masks: Vec<LayerMaskDraw>,
    pub layer_motion_blurs: Vec<LayerMotionBlurDraw>,
    pub layer_scroll_fade_blurs: Vec<LayerScrollFadeBlurDraw>,
    pub layer_drop_shadows: Vec<LayerDropShadowDraw>,
    pub layer_render_effects: Vec<LayerRenderEffectDraw>,
    pub backdrop_filters: Vec<BackdropFilterDraw>,
    pub effect_backdrops: Vec<EffectBackdropDraw>,
    pub backdrop_pad: [u32; 4],
}

/// Isolated, device-pixel UI paint stream built at an explicit scale factor
/// (`Runtime::paint_at_scale`, `Runtime::paint_rect_at_scale`, `Runtime::paint_subtree_at_scale`,
/// `Frame::paint_at_scale`, `Frame::paint_rect_at_scale`).
///
/// The layout stays in the runtime's existing point geometry (identical line breaks and element
/// bounds) while boxes, borders, radii, shadows, clips, vector icons, shapes, and text glyphs
/// rasterize into the shared atlases at [`Self::scale`]. Subpixel RGB smoothing modes
/// (`ClearType`, `WindfoilRgb`) fall back to their grayscale twins so off-window and tilted
/// 3D-plane textures avoid RGB subpixel fringes.
///
/// Draw directly into an app-owned texture with `Frame::draw_ui_at_scale`,
/// `Frame::draw_ui_rect_at_scale`,
/// `Frame::draw_scaled_range_with`, or [`Renderer::draw_scaled_target_range_with`], or pass
/// [`Self::instances`] and [`Self::size`] to [`Renderer::prepare_scaled`] /
/// [`Renderer::prepare_lists`].
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct ScaledPaint<S = DefaultScaledSurface> {
    /// Balanced device-pixel `Instance` stream (including any layer begin/end markers) for
    /// [`Self::scale`].
    pub instances: Vec<Instance>,
    /// Per-instance compositor marks (`El::mark`), parallel to [`Self::instances`] when
    /// `Runtime::track_marks` is enabled; empty otherwise.
    pub marks: Vec<u32>,
    /// Native video / external surface draws recorded in painter order, with device-pixel rects
    /// at [`Self::scale`].
    #[cfg(feature = "media")]
    pub surfaces: Vec<SurfaceDraw<S>>,
    #[cfg(not(feature = "media"))]
    _surface: std::marker::PhantomData<S>,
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
    #[doc(hidden)]
    pub element_shaders: Vec<ElementShaderDraw>,
    /// Linear-gradient alpha masks attached to `El::mask_linear` layers inside [`Self::instances`].
    #[doc(hidden)]
    pub layer_masks: Vec<LayerMaskDraw>,
    /// Shutter motion-blur draws attached to motion-blurred layers inside [`Self::instances`].
    #[doc(hidden)]
    pub layer_motion_blurs: Vec<LayerMotionBlurDraw>,
    #[doc(hidden)]
    pub layer_scroll_fade_blurs: Vec<LayerScrollFadeBlurDraw>,
    #[doc(hidden)]
    pub layer_drop_shadows: Vec<LayerDropShadowDraw>,
    #[doc(hidden)]
    pub layer_render_effects: Vec<LayerRenderEffectDraw>,
    #[doc(hidden)]
    pub backdrop_filters: Vec<BackdropFilterDraw>,
    #[doc(hidden)]
    pub effect_backdrops: Vec<EffectBackdropDraw>,
    /// Optional `[left, top, right, bottom]` device-pixel halo preserved around a cropped region so
    /// edge-adjacent `El::backdrop_blur` passes sample real outside-crop background pixels.
    #[doc(hidden)]
    pub backdrop_pad: [u32; 4],
}

impl<S> ScaledPaint<S> {
    /// Transfers owned vectors directly into a [`ScaledPaint`] without cloning.
    #[doc(hidden)]
    #[inline]
    pub fn from_parts(parts: ScaledPaintParts<S>) -> Self {
        Self {
            instances: parts.instances,
            marks: parts.marks,
            #[cfg(feature = "media")]
            surfaces: parts.surfaces,
            #[cfg(not(feature = "media"))]
            _surface: std::marker::PhantomData,
            size: parts.size,
            scale: parts.scale,
            srgb_blend: parts.srgb_blend,
            fade_stops: parts.fade_stops,
            grayscale_text: parts.grayscale_text,
            element_shaders: parts.element_shaders,
            layer_masks: parts.layer_masks,
            layer_motion_blurs: parts.layer_motion_blurs,
            layer_scroll_fade_blurs: parts.layer_scroll_fade_blurs,
            layer_drop_shadows: parts.layer_drop_shadows,
            layer_render_effects: parts.layer_render_effects,
            backdrop_filters: parts.backdrop_filters,
            effect_backdrops: parts.effect_backdrops,
            backdrop_pad: parts.backdrop_pad,
        }
    }

    fn shifted_for_pad(&self, pad: [u32; 4], padded_size: (u32, u32)) -> Self
    where
        S: Clone,
    {
        let (dx, dy) = (pad[0] as f32, pad[1] as f32);
        let mut out = self.clone();
        out.size = padded_size;
        out.backdrop_pad = [0; 4];
        #[cfg(feature = "media")]
        for surf in &mut out.surfaces {
            surf.rect[0] += dx;
            surf.rect[1] += dy;
            for (edge, d) in surf.clip.iter_mut().zip([dx, dy, dx, dy]) {
                if edge.is_finite() {
                    *edge += d;
                }
            }
        }
        shift_paint_draws(
            &mut PaintDrawsMut {
                instances: &mut out.instances, element_shaders: &mut out.element_shaders,
                layer_masks: &mut out.layer_masks, layer_motion_blurs: &mut out.layer_motion_blurs,
                layer_scroll_fade_blurs: &mut out.layer_scroll_fade_blurs,
                layer_drop_shadows: &mut out.layer_drop_shadows, layer_render_effects: &mut out.layer_render_effects, effect_backdrops: &mut out.effect_backdrops,
            },
            dx,
            dy,
        );
        out
    }

    /// Full instance range `0..self.instances.len() as u32` for `draw_target_range_with` or
    /// `Frame::draw_scaled_range_with`.
    #[inline]
    pub fn instance_range(&self) -> std::ops::Range<u32> {
        0..self.instances.len() as u32
    }

    /// Iterates every `El::effect` slot in [`Self::instances`], in painter order, with rects and
    /// scales matching [`Self::scale`].
    pub fn effect_slots(&self) -> impl Iterator<Item = EffectSlot<'_>> {
        effect_slots_in(&self.instances)
    }

    /// Finds the first `El::effect` slot in [`Self::instances`] tagged `mark`, in painter order.
    pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> {
        self.effect_slots().find(|slot| slot.mark == mark)
    }
}

mod subtree;

#[doc(hidden)]
pub use rune_paint::SubtreeCapture;
#[doc(hidden)]
pub use subtree::SubtreePaint;

type PrepareSurfaces<'a> =
    Option<&'a mut dyn FnMut(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue)>;

#[derive(Clone, Copy)]
struct PaintSlices<'a> {
    instances: &'a [Instance], size: (u32, u32), srgb_blend: bool, fade_stops: [f32; 2],
    grayscale_text: bool, element_shaders: &'a [ElementShaderDraw], layer_masks: &'a [LayerMaskDraw],
    layer_motion_blurs: &'a [LayerMotionBlurDraw], layer_scroll_fade_blurs: &'a [LayerScrollFadeBlurDraw],
    layer_drop_shadows: &'a [LayerDropShadowDraw], layer_render_effects: &'a [LayerRenderEffectDraw], backdrop_filters: &'a [BackdropFilterDraw],
    effect_backdrops: &'a [EffectBackdropDraw], backdrop_pad: [u32; 4],
}

macro_rules! paint_slices {
    ($src:expr, $gray:expr, $pad:expr) => {
        PaintSlices {
            instances: &$src.instances, size: $src.size, srgb_blend: $src.srgb_blend,
            fade_stops: $src.fade_stops, grayscale_text: $gray,
            element_shaders: &$src.element_shaders, layer_masks: &$src.layer_masks,
            layer_motion_blurs: &$src.layer_motion_blurs,
            layer_scroll_fade_blurs: &$src.layer_scroll_fade_blurs,
            layer_drop_shadows: &$src.layer_drop_shadows, layer_render_effects: &$src.layer_render_effects, backdrop_filters: &$src.backdrop_filters,
            effect_backdrops: &$src.effect_backdrops, backdrop_pad: $pad,
        }
    };
}

impl<'a> PaintSlices<'a> {
    #[inline]
    fn from_subtree<S>(capture: &'a SubtreeCapture<S>) -> Self {
        paint_slices!(capture, true, [0; 4])
    }
}

struct PaintDrawsMut<'a> {
    instances: &'a mut [Instance], element_shaders: &'a mut [ElementShaderDraw],
    layer_masks: &'a mut [LayerMaskDraw], layer_motion_blurs: &'a mut [LayerMotionBlurDraw],
    layer_scroll_fade_blurs: &'a mut [LayerScrollFadeBlurDraw],
    layer_drop_shadows: &'a mut [LayerDropShadowDraw], layer_render_effects: &'a mut [LayerRenderEffectDraw], effect_backdrops: &'a mut [EffectBackdropDraw],
}

struct ScaledDrawTarget<'a> {
    device: &'a rune_gpu::Device, queue: &'a rune_gpu::Queue, encoder: &'a mut rune_gpu::CommandEncoder,
    images: &'a mut ImageAtlas, view: &'a rune_gpu::TextureView, format: rune_gpu::TextureFormat,
    load: rune_gpu::LoadOp<rune_gpu::Color>,
}

#[path = "scaled_pad.rs"]
mod pad;

#[doc(hidden)]
pub use pad::ScaledPadScratch;
use pad::{ScaledPadBindKey, ScaledPadHealth, ScaledPadKey, scaled_pad_health, step_scaled_pad_trim, take_reusable_slot};

struct SavedLayerState {
    srgb_blend: bool, fade_stops: [f32; 2], shaders: Vec<ElementShaderDraw>, masks: Vec<LayerMaskDraw>,
    motion_blurs: Vec<LayerMotionBlurDraw>, scroll_fade_blurs: Vec<LayerScrollFadeBlurDraw>,
    drop_shadows: Vec<LayerDropShadowDraw>, render_effects: Vec<LayerRenderEffectDraw>, backdrop_filters: Vec<BackdropFilterDraw>,
    effect_backdrops: Vec<EffectBackdropDraw>, lcd_frame: bool,
}

#[inline(never)]
fn shift_paint_draws(draws: &mut PaintDrawsMut<'_>, dx: f32, dy: f32) {
    for inst in draws.instances.iter_mut() { inst.translate(dx, dy); }
    macro_rules! shift_draws {
        ($list:expr) => {
            for d in $list.iter_mut() {
                d.translate(dx, dy);
                if let Some(inst) = draws.instances.get_mut(d.layer_instance as usize) {
                    inst.uv = pack_u64_f32(d.state_hash);
                }
            }
        };
    }
    shift_draws!(draws.element_shaders);
    shift_draws!(draws.layer_masks);
    shift_draws!(draws.layer_motion_blurs);
    shift_draws!(draws.layer_scroll_fade_blurs);
    shift_draws!(draws.layer_drop_shadows);
    shift_draws!(draws.layer_render_effects);
    for d in draws.effect_backdrops.iter_mut() { d.translate(dx, dy); }
}

#[inline]
fn is_srgb_byte_source(srgb_blend: bool, format: rune_gpu::TextureFormat) -> bool {
    srgb_blend && matches!(format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm)
}

fn alloc_subtree_target(
    device: &rune_gpu::Device, width: u32, height: u32, format: rune_gpu::TextureFormat,
) -> (rune_staging::OwnedTexture, rune_gpu::TextureView, rune_staging::Readback, rune_gpu::CommandEncoder) {
    let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("subtree capture"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2, format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    }));
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(device, "subtree capture readback", width, height, 4);
    let encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor { label: Some("subtree capture") });
    (texture, view, readback, encoder)
}

impl Renderer {
    /// Uploads a [`ScaledPaint`]'s images, surfaces, element shaders, fade stops, glyph atlas
    /// changes, and instances at `scaled.size` for [`Self::format`].
    ///
    /// Use [`Self::prepare_scaled_for_format`] when targeting a different destination format (for
    /// example an SDR offscreen texture on an HDR renderer or a linear float texture on an sRGB
    /// renderer).
    #[inline]
    pub fn prepare_scaled<S: ScaledSurface>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas, scaled: &ScaledPaint<S>,
    ) {
        self.prepare_scaled_for_format(device, queue, images, atlas, scaled, self.format);
    }

    /// Uploads a [`ScaledPaint`]'s images, surfaces, element shaders, fade stops, glyph atlas
    /// changes, and instances at `scaled.size` for destination `format`.
    ///
    /// When `scaled.grayscale_text` is true (all offscreen scaled repaints), disables dual-source
    /// LCD blending (`lcd_frame = false`) so tilted 3D-plane and off-window textures render crisp
    /// grayscale text without RGB subpixel fringes. Call [`Self::add_format`] first when drawing
    /// into a texture format different from [`Self::format`].
    #[inline]
    pub fn prepare_scaled_for_format<S: ScaledSurface>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas, scaled: &ScaledPaint<S>,
        format: rune_gpu::TextureFormat,
    ) {
        self.upload_images(device, queue, images);
        self.prepare_scaled_surfaces(device, queue, scaled, format);
        let slices = paint_slices!(scaled, scaled.grayscale_text, scaled.backdrop_pad);
        self.prepare_scaled_inner(device, queue, atlas, &slices);
    }

    /// Uploads `scaled`, encodes its isolated layers, and draws `range` into `view` (registering
    /// `format` automatically) using grayscale text blending when `scaled.grayscale_text` is true.
    ///
    /// Restores the renderer's prior `srgb_blend`, `fade_stops`, pending element shaders, and
    /// `lcd_frame`, and invalidates the cached instance diff so a subsequent window-scale draw
    /// (such as `Frame::draw_ui`) on the same `encoder` stays unaffected.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn draw_scaled_target_range_with<S: ScaledSurface>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder, images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas, scaled: &ScaledPaint<S>, view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat, load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>, hook: &mut EffectBackdropHook<'_>,
    ) {
        let slices = paint_slices!(scaled, scaled.grayscale_text, scaled.backdrop_pad);
        let mut target = ScaledDrawTarget { device, queue, encoder, images, view, format, load };
        if let Some(padded_size) = self.padded_backdrop_size(&slices, &range) {
            let padded = scaled.shifted_for_pad(scaled.backdrop_pad, padded_size);
            let padded_slices = paint_slices!(padded, padded.grayscale_text, padded.backdrop_pad);
            self.draw_scaled_padded_inner(
                &mut target, atlas, &slices, &padded_slices, hook,
                &mut |r: &mut Self, d: &rune_gpu::Device, q: &rune_gpu::Queue| {
                    r.prepare_scaled_surfaces(d, q, &padded, format);
                },
            );
            return;
        }
        self.draw_scaled_unpadded_inner(
            &mut target, atlas, &slices, range, hook,
            &mut |r: &mut Self, d: &rune_gpu::Device, q: &rune_gpu::Queue| {
                r.prepare_scaled_surfaces(d, q, scaled, format);
            },
        );
    }

    #[inline]
    fn prepare_scaled_surfaces<S: ScaledSurface>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        scaled: &ScaledPaint<S>, format: rune_gpu::TextureFormat,
    ) {
        #[cfg(feature = "media")]
        if !scaled.surfaces.is_empty() || self.surfaces.is_some() {
            self.prepare_surfaces_for_format_generic(
                device, queue, &scaled.surfaces, scaled.size, format, scaled.srgb_blend, self.uploads.edr_headroom, false,
            );
        }
        #[cfg(not(feature = "media"))]
        let _ = (device, queue, scaled, format);
    }

    fn apply_paint_slices(&mut self, slices: &PaintSlices<'_>) {
        self.set_fade_stops(slices.fade_stops);
        self.set_element_shaders(slices.element_shaders);
        self.set_layer_masks(slices.layer_masks);
        self.set_layer_motion_blurs(slices.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(slices.layer_scroll_fade_blurs);
        self.set_layer_drop_shadows(slices.layer_drop_shadows);
        self.set_layer_render_effects(slices.layer_render_effects);
        self.set_backdrop_filters(slices.backdrop_filters);
        self.set_effect_backdrops(slices.effect_backdrops);
    }

    fn save_layer_state(&mut self) -> SavedLayerState {
        SavedLayerState {
            srgb_blend: self.srgb_blend, fade_stops: self.fade_stops, lcd_frame: self.lcd_frame,
            shaders: std::mem::take(&mut self.layers.pending_shaders),
            masks: std::mem::take(&mut self.layers.pending_masks),
            motion_blurs: std::mem::take(&mut self.layers.pending_motion_blurs),
            scroll_fade_blurs: std::mem::take(&mut self.layers.pending_scroll_fade_blurs),
            drop_shadows: std::mem::take(&mut self.layers.pending_drop_shadows),
            render_effects: std::mem::take(&mut self.layers.pending_render_effects),
            backdrop_filters: std::mem::take(&mut self.layers.pending_backdrop_filters),
            effect_backdrops: std::mem::take(&mut self.layers.effect_backdrops.pending),
        }
    }

    fn restore_layer_state(&mut self, prev: SavedLayerState) {
        self.set_fade_stops(prev.fade_stops);
        self.layers.pending_shaders = prev.shaders;
        self.layers.pending_masks = prev.masks;
        self.layers.pending_motion_blurs = prev.motion_blurs;
        self.layers.pending_scroll_fade_blurs = prev.scroll_fade_blurs;
        self.layers.pending_drop_shadows = prev.drop_shadows;
        self.layers.pending_render_effects = prev.render_effects;
        self.layers.pending_backdrop_filters = prev.backdrop_filters;
        self.layers.effect_backdrops.pending = prev.effect_backdrops;
        self.lcd_frame = prev.lcd_frame;
    }

    #[inline(never)]
    fn prepare_scaled_inner(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas, slices: &PaintSlices<'_>,
    ) {
        self.apply_paint_slices(slices);
        self.prepare_inner_impl(
            device, queue, atlas, slices.instances, slices.size,
            false, false, false, false, !slices.grayscale_text, true,
        );
    }

    fn padded_backdrop_size(&self, slices: &PaintSlices<'_>, range: &std::ops::Range<u32>) -> Option<(u32, u32)> {
        if slices.backdrop_pad == [0; 4] || *range != (0..slices.instances.len() as u32)
            || slices.instances.iter().any(|i| i.kind() == Some(Kind::Effect))
        {
            return None;
        }
        let [pl, pt, pr, pb] = slices.backdrop_pad;
        let (pw, ph) = (slices.size.0.saturating_add(pl).saturating_add(pr), slices.size.1.saturating_add(pt).saturating_add(pb));
        let max_dim = self.max_texture_dim();
        (pw > 0 && ph > 0 && pw <= max_dim && ph <= max_dim).then_some((pw, ph))
    }

    #[inline]
    fn scaled_pad_health_now(&self) -> Option<ScaledPadHealth> {
        self.host_hooks.as_ref().and_then(|h| scaled_pad_health(h.error_gen(), h.is_lost()))
    }

    /// Drops the cached padded-scaled scratch texture and buffers if unused since the last trim.
    #[doc(hidden)]
    #[inline]
    pub fn trim_scaled_pad_scratch(&mut self) {
        let Some(scratch) = self.layers.scaled_pad.as_deref_mut() else { return };
        if step_scaled_pad_trim(&mut scratch.used_since_trim) { self.layers.scaled_pad = None; }
    }

    #[inline(never)]
    fn draw_scaled_padded_inner(
        &mut self, target: &mut ScaledDrawTarget<'_>, atlas: &mut dyn GlyphAtlas,
        slices: &PaintSlices<'_>, padded: &PaintSlices<'_>, hook: &mut EffectBackdropHook<'_>,
        prepare_surfaces: &mut dyn FnMut(&mut Self, &rune_gpu::Device, &rune_gpu::Queue),
    ) {
        let [pl, pt, _, _] = slices.backdrop_pad;
        let (padded_w, padded_h) = padded.size;
        let health = self.scaled_pad_health_now();
        let tex_key = ScaledPadKey { padded_w, padded_h, format: target.format };
        // Take out before rendering so re-entrant draws cannot alias `pad_tex`; drop the full
        // scratch when host hooks are absent, the device is lost, or `error_gen` changed.
        let (mut scratch, reused) = match take_reusable_slot(&mut self.layers.scaled_pad, |s| s.is_healthy_for(health)) {
            Some(mut s) => { s.ensure_texture(target.device, tex_key); (s, true) }
            None => (Box::new(ScaledPadScratch::new(target.device, tex_key, self.globals.size(), health.map_or(0, |h| h.error_gen))), false),
        };
        let (pad_load, dst_load) = match target.load {
            rune_gpu::LoadOp::Clear(c) => (rune_gpu::LoadOp::Clear(c), rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT)),
            other => (rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), other),
        };
        let mut pad_target = ScaledDrawTarget {
            device: target.device, queue: target.queue, encoder: &mut *target.encoder,
            images: &mut *target.images, view: &scratch.pad_view, format: target.format, load: pad_load,
        };
        self.draw_scaled_unpadded_inner(
            &mut pad_target, atlas, padded, 0..padded.instances.len() as u32, hook, prepare_surfaces,
        );
        self.add_format(target.device, target.format);
        // `add_layer_format` is a no-op while `LAYER_EFFECTS_HOOK` is unregistered; the padded
        // backdrop-crop composite below emits `Instance::begin_layer` and can run before any
        // `Kind::Layer` (for example backdrop-blur-only scaled draws or direct `ScaledPaint`
        // callers with non-zero `backdrop_pad`).
        crate::layers_core::fx_hooks::register_layer_isolation();
        self.add_layer_format(target.device, target.format);
        let globals = Globals {
            viewport: [slices.size.0 as f32, slices.size.1 as f32], pad: [0.0; 2],
            flags: [slices.srgb_blend as u8 as f32, 0.0, slices.fade_stops[0], slices.fade_stops[1]],
        };
        let quad = Instance::begin_layer(
            [-(pl as f32), -(pt as f32), padded_w as f32, padded_h as f32], NO_CLIP, LayerSpec::default(),
        );
        let post_health = self.scaled_pad_health_now();
        let force_recreate = reused && !scratch.is_healthy_for(post_health);
        scratch.sync_buffers(target.device, target.queue, self.globals.size(), bytemuck::bytes_of(&globals), bytemuck::bytes_of(&quad), force_recreate);
        let bind_key = ScaledPadBindKey { bind_gen: self.uploads.block_images.bind_gen, layer_bindings: self.layers.bindings };
        if scratch.bind_group.is_none() || scratch.bind_key != bind_key {
            scratch.bind_key = bind_key;
            scratch.bind_group = Some(Self::bind_group(
                target.device, &self.bind_layout, &scratch.blit_globals, &self.spatial_buf,
                self.uber.outlines(), &self.atlas, &scratch.pad_tex, &self.image_sampler, None,
            ));
        }
        // Record the reader before opening the pass (Metal rejects callbacks while a pass is open).
        self.layers.encode_tracker.record_reader(target.encoder, std::sync::Arc::clone(&scratch.buf_sync));
        let mut pass = target.encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("scaled backdrop crop composite"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target.view, depth_slice: None, resolve_target: None,
                ops: rune_gpu::Operations { load: dst_load, store: rune_gpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
        });
        let _ = crate::pass::apply_subrect_viewport(&mut pass, target.view, [slices.size.0, slices.size.1]);
        if let Some(bg) = scratch.bind_group.as_ref() {
            pass.set_pipeline(self.layer_composite_pipeline(target.format));
            pass.set_bind_group(0, bg, &[]);
            pass.set_vertex_buffer(0, scratch.quad_buf.slice(..));
            pass.draw(0..4, 0..1);
        }
        drop(pass);
        if health.is_some() && scratch.is_healthy_for(post_health) {
            scratch.used_since_trim = true;
            self.layers.scaled_pad = Some(scratch);
        }
    }

    #[inline(never)]
    fn draw_scaled_unpadded_inner(
        &mut self, target: &mut ScaledDrawTarget<'_>, atlas: &mut dyn GlyphAtlas,
        slices: &PaintSlices<'_>, range: std::ops::Range<u32>, hook: &mut EffectBackdropHook<'_>,
        prepare_surfaces: &mut dyn FnMut(&mut Self, &rune_gpu::Device, &rune_gpu::Queue),
    ) {
        self.add_format(target.device, target.format);
        let prev = self.save_layer_state();
        let prev_dither = self.uploads.dither;
        self.uploads.dither = prev_dither && crate::layers_core::policy::is_sdr_8bit(target.format);
        self.set_srgb_blend(slices.srgb_blend);
        self.apply_paint_slices(slices);
        self.forget_instances();
        self.upload_images(target.device, target.queue, target.images);
        prepare_surfaces(self, target.device, target.queue);
        let byte_source = is_srgb_byte_source(slices.srgb_blend, target.format);
        self.prepare_inner_impl(
            target.device, target.queue, atlas, slices.instances, slices.size,
            byte_source, false, false, false, !slices.grayscale_text, true,
        );
        if self.layer_stats().targets > 0 { self.add_format(target.device, target.format); }
        self.encode_layers_with_backdrop(target.encoder, hook);
        self.draw_target_range_with(target.encoder, target.view, target.format, target.load, range, hook);
        self.uploads.dither = prev_dither;
        self.set_srgb_blend(prev.srgb_blend);
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces {
            s.set_target_format(self.format);
            s.set_edr_headroom(crate::upload::surfaces::edr_headroom_for_target(
                self.format, self.srgb_blend, self.uploads.edr_headroom,
            ));
        }
        self.restore_layer_state(prev);
        self.forget_instances();
    }

    /// Prepares instances and glyph atlas synchronously for `Offscreen` rendering after caller has
    /// uploaded images/surfaces and set per-frame shader/mask/motion-blur slices.
    #[doc(hidden)]
    pub fn prepare_offscreen_instances(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas, instances: &[Instance], size: (u32, u32),
    ) {
        let byte_source = is_srgb_byte_source(self.srgb_blend, self.format);
        self.uploads.invalidate_ui_baseline();
        let prev_sync = self.layers.sync_element_shaders;
        self.layers.sync_element_shaders = true;
        self.prepare_with_precision(device, queue, atlas, instances, size, byte_source);
        self.layers.sync_element_shaders = prev_sync;
    }

    /// Maximum supported 2D texture side length in device pixels (clamped to at least 1).
    #[doc(hidden)]
    #[inline]
    pub fn max_texture_dim(&self) -> u32 {
        self.max_texture_dim.max(1)
    }

    /// Picks an 8-bit render-target format compatible with `srgb_blend`, preferring the renderer's
    /// own format when it already matches so no extra pipeline is compiled.
    #[doc(hidden)]
    pub fn subtree_target_format(&self, srgb_blend: bool) -> rune_gpu::TextureFormat {
        if srgb_blend {
            match self.format {
                rune_gpu::TextureFormat::Rgba8Unorm | rune_gpu::TextureFormat::Bgra8Unorm => self.format,
                _ => OFFSCREEN_FORMAT,
            }
        } else {
            match self.format {
                rune_gpu::TextureFormat::Rgba8UnormSrgb | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
                    self.format
                }
                _ => OFFSCREEN_FORMAT_LINEAR,
            }
        }
    }

    /// Renders an isolated `SubtreeCapture` into a fresh transparent `target_format` texture,
    /// copies it into a newly allocated `rune_staging::Readback` buffer, and submits on `queue`.
    #[doc(hidden)]
    #[inline]
    pub fn render_subtree_to_readback<S>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas,
        capture: &SubtreeCapture<S>, target_format: rune_gpu::TextureFormat,
    ) -> rune_staging::Readback {
        let slices = PaintSlices::from_subtree(capture);
        self.render_subtree_to_readback_inner(device, queue, images, atlas, &slices, target_format, None)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn render_subtree_to_readback_inner(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas,
        slices: &PaintSlices<'_>, target_format: rune_gpu::TextureFormat,
        prepare_surfaces: PrepareSurfaces<'_>,
    ) -> rune_staging::Readback {
        let max_dim = self.max_texture_dim().max(1);
        let (w, h) = (slices.size.0.clamp(1, max_dim), slices.size.1.clamp(1, max_dim));
        if slices.size.0 == 0 || slices.size.1 == 0 {
            let (texture, view, readback, mut encoder) = alloc_subtree_target(device, w, h, target_format);
            drop(encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("subtree capture clear"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            }));
            readback.copy_from(&mut encoder, &texture);
            queue.submit([encoder.finish()]);
            return readback;
        }
        self.add_format(device, target_format);
        let prev = self.save_layer_state();
        let prev_sync = self.layers.sync_element_shaders;
        self.layers.sync_element_shaders = true;
        let prev_dither = self.uploads.dither;
        self.uploads.dither = prev_dither && crate::layers_core::policy::is_sdr_8bit(target_format);
        self.set_srgb_blend(slices.srgb_blend);
        self.apply_paint_slices(slices);
        self.forget_instances();
        self.upload_images(device, queue, images);
        #[cfg(feature = "media")]
        let saved_surfaces = self.enter_subtree_surfaces(device, queue, prepare_surfaces);
        #[cfg(not(feature = "media"))]
        let _ = prepare_surfaces;
        let byte_source = is_srgb_byte_source(slices.srgb_blend, target_format);
        self.prepare_inner_impl(
            device, queue, atlas, slices.instances, (w, h),
            byte_source, false, false, false, false, false,
        );
        if self.layer_stats().targets > 0 { self.add_format(device, target_format); }
        let (texture, view, readback, mut encoder) = alloc_subtree_target(device, w, h, target_format);
        let _ = self.encode_layers_timed_inner(&mut encoder, None, &mut |_, _| {});
        self.draw_target_range_with(
            &mut encoder, &view, target_format,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), 0..self.count, &mut |_, _| {},
        );
        readback.copy_from(&mut encoder, &texture);
        self.submit(queue, encoder);
        self.uploads.dither = prev_dither;
        self.set_srgb_blend(prev.srgb_blend);
        #[cfg(feature = "media")]
        self.leave_subtree_surfaces(saved_surfaces);
        self.restore_layer_state(prev);
        self.layers.sync_element_shaders = prev_sync;
        self.forget_instances();
        readback
    }

    /// Synchronously renders a prepared [`SubtreeCapture`] on the GPU into straight-alpha sRGB
    /// [`Pixels`].
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub fn capture_prepared_subtree_pixels<S>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas, capture: &SubtreeCapture<S>,
    ) -> Result<Pixels, String> {
        let slices = PaintSlices::from_subtree(capture);
        self.capture_prepared_subtree_pixels_inner(device, queue, images, atlas, &slices, None)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    fn capture_prepared_subtree_pixels_inner(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas, slices: &PaintSlices<'_>,
        prepare_surfaces: PrepareSurfaces<'_>,
    ) -> Result<Pixels, String> {
        let (w, h) = slices.size;
        if w == 0 || h == 0 { return Err("subtree capture has zero size".into()); }
        let max_dim = self.max_texture_dim();
        if w > max_dim || h > max_dim {
            return Err(format!("subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}"));
        }
        let target_format = self.subtree_target_format(slices.srgb_blend);
        let bgra = matches!(target_format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb);
        let srgb_target = target_format.is_srgb();
        let readback = self.render_subtree_to_readback_inner(device, queue, images, atlas, slices, target_format, prepare_surfaces);
        let Some(mut rgba) = readback.try_read(device) else {
            return Err("GPU readback failed or device was lost".into());
        };
        crate::surface_alpha::premul_to_straight_rgba(&mut rgba, bgra, srgb_target);
        let pixels = Pixels::new();
        pixels.set(w, h, rgba);
        Ok(pixels)
    }
}

#[cfg(test)]
#[path = "scaled_tests.rs"]
mod scaled_tests;
