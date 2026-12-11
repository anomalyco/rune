//! Live macOS Metal tests for 4-byte `BGR10_XR` / `BGR10_XR_sRGB` compact wide-color drawables,
//! `CAMetalLayer` pixelFormat/colorspace selection, drawable memory sizing, `XrSpecializer`
//! pipeline specialization, and live `Compact <-> Float16` switching.

#![allow(unsafe_code)]

use objc2::rc::Retained;
use objc2_core_graphics::CGColorSpace;
use objc2_metal::{MTLPixelFormat, MTLResource, MTLTexture};
use objc2_quartz_core::CAMetalLayer;

use crate::CompactWideColorFormat;

use super::resource::MetalTexture;
use super::{
    set_surface_compact_wide_color, supports_bgr10_xr, surface_compact_wide_color,
    texture_compact_wide_color,
};

fn acquire_drawable(surface: &wgpu::Surface<'_>) -> wgpu::SurfaceTexture {
    match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
        other => panic!("expected drawable acquisition to succeed, got {other:?}"),
    }
}

fn layer_colorspace_name(layer: &CAMetalLayer) -> Option<String> {
    layer
        .colorspace()
        .and_then(|space| CGColorSpace::name(Some(&space)))
        .map(|name| name.to_string())
}

fn offscreen_metal() -> (
    wgpu::Instance,
    Retained<CAMetalLayer>,
    wgpu::Surface<'static>,
    wgpu::Device,
    wgpu::Queue,
) {
    let instance = super::instance();
    let layer = CAMetalLayer::new();
    let target = wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
        Retained::as_ptr(&layer).cast_mut().cast::<std::ffi::c_void>(),
    );
    // SAFETY: `layer` is returned alongside `surface` and callers drop `surface` first.
    let surface = unsafe { instance.create_surface_unsafe(target) }.expect("MetalSurface");
    let adapter =
        pollster::block_on(instance.request_adapter(&Default::default())).expect("MetalAdapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&Default::default())).expect("MetalDevice");
    (instance, layer, surface, device, queue)
}

fn surface_cfg(
    width: u32,
    height: u32,
    alpha_mode: wgpu::CompositeAlphaMode,
    color_space: wgpu::SurfaceColorSpace,
    usage: wgpu::TextureUsages,
) -> wgpu::SurfaceConfiguration {
    wgpu::SurfaceConfiguration {
        usage,
        format: wgpu::TextureFormat::Rgba16Float,
        width,
        height,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: vec![],
        color_space,
    }
}

fn extended_srgb_decode(c: f32) -> f32 {
    let abs = c.abs();
    let lin = if abs <= 0.04045 {
        abs / 12.92
    } else {
        ((abs + 0.055) / 1.055).powf(2.4)
    };
    if c < 0.0 { -lin } else { lin }
}

fn decode_xr10_linear(pixel: u32) -> [f32; 3] {
    let ch = |shift: u32| {
        let enc = (((pixel >> shift) & 0x3ff) as f32 - 384.0) / 510.0;
        extended_srgb_decode(enc)
    };
    [ch(20), ch(10), ch(0)]
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits >> 15) << 31;
    let exp = u32::from((bits >> 10) & 0x1f);
    let frac = u32::from(bits & 0x3ff);
    let out = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e = 127 - 14;
            while (m & 0x400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
    } else if exp == 0x1f {
        sign | (0xff << 23) | (frac << 13)
    } else {
        sign | ((exp + (127 - 15)) << 23) | (frac << 13)
    };
    f32::from_bits(out)
}

#[test]
fn compact_wide_color_selects_bgr10_xr_and_halves_drawable_size() {
    let (_instance, layer, surface, device, _queue) = offscreen_metal();
    assert!(set_surface_compact_wide_color(&surface, true));
    let (w, h) = (2880u32, 1600u32); // 1440×800 pt at 2× scale.

    // Linear blending (`ExtendedSrgbLinear`) -> BGR10_XR_sRGB + ExtendedSRGB layer tag.
    let cfg_linear = surface_cfg(
        w,
        h,
        wgpu::CompositeAlphaMode::Opaque,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    surface.configure(&device, &cfg_linear);

    if !supports_bgr10_xr(&device) {
        // Intel/AMD Mac without Apple3 gracefully stays on RGBA16Float.
        assert_eq!(layer.pixelFormat(), MTLPixelFormat::RGBA16Float);
        assert_eq!(surface_compact_wide_color(&surface), None);
        drop(surface);
        return;
    }

    assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGR10_XR_sRGB);
    assert_eq!(
        layer_colorspace_name(&layer).as_deref(),
        Some("kCGColorSpaceExtendedSRGB")
    );
    assert!(layer.wantsExtendedDynamicRangeContent());
    assert_eq!(
        surface_compact_wide_color(&surface),
        Some(CompactWideColorFormat::Bgr10XrSrgb)
    );

    // Verify real acquired drawable is 4 B/px (18,432,000 B -> 3 drawables <= 55.3 MB).
    let frame_compact = acquire_drawable(&surface);
    assert_eq!(
        texture_compact_wide_color(&frame_compact.texture),
        Some(CompactWideColorFormat::Bgr10XrSrgb)
    );
    let compact_raw = frame_compact
        .texture
        .as_custom::<MetalTexture>()
        .expect("MetalTexture")
        .raw
        .raw
        .as_ref()
        .expect("live MTLTexture");
    assert_eq!(compact_raw.pixelFormat(), MTLPixelFormat::BGR10_XR_sRGB);
    assert_eq!(compact_raw.width(), w as usize);
    assert_eq!(compact_raw.height(), h as usize);
    let compact_bytes = compact_raw.allocatedSize();
    let exact_4bpp = (w as usize) * (h as usize) * 4;
    assert!(
        compact_bytes >= exact_4bpp,
        "compact drawable allocatedSize {compact_bytes} < {exact_4bpp}"
    );
    // 3 drawables at 4 B/px must stay well below Float16's ~110.6 MB and match <= ~55.3 MiB.
    assert!(
        compact_bytes * 3 <= 58_000_000,
        "3 compact drawables should be ~55.3 MB, got {} bytes",
        compact_bytes * 3
    );
    drop(frame_compact);

    // Gamma blending (`ExtendedSrgb`) -> BGR10_XR + ExtendedSRGB layer tag.
    let cfg_gamma = surface_cfg(
        w,
        h,
        wgpu::CompositeAlphaMode::Opaque,
        wgpu::SurfaceColorSpace::ExtendedSrgb,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    surface.configure(&device, &cfg_gamma);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGR10_XR);
    assert_eq!(
        layer_colorspace_name(&layer).as_deref(),
        Some("kCGColorSpaceExtendedSRGB")
    );
    assert_eq!(
        surface_compact_wide_color(&surface),
        Some(CompactWideColorFormat::Bgr10Xr)
    );

    // Compare against Float16 at the exact same 2880×1600 size (8 B/px = 36,864,000 B).
    assert!(set_surface_compact_wide_color(&surface, false));
    surface.configure(&device, &cfg_linear);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::RGBA16Float);
    let frame_f16 = acquire_drawable(&surface);
    assert_eq!(texture_compact_wide_color(&frame_f16.texture), None);
    let f16_bytes = frame_f16
        .texture
        .as_custom::<MetalTexture>()
        .expect("MetalTexture")
        .raw
        .raw
        .as_ref()
        .expect("live MTLTexture")
        .allocatedSize();
    assert!(
        f16_bytes >= (w as usize) * (h as usize) * 8,
        "Float16 drawable allocatedSize {f16_bytes} < 8 B/px"
    );
    assert!(
        compact_bytes * 2 <= f16_bytes + 1_048_576,
        "Compact ({compact_bytes} B) must be ~half of Float16 ({f16_bytes} B)"
    );
    drop(frame_f16);
    drop(surface);
}

#[test]
fn compact_wide_color_preserves_rgba16float_for_transparent_and_default() {
    let (_instance, layer, surface, device, _queue) = offscreen_metal();
    let cfg_opaque = surface_cfg(
        64,
        32,
        wgpu::CompositeAlphaMode::Auto,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );

    // Default (compact = false) stays RGBA16Float + ExtendedLinearSRGB.
    surface.configure(&device, &cfg_opaque);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::RGBA16Float);
    assert_eq!(
        layer_colorspace_name(&layer).as_deref(),
        Some("kCGColorSpaceExtendedLinearSRGB")
    );
    assert_eq!(surface_compact_wide_color(&surface), None);

    // Compact enabled with `CompositeAlphaMode::Auto` resolves to opaque BGR10_XR_sRGB on Apple3+.
    set_surface_compact_wide_color(&surface, true);
    surface.configure(&device, &cfg_opaque);
    if supports_bgr10_xr(&device) {
        assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGR10_XR_sRGB);
        assert_eq!(
            layer_colorspace_name(&layer).as_deref(),
            Some("kCGColorSpaceExtendedSRGB")
        );
        assert_eq!(
            surface_compact_wide_color(&surface),
            Some(CompactWideColorFormat::Bgr10XrSrgb)
        );
    }

    // Transparent (`PostMultiplied`) stays RGBA16Float even with Compact requested.
    let cfg_transparent = surface_cfg(
        64,
        32,
        wgpu::CompositeAlphaMode::PostMultiplied,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    surface.configure(&device, &cfg_transparent);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::RGBA16Float);
    assert_eq!(
        layer_colorspace_name(&layer).as_deref(),
        Some("kCGColorSpaceExtendedLinearSRGB")
    );
    assert_eq!(surface_compact_wide_color(&surface), None);
    drop(surface);
}

#[test]
fn compact_wide_color_runtime_switch_and_pipeline_specialization() {
    let (_instance, layer, surface, device, queue) = offscreen_metal();
    if !supports_bgr10_xr(&device) {
        drop(surface);
        return;
    }

    // A single pipeline targeting `Rgba16Float` outputting linear 3.0 white.
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("hdr 3.0 fill"),
        source: wgpu::ShaderSource::Wgsl(
            r#"
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let pts = array(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4(pts[i], 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4(3.0, 3.0, 3.0, 1.0);
}
"#
            .into(),
        ),
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("hdr 3.0 fill"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    });

    let cfg = surface_cfg(
        64,
        4,
        wgpu::CompositeAlphaMode::Opaque,
        wgpu::SurfaceColorSpace::ExtendedSrgbLinear,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );

    let draw_and_read = |surface: &wgpu::Surface<'_>, bpp: u32| -> Vec<u8> {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let frame = acquire_drawable(surface);
        let view = frame.texture.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hdr switch pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.draw(0..3, 0..1);
        }
        let bpr = (64 * bpp).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(bpr * 4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &frame.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(bpr),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
        );
        queue.submit([encoder.finish()]);
        // Commit the deferred drawable command buffer before waiting on readback completion.
        drop(view);
        queue.present(frame);
        let slice = buf.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).expect("poll readback");
        let bytes = slice.get_mapped_range().expect("mapped readback").to_vec();
        buf.unmap();
        let err = pollster::block_on(scope.pop());
        assert!(err.is_none(), "validation error during draw/readback: {err:?}");
        bytes
    };

    // 1. Start in Compact (`BGR10_XR_sRGB`): linear 3.0 clamps at format top (~1.67 linear).
    set_surface_compact_wide_color(&surface, true);
    surface.configure(&device, &cfg);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGR10_XR_sRGB);
    let raw_compact = draw_and_read(&surface, 4);
    let px = u32::from_le_bytes([raw_compact[0], raw_compact[1], raw_compact[2], raw_compact[3]]);
    let lin = decode_xr10_linear(px);
    for ch in lin {
        assert!(
            (ch - 1.67).abs() < 0.03,
            "Compact BGR10_XR_sRGB must clamp linear 3.0 to ~1.67, got {lin:?}"
        );
    }

    // 2. Switch to Float16 (`RGBA16Float`): linear 3.0 survives unclipped.
    set_surface_compact_wide_color(&surface, false);
    surface.configure(&device, &cfg);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::RGBA16Float);
    assert_eq!(
        layer_colorspace_name(&layer).as_deref(),
        Some("kCGColorSpaceExtendedLinearSRGB")
    );
    let raw_f16 = draw_and_read(&surface, 8);
    let f16_rgb = [
        f16_to_f32(u16::from_le_bytes([raw_f16[0], raw_f16[1]])),
        f16_to_f32(u16::from_le_bytes([raw_f16[2], raw_f16[3]])),
        f16_to_f32(u16::from_le_bytes([raw_f16[4], raw_f16[5]])),
    ];
    for ch in f16_rgb {
        assert!(
            (ch - 3.0).abs() < 0.01,
            "Float16 must preserve linear 3.0 white, got {f16_rgb:?}"
        );
    }

    // 3. Switch back to Compact (`BGR10_XR_sRGB`): returns to ~1.67 cleanly.
    set_surface_compact_wide_color(&surface, true);
    surface.configure(&device, &cfg);
    assert_eq!(layer.pixelFormat(), MTLPixelFormat::BGR10_XR_sRGB);
    let raw_compact2 = draw_and_read(&surface, 4);
    let px2 = u32::from_le_bytes([raw_compact2[0], raw_compact2[1], raw_compact2[2], raw_compact2[3]]);
    let lin2 = decode_xr10_linear(px2);
    for ch in lin2 {
        assert!(
            (ch - 1.67).abs() < 0.03,
            "Returned Compact BGR10_XR_sRGB must clamp linear 3.0 to ~1.67, got {lin2:?}"
        );
    }
    drop(surface);
}