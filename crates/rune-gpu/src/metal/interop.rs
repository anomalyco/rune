//! Public and crate-internal native Apple Metal interop helpers (`raw_device`, shared
//! unified-memory texture operations, mipmap blit, EDR/compact wide-color, and frame pacing).

#![allow(unsafe_code)]

use objc2::runtime::ProtocolObject;
use objc2_metal::MTLDevice;
#[cfg(wgpu_backend)]
use wgpu::custom::*;

use super::{
    EdrMetadata, MetalDevice, Obj, Owner, clear, encode, exports,
    format, resource, shader, submit, surface, write_check,
};
#[cfg(wgpu_backend)]
use super::{MetalAdapter, MetalInstance, queue};
#[cfg(feature = "metal-wgsl-compiler")]
use super::wgsl_compiler;

pub use super::builtin::{
    builtin_misses, drop_builtin_shader_library, register_builtin_library,
    register_effects_metallib,
};
pub use super::surface::set_surface_frame_latency;
#[cfg(feature = "metal-wgsl-compiler")]
pub use super::wgsl_compiler::render_msl;
pub use crate::MetalTimeoutReason;

#[inline]
#[cfg(direct_metal)]
pub(super) fn as_metal_device(device: &crate::Device) -> Option<&MetalDevice> { Some(&device.0) }
#[inline]
#[cfg(wgpu_backend)]
pub(super) fn as_metal_device(device: &crate::Device) -> Option<&MetalDevice> { device.as_custom::<MetalDevice>() }
#[inline]
#[cfg(not(any(direct_metal, wgpu_backend)))]
pub(super) fn as_metal_device(_device: &crate::Device) -> Option<&MetalDevice> { None }

#[inline]
#[cfg(direct_metal)]
pub(super) fn as_metal_texture(texture: &crate::Texture) -> Option<&resource::MetalTexture> { Some(&texture.raw) }
#[inline]
#[cfg(wgpu_backend)]
pub(super) fn as_metal_texture(texture: &crate::Texture) -> Option<&resource::MetalTexture> { texture.as_custom::<resource::MetalTexture>() }
#[inline]
#[cfg(not(any(direct_metal, wgpu_backend)))]
pub(super) fn as_metal_texture(_texture: &crate::Texture) -> Option<&resource::MetalTexture> { None }

#[inline]
#[cfg(direct_metal)]
pub(super) fn as_metal_buffer(buffer: &crate::Buffer) -> Option<&resource::MetalBuffer> { Some(&buffer.raw) }
#[inline]
#[cfg(wgpu_backend)]
pub(super) fn as_metal_buffer(buffer: &crate::Buffer) -> Option<&resource::MetalBuffer> { buffer.as_custom::<resource::MetalBuffer>() }
#[inline]
#[cfg(not(any(direct_metal, wgpu_backend)))]
pub(super) fn as_metal_buffer(_buffer: &crate::Buffer) -> Option<&resource::MetalBuffer> { None }

#[inline]
#[cfg(direct_metal)]
pub(super) fn as_metal_surface<'s>(surface: &'s crate::Surface<'_>) -> Option<&'s surface::MetalSurface> { Some(&surface.raw) }
#[inline]
#[cfg(wgpu_backend)]
pub(super) fn as_metal_surface<'s>(surface: &'s crate::Surface<'_>) -> Option<&'s surface::MetalSurface> { surface.as_custom::<surface::MetalSurface>() }
#[inline]
#[cfg(not(any(direct_metal, wgpu_backend)))]
pub(super) fn as_metal_surface<'s>(_surface: &'s crate::Surface<'_>) -> Option<&'s surface::MetalSurface> { None }

#[inline]
#[cfg(direct_metal)]
pub(super) fn as_metal_encoder(encoder: &crate::CommandEncoder) -> Option<&encode::MetalEncoder> { Some(&encoder.raw) }
#[inline]
#[cfg(wgpu_backend)]
pub(super) fn as_metal_encoder(encoder: &crate::CommandEncoder) -> Option<&encode::MetalEncoder> { encoder.as_custom::<encode::MetalEncoder>() }
#[inline]
#[cfg(not(any(direct_metal, wgpu_backend)))]
pub(super) fn as_metal_encoder(_encoder: &crate::CommandEncoder) -> Option<&encode::MetalEncoder> { None }

/// The Metal device under `device`, when it's this backend's.
pub fn raw_device(device: &crate::Device) -> Option<&ProtocolObject<dyn MTLDevice>> {
    as_metal_device(device).map(|d| &*d.shared.device)
}

/// Stable per-device identity for this backend's `MetalDevice` (address of its shared state
/// `Arc<Shared>`), distinct per live device even when two devices wrap the same system `MTLDevice`.
pub fn device_identity(device: &crate::Device) -> Option<usize> {
    as_metal_device(device).map(|d| std::sync::Arc::as_ptr(&d.shared).addr())
}

/// Before the passes `encoder` records next, the GPU waits until `event` reaches `value`
/// (`encodeWaitForEvent`): for work another queue, device or API signals. A wait Metal gives up on
/// fails the command buffer, which loses the device, so wait only for a signal that will come.
/// False if `encoder` isn't this backend's.
pub fn wait_for_event(encoder: &mut crate::CommandEncoder, event: &ProtocolObject<dyn objc2_metal::MTLEvent>, value: u64) -> bool {
    as_metal_encoder(encoder).map(|e| e.wait_for_event(event, value)).is_some()
}

/// Once all of `encoder`'s work has finished, the GPU sets `event` to `value`
/// (`encodeSignalEvent`, encoded at `finish`): for another queue, device or API to wait on. False
/// if `encoder` isn't this backend's.
pub fn signal_event_on_finish(encoder: &mut crate::CommandEncoder, event: &ProtocolObject<dyn objc2_metal::MTLEvent>, value: u64) -> bool {
    as_metal_encoder(encoder).map(|e| e.signal_on_finish(event, value)).is_some()
}

#[inline]
pub(crate) fn encoder_id(encoder: &crate::CommandEncoder) -> Option<u64> {
    as_metal_encoder(encoder).map(encode::MetalEncoder::id)
}

/// Generates mip levels `1..texture.mip_level_count()` from mip 0 using Metal's hardware blit
/// encoder (`-[MTLBlitCommandEncoder generateMipmapsForTexture:]`).
///
/// Supports single-sample `2D` (including `2DArray`, `Cube`, and `CubeArray`) and `3D` textures
/// whose pixel format satisfies [`crate::mipmap::supports_metal_blit_format`] for the device's
/// enabled features. Returns `Ok(true)` when encoded on Rune's native Metal backend (or when
/// `mip_level_count <= 1`), `Ok(false)` when neither `encoder` nor `texture` belongs to this
/// backend, and `Err(MipmapError)` for unsupported formats (including sRGB, integer, compressed,
/// and depth/stencil), `1D` or multisampled textures, invalid textures, or cross-device handles.
/// For automatic fallback to linear-space bilinear render passes on `wgpu` and sRGB textures, use
/// [`crate::MipmapGenerator`] or [`crate::generate_mipmaps`].
pub fn generate_mipmaps(encoder: &mut crate::CommandEncoder, texture: &crate::Texture) -> Result<bool, crate::MipmapError> {
    clear::encode_generate_mipmaps(encoder, texture)
}

pub(crate) fn check_same_native_device(
    device: &crate::Device,
    encoder: &crate::CommandEncoder,
    texture: &crate::Texture,
) -> Result<bool, crate::MipmapError> {
    clear::check_same_native_device(device, encoder, texture)
}

pub(crate) fn texture_is_valid(texture: &crate::Texture) -> bool {
    clear::texture_is_valid(texture)
}

/// Applies `-[MTLResource setPurgeableState:]` to `texture` when it belongs to Rune's native
/// Metal backend, returning the previous purgeable state (or `None` for non-native/invalid
/// textures).
pub(crate) fn set_texture_purgeable(
    texture: &crate::Texture,
    state: crate::PurgeableState,
) -> Option<crate::PurgeableState> {
    let tex = as_metal_texture(texture)?;
    let raw = tex.raw.raw.as_ref()?;
    let prev = objc2_metal::MTLResource::setPurgeableState(&**raw, state.to_mtl());
    Some(crate::PurgeableState::from_mtl(prev))
}

/// A texture over `raw`, made on `raw_device`'s device and matching `desc`, which `owner` keeps valid.
#[cfg(direct_metal)]
pub fn texture_from_raw(raw: Obj<dyn objc2_metal::MTLTexture>, desc: &crate::TextureDescriptor<'_>, owner: Owner) -> crate::Texture {
    let view_fmts: Vec<wgpu::TextureFormat> = desc
        .view_formats
        .iter()
        .copied()
        .map(exports::convert::to_wgpu_texture_format)
        .collect();
    let wgpu_desc = wgpu::TextureDescriptor {
        label: desc.label,
        size: exports::convert::to_wgpu_extent(desc.size),
        mip_level_count: desc.mip_level_count,
        sample_count: desc.sample_count,
        dimension: exports::convert::to_wgpu_texture_dim(desc.dimension),
        format: exports::convert::to_wgpu_texture_format(desc.format),
        usage: exports::convert::to_wgpu_texture_usages(desc.usage),
        view_formats: &view_fmts,
    };
    exports::Texture { raw: std::sync::Arc::new(resource::MetalTexture::from_raw(raw, &wgpu_desc, owner)) }
}

/// A texture over `raw`, made on `raw_device`'s device and matching `desc`, which `owner` keeps valid.
#[cfg(wgpu_backend)]
pub fn texture_from_raw(raw: Obj<dyn objc2_metal::MTLTexture>, desc: &wgpu::TextureDescriptor<'_>, owner: Owner) -> wgpu::Texture {
    wgpu::Texture::from_custom(resource::MetalTexture::from_raw(raw, desc, owner), desc)
}

/// Whether `module`, made on this backend, can make pipelines from all its entry points: false
/// for a precompiled library Metal refused or that lacks one of them.
pub fn module_ready(module: &crate::ShaderModule) -> bool {
    #[cfg(direct_metal)]
    {
        module.ready()
    }
    #[cfg(wgpu_backend)]
    {
        module.as_custom::<shader::ShaderModule>().is_some_and(shader::ShaderModule::ready)
    }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    {
        let _ = module;
        false
    }
}

/// Registers the runtime WGSL->MSL compiler hook (`naga`) for custom shaders (no-op when `metal-wgsl-compiler` is off).
#[inline]
pub fn register_wgsl_compiler() { #[cfg(feature = "metal-wgsl-compiler")] wgsl_compiler::register(); }

/// Whether the runtime WGSL->MSL compiler hook has been registered in this process.
#[doc(hidden)]
#[inline]
pub fn wgsl_compiler_registered() -> bool { shader::wgsl_compiler_hooks().is_some() }



/// The wgpu features this backend can offer when supported by the `MTLDevice`: a compositor
/// that wants others draws with wgpu unless the app or `RUNE_GPU_BACKEND` asked for this
/// backend (`backend::wgpu_for`).
#[cfg(feature = "metal-ray-query")]
#[cfg_attr(not(any(test, all(wgpu_backend, feature = "wgpu-metal-fallback"))), allow(dead_code))]
pub(crate) const FEATURES: wgpu::Features = crate::features::METAL_FEATURES;

#[cfg(not(feature = "metal-ray-query"))]
#[cfg_attr(not(any(test, all(wgpu_backend, feature = "wgpu-metal-fallback"))), allow(dead_code))]
pub(crate) const FEATURES: wgpu::Features =
    crate::features::METAL_FEATURES.difference(wgpu::Features::EXPERIMENTAL_RAY_QUERY);

/// The most immediate data a pipeline takes: what `setVertexBytes` and `setFragmentBytes` copy.
pub(super) const MAX_IMMEDIATE_SIZE: u32 = 4096;

/// Whether `instance` is this backend's.
pub fn owns_instance(instance: &crate::Instance) -> bool {
    #[cfg(direct_metal)]
    { let _ = instance; true }
    #[cfg(wgpu_backend)]
    { instance.as_custom::<MetalInstance>().is_some() }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    { let _ = instance; false }
}

/// Whether `adapter` is this backend's.
pub(crate) fn owns_adapter(adapter: &crate::Adapter) -> bool {
    #[cfg(direct_metal)]
    { let _ = adapter; true }
    #[cfg(wgpu_backend)]
    { adapter.as_custom::<MetalAdapter>().is_some() }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    { let _ = adapter; false }
}

/// Whether this backend draws: the default, unless `App::gpu_backend` or `RUNE_GPU_BACKEND`
/// picks wgpu.
pub fn enabled() -> bool {
    crate::backend::current() == crate::GpuBackend::Metal
}

/// Whether `device` is this native Metal backend and allocates sampled textures in
/// `MTLStorageMode::Shared` (physical Apple Silicon unified memory).
pub fn uses_shared_textures(device: &crate::Device) -> bool {
    as_metal_device(device).is_some_and(|d| d.shared.shared_textures())
}

/// Process-wide count of `MTLBlitCommandEncoder` instances created on Rune's native Metal backend.
pub fn blit_encoders_created() -> u64 {
    submit::blit_encoders_created()
}

/// Per-device count of `MTLBlitCommandEncoder` instances created on `device` when it belongs to
/// Rune's native Metal backend (0 otherwise).
pub fn device_blit_encoders_created(device: &crate::Device) -> u64 {
    as_metal_device(device).map_or(0, |d| d.shared.blit_encoders())
}

/// Process-wide count of blocking GPU waits inside `Shared::wait_texture_idle`.
pub fn shared_texture_waits() -> u64 {
    submit::shared_texture_waits()
}

/// Non-blocking reap of completed command buffers on `device` without running user callbacks.
pub fn reap_shared_device(device: &crate::Device) {
    if let Some(d) = as_metal_device(device) {
        d.shared.reap();
    }
}

/// Eagerly zero-initializes mip 0 of a newly created `Shared` texture while `uses == 0` so
/// future disjoint `replaceRegion` writes never observe uninitialized lazy-init state.
pub fn init_shared_texture_zero(texture: &crate::Texture) {
    let Some(tex) = as_metal_texture(texture) else { return };
    let Some(shared) = &tex.shared else { return };
    if !tex.raw.is_valid() || !tex.raw.is_shared() {
        return;
    }
    if let Some(lazy) = &tex.raw.lazy_init && lazy.has_uninit() {
        if tex.raw.uses.as_ref().is_some_and(|u| u.active() != 0) {
            return;
        }
        let range = crate::lazy_init::SubresourceRange::single(0, 0);
        lazy.step_with(crate::lazy_init::Event::Read(range), |effects| {
            for effect in effects {
                if let crate::lazy_init::Effect::ClearSubresource(sub) = effect {
                    encode::zero_shared_subresource(shared, &tex.raw, sub);
                }
            }
        });
    }
}

/// Copies `[x..x+width, y..y+height)` from a GPU-read-only `Shared` texture `src` into an idle
/// `Shared` texture `dst` in unified memory with zero GPU waits and zero blits.
pub fn copy_shared_texture_rect(
    src: &crate::Texture,
    dst: &crate::Texture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> bool {
    let Some(src_tex) = as_metal_texture(src) else { return false };
    let Some(dst_tex) = as_metal_texture(dst) else { return false };
    if !is_shared_texture_idle(dst) {
        return false;
    }
    clear::copy_shared_texture_rect(&src_tex.raw, &dst_tex.raw, x, y, width, height)
}

/// Captures a non-blocking per-submission completion fence for `texture`.
pub fn shared_texture_fence(texture: &crate::Texture) -> crate::SharedTextureFence {
    let Some(tex) = as_metal_texture(texture) else {
        return crate::SharedTextureFence::Idle;
    };
    if !tex.raw.is_shared() {
        return crate::SharedTextureFence::Idle;
    }
    tex.raw
        .uses
        .as_ref()
        .map_or(crate::SharedTextureFence::Idle, |u| u.capture_fence())
}

/// Non-blocking check advancing `fence` and returning `true` once all GPU submissions covered
/// by `fence` have signaled completion, even while newer frames keep sampling `texture`.
pub fn is_shared_texture_fence_complete(
    texture: &crate::Texture,
    fence: &mut crate::SharedTextureFence,
) -> bool {
    if matches!(*fence, crate::SharedTextureFence::Idle) {
        return true;
    }
    let Some(tex) = as_metal_texture(texture) else {
        *fence = crate::SharedTextureFence::Idle;
        return true;
    };
    if !tex.raw.is_shared() {
        *fence = crate::SharedTextureFence::Idle;
        return true;
    }
    let Some(uses) = tex.raw.uses.as_ref() else {
        *fence = crate::SharedTextureFence::Idle;
        return true;
    };
    let signaled = tex
        .shared
        .as_ref()
        .map_or(u64::MAX, |s| objc2_metal::MTLSharedEvent::signaledValue(&*s.event));
    uses.is_fence_complete(signaled, fence)
}

/// Returns `true` unless `texture` is a native Metal `Shared` texture currently referenced by
/// an open encoder, finished command buffer, queued upload, or in-flight GPU submission.
/// Reaps already-completed command buffers without running callbacks; never blocks on the GPU.
pub fn is_shared_texture_idle(texture: &crate::Texture) -> bool {
    let Some(tex) = as_metal_texture(texture) else {
        return true;
    };
    if !tex.raw.is_shared() {
        return true;
    }
    let Some(uses) = tex.raw.uses.as_ref() else {
        return true;
    };
    if uses.active() == 0 {
        return true;
    }
    if let Some(shared) = &tex.shared {
        shared.reap();
    }
    uses.active() == 0
}

/// Writes `data` into a disjoint, never-yet-sampled region of an Apple Silicon `Shared` texture
/// directly via `replaceRegion`, without waiting on whole-texture in-flight GPU work or opening an
/// `MTLBlitCommandEncoder` (#6505).
///
/// Caller guarantees no currently in-flight or recorded GPU command buffer samples any texel or
/// block inside `[origin .. origin + size)` at `mip_level`. Returns `false` if `texture` is not
/// a native Metal `Shared` texture, validation fails, or uninitialized lazy-clear state cannot be
/// cleared safely without racing in-flight GPU work.
pub fn write_shared_texture_disjoint(
    texture: &crate::Texture,
    mip_level: u32,
    origin: crate::Origin3d,
    data: &[u8],
    layout: crate::TexelCopyBufferLayout,
    size: crate::Extent3d,
) -> bool {
    let Some(tex) = as_metal_texture(texture) else {
        return false;
    };
    let Some(shared) = &tex.shared else {
        return false;
    };
    if !tex.raw.is_valid() || !tex.raw.is_shared() {
        return false;
    }
    #[cfg(not(wgpu_backend))]
    let (origin, layout, size, usage) = (
        exports::convert::to_wgpu_origin(origin),
        exports::convert::to_wgpu_texel_layout(layout),
        exports::convert::to_wgpu_extent(size),
        exports::convert::to_wgpu_texture_usages(texture.usage()),
    );
    #[cfg(wgpu_backend)]
    let usage = texture.usage();
    let place = write_check::Place {
        target: write_check::Target::of(&tex.raw),
        usage,
        mip: mip_level,
        aspect: wgpu::TextureAspect::All,
        origin,
    };
    let span = match write_check::check_write(place, size, layout, data.len()) {
        Ok(Some(span)) => span,
        Ok(None) => return true,
        Err(_) => return false,
    };
    if let Some(lazy) = &tex.raw.lazy_init
        && lazy.has_uninit()
    {
        // Only zero uninitialized subresources when no command buffer references the texture yet.
        if tex.raw.uses.as_ref().is_some_and(|u| u.active() != 0) {
            return false;
        }
        let range = encode::copy_range(&tex.raw, mip_level, origin, size);
        let event = if encode::is_full_mip(&tex.raw, mip_level, origin, size) {
            crate::lazy_init::Event::WriteFull(range)
        } else {
            crate::lazy_init::Event::WritePartial(range)
        };
        lazy.step_with(event, |effects| {
            for effect in effects {
                if let crate::lazy_init::Effect::ClearSubresource(sub) = effect {
                    encode::zero_shared_subresource(shared, &tex.raw, sub);
                }
            }
            encode::replace_texture(&tex.raw, mip_level, origin, data, span, size);
        });
        return true;
    }
    encode::replace_texture(&tex.raw, mip_level, origin, data, span, size);
    true
}

pub(crate) fn init_direct_hooks() {
    #[cfg(all(feature = "metal-wgsl-compiler", any(debug_assertions, test, feature = "wgpu-metal-fallback")))]
    register_wgsl_compiler();
    crate::direct::set_direct(write_in_place);
    crate::direct::set_direct_texture_rect(write_texture_rect_in_place);
    crate::direct::set_direct_copy_texture_rows(copy_texture_rows_in_place);
}

pub fn instance() -> crate::Instance {
    init_direct_hooks();
    #[cfg(direct_metal)]
    {
        exports::Instance::default()
    }
    #[cfg(wgpu_backend)]
    {
        wgpu::Instance::from_custom(MetalInstance)
    }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    {
        crate::Instance::default()
    }
}

/// Whether `queue` is this backend's.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn owns(queue: &crate::Queue) -> bool {
    #[cfg(direct_metal)]
    { let _ = queue; true }
    #[cfg(wgpu_backend)]
    { queue.as_custom::<queue::MetalQueue>().is_some() }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    { let _ = queue; false }
}

pub(super) fn write_metal_buffer_in_place(b: &resource::MetalBuffer, offset: u64, data: &[u8]) -> bool {
    if !b.store.is_valid() { return true }
    if offset.checked_add(data.len() as u64).is_none_or(|end| end > b.store.size()) { return false }
    b.store.write_ahead(&b.shared, offset, data, || true)
}

/// Staging's in-place writer: a Metal buffer the GPU only reads takes writes into its storage.
fn write_in_place(buffer: &crate::Buffer, offset: u64, data: &[u8]) -> bool {
    let Some(b) = as_metal_buffer(buffer) else { return false };
    write_metal_buffer_in_place(b, offset, data)
}

/// Staging's in-place texture rectangle writer: an Apple Silicon shared texture takes an
/// arbitrary sub-rectangle via `replaceRegion`, waiting for committed in-flight GPU work
/// referencing it instead of falling back to a blit encoder, and falling back only while an
/// unsubmitted encoder or queued upload still references it.
fn write_texture_rect_in_place(texture: &crate::Texture, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> bool {
    let Some(tex) = as_metal_texture(texture) else { return false };
    let Some(shared) = &tex.shared else { return false };
    if !tex.raw.wait_idle(shared) { return false }
    encode::replace_texture_rect(shared, &tex.raw, x, y, width, height, data)
}

/// Staging's in-place row copier for growing Apple Silicon `MTLStorageMode::Shared` image shelf
/// textures: copies rows `0..rows` via `getBytes` + `replaceRegion` without `COPY_SRC` or
/// opening an `MTLBlitCommandEncoder` (#3806, #6107).
fn copy_texture_rows_in_place(src: &crate::Texture, dst: &crate::Texture, rows: u32) -> bool {
    let Some(src_tex) = as_metal_texture(src) else { return false };
    let Some(dst_tex) = as_metal_texture(dst) else { return false };
    if !src_tex.raw.is_shared() || !dst_tex.raw.is_shared() { return false }
    if !is_shared_texture_idle(src) || !is_shared_texture_idle(dst) { return false }
    clear::copy_shared_texture_rows(&src_tex.raw, &dst_tex.raw, rows)
}

/// Whether Core Animation's `CAEDRMetadata` system tone-mapping metadata is available on this OS
/// and device (`CAEDRMetadata.isAvailable`).
pub fn edr_metadata_available() -> bool {
    surface::edr_metadata_available()
}

/// Attaches or clears `CAMetalLayer.EDRMetadata` on `surface` for opt-in system tone mapping of
/// PQ (`Bt2100Pq`) and HLG (`Bt2100Hlg`) frames.
///
/// Returns `true` when the metadata was applied or cleared, and `false` when `surface` is not a
/// Metal surface, `metadata` fails [`EdrMetadata::validate`], or `CAEDRMetadata` is unavailable.
pub fn set_edr_metadata(surface: &crate::Surface<'_>, metadata: Option<EdrMetadata>) -> bool {
    surface::set_edr_metadata(surface, metadata.as_ref())
}


/// Registers or clears a wake callback invoked off the main thread once a contended in-flight
/// frame on `surface` finishes and retires its drawable back to `CAMetalLayer`.
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
pub fn set_frame_slot_wake(
    surface: &crate::Surface<'_>,
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) -> bool {
    let Some(metal) = as_metal_surface(surface) else {
        return false;
    };
    metal.set_pace_wake(wake.map(submit::PaceWake::new));
    true
}

/// Registers a ticketed wake callback whose active ticket is captured from `ticket` at arm time
/// (`get_current_texture` backpressure) and passed directly to `wake` when the waiter fires.
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
pub fn set_frame_slot_wake_ticketed(
    surface: &crate::Surface<'_>,
    ticket: std::sync::Arc<std::sync::atomic::AtomicU64>,
    wake: std::sync::Arc<dyn Fn(u64) + Send + Sync>,
) -> bool {
    let Some(metal) = as_metal_surface(surface) else {
        return false;
    };
    metal.set_pace_wake(Some(submit::PaceWake::ticketed(ticket, wake)));
    true
}

/// Takes and clears the reason behind the most recent `Timeout` returned by `surface`'s
/// `get_current_texture()`, returning `None` for non-native surfaces or non-timeout calls.
pub fn take_frame_timeout_reason(surface: &crate::Surface<'_>) -> Option<MetalTimeoutReason> {
    as_metal_surface(surface).and_then(surface::MetalSurface::take_last_timeout_reason)
}

/// Opts `surface` into (or out of) 4-byte extended-range `BGR10_XR*` drawables on the next
/// `Surface::configure`. Returns `true` when `surface` belongs to Rune's native Metal backend.
pub fn set_surface_compact_wide_color(surface: &crate::Surface<'_>, compact: bool) -> bool {
    let Some(metal) = as_metal_surface(surface) else {
        return false;
    };
    metal.set_compact_wide_color(compact);
    true
}

/// Active compact 4-byte `BGR10_XR*` pixel format on `surface`, or `None`.
pub fn surface_compact_wide_color(surface: &crate::Surface<'_>) -> Option<crate::CompactWideColorFormat> {
    as_metal_surface(surface).and_then(surface::MetalSurface::active_compact_wide_color)
}

/// Active compact 4-byte `BGR10_XR*` pixel format backing `texture`, or `None`.
pub fn texture_compact_wide_color(texture: &crate::Texture) -> Option<crate::CompactWideColorFormat> {
    as_metal_texture(texture).and_then(|t| format::compact_format_of_mtl(t.raw.mtl_format))
}

/// Whether `device` belongs to Rune's native Metal backend and supports 4-byte `BGR10_XR` /
/// `BGR10_XR_sRGB` render targets (`MTLGPUFamily::Apple3+` on macOS 11+ / iOS 10+).
pub fn supports_bgr10_xr(device: &crate::Device) -> bool {
    as_metal_device(device).is_some_and(|d| d.shared.supports_bgr10_xr)
}

/// Allocates a 2D single-sample 4-byte `BGR10_XR` / `BGR10_XR_sRGB` texture on Rune's native
/// Metal backend matching `desc` (`desc.format` must be `Rgba16Float`). Returns `None` when
/// `device` is not a native Metal `Apple3+` device or allocation fails.
pub fn create_compact_wide_color_texture(
    device: &crate::Device,
    desc: &crate::TextureDescriptor<'_>,
    compact: crate::CompactWideColorFormat,
) -> Option<crate::Texture> {
    let dev = as_metal_device(device)?;
    #[cfg(direct_metal)]
    {
        let view_fmts: Vec<wgpu::TextureFormat> = desc
            .view_formats
            .iter()
            .copied()
            .map(exports::convert::to_wgpu_texture_format)
            .collect();
        let wgpu_desc = wgpu::TextureDescriptor {
            label: desc.label,
            size: exports::convert::to_wgpu_extent(desc.size),
            mip_level_count: desc.mip_level_count,
            sample_count: desc.sample_count,
            dimension: exports::convert::to_wgpu_texture_dim(desc.dimension),
            format: exports::convert::to_wgpu_texture_format(desc.format),
            usage: exports::convert::to_wgpu_texture_usages(desc.usage),
            view_formats: &view_fmts,
        };
        let tex = resource::MetalTexture::new_compact(&dev.shared, &wgpu_desc, compact)?;
        Some(exports::Texture { raw: std::sync::Arc::new(tex) })
    }
    #[cfg(wgpu_backend)]
    {
        let tex = resource::MetalTexture::new_compact(&dev.shared, desc, compact)?;
        Some(wgpu::Texture::from_custom(tex, desc))
    }
    #[cfg(not(any(direct_metal, wgpu_backend)))]
    {
        let _ = (dev, desc, compact);
        None
    }
}

/// The CAMetalLayer a surface of this backend presents into.
#[allow(dead_code)]
pub(crate) fn layer<'s>(surface: &'s crate::Surface<'_>) -> Option<&'s objc2::runtime::AnyObject> {
    as_metal_surface(surface).map(|s| -> &objc2::runtime::AnyObject { s.layer() })
}
