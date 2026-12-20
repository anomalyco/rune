//! Storage-mode policy for sampled textures on Rune's native Metal backend.
//!
//! Physical Apple Silicon GPUs share unified memory with the CPU, so sampled textures without
//! GPU-write or copy-source usages allocate as `MTLStorageMode::Shared` (CPU-zeroed on creation,
//! updated in place via `replaceRegion` while idle, and staged through a blit while in flight).
//!
//! Intel/AMD GPUs (`!supportsFamily(Apple1)`), Apple Virtualization paravirtual GPUs
//! (`Apple Paravirtual device`, which advertise `Apple1`..`Apple5` over a guest-to-host command
//! proxy rather than direct Apple Silicon unified memory), and Apple Simulator Metal devices
//! (`MTLSimDevice` / `MTLSimTexture`, which back `Shared` textures with a client-side CPU shadow
//! buffer) keep `MTLStorageMode::Private` and staged GPU blits only, matching `wgpu-hal`.

/// Whether `name` identifies an Apple paravirtualized Metal GPU (`Apple Paravirtual device`,
/// `Apple Paravirtual device GPU`, etc.).
pub(crate) fn is_paravirtual_device(name: &str) -> bool {
    const NEEDLE: &[u8] = b"paravirtual";
    name.as_bytes()
        .windows(NEEDLE.len())
        .any(|window| window.eq_ignore_ascii_case(NEEDLE))
}

/// Whether `name` identifies an Apple Simulator Metal GPU (`Apple iOS simulator GPU`,
/// `Apple tvOS simulator GPU`, etc.).
pub(crate) fn is_simulator_device(name: &str) -> bool {
    const NEEDLE: &[u8] = b"simulator";
    name.as_bytes()
        .windows(NEEDLE.len())
        .any(|window| window.eq_ignore_ascii_case(NEEDLE))
}

/// Pure policy helper for [`device_supports_shared_textures`] taking an explicit
/// `simulator_target` flag (`cfg!(target_abi = "sim")`) so host and simulator paths can both be
/// unit-tested.
///
/// `MTLSimTexture` backs `MTLStorageMode::Shared` textures with a client-side CPU shadow buffer in
/// the simulator process, so CPU `replaceRegion` uploads (for example, icon masks) flush dirtied
/// pages to the host texture and overwrite earlier GPU-only `FillPass` glyph slots on those pages.
/// Excluding both `simulator_target` (physical Apple Silicon hosts where `MTLSimDevice::name`
/// forwards the host GPU name such as `"Apple M4 Max"`) and [`is_simulator_device`] (paravirtual
/// CI names such as `"Apple iOS simulator GPU"`) routes simulators to `MTLStorageMode::Private`
/// with GPU-ordered staged blits.
pub(crate) fn device_supports_shared_textures_for(
    apple_family: bool,
    simulator_target: bool,
    name: &str,
) -> bool {
    apple_family
        && !simulator_target
        && !is_paravirtual_device(name)
        && !is_simulator_device(name)
}

/// Whether a Metal device reporting `apple_family` (`supportsFamily(Apple1)`) and `name`
/// (`MTLDevice::name`) should allocate sampled textures as `MTLStorageMode::Shared`.
pub(crate) fn device_supports_shared_textures(apple_family: bool, name: &str) -> bool {
    device_supports_shared_textures_for(apple_family, cfg!(target_abi = "sim"), name)
}

/// Whether `desc` should use `MTLStorageMode::Shared` on a Metal device where
/// [`device_supports_shared_textures`] returned `device_supports`.
///
/// Sampled textures (`TEXTURE_BINDING | COPY_DST`), including block-compressed `ASTC` / `BC` /
/// `ETC2` textures, use unified `Shared` memory on physical Apple Silicon so uploads land directly
/// via `replaceRegion` without opening an `MTLBlitCommandEncoder`. Single-sample 2D `R8Unorm`
/// textures that combine `COPY_DST` with `RENDER_ATTACHMENT` (the Windfoil glyph and icon atlas)
/// also use `Shared` on physical Apple Silicon; colour render targets, pure GPU render targets
/// without `COPY_DST`, `STORAGE_BINDING`, and `COPY_SRC` textures stay `Private` to keep
/// lossless GPU compression and lazy clears.
pub(crate) fn use_shared_texture(device_supports: bool, desc: &crate::TextureDescriptor<'_>) -> bool {
    use crate::types::TextureUsages as U;
    let shared_r8_atlas = desc.format == crate::types::TextureFormat::R8Unorm
        && desc.dimension == crate::types::TextureDimension::D2
        && desc.usage.contains(U::COPY_DST);
    let forbidden = if shared_r8_atlas {
        U::STORAGE_BINDING | U::COPY_SRC
    } else {
        U::RENDER_ATTACHMENT | U::STORAGE_BINDING | U::COPY_SRC
    };
    device_supports
        && desc.sample_count == 1
        && !desc.format.is_depth_stencil_format()
        && desc.format.block_copy_size(None).is_some()
        && desc.usage.intersects(U::COPY_DST | U::TEXTURE_BINDING)
        && !desc.usage.intersects(forbidden)
}

#[cfg(test)]
#[path = "shared_texture_tests.rs"]
mod tests;
