//! Regression tests verifying native Metal lazy-init tracking for MSAA `resolve_target`
//! attachments (#9118).

#![forbid(unsafe_code)]

use std::sync::Arc;

use rune_objc::metal::MTLGPUFamily;

use crate::lazy_init::{Subresource, SubresourceRange};
use crate::metal::exports;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferDescriptor, BufferUsages,
    COPY_BYTES_PER_ROW_ALIGNMENT, Color, CommandEncoderDescriptor, DeviceDescriptor, ErrorFilter,
    Extent3d, InstanceDescriptor, LoadOp, MapMode, Operations, Origin3d, PollType,
    RequestAdapterOptions, ShaderStages, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TexelCopyTextureInfo, TextureAspect, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

const RESOLVE_USAGE: TextureUsages = TextureUsages::RENDER_ATTACHMENT
    .union(TextureUsages::COPY_SRC)
    .union(TextureUsages::TEXTURE_BINDING);
const BLUE_RGBA8: [u8; 4] = [0, 0, 255, 255];
const ZERO_RGBA8: [u8; 4] = [0, 0, 0, 0];

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()?;
    device
        .raw_metal_device()
        .supports_texture_sample_count(4)
        .then_some((device, queue))
}

fn with_no_errors<R>(device: &exports::Device, f: impl FnOnce() -> R) -> R {
    let val = device.push_error_scope(ErrorFilter::Validation);
    let internal = device.push_error_scope(ErrorFilter::Internal);
    let out = f();
    let int_err = rune_core::task::block_on(internal.pop());
    let val_err = rune_core::task::block_on(val.pop());
    assert!(int_err.is_none(), "unexpected Metal internal error: {int_err:?}");
    assert!(val_err.is_none(), "unexpected Metal validation error: {val_err:?}");
    out
}

fn with_validation_error<R>(device: &exports::Device, context: &str, f: impl FnOnce() -> R) -> R {
    let val = device.push_error_scope(ErrorFilter::Validation);
    let internal = device.push_error_scope(ErrorFilter::Internal);
    let out = f();
    let int_err = rune_core::task::block_on(internal.pop());
    let val_err = rune_core::task::block_on(val.pop());
    assert!(int_err.is_none(), "{context}: unexpected Metal internal error: {int_err:?}");
    assert!(val_err.is_some(), "{context}: expected Metal validation error");
    out
}

fn make_tex_2d(
    device: &exports::Device,
    label: &str,
    width: u32,
    height: u32,
    mips: u32,
    layers: u32,
    samples: u32,
    format: TextureFormat,
    usage: TextureUsages,
) -> exports::Texture {
    device.create_texture(&exports::TextureDescriptor {
        label: Some(label),
        size: Extent3d { width, height, depth_or_array_layers: layers },
        mip_level_count: mips,
        sample_count: samples,
        dimension: TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    })
}

fn has_uninit(tex: &exports::Texture) -> bool {
    tex.raw.raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit())
}

fn subresource_uninit(tex: &exports::Texture, mip: u32, layer: u32) -> bool {
    tex.raw
        .raw
        .lazy_init
        .as_ref()
        .is_some_and(|l| !l.uninit_in(SubresourceRange::single(mip, layer)).is_empty())
}

fn pending_flags(enc: &exports::CommandEncoder, tex: &exports::Texture, sub: Subresource) -> (bool, bool) {
    let guard = enc.raw.rec().lock();
    (guard.has_pending_discard(&tex.raw.raw, sub), guard.has_pending_init(&tex.raw.raw, sub))
}

fn encode_color_pass(
    enc: &mut exports::CommandEncoder,
    view: &exports::TextureView,
    resolve_target: Option<&exports::TextureView>,
    load: LoadOp<Color>,
    store: StoreOp,
) {
    drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
        label: Some("color_pass"),
        color_attachments: &[Some(exports::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: Operations { load, store },
        })],
        ..Default::default()
    }));
}

fn encode_copy_subresource(
    device: &exports::Device,
    enc: &mut exports::CommandEncoder,
    texture: &exports::Texture,
    mip_level: u32,
    layer: u32,
    width: u32,
    height: u32,
) -> exports::Buffer {
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("resolve_readback"),
        size: u64::from(COPY_BYTES_PER_ROW_ALIGNMENT) * u64::from(height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        TexelCopyTextureInfo {
            texture,
            mip_level,
            origin: Origin3d { x: 0, y: 0, z: layer },
            aspect: TextureAspect::All,
        },
        TexelCopyBufferInfo {
            buffer: &buf,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(COPY_BYTES_PER_ROW_ALIGNMENT),
                rows_per_image: Some(height),
            },
        },
        Extent3d { width, height, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&buf, MapMode::Read, .., |res| {
        assert!(res.is_ok(), "readback map_buffer_on_submit failed: {res:?}");
    });
    buf
}

fn assert_rgba8_solid(buf: &exports::Buffer, width: u32, height: u32, expected: [u8; 4], ctx: &str) {
    let stride = COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    let row_bytes = width as usize * 4;
    {
        let mapped = buf.slice(..).get_mapped_range().expect("mapped readback buffer");
        for y in 0..height as usize {
            let start = y * stride;
            for (x, px) in mapped[start..start + row_bytes].chunks_exact(4).enumerate() {
                assert_eq!(px, expected, "{ctx}: pixel ({x}, {y}) mismatch");
            }
        }
    }
    buf.unmap();
}

fn sampled_2d_bgl(device: &exports::Device) -> exports::BindGroupLayout {
    device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("sampled_2d_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    })
}

fn bind_texture(
    device: &exports::Device,
    layout: &exports::BindGroupLayout,
    view: &exports::TextureView,
) -> exports::BindGroup {
    device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("sampled_2d_bg"),
        layout,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: exports::BindingResource::TextureView(view),
        }],
    })
}

#[test]
fn first_write_msaa_resolve_preserves_pixels_for_store_and_discard() {
    let Some((device, queue)) = open_metal() else { return };
    with_no_errors(&device, || {
        let msaa = make_tex_2d(&device, "msaa", 4, 4, 1, 1, 4, TextureFormat::Rgba8UnormSrgb, TextureUsages::RENDER_ATTACHMENT);
        let msaa_view = msaa.create_view(&TextureViewDescriptor::default());
        for store in [StoreOp::Store, StoreOp::Discard] {
            let resolved = make_tex_2d(&device, "resolved", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
            let resolved_view = resolved.create_view(&TextureViewDescriptor::default());
            assert!(has_uninit(&resolved), "fresh resolve target should start uninitialized");

            let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc, &msaa_view, Some(&resolved_view), LoadOp::Clear(Color::BLUE), store);
            let rb = encode_copy_subresource(&device, &mut enc, &resolved, 0, 0, 4, 4);
            queue.submit([enc.finish()]);
            device.poll(PollType::wait_indefinitely()).expect("poll resolve readback");

            assert!(!has_uninit(&resolved), "submitted resolve ({store:?}) must mark target initialized");
            assert_rgba8_solid(&rb, 4, 4, BLUE_RGBA8, &format!("first-write resolve {store:?}"));
        }
    });
}

#[test]
fn post_resolve_bind_group_and_load_preserve_pixels_same_and_next_encoder() {
    let Some((device, queue)) = open_metal() else { return };
    with_no_errors(&device, || {
        let msaa = make_tex_2d(&device, "msaa", 4, 4, 1, 1, 4, TextureFormat::Rgba8UnormSrgb, TextureUsages::RENDER_ATTACHMENT);
        let msaa_view = msaa.create_view(&TextureViewDescriptor::default());
        let scratch = make_tex_2d(&device, "scratch", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, TextureUsages::RENDER_ATTACHMENT);
        let scratch_view = scratch.create_view(&TextureViewDescriptor::default());
        let bgl = sampled_2d_bgl(&device);

        // Same-encoder: resolve, bind in a render pass, then LoadOp::Load before readback.
        let same = make_tex_2d(&device, "same", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
        let same_view = same.create_view(&TextureViewDescriptor::default());
        let same_bg = bind_texture(&device, &bgl, &same_view);
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encode_color_pass(&mut enc, &msaa_view, Some(&same_view), LoadOp::Clear(Color::BLUE), StoreOp::Discard);
        {
            let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &scratch_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Discard },
                })],
                ..Default::default()
            });
            rp.set_bind_group(0, &same_bg, &[]);
        }
        encode_color_pass(&mut enc, &same_view, None, LoadOp::Load, StoreOp::Store);
        let rb_same = encode_copy_subresource(&device, &mut enc, &same, 0, 0, 4, 4);
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll same-encoder");
        assert_rgba8_solid(&rb_same, 4, 4, BLUE_RGBA8, "same-encoder bind + load");

        // Second submitted encoder: resolve alone commits pending_inits, then bind + load + copy.
        let next = make_tex_2d(&device, "next", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
        let next_view = next.create_view(&TextureViewDescriptor::default());
        let next_bg = bind_texture(&device, &bgl, &next_view);
        let mut enc1 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encode_color_pass(&mut enc1, &msaa_view, Some(&next_view), LoadOp::Clear(Color::BLUE), StoreOp::Discard);
        queue.submit([enc1.finish()]);
        assert!(!has_uninit(&next), "submitting resolve encoder must commit pending init");

        let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp = enc2.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &scratch_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Discard },
                })],
                ..Default::default()
            });
            rp.set_bind_group(0, &next_bg, &[]);
        }
        encode_color_pass(&mut enc2, &next_view, None, LoadOp::Load, StoreOp::Store);
        let rb_next = encode_copy_subresource(&device, &mut enc2, &next, 0, 0, 4, 4);
        queue.submit([enc2.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll second-encoder");
        assert_rgba8_solid(&rb_next, 4, 4, BLUE_RGBA8, "second-encoder bind + load");
    });
}

#[test]
fn resolve_marks_only_target_mip_and_array_layer_initialized() {
    let Some((device, queue)) = open_metal() else { return };
    with_no_errors(&device, || {
        let target = make_tex_2d(&device, "mip_layer", 4, 4, 2, 2, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
        let msaa = make_tex_2d(&device, "msaa_m1", 2, 2, 1, 1, 4, TextureFormat::Rgba8UnormSrgb, TextureUsages::RENDER_ATTACHMENT);
        let msaa_view = msaa.create_view(&TextureViewDescriptor::default());
        let slice_view = target.create_view(&TextureViewDescriptor {
            label: Some("m1_l1"),
            dimension: Some(TextureViewDimension::D2),
            base_mip_level: 1,
            mip_level_count: Some(1),
            base_array_layer: 1,
            array_layer_count: Some(1),
            ..Default::default()
        });

        let mut enc_res = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encode_color_pass(&mut enc_res, &msaa_view, Some(&slice_view), LoadOp::Clear(Color::BLUE), StoreOp::Discard);
        queue.submit([enc_res.finish()]);

        assert!(!subresource_uninit(&target, 1, 1), "(mip 1, layer 1) must be initialized");
        assert!(subresource_uninit(&target, 0, 0), "(mip 0, layer 0) must remain uninitialized");
        assert!(subresource_uninit(&target, 0, 1), "(mip 0, layer 1) must remain uninitialized");
        assert!(subresource_uninit(&target, 1, 0), "(mip 1, layer 0) must remain uninitialized");

        let mut enc_cp = device.create_command_encoder(&CommandEncoderDescriptor::default());
        let rb_00 = encode_copy_subresource(&device, &mut enc_cp, &target, 0, 0, 4, 4);
        let rb_01 = encode_copy_subresource(&device, &mut enc_cp, &target, 0, 1, 4, 4);
        let rb_10 = encode_copy_subresource(&device, &mut enc_cp, &target, 1, 0, 2, 2);
        let rb_11 = encode_copy_subresource(&device, &mut enc_cp, &target, 1, 1, 2, 2);
        queue.submit([enc_cp.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll subresource isolation");

        assert_rgba8_solid(&rb_00, 4, 4, ZERO_RGBA8, "untouched (0, 0)");
        assert_rgba8_solid(&rb_01, 4, 4, ZERO_RGBA8, "untouched (0, 1)");
        assert_rgba8_solid(&rb_10, 2, 2, ZERO_RGBA8, "untouched (1, 0)");
        assert_rgba8_solid(&rb_11, 2, 2, BLUE_RGBA8, "resolved (1, 1)");
    });
}

#[test]
fn shared_r8_pending_discard_is_cancelled_by_msaa_resolve() {
    let Some((device, queue)) = open_metal() else { return };
    if !device.raw_metal_device().supports_family(MTLGPUFamily::Apple1) {
        return;
    }
    device.0.shared.set_shared_textures(true);
    with_no_errors(&device, || {
        let shared_usage = TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_DST
            | TextureUsages::TEXTURE_BINDING;
        let r8 = make_tex_2d(&device, "shared_r8", 4, 4, 1, 1, 1, TextureFormat::R8Unorm, shared_usage);
        assert!(r8.raw.raw.is_shared(), "R8Unorm COPY_DST render target should use Shared storage");
        let r8_view = r8.create_view(&TextureViewDescriptor::default());
        let msaa_r8 = make_tex_2d(&device, "msaa_r8", 4, 4, 1, 1, 4, TextureFormat::R8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let msaa_r8_view = msaa_r8.create_view(&TextureViewDescriptor::default());
        let scratch = make_tex_2d(&device, "scratch_r8", 4, 4, 1, 1, 1, TextureFormat::R8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let scratch_view = scratch.create_view(&TextureViewDescriptor::default());
        let bgl = sampled_2d_bgl(&device);
        let r8_bg = bind_texture(&device, &bgl, &r8_view);
        let sub0 = Subresource { mip: 0, layer: 0 };

        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encode_color_pass(&mut enc, &r8_view, None, LoadOp::Clear(Color::WHITE), StoreOp::Discard);
        assert_eq!(pending_flags(&enc, &r8, sub0), (true, false), "discard should queue pending_discard");

        let half = Color { r: 0.5, g: 0.0, b: 0.0, a: 1.0 };
        encode_color_pass(&mut enc, &msaa_r8_view, Some(&r8_view), LoadOp::Clear(half), StoreOp::Discard);
        assert_eq!(pending_flags(&enc, &r8, sub0), (false, true), "resolve must cancel pending_discard and queue pending_init");

        {
            let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &scratch_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Discard },
                })],
                ..Default::default()
            });
            rp.set_bind_group(0, &r8_bg, &[]);
        }
        encode_color_pass(&mut enc, &r8_view, None, LoadOp::Load, StoreOp::Store);
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll shared r8 resolve");
        assert!(!has_uninit(&r8), "shared R8Unorm must stay initialized after resolve");
        assert_eq!(r8.raw.raw.zero_count(), 0, "resolved shared R8Unorm must not be CPU-zeroed");

        assert_shared_r8_in_range(&device, &queue, &r8, 127..=128, "shared r8 resolve");
    });
}

fn assert_shared_r8_in_range(
    device: &exports::Device,
    queue: &exports::Queue,
    r8: &exports::Texture,
    expected: std::ops::RangeInclusive<u8>,
    ctx: &str,
) {
    let mtl = r8.raw.raw.raw.clone().expect("valid shared MTLTexture");
    let alias = device.texture_from_metal(
        mtl,
        &exports::TextureDescriptor {
            label: Some("shared_r8_alias"),
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::COPY_SRC,
            view_formats: &[],
        },
        Arc::new(r8.clone()),
    );
    let mut enc_rb = device.create_command_encoder(&CommandEncoderDescriptor::default());
    let rb = encode_copy_subresource(device, &mut enc_rb, &alias, 0, 0, 4, 4);
    queue.submit([enc_rb.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll shared r8 readback");
    let stride = COPY_BYTES_PER_ROW_ALIGNMENT as usize;
    {
        let mapped = rb.slice(..).get_mapped_range().expect("mapped shared r8");
        for y in 0..4usize {
            for (x, &byte) in mapped[y * stride..y * stride + 4].iter().enumerate() {
                assert!(expected.contains(&byte), "{ctx}: ({x}, {y}) expected {expected:?}, got {byte}");
            }
        }
    }
    rb.unmap();
}

#[test]
fn pre_recorded_split_encoders_preserve_resolved_pixels_on_batch_submit() {
    let Some((device, queue)) = open_metal() else { return };
    with_no_errors(&device, || {
        let msaa = make_tex_2d(&device, "msaa", 4, 4, 1, 1, 4, TextureFormat::Rgba8UnormSrgb, TextureUsages::RENDER_ATTACHMENT);
        let msaa_view = msaa.create_view(&TextureViewDescriptor::default());
        for store in [StoreOp::Store, StoreOp::Discard] {
            // Encoder A resolves and Encoder B records `copy_texture_to_buffer` before either submits.
            let target_copy = make_tex_2d(&device, "split_copy", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
            let copy_view = target_copy.create_view(&TextureViewDescriptor::default());
            let mut enc_a = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc_a, &msaa_view, Some(&copy_view), LoadOp::Clear(Color::BLUE), store);
            let mut enc_b = device.create_command_encoder(&CommandEncoderDescriptor::default());
            let rb_copy = encode_copy_subresource(&device, &mut enc_b, &target_copy, 0, 0, 4, 4);
            queue.submit([enc_a.finish(), enc_b.finish()]);
            device.poll(PollType::wait_indefinitely()).expect("poll split copy");
            assert_rgba8_solid(&rb_copy, 4, 4, BLUE_RGBA8, &format!("split copy {store:?}"));

            // Encoder A resolves and Encoder B records `LoadOp::Load` + copy before either submits.
            let target_load = make_tex_2d(&device, "split_load", 4, 4, 1, 1, 1, TextureFormat::Rgba8UnormSrgb, RESOLVE_USAGE);
            let load_view = target_load.create_view(&TextureViewDescriptor::default());
            let mut enc_c = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc_c, &msaa_view, Some(&load_view), LoadOp::Clear(Color::BLUE), store);
            let mut enc_d = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc_d, &load_view, None, LoadOp::Load, StoreOp::Store);
            let rb_load = encode_copy_subresource(&device, &mut enc_d, &target_load, 0, 0, 4, 4);
            queue.submit([enc_c.finish(), enc_d.finish()]);
            device.poll(PollType::wait_indefinitely()).expect("poll split load");
            assert_rgba8_solid(&rb_load, 4, 4, BLUE_RGBA8, &format!("split load {store:?}"));
        }

        if !device.raw_metal_device().supports_family(MTLGPUFamily::Apple1) {
            return;
        }
        device.0.shared.set_shared_textures(true);
        let shared_usage = TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_DST
            | TextureUsages::TEXTURE_BINDING;
        let r8 = make_tex_2d(&device, "split_r8", 4, 4, 1, 1, 1, TextureFormat::R8Unorm, shared_usage);
        assert!(r8.raw.raw.is_shared(), "expected Shared storage for split R8Unorm target");
        let r8_view = r8.create_view(&TextureViewDescriptor::default());
        let msaa_r8 = make_tex_2d(&device, "split_msaa_r8", 4, 4, 1, 1, 4, TextureFormat::R8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let msaa_r8_view = msaa_r8.create_view(&TextureViewDescriptor::default());
        let scratch = make_tex_2d(&device, "split_scratch_r8", 4, 4, 1, 1, 1, TextureFormat::R8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let scratch_view = scratch.create_view(&TextureViewDescriptor::default());
        let bgl = sampled_2d_bgl(&device);
        let r8_bg = bind_texture(&device, &bgl, &r8_view);

        let mut enc_a = device.create_command_encoder(&CommandEncoderDescriptor::default());
        encode_color_pass(&mut enc_a, &r8_view, None, LoadOp::Clear(Color::WHITE), StoreOp::Discard);
        let half = Color { r: 0.5, g: 0.0, b: 0.0, a: 1.0 };
        encode_color_pass(&mut enc_a, &msaa_r8_view, Some(&r8_view), LoadOp::Clear(half), StoreOp::Discard);

        let mut enc_b = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp = enc_b.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &scratch_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Discard },
                })],
                ..Default::default()
            });
            rp.set_bind_group(0, &r8_bg, &[]);
        }
        encode_color_pass(&mut enc_b, &r8_view, None, LoadOp::Load, StoreOp::Store);
        assert!(has_uninit(&r8), "shared resolve stays deferred until Queue::submit");

        queue.submit([enc_a.finish(), enc_b.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll split shared r8");
        assert!(!has_uninit(&r8), "batch submit must commit shared resolve pending init");
        assert_eq!(r8.raw.raw.zero_count(), 0, "prepare_pending_cpu_zeroes must skip resolved shared R8Unorm");
        assert_shared_r8_in_range(&device, &queue, &r8, 127..=128, "split shared r8");
    });
}

/// Shared `resolve_target` transitions stay deferred to `Queue::submit` so dropping an unsubmitted
/// encoder or finished command buffer keeps `lazy_init` uninitialized and forces the next reader
/// to zero-initialize. (`Private` resolve targets intentionally match `resolve_lazy_load_op` and
/// `clear::mark_range_initialized` by committing `Event::WriteFull` eagerly once the pass opens so
/// pre-recorded split encoders `[A, B]` do not bake a lazy-clear or `LoadOp::Clear` into `B`.)
#[test]
fn dropped_unsubmitted_encoder_and_buffer_keep_shared_resolve_target_uninit() {
    let Some((device, queue)) = open_metal() else { return };
    if !device.raw_metal_device().supports_family(MTLGPUFamily::Apple1) {
        return;
    }
    device.0.shared.set_shared_textures(true);
    with_no_errors(&device, || {
        let shared_usage = TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::COPY_DST
            | TextureUsages::TEXTURE_BINDING;
        let msaa_r8 = make_tex_2d(&device, "msaa_r8", 4, 4, 1, 1, 4, TextureFormat::R8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let msaa_r8_view = msaa_r8.create_view(&TextureViewDescriptor::default());
        let half = Color { r: 0.5, g: 0.0, b: 0.0, a: 1.0 };
        for finish_before_drop in [false, true] {
            let r8 = make_tex_2d(&device, "unsubmitted_r8", 4, 4, 1, 1, 1, TextureFormat::R8Unorm, shared_usage);
            assert!(r8.raw.raw.is_shared(), "expected Shared storage for unsubmitted R8Unorm target");
            let r8_view = r8.create_view(&TextureViewDescriptor::default());
            assert!(has_uninit(&r8));

            let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc, &msaa_r8_view, Some(&r8_view), LoadOp::Clear(half), StoreOp::Discard);
            if finish_before_drop {
                drop(enc.finish());
            } else {
                drop(enc);
            }
            assert!(has_uninit(&r8), "unsubmitted shared resolve (finish={finish_before_drop}) must remain uninitialized");

            let mut enc_load = device.create_command_encoder(&CommandEncoderDescriptor::default());
            encode_color_pass(&mut enc_load, &r8_view, None, LoadOp::Load, StoreOp::Store);
            queue.submit([enc_load.finish()]);
            device.poll(PollType::wait_indefinitely()).expect("poll unsubmitted shared load");
            assert!(!has_uninit(&r8));
            assert_eq!(r8.raw.raw.zero_count(), 1, "subsequent load after dropped resolve (finish={finish_before_drop}) must CPU-zero");
            assert_shared_r8_in_range(&device, &queue, &r8, 0..=0, &format!("unsubmitted shared finish={finish_before_drop}"));
        }
    });
}

#[test]
fn render_pass_validates_scissor_rect_and_viewport_bounds() {
    let Some((device, queue)) = open_metal() else { return };
    let tex = make_tex_2d(
        &device,
        "scissor_viewport_rt",
        64,
        64,
        2,
        1,
        1,
        TextureFormat::Rgba8Unorm,
        TextureUsages::RENDER_ATTACHMENT,
    );
    let mip0 = tex.create_view(&TextureViewDescriptor {
        base_mip_level: 0,
        mip_level_count: Some(1),
        ..Default::default()
    });
    let mip1 = tex.create_view(&TextureViewDescriptor {
        base_mip_level: 1,
        mip_level_count: Some(1),
        ..Default::default()
    });
    assert_eq!(mip0.raw.raw.extent, (64, 64));
    assert_eq!(mip1.raw.raw.extent, (32, 32));

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("scissor_viewport_mip0"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &mip0,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        // (a) Out-of-bounds scissor (#12174 repro) emits Validation and must not pollute DynamicState.
        with_validation_error(&device, "scissor 32+64 > 64", || rp.set_scissor_rect(32, 32, 64, 64));
        with_validation_error(&device, "repeated invalid scissor", || rp.set_scissor_rect(32, 32, 64, 64));
        // (b) Full-extent and zero-sized edge scissor rects succeed.
        with_no_errors(&device, || rp.set_scissor_rect(0, 0, 64, 64));
        with_no_errors(&device, || rp.set_scissor_rect(64, 64, 0, 0));
        // (d) Invalid viewports emit Validation; negative-origin and zero-sized viewports succeed.
        with_validation_error(&device, "viewport NaN x", || {
            rp.set_viewport(f32::NAN, 0.0, 64.0, 64.0, 0.0, 1.0);
        });
        with_validation_error(&device, "viewport negative width", || {
            rp.set_viewport(0.0, 0.0, -1.0, 64.0, 0.0, 1.0);
        });
        with_validation_error(&device, "viewport min_depth > max_depth", || {
            rp.set_viewport(0.0, 0.0, 64.0, 64.0, 0.8, 0.2);
        });
        with_no_errors(&device, || rp.set_viewport(-12.0, -20.0, 128.0, 96.0, 0.0, 1.0));
        with_no_errors(&device, || rp.set_viewport(0.0, 0.0, 0.0, 0.0, 0.0, 1.0));
    }
    {
        // (c) Mip-1 pass uses 32x32 extent, not mip-0's 64x64.
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("scissor_viewport_mip1"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &mip1,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        with_no_errors(&device, || rp.set_scissor_rect(0, 0, 32, 32));
        with_validation_error(&device, "mip1 scissor 33 > 32", || rp.set_scissor_rect(0, 0, 33, 32));
    }
    with_no_errors(&device, || {
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll scissor_viewport pass");
    });
}

fn expect_validation_error(device: &exports::Device, ctx: &str, f: impl FnOnce()) {
    let scope = device.push_error_scope(ErrorFilter::Validation);
    f();
    let err = rune_core::task::block_on(scope.pop());
    assert!(err.is_some(), "{ctx}: expected ErrorFilter::Validation error");
}

#[test]
fn begin_render_pass_validates_attachment_invariants() {
    let Some((device, _queue)) = open_metal() else { return };
    let color_ops = Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store };
    let ds_ops = Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store });

    let rt = make_tex_2d(&device, "rt", 4, 4, 1, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let rt_view = rt.create_view(&TextureViewDescriptor::default());
    let rt_big = make_tex_2d(&device, "rt_big", 8, 4, 1, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let rt_big_view = rt_big.create_view(&TextureViewDescriptor::default());
    let sampled = make_tex_2d(&device, "sampled_only", 4, 4, 1, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::TEXTURE_BINDING);
    let sampled_view = sampled.create_view(&TextureViewDescriptor::default());
    let msaa = make_tex_2d(&device, "msaa4", 4, 4, 1, 1, 4, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let msaa_view = msaa.create_view(&TextureViewDescriptor::default());
    let bgra = make_tex_2d(&device, "bgra", 4, 4, 1, 1, 1, TextureFormat::Bgra8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let bgra_view = bgra.create_view(&TextureViewDescriptor::default());
    let depth = make_tex_2d(&device, "depth", 4, 4, 1, 1, 1, TextureFormat::Depth32Float, TextureUsages::RENDER_ATTACHMENT);
    let depth_view = depth.create_view(&TextureViewDescriptor::default());
    let multi_mip = make_tex_2d(&device, "multi_mip", 4, 4, 2, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let multi_mip_view = multi_mip.create_view(&TextureViewDescriptor::default());
    let array_tex = make_tex_2d(&device, "array_tex", 4, 4, 1, 2, 1, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
    let array_single_layer_view = array_tex.create_view(&TextureViewDescriptor {
        base_array_layer: 1,
        array_layer_count: Some(1),
        ..Default::default()
    });
    let array_multi_layer_view = array_tex.create_view(&TextureViewDescriptor::default());
    let tex3d = device.create_texture(&exports::TextureDescriptor {
        label: Some("tex3d"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 2 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D3,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view3d = tex3d.create_view(&TextureViewDescriptor::default());

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());

    // 1. Missing RENDER_ATTACHMENT usage (repro #1 from #12208).
    expect_validation_error(&device, "TEXTURE_BINDING-only color view", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &sampled_view, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });

    // 2. depth_slice on 2D view (repro #2 from #12208) and missing / OOB depth_slice on 3D view.
    expect_validation_error(&device, "depth_slice Some(99) on 2D view", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view, depth_slice: Some(99), resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "3D view missing depth_slice", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view3d, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "3D view OOB depth_slice", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view3d, depth_slice: Some(2), resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    with_no_errors(&device, || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view3d, depth_slice: Some(1), resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });

    // 3. Empty pass, format class mismatch, multi-mip view, extent/sample mismatches, resolve rules.
    expect_validation_error(&device, "empty render pass", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor::default()));
    });
    expect_validation_error(&device, "depth texture in color slot", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &depth_view, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "color texture in depth-stencil slot", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            depth_stencil_attachment: Some(exports::RenderPassDepthStencilAttachment {
                view: &rt_view, depth_ops: ds_ops, stencil_ops: None,
            }),
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "multi-mip color attachment", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &multi_mip_view, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    with_no_errors(&device, || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &array_single_layer_view, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "multi-layer D2Array color attachment", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &array_multi_layer_view, depth_slice: None, resolve_target: None, ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "mismatched color extents", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[
                Some(exports::RenderPassColorAttachment { view: &rt_view, depth_slice: None, resolve_target: None, ops: color_ops }),
                Some(exports::RenderPassColorAttachment { view: &rt_big_view, depth_slice: None, resolve_target: None, ops: color_ops }),
            ],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "mismatched color sample counts", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[
                Some(exports::RenderPassColorAttachment { view: &rt_view, depth_slice: None, resolve_target: None, ops: color_ops }),
                Some(exports::RenderPassColorAttachment { view: &msaa_view, depth_slice: None, resolve_target: None, ops: color_ops }),
            ],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "resolve on single-sample color", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &rt_view, depth_slice: None, resolve_target: Some(&rt_view), ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "resolve format mismatch", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &msaa_view, depth_slice: None, resolve_target: Some(&bgra_view), ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "resolve extent mismatch", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &msaa_view, depth_slice: None, resolve_target: Some(&rt_big_view), ops: color_ops,
            })],
            ..Default::default()
        }));
    });
    expect_validation_error(&device, "resolve missing RENDER_ATTACHMENT", || {
        drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &msaa_view, depth_slice: None, resolve_target: Some(&sampled_view), ops: color_ops,
            })],
            ..Default::default()
        }));
    });

    // 4. Cross-device view ownership.
    if let Some((other_device, _)) = open_metal() {
        let foreign = make_tex_2d(&other_device, "foreign", 4, 4, 1, 1, 1, TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT);
        let foreign_view = foreign.create_view(&TextureViewDescriptor::default());
        expect_validation_error(&device, "cross-device color view", || {
            drop(enc.begin_render_pass(&exports::RenderPassDescriptor {
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &foreign_view, depth_slice: None, resolve_target: None, ops: color_ops,
                })],
                ..Default::default()
            }));
        });
    }
}
