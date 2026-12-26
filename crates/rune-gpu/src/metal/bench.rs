//! What `crate::custom` costs on top of the Metal calls it makes. The `metal_dispatch`
//! example runs it, in the perf profile (Rune's unit tests need debug assertions).

#![allow(unsafe_code)]

use rune_objc::metal::{MTLClearColor, MTLGPUFamily, MTLLoadAction, MTLOrigin, MTLRegion, MTLRenderPassDescriptor, MTLSize, MTLStorageMode, MTLStoreAction};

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
pub fn gpu() -> (crate::Device, crate::Queue) {
    let adapter = rune_core::task::block_on(instance().request_adapter(&Default::default())).unwrap();
    rune_core::task::block_on(adapter.request_device(&Default::default())).unwrap()
}

/// Enables `MTLStorageMode::Shared` sampled textures on any `Apple1`-capable device (including
/// paravirtual macOS CI GPUs) and returns `true` when enabled.
#[doc(hidden)]
pub fn enable_shared_textures(device: &crate::Device) -> bool {
    let shared = super::as_metal_device(device).unwrap().shared.clone();
    if !shared.device.supports_family(MTLGPUFamily::Apple1) {
        return false;
    }
    shared.set_shared_textures(true);
    true
}

#[doc(hidden)]
pub fn set_shared_textures(device: &crate::Device, enabled: bool) {
    super::as_metal_device(device).unwrap().shared.set_shared_textures(enabled);
}

#[doc(hidden)]
pub fn shared_textures_enabled(device: &crate::Device) -> bool {
    super::as_metal_device(device).unwrap().shared.shared_textures()
}

#[doc(hidden)]
pub fn default_shared_textures_expected(device: &crate::Device) -> bool {
    let shared = &super::as_metal_device(device).unwrap().shared;
    crate::shared_texture::device_supports_shared_textures(
        shared.device.supports_family(MTLGPUFamily::Apple1),
        &shared.device.name().to_string(),
    )
}

#[doc(hidden)]
pub fn blit_encoders(device: &crate::Device) -> u64 {
    super::as_metal_device(device).unwrap().shared.blit_encoders()
}

#[doc(hidden)]
pub fn shared_texture_zeros(device: &crate::Device) -> u64 {
    super::as_metal_device(device).unwrap().shared.shared_texture_zeros()
}

#[doc(hidden)]
pub fn last_submission_serial(device: &crate::Device) -> u64 {
    super::as_metal_device(device).unwrap().shared.state.lock().last
}

#[doc(hidden)]
pub fn buffers_created(device: &crate::Device) -> u64 {
    super::as_metal_device(device)
        .unwrap()
        .shared
        .buffers
        .load(std::sync::atomic::Ordering::Relaxed)
        .max(0) as u64
}

#[doc(hidden)]
pub fn texture_is_shared_storage(tex: &crate::Texture) -> bool {
    let raw = &super::as_metal_texture(tex).unwrap().raw;
    raw.is_shared() && raw.raw.as_ref().is_some_and(|t| t.storage_mode() == MTLStorageMode::Shared)
}

#[doc(hidden)]
pub fn texture_is_private_storage(tex: &crate::Texture) -> bool {
    let raw = &super::as_metal_texture(tex).unwrap().raw;
    !raw.is_shared() && raw.raw.as_ref().is_some_and(|t| t.storage_mode() == MTLStorageMode::Private)
}

#[doc(hidden)]
pub fn texture_is_lazy(tex: &crate::Texture) -> bool {
    super::as_metal_texture(tex).unwrap().raw.is_lazy()
}

#[doc(hidden)]
pub fn texture_has_uninit(tex: &crate::Texture) -> bool {
    super::as_metal_texture(tex).unwrap().raw.lazy_init.as_ref().is_some_and(|l| l.has_uninit())
}

#[doc(hidden)]
pub fn texture_zero_count(tex: &crate::Texture) -> u64 {
    super::as_metal_texture(tex).unwrap().raw.zero_count()
}

#[doc(hidden)]
pub fn texture_has_uses_tracker(tex: &crate::Texture) -> bool {
    super::as_metal_texture(tex).unwrap().raw.uses.is_some()
}

#[doc(hidden)]
pub fn texture_active_uses(tex: &crate::Texture) -> usize {
    super::as_metal_texture(tex).unwrap().raw.uses.as_ref().map_or(0, |u| u.active())
}

/// Writes non-zero sentinel bytes directly into the underlying `MTLTexture` subresource without
/// touching `lazy_init`, proving that deferred zeroing overwrites dirty memory.
#[doc(hidden)]
pub fn pollute_subresource(tex: &crate::Texture, mip: u32, layer: u32, byte: u8) {
    let raw = &super::as_metal_texture(tex).unwrap().raw;
    let mtl = raw.raw.as_ref().expect("valid MTLTexture");
    let block = raw.format.block_copy_size(None).expect("uncompressed format") as usize;
    let (w, h) = ((mtl.width() >> mip as usize).max(1), (mtl.height() >> mip as usize).max(1));
    let row = w * block;
    let dirty = vec![byte; row * h];
    let ptr = dirty.as_ptr().cast::<core::ffi::c_void>();
    let region = MTLRegion { origin: MTLOrigin { x: 0, y: 0, z: 0 }, size: MTLSize { width: w, height: h, depth: 1 } };
    // SAFETY: `dirty` holds `w * h * block` bytes matching `region` at `(mip, layer)`.
    unsafe { mtl.replace_region(region, mip as usize, layer as usize, ptr, row, 0); }
}

/// Waits until Metal completes every command buffer submitted so far, without retiring any.
#[doc(hidden)]
pub fn complete_unretired(device: &crate::Device) {
    let shared = &super::as_metal_device(device).unwrap().shared;
    for (_, cb) in shared.pending_cbs() {
        // SAFETY: `pending_cbs` returns committed command buffers from `st.retire`.
        unsafe { cb.wait_until_completed() };
    }
}

pub(super) fn clear<'e>(encoder: &'e mut crate::CommandEncoder, view: &crate::TextureView) -> crate::RenderPass<'e> {
    encoder.begin_render_pass(&crate::RenderPassDescriptor {
        label: Some("hud"),
        color_attachments: &[Some(crate::RenderPassColorAttachment {
            view, resolve_target: None, depth_slice: None,
            ops: crate::Operations { load: crate::LoadOp::Clear(crate::Color { r: 0.0, g: 0.0, b: 0.2, a: 0.4 }), store: crate::StoreOp::Store },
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
    let target = device.create_texture(&crate::TextureDescriptor {
        label: None, size: crate::Extent3d { width: 720, height: 160, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1,
        dimension: crate::TextureDimension::D2, format: crate::TextureFormat::Bgra8UnormSrgb, usage: crate::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    let uniforms = device.create_buffer(&crate::BufferDescriptor { label: None, size: 256, usage: crate::BufferUsages::UNIFORM | crate::BufferUsages::COPY_DST, mapped_at_creation: false });
    // Direct submissions commit unretained command buffers with an empty Keep, so drain all GPU
    // work before `uniforms` and `target` drop and mark their Metal storage purgeable-empty.
    struct DrainBeforeDrop<'a>(&'a crate::Device);
    impl Drop for DrainBeforeDrop<'_> {
        fn drop(&mut self) { self.0.poll(crate::PollType::wait_indefinitely()).ok(); }
    }
    let _drain = DrainBeforeDrop(&device);
    let shared = super::as_metal_device(&device).unwrap().shared.clone();
    let raw_target = super::as_metal_texture(&target).unwrap().raw.raw.clone().unwrap();
    let raw_uniforms = super::as_metal_buffer(&uniforms).unwrap().raw().unwrap();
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
        // SAFETY: `_drain` waits for all submitted GPU work before `uniforms` and `target` drop.
        let cb = unsafe { shared.queue.command_buffer_with_unretained_references() }.unwrap();
        let pass = MTLRenderPassDescriptor::new();
        // SAFETY: index 0 always exists.
        let color = unsafe { pass.color_attachments().object_at_indexed_subscript(0) };
        color.set_texture(Some(&raw_target));
        color.set_load_action(MTLLoadAction::Clear);
        color.set_clear_color(MTLClearColor { red: 0.0, green: 0.0, blue: 0.2, alpha: 0.4 });
        color.set_store_action(MTLStoreAction::Store);
        // SAFETY: `cb` is freshly created with no active encoder, `pass` targets valid
        // `raw_target`, and the encoder is ended once immediately.
        unsafe { cb.render_command_encoder(&pass).unwrap().end_encoding() };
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
    let median = |mut v: Vec<f64>| {
        rune_core::sort::small_sort_unstable_by(&mut v, |a, b| a.total_cmp(b).is_lt());
        (v[1] + v[2]) / 2.0
    };
    for writes in [0, 1] {
        let (w, d) = (median(runs[writes * 2].clone()), median(runs[writes * 2 + 1].clone()));
        println!("writes={writes} kinstr/frame: crate::custom {w:.1}, direct {d:.1}, custom adds {:.1} (rounds {:.1?} vs {:.1?})",
            w - d, runs[writes * 2], runs[writes * 2 + 1]);
    }
}
