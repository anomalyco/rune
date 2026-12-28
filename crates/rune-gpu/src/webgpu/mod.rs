//! Direct static WebGPU (`wasm32`) backend speaking straight to the browser's `navigator.gpu`
//! with concrete zero-vtable structs, stable `#[wasm_bindgen]` bindings (zero
//! `--cfg=web_sys_unstable_apis`), first-class async pipeline compilation, built-in deferred
//! buffer `.destroy()`, and native monotonic `NonZeroU64` device identities.

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) mod bindings;
pub(crate) mod cache;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod command;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod device;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod external;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod pipeline;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod resources;
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
mod staged_write;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod surface;

#[cfg(test)]
#[path = "staged_write_tests.rs"]
mod staged_write_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "resources/mapped.rs"]
mod mapped_native_tests;

use core::cell::{Cell, RefCell};
use core::num::NonZeroU64;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::types::{
    AddressMode, AstcBlock, AstcChannel, BlendFactor, BlendOperation, BufferAddress,
    BufferBindingType, COPY_BUFFER_ALIGNMENT, CompareFunction, CompositeAlphaMode, DeviceType,
    ErrorFilter, Face, Features, FilterMode, FrontFace, IndexFormat, Limits, MapRangeError,
    MipmapFilterMode, PowerPreference, PredefinedColorSpace, PrimitiveTopology, QueryType,
    SamplerBindingType, SourceLocation, StencilOperation, StorageTextureAccess, StoreOp,
    SurfaceColorSpace, TextureAspect, TextureDimension, TextureFormat, TextureSampleType,
    TextureViewDimension, VertexFormat, VertexStepMode,
};

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use device::{WebGpuAdapter, WebGpuDevice, WebGpuInstance, raw_js_device};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use external::{CopyExternalImageSourceInfo, ExternalImageSource};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use resources::WebGpuQueue;

pub use crate::types::WriteOnly;

static NEXT_ENCODER_ID: AtomicU64 = AtomicU64::new(1);

/// Allocates a process-unique monotonic non-zero device identity (`Device::identity()` / `key()`),
/// sharing the global `DeviceKey::next()` counter so WebGPU and Noop devices never collide.
#[inline]
pub fn next_device_identity() -> NonZeroU64 {
    crate::types::DeviceKey::next().0
}

/// Allocates a process-unique monotonic non-zero encoder ID for `CommandEncoder: Hash`.
#[inline]
pub fn next_encoder_identity() -> NonZeroU64 {
    loop {
        if let Some(nz) = NonZeroU64::new(NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed)) {
            return nz;
        }
    }
}

const MAX_RETAINED_SCRATCH_POOLED: usize = 8;
const MAX_RETAINED_SCRATCH_CAP: usize = 256;

/// Per-buffer encoder stamp and use-count hooks shared by `command.rs` and native unit tests.
trait RetainableBuffer: Clone {
    fn last_retained_encoder(&self) -> u64;
    fn set_last_retained_encoder(&self, encoder_id: u64);
    fn acquire_use(&self);
    fn release_use(&self);
}

#[inline]
fn retain_stamped<B: RetainableBuffer>(
    encoder_id: NonZeroU64,
    list: &RefCell<Option<Vec<B>>>,
    buffer: &B,
) {
    let id = encoder_id.get();
    if buffer.last_retained_encoder() == id {
        return;
    }
    let mut guard = list.borrow_mut();
    let Some(entries) = guard.as_mut() else {
        return;
    };
    buffer.set_last_retained_encoder(id);
    buffer.acquire_use();
    entries.push(buffer.clone());
}

#[inline]
fn retain_slice_stamped<B: RetainableBuffer>(
    encoder_id: NonZeroU64,
    list: &RefCell<Option<Vec<B>>>,
    buffers: &[B],
) {
    let id = encoder_id.get();
    let Some(first_miss) = buffers.iter().position(|b| b.last_retained_encoder() != id) else {
        return;
    };
    let mut guard = list.borrow_mut();
    let Some(entries) = guard.as_mut() else {
        return;
    };
    for buffer in &buffers[first_miss..] {
        if buffer.last_retained_encoder() != id {
            buffer.set_last_retained_encoder(id);
            buffer.acquire_use();
            entries.push(buffer.clone());
        }
    }
}

#[inline]
fn release_unsubmitted_retained<B: RetainableBuffer>(encoder_id: NonZeroU64, buffers: &mut Vec<B>) {
    let id = encoder_id.get();
    for buf in buffers.drain(..) {
        if buf.last_retained_encoder() == id {
            buf.set_last_retained_encoder(0);
        }
        buf.release_use();
    }
}

#[inline]
fn pop_retained_scratch<T>(pool: &RefCell<Vec<Vec<T>>>) -> Vec<T> {
    pool.try_borrow_mut().ok().and_then(|mut p| p.pop()).unwrap_or_default()
}

#[inline]
fn recycle_retained_scratch<T>(pool: &RefCell<Vec<Vec<T>>>, closed: &Cell<bool>, mut buffers: Vec<T>) {
    let cap = buffers.capacity();
    if closed.get() || cap == 0 || cap > MAX_RETAINED_SCRATCH_CAP {
        return;
    }
    buffers.clear();
    if let Ok(mut guard) = pool.try_borrow_mut() && guard.len() < MAX_RETAINED_SCRATCH_POOLED {
        guard.push(buffers);
    }
}

#[inline]
fn merge_retained_scratch<T>(pool: &RefCell<Vec<Vec<T>>>, closed: &Cell<bool>, dst: &mut Vec<T>, mut src: Vec<T>) {
    if src.is_empty() {
        recycle_retained_scratch(pool, closed, src);
    } else if dst.is_empty() {
        recycle_retained_scratch(pool, closed, core::mem::replace(dst, src));
    } else {
        dst.extend(src.drain(..));
        recycle_retained_scratch(pool, closed, src);
    }
}

fn clear_retained_scratch<T>(pool: &RefCell<Vec<Vec<T>>>, closed: &Cell<bool>) {
    closed.set(true);
    let drained = match pool.try_borrow_mut() {
        Ok(mut p) => core::mem::take(&mut *p),
        Err(_) => Vec::new(),
    };
    drop(drained);
}

/// Computes the 4-byte-aligned size required for `create_buffer_init` `mappedAtCreation` buffers.
#[inline]
#[must_use]
pub const fn padded_buffer_init_size(unpadded: BufferAddress) -> BufferAddress {
    unpadded.div_ceil(COPY_BUFFER_ALIGNMENT) * COPY_BUFFER_ALIGNMENT
}

/// Classifies a WebGPU adapter's `DeviceType` from `GPUAdapterInfo.isFallbackAdapter`.
#[inline]
#[must_use]
pub const fn classify_adapter_device_type(is_fallback_adapter: bool) -> DeviceType {
    if is_fallback_adapter { DeviceType::Cpu } else { DeviceType::Other }
}

/// Returns `(update_width, update_height)` indicating which canvas backing-store axes differ from
/// `current` so callers avoid redundant `set_width` / `set_height` assignments that reset the DOM
/// canvas resource in browsers even when the dimensions are unchanged.
#[inline]
#[must_use]
pub const fn canvas_dimension_updates(current: (u32, u32), target: (u32, u32)) -> (bool, bool) {
    (current.0 != target.0, current.1 != target.1)
}

/// Classification of a synchronous JS exception thrown by `GPUCanvasContext.getCurrentTexture()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AcquireExceptionStatus {
    /// Context was unconfigured or invalidated; callers should reconfigure and retry.
    Outdated,
    /// Swapchain or device acquisition failed for another reason.
    Lost,
}

/// Classifies a synchronous JS exception thrown by `GPUCanvasContext.getCurrentTexture()`.
///
/// Browser WebGPU throws `DOMException("InvalidStateError")` when the canvas context is not
/// configured or was invalidated; those map to [`AcquireExceptionStatus::Outdated`] while other
/// exceptions map to [`AcquireExceptionStatus::Lost`].
#[must_use]
pub fn classify_acquire_exception(
    name: Option<&str>,
    message: Option<&str>,
) -> AcquireExceptionStatus {
    if name.is_some_and(|n| n.eq_ignore_ascii_case("InvalidStateError")) {
        return AcquireExceptionStatus::Outdated;
    }
    if let Some(msg) = message {
        let lower = msg.to_ascii_lowercase();
        if lower.contains("invalidstateerror")
            || lower.contains("not configured")
            || lower.contains("unconfigured")
        {
            return AcquireExceptionStatus::Outdated;
        }
    }
    AcquireExceptionStatus::Lost
}

/// Whether a `GPUDevice.popErrorScope()` rejection name signals device loss or teardown
/// (`OperationError` / `AbortError`) rather than a captured GPU error.
#[inline]
#[must_use]
pub fn is_device_lost_scope_rejection(name: Option<&str>) -> bool {
    matches!(name, Some("OperationError" | "AbortError"))
}

/// Validates a mapped subrange `[req_start..req_end]` against an active mapped region
/// `[map_start..map_end]`, writability, and existing active view ranges.
pub fn validate_mapped_subrange(
    map_start: BufferAddress,
    map_end: BufferAddress,
    writable: bool,
    req_start: BufferAddress,
    req_end: BufferAddress,
    want_mut: bool,
    active_ranges: &[(BufferAddress, BufferAddress, bool)],
) -> Result<(), MapRangeError> {
    if want_mut && !writable {
        return Err(MapRangeError("buffer is not mapped for writing".into()));
    }
    if req_start < map_start || req_end > map_end || req_start > req_end {
        return Err(MapRangeError(format!(
            "requested range {req_start}..{req_end} lies outside mapped range {map_start}..{map_end}"
        )));
    }
    if req_start != req_end {
        for &(s, e, is_mut) in active_ranges {
            let overlaps = req_start < e && s < req_end;
            if overlaps && (want_mut || is_mut) {
                return Err(MapRangeError(format!(
                    "requested range {req_start}..{req_end} overlaps active mapped view {s}..{e}"
                )));
            }
        }
    }
    Ok(())
}

/// Converts a UTF-16 code-unit offset inside `source` into a clamped UTF-8 byte offset.
#[must_use]
pub fn utf16_offset_to_utf8_byte(source: &str, utf16_offset: u32) -> u32 {
    let target = utf16_offset as usize;
    let mut utf16_pos = 0usize;
    for (byte_idx, ch) in source.char_indices() {
        if utf16_pos >= target {
            return byte_idx.min(u32::MAX as usize) as u32;
        }
        utf16_pos += ch.len_utf16();
    }
    source.len().min(u32::MAX as usize) as u32
}

/// Maps a WebGPU `GPUCompilationMessage` UTF-16 source location into UTF-8 byte offsets and
/// 1-based line/column positions.
#[must_use]
pub fn map_compilation_location(
    source: &str,
    line_num: u32,
    line_pos_utf16: u32,
    offset_utf16: u32,
    length_utf16: u32,
) -> SourceLocation {
    let start_byte = utf16_offset_to_utf8_byte(source, offset_utf16);
    let end_byte = utf16_offset_to_utf8_byte(source, offset_utf16.saturating_add(length_utf16));
    let line_position = if line_num > 0 {
        source
            .split('\n')
            .nth((line_num - 1) as usize)
            .map(|line| {
                let line = line.strip_suffix('\r').unwrap_or(line);
                utf16_offset_to_utf8_byte(line, line_pos_utf16.saturating_sub(1)).saturating_add(1)
            })
            .unwrap_or(line_pos_utf16)
    } else {
        line_pos_utf16
    };
    SourceLocation {
        line_number: line_num,
        line_position,
        offset: start_byte,
        length: end_byte.saturating_sub(start_byte),
    }
}

/// Canonical WebGPU `GPUFeatureName` table for features exposed by Rune.
pub const WEBGPU_FEATURE_MAP: &[(Features, &str)] = &[
    (Features::DEPTH_CLIP_CONTROL, "depth-clip-control"),
    (Features::DEPTH32FLOAT_STENCIL8, "depth32float-stencil8"),
    (Features::TEXTURE_COMPRESSION_BC, "texture-compression-bc"),
    (Features::TEXTURE_COMPRESSION_BC_SLICED_3D, "texture-compression-bc-sliced-3d"),
    (Features::TEXTURE_COMPRESSION_ETC2, "texture-compression-etc2"),
    (Features::TEXTURE_COMPRESSION_ASTC, "texture-compression-astc"),
    (Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D, "texture-compression-astc-sliced-3d"),
    (Features::TIMESTAMP_QUERY, "timestamp-query"),
    (Features::INDIRECT_FIRST_INSTANCE, "indirect-first-instance"),
    (Features::SHADER_F16, "shader-f16"),
    (Features::RG11B10UFLOAT_RENDERABLE, "rg11b10ufloat-renderable"),
    (Features::BGRA8UNORM_STORAGE, "bgra8unorm-storage"),
    (Features::FLOAT32_FILTERABLE, "float32-filterable"),
    (Features::FLOAT32_BLENDABLE, "float32-blendable"),
    (Features::DUAL_SOURCE_BLENDING, "dual-source-blending"),
    (Features::CLIP_DISTANCES, "clip-distances"),
    (Features::PRIMITIVE_INDEX, "primitive-index"),
    (Features::SUBGROUP, "subgroups"),
    (Features::TEXTURE_FORMAT_16BIT_NORM, "texture-formats-tier1"),
];

#[must_use]
pub fn features_from_webgpu_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Features {
    let mut mask = Features::empty();
    for name in names {
        if let Some(&(bit, _)) = WEBGPU_FEATURE_MAP.iter().find(|&&(_, idl)| idl == name) {
            mask |= bit;
        }
    }
    mask
}

#[must_use]
pub fn features_to_webgpu_names(features: Features) -> Vec<&'static str> {
    WEBGPU_FEATURE_MAP
        .iter()
        .filter_map(|&(bit, idl)| features.contains(bit).then_some(idl))
        .collect()
}

/// Validates that every required feature and WebGPU limit is supported by the adapter instead of
/// silently downgrading required capabilities.
pub fn validate_webgpu_device_request(
    required_features: Features,
    supported_features: Features,
    required_limits: &Limits,
    supported_limits: &Limits,
) -> Result<Features, String> {
    let known = WEBGPU_FEATURE_MAP
        .iter()
        .fold(Features::empty(), |acc, &(bit, _)| acc | bit);
    let unsupported = required_features - (supported_features & known);
    if !unsupported.is_empty() {
        return Err(format!("adapter does not support required WebGPU features: {unsupported:?}"));
    }
    if !required_limits.check_limits(supported_limits) {
        return Err("requested WebGPU limits exceed adapter capabilities".into());
    }
    Ok(required_features)
}

#[must_use]
pub const fn webgpu_alpha_mode(mode: CompositeAlphaMode) -> &'static str {
    match mode {
        CompositeAlphaMode::PreMultiplied
        | CompositeAlphaMode::PostMultiplied
        | CompositeAlphaMode::Inherit => "premultiplied",
        CompositeAlphaMode::Opaque | CompositeAlphaMode::Auto => "opaque",
    }
}

#[must_use]
pub const fn webgpu_color_space(space: SurfaceColorSpace) -> &'static str {
    match space {
        SurfaceColorSpace::DisplayP3 | SurfaceColorSpace::ExtendedDisplayP3 => "display-p3",
        _ => "srgb",
    }
}

/// Selects `"extended"` tone mapping for encoded extended-range fp16 surfaces (`Rgba16Float`,
/// `ExtendedSrgb`, `ExtendedDisplayP3`); WebGPU canvases have no linear transfer space.
#[must_use]
pub const fn webgpu_tone_mapping_mode(
    format: TextureFormat,
    space: SurfaceColorSpace,
) -> &'static str {
    if matches!(format, TextureFormat::Rgba16Float)
        || matches!(
            space,
            SurfaceColorSpace::ExtendedSrgb | SurfaceColorSpace::ExtendedDisplayP3
        )
    {
        "extended"
    } else {
        "standard"
    }
}

#[must_use]
pub const fn power_preference_to_webgpu(pref: PowerPreference) -> Option<&'static str> {
    match pref {
        PowerPreference::None => None,
        PowerPreference::LowPower => Some("low-power"),
        PowerPreference::HighPerformance => Some("high-performance"),
    }
}

#[must_use]
pub const fn error_filter_to_webgpu(filter: ErrorFilter) -> &'static str {
    match filter {
        ErrorFilter::Validation => "validation",
        ErrorFilter::OutOfMemory => "out-of-memory",
        ErrorFilter::Internal => "internal",
    }
}

#[must_use]
pub const fn predefined_color_space_to_webgpu(space: PredefinedColorSpace) -> &'static str {
    match space {
        PredefinedColorSpace::Srgb => "srgb",
        PredefinedColorSpace::DisplayP3 => "display-p3",
    }
}

const TEXTURE_FORMAT_TABLE: &[(TextureFormat, &str)] = {
    use TextureFormat as F;
    &[
        (F::R8Unorm, "r8unorm"), (F::R8Snorm, "r8snorm"), (F::R8Uint, "r8uint"), (F::R8Sint, "r8sint"),
        (F::R16Uint, "r16uint"), (F::R16Sint, "r16sint"), (F::R16Unorm, "r16unorm"),
        (F::R16Snorm, "r16snorm"), (F::R16Float, "r16float"),
        (F::Rg8Unorm, "rg8unorm"), (F::Rg8Snorm, "rg8snorm"), (F::Rg8Uint, "rg8uint"), (F::Rg8Sint, "rg8sint"),
        (F::R32Uint, "r32uint"), (F::R32Sint, "r32sint"), (F::R32Float, "r32float"),
        (F::Rg16Uint, "rg16uint"), (F::Rg16Sint, "rg16sint"), (F::Rg16Unorm, "rg16unorm"),
        (F::Rg16Snorm, "rg16snorm"), (F::Rg16Float, "rg16float"),
        (F::Rgba8Unorm, "rgba8unorm"), (F::Rgba8UnormSrgb, "rgba8unorm-srgb"),
        (F::Rgba8Snorm, "rgba8snorm"), (F::Rgba8Uint, "rgba8uint"), (F::Rgba8Sint, "rgba8sint"),
        (F::Bgra8Unorm, "bgra8unorm"), (F::Bgra8UnormSrgb, "bgra8unorm-srgb"),
        (F::Rgb9e5Ufloat, "rgb9e5ufloat"), (F::Rgb10a2Uint, "rgb10a2uint"),
        (F::Rgb10a2Unorm, "rgb10a2unorm"), (F::Rg11b10Ufloat, "rg11b10ufloat"),
        (F::Rg32Uint, "rg32uint"), (F::Rg32Sint, "rg32sint"), (F::Rg32Float, "rg32float"),
        (F::Rgba16Uint, "rgba16uint"), (F::Rgba16Sint, "rgba16sint"), (F::Rgba16Unorm, "rgba16unorm"),
        (F::Rgba16Snorm, "rgba16snorm"), (F::Rgba16Float, "rgba16float"),
        (F::Rgba32Uint, "rgba32uint"), (F::Rgba32Sint, "rgba32sint"), (F::Rgba32Float, "rgba32float"),
        (F::Stencil8, "stencil8"), (F::Depth16Unorm, "depth16unorm"), (F::Depth24Plus, "depth24plus"),
        (F::Depth24PlusStencil8, "depth24plus-stencil8"), (F::Depth32Float, "depth32float"),
        (F::Depth32FloatStencil8, "depth32float-stencil8"),
        (F::Bc1RgbaUnorm, "bc1-rgba-unorm"), (F::Bc1RgbaUnormSrgb, "bc1-rgba-unorm-srgb"),
        (F::Bc2RgbaUnorm, "bc2-rgba-unorm"), (F::Bc2RgbaUnormSrgb, "bc2-rgba-unorm-srgb"),
        (F::Bc3RgbaUnorm, "bc3-rgba-unorm"), (F::Bc3RgbaUnormSrgb, "bc3-rgba-unorm-srgb"),
        (F::Bc4RUnorm, "bc4-r-unorm"), (F::Bc4RSnorm, "bc4-r-snorm"),
        (F::Bc5RgUnorm, "bc5-rg-unorm"), (F::Bc5RgSnorm, "bc5-rg-snorm"),
        (F::Bc6hRgbUfloat, "bc6h-rgb-ufloat"), (F::Bc6hRgbFloat, "bc6h-rgb-float"),
        (F::Bc7RgbaUnorm, "bc7-rgba-unorm"), (F::Bc7RgbaUnormSrgb, "bc7-rgba-unorm-srgb"),
        (F::Etc2Rgb8Unorm, "etc2-rgb8unorm"), (F::Etc2Rgb8UnormSrgb, "etc2-rgb8unorm-srgb"),
        (F::Etc2Rgb8A1Unorm, "etc2-rgb8a1unorm"), (F::Etc2Rgb8A1UnormSrgb, "etc2-rgb8a1unorm-srgb"),
        (F::Etc2Rgba8Unorm, "etc2-rgba8unorm"), (F::Etc2Rgba8UnormSrgb, "etc2-rgba8unorm-srgb"),
        (F::EacR11Unorm, "eac-r11unorm"), (F::EacR11Snorm, "eac-r11snorm"),
        (F::EacRg11Unorm, "eac-rg11unorm"), (F::EacRg11Snorm, "eac-rg11snorm"),
    ]
};

#[must_use]
pub fn texture_format_to_webgpu(format: TextureFormat) -> Option<&'static str> {
    if let TextureFormat::Astc { block, channel } = format {
        return astc_format_to_webgpu(block, channel);
    }
    TEXTURE_FORMAT_TABLE
        .iter()
        .find_map(|&(f, name)| (f == format).then_some(name))
}

const fn astc_format_to_webgpu(block: AstcBlock, channel: AstcChannel) -> Option<&'static str> {
    use AstcBlock as B;
    use AstcChannel as C;
    Some(match (block, channel) {
        (B::B4x4, C::Unorm) => "astc-4x4-unorm", (B::B4x4, C::UnormSrgb) => "astc-4x4-unorm-srgb",
        (B::B5x4, C::Unorm) => "astc-5x4-unorm", (B::B5x4, C::UnormSrgb) => "astc-5x4-unorm-srgb",
        (B::B5x5, C::Unorm) => "astc-5x5-unorm", (B::B5x5, C::UnormSrgb) => "astc-5x5-unorm-srgb",
        (B::B6x5, C::Unorm) => "astc-6x5-unorm", (B::B6x5, C::UnormSrgb) => "astc-6x5-unorm-srgb",
        (B::B6x6, C::Unorm) => "astc-6x6-unorm", (B::B6x6, C::UnormSrgb) => "astc-6x6-unorm-srgb",
        (B::B8x5, C::Unorm) => "astc-8x5-unorm", (B::B8x5, C::UnormSrgb) => "astc-8x5-unorm-srgb",
        (B::B8x6, C::Unorm) => "astc-8x6-unorm", (B::B8x6, C::UnormSrgb) => "astc-8x6-unorm-srgb",
        (B::B8x8, C::Unorm) => "astc-8x8-unorm", (B::B8x8, C::UnormSrgb) => "astc-8x8-unorm-srgb",
        (B::B10x5, C::Unorm) => "astc-10x5-unorm", (B::B10x5, C::UnormSrgb) => "astc-10x5-unorm-srgb",
        (B::B10x6, C::Unorm) => "astc-10x6-unorm", (B::B10x6, C::UnormSrgb) => "astc-10x6-unorm-srgb",
        (B::B10x8, C::Unorm) => "astc-10x8-unorm", (B::B10x8, C::UnormSrgb) => "astc-10x8-unorm-srgb",
        (B::B10x10, C::Unorm) => "astc-10x10-unorm", (B::B10x10, C::UnormSrgb) => "astc-10x10-unorm-srgb",
        (B::B12x10, C::Unorm) => "astc-12x10-unorm", (B::B12x10, C::UnormSrgb) => "astc-12x10-unorm-srgb",
        (B::B12x12, C::Unorm) => "astc-12x12-unorm", (B::B12x12, C::UnormSrgb) => "astc-12x12-unorm-srgb",
        (_, C::Hdr) => return None,
    })
}

#[must_use]
pub fn webgpu_to_texture_format(name: &str) -> Option<TextureFormat> {
    TEXTURE_FORMAT_TABLE
        .iter()
        .find_map(|&(f, idl)| (idl == name).then_some(f))
}

#[must_use]
pub const fn vertex_format_to_webgpu(fmt: VertexFormat) -> Option<&'static str> {
    use VertexFormat as V;
    Some(match fmt {
        V::Uint8 => "uint8", V::Uint8x2 => "uint8x2", V::Uint8x4 => "uint8x4",
        V::Sint8 => "sint8", V::Sint8x2 => "sint8x2", V::Sint8x4 => "sint8x4",
        V::Unorm8 => "unorm8", V::Unorm8x2 => "unorm8x2", V::Unorm8x4 => "unorm8x4",
        V::Snorm8 => "snorm8", V::Snorm8x2 => "snorm8x2", V::Snorm8x4 => "snorm8x4",
        V::Uint16 => "uint16", V::Uint16x2 => "uint16x2", V::Uint16x4 => "uint16x4",
        V::Sint16 => "sint16", V::Sint16x2 => "sint16x2", V::Sint16x4 => "sint16x4",
        V::Unorm16 => "unorm16", V::Unorm16x2 => "unorm16x2", V::Unorm16x4 => "unorm16x4",
        V::Snorm16 => "snorm16", V::Snorm16x2 => "snorm16x2", V::Snorm16x4 => "snorm16x4",
        V::Float16 => "float16", V::Float16x2 => "float16x2", V::Float16x4 => "float16x4",
        V::Float32 => "float32", V::Float32x2 => "float32x2", V::Float32x3 => "float32x3", V::Float32x4 => "float32x4",
        V::Uint32 => "uint32", V::Uint32x2 => "uint32x2", V::Uint32x3 => "uint32x3", V::Uint32x4 => "uint32x4",
        V::Sint32 => "sint32", V::Sint32x2 => "sint32x2", V::Sint32x3 => "sint32x3", V::Sint32x4 => "sint32x4",
        V::Unorm10_10_10_2 => "unorm10-10-10-2", V::Unorm8x4Bgra => "unorm8x4-bgra",
        V::Float64 | V::Float64x2 | V::Float64x3 | V::Float64x4 => return None,
    })
}

#[must_use]
pub const fn blend_factor_to_webgpu(factor: BlendFactor) -> &'static str {
    use BlendFactor as B;
    match factor {
        B::Zero => "zero", B::One => "one", B::Src => "src", B::OneMinusSrc => "one-minus-src",
        B::SrcAlpha => "src-alpha", B::OneMinusSrcAlpha => "one-minus-src-alpha",
        B::Dst => "dst", B::OneMinusDst => "one-minus-dst",
        B::DstAlpha => "dst-alpha", B::OneMinusDstAlpha => "one-minus-dst-alpha",
        B::SrcAlphaSaturated => "src-alpha-saturated",
        B::Constant => "constant", B::OneMinusConstant => "one-minus-constant",
        B::Src1 => "src1", B::OneMinusSrc1 => "one-minus-src1",
        B::Src1Alpha => "src1-alpha", B::OneMinusSrc1Alpha => "one-minus-src1-alpha",
    }
}

#[must_use]
pub const fn blend_operation_to_webgpu(op: BlendOperation) -> &'static str {
    match op {
        BlendOperation::Add => "add",
        BlendOperation::Subtract => "subtract",
        BlendOperation::ReverseSubtract => "reverse-subtract",
        BlendOperation::Min => "min",
        BlendOperation::Max => "max",
    }
}

#[must_use]
pub const fn compare_function_to_webgpu(cmp: CompareFunction) -> &'static str {
    use CompareFunction as C;
    match cmp {
        C::Never => "never", C::Less => "less", C::Equal => "equal", C::LessEqual => "less-equal",
        C::Greater => "greater", C::NotEqual => "not-equal", C::GreaterEqual => "greater-equal",
        C::Always => "always",
    }
}

#[must_use]
pub const fn stencil_operation_to_webgpu(op: StencilOperation) -> &'static str {
    use StencilOperation as S;
    match op {
        S::Keep => "keep", S::Zero => "zero", S::Replace => "replace", S::Invert => "invert",
        S::IncrementClamp => "increment-clamp", S::DecrementClamp => "decrement-clamp",
        S::IncrementWrap => "increment-wrap", S::DecrementWrap => "decrement-wrap",
    }
}

#[must_use]
pub const fn primitive_topology_to_webgpu(topo: PrimitiveTopology) -> &'static str {
    match topo {
        PrimitiveTopology::PointList => "point-list",
        PrimitiveTopology::LineList => "line-list",
        PrimitiveTopology::LineStrip => "line-strip",
        PrimitiveTopology::TriangleList => "triangle-list",
        PrimitiveTopology::TriangleStrip => "triangle-strip",
    }
}

#[must_use]
pub const fn index_format_to_webgpu(fmt: IndexFormat) -> &'static str {
    match fmt { IndexFormat::Uint16 => "uint16", IndexFormat::Uint32 => "uint32" }
}
#[must_use]
pub const fn front_face_to_webgpu(face: FrontFace) -> &'static str {
    match face { FrontFace::Ccw => "ccw", FrontFace::Cw => "cw" }
}
#[must_use]
pub const fn cull_mode_to_webgpu(cull: Option<Face>) -> &'static str {
    match cull { None => "none", Some(Face::Front) => "front", Some(Face::Back) => "back" }
}
#[must_use]
pub const fn address_mode_to_webgpu(mode: AddressMode) -> &'static str {
    match mode {
        AddressMode::ClampToEdge | AddressMode::ClampToBorder => "clamp-to-edge",
        AddressMode::Repeat => "repeat",
        AddressMode::MirrorRepeat => "mirror-repeat",
    }
}
#[must_use]
pub const fn filter_mode_to_webgpu(mode: FilterMode) -> &'static str {
    match mode { FilterMode::Nearest => "nearest", FilterMode::Linear => "linear" }
}
#[must_use]
pub const fn mipmap_filter_mode_to_webgpu(mode: MipmapFilterMode) -> &'static str {
    match mode { MipmapFilterMode::Nearest => "nearest", MipmapFilterMode::Linear => "linear" }
}
#[must_use]
pub const fn texture_dimension_to_webgpu(dim: TextureDimension) -> &'static str {
    match dim { TextureDimension::D1 => "1d", TextureDimension::D2 => "2d", TextureDimension::D3 => "3d" }
}
#[must_use]
pub const fn texture_view_dimension_to_webgpu(dim: TextureViewDimension) -> &'static str {
    match dim {
        TextureViewDimension::D1 => "1d", TextureViewDimension::D2 => "2d",
        TextureViewDimension::D2Array => "2d-array", TextureViewDimension::Cube => "cube",
        TextureViewDimension::CubeArray => "cube-array", TextureViewDimension::D3 => "3d",
    }
}
#[must_use]
pub const fn texture_aspect_to_webgpu(aspect: TextureAspect) -> &'static str {
    match aspect {
        TextureAspect::StencilOnly => "stencil-only",
        TextureAspect::DepthOnly => "depth-only",
        _ => "all",
    }
}
#[must_use]
pub const fn store_op_to_webgpu(op: StoreOp) -> &'static str {
    match op { StoreOp::Store => "store", StoreOp::Discard => "discard" }
}
#[must_use]
pub const fn vertex_step_mode_to_webgpu(mode: VertexStepMode) -> &'static str {
    match mode { VertexStepMode::Vertex => "vertex", VertexStepMode::Instance => "instance" }
}
#[must_use]
pub const fn buffer_binding_type_to_webgpu(ty: BufferBindingType) -> &'static str {
    match ty {
        BufferBindingType::Uniform => "uniform",
        BufferBindingType::Storage { read_only: true } => "read-only-storage",
        BufferBindingType::Storage { read_only: false } => "storage",
    }
}
#[must_use]
pub const fn sampler_binding_type_to_webgpu(ty: SamplerBindingType) -> &'static str {
    match ty {
        SamplerBindingType::Filtering => "filtering",
        SamplerBindingType::NonFiltering => "non-filtering",
        SamplerBindingType::Comparison => "comparison",
    }
}
#[must_use]
pub const fn texture_sample_type_to_webgpu(ty: TextureSampleType) -> &'static str {
    match ty {
        TextureSampleType::Float { filterable: true } => "float",
        TextureSampleType::Float { filterable: false } => "unfilterable-float",
        TextureSampleType::Depth => "depth",
        TextureSampleType::Sint => "sint",
        TextureSampleType::Uint => "uint",
    }
}
#[must_use]
pub const fn storage_texture_access_to_webgpu(access: StorageTextureAccess) -> &'static str {
    match access {
        StorageTextureAccess::WriteOnly => "write-only",
        StorageTextureAccess::ReadOnly => "read-only",
        StorageTextureAccess::ReadWrite | StorageTextureAccess::Atomic => "read-write",
    }
}
#[must_use]
pub const fn query_type_to_webgpu(ty: QueryType) -> Option<&'static str> {
    match ty {
        QueryType::Occlusion => Some("occlusion"),
        QueryType::Timestamp => Some("timestamp"),
    }
}

/// Concrete public API re-exports active when `cfg(direct_webgpu)` is selected.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub mod exports {
    pub use raw_window_handle as rwh;
    pub use web_sys;
    pub use super::WriteOnly;

    /// Single-lifetime `TextureDescriptor<'a>` alias matching `wgpu::TextureDescriptor<'a>`.
    pub type TextureDescriptor<'a> =
        crate::types::TextureDescriptor<crate::types::Label<'a>, &'a [crate::types::TextureFormat]>;

    /// Single-lifetime `ExternalTextureDescriptor<'a>` alias matching `wgpu::ExternalTextureDescriptor<'a>`.
    pub type ExternalTextureDescriptor<'a> =
        crate::types::ExternalTextureDescriptor<crate::types::Label<'a>>;

    /// Single-lifetime `CommandEncoderDescriptor<'a>` alias matching `wgpu::CommandEncoderDescriptor<'a>`.
    pub type CommandEncoderDescriptor<'a> =
        crate::types::CommandEncoderDescriptor<crate::types::Label<'a>>;

    pub use super::command::{
        ComputePassDescriptor, ComputePassTimestampWrites,
        RenderPassColorAttachment, RenderPassDepthStencilAttachment, RenderPassDescriptor,
        RenderPassTimestampWrites, WebGpuCommandBuffer as CommandBuffer,
        WebGpuCommandEncoder as CommandEncoder, WebGpuComputePass as ComputePass,
        WebGpuRenderPass as RenderPass,
    };
    pub use super::device::{
        ErrorScopeGuard, UncapturedErrorHandler, WebGpuAdapter as Adapter, WebGpuDevice as Device,
        WebGpuInstance as Instance, raw_js_device,
    };
    pub use super::pipeline::{
        BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindingResource,
        BufferBinding, ComputePipelineDescriptor, FragmentState, PipelineCache,
        PipelineLayoutDescriptor, RenderPipelineDescriptor, VertexState,
        WebGpuBindGroup as BindGroup, WebGpuBindGroupLayout as BindGroupLayout,
        WebGpuComputePipeline as ComputePipeline, WebGpuPipelineLayout as PipelineLayout,
        WebGpuRenderPipeline as RenderPipeline, WebGpuShaderModule as ShaderModule,
    };
    pub use super::resources::{
        CopyExternalImageSourceInfo, ExternalImageSource, QueueWriteBufferView,
        WebGpuBuffer as Buffer, WebGpuBufferSlice as BufferSlice, WebGpuBufferView as BufferView,
        WebGpuBufferViewMut as BufferViewMut, WebGpuExternalTexture as ExternalTexture,
        WebGpuQuerySet as QuerySet, WebGpuQueue as Queue, WebGpuSampler as Sampler,
        WebGpuTexture as Texture, WebGpuTextureView as TextureView,
    };
    pub use super::surface::{
        CurrentSurfaceTexture, WebGpuSurface as Surface, WebGpuSurfaceTexture as SurfaceTexture,
    };

    /// Minimal utility compatibility helpers matching `wgpu::util`.
    pub mod util {
        use crate::types::{BufferDescriptor, BufferUsages, Label};

        use super::super::padded_buffer_init_size;
        use super::{Buffer, Device};

        #[derive(Clone, Debug)]
        pub struct BufferInitDescriptor<'a> {
            pub label: Label<'a>,
            pub contents: &'a [u8],
            pub usage: BufferUsages,
        }

        pub trait DeviceExt {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
        }

        impl DeviceExt for Device {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
                let padded = padded_buffer_init_size(descriptor.contents.len() as u64);
                let buffer = self.create_buffer(&BufferDescriptor {
                    label: descriptor.label,
                    size: padded,
                    usage: descriptor.usage,
                    mapped_at_creation: true,
                });
                if !descriptor.contents.is_empty() {
                    buffer
                        .write_mapped_at_creation(descriptor.contents)
                        .expect("mapped_at_creation buffer range must be mappable");
                }
                buffer.unmap();
                buffer
            }
        }
    }
}