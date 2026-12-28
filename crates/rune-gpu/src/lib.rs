//! GPU adapter selection, backend dispatch, device error logging and
//! Rune's native Apple Metal backend. On macOS and iOS, `metal-backend` (on by default) provides
//! the native Metal backend (`metal`) alongside wgpu's: a Mac app draws with the native one
//! unless `GpuBackend::Wgpu` or `RUNE_GPU_BACKEND=wgpu` selects wgpu's, and an iOS app draws with
//! wgpu's unless it chooses `GpuBackend::Metal`. Apps normally reach this crate through `rune`.

#[cfg(test)]
mod facade_parity_tests;
pub mod backend;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod bind_check;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod builtin_lib;
pub mod builtin_dxbc;
pub mod builtin_spv;
mod bundle;
mod compact_wide_color;
pub mod configure;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod d3d11_interop;
pub mod direct;
#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
pub mod dx12;
#[cfg(all(test, not(all(target_os = "windows", feature = "dx12-backend"))))]
#[path = "dx12/blob.rs"]
mod dx12_blob;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_win_com as win_com;
#[cfg(any(target_os = "windows", all(test, not(target_arch = "wasm32"))))]
pub mod dx12_compiler;
pub mod error_hub;
pub mod experimental;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod external_texture;
pub mod fallback;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod features;
pub mod health;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
pub(crate) mod host_occlusion;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod indirect;
#[cfg(any(test, all(target_os = "windows", feature = "dx12-backend"), all(target_vendor = "apple", feature = "metal-backend")))]
mod lazy_init;
pub mod limits;
pub mod memory;
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
pub mod metal;
#[cfg(all(test, not(all(target_vendor = "apple", feature = "metal-backend"))))]
#[path = "metal/pipeline_check.rs"]
mod metal_pipeline_check;
#[cfg(all(
    test,
    not(target_arch = "wasm32"),
    not(all(target_vendor = "apple", feature = "metal-backend")),
))]
#[path = "metal/cache_temp.rs"]
mod metal_cache_temp;
pub mod mipmap;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod msl_version;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod pace_state;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod pass_check;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod pass_validate;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
pub(crate) mod present_gate;
#[cfg(not(target_arch = "wasm32"))]
pub mod pick;
pub mod power;
pub mod present_policy;
pub mod purgeable;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod query_check;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod render_pass_check;
#[cfg(any(all(target_os = "windows", feature = "dx12-backend"), target_os = "linux", target_os = "android", all(target_vendor = "apple", feature = "metal-backend")))]
mod retire;
pub mod selector;
mod shader_hash;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod shared_texture;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod surface_hdr;
#[cfg(any(test, all(target_vendor = "apple", feature = "metal-backend")))]
mod texture_clear;
#[cfg(any(
    test,
    feature = "test-gpu-noop",
    all(target_vendor = "apple", not(feature = "metal-backend")),
    all(target_os = "windows", not(feature = "dx12-backend")),
    not(any(
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
        target_os = "android",
        all(target_arch = "wasm32", target_os = "unknown"),
    )),
))]
pub mod noop;
#[cfg(any(
    test,
    feature = "test-gpu-noop",
    all(target_vendor = "apple", not(feature = "metal-backend")),
    all(target_os = "windows", not(feature = "dx12-backend")),
    not(any(
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
        target_os = "android",
        all(target_arch = "wasm32", target_os = "unknown"),
    )),
))]
mod noop_interop;
pub mod types;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub mod vulkan;
#[cfg(all(test, not(any(target_os = "linux", target_os = "android"))))]
#[path = "vulkan/buffer_hazard.rs"]
mod vulkan_buffer_hazard;
#[cfg(any(target_os = "linux", target_os = "android"))]
#[doc(hidden)]
pub use crate::vulkan::vk_ffi as vk;
#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
pub mod webgpu;
#[cfg(test)]
mod spv_stage_tests;
pub mod wgsl_hooks;
#[cfg(all(test, feature = "wgsl-compiler"))]
mod wgsl_hooks_tests;

pub use backend::GpuBackend;
pub use backend::describe as describe_gpu;
pub use builtin_dxbc::{
    BuiltinDxbcEntry, lookup_builtin_dxbc, lookup_builtin_dxbc_with_constants,
    register_builtin_dxbc_library, register_effects_dxbc_library, register_uber_dxbc_library,
};
pub use builtin_spv::{
    AlignedSpv, BuiltinSpvEntry, lookup_builtin_spv, lookup_builtin_spv_with_constants,
    register_builtin_spv_library, register_effects_spv_library, register_uber_spv_library,
};
pub use compact_wide_color::{
    CompactWideColorFormat, set_surface_compact_wide_color, set_surface_pass_through_color_space,
    surface_compact_wide_color, texture_compact_wide_color,
};
pub use bundle::{
    RenderBundle, RenderBundleDepthStencil, RenderBundleDescriptor, RenderBundleEncoder,
    RenderBundleEncoderDescriptor,
};
pub use memory::GpuMemoryPolicy;
pub use mipmap::{MipmapError, MipmapGenerator, generate_mipmaps};
pub use purgeable::{PurgeableState, set_texture_purgeable, supports_purgeable_textures};
pub use types::*;
/// Concrete [`types::RequestAdapterOptions`] bound to the active backend's [`Surface`], matching
/// the two-lifetime signature of `wgpu::RequestAdapterOptions<'a, 'b>`.
pub type RequestAdapterOptions<'a, 'b> = types::RequestAdapterOptions<&'a Surface<'b>>;
#[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
pub use metal::exports::{CommandEncoderDescriptor, ExternalTextureDescriptor, TextureDescriptor};
#[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
pub use metal::exports::*;
#[cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]
pub use dx12::exports::{CommandEncoderDescriptor, ExternalTextureDescriptor, TextureDescriptor};
#[cfg(all(target_os = "windows", feature = "dx12-backend", not(feature = "test-gpu-noop")))]
pub use dx12::exports::*;
#[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
pub use vulkan::exports::{CommandEncoderDescriptor, ExternalTextureDescriptor, TextureDescriptor};
#[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
pub use vulkan::exports::*;
#[cfg(all(any(target_os = "linux", target_os = "android"), feature = "test-gpu-noop"))]
pub use vulkan::exports::{
    ExternalBarrierOp, ExternalQueueFamily, VkExternalSignal, VkExternalWait, VkSubmitError,
};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use webgpu::exports::{CommandEncoderDescriptor, ExternalTextureDescriptor, TextureDescriptor};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use webgpu::exports::*;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "test-gpu-noop", all(target_vendor = "apple", not(feature = "metal-backend")), all(target_os = "windows", not(feature = "dx12-backend")), not(any(target_vendor = "apple", target_os = "windows", target_os = "linux", target_os = "android")))))]
pub use noop::exports::{CommandEncoderDescriptor, ExternalTextureDescriptor, TextureDescriptor};
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "test-gpu-noop", all(target_vendor = "apple", not(feature = "metal-backend")), all(target_os = "windows", not(feature = "dx12-backend")), not(any(target_vendor = "apple", target_os = "windows", target_os = "linux", target_os = "android")))))]
pub use noop::exports::*;

/// A precompiled native Metal pipeline entry (`builtin_table.rs` / crate-local `metal_table.rs`):
/// `(pipeline_key, msl_function, sized_bindings, workgroup_size, workgroup_memory_bytes)`.
pub type BuiltinMetalFunction = (
    &'static str,
    &'static str,
    &'static [(u32, u32)],
    [u32; 3],
    &'static [u32],
);

/// Registers a crate-local precompiled native Metal shader library (`metallib` bytes, sorted
/// 32-hex-char BLAKE3 WGSL source hashes, and sorted pipeline entries) with Rune's native Metal
/// backend.
///
/// Called lazily at crate initialization by companion crates (`rune-fx`, `rune-light`,
/// `rune-media`) so binaries that never link or construct those subsystems dead-strip their
/// `.metallib` bitcode completely under Thin LTO. Idempotent when called repeatedly with the same
/// static slices. No-op on non-Apple targets or when `metal-backend` is disabled.
#[inline]
pub fn register_builtin_metal_library(
    metallib: &'static [u8],
    sources: &'static [&'static str],
    functions: &'static [BuiltinMetalFunction],
) {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    metal::register_builtin_library(metallib, sources, functions);
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    let _ = (metallib, sources, functions);
}

/// Lazily registers Rune's precompiled full uber and secondary-primitive shader archive
/// (`uber_dx12.dxbc` on Windows, `uber_vulkan.spv` on Linux/Android) alongside the tiny
/// always-linked flat-core archive (`builtin_flat_{dx12,vulkan}`).
///
/// Called automatically by `rune-render` before compiling uber or non-flat built-in pipelines.
/// Lean flat-only binaries that never reference this call allow ThinLTO/FatLTO to dead-strip
/// the full uber archive and its lookup table completely. Idempotent; no-op on Apple targets
/// (where macOS already keeps `uber*_native.metallib` separate from `builtin_native.metallib`).
#[inline]
pub fn register_uber_shader_library() {
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    builtin_dxbc::register_uber_dxbc_library();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    builtin_spv::register_uber_spv_library();
}

/// Lazily registers Rune's precompiled offscreen layer-effects, backdrop-blur, and mipmap native
/// Metal shader library (`effects_native*.metallib`) with Rune's native Metal backend.
///
/// Called automatically on first use of offscreen layer effects, backdrop blur, or
/// [`MipmapGenerator`]. Plain flat-frame binaries that never touch those subsystems never call
/// this, letting Thin LTO dead-strip `effects_native*.metallib` and its lookup table from
/// `__TEXT,__const` and skipping `MTLLibrary` mapping at launch. Idempotent; no-op on non-Apple
/// targets or when `effects-shaders` (or `metal-backend` on Apple) is disabled outside tests.
#[inline]
pub fn register_effects_metallib() {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    metal::register_effects_metallib();
    #[cfg(all(target_os = "windows", feature = "dx12-backend"))]
    builtin_dxbc::register_effects_dxbc_library();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    builtin_spv::register_effects_spv_library();
}

/// Bridges an installed [`wgsl_hooks`] table into Rune's native Metal runtime WGSL->MSL compiler
/// hook when compiled on Apple with `metal-backend` and `metal-wgsl-compiler`.
///
/// Callers providing the first-party compiler must install `rune-wgsl` first via
/// [`wgsl_hooks::install_wgsl_hooks`] (or call `rune_wgsl_gpu::install()` /
/// `rune_render_core::register_wgsl_compiler()` / `rune::wgpu::register_wgsl_compiler()`). `metal::instance()` does not register it
/// automatically, so apps that render only precompiled built-in shaders never reference
/// `rune-wgsl` and let Thin LTO dead-strip it. No-op on non-Apple targets, when
/// `metal-wgsl-compiler` is disabled, or when no hook table is installed.
#[inline]
pub fn register_metal_wgsl_compiler() {
    #[cfg(all(test, feature = "wgsl-compiler"))]
    {
        let _installed = wgsl_hooks_tests::install_test_wgsl_hooks();
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    metal::register_wgsl_compiler();
}

/// Wires registered [`wgsl_hooks`] into the active native backend adapters (Metal on Apple, DX12
/// on Windows, Vulkan on Linux/Android). Callers providing the first-party compiler install
/// `rune-wgsl` first via [`wgsl_hooks::install_wgsl_hooks`] (or call
/// `rune_wgsl_gpu::install()` / `rune_render_core::register_wgsl_compiler()` /
/// `rune::wgpu::register_wgsl_compiler()`).
/// Lean apps using only precompiled built-in shaders never call this so Thin LTO strips
/// `rune-wgsl`. No-op when `wgsl-compiler` is disabled or no hook table is installed.
#[inline]
pub fn register_wgsl_compiler() {
    #[cfg(all(test, feature = "wgsl-compiler"))]
    {
        let _installed = wgsl_hooks_tests::install_test_wgsl_hooks();
    }
    register_metal_wgsl_compiler();
    #[cfg(all(target_os = "windows", feature = "dx12-backend", feature = "wgsl-compiler"))]
    if wgsl_hooks::get().is_some() {
        let _installed = dx12::shader::install_hook_bridge();
    }
}

/// Whether `device` must bypass Rune's offline precompiled `builtin_spv` archive and compile WGSL
/// per stage at runtime (for example ARM Mali-G51 `r18p0` on Android, `#12032`).
#[doc(hidden)]
pub fn needs_runtime_wgsl_compiler(device: &crate::Device) -> bool {
    #[cfg(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop")))]
    {
        device.needs_builtin_spv_bypass()
    }
    #[cfg(not(all(any(target_os = "linux", target_os = "android"), not(feature = "test-gpu-noop"))))]
    {
        let _ = device;
        false
    }
}

/// Whether `device` belongs to Rune's native Apple Metal backend and allocates sampled textures
/// in `MTLStorageMode::Shared` (physical Apple Silicon unified memory).
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn uses_shared_textures(device: &crate::Device) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::uses_shared_textures(device)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Returns a process-unique monotonic non-zero identifier for `encoder` when it belongs to Rune's
/// native Apple Metal backend (`None` on `wgpu-core` / WebGPU backends, whose `CommandEncoder::hash`
/// already encodes generational IDs).
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
#[inline]
pub fn metal_encoder_id(encoder: &crate::CommandEncoder) -> Option<u64> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::encoder_id(encoder)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        None
    }
}

/// Writes texels into a disjoint, never-yet-sampled region of a `Shared` texture directly via
/// `replaceRegion` on physical Apple Silicon native Metal with zero GPU wait and zero
/// `MTLBlitCommandEncoder` (#6505). Returns `false` on all other backends so callers fall back
/// to `queue.write_texture`.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn write_shared_texture_disjoint(
    texture: &crate::Texture,
    mip_level: u32,
    origin: crate::Origin3d,
    data: &[u8],
    layout: crate::TexelCopyBufferLayout,
    size: crate::Extent3d,
) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::write_shared_texture_disjoint(texture, mip_level, origin, data, layout, size)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Atomic per-encoder submission state cell shared between a Metal `Keep` and any
/// `SharedTextureFence` captured while that encoder was still unsubmitted:
/// `0` = pending encode, `1..u64::MAX` = submitted serial, `u64::MAX` = dropped unsubmitted.
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
pub(crate) type SubmitSlot = std::sync::Arc<std::sync::atomic::AtomicU64>;

/// Non-blocking completion fence captured when a region of a shared GPU texture is freed.
///
/// Allows callers such as fixed-size tail pools to reclaim freed sub-rectangles as soon as every
/// GPU submission and open encoder that existed at free time finishes, even while newer encoders
/// and frames keep sampling other slots on the same texture.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum SharedTextureFence {
    /// No GPU work referenced the texture at capture time; immediately reusable.
    Idle,
    /// All references at capture time were already submitted up through queue serial `serial`.
    Submission(u64),
    /// One or more specific unsubmitted encoders/uploads referenced the texture at capture time;
    /// promotes to `Submission(max_serial)` or `Idle` as soon as THOSE encoders submit or drop,
    /// without waiting for overlapping newer encoders to drain to zero.
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    PendingEncode {
        base_serial: u64,
        slots: Vec<SubmitSlot>,
    },
}

impl PartialEq for SharedTextureFence {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Idle, Self::Idle) => true,
            (Self::Submission(a), Self::Submission(b)) => a == b,
            #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
            (
                Self::PendingEncode { base_serial: a, slots: sa },
                Self::PendingEncode { base_serial: b, slots: sb },
            ) => a == b && sa.len() == sb.len() && sa.iter().zip(sb).all(|(x, y)| std::sync::Arc::ptr_eq(x, y)),
            _ => false,
        }
    }
}
impl Eq for SharedTextureFence {}

/// Captures a non-blocking completion fence for `texture`. Non-Shared backends return `Idle`.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn shared_texture_fence(texture: &crate::Texture) -> SharedTextureFence {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::shared_texture_fence(texture)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        SharedTextureFence::Idle
    }
}

/// Non-blocking check advancing `fence` and returning `true` once all GPU work covered by
/// `fence` has completed (even if newer submissions keep using `texture`).
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn is_shared_texture_fence_complete(
    texture: &crate::Texture,
    fence: &mut SharedTextureFence,
) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::is_shared_texture_fence_complete(texture, fence)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        *fence = SharedTextureFence::Idle;
        true
    }
}

/// Non-blocking reap of completed GPU command buffers on `device` without running callbacks.
/// No-op on non-Metal backends.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn reap_shared_device(device: &crate::Device) {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::reap_shared_device(device);
    }
}

/// Eagerly zero-initializes mip 0 of a newly created `Shared` texture while `uses == 0` so
/// subsequent disjoint `replaceRegion` writes never observe uninitialized lazy-init state.
/// No-op on non-Shared backends.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn init_shared_texture_zero(texture: &crate::Texture) {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::init_shared_texture_zero(texture);
    }
}

/// Copies a sub-rectangle `[x..x+width, y..y+height)` from a read-only `Shared` texture `src`
/// into an idle `Shared` texture `dst` in unified memory with zero GPU waits and zero blits.
/// Returns `false` on non-Shared backends or if `dst` is not idle.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn copy_shared_texture_rect(
    src: &crate::Texture,
    dst: &crate::Texture,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::copy_shared_texture_rect(src, dst, x, y, width, height)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Non-blocking check for whether a shared texture has zero in-flight or recorded GPU references.
/// Always returns `true` on non-Shared backends (where `queue.write_texture` is GPU-ordered).
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn is_shared_texture_idle(texture: &crate::Texture) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::is_shared_texture_idle(texture)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        true
    }
}

/// Process-wide count of blocking GPU waits inside `Shared::wait_texture_idle` on native Metal.
#[doc(hidden)]
pub fn metal_shared_texture_waits() -> u64 {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::shared_texture_waits()
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        0
    }
}

/// Process-wide count of `MTLBlitCommandEncoder` instances created on Rune's native Metal backend.
#[doc(hidden)]
pub fn metal_blit_encoders_created() -> u64 {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::blit_encoders_created()
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        0
    }
}

/// Per-device count of `MTLBlitCommandEncoder` instances created on `device` when it belongs to
/// Rune's native Metal backend (0 otherwise).
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn metal_device_blit_encoders_created(device: &crate::Device) -> u64 {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::device_blit_encoders_created(device)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        0
    }
}

/// O(1) driver-reported total bytes currently allocated by the Apple Metal device backing
/// `device` (`-[MTLDevice currentAllocatedSize]`), or `None` on non-Metal backends or OS
/// versions without the selector.
#[cfg_attr(not(target_vendor = "apple"), allow(unused_variables))]
pub fn metal_current_allocated_size(device: &crate::Device) -> Option<u64> {
    #[cfg(target_vendor = "apple")]
    {
        device.current_allocated_size()
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        None
    }
}

/// Opt-in environment switch for GPU-less test hosts (such as a headless Linux container without
/// Vulkan): when set to `"1"`, `"true"`, `"TRUE"`, or `"yes"`, GPU test helpers skip with one
/// clear line (or use wgpu's noop backend when `test-gpu-noop` is enabled for non-pixel tests)
/// instead of failing when no adapter is found. Unset by default so a host with a GPU fails loudly
/// if its adapter disappears.
#[doc(hidden)]
pub const ALLOW_NO_GPU_ENV: &str = "RUNE_ALLOW_NO_GPU";

/// Whether the caller explicitly opted into skipping GPU tests when no adapter is available.
#[doc(hidden)]
pub fn allow_no_gpu_tests() -> bool {
    rune_core::env::flag(ALLOW_NO_GPU_ENV)
}

/// Whether `error` reports that no GPU adapter exists on the host (as opposed to a device error,
/// shader rejection, or an unmatched `WGPU_ADAPTER_NAME`).
#[doc(hidden)]
pub fn is_missing_adapter_error(error: &str) -> bool {
    error.starts_with("no GPU adapter:")
}

/// Handles a GPU initialization error in a test: returns `true` (after printing one clear skip
/// line) only when [`ALLOW_NO_GPU_ENV`] is set and `error` reports a missing adapter. Otherwise
/// panics with `error` so real GPU failures or missing adapters without the opt-in switch fail
/// loudly.
#[doc(hidden)]
pub fn skip_test_without_gpu(error: &str) -> bool {
    skip_test_without_gpu_with(allow_no_gpu_tests(), error)
}

#[doc(hidden)]
pub fn skip_test_without_gpu_with(allow: bool, error: &str) -> bool {
    if allow && is_missing_adapter_error(error) {
        rune_core::eprintln_lossy!("skipped: {error} ({ALLOW_NO_GPU_ENV}=1)");
        return true;
    }
    panic!("{error}");
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
use rune_objc::AnyObject;

/// Creates a `wgpu::Surface<'static>` targeting a live `CALayer` / `CAMetalLayer` pointer on
/// `instance`.
///
/// Uses Rune's native Metal backend directly when `instance` is a native Metal instance (so lean
/// Apple builds without `wgpu-metal-fallback` never need `wgpu/metal`'s
/// `SurfaceTargetUnsafe::CoreAnimationLayer` variant), and falls back to
/// `SurfaceTargetUnsafe::CoreAnimationLayer` for wgpu Metal instances when
/// `wgpu-metal-fallback` is enabled.
///
/// # Safety
///
/// `layer` must be a valid, non-null `CALayer` / `CAMetalLayer` pointer that outlives the
/// returned surface, and surface creation / presentation must run on a thread allowed to touch
/// that layer.
#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub unsafe fn create_metal_surface_from_layer(
    instance: &crate::Instance,
    layer: *mut std::ffi::c_void,
) -> Result<crate::Surface<'static>, String> {
    let _ = instance;
    if layer.is_null() {
        return Err("null CAMetalLayer pointer".into());
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
    {
        // SAFETY: caller guarantees non-null `layer` is a valid live `CALayer` / `CAMetalLayer`.
        unsafe { metal::exports::Surface::from_ca_layer(layer) }
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop"))))]
    {
        Err("creating a CAMetalLayer surface requires Rune's native `metal-backend` feature".into())
    }
}

/// Runs `f` on the `CAMetalLayer` `surface` presents into, or `None` on non-Metal surfaces.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop"))), allow(unused_variables))]
pub fn with_layer<R>(surface: &crate::Surface<'_>, f: impl FnOnce(&AnyObject) -> R) -> Option<R> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
    {
        Some(f(surface.layer()))
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop"))))]
    {
        None
    }
}

/// Runs `f` on the `CAMetalDrawable` backing `texture` (conforming to `MTLDrawable`), or `None`
/// on non-Metal surfaces or after the drawable has been consumed.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop"))), allow(unused_variables))]
pub fn with_drawable<R>(texture: &crate::SurfaceTexture, f: impl FnOnce(&AnyObject) -> R) -> Option<R> {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop")))]
    {
        texture.drawable().map(f)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend", not(feature = "test-gpu-noop"))))]
    {
        None
    }
}

/// Why a non-transactional native Metal `get_current_texture` returned `Timeout`.
#[cfg(any(target_os = "macos", target_os = "ios", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetalTimeoutReason {
    /// Per-surface in-flight GPU frame slot budget was full (`try_pace_surface`); an off-thread
    /// completion wake was armed for the oldest in-flight frame.
    SlotBusy,
    /// `CAMetalLayer::nextDrawable()` timed out and returned `nil`.
    NextDrawableNil,
}

/// Whether `queue` is Rune's native Metal backend's, where a frame's submit and present commit
/// one command buffer, too cheap to hand to a present thread.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(feature = "metal-backend"), allow(unused_variables))]
pub fn native(queue: &crate::Queue) -> bool {
    #[cfg(feature = "metal-backend")]
    return metal::owns(queue);
    #[cfg(not(feature = "metal-backend"))]
    {
        false
    }
}

/// Registers or clears a wake callback invoked off the main thread once a contended in-flight
/// frame on `surface` finishes and retires its drawable back to `CAMetalLayer`.
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(feature = "metal-backend"), allow(unused_variables))]
pub fn set_frame_slot_wake(
    surface: &crate::Surface<'_>,
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
) -> bool {
    #[cfg(feature = "metal-backend")]
    return metal::set_frame_slot_wake(surface, wake);
    #[cfg(not(feature = "metal-backend"))]
    {
        drop(wake);
        false
    }
}

/// Registers a ticketed wake callback whose active ticket is captured from `ticket` at arm time
/// and passed directly to `wake` once the contended in-flight frame retires.
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(feature = "metal-backend"), allow(unused_variables))]
pub fn set_frame_slot_wake_ticketed(
    surface: &crate::Surface<'_>,
    ticket: std::sync::Arc<std::sync::atomic::AtomicU64>,
    wake: std::sync::Arc<dyn Fn(u64) + Send + Sync>,
) -> bool {
    #[cfg(feature = "metal-backend")]
    return metal::set_frame_slot_wake_ticketed(surface, ticket, wake);
    #[cfg(not(feature = "metal-backend"))]
    {
        drop((ticket, wake));
        false
    }
}

/// Updates the active in-flight frame latency (`1` for 2 drawables, `2` for 3 drawables) on a
/// configured Rune native Metal surface without running a full `Surface::configure`.
///
/// Raising `1 -> 2` applies immediately (`CAMetalLayer.maximumDrawableCount = 3`). Lowering
/// `2 -> 1` reaps completed command buffers first and returns `false` without mutating the layer
/// if any presented frame for `surface` is still in flight on the GPU.
///
/// Returns `false` on non-native / non-Metal backends or unconfigured surfaces.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn set_metal_surface_frame_latency(surface: &crate::Surface<'_>, max_in_flight: u32) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::set_surface_frame_latency(surface, max_in_flight)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Sets or clears the host occlusion hint on a native Metal surface.
///
/// - Passing `false` (or `Some(false)`) lets main-thread `Surface::get_current_texture` acquire a
///   drawable even while AppKit still reports the window as occluded (for example, drawing a
///   window's first frame before ordering it in, or redrawing a covered window after a resize). The
///   override automatically returns to live AppKit `NSWindow.occlusionState` checks the first time
///   AppKit reports the window visible, so a later genuine occlusion still returns
///   `CurrentSurfaceTexture::Occluded` without stalling in `nextDrawable`.
/// - Passing `true` (or `Some(true)`) marks the surface occluded for an active off-main-thread
///   `MetalSurfaceLease` while keeping main-thread acquires on live AppKit `NSWindow.occlusionState`
///   checks (so a stale `true` cannot freeze a visible window).
/// - Passing `None` immediately clears any override back to automatic AppKit checks on the main
///   thread (and non-occluded on an off-main lease).
///
/// Returns `true` when `surface` belongs to Rune's native Metal backend, and `false` otherwise.
pub fn set_metal_surface_occluded(
    surface: &crate::Surface<'_>,
    occluded: impl Into<Option<bool>>,
) -> bool {
    set_metal_surface_occluded_inner(surface, occluded.into())
}

#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
fn set_metal_surface_occluded_inner(surface: &crate::Surface<'_>, occluded: Option<bool>) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::set_surface_host_occluded(surface, occluded)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Marks whether an exclusive off-main-thread `MetalSurfaceLease` currently owns `surface`.
#[doc(hidden)]
#[cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(unused_variables))]
pub fn set_metal_surface_off_main_lease(surface: &crate::Surface<'_>, active: bool) -> bool {
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    {
        metal::set_surface_off_main_lease(surface, active)
    }
    #[cfg(not(all(target_vendor = "apple", feature = "metal-backend")))]
    {
        false
    }
}

/// Takes and clears the reason behind the most recent `Timeout` returned by a native Metal
/// `surface.get_current_texture()` call, distinguishing per-surface GPU-slot backpressure
/// (`SlotBusy`) from `CAMetalLayer::nextDrawable()` returning `nil` (`NextDrawableNil`).
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[cfg_attr(not(feature = "metal-backend"), allow(unused_variables))]
pub fn take_frame_timeout_reason(surface: &crate::Surface<'_>) -> Option<MetalTimeoutReason> {
    #[cfg(feature = "metal-backend")]
    return metal::take_frame_timeout_reason(surface);
    #[cfg(not(feature = "metal-backend"))]
    {
        None
    }
}

/// Rust-heap breakdown gauge tracking CPU-side `wgpu` device, pipeline, shader-module, layout,
/// sampler, and pipeline-cache bookkeeping structures retained across `rune-gpu` and `rune-render`
/// (strictly separate from `GpuLogical` VRAM/unified-memory allocations).
pub static WGPU_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.gpu.wgpu_cpu");

/// Conservative per-device CPU-side Rust-heap bytes for opaque `wgpu-core` / `wgpu-hal` device
/// hub, tracker, and suballocator bookkeeping (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_DEVICE_BYTES: usize = 128 * 1024;

/// Conservative CPU-side Rust-heap bytes per retained `wgpu::RenderPipeline` (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_PIPELINE_BYTES: usize = 16 * 1024;

/// Conservative CPU-side Rust-heap bytes per distinct retained `wgpu::ShaderModule`
/// (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_SHADER_MODULE_BYTES: usize = 32 * 1024;

/// Conservative CPU-side Rust-heap bytes per retained `wgpu::BindGroupLayout` or
/// `wgpu::PipelineLayout` (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_LAYOUT_BYTES: usize = 1024;

/// Conservative CPU-side Rust-heap bytes per retained `wgpu::Sampler` (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_SAMPLER_BYTES: usize = 512;

/// Conservative CPU-side Rust-heap bytes for an open `wgpu::PipelineCache` Rust wrapper
/// (excludes off-heap driver mmaps; `rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_PIPELINE_CACHE_BYTES: usize = 4 * 1024;

/// Conservative CPU-side Rust-heap bytes for a persistent Vulkan disk-cache coordinator retained
/// after the `wgpu::PipelineCache` handle itself is released (`rune.gpu.wgpu_cpu`).
#[doc(hidden)]
pub const WGPU_CPU_PIPELINE_CACHE_COORD_BYTES: usize = 256;

/// Creates an empty [`procwatch::Lease`] bound to [`WGPU_CPU_GAUGE`].
#[doc(hidden)]
pub const fn wgpu_cpu_lease() -> procwatch::Lease {
    procwatch::Lease::empty(&WGPU_CPU_GAUGE)
}

#[cfg(test)]
mod wgpu_cpu_tests {
    use super::*;

    #[test]
    fn wgpu_cpu_gauge_is_heap_kind_and_leases_balance_without_underflow() {
        assert_eq!(WGPU_CPU_GAUGE.name(), "rune.gpu.wgpu_cpu");
        assert_eq!(WGPU_CPU_GAUGE.kind(), procwatch::GaugeKind::Heap);

        let mut lease_a = wgpu_cpu_lease();
        let mut lease_b = wgpu_cpu_lease();
        assert_eq!((lease_a.bytes(), lease_b.bytes()), (0, 0));

        let target_a = WGPU_CPU_DEVICE_BYTES + WGPU_CPU_PIPELINE_BYTES * 2;
        let target_b = WGPU_CPU_SHADER_MODULE_BYTES + WGPU_CPU_LAYOUT_BYTES;
        lease_a.set(target_a);
        lease_b.set(target_b);
        if procwatch::gauges_enabled() {
            assert_eq!(lease_a.bytes(), target_a);
            assert_eq!(lease_b.bytes(), target_b);
            assert!(WGPU_CPU_GAUGE.get() >= (target_a + target_b) as i64);
        }

        lease_a.set(WGPU_CPU_DEVICE_BYTES);
        if procwatch::gauges_enabled() {
            assert_eq!(lease_a.bytes(), WGPU_CPU_DEVICE_BYTES);
            assert!(WGPU_CPU_GAUGE.get() >= (WGPU_CPU_DEVICE_BYTES + target_b) as i64);
        }

        drop(lease_a);
        if procwatch::gauges_enabled() {
            assert!(WGPU_CPU_GAUGE.get() >= target_b as i64);
        }
        drop(lease_b);
        assert!(WGPU_CPU_GAUGE.get() >= 0, "rune.gpu.wgpu_cpu must never underflow");
    }
}
