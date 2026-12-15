//! What `wgpu::custom` costs on top of the Metal calls it makes. The `metal_dispatch`
//! example runs it, in the perf profile (Rune's unit tests need debug assertions).

#![allow(unsafe_code)]

use objc2_metal::{MTLClearColor, MTLCommandBuffer, MTLCommandEncoder, MTLCommandQueue, MTLLoadAction, MTLRenderPassDescriptor, MTLStoreAction};

use super::resource::{MetalBuffer, MetalTexture};
use super::*;

// The libc crate declares it for macOS only; iOS's libSystem has it too.
unsafe extern "C" {
    fn proc_pid_rusage(pid: libc::c_int, flavor: libc::c_int, buffer: *mut libc::c_void) -> libc::c_int;
}

fn instructions() -> u64 {
    // SAFETY: proc_pid_rusage fills the rusage_info_v4 it is handed for RUSAGE_INFO_V4.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        assert_eq!(proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V4, (&raw mut info).cast()), 0);
        info.ri_instructions
    }
}

/// Native Metal device/queue helper for integration tests.
#[doc(hidden)]
pub fn gpu() -> (wgpu::Device, wgpu::Queue) {
    let adapter = rune_core::task::block_on(instance().request_adapter(&Default::default())).unwrap();
    rune_core::task::block_on(adapter.request_device(&Default::default())).unwrap()
}

/// Enables `MTLStorageMode::Shared` sampled textures on any `Apple1`-capable device (including
/// paravirtual macOS CI GPUs) and returns `true` when enabled.
#[doc(hidden)]
pub fn enable_shared_textures(device: &wgpu::Device) -> bool {
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    if !shared.device.supportsFamily(objc2_metal::MTLGPUFamily::Apple1) {
        return false;
    }
    shared.set_shared_textures(true);
    true
}

#[doc(hidden)]
pub fn set_shared_textures(device: &wgpu::Device, enabled: bool) {
    device.as_custom::<MetalDevice>().unwrap().shared.set_shared_textures(enabled);
}

#[doc(hidden)]
pub fn shared_textures_enabled(device: &wgpu::Device) -> bool {
    device.as_custom::<MetalDevice>().unwrap().shared.shared_textures()
}

#[doc(hidden)]
pub fn default_shared_textures_expected(device: &wgpu::Device) -> bool {
    let shared = &device.as_custom::<MetalDevice>().unwrap().shared;
    crate::shared_texture::device_supports_shared_textures(
        shared.device.supportsFamily(objc2_metal::MTLGPUFamily::Apple1),
        &shared.device.name().to_string(),
    )
}

#[doc(hidden)]
pub fn blit_encoders(device: &wgpu::Device) -> u64 {
    device.as_custom::<MetalDevice>().unwrap().shared.blit_encoders()
}

#[doc(hidden)]
pub fn shared_texture_zeros(device: &wgpu::Device) -> u64 {
    device.as_custom::<MetalDevice>().unwrap().shared.shared_texture_zeros()
}

#[doc(hidden)]
pub fn last_submission_serial(device: &wgpu::Device) -> u64 {
    device.as_custom::<MetalDevice>().unwrap().shared.state.lock().last
}

#[doc(hidden)]
pub fn buffers_created(device: &wgpu::Device) -> u64 {
    device
        .as_custom::<MetalDevice>()
        .unwrap()
        .shared
        .buffers
        .load(std::sync::atomic::Ordering::Relaxed)
        .max(0) as u64
}

#[doc(hidden)]
pub fn texture_is_shared_storage(tex: &wgpu::Texture) -> bool {
    use objc2_metal::{MTLResource, MTLStorageMode};
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    raw.is_shared() && raw.raw.as_ref().is_some_and(|t| t.storageMode() == MTLStorageMode::Shared)
}

#[doc(hidden)]
pub fn texture_is_private_storage(tex: &wgpu::Texture) -> bool {
    use objc2_metal::{MTLResource, MTLStorageMode};
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    !raw.is_shared() && raw.raw.as_ref().is_some_and(|t| t.storageMode() == MTLStorageMode::Private)
}

#[doc(hidden)]
pub fn texture_is_lazy(tex: &wgpu::Texture) -> bool {
    tex.as_custom::<MetalTexture>().unwrap().raw.is_lazy()
}

#[doc(hidden)]
pub fn texture_has_uninit(tex: &wgpu::Texture) -> bool {
    tex.as_custom::<MetalTexture>().unwrap().raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit())
}

#[doc(hidden)]
pub fn texture_zero_count(tex: &wgpu::Texture) -> u64 {
    tex.as_custom::<MetalTexture>().unwrap().raw.zero_count()
}

#[doc(hidden)]
pub fn texture_has_uses_tracker(tex: &wgpu::Texture) -> bool {
    tex.as_custom::<MetalTexture>().unwrap().raw.uses.is_some()
}

#[doc(hidden)]
pub fn texture_active_uses(tex: &wgpu::Texture) -> usize {
    tex.as_custom::<MetalTexture>().unwrap().raw.uses.as_ref().map_or(0, |u| u.active())
}

/// Writes non-zero sentinel bytes directly into the underlying `MTLTexture` subresource without
/// touching `lazy_init`, proving that deferred zeroing overwrites dirty memory.
#[doc(hidden)]
pub fn pollute_subresource(tex: &wgpu::Texture, mip: u32, layer: u32, byte: u8) {
    use objc2_metal::{MTLOrigin, MTLRegion, MTLSize, MTLTexture};
    let raw = &tex.as_custom::<MetalTexture>().unwrap().raw;
    let mtl = raw.raw.as_ref().expect("valid MTLTexture");
    let block = raw.format.block_copy_size(None).expect("uncompressed format") as usize;
    let (w, h) = ((mtl.width() >> mip as usize).max(1), (mtl.height() >> mip as usize).max(1));
    let row = w * block;
    let dirty = vec![byte; row * h];
    let ptr = std::ptr::NonNull::new(dirty.as_ptr().cast_mut()).expect("non-null slice").cast::<core::ffi::c_void>();
    let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
    // SAFETY: `dirty` holds `w * h * block` bytes matching `region` at `(mip, layer)`.
    unsafe { mtl.replaceRegion_mipmapLevel_slice_withBytes_bytesPerRow_bytesPerImage(region, mip as usize, layer as usize, ptr, row, 0); }
}

/// Waits until Metal completes every command buffer submitted so far, without retiring any.
#[doc(hidden)]
pub fn complete_unretired(device: &wgpu::Device) {
    let shared = &device.as_custom::<MetalDevice>().unwrap().shared;
    for (_, cb) in shared.pending_cbs() {
        cb.waitUntilCompleted();
    }
}

pub(super) fn clear<'e>(encoder: &'e mut wgpu::CommandEncoder, view: &wgpu::TextureView) -> wgpu::RenderPass<'e> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("hud"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view, resolve_target: None, depth_slice: None,
            ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.0, g: 0.0, b: 0.2, a: 0.4 }), store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    })
}

/// The HUD's frame (a cleared pass, `writes` uniform writes, a submit) through wgpu's API into
/// this backend, against the same Metal calls made directly, offscreen. Prints the medians of 4
/// alternating rounds in instructions per frame.
#[doc(hidden)]
pub fn dispatch_overhead() {
    const FRAMES: u64 = 3000;
    let (device, queue) = gpu();
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 720, height: 160, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1,
        dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Bgra8UnormSrgb, usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    let uniforms = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 256, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
    // Direct submissions commit unretained command buffers with an empty Keep, so drain all GPU
    // work before `uniforms` and `target` drop and mark their Metal storage purgeable-empty.
    struct DrainBeforeDrop<'a>(&'a wgpu::Device);
    impl Drop for DrainBeforeDrop<'_> {
        fn drop(&mut self) { let _ = self.0.poll(wgpu::PollType::wait_indefinitely()); }
    }
    let _drain = DrainBeforeDrop(&device);
    let shared = device.as_custom::<MetalDevice>().unwrap().shared.clone();
    let raw_target = target.as_custom::<MetalTexture>().unwrap().raw.raw.clone().unwrap();
    let raw_uniforms = uniforms.as_custom::<MetalBuffer>().unwrap().raw().unwrap();
    let data = [0.5f32; 64];
    let bytes: &[u8] = bytemuck::cast_slice(&data);
    let via_wgpu = |writes: usize| {
        shared.pace();
        let view = target.create_view(&Default::default());
        let mut encoder = device.create_command_encoder(&Default::default());
        drop(clear(&mut encoder, &view));
        for _ in 0..writes { queue.write_buffer(&uniforms, 0, bytes); }
        queue.submit([encoder.finish()]);
    };
    let direct = |writes: usize| {
        shared.pace();
        let cb = shared.queue.commandBufferWithUnretainedReferences().unwrap();
        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: index 0 always exists.
        let color = unsafe { pass.colorAttachments().objectAtIndexedSubscript(0) };
        color.setTexture(Some(&raw_target));
        color.setLoadAction(MTLLoadAction::Clear);
        color.setClearColor(MTLClearColor { red: 0.0, green: 0.0, blue: 0.2, alpha: 0.4 });
        color.setStoreAction(MTLStoreAction::Store);
        cb.renderCommandEncoderWithDescriptor(&pass).unwrap().endEncoding();
        for _ in 0..writes { raw_uniforms.write(0, bytes); }
        shared.commit(cb);
    };
    let measure = |f: &dyn Fn(usize), writes| {
        for _ in 0..200 { f(writes); }
        let start = instructions();
        for _ in 0..FRAMES { f(writes); }
        (instructions() - start) as f64 / FRAMES as f64 / 1e3
    };
    let mut runs: [Vec<f64>; 4] = Default::default();
    for _ in 0..4 {
        for writes in [0, 1] {
            runs[writes * 2].push(measure(&via_wgpu, writes));
            runs[writes * 2 + 1].push(measure(&direct, writes));
        }
    }
    let median = |mut v: Vec<f64>| { v.sort_by(f64::total_cmp); (v[1] + v[2]) / 2.0 };
    for writes in [0, 1] {
        let (w, d) = (median(runs[writes * 2].clone()), median(runs[writes * 2 + 1].clone()));
        println!("writes={writes} kinstr/frame: wgpu::custom {w:.1}, direct {d:.1}, custom adds {:.1} (rounds {:.1?} vs {:.1?})",
            w - d, runs[writes * 2], runs[writes * 2 + 1]);
    }
}
