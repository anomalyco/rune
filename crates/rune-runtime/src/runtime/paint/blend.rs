//! How a runtime's colours blend and its glyphs rasterise: sRGB or linear-light blending,
//! the font smoothing mode, and the per-glyph instances they shape.

use super::*;
use crate::text::FontSmoothing;

impl state::PaintState {
    /// Requested wide-color drawable depth (`App::wide_color_depth` / `Tx::set_wide_color_depth`).
    #[inline]
    #[doc(hidden)] pub fn wide_color_depth(&self) -> crate::WideColorDepth {
        self.wide_color_depth
    }

    #[inline]
    #[doc(hidden)] pub fn set_wide_color_depth(&mut self, depth: crate::WideColorDepth) -> bool {
        let changed = self.wide_color_depth != depth;
        self.wide_color_depth = depth;
        changed
    }
}

impl RuntimeCore {
    /// Enable or disable gamma-space (sRGB) blending for translucent fills, shadows, blurs,
    /// images and video, as `App::srgb_blend` does for a window. On by default: every colour
    /// built by the runtime, hover and press tints included, is premultiplied in sRGB encoding
    /// (`Color::premul_srgb`) for a non-sRGB target (`OFFSCREEN_FORMAT`), cleared to
    /// `clear_color()`. Pass `false` to blend in linear light into an `*Srgb` target
    /// (`OFFSCREEN_FORMAT_LINEAR`) with `Renderer::set_srgb_blend(false)`.
    pub fn set_srgb_blend(&mut self, enabled: bool) {
        if self.paint.set_srgb_blend(enabled) {
            self.commit.dirty = true;
        }
    }

    pub fn srgb_blend(&self) -> bool {
        self.paint.srgb_blend()
    }

    /// Enables or disables element-local TPDF dithering for gradients, soft shadows, and flagged
    /// isolated-layer composites on 8-bit render targets (`true` by default), matching `App::dither`.
    pub fn set_dither(&mut self, enabled: bool) {
        if self.paint.dither != enabled {
            self.paint.dither = enabled;
            self.commit.dirty = true;
        }
    }

    /// Whether element-local TPDF dithering is enabled on 8-bit render targets (`true` by default).
    pub fn dither(&self) -> bool {
        self.paint.dither
    }

    /// Sets the requested wide-color drawable depth (`App::wide_color_depth` /
    /// `Tx::set_wide_color_depth`).
    pub fn set_wide_color_depth(&mut self, depth: crate::WideColorDepth) {
        if self.paint.set_wide_color_depth(depth) {
            self.commit.dirty = true;
        }
    }

    /// Currently requested wide-color drawable depth (defaults to [`crate::WideColorDepth::Float16`]).
    pub fn wide_color_depth(&self) -> crate::WideColorDepth {
        self.paint.wide_color_depth()
    }

    /// Pauses (`true`) or resumes (`false`) every animated raster image (`GIF`, `WebP`, `APNG`)
    /// drawn in this window without rebuilding the view.
    ///
    /// Unpaused (`false`) by default. Repeated calls with the same state are no-ops. Pausing
    /// immediately clears any pending animated-image timer wake (preserving unrelated caret-blink,
    /// ambient-loop, animated-icon, and poll wakes). Resuming schedules a paint pass so every
    /// animated image continues smoothly from its held frame without fast-forwarding across the
    /// paused interval. Per-view [`AnimationControl`](crate::AnimationControl) pause flags stay
    /// independent, so resuming never unpauses an individually paused image.
    pub fn set_animated_images_paused(&mut self, paused: bool) {
        if !self.images.set_animated_images_paused(paused) {
            return;
        }
        crate::runtime::hooks::paint::on_animated_images_paused_changed(&mut self.paint, paused);
        if paused {
            self.motion.clear_image_wake();
        }
    }

    /// Whether animated raster images drawn in this window are currently paused (`false` by
    /// default).
    #[inline]
    pub fn animated_images_paused(&self) -> bool {
        self.images.animated_images_paused()
    }

    /// Sets whether this runtime uses a transparent alpha background (`false` by default).
    pub fn set_transparent(&mut self, transparent: bool) {
        if self.transparent != transparent {
            self.transparent = transparent;
            self.commit.dirty = true;
        }
    }

    /// Whether this runtime uses a transparent alpha background (`false` by default).
    pub fn transparent(&self) -> bool {
        self.transparent
    }

    /// Set the maximum number of native `El::system_material` views this runtime admits per frame
    /// (default [`crate::MAX_NATIVE_MATERIALS`], clamped to 64), as
    /// [`App::max_native_materials`](crate::App::max_native_materials) does for a window. Visible
    /// material elements past this limit draw their fallback fill and report
    /// [`ElementInfo::material_fallback`](crate::ElementInfo::material_fallback).
    pub fn set_max_native_materials(&mut self, max: usize) {
        if self.paint.set_max_native_materials(max) {
            self.commit.dirty = true;
        }
    }

    /// Maximum number of native `El::system_material` views this runtime admits per frame.
    pub fn max_native_materials(&self) -> usize {
        self.paint.max_native_materials()
    }

    #[cfg_attr(
        not(any(
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            any(test, feature = "test-helpers")
        )),
        allow(dead_code)
    )]
    #[doc(hidden)] pub fn set_wayland_blur_materials(&mut self, on: bool) {
        if self.paint.set_wayland_blur_materials(on) {
            self.commit.dirty = true;
        }
    }

    pub fn fade_stops(&self) -> [f32; 2] {
        if self.tree.has_fade_stops {
            self.tree.fade_stops
        } else {
            self.motion.flight_clips().fade_stops().unwrap_or([0.0; 2])
        }
    }

    /// Rasterise and place glyphs in `mode` from the next frame, as `App::font_smoothing` does
    /// for a window. Glyphs already rasterised in another mode stay cached for a switch back.
    /// Blending is separate: both modes match CoreText with [`Self::set_srgb_blend`] on.
    pub fn set_font_smoothing(&mut self, mode: FontSmoothing) {
        if self.text.font_smoothing() != mode {
            self.text.set_font_smoothing(mode);
            self.commit.dirty = true;
        }
    }

    pub fn font_smoothing(&self) -> FontSmoothing {
        self.text.font_smoothing()
    }

    /// Overrides numeric text raster tuning (dilation weight, coverage gamma, and DirectWrite
    /// contrast) layered on top of [`Self::font_smoothing`] from the next frame.
    pub fn set_text_tuning(&mut self, tuning: crate::text::TextTuning) {
        if self.text.set_text_tuning(tuning) {
            self.commit.dirty = true;
        }
    }

    /// Active numeric text raster tuning overrides.
    pub fn text_tuning(&self) -> crate::text::TextTuning {
        self.text.text_tuning()
    }

    /// Re-resolves [`FontSmoothing::System`] when the host OS font-smoothing generation changed
    /// (Windows `WM_SETTINGCHANGE`). Returns `true` when the generation advanced so the host can
    /// also refresh per-monitor subpixel order.
    #[doc(hidden)] pub fn sync_system_font_smoothing_if_changed(&mut self) -> bool {
        let (gen_changed, mode_changed) = self.text.sync_system_font_smoothing_if_changed();
        if mode_changed {
            self.commit.dirty = true;
        }
        gen_changed
    }

    /// Controls whether fixed-scale translation/scroll glides may switch Windfoil text to
    /// per-pixel outlines (`Emit::Outline`). Defaults to `true`; low-fill-rate GPU hosts set this
    /// to `false` so fixed-scale glides stay on cached atlas quads (`Emit::Atlas` / `TextQuads`)
    /// while actual scale animations still use outlines.
    pub fn set_outline_gliding(&mut self, enabled: bool) {
        if self.text.set_outline_gliding(enabled) {
            self.commit.dirty = true;
        }
    }

    /// Whether fixed-scale translation/scroll glides may use per-pixel Windfoil outlines.
    pub fn outline_gliding(&self) -> bool {
        self.text.outline_gliding()
    }

    /// Overrides the horizontal LCD subpixel order used by subpixel text smoothing modes
    /// (`FontSmoothing::WindfoilRgb`, `FontSmoothing::ClearType`).
    pub fn set_subpixel_order(&mut self, order: crate::text::SubpixelOrder) {
        if self.text.set_subpixel_order(order) {
            self.commit.dirty = true;
        }
    }

    /// Effective horizontal LCD subpixel order.
    pub fn subpixel_order(&self) -> crate::text::SubpixelOrder {
        self.text.subpixel_order()
    }

    /// Updates the host- or monitor-detected horizontal LCD subpixel order without overriding an
    /// explicit `set_subpixel_order` choice. Returns whether the effective state changed.
    #[cfg_attr(not(any(target_os = "windows", all(unix, not(target_vendor = "apple"), not(target_os = "android")))), allow(dead_code))]
    #[doc(hidden)] pub fn set_detected_subpixel_order(&mut self, order: crate::text::SubpixelOrder) -> bool {
        if self.text.set_detected_subpixel_order(order) {
            self.commit.dirty = true;
            true
        } else {
            false
        }
    }

    #[doc(hidden)] pub fn set_respect_user_font_smoothing(&mut self, respect: bool) {
        if self.text.set_respect_user_font_smoothing(respect) {
            self.commit.dirty = true;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn respect_user_font_smoothing(&self) -> bool {
        self.text.respect_user_font_smoothing()
    }

    pub fn clear_color(&self) -> [f32; 4] {
        self.clear_color_for([self.viewport.0 * self.env.scale, self.viewport.1 * self.env.scale])
    }

    /// Like [`Self::clear_color`], but validates any ground-rect derivation against an explicit
    /// render target size `[width, height]` in device pixels so drawing into a target larger than
    /// `self.instances[0]` keeps uncovered pixels at the root clear colour.
    #[doc(hidden)] pub fn clear_color_for(&self, target: [f32; 2]) -> [f32; 4] {
        if self.transparent {
            if !self.host.backdrop_opaque_fallback {
                return [0.0; 4];
            }
            let root_fill = self.tree.get_node(self.app_root())
                .map_or(Color::TRANSPARENT, |n| self.color(n.id, P_FILL, n.vis.fill));
            let c = if root_fill.a >= 1.0 {
                root_fill
            } else {
                crate::system_material::fallback_fill(Color::TRANSPARENT, self.env.system_dark)
            };
            return if self.paint.srgb_blend {
                [
                    crate::color::extended_srgb_encode(c.r),
                    crate::color::extended_srgb_encode(c.g),
                    crate::color::extended_srgb_encode(c.b),
                    1.0,
                ]
            } else {
                [c.r, c.g, c.b, 1.0]
            };
        }
        self.tree.get_node(self.app_root()).map_or([0.0, 0.0, 0.0, 1.0], |n| {
            let c = self.color(n.id, P_FILL, n.vis.fill);
            if c.a <= 0.0
                && let Some(fill) = self.first_opaque_ground_fill(target)
            {
                fill
            } else if self.paint.srgb_blend {
                [
                    crate::color::extended_srgb_encode(c.r),
                    crate::color::extended_srgb_encode(c.g),
                    crate::color::extended_srgb_encode(c.b),
                    1.0,
                ]
            } else {
                [c.r, c.g, c.b, 1.0]
            }
        })
    }

    /// Derives the pass clear colour from `self.instances[0]` when it is a plain, opaque,
    /// unclipped `KIND_RECT` covering all of `target` (device pixels) per
    /// [`rune_render_core::draw::ground::ground_of`], so transparent-root shells (such as zoom wrappers
    /// whose first child paints the window background) match `cleared_ground_range` and skip
    /// shading `instances[0]`.
    #[inline]
    fn first_opaque_ground_fill(&self, target: [f32; 2]) -> Option<[f32; 4]> {
        if crate::runtime::hooks::paint::keep_built_srgb_blend(&self.paint) != Some(self.paint.srgb_blend) {
            return None;
        }
        let w = target[0].round();
        let h = target[1].round();
        if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0 && w <= 1e6 && h <= 1e6) {
            return None;
        }
        let viewport = (w as u32, h as u32);
        rune_render_core::draw::ground::ground_of(self.instances.first(), viewport, self.paint.srgb_blend)
            .map(|g| g.fill)
    }
}

#[inline]
#[doc(hidden)] pub fn glyph_uv_page(uv: [f32; 2]) -> ([f32; 2], f32) {
    let page = (uv[1] as u32) / crate::text::ATLAS_SIZE;
    ([uv[0], uv[1] - (page * crate::text::ATLAS_SIZE) as f32], page as f32)
}

#[inline]
#[doc(hidden)] pub fn glyph_packed(
    q: &GlyphQuad,
    fill: [f32; 4],
    clip: [f32; 4],
    packed_fade: [u32; 4],
    kind_param: f32,
) -> Instance {
    if let Some(o) = q.outline {
        // `text::Outline`'s layout: radii.w > 0 tells the shader to read the outline store.
        return Instance {
            rect: q.rect,
            radii: [o.pen[0], o.pen[1], o.scale, o.zoom],
            fill,
            border: [o.record as f32, o.hint as f32, o.radius, o.coverage as f32],
            params: [0.0, kind_param, 0.0, 1.0],
            uv: [0.0; 4],
            clip,
            fade: packed_fade,
        };
    }
    let (uv, page) = glyph_uv_page(q.uv);
    Instance {
        rect: q.rect,
        // `radii.x` marks a subpixel mask, three texels a pixel (outline.wgsl's `lcd_mask`).
        radii: [q.lcd as u8 as f32, 0.0, 0.0, 0.0],
        fill,
        border: [0.0; 4],
        params: [0.0, kind_param, page, 1.0],
        uv: [uv[0], uv[1], 0.0, 0.0],
        clip,
        fade: packed_fade,
    }
}

#[doc(hidden)] pub fn glyph(q: &GlyphQuad, fill: [f32; 4], clip: [f32; 4], fade: [f32; 4]) -> Instance {
    glyph_packed(q, fill, clip, crate::render::pack_fade(fade, clip, clip), KIND_GLYPH)
}

/// An icon's `KIND_GLYPH` instance at `pos` with drawn side `drawn`. At an unrotated, whole-pixel
/// 1:1 placement it loads texels directly (`span == 0`); when fractional, scaled or turned it
/// expands one texel into the icon's transparent atlas border so bilinear filtering neither clips
/// at `KIND_GLYPH`'s quad edge nor bleeds across the shelf gutter.
#[doc(hidden)] pub fn icon_inst(
    q: &GlyphQuad,
    pos: [f32; 2],
    drawn: f32,
    turn: f32,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) -> Instance {
    icon_inst_mode(q, pos, drawn, turn, false, fill, clip, fade)
}

/// [`icon_inst`], always expanding one texel into the transparent atlas border so an actively
/// rotating icon keeps identical quad and UV geometry across `turn == 0` wraps.
#[doc(hidden)] pub fn icon_inst_filtered(
    q: &GlyphQuad,
    pos: [f32; 2],
    drawn: f32,
    turn: f32,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) -> Instance {
    icon_inst_mode(q, pos, drawn, turn, true, fill, clip, fade)
}

#[allow(clippy::too_many_arguments)]
fn icon_inst_mode(
    q: &GlyphQuad,
    pos: [f32; 2],
    drawn: f32,
    turn: f32,
    force_filtered: bool,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) -> Instance {
    let (uv, page) = glyph_uv_page(q.uv);
    let px = q.rect[2].max(1.0);
    let near = |v: f32| (v - v.round()).abs() < 1.0 / 512.0;
    let (rect, uv) = if !force_filtered && turn == 0.0 && near(pos[0]) && near(pos[1]) && (drawn - px).abs() < 1.0 / 512.0 {
        ([pos[0].round(), pos[1].round(), px, px], [uv[0], uv[1], 0.0, 0.0])
    } else {
        let t = drawn / px;
        (
            [pos[0] - t, pos[1] - t, drawn + 2.0 * t, drawn + 2.0 * t],
            [uv[0] - 1.0, uv[1] - 1.0, px + 2.0, px + 2.0],
        )
    };
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [turn, KIND_GLYPH, page, 1.0],
        uv,
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

/// An icon instance's place in the atlas (`uv.xy` and page), which no text glyph shares.
#[doc(hidden)] pub fn apron_key(i: &Instance) -> [u32; 3] {
    [i.uv[0].to_bits(), i.uv[1].to_bits(), i.params[2].to_bits()]
}

#[doc(hidden)] pub fn premul(c: Color, opacity: f32, srgb: bool) -> [f32; 4] {
    if srgb { c.premul_srgb(opacity) } else { c.premul(opacity) }
}

/// Converts a premultiplied `[r, g, b, a]` quad colour back to straight-alpha linear sRGB.
#[inline]
#[doc(hidden)] pub fn unpremul_to_color(p: [f32; 4], srgb: bool) -> Color {
    let a = p[3].clamp(0.0, 1.0);
    if a <= 0.0 {
        return Color::TRANSPARENT;
    }
    let inv = 1.0 / a;
    let (r, g, b) = (p[0] * inv, p[1] * inv, p[2] * inv);
    if srgb {
        Color {
            r: crate::color::srgb_decode(r),
            g: crate::color::srgb_decode(g),
            b: crate::color::srgb_decode(b),
            a,
        }
    } else {
        Color { r, g, b, a }
    }
}

/// The transfer curve maps linear 1 to encoded 1 exactly. The f32 power formula at that
/// endpoint yields 0.99999994: half white would round to RGB 127 but alpha 128, darkening
/// even white over white. Preserve the authored endpoint before the two painters take their
/// byte steps. This isn't a near-white threshold or a change to gradient interpolation.
/// Scales premultiplied colour `c`'s RGB channels by `brightness` in sRGB space (clamped to
/// `[0.0, a]`), leaving alpha intact, matching CSS `filter: brightness(brightness)`.
#[inline]
fn scale_premul_brightness(c: &mut [f32; 4], brightness: f32, srgb: bool) {
    let a = c[3];
    if !a.is_finite() || a <= 1e-6 || !brightness.is_finite() {
        return;
    }
    if brightness <= 0.0 {
        c[0] = 0.0;
        c[1] = 0.0;
        c[2] = 0.0;
        return;
    }
    if srgb {
        c[0] = (c[0] * brightness).clamp(0.0, a);
        c[1] = (c[1] * brightness).clamp(0.0, a);
        c[2] = (c[2] * brightness).clamp(0.0, a);
    } else {
        let inv_a = 1.0 / a;
        for ch in &mut c[..3] {
            let enc = (rune_motion::srgb_encode(*ch * inv_a) * brightness).clamp(0.0, 1.0);
            *ch = rune_motion::srgb_decode(enc) * a;
        }
    }
}

#[inline]
fn map_instance_colors(instances: &mut [Instance], mut f: impl FnMut(&mut [f32; 4])) {
    use crate::render::Kind;
    for inst in instances {
        let Some(kind) = inst.kind() else { continue };
        match kind {
            Kind::Rect => {
                f(&mut inst.fill);
                f(&mut inst.border);
            }
            Kind::Gradient => {
                f(&mut inst.fill);
                f(&mut inst.border);
                f(&mut inst.uv);
            }
            Kind::Dashed | Kind::Radial => {
                f(&mut inst.fill);
                f(&mut inst.border);
            }
            Kind::Shadow | Kind::Inset | Kind::Segment | Kind::Triangle => {
                f(&mut inst.fill);
            }
            Kind::Glyph if inst.params[3] >= 0.0 => {
                f(&mut inst.fill);
            }
            Kind::Image if (((inst.params[2].max(0.0) + 0.5) as u32) & 2) != 0 => {
                f(&mut inst.fill);
            }
            Kind::Glyph | Kind::Image | Kind::Layer | Kind::LayerEnd | Kind::Effect | Kind::BackdropBlur => {}
        }
    }
}

/// Applies `El::brightness` to every colour-bearing instance in `instances` (fills, borders,
/// gradients, shadows, text, monochrome icons, shapes, outlines and tinted images). Layer scopes,
/// effect slots, backdrop blurs and untinted raster images are left untouched.
#[doc(hidden)] pub fn apply_instances_brightness(instances: &mut [Instance], brightness: f32, srgb: bool) {
    map_instance_colors(instances, |c| scale_premul_brightness(c, brightness, srgb));
}

/// Applies a 5×4 sRGB [`ColorMatrix`](crate::color_matrix::ColorMatrix) to every non-empty
/// colour-bearing slot in `instances` (same coverage as [`apply_instances_brightness`]).
/// Transparent unused slots (`c[3] <= 1e-6`, such as `border` on a borderless rect) are skipped.
#[doc(hidden)] pub fn apply_instances_color_matrix(
    instances: &mut [Instance],
    matrix: crate::color_matrix::ColorMatrix,
    srgb: bool,
) {
    map_instance_colors(instances, |c| {
        if c[3] > 1e-6 {
            *c = matrix.apply_premul(*c, srgb);
        }
    });
}

/// Applies `brightness` and an optional 5×4 sRGB [`ColorMatrix`](crate::color_matrix::ColorMatrix)
/// to a single premultiplied colour in active blend space, matching `finish_node_paint`.
#[inline]
#[doc(hidden)] pub fn apply_color_filters_premul(
    c: &mut [f32; 4],
    brightness: f32,
    matrix: Option<crate::color_matrix::ColorMatrix>,
    srgb: bool,
) {
    if (brightness - 1.0).abs() > 1e-6 {
        scale_premul_brightness(c, brightness, srgb);
    }
    if let Some(m) = matrix
        && c[3] > 1e-6
    {
        *c = m.apply_premul(*c, srgb);
    }
}

#[doc(hidden)] pub fn flat_base(c: Color, srgb: bool, translucent: bool) -> [f32; 4] {
    let mut rgba = premul(c, 1.0, srgb);
    if srgb && translucent {
        for (channel, linear) in rgba[..3].iter_mut().zip([c.r, c.g, c.b]) {
            if linear == 1.0 { *channel = c.a; }
        }
    }
    rgba
}

/// Base `KIND_IMAGE` flags for a placed atlas image (`IMAGE_FLAG_PREMULTIPLIED`,
/// `IMAGE_FLAG_DISPLAY_P3`, `IMAGE_FLAG_LINEAR`, `IMAGE_FLAG_BT2020`, and `IMAGE_FLAG_OPAQUE`).
#[inline]
#[doc(hidden)] pub fn placed_image_flags(image: &crate::pixels::Placed) -> u32 {
    let mut flags = if image.premultiplied { crate::render::shader_consts::IMAGE_FLAG_PREMULTIPLIED } else { 0 };
    match image.gamut {
        crate::ColorGamut::DisplayP3 => flags |= crate::render::shader_consts::IMAGE_FLAG_DISPLAY_P3,
        crate::ColorGamut::Bt2020 => flags |= crate::render::shader_consts::IMAGE_FLAG_BT2020,
        _ => {}
    }
    if image.linear {
        flags |= crate::render::shader_consts::IMAGE_FLAG_LINEAR;
    }
    if image.opaque {
        flags |= crate::render::shader_consts::IMAGE_FLAG_OPAQUE;
    }
    flags
}

/// A text glyph's instance: alpha-atlas coverage tinted by `fill`, or a colour glyph's image
/// at `fill`'s alpha. None when the image atlas can't place it.
#[doc(hidden)] pub fn glyph_or_image(q: &GlyphQuad, text: &TextSystem, images: &mut crate::pixels::ImageAtlas, fill: [f32; 4], clip: [f32; 4], fade: [f32; 4]) -> Option<Instance> {
    if q.color == 0 {
        let mut g = glyph(q, fill, clip, fade);
        g.params[3] = text.coverage_exponent(fill);
        return Some(g);
    }
    let image = images.place(text.color_glyph_opt(q.color)?, [q.rect[2], q.rect[3]])?;
    Some(Instance {
        rect: q.rect,
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, fill[3]],
        border: [0.0; 4],
        params: [image.page as f32, KIND_IMAGE, placed_image_flags(&image) as f32, 1.0],
        uv: image.rect.map(|v| v as f32),
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    })
}

#[doc(hidden)] pub fn rect_inst(rect: [f32; 4], fill: [f32; 4], radius: f32, clip: [f32; 4], fade: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [radius; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip,
        fade: crate::render::pack_fade(fade, clip, clip),
    }
}

#[cfg(test)]
mod brightness_tests {
    use super::scale_premul_brightness;

    #[test]
    fn scale_premul_brightness_ignores_non_finite_alpha_and_brightness() {
        for srgb in [true, false] {
            for a in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0] {
                let mut c = [0.5, 0.25, 0.1, a];
                scale_premul_brightness(&mut c, 1.5, srgb);
                assert_eq!(c[0..3], [0.5, 0.25, 0.1]);
            }
            for b in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut c = [0.5, 0.25, 0.1, 0.8];
                scale_premul_brightness(&mut c, b, srgb);
                assert_eq!(c, [0.5, 0.25, 0.1, 0.8]);
            }
        }
        let mut ok = [0.5, 0.2, 0.0, 0.8];
        scale_premul_brightness(&mut ok, 2.0, true);
        assert_eq!(ok, [0.8, 0.4, 0.0, 0.8]);
    }
}
