//! What Rune's pipelines other than the uber shader cost the first time a process makes them,
//! for rune-light's `shader_first_use` example and `builtin_shaders` test, which between them
//! build every pipeline Rune and its effect crates ship.

#[cfg(not(target_arch = "wasm32"))]
use super::csd_corners::CsdCorners;
#[cfg(any(feature = "partial-damage", test))]
use super::damaged::retained::{
    Blit as DamageBlit, Clear as DamageClear, OffsetBlit as DamageOffsetBlit,
};
use super::{
    Renderer,
    draw::compact_glyph::pipeline as compact_glyph,
    pass::blit::BackdropBlit,
    surface_alpha::AlphaSurface,
    variant,
};

fn build_mipmap_downsample(device: &rune_gpu::Device) {
    let tex = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("mipmap builtin warmup"),
        size: rune_gpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 2,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        // sRGB always selects `Strategy::RenderPass` on Metal so `DOWNSAMPLE_WGSL` compiles.
        format: rune_gpu::TextureFormat::Rgba8UnormSrgb,
        usage: rune_gpu::mipmap::RENDER_DOWNSAMPLE_USAGES,
        view_formats: &[],
    });
    let mut encoder = device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
        label: Some("mipmap builtin warmup"),
    });
    let mut generator = rune_gpu::mipmap::MipmapGenerator::new(device);
    generator.generate(&mut encoder, &tex).ok();
}

impl Renderer {
    /// Makes and drops a backdrop blur with its composite for this renderer's format, for regen_dxbc.
    #[doc(hidden)]
    pub fn make_backdrop_blur(&self, device: &rune_gpu::Device) {
        crate::ensure_fx_bootstrap();
        if let Some(h) = crate::layers_core::fx_make_hooks() {
            (h.make_backdrop_blur)(
                device,
                &self.bind_layout,
                self.uber_key,
                self.layer_format(),
                self.format,
            );
        }
    }

    /// Makes and drops the batched blur-atlas pass and composite pipelines from WGSL, for
    /// `regen_dxbc` and `builtin_shaders`.
    #[doc(hidden)]
    pub fn make_blur_atlas(&self, device: &rune_gpu::Device) {
        crate::ensure_fx_bootstrap();
        if let Some(h) = crate::layers_core::fx_make_hooks() {
            (h.make_blur_atlas)(
                device,
                &self.bind_layout,
                self.uber_key,
                self.layer_format(),
                self.format,
            );
        }
    }

    /// Makes and drops the 24 B compact gray-glyph pipeline from WGSL against this renderer's
    /// group 0 bind layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph(&self, device: &rune_gpu::Device) {
        drop(compact_glyph::compile_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the write-only flat opaque `Kind::Rect` pipeline from WGSL against this
    /// renderer's uber pipeline layout, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_rect_opaque(&self, device: &rune_gpu::Device) {
        let shader = super::dxbc::Shaders::from_wgsl(device, Some("rect opaque"), super::uber_wgsl::RECT_OPAQUE);
        drop(Self::pipeline_with_blend(device, &self.layout, &shader, self.format, "vs", "uber pinned rect opaque", None));
    }

    /// Makes and drops the fast solid/circular-rounded `Kind::Rect` pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc` and `builtin_shaders`.
    #[doc(hidden)]
    pub fn make_rect_fast(&self, device: &rune_gpu::Device) {
        let shader = super::dxbc::Shaders::from_flat_wgsl(device, Some("rect fast"), super::uber_wgsl::RECT_FAST);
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
    pub fn make_compact_glyph_lcd(&self, device: &rune_gpu::Device) {
        drop(compact_glyph::compile_lcd_wgsl_now(device, &self.bind_layout, self.format));
    }

    /// Makes and drops the outline-free wide dual-source LCD atlas pipeline from WGSL against
    /// this renderer's uber pipeline layout, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_glyph_lcd_atlas(&self, device: &rune_gpu::Device) {
        drop(variant::lcd::compile_lcd_atlas_wgsl_now(device, &self.layout, self.format));
    }

    /// Builds every built-in pipeline whose layout depends on this renderer's group 0 bind layout
    /// (`Classic` 6-binding vs `Windfoil` 7-binding).
    fn build_layout_builtins(&self, device: &rune_gpu::Device) {
        crate::ensure_fx_bootstrap();
        let fx = crate::layers_core::fx_make_hooks();
        let layer_format = self.layer_format();
        if let Some(h) = fx {
            (h.make_backdrop_blur)(device, &self.bind_layout, self.uber_key, layer_format, self.format);
            (h.make_backdrop_filter)(device, &self.bind_layout, self.uber_key, self.format);
            (h.make_blur_atlas)(device, &self.bind_layout, self.uber_key, layer_format, self.format);
        }
        self.make_compact_glyph(device);
        drop(compact_glyph::compile_unfaded_wgsl_now(device, &self.bind_layout, self.format));
        self.make_rect_fast(device);
        drop(compact_glyph::compile_lcd_gray_wgsl_now(device, &self.bind_layout, self.format));
        if device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
            self.make_compact_glyph_lcd(device);
            drop(compact_glyph::compile_lcd_unfaded_wgsl_now(device, &self.bind_layout, self.format));
            self.make_glyph_lcd_atlas(device);
        }
        if let Some(h) = fx {
            (h.make_layer_effects_builtins)(
                device,
                &self.bind_layout,
                self.uber_key,
                layer_format,
                self.format,
                false,
            );
        }
    }

    /// Makes, times and drops every built-in pass Rune ships, in milliseconds each.
    #[doc(hidden)]
    pub fn first_use_ms(&self, device: &rune_gpu::Device) -> Vec<(&'static str, f64)> {
        fn ms(f: impl FnOnce()) -> f64 {
            let start = rune_core::time::now();
            f();
            start.elapsed().as_secs_f64() * 1e3
        }
        crate::ensure_fx_bootstrap();
        let fx = crate::layers_core::fx_make_hooks();
        let layer_format = self.layer_format();
        let mut out = Vec::with_capacity(11);
        if let Some(h) = fx {
            out.push(("backdrop_blur", ms(|| {
                (h.make_backdrop_blur)(device, &self.bind_layout, self.uber_key, layer_format, self.format);
            })));
            out.push(("backdrop_filter", ms(|| {
                (h.make_backdrop_filter)(device, &self.bind_layout, self.uber_key, self.format);
            })));
            out.push(("layer_blur", ms(|| (h.make_layer_blur)(device, layer_format))));
            out.push(("blur_atlas", ms(|| {
                (h.make_blur_atlas)(device, &self.bind_layout, self.uber_key, layer_format, self.format);
            })));
        }
        out.push(("compact_glyph", ms(|| {
            self.make_compact_glyph(device);
            drop(compact_glyph::compile_unfaded_wgsl_now(device, &self.bind_layout, self.format));
            self.make_rect_fast(device);
            drop(compact_glyph::compile_lcd_gray_wgsl_now(device, &self.bind_layout, self.format));
            if device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
                self.make_compact_glyph_lcd(device);
                drop(compact_glyph::compile_lcd_unfaded_wgsl_now(device, &self.bind_layout, self.format));
                self.make_glyph_lcd_atlas(device);
            }
        })));
        out.push(("damage_and_blit", ms(|| {
            #[cfg(any(feature = "partial-damage", test))]
            {
                drop(DamageBlit::new(device, self.format));
                drop(DamageOffsetBlit::new(device, self.format));
                drop(DamageClear::new(device, self.format));
            }
            drop(BackdropBlit::new(device, self.format));
            #[cfg(not(target_arch = "wasm32"))]
            drop(CsdCorners::new(device, self.format));
        })));
        if let Some(h) = fx {
            out.push(("layer_effects", ms(|| {
                (h.make_layer_effects_builtins)(
                    device,
                    &self.bind_layout,
                    self.uber_key,
                    layer_format,
                    self.format,
                    true,
                );
            })));
            out.push(("mipmap", ms(|| build_mipmap_downsample(device))));
        }
        #[cfg(feature = "media")]
        if let Some(hooks) = crate::surface_hooks::surface_backend_hooks() {
            out.push(("video", ms(|| drop((hooks.new_renderer)(device, self.format)))));
        }
        out.push(("alpha", ms(|| drop(AlphaSurface::new(device, self.format, (16, 16))))));
        // Also warm Windfoil (7-binding group 0, `FillPass`, and subpixel `dual_wgsl`) when this
        // renderer started Classic (macOS default), or warm `FillPass` + `dual_wgsl` directly on
        // Windfoil renderers, so both layouts are precompiled into `builtin_native*.metallib`.
        out.push(("windfoil_builtins", ms(|| {
            if let Ok(mut windfoil) = Renderer::try_create(device, self.format, false) {
                windfoil.ensure_fill_pass(device);
                if device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) {
                    windfoil.compile_subpixel_now(device).ok();
                }
                if matches!(self.uber, variant::Uber::Classic) {
                    windfoil.build_layout_builtins(device);
                }
            }
        })));
        out
    }
}

/// Makes and drops the straight-alpha pass from its WGSL, for regen_dxbc to take the HLSL wgpu
/// generates for it.
#[doc(hidden)]
pub fn make_straight_alpha(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
    drop(AlphaSurface::new(device, format, (16, 16)));
}

/// Makes and drops the layer blur's pipelines from their WGSL, for regen_dxbc.
#[doc(hidden)]
pub fn make_layer_blur(device: &rune_gpu::Device) {
    crate::ensure_fx_bootstrap();
    if let Some(h) = crate::layers_core::fx_make_hooks() {
        (h.make_layer_blur)(device, rune_gpu::TextureFormat::Rgba8Unorm);
    }
}

/// First 32 hex chars of the BLAKE3 of `wgsl` with `\r\n` normalised to `\n`, matching
/// `crates/rune-gpu/src/metal/builtin_table.rs` (`SOURCES`).
#[doc(hidden)]
pub fn builtin_wgsl_hash(wgsl: &str) -> String {
    // Borrow LF-only sources (the common case) instead of copying them through `replace`.
    let lf: std::borrow::Cow<'_, str> =
        if wgsl.contains("\r\n") { wgsl.replace("\r\n", "\n").into() } else { wgsl.into() };
    rune_core::blake3::hash(lf.as_bytes()).to_hex()[..32].to_owned()
}

/// How many pipelines Rune's Metal backend compiled at runtime because its precompiled library
/// lacked them; `None` on any other backend.
#[doc(hidden)]
pub fn precompiled_misses(device: &rune_gpu::Device) -> Option<usize> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if rune_gpu::metal::raw_device(device).is_some() {
        return Some(rune_gpu::metal::builtin_misses());
    }
    let _ = device;
    None
}