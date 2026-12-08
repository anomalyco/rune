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

    /// Makes, times and drops what a first backdrop blur, layer blur, video frame, transparent
    /// window and spring-driven renderer build, in milliseconds each.
    #[doc(hidden)]
    pub fn first_use_ms(&self, device: &wgpu::Device) -> Vec<(&'static str, f64)> {
        fn ms(f: impl FnOnce()) -> f64 {
            let start = crate::time::now();
            f();
            start.elapsed().as_secs_f64() * 1e3
        }
        use crate::gpu::springs::{Node, Track};
        let node = Node { x: Track::constant(0.0), y: Track::constant(0.0), opacity: Track::constant(1.0) };
        vec![
            ("backdrop_blur", ms(|| BackdropBlur::new(device, &self.bind_layout, self.uber_key, self.layer_format()).ensure_composite(device, self.format))),
            ("layer_blur", ms(|| drop(layer_blur::Pipeline::new(device, self.layer_format())))),
            ("video", ms(|| drop(crate::native_surface::SurfaceRenderer::new(device, self.format)))),
            ("alpha", ms(|| drop(AlphaSurface::new(device, self.format, (16, 16))))),
            ("springs", ms(|| drop(Renderer::with_springs(device, self.format, &[node], &[0])))),
        ]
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
    blake3::hash(wgsl.replace("\r\n", "\n").as_bytes()).to_hex()[..32].to_string()
}

/// How many pipelines Rune's Metal backend compiled at runtime because its precompiled library
/// lacked them; `None` on any other backend.
#[doc(hidden)]
pub fn precompiled_misses(device: &wgpu::Device) -> Option<usize> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if crate::gpu::metal::raw_device(device).is_some() {
        return Some(crate::gpu::metal::builtin_misses());
    }
    let _ = device;
    None
}
