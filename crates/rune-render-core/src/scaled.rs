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
        for inst in &mut out.instances {
            inst.translate(dx, dy);
        }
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
        macro_rules! shift_draws {
            ($draws:expr) => {
                for d in &mut $draws {
                    d.translate(dx, dy);
                    if let Some(inst) = out.instances.get_mut(d.layer_instance as usize) {
                        inst.uv = pack_u64_f32(d.state_hash);
                    }
                }
            };
        }
        shift_draws!(out.element_shaders);
        shift_draws!(out.layer_masks);
        shift_draws!(out.layer_motion_blurs);
        shift_draws!(out.layer_scroll_fade_blurs);
        shift_draws!(out.layer_drop_shadows);
        for d in &mut out.effect_backdrops {
            d.translate(dx, dy);
        }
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

#[doc(hidden)]
pub use rune_paint::SubtreeCapture;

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
    pub fn prepare_scaled_for_format<S: ScaledSurface>(
        &mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue,
        images: &mut ImageAtlas, atlas: &mut dyn GlyphAtlas, scaled: &ScaledPaint<S>,
        format: rune_gpu::TextureFormat,
    ) {
        self.upload_images(device, queue, images);
        #[cfg(feature = "media")]
        if !scaled.surfaces.is_empty() || self.surfaces.is_some() {
            self.prepare_surfaces_for_format_generic(
                device, queue, &scaled.surfaces, scaled.size, format, scaled.srgb_blend, self.uploads.edr_headroom,
            );
        }
        #[cfg(not(feature = "media"))]
        let _ = format;
        self.set_fade_stops(scaled.fade_stops);
        self.set_element_shaders(&scaled.element_shaders);
        self.set_layer_masks(&scaled.layer_masks);
        self.set_layer_motion_blurs(&scaled.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&scaled.layer_scroll_fade_blurs);
        self.set_layer_drop_shadows(&scaled.layer_drop_shadows);
        self.set_backdrop_filters(&scaled.backdrop_filters);
        self.set_effect_backdrops(&scaled.effect_backdrops);
        self.register_direct_prepare_hooks(&scaled.instances);
        self.prepare_inner_impl(
            device,
            queue,
            atlas,
            &scaled.instances,
            scaled.size,
            false,
            false,
            false,
            false,
            !scaled.grayscale_text,
        );
    }

    /// Uploads `scaled`, encodes its isolated layers, and draws `range` into `view` (registering
    /// `format` automatically) using grayscale text blending when `scaled.grayscale_text` is true.
    ///
    /// Restores the renderer's prior `srgb_blend`, `fade_stops`, pending element shaders, and
    /// `lcd_frame`, and invalidates the cached instance diff so a subsequent window-scale draw
    /// (such as `Frame::draw_ui`) on the same `encoder` stays unaffected.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_scaled_target_range_with<S: ScaledSurface>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas,
        scaled: &ScaledPaint<S>,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        if scaled.backdrop_pad != [0; 4]
            && range == scaled.instance_range()
            && !scaled.instances.iter().any(|i| i.kind() == Some(Kind::Effect))
        {
            let [pl, pt, pr, pb] = scaled.backdrop_pad;
            let padded_w = scaled.size.0.saturating_add(pl).saturating_add(pr);
            let padded_h = scaled.size.1.saturating_add(pt).saturating_add(pb);
            let max_dim = self.max_texture_dim();
            if padded_w > 0 && padded_h > 0 && padded_w <= max_dim && padded_h <= max_dim {
                let padded = scaled.shifted_for_pad(scaled.backdrop_pad, (padded_w, padded_h));
                let pad_tex = device.create_texture(&rune_gpu::TextureDescriptor {
                    label: Some("scaled backdrop pad"),
                    size: rune_gpu::Extent3d {
                        width: padded_w,
                        height: padded_h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: rune_gpu::TextureDimension::D2,
                    format,
                    usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                        | rune_gpu::TextureUsages::COPY_SRC
                        | rune_gpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                });
                let pad_view = pad_tex.create_view(&rune_gpu::TextureViewDescriptor::default());
                let (pad_load, dst_load) = match load {
                    rune_gpu::LoadOp::Clear(c) => (
                        rune_gpu::LoadOp::Clear(c),
                        rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    ),
                    other => (rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), other),
                };
                let padded_range = padded.instance_range();
                self.draw_scaled_target_range_with(
                    device,
                    queue,
                    encoder,
                    images,
                    atlas,
                    &padded,
                    &pad_view,
                    format,
                    pad_load,
                    padded_range,
                    hook,
                );
                self.add_format(device, format);
                // `add_layer_format` is a no-op while `LAYER_EFFECTS_HOOK` is unregistered; the
                // padded backdrop-crop composite below emits `Instance::begin_layer` and can run
                // before any `Kind::Layer` (for example backdrop-blur-only scaled draws or direct
                // `ScaledPaint` callers with non-zero `backdrop_pad`).
                crate::layers_core::fx_hooks::register_layer_isolation();
                self.add_layer_format(device, format);
                // Match `Renderer::globals` sizing (`globals_target_offset + 16`) so
                // `Self::bind_group(..., None)` binds the trailing 16-byte fallback slot at
                // `blit_globals.size() - 16` with proper uniform-buffer offset alignment.
                let blit_globals = device.create_buffer(&rune_gpu::BufferDescriptor {
                    label: Some("scaled backdrop blit globals"),
                    size: self.globals.size(),
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let globals = Globals {
                    viewport: [scaled.size.0 as f32, scaled.size.1 as f32],
                    pad: [0.0; 2],
                    flags: [
                        scaled.srgb_blend as u8 as f32,
                        0.0,
                        scaled.fade_stops[0],
                        scaled.fade_stops[1],
                    ],
                };
                queue.write_buffer(&blit_globals, 0, bytemuck::bytes_of(&globals));
                let fallback_offset = crate::upload::globals_fallback_offset(blit_globals.size());
                queue.write_buffer(&blit_globals, fallback_offset, &crate::upload::ZERO_PROJECTION);
                let quad_buf = device.create_buffer(&rune_gpu::BufferDescriptor {
                    label: Some("scaled backdrop blit quad"),
                    size: std::mem::size_of::<Instance>() as u64,
                    usage: rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                let quad = Instance::begin_layer(
                    [-(pl as f32), -(pt as f32), padded_w as f32, padded_h as f32],
                    NO_CLIP,
                    LayerSpec::default(),
                );
                queue.write_buffer(&quad_buf, 0, bytemuck::bytes_of(&quad));
                let bg = Self::bind_group(
                    device,
                    &self.bind_layout,
                    &blit_globals,
                    self.uber.outlines(),
                    &self.atlas,
                    &pad_tex,
                    &self.image_sampler,
                    None,
                );
                let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                    label: Some("scaled backdrop crop composite"),
                    color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: rune_gpu::Operations { load: dst_load, store: rune_gpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                let _ = crate::pass::apply_subrect_viewport(
                    &mut pass,
                    view,
                    [scaled.size.0, scaled.size.1],
                );
                pass.set_pipeline(self.layer_composite_pipeline(format));
                pass.set_bind_group(0, &bg, &[]);
                pass.set_vertex_buffer(0, quad_buf.slice(..));
                pass.draw(0..4, 0..1);
                return;
            }
        }
        self.add_format(device, format);
        let prev_srgb = self.srgb_blend;
        let prev_fade_stops = self.fade_stops;
        let prev_shaders = std::mem::take(&mut self.layers.pending_shaders);
        let prev_masks = std::mem::take(&mut self.layers.pending_masks);
        let prev_motion_blurs = std::mem::take(&mut self.layers.pending_motion_blurs);
        let prev_scroll_fade_blurs = std::mem::take(&mut self.layers.pending_scroll_fade_blurs);
        let prev_drop_shadows = std::mem::take(&mut self.layers.pending_drop_shadows);
        let prev_backdrop_filters = std::mem::take(&mut self.layers.pending_backdrop_filters);
        let prev_effect_backdrops = std::mem::take(&mut self.layers.effect_backdrops.pending);
        let prev_lcd = self.lcd_frame;

        self.set_srgb_blend(scaled.srgb_blend);
        self.set_fade_stops(scaled.fade_stops);
        self.set_element_shaders(&scaled.element_shaders);
        self.set_layer_masks(&scaled.layer_masks);
        self.set_layer_motion_blurs(&scaled.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&scaled.layer_scroll_fade_blurs);
        self.set_layer_drop_shadows(&scaled.layer_drop_shadows);
        self.set_backdrop_filters(&scaled.backdrop_filters);
        self.set_effect_backdrops(&scaled.effect_backdrops);
        self.forget_instances();
        self.upload_images(device, queue, images);
        #[cfg(feature = "media")]
        if !scaled.surfaces.is_empty() || self.surfaces.is_some() {
            self.prepare_surfaces_for_format_generic(
                device, queue, &scaled.surfaces, scaled.size, format, scaled.srgb_blend, self.uploads.edr_headroom,
            );
        }
        let byte_source = scaled.srgb_blend
            && matches!(
                format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
        self.register_direct_prepare_hooks(&scaled.instances);
        self.prepare_inner_impl(
            device,
            queue,
            atlas,
            &scaled.instances,
            scaled.size,
            byte_source,
            false,
            false,
            false,
            !scaled.grayscale_text,
        );
        if self.layer_stats().targets > 0 {
            self.add_format(device, format);
        }
        self.encode_layers_with_backdrop(encoder, hook);
        self.draw_target_range_with(encoder, view, format, load, range, hook);

        self.set_srgb_blend(prev_srgb);
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces {
            s.set_target_format(self.format);
            s.set_edr_headroom(crate::upload::surfaces::edr_headroom_for_target(
                self.format,
                self.srgb_blend,
                self.uploads.edr_headroom,
            ));
        }
        self.set_fade_stops(prev_fade_stops);
        self.layers.pending_shaders = prev_shaders;
        self.layers.pending_masks = prev_masks;
        self.layers.pending_motion_blurs = prev_motion_blurs;
        self.layers.pending_scroll_fade_blurs = prev_scroll_fade_blurs;
        self.layers.pending_drop_shadows = prev_drop_shadows;
        self.layers.pending_backdrop_filters = prev_backdrop_filters;
        self.layers.effect_backdrops.pending = prev_effect_backdrops;
        self.lcd_frame = prev_lcd;
        self.forget_instances();
    }

    /// Prepares instances and glyph atlas synchronously for `Offscreen` rendering after caller has
    /// uploaded images/surfaces and set per-frame shader/mask/motion-blur slices.
    #[doc(hidden)]
    pub fn prepare_offscreen_instances(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        atlas: &mut dyn GlyphAtlas,
        instances: &[Instance],
        size: (u32, u32),
    ) {
        let byte_source = self.srgb_blend
            && matches!(
                self.format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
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
    pub fn render_subtree_to_readback<S>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas,
        capture: &SubtreeCapture<S>,
        target_format: rune_gpu::TextureFormat,
    ) -> rune_staging::Readback {
        let max_dim = self.max_texture_dim().max(1);
        let empty = capture.size.0 == 0 || capture.size.1 == 0;
        let (w, h) = (capture.size.0.clamp(1, max_dim), capture.size.1.clamp(1, max_dim));
        if empty {
            let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("subtree capture"),
                size: rune_gpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: target_format,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }));
            let view = texture.create_view(&Default::default());
            let readback = rune_staging::Readback::new(device, "subtree capture readback", w, h, 4);
            let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                label: Some("subtree capture"),
            });
            drop(encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("subtree capture clear"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            }));
            readback.copy_from(&mut encoder, &texture);
            queue.submit([encoder.finish()]);
            return readback;
        }
        self.add_format(device, target_format);

        let prev_srgb = self.srgb_blend;
        let prev_fade_stops = self.fade_stops;
        let prev_shaders = std::mem::take(&mut self.layers.pending_shaders);
        let prev_masks = std::mem::take(&mut self.layers.pending_masks);
        let prev_motion_blurs = std::mem::take(&mut self.layers.pending_motion_blurs);
        let prev_scroll_fade_blurs = std::mem::take(&mut self.layers.pending_scroll_fade_blurs);
        let prev_drop_shadows = std::mem::take(&mut self.layers.pending_drop_shadows);
        let prev_backdrop_filters = std::mem::take(&mut self.layers.pending_backdrop_filters);
        let prev_effect_backdrops = std::mem::take(&mut self.layers.effect_backdrops.pending);
        let prev_lcd = self.lcd_frame;
        let prev_sync = self.layers.sync_element_shaders;

        self.layers.sync_element_shaders = true;
        self.set_srgb_blend(capture.srgb_blend);
        self.set_fade_stops(capture.fade_stops);
        self.set_element_shaders(&capture.element_shaders);
        self.set_layer_masks(&capture.layer_masks);
        self.set_layer_motion_blurs(&capture.layer_motion_blurs);
        self.set_layer_scroll_fade_blurs(&capture.layer_scroll_fade_blurs);
        self.set_layer_drop_shadows(&capture.layer_drop_shadows);
        self.set_backdrop_filters(&capture.backdrop_filters);
        self.set_effect_backdrops(&capture.effect_backdrops);
        self.forget_instances();
        self.upload_images(device, queue, images);
        let byte_source = capture.srgb_blend
            && matches!(
                target_format,
                rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm
            );
        self.prepare_inner_impl(
            device,
            queue,
            atlas,
            &capture.instances,
            (w, h),
            byte_source,
            false,
            false,
            false,
            false,
        );
        if self.layer_stats().targets > 0 {
            self.add_format(device, target_format);
        }

        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("subtree capture"),
            size: rune_gpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: target_format,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let readback = rune_staging::Readback::new(device, "subtree capture readback", w, h, 4);

        let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("subtree capture"),
        });
        let _ = self.encode_layers_timed_inner(&mut encoder, None, &mut |_, _| {});
        self.draw_target_range_with(
            &mut encoder,
            &view,
            target_format,
            rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
            0..self.count,
            &mut |_, _| {},
        );
        readback.copy_from(&mut encoder, &texture);
        self.submit(queue, encoder);

        self.set_srgb_blend(prev_srgb);
        self.set_fade_stops(prev_fade_stops);
        self.layers.pending_shaders = prev_shaders;
        self.layers.pending_masks = prev_masks;
        self.layers.pending_motion_blurs = prev_motion_blurs;
        self.layers.pending_scroll_fade_blurs = prev_scroll_fade_blurs;
        self.layers.pending_drop_shadows = prev_drop_shadows;
        self.layers.pending_backdrop_filters = prev_backdrop_filters;
        self.layers.effect_backdrops.pending = prev_effect_backdrops;
        self.lcd_frame = prev_lcd;
        self.layers.sync_element_shaders = prev_sync;
        self.forget_instances();

        readback
    }

    /// Synchronously renders a prepared [`SubtreeCapture`] on the GPU into straight-alpha sRGB
    /// [`Pixels`].
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn capture_prepared_subtree_pixels<S>(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        images: &mut ImageAtlas,
        atlas: &mut dyn GlyphAtlas,
        capture: &SubtreeCapture<S>,
    ) -> Result<Pixels, String> {
        let (w, h) = capture.size;
        if w == 0 || h == 0 {
            return Err("subtree capture has zero size".into());
        }
        let max_dim = self.max_texture_dim();
        if w > max_dim || h > max_dim {
            return Err(format!(
                "subtree capture ({w}x{h}) exceeds GPU max texture size {max_dim}"
            ));
        }
        let target_format = self.subtree_target_format(capture.srgb_blend);
        let bgra = matches!(
            target_format,
            rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb
        );
        let srgb_target = target_format.is_srgb();
        let readback =
            self.render_subtree_to_readback(device, queue, images, atlas, capture, target_format);
        let Some(mut rgba) = readback.try_read(device) else {
            return Err("GPU readback failed or device was lost".into());
        };
        crate::surface_alpha::premul_to_straight_rgba(&mut rgba, bgra, srgb_target);
        let pixels = Pixels::new();
        pixels.set(w, h, rgba);
        Ok(pixels)
    }
}
