//! Rune's native Metal backend, macOS's default (research/34), through wgpu's
//! `custom` backend, so compositors and the frame loop keep calling wgpu types.
//!
//! Shaders stay WGSL: naga translates each pipeline's entry points to MSL with the pipeline
//! layout's slots, as wgpu-hal does, minus its vertex pulling (vertex inputs use a vertex
//! descriptor). The uber shader instead loads `uber_native.metallib`, that MSL precompiled, and
//! Rune's other pipelines take theirs from `builtin_native.metallib` (`builtin`). Buffers are
//! `MTLStorageModeShared`; textures are private.
//!
//! A command encoder records one `MTLCommandBuffer` with unretained references: everything it
//! uses is kept alive until the queue's `MTLSharedEvent` reaches that buffer's value. A submit
//! that drew into a drawable holds its buffer, and `Queue::present` presents the drawable on it
//! and commits it, so a frame is one command buffer.
//!
//! The CPU writes buffers in place (`store`): `Staging` and `Frame::write_buffer` writes always,
//! swapping in a spare storage while the GPU still reads the current one, and
//! `Queue::write_buffer` when no recorded command uses the buffer. Writes to buffers the GPU
//! writes, and `write_texture`, stage through a blit buffer committed ahead of the next submit,
//! as wgpu orders them. Map and work-done callbacks run from `Device::poll` and `Queue::submit`
//! once their work has finished.
//!
//! Rune's layer tweaks (materials, present timing, transactions, occlusion) reach this backend's
//! CAMetalLayer through `gpu::with_layer`. Video planes from CoreVideo wrap as textures
//! (`texture_from_raw`) whose owner the bind groups and command buffers using them keep, and
//! bind through `wgpu::ExternalTexture` / WGSL `texture_external` (`EXTERNAL_TEXTURE`) via
//! Naga's 3-plane + `NagaExternalTextureParams` MSL lowering.
//! Pipeline caches (`PIPELINE_CACHE`) keep pipelines' GPU code in an `MTLBinaryArchive` (`cache`).
//! Compute passes (including indirect dispatches), occlusion queries (`QueryType::Occlusion`),
//! pass-boundary and between-pass timestamps (`TIMESTAMP_QUERY`,
//! `TIMESTAMP_QUERY_INSIDE_ENCODERS`, and `TIMESTAMP_QUERY_INSIDE_PASSES` when hardware supports
//! draw/dispatch boundary sampling), `mach_absolute_time` presentation timestamps, immediates
//! (`IMMEDIATES`, set as inline vertex and fragment bytes,
//! up to Metal's 4 KB), and per-device capability-gated `FLOAT32_FILTERABLE`,
//! `RG11B10UFLOAT_RENDERABLE`, `SHADER_F16`, and BC/ETC2/ASTC compressed textures (`crate::features`, `format`) are as wgpu-hal's. New textures read as zero, as wgpu promises. A
//! pipeline without a layout derives one from its shaders, as wgpu-core does (`derive`).
//! Depth/stencil attachments, multisampled color and depth passes with resolve targets, indirect
//! draws (`draw_indirect`, `draw_indexed_indirect`, `multi_draw_indirect`,
//! `multi_draw_indexed_indirect`, and `INDIRECT_FIRST_INSTANCE` on `Apple3+` / `Mac2` /
//! `Metal3`), recorded/replayed render bundles (`bundle`), and Tier 2 argument-buffer binding
//! arrays (`arg_buffer`: `TEXTURE_BINDING_ARRAY`, `BUFFER_BINDING_ARRAY`,
//! `STORAGE_RESOURCE_BINDING_ARRAY`, non-uniform indexing, and `PARTIALLY_BOUND_BINDING_ARRAY`),
//! and hardware ray queries (`ray_query`: `EXPERIMENTAL_RAY_QUERY`, BLAS/TLAS triangle and AABB
//! builds, refits, asynchronous BLAS compaction, render and compute `AccelerationStructure`
//! bindings, with `MTLResidencySet` on macOS 15+ and `useResource` fallback on macOS 13–14) are
//! supported. GPU-driven count indirect draws (`MULTI_DRAW_INDIRECT_COUNT`), uniform buffer
//! non-uniform indexing (`UNIFORM_BUFFER_BINDING_ARRAYS`), acceleration structure binding arrays,
//! ray-tracing pipelines, ray-hit vertex return (all also unadvertised in `wgpu-hal` on Metal),
//! pipeline statistics queries, and mesh shaders are not implemented. A command using
//! an unsupported operation is skipped and reported as a validation error naming the way back to
//! wgpu (`unsupported_call!`), as wgpu reports errors: to the innermost error scope, else
//! `Device::on_uncaptured_error`'s handler, else as a panic. A call that must return an object
//! this backend can't make (a mesh pipeline) panics naming it (`unsupported!`).

mod arg_buffer;
#[doc(hidden)]
pub mod bench;
mod binding;
#[cfg(all(test, target_os = "macos"))]
mod binding_array_tests;
mod builtin;
#[cfg(test)]
mod builtin_tests;
mod bundle;
#[cfg(all(test, target_os = "macos"))]
mod bundle_tests;
mod cache;
#[cfg(test)]
mod cache_tests;
mod clear;
#[cfg(all(test, target_os = "macos"))]
mod clear_tests;
#[cfg(all(test, target_os = "macos"))]
mod compact_wide_color_tests;
mod compute;
#[cfg(all(test, target_os = "macos"))]
mod compressed_tests;
#[cfg(test)]
mod compute_tests;
#[cfg(all(test, target_os = "macos"))]
mod core_formats_tests;
mod derive;
#[cfg(test)]
mod depth_msaa_tests;
#[cfg(all(test, feature = "metal-wgsl-compiler"))]
mod derive_tests;
mod device;
mod effects_table;
mod encode;
#[cfg(test)]
mod encode_tests;
#[cfg(test)]
mod errors_tests;
mod external_texture;
#[cfg(all(test, target_os = "macos"))]
mod external_texture_tests;
#[cfg(all(test, target_os = "macos"))]
mod feature_tests;
mod format;
mod layout;
#[cfg(all(test, target_os = "macos"))]
mod mipmap_tests;
mod pass;
mod pipeline;
mod pool;
#[cfg(test)]
mod pool_tests;
mod query;
#[cfg(all(test, target_os = "macos"))]
mod query_tests;
mod queue;
#[cfg(feature = "metal-ray-query")]
mod ray_query;
#[cfg(all(test, target_os = "macos", feature = "metal-ray-query"))]
mod ray_query_tests;
mod resource;
mod shader;
#[cfg(all(test, feature = "metal-wgsl-compiler"))]
mod shader_tests;
#[cfg(all(test, target_os = "macos"))]
mod shared_compressed_tests;
#[cfg(all(test, target_os = "macos"))]
mod shared_lazy_tests;
#[cfg(all(test, target_os = "macos"))]
mod shared_row_copy_tests;
mod store;
#[cfg(test)]
mod store_tests;
mod submit;
pub(crate) mod surface;
#[cfg(all(test, target_os = "macos"))]
mod surface_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod texture_tests;
#[cfg(feature = "metal-wgsl-compiler")]
mod wgsl_compiler;
#[cfg(test)]
mod wgsl_hook_tests;
mod write_check;
#[cfg(test)]
mod write_check_tests;

use std::future::ready;
use std::pin::Pin;

use objc2_metal::{MTLCopyAllDevices, MTLDevice};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use wgpu::custom::*;

pub use crate::surface_hdr::EdrMetadata;
pub(crate) use device::{MetalDevice, Shared};

pub type Obj<P> = Retained<ProtocolObject<P>>;

/// Keeps memory a texture made outside this backend reads valid, as long as the texture, its
/// views, bind groups using them, or a command buffer using those is alive.
pub type Owner = std::sync::Arc<dyn std::any::Any + Send + Sync>;

/// The Metal device under `device`, when it's this backend's.
pub fn raw_device(device: &wgpu::Device) -> Option<&ProtocolObject<dyn MTLDevice>> {
    device.as_custom::<MetalDevice>().map(|d| &*d.shared.device)
}

/// Stable per-device identity for this backend's `MetalDevice` (address of its shared state
/// `Arc<Shared>`), distinct per live device even when two devices wrap the same system `MTLDevice`.
pub fn device_identity(device: &wgpu::Device) -> Option<usize> {
    device.as_custom::<MetalDevice>().map(|d| std::sync::Arc::as_ptr(&d.shared).addr())
}

/// Before the passes `encoder` records next, the GPU waits until `event` reaches `value`
/// (`encodeWaitForEvent`): for work another queue, device or API signals. A wait Metal gives up on
/// fails the command buffer, which loses the device, so wait only for a signal that will come.
/// False if `encoder` isn't this backend's.
pub fn wait_for_event(encoder: &mut wgpu::CommandEncoder, event: &ProtocolObject<dyn objc2_metal::MTLEvent>, value: u64) -> bool {
    encoder.as_custom::<encode::MetalEncoder>().map(|e| e.wait_for_event(event, value)).is_some()
}

/// Once all of `encoder`'s work has finished, the GPU sets `event` to `value`
/// (`encodeSignalEvent`, encoded at `finish`): for another queue, device or API to wait on. False
/// if `encoder` isn't this backend's.
pub fn signal_event_on_finish(encoder: &mut wgpu::CommandEncoder, event: &ProtocolObject<dyn objc2_metal::MTLEvent>, value: u64) -> bool {
    encoder.as_custom::<encode::MetalEncoder>().map(|e| e.signal_on_finish(event, value)).is_some()
}

#[inline]
pub(crate) fn encoder_id(encoder: &wgpu::CommandEncoder) -> Option<u64> {
    encoder.as_custom::<encode::MetalEncoder>().map(encode::MetalEncoder::id)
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
pub fn generate_mipmaps(encoder: &mut wgpu::CommandEncoder, texture: &wgpu::Texture) -> Result<bool, crate::MipmapError> {
    clear::encode_generate_mipmaps(encoder, texture)
}

pub(crate) fn check_same_native_device(
    device: &wgpu::Device,
    encoder: &wgpu::CommandEncoder,
    texture: &wgpu::Texture,
) -> Result<bool, crate::MipmapError> {
    clear::check_same_native_device(device, encoder, texture)
}

pub(crate) fn texture_is_valid(texture: &wgpu::Texture) -> bool {
    clear::texture_is_valid(texture)
}

/// Applies `-[MTLResource setPurgeableState:]` to `texture` when it belongs to Rune's native
/// Metal backend, returning the previous purgeable state (or `None` for non-native/invalid
/// textures).
pub(crate) fn set_texture_purgeable(
    texture: &wgpu::Texture,
    state: crate::PurgeableState,
) -> Option<crate::PurgeableState> {
    let tex = texture.as_custom::<resource::MetalTexture>()?;
    let raw = tex.raw.raw.as_ref()?;
    let prev = objc2_metal::MTLResource::setPurgeableState(&**raw, state.to_mtl());
    Some(crate::PurgeableState::from_mtl(prev))
}

/// A texture over `raw`, made on `raw_device`'s device and matching `desc`, which `owner` keeps valid.
pub fn texture_from_raw(raw: Obj<dyn objc2_metal::MTLTexture>, desc: &wgpu::TextureDescriptor<'_>, owner: Owner) -> wgpu::Texture {
    wgpu::Texture::from_custom(resource::MetalTexture::from_raw(raw, desc, owner), desc)
}

/// Whether `module`, made on this backend, can make pipelines from all its entry points: false
/// for a precompiled library Metal refused or that lacks one of them.
pub fn module_ready(module: &wgpu::ShaderModule) -> bool {
    module.as_custom::<shader::ShaderModule>().is_some_and(shader::ShaderModule::ready)
}

/// Registers the runtime WGSL->MSL compiler hook (`naga`) for custom shaders (no-op when `metal-wgsl-compiler` is off).
#[inline]
pub fn register_wgsl_compiler() { #[cfg(feature = "metal-wgsl-compiler")] wgsl_compiler::register(); }

/// Whether the runtime WGSL->MSL compiler hook has been registered in this process.
#[doc(hidden)]
#[inline]
pub fn wgsl_compiler_registered() -> bool { shader::wgsl_compiler_hooks().is_some() }

/// The MSL this backend compiles `wgsl`'s `vs` and `fs` to, in MSL `lang`, for a render
/// pipeline whose one bind group has `entries`.
#[cfg(feature = "metal-wgsl-compiler")]
#[doc(hidden)]
pub fn render_msl(wgsl: &str, entries: &[wgpu::BindGroupLayoutEntry], lang: (u8, u8)) -> [String; 2] {
    register_wgsl_compiler();
    let ir = shader::Ir::parse("render_msl", wgsl, wgpu::ShaderRuntimeChecks::checked());
    let group = layout::BindGroupLayout::from_entries_unchecked(entries);
    let layout = layout::PipelineLayout::try_from_groups(&[Some(&group)], 0).unwrap_or_else(|e| panic!("{e}"));
    [(shader::ShaderStage::Vertex, "vs", 0), (shader::ShaderStage::Fragment, "fs", 1)].map(|(kind, entry, s)| {
        let point = shader::Point { kind, entry: Some(entry), constants: &[] };
        shader::translate_with_lengths(&ir, &point, &layout.raw.stages[s], &layout.raw.binding_array_lengths, false, lang).unwrap_or_else(|e| panic!("{e}")).source
    })
}

pub use builtin::{register_builtin_library, register_effects_metallib};

/// How many pipelines compiled at runtime because the precompiled library lacked them.
#[doc(hidden)]
pub fn builtin_misses() -> usize { builtin::misses() }

/// Releases the cached precompiled `builtin_native.metallib` `MTLLibrary` on `device` when it
/// belongs to Rune's native Metal backend (`Loaded -> Cold`), dropping the Metal object outside
/// the mutex inside an autoreleasepool. Returns `true` if a loaded library was released.
pub fn drop_builtin_shader_library(device: &wgpu::Device) -> bool {
    device
        .as_custom::<MetalDevice>()
        .is_some_and(MetalDevice::drop_builtin_shader_library)
}

/// The wgpu features this backend can offer when supported by the `MTLDevice`: a compositor
/// that wants others draws with wgpu unless the app or `RUNE_GPU_BACKEND` asked for this
/// backend (`backend::wgpu_for`).
#[cfg(feature = "metal-ray-query")]
#[cfg_attr(not(any(test, feature = "wgpu-metal-fallback")), allow(dead_code))]
pub(crate) const FEATURES: wgpu::Features = crate::features::METAL_FEATURES;

#[cfg(not(feature = "metal-ray-query"))]
#[cfg_attr(not(any(test, feature = "wgpu-metal-fallback")), allow(dead_code))]
pub(crate) const FEATURES: wgpu::Features =
    crate::features::METAL_FEATURES.difference(wgpu::Features::EXPERIMENTAL_RAY_QUERY);

/// The most immediate data a pipeline takes: what `setVertexBytes` and `setFragmentBytes` copy.
const MAX_IMMEDIATE_SIZE: u32 = 4096;

/// Whether `instance` is this backend's.
pub fn owns_instance(instance: &wgpu::Instance) -> bool { instance.as_custom::<MetalInstance>().is_some() }

/// Whether `adapter` is this backend's.
pub(crate) fn owns_adapter(adapter: &wgpu::Adapter) -> bool { adapter.as_custom::<MetalAdapter>().is_some() }

/// Whether this backend draws: the default, unless `App::gpu_backend` or `RUNE_GPU_BACKEND`
/// picks wgpu.
pub fn enabled() -> bool {
    crate::backend::current() == crate::GpuBackend::Metal
}

/// Whether `device` is this native Metal backend and allocates sampled textures in
/// `MTLStorageMode::Shared` (physical Apple Silicon unified memory).
pub fn uses_shared_textures(device: &wgpu::Device) -> bool {
    device.as_custom::<MetalDevice>().is_some_and(|d| d.shared.shared_textures())
}

/// Process-wide count of `MTLBlitCommandEncoder` instances created on Rune's native Metal backend.
pub fn blit_encoders_created() -> u64 {
    submit::blit_encoders_created()
}

/// Per-device count of `MTLBlitCommandEncoder` instances created on `device` when it belongs to
/// Rune's native Metal backend (0 otherwise).
pub fn device_blit_encoders_created(device: &wgpu::Device) -> u64 {
    device
        .as_custom::<MetalDevice>()
        .map_or(0, |d| d.shared.blit_encoders())
}

/// Process-wide count of blocking GPU waits inside `Shared::wait_texture_idle`.
pub fn shared_texture_waits() -> u64 {
    submit::shared_texture_waits()
}

/// Non-blocking reap of completed command buffers on `device` without running user callbacks.
pub fn reap_shared_device(device: &wgpu::Device) {
    if let Some(d) = device.as_custom::<MetalDevice>() {
        d.shared.reap();
    }
}

/// Eagerly zero-initializes mip 0 of a newly created `Shared` texture while `uses == 0` so
/// future disjoint `replaceRegion` writes never observe uninitialized lazy-init state.
pub fn init_shared_texture_zero(texture: &wgpu::Texture) {
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else { return };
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
    src: &wgpu::Texture,
    dst: &wgpu::Texture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> bool {
    let Some(src_tex) = src.as_custom::<resource::MetalTexture>() else { return false };
    let Some(dst_tex) = dst.as_custom::<resource::MetalTexture>() else { return false };
    if !is_shared_texture_idle(dst) {
        return false;
    }
    clear::copy_shared_texture_rect(&src_tex.raw, &dst_tex.raw, x, y, width, height)
}

/// Captures a non-blocking per-submission completion fence for `texture`.
pub fn shared_texture_fence(texture: &wgpu::Texture) -> crate::SharedTextureFence {
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else {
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
    texture: &wgpu::Texture,
    fence: &mut crate::SharedTextureFence,
) -> bool {
    if matches!(*fence, crate::SharedTextureFence::Idle) {
        return true;
    }
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else {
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
pub fn is_shared_texture_idle(texture: &wgpu::Texture) -> bool {
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else {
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
    texture: &wgpu::Texture,
    mip_level: u32,
    origin: wgpu::Origin3d,
    data: &[u8],
    layout: wgpu::TexelCopyBufferLayout,
    size: wgpu::Extent3d,
) -> bool {
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else {
        return false;
    };
    let Some(shared) = &tex.shared else {
        return false;
    };
    if !tex.raw.is_valid() || !tex.raw.is_shared() {
        return false;
    }
    let place = write_check::Place {
        target: write_check::Target::of(&tex.raw),
        usage: texture.usage(),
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

pub fn instance() -> wgpu::Instance {
    #[cfg(all(feature = "metal-wgsl-compiler", any(debug_assertions, test, feature = "wgpu-metal-fallback")))]
    register_wgsl_compiler();
    rune_staging::set_direct(write_in_place);
    rune_staging::set_direct_texture_rect(write_texture_rect_in_place);
    rune_staging::set_direct_copy_texture_rows(copy_texture_rows_in_place);
    wgpu::Instance::from_custom(MetalInstance)
}

/// Whether `queue` is this backend's.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn owns(queue: &wgpu::Queue) -> bool { queue.as_custom::<queue::MetalQueue>().is_some() }

/// Staging's in-place writer: a Metal buffer the GPU only reads takes writes into its storage.
fn write_in_place(buffer: &wgpu::Buffer, offset: u64, data: &[u8]) -> bool {
    let Some(b) = buffer.as_custom::<resource::MetalBuffer>() else { return false };
    if !b.store.is_valid() { return true }
    if offset.checked_add(data.len() as u64).is_none_or(|end| end > b.store.size()) { return false }
    b.store.write_ahead(&b.shared, offset, data, || true)
}

/// Staging's in-place texture rectangle writer: an Apple Silicon shared texture takes an
/// arbitrary sub-rectangle via `replaceRegion`, waiting for committed in-flight GPU work
/// referencing it instead of falling back to a blit encoder, and falling back only while an
/// unsubmitted encoder or queued upload still references it.
fn write_texture_rect_in_place(texture: &wgpu::Texture, x: u32, y: u32, width: u32, height: u32, data: &[u8]) -> bool {
    let Some(tex) = texture.as_custom::<resource::MetalTexture>() else { return false };
    let Some(shared) = &tex.shared else { return false };
    if !tex.raw.wait_idle(shared) { return false }
    encode::replace_texture_rect(shared, &tex.raw, x, y, width, height, data)
}

/// Staging's in-place row copier for growing Apple Silicon `MTLStorageMode::Shared` image shelf
/// textures: copies rows `0..rows` via `getBytes` + `replaceRegion` without `COPY_SRC` or
/// opening an `MTLBlitCommandEncoder` (#3806, #6107).
fn copy_texture_rows_in_place(src: &wgpu::Texture, dst: &wgpu::Texture, rows: u32) -> bool {
    let Some(src_tex) = src.as_custom::<resource::MetalTexture>() else { return false };
    let Some(dst_tex) = dst.as_custom::<resource::MetalTexture>() else { return false };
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
/// Works on both Rune's native Metal backend and `wgpu`'s Metal backend. Returns `true` when the
/// metadata was applied or cleared, and `false` when `surface` is not a Metal surface, `metadata`
/// fails [`EdrMetadata::validate`], or `CAEDRMetadata` is unavailable on the host OS/device.
pub fn set_edr_metadata(surface: &wgpu::Surface<'_>, metadata: Option<EdrMetadata>) -> bool {
    surface::set_edr_metadata(surface, metadata.as_ref())
}
pub use surface::set_surface_frame_latency;

pub use crate::MetalTimeoutReason;

/// Registers or clears a wake callback invoked off the main thread once a contended in-flight
/// frame on `surface` finishes and retires its drawable back to `CAMetalLayer`.
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
pub fn set_frame_slot_wake(
    surface: &wgpu::Surface<'_>,
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) -> bool {
    let Some(metal) = surface.as_custom::<surface::MetalSurface>() else {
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
    surface: &wgpu::Surface<'_>,
    ticket: std::sync::Arc<std::sync::atomic::AtomicU64>,
    wake: std::sync::Arc<dyn Fn(u64) + Send + Sync>,
) -> bool {
    let Some(metal) = surface.as_custom::<surface::MetalSurface>() else {
        return false;
    };
    metal.set_pace_wake(Some(submit::PaceWake::ticketed(ticket, wake)));
    true
}

/// Takes and clears the reason behind the most recent `Timeout` returned by `surface`'s
/// `get_current_texture()`, returning `None` for non-native surfaces or non-timeout calls.
pub fn take_frame_timeout_reason(surface: &wgpu::Surface<'_>) -> Option<MetalTimeoutReason> {
    surface
        .as_custom::<surface::MetalSurface>()
        .and_then(surface::MetalSurface::take_last_timeout_reason)
}

/// Opts `surface` into (or out of) 4-byte extended-range `BGR10_XR*` drawables on the next
/// `Surface::configure`. Returns `true` when `surface` belongs to Rune's native Metal backend.
pub fn set_surface_compact_wide_color(surface: &wgpu::Surface<'_>, compact: bool) -> bool {
    let Some(metal) = surface.as_custom::<surface::MetalSurface>() else {
        return false;
    };
    metal.set_compact_wide_color(compact);
    true
}

/// Active compact 4-byte `BGR10_XR*` pixel format on `surface`, or `None`.
pub fn surface_compact_wide_color(surface: &wgpu::Surface<'_>) -> Option<crate::CompactWideColorFormat> {
    surface
        .as_custom::<surface::MetalSurface>()
        .and_then(surface::MetalSurface::active_compact_wide_color)
}

/// Active compact 4-byte `BGR10_XR*` pixel format backing `texture`, or `None`.
pub fn texture_compact_wide_color(texture: &wgpu::Texture) -> Option<crate::CompactWideColorFormat> {
    texture
        .as_custom::<resource::MetalTexture>()
        .and_then(|t| format::compact_format_of_mtl(t.raw.mtl_format))
}

/// Whether `device` belongs to Rune's native Metal backend and supports 4-byte `BGR10_XR` /
/// `BGR10_XR_sRGB` render targets (`MTLGPUFamily::Apple3+` on macOS 11+ / iOS 10+).
pub fn supports_bgr10_xr(device: &wgpu::Device) -> bool {
    device.as_custom::<MetalDevice>().is_some_and(|d| d.shared.supports_bgr10_xr)
}

/// Allocates a 2D single-sample 4-byte `BGR10_XR` / `BGR10_XR_sRGB` texture on Rune's native
/// Metal backend matching `desc` (`desc.format` must be `Rgba16Float`). Returns `None` when
/// `device` is not a native Metal `Apple3+` device or allocation fails.
pub fn create_compact_wide_color_texture(
    device: &wgpu::Device,
    desc: &wgpu::TextureDescriptor<'_>,
    compact: crate::CompactWideColorFormat,
) -> Option<wgpu::Texture> {
    let dev = device.as_custom::<MetalDevice>()?;
    let tex = resource::MetalTexture::new_compact(&dev.shared, desc, compact)?;
    Some(wgpu::Texture::from_custom(tex, desc))
}

/// The CAMetalLayer a surface of this backend presents into.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn layer<'s>(surface: &'s wgpu::Surface<'_>) -> Option<&'s objc2::runtime::AnyObject> {
    surface.as_custom::<surface::MetalSurface>().map(|s| -> &objc2::runtime::AnyObject { s.layer() })
}

macro_rules! send_sync {
    ($($t:ty),*) => { $(
        // SAFETY: Metal devices, queues, resources and events are thread-safe; command buffers,
        // encoders and drawables are used by one thread at a time, as wgpu's handles are.
        #[allow(unsafe_code)]
        unsafe impl Send for $t {}
        // SAFETY: as above; shared Metal objects are thread-safe and single-thread handles follow wgpu's contract.
        #[allow(unsafe_code)]
        unsafe impl Sync for $t {}
    )* };
}
pub(crate) use send_sync;

/// What a call this backend doesn't implement says, naming the way back to wgpu.
#[cold]
#[inline(never)]
fn unsupported_message(what: std::fmt::Arguments<'_>) -> String {
    format!("Rune's Metal backend doesn't support {what}; draw with wgpu instead: App::gpu_backend(GpuBackend::Wgpu) or RUNE_GPU_BACKEND=wgpu")
}

/// Panics for a wgpu feature this backend doesn't implement, in a call that must return an object
/// it can't make (a pass, a pipeline, a bundle).
macro_rules! unsupported {
    ($($what:tt)*) => { panic!("{}", super::unsupported_message(format_args!($($what)*))) };
}
pub(crate) use unsupported;

/// Reports a wgpu feature this backend doesn't implement as a validation error, as wgpu reports
/// a call it refuses (`Shared::report`: the error scope, else `Device::on_uncaptured_error`),
/// and skips the call. `$shared` is an `Arc<Shared>`, taken before reporting.
macro_rules! unsupported_call {
    ($shared:expr, $($what:tt)*) => {{
        let shared: std::sync::Arc<super::Shared> = $shared;
        shared.report(wgpu::ErrorFilter::Validation, super::unsupported_message(format_args!($($what)*)));
    }};
}
pub(crate) use unsupported_call;

#[derive(Debug)]
struct MetalInstance;

impl InstanceInterface for MetalInstance {
    fn new(_: wgpu::InstanceDescriptor) -> Self { MetalInstance }
    #[allow(unsafe_code)]
    unsafe fn create_surface(&self, target: wgpu::SurfaceTargetUnsafe) -> Result<DispatchSurface, wgpu::CreateSurfaceError> {
        // SAFETY: caller upholds `InstanceInterface::create_surface`'s contract that `target` names a live layer or view.
        Ok(unsafe { surface::create(target) })
    }
    fn request_adapter(&self, options: &wgpu::RequestAdapterOptions<'_, '_>) -> Pin<Box<dyn RequestAdapterFuture>> {
        let Some(device) = preferred(devices(), options.power_preference) else {
            return Box::pin(ready(Err(wgpu::RequestAdapterError::NotFound {
                active_backends: wgpu::Backends::METAL,
                requested_backends: wgpu::Backends::METAL,
                supported_backends: wgpu::Backends::METAL,
                no_fallback_backends: wgpu::Backends::empty(),
                no_adapter_backends: wgpu::Backends::METAL,
                incompatible_surface_backends: wgpu::Backends::empty(),
            })));
        };
        Box::pin(ready(Ok(DispatchAdapter::custom(MetalAdapter::new(device)))))
    }
    fn poll_all_devices(&self, _: bool) -> bool { true }
    fn wgsl_language_features(&self) -> wgpu::WgslLanguageFeatures { wgpu::WgslLanguageFeatures::empty() }
    fn enumerate_adapters(&self, _: wgpu::Backends) -> Pin<Box<dyn EnumerateAdapterFuture>> {
        Box::pin(ready(devices().into_iter().map(|device| DispatchAdapter::custom(MetalAdapter::new(device))).collect()))
    }
}

#[derive(Debug)]
struct MetalAdapter {
    device: Obj<dyn MTLDevice>,
    caps: crate::features::MetalCapabilities,
    features: wgpu::Features,
}

impl MetalAdapter {
    fn new(device: Obj<dyn MTLDevice>) -> Self {
        let caps = device::capabilities(&device);
        #[cfg_attr(feature = "metal-ray-query", allow(unused_mut))]
        let mut features = crate::features::metal_features(caps);
        #[cfg(not(feature = "metal-ray-query"))]
        features.remove(wgpu::Features::EXPERIMENTAL_RAY_QUERY);
        Self { device, caps, features }
    }
}
send_sync!(MetalAdapter);

/// The Mac's GPUs, as wgpu-hal lists them. Not `MTLCreateSystemDefaultDevice`: to find the main
/// display's GPU it connects to the window server, which costs a fresh process about 8 ms more
/// (14 ms instead of 5.5 on an M-series Mac), on every headless run and on a launch's prewarm.
fn devices() -> Vec<Obj<dyn MTLDevice>> {
    MTLCopyAllDevices().to_vec()
}

/// The first integrated GPU, or for `HighPerformance` the first discrete one, else the first: the
/// order wgpu ranks adapters in.
fn preferred(devices: Vec<Obj<dyn MTLDevice>>, power: wgpu::PowerPreference) -> Option<Obj<dyn MTLDevice>> {
    let integrated = power != wgpu::PowerPreference::HighPerformance;
    let at = devices.iter().position(|d| d.hasUnifiedMemory() == integrated).unwrap_or(0);
    devices.into_iter().nth(at)
}

fn info(device: &ProtocolObject<dyn MTLDevice>) -> wgpu::AdapterInfo {
    let kind = if device.hasUnifiedMemory() { wgpu::DeviceType::IntegratedGpu } else { wgpu::DeviceType::DiscreteGpu };
    let mut info = wgpu::AdapterInfo::new(kind, wgpu::Backend::Metal);
    info.name = device.name().to_string();
    info.driver = "rune metal".into();
    info
}

/// What `device`, a Metal GPU of the Apple or Mac 2 families, can do, in wgpu's terms. Buffer and
/// binding sizes and compute workgroups are the device's own, as wgpu reports them: a compute
/// renderer sizing its work buffers from `Adapter::limits` isn't held to wgpu's defaults. Sizes
/// stop at `u32::MAX` as wgpu-core's do, since shaders read binding sizes as `u32`s.
fn limits(device: &ProtocolObject<dyn MTLDevice>, caps: crate::features::MetalCapabilities) -> wgpu::Limits {
    let buffer = (device.maxBufferLength() as u64).min(u64::from(u32::MAX));
    let storage = buffer & !(u64::from(wgpu::wgt::STORAGE_BINDING_SIZE_ALIGNMENT) - 1);
    let threads = device.maxThreadsPerThreadgroup();
    let apple4 = device.supportsFamily(objc2_metal::MTLGPUFamily::Apple4);
    let apple7 = device.supportsFamily(objc2_metal::MTLGPUFamily::Apple7);
    #[cfg(feature = "metal-ray-query")]
    let rq = crate::ray_query::adapter_limits(caps);
    #[cfg(not(feature = "metal-ray-query"))]
    let rq = crate::ray_query::RayQueryLimits::default();
    wgpu::Limits {
        max_texture_dimension_1d: 16384, max_texture_dimension_2d: 16384, max_texture_array_layers: 2048,
        max_color_attachments: crate::features::max_color_attachments(caps),
        max_color_attachment_bytes_per_sample: crate::features::max_color_attachment_bytes_per_sample(apple4, caps),
        max_immediate_size: MAX_IMMEDIATE_SIZE,
        max_binding_array_elements_per_shader_stage: crate::binding_array::max_elements_per_shader_stage(apple4, caps),
        max_binding_array_sampler_elements_per_shader_stage: crate::binding_array::max_sampler_elements_per_shader_stage(apple7, caps),
        max_blas_primitive_count: rq.max_blas_primitive_count,
        max_blas_geometry_count: rq.max_blas_geometry_count,
        max_tlas_instance_count: rq.max_tlas_instance_count,
        max_acceleration_structures_per_shader_stage: rq.max_acceleration_structures_per_shader_stage,
        max_buffers_and_acceleration_structures_per_shader_stage: crate::ray_query::MAX_BUFFERS_AND_ACCELERATION_STRUCTURES_PER_SHADER_STAGE,
        max_buffer_size: buffer, max_storage_buffer_binding_size: storage, max_uniform_buffer_binding_size: buffer,
        max_compute_workgroup_storage_size: device.maxThreadgroupMemoryLength() as u32,
        max_compute_invocations_per_workgroup: threads.width as u32,
        max_compute_workgroup_size_x: threads.width as u32,
        max_compute_workgroup_size_y: threads.height as u32,
        max_compute_workgroup_size_z: threads.depth as u32,
        ..wgpu::Limits::default()
    }
}

impl AdapterInterface for MetalAdapter {
    fn request_device(&self, desc: &wgpu::DeviceDescriptor<'_>) -> Pin<Box<dyn RequestDeviceFuture>> {
        Box::pin(ready(device::new(self.device.clone(), self.caps, self.features, desc).map(|(device, queue)| {
            (DispatchDevice::custom(device), DispatchQueue::custom(queue))
        })))
    }
    fn is_surface_supported(&self, _: &DispatchSurface) -> bool { true }
    fn features(&self) -> wgpu::Features {
        self.features
    }
    fn limits(&self) -> wgpu::Limits { limits(&self.device, self.caps) }
    fn downlevel_capabilities(&self) -> wgpu::DownlevelCapabilities {
        let mut downlevel = wgpu::DownlevelCapabilities::default();
        downlevel.flags.set(
            wgpu::DownlevelFlags::INDIRECT_EXECUTION,
            crate::features::supports_indirect_first_instance(self.caps),
        );
        downlevel
    }
    fn get_info(&self) -> wgpu::AdapterInfo { info(&self.device) }
    fn get_texture_format_features(&self, format: wgpu::TextureFormat) -> wgpu::TextureFormatFeatures {
        let samples = crate::features::SampleCounts {
            x2: self.device.supportsTextureSampleCount(2),
            x4: self.device.supportsTextureSampleCount(4),
            x8: self.device.supportsTextureSampleCount(8),
        };
        crate::features::texture_format_features(format, self.features, samples)
    }
    fn get_presentation_timestamp(&self) -> wgpu::PresentationTimestamp { query::presentation_timestamp() }
    fn cooperative_matrix_properties(&self) -> Vec<wgpu::wgt::CooperativeMatrixProperties> { Vec::new() }
}
