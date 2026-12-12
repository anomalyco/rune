//! What Rune's pipelines other than the uber shader cost the first time a process makes them,
//! for rune-light's `shader_first_use` example and `builtin_shaders` test, which between them
//! build every pipeline Rune and its effect crates ship.


use super::{Renderer, backdrop_blur::BackdropBlur, layer_blur, surface_alpha::AlphaSurface};

impl Renderer {
    /// Makes and drops a backdrop blur with its composite for this renderer's format, for regen_dxbc.
    #[doc(hidden)]
    pub fn make_backdrop_blur(&self, device: &wgpu::Device) {
        BackdropBlur::new(device, &self.bind_layout, self.uber_key, self.layer_format()).ensure_composite(device, self.format);
    }

    /// Makes and drops the batched blur-atlas pass and composite pipelines from WGSL, for
    /// `regen_dxbc` and `builtin_shaders`.
    #[doc(hidden)]
    pub fn make_blur_atlas(&self, device: &wgpu::Device) {
        let mut p = super::layers::blur_atlas::BlurAtlasPipelines::new(device, &self.bind_layout);
        p.ensure_blur(device, self.layer_format());
        p.ensure_for_format(device, self.format);
        p.ensure_for_format(device, self.layer_format());
    }

    /// Makes and drops the 24 B compact gray-glyph pipeline from WGSL against this renderer's
    /// group 0 bind layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph(&self, device: &wgpu::Device) {
        drop(super::draw::compact_glyph::pipeline::compile_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the write-only flat opaque `Kind::Rect` pipeline from WGSL against this
    /// renderer's uber pipeline layout, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_rect_opaque(&self, device: &wgpu::Device) {
        let shader = super::dxbc::Shaders::from_wgsl(device, Some("rect opaque"), super::uber_wgsl::RECT_OPAQUE);
        drop(Self::pipeline_with_blend(device, &self.layout, &shader, self.format, "vs", "uber pinned rect opaque", None));
    }

    /// Makes and drops the fast solid/circular-rounded `Kind::Rect` pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_rect_fast(&self, device: &wgpu::Device) {
        let shader = super::dxbc::Shaders::from_wgsl(device, Some("rect fast"), super::uber_wgsl::RECT_FAST);
        drop(Self::pipeline_with(
            device,
            &self.layout,
            &shader,
            self.format,
            "vs",
            "uber pinned rect fast",
            super::blend_state(super::Blend::SourceOver),
        ));
    }

    /// Makes and drops the 24 B compact dual-source LCD-glyph pipeline from WGSL against this
    /// renderer's group 0 bind layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph_lcd(&self, device: &wgpu::Device) {
        drop(super::draw::compact_glyph::pipeline::compile_lcd_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the outline-free wide dual-source LCD atlas pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_glyph_lcd_atlas(&self, device: &wgpu::Device) {
        drop(super::variant::lcd::compile_lcd_atlas_wgsl_now(device, &self.layout, self.format));

    }

    /// Makes, times and drops what a first backdrop blur, layer blur, video frame and transparent
    /// window build, in milliseconds each.
    #[doc(hidden)]
    pub fn first_use_ms(&self, device: &wgpu::Device) -> Vec<(&'static str, f64)> {
        fn ms(f: impl FnOnce()) -> f64 {
            let start = rune_core::time::now();
            f();
            start.elapsed().as_secs_f64() * 1e3
        }
        let mut out = vec![
            ("backdrop_blur", ms(|| BackdropBlur::new(device, &self.bind_layout, self.uber_key, self.layer_format()).ensure_composite(device, self.format))),
            ("layer_blur", ms(|| drop(layer_blur::Pipeline::new(device, self.layer_format())))),
            ("blur_atlas", ms(|| self.make_blur_atlas(device))),
        ];
        #[cfg(feature = "media")]
        out.push(("video", ms(|| drop(rune_media::native_surface::SurfaceRenderer::new(device, self.format)))));
        out.push(("alpha", ms(|| drop(AlphaSurface::new(device, self.format, (16, 16))))));
        out
    }
}

/// Makes and drops the straight-alpha pass from its WGSL, for regen_dxbc to take the HLSL wgpu
/// generates for it.
#[doc(hidden)]
pub fn make_straight_alpha(device: &wgpu::Device, format: wgpu::TextureFormat) {
    drop(AlphaSurface::new(device, format, (16, 16)));
}

/// Makes and drops the layer blur's pipelines from their WGSL, for regen_dxbc.
#[doc(hidden)]
pub fn make_layer_blur(device: &wgpu::Device) {
    drop(layer_blur::Pipeline::new(device, wgpu::TextureFormat::Rgba8Unorm));
}

/// First 32 hex chars of the BLAKE3 of `wgsl` with `\r\n` normalised to `\n`, matching
/// `crates/rune-gpu/src/metal/builtin_table.rs` (`SOURCES`).
#[doc(hidden)]
pub fn builtin_wgsl_hash(wgsl: &str) -> String {
    // Borrow LF-only sources (the common case) instead of copying them through `replace`.
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains("\r\n") { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    blake3::hash(lf.as_bytes()).to_hex()[..32].to_owned()
}

/// How many pipelines Rune's Metal backend compiled at runtime because its precompiled library
/// lacked them; `None` on any other backend.
#[doc(hidden)]
pub fn precompiled_misses(device: &wgpu::Device) -> Option<usize> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return Some(rune_gpu::metal::builtin_misses());
    }
    let _ = device;
    None
}
