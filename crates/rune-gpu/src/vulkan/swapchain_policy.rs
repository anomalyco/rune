//! Pure Vulkan swapchain policy helpers: extent validation/clamping, incremental-present rectangle
//! clamping and state machine, mutable alias view-format resolution, and surface mode selectors.

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use super::super::device::VulkanDeviceShared;
use super::super::vk_ffi as vk;
use super::super::{VulkanError, texture_format_to_vk, texture_usage_to_vk};
use super::{AcquireOutcome, VulkanSwapchain};
use crate::types::{
    CompositeAlphaMode, DeviceKey, PresentMode, SurfaceColorSpace, SurfaceColorSpaces,
    SurfaceConfiguration, SurfaceStatus, TextureFormat, TextureUsages,
};

/// Clamps a `[left, top, right, bottom]` pixel rectangle to `extent`, returning `None` if empty.
#[must_use]
pub fn clamp_present_rect(rect: [i32; 4], extent: vk::Extent2D) -> Option<vk::RectLayerKHR> {
    let max_w = i32::try_from(extent.width).unwrap_or(i32::MAX);
    let max_h = i32::try_from(extent.height).unwrap_or(i32::MAX);
    let x0 = rect[0].clamp(0, max_w);
    let y0 = rect[1].clamp(0, max_h);
    let x1 = rect[2].clamp(0, max_w);
    let y1 = rect[3].clamp(0, max_h);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some(vk::RectLayerKHR {
        offset: vk::Offset2D { x: x0, y: y0 },
        extent: vk::Extent2D { width: (x1 - x0) as u32, height: (y1 - y0) as u32 },
        layer: 0,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentRectsMode {
    Unsupported,
    AwaitingWholePresent,
    Ready,
}

#[derive(Clone, Debug)]
pub struct PresentRects {
    mode: PresentRectsMode,
    extent: vk::Extent2D,
    rects: Vec<vk::RectLayerKHR>,
}

impl PresentRects {
    #[must_use]
    pub fn new(supported: bool, extent: vk::Extent2D) -> Self {
        Self {
            mode: if supported { PresentRectsMode::AwaitingWholePresent } else { PresentRectsMode::Unsupported },
            extent,
            rects: Vec::new(),
        }
    }

    #[must_use] pub const fn mode(&self) -> PresentRectsMode { self.mode }
    #[must_use] pub const fn supported(&self) -> bool { !matches!(self.mode, PresentRectsMode::Unsupported) }

    pub fn set(&mut self, rects: &[[i32; 4]]) {
        self.rects.clear();
        if !self.supported() {
            return;
        }
        for &rect in rects {
            if let Some(clamped) = clamp_present_rect(rect, self.extent) {
                self.rects.push(clamped);
            }
        }
    }

    pub fn on_acquire(&mut self) { self.rects.clear(); }
    pub fn on_discard(&mut self) { self.rects.clear(); }

    pub fn take_for_present(&mut self) -> Vec<vk::RectLayerKHR> {
        let rects = core::mem::take(&mut self.rects);
        match self.mode {
            PresentRectsMode::Ready => rects,
            PresentRectsMode::Unsupported | PresentRectsMode::AwaitingWholePresent => Vec::new(),
        }
    }

    pub fn on_present_result(&mut self, ok: bool) {
        if self.mode == PresentRectsMode::Unsupported {
            return;
        }
        self.mode = if ok { PresentRectsMode::Ready } else { PresentRectsMode::AwaitingWholePresent };
    }
}

/// Computes a valid non-zero swapchain extent from requested dimensions and surface capabilities
/// (`VUID-VkSwapchainCreateInfoKHR-imageExtent-01274`).
///
/// Rejects zero requested dimensions with [`VulkanError::InvalidArgument`], returns `Ok(None)`
/// while the surface is minimized or occluded (zero reported `max_image_extent` or
/// `current_extent`), honors a fixed `current_extent` when `honor_requested_extent` is `false`,
/// and otherwise clamps into `[min_image_extent.clamp(1, max), max]`.
///
/// Android sets `honor_requested_extent` to `true` because drivers can keep reporting the
/// pre-rotation `current_extent` (for example `1200x2670` after rotating to `2670x1200`) during
/// in-place configuration changes while `min_image_extent..=max_image_extent` permits the new
/// dimensions.
pub fn compute_swapchain_extent_for(
    config_width: u32,
    config_height: u32,
    caps: &vk::SurfaceCapabilitiesKHR,
    honor_requested_extent: bool,
) -> Result<Option<vk::Extent2D>, VulkanError> {
    if config_width == 0 || config_height == 0 {
        return Err(VulkanError::InvalidArgument("swapchain extent must be non-zero"));
    }
    if caps.max_image_extent.width == 0
        || caps.max_image_extent.height == 0
        || caps.current_extent.width == 0
        || caps.current_extent.height == 0
    {
        return Ok(None);
    }
    if !honor_requested_extent
        && caps.current_extent.width != u32::MAX
        && caps.current_extent.height != u32::MAX
    {
        return Ok(Some(caps.current_extent));
    }
    let lo_w = caps.min_image_extent.width.clamp(1, caps.max_image_extent.width);
    let lo_h = caps.min_image_extent.height.clamp(1, caps.max_image_extent.height);
    Ok(Some(vk::Extent2D {
        width: config_width.clamp(lo_w, caps.max_image_extent.width),
        height: config_height.clamp(lo_h, caps.max_image_extent.height),
    }))
}

/// Computes a valid non-zero swapchain extent for the active target platform, honoring requested
/// dimensions on Android (clamped to reported bounds) and a fixed `current_extent` elsewhere.
pub(crate) fn compute_swapchain_extent(
    config_width: u32,
    config_height: u32,
    caps: &vk::SurfaceCapabilitiesKHR,
) -> Result<Option<vk::Extent2D>, VulkanError> {
    compute_swapchain_extent_for(config_width, config_height, caps, cfg!(target_os = "android"))
}

/// Validates swapchain `view_formats` and returns the deduplicated Vulkan format list (starting
/// with `format`) when a distinct alias view format is requested.
pub(crate) fn resolve_swapchain_view_formats(
    format: TextureFormat,
    view_formats: &[TextureFormat],
    supports_mutable: bool,
) -> Result<Option<Vec<vk::Format>>, VulkanError> {
    let mut vk_formats = Vec::new();
    for &vf in view_formats {
        if vf.remove_srgb_suffix() != format.remove_srgb_suffix() {
            return Err(VulkanError::InvalidArgument("surface view_format is incompatible with surface format"));
        }
        if vf == format {
            continue;
        }
        if vk_formats.is_empty() {
            if !supports_mutable {
                return Err(VulkanError::Unsupported("surface view_formats require VK_KHR_swapchain_mutable_format"));
            }
            vk_formats.push(texture_format_to_vk(format));
        }
        let vkf = texture_format_to_vk(vf);
        if !vk_formats.contains(&vkf) {
            vk_formats.push(vkf);
        }
    }
    Ok((!vk_formats.is_empty()).then_some(vk_formats))
}

#[inline]
pub(super) const fn normalize_suboptimal(raw_suboptimal: bool) -> bool {
    #[cfg(target_os = "android")]
    {
        let _ = raw_suboptimal;
        false
    }
    #[cfg(not(target_os = "android"))]
    {
        raw_suboptimal
    }
}

#[must_use]
pub fn select_present_mode(requested: PresentMode, supported: &[vk::PresentModeKHR]) -> vk::PresentModeKHR {
    let has = |m: vk::PresentModeKHR| supported.contains(&m);
    match requested {
        PresentMode::Immediate if has(vk::PresentModeKHR::IMMEDIATE) => vk::PresentModeKHR::IMMEDIATE,
        PresentMode::Mailbox if has(vk::PresentModeKHR::MAILBOX) => vk::PresentModeKHR::MAILBOX,
        PresentMode::FifoRelaxed if has(vk::PresentModeKHR::FIFO_RELAXED) => vk::PresentModeKHR::FIFO_RELAXED,
        PresentMode::AutoNoVsync => {
            if has(vk::PresentModeKHR::IMMEDIATE) { vk::PresentModeKHR::IMMEDIATE }
            else if has(vk::PresentModeKHR::MAILBOX) { vk::PresentModeKHR::MAILBOX }
            else { vk::PresentModeKHR::FIFO }
        }
        _ => vk::PresentModeKHR::FIFO,
    }
}

/// Selects a single-bit swapchain `preTransform` (`VUID-VkSwapchainCreateInfoKHR-preTransform-01279`).
///
/// Prefers `IDENTITY` whenever `supported` includes it because Rune does not pre-rotate rendered
/// frames, letting the compositor (such as Android SurfaceFlinger after rotation) rotate on
/// present. Otherwise keeps `current` if it is a single supported bit, or falls back to the lowest
/// set bit of `supported` (or `IDENTITY` if `supported` is empty).
#[must_use]
pub fn select_pre_transform(
    supported: vk::SurfaceTransformFlagsKHR,
    current: vk::SurfaceTransformFlagsKHR,
) -> vk::SurfaceTransformFlagsKHR {
    if supported.contains(vk::SurfaceTransformFlagsKHR::IDENTITY) {
        vk::SurfaceTransformFlagsKHR::IDENTITY
    } else if current.as_raw().count_ones() == 1 && supported.contains(current) {
        current
    } else {
        let raw = supported.as_raw();
        if raw == 0 {
            vk::SurfaceTransformFlagsKHR::IDENTITY
        } else {
            vk::SurfaceTransformFlagsKHR::from_raw(raw & raw.wrapping_neg())
        }
    }
}

/// Selects a single-bit swapchain `compositeAlpha` (`VUID-VkSwapchainCreateInfoKHR-compositeAlpha-01280`).
pub(super) fn select_composite_alpha(
    requested: CompositeAlphaMode,
    supported: vk::CompositeAlphaFlagsKHR,
) -> vk::CompositeAlphaFlagsKHR {
    let pref = match requested {
        CompositeAlphaMode::Opaque => Some(vk::CompositeAlphaFlagsKHR::OPAQUE),
        CompositeAlphaMode::PreMultiplied => Some(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED),
        CompositeAlphaMode::PostMultiplied => Some(vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED),
        CompositeAlphaMode::Inherit => Some(vk::CompositeAlphaFlagsKHR::INHERIT),
        CompositeAlphaMode::Auto => None,
    };
    if let Some(flag) = pref {
        if supported.contains(flag) {
            return flag;
        }
    }
    for candidate in [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::INHERIT,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
    ] {
        if supported.contains(candidate) {
            return candidate;
        }
    }
    let raw = supported.as_raw();
    if raw == 0 {
        vk::CompositeAlphaFlagsKHR::OPAQUE
    } else {
        vk::CompositeAlphaFlagsKHR::from_raw(raw & raw.wrapping_neg())
    }
}

pub(super) const fn surface_color_space_to_vk(cs: SurfaceColorSpace) -> vk::ColorSpaceKHR {
    match cs {
        SurfaceColorSpace::Auto | SurfaceColorSpace::Srgb => vk::ColorSpaceKHR::SRGB_NONLINEAR,
        SurfaceColorSpace::ExtendedSrgbLinear => vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
        SurfaceColorSpace::ExtendedSrgb => vk::ColorSpaceKHR::EXTENDED_SRGB_NONLINEAR_EXT,
        SurfaceColorSpace::DisplayP3 | SurfaceColorSpace::ExtendedDisplayP3 => vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT,
        SurfaceColorSpace::Bt2100Pq => vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        SurfaceColorSpace::Bt2100Hlg => vk::ColorSpaceKHR::HDR10_HLG_EXT,
    }
}

/// Maps a Vulkan `VkColorSpaceKHR` to the corresponding [`SurfaceColorSpaces`] capability bit.
pub(crate) const fn vk_color_space_to_flags(cs: vk::ColorSpaceKHR) -> SurfaceColorSpaces {
    match cs {
        vk::ColorSpaceKHR::SRGB_NONLINEAR => SurfaceColorSpaces::SRGB,
        vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT => SurfaceColorSpaces::EXTENDED_SRGB_LINEAR,
        vk::ColorSpaceKHR::EXTENDED_SRGB_NONLINEAR_EXT => SurfaceColorSpaces::EXTENDED_SRGB,
        vk::ColorSpaceKHR::DISPLAY_P3_NONLINEAR_EXT => SurfaceColorSpaces::DISPLAY_P3,
        vk::ColorSpaceKHR::HDR10_ST2084_EXT => SurfaceColorSpaces::BT2100_PQ,
        vk::ColorSpaceKHR::HDR10_HLG_EXT => SurfaceColorSpaces::BT2100_HLG,
        vk::ColorSpaceKHR::PASS_THROUGH_EXT => SurfaceColorSpaces::PASS_THROUGH,
        _ => SurfaceColorSpaces::empty(),
    }
}

/// Whether `color_space` should be lowered to `VK_COLOR_SPACE_PASS_THROUGH_EXT` when the host
/// opted into direct surface color tagging.
#[inline]
pub(crate) const fn uses_pass_through_color_space(
    color_space: SurfaceColorSpace,
    pass_through: bool,
) -> bool {
    pass_through
        && matches!(
            color_space,
            SurfaceColorSpace::ExtendedSrgbLinear | SurfaceColorSpace::ExtendedSrgb
        )
}

/// Whether switching from `(prev_color_space, prev_pass_through)` to `next_pass_through` on
/// Wayland must synchronously destroy the retired swapchain so the Vulkan WSI driver releases its
/// `wp_color_management_surface_v1` before the host creates one.
#[inline]
pub(crate) const fn needs_wayland_color_handoff(
    prev_color_space: SurfaceColorSpace,
    prev_pass_through: bool,
    next_pass_through: bool,
) -> bool {
    !prev_pass_through && next_pass_through && prev_color_space.is_hdr()
}

/// Validates `(format, color_space)` against the surface's reported `VkSurfaceFormatKHR` list
/// (`VUID-VkSwapchainCreateInfoKHR-imageFormat-01273`).
#[cfg(test)]
pub(super) fn resolve_swapchain_surface_format(
    format: TextureFormat,
    color_space: SurfaceColorSpace,
    supported: &[vk::SurfaceFormatKHR],
) -> Result<vk::SurfaceFormatKHR, VulkanError> {
    resolve_swapchain_surface_format_with_pass_through(format, color_space, false, supported)
}

/// Validates `(format, color_space)` against `supported`, lowering extended-range sRGB to
/// `VK_COLOR_SPACE_PASS_THROUGH_EXT` when `pass_through` is `true`.
pub(super) fn resolve_swapchain_surface_format_with_pass_through(
    format: TextureFormat,
    color_space: SurfaceColorSpace,
    pass_through: bool,
    supported: &[vk::SurfaceFormatKHR],
) -> Result<vk::SurfaceFormatKHR, VulkanError> {
    let vk_format = texture_format_to_vk(format);
    if vk_format == vk::Format::UNDEFINED {
        return Err(VulkanError::Unsupported("surface format is not supported on Vulkan"));
    }
    let requested_cs = if uses_pass_through_color_space(color_space, pass_through) {
        vk::ColorSpaceKHR::PASS_THROUGH_EXT
    } else {
        surface_color_space_to_vk(color_space)
    };
    if let [only] = supported {
        if only.format == vk::Format::UNDEFINED {
            if color_space != SurfaceColorSpace::Auto && requested_cs != only.color_space {
                return Err(VulkanError::Unsupported("surface does not support requested color space"));
            }
            return Ok(vk::SurfaceFormatKHR { format: vk_format, color_space: only.color_space });
        }
    }
    if color_space == SurfaceColorSpace::Auto {
        return supported
            .iter()
            .copied()
            .find(|sf| sf.format == vk_format && sf.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
            .or_else(|| supported.iter().copied().find(|sf| sf.format == vk_format))
            .ok_or(VulkanError::Unsupported("surface does not support requested format"));
    }
    supported
        .iter()
        .copied()
        .find(|sf| sf.format == vk_format && sf.color_space == requested_cs)
        .ok_or(VulkanError::Unsupported("surface does not support requested format and color space"))
}

/// Validates that `usage` is non-empty, contains only supported surface flags, maps strictly
/// within `supported` (`VUID-VkSwapchainCreateInfoKHR-imageUsage-01275`), and includes at least
/// one view-compatible bit for swapchain `VkImageView` creation
/// (`VUID-VkImageViewCreateInfo-image-04441`).
pub(super) fn resolve_swapchain_image_usage(
    usage: TextureUsages,
    format: TextureFormat,
    supported: vk::ImageUsageFlags,
) -> Result<vk::ImageUsageFlags, VulkanError> {
    if usage.is_empty() {
        return Err(VulkanError::InvalidArgument("surface usage must not be empty"));
    }
    if !TextureUsages::all().contains(usage) {
        return Err(VulkanError::InvalidArgument("surface usage contains unknown bits"));
    }
    let allowed = TextureUsages::COPY_SRC
        | TextureUsages::COPY_DST
        | TextureUsages::TEXTURE_BINDING
        | TextureUsages::STORAGE_BINDING
        | TextureUsages::RENDER_ATTACHMENT;
    if !allowed.contains(usage) {
        return Err(VulkanError::Unsupported("surface usage contains unsupported flags"));
    }
    let vk_usage = texture_usage_to_vk(usage, format);
    if vk_usage.is_empty() || !supported.contains(vk_usage) {
        return Err(VulkanError::Unsupported("surface does not support requested texture usage"));
    }
    // `VulkanSwapchain::create` unconditionally builds `VkImageView`s; `vk_ffi::ImageUsageFlags`
    // omits `INPUT_ATTACHMENT`, which `texture_usage_to_vk` never emits.
    let view_compatible = vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::STORAGE
        | vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
    if !vk_usage.intersects(view_compatible) {
        return Err(VulkanError::Unsupported("surface usage must include a view-compatible usage"));
    }
    Ok(vk_usage)
}

#[derive(Clone, Debug)]
pub(super) struct SwapchainCreatePlan {
    pub(super) create_info: vk::SwapchainCreateInfoKHR,
    pub(super) view_formats: Option<Vec<vk::Format>>,
    pub(super) allows_preserving: bool,
}

/// Validates and assembles `VkSwapchainCreateInfoKHR` (plus optional alias format list).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_swapchain_create(
    surface: vk::SurfaceKHR,
    config: &SurfaceConfiguration,
    caps: &vk::SurfaceCapabilitiesKHR,
    formats: &[vk::SurfaceFormatKHR],
    modes: &[vk::PresentModeKHR],
    supports_mutable: bool,
    allow_preserving: bool,
    old_swapchain: vk::SwapchainKHR,
) -> Result<Option<SwapchainCreatePlan>, VulkanError> {
    plan_swapchain_create_with_pass_through(
        surface, config, caps, formats, modes, supports_mutable, allow_preserving, false,
        old_swapchain,
    )
}

/// Validates and assembles `VkSwapchainCreateInfoKHR`, optionally lowering extended-range sRGB to
/// `VK_COLOR_SPACE_PASS_THROUGH_EXT` when `pass_through` is `true`.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_swapchain_create_with_pass_through(
    surface: vk::SurfaceKHR,
    config: &SurfaceConfiguration,
    caps: &vk::SurfaceCapabilitiesKHR,
    formats: &[vk::SurfaceFormatKHR],
    modes: &[vk::PresentModeKHR],
    supports_mutable: bool,
    allow_preserving: bool,
    pass_through: bool,
    old_swapchain: vk::SwapchainKHR,
) -> Result<Option<SwapchainCreatePlan>, VulkanError> {
    let view_formats =
        resolve_swapchain_view_formats(config.format, &config.view_formats, supports_mutable)?;
    let surface_format = resolve_swapchain_surface_format_with_pass_through(
        config.format,
        config.color_space,
        pass_through,
        formats,
    )?;
    let image_usage =
        resolve_swapchain_image_usage(config.usage, config.format, caps.supported_usage_flags)?;
    let Some(image_extent) = compute_swapchain_extent(config.width, config.height, caps)? else {
        return Ok(None);
    };
    let desired = config.desired_maximum_frame_latency.saturating_add(1).max(caps.min_image_count);
    let min_image_count =
        if caps.max_image_count > 0 { desired.min(caps.max_image_count) } else { desired };
    let flags = if view_formats.is_some() {
        vk::SwapchainCreateFlagsKHR::MUTABLE_FORMAT
    } else {
        vk::SwapchainCreateFlagsKHR::empty()
    };
    let present_mode = select_present_mode(config.present_mode, modes);
    // `clipped = VK_TRUE` lets drivers discard obscured swapchain pixels, which would corrupt
    // preserving sub-rect copies when those regions are later uncovered. `MAILBOX` is safe here
    // alongside `FIFO` because Wayland paces commits via `wl_surface.frame`, `clipped = VK_FALSE`
    // retains replaced images' `PRESENT_SRC_KHR` texels, and indexed `CopyRing` replays per-image
    // `image_seq` history rather than assuming sequential FIFO order.
    let allows_preserving = allow_preserving
        && matches!(present_mode, vk::PresentModeKHR::FIFO | vk::PresentModeKHR::MAILBOX);
    let create_info = vk::SwapchainCreateInfoKHR {
        flags,
        surface,
        min_image_count,
        image_format: surface_format.format,
        image_color_space: surface_format.color_space,
        image_extent,
        image_array_layers: 1,
        image_usage,
        image_sharing_mode: vk::SharingMode::EXCLUSIVE,
        pre_transform: select_pre_transform(caps.supported_transforms, caps.current_transform),
        composite_alpha: select_composite_alpha(config.alpha_mode, caps.supported_composite_alpha),
        present_mode,
        clipped: if allows_preserving { vk::FALSE } else { vk::TRUE },
        old_swapchain,
        ..Default::default()
    };
    Ok(Some(SwapchainCreatePlan { create_info, view_formats, allows_preserving }))
}

/// Returns the bit for swapchain image `index` in a `u32` presented-image mask, or `None` for
/// indices `>= 32` (which fail closed to unpreserved).
#[inline]
#[must_use]
pub(super) const fn presented_image_bit(index: u32) -> Option<u32> {
    if index < 32 { Some(1u32 << index) } else { None }
}

/// Atomically reads and clears the presented bit for swapchain image `index` on acquire.
///
/// Clearing on acquire guarantees an image dropped, discarded, or invalidated before
/// `vkQueuePresentKHR` succeeds is never assumed to remain in `PRESENT_SRC_KHR` later. Returns
/// `false` whenever `allows_preserving` is `false` (for example `clipped = VK_TRUE` swapchains).
#[inline]
#[must_use]
pub(super) fn take_presented_image(mask: &AtomicU32, index: u32, allows_preserving: bool) -> bool {
    let Some(bit) = presented_image_bit(index) else {
        return false;
    };
    let was_presented = (mask.fetch_and(!bit, Ordering::AcqRel) & bit) != 0;
    allows_preserving && was_presented
}

/// Records that swapchain image `index` completed `vkQueuePresentKHR` (`Ok(_)`) on a preserving
/// swapchain without a failed rendering submission so a later acquire may preserve
/// `PRESENT_SRC_KHR`. Indices `>= 32` and `preserve == false` are ignored.
#[inline]
pub(super) fn mark_presented_image(mask: &AtomicU32, index: u32, preserve: bool) {
    if !preserve {
        return;
    }
    if let Some(bit) = presented_image_bit(index) {
        mask.fetch_or(bit, Ordering::Release);
    }
}

/// Returns `PRESENT_SRC_KHR` when `image_preserved` is `true`, or `UNDEFINED` otherwise.
#[inline]
#[must_use]
pub(super) const fn acquired_image_layout(image_preserved: bool) -> vk::ImageLayout {
    if image_preserved { vk::ImageLayout::PRESENT_SRC_KHR } else { vk::ImageLayout::UNDEFINED }
}

/// Cached device and configuration of a live [`VulkanSwapchain`] for skipping exact unchanged
/// `VulkanSurface::configure` calls.
pub(crate) struct ActiveSwapchainConfig {
    device: DeviceKey,
    config: SurfaceConfiguration,
    pass_through: bool,
    /// Latched when `acquire` or `present` reports `Suboptimal`, `Outdated`, `Lost`, or an error
    /// so a recovery `configure` with the same configuration always recreates the swapchain
    /// without forcing `acquire` to turn `Suboptimal` into `Outdated`.
    dirty: AtomicBool,
}

impl ActiveSwapchainConfig {
    #[inline]
    pub(crate) fn new(device: DeviceKey, config: SurfaceConfiguration, pass_through: bool) -> Self {
        let pass_through = uses_pass_through_color_space(config.color_space, pass_through);
        Self { device, config, pass_through, dirty: AtomicBool::new(false) }
    }

    #[inline]
    pub(crate) const fn needs_wayland_color_handoff(&self, next_pass_through: bool) -> bool {
        needs_wayland_color_handoff(self.config.color_space, self.pass_through, next_pass_through)
    }

    #[inline]
    pub(crate) fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    #[inline]
    pub(crate) fn can_reuse(
        &self,
        swapchain: &VulkanSwapchain,
        device: &Arc<VulkanDeviceShared>,
        config: &SurfaceConfiguration,
        pass_through: bool,
    ) -> bool {
        config.width > 0
            && config.height > 0
            && !device.is_lost()
            && !device.error_hub.is_destroyed_or_lost()
            && !swapchain.retired.load(Ordering::Acquire)
            && !swapchain.generation.needs_recreate.load(Ordering::Acquire)
            && !self.dirty.load(Ordering::Acquire)
            && swapchain.generation.extent.width == config.width
            && swapchain.generation.extent.height == config.height
            && Arc::ptr_eq(&swapchain.generation.device, device)
            && self.device == device.key
            && self.pass_through == uses_pass_through_color_space(config.color_space, pass_through)
            && self.config == *config
    }
}

/// Returns `true` when an `acquire` outcome requires a subsequent `configure` with the same
/// configuration to recreate the swapchain rather than short-circuiting.
#[inline]
pub(crate) fn acquire_requires_recreate(result: &Result<AcquireOutcome, VulkanError>) -> bool {
    match result {
        Ok(AcquireOutcome::Acquired(tex)) => tex.is_suboptimal(),
        Ok(AcquireOutcome::Status(SurfaceStatus::Outdated | SurfaceStatus::Lost)) | Err(_) => true,
        Ok(AcquireOutcome::Status(_)) => false,
    }
}

/// Returns `true` when a `present` outcome requires a subsequent `configure` with the same
/// configuration to recreate the swapchain rather than short-circuiting.
#[inline]
pub(crate) fn present_requires_recreate(result: &Result<SurfaceStatus, VulkanError>) -> bool {
    !matches!(
        result,
        Ok(SurfaceStatus::Good | SurfaceStatus::Timeout | SurfaceStatus::Occluded)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presented_image_mask_transitions_and_bounds() {
        let mask = AtomicU32::new(0);

        // First acquire before any present is unpreserved (`UNDEFINED`).
        assert!(!take_presented_image(&mask, 0, true));
        assert_eq!(acquired_image_layout(false), vk::ImageLayout::UNDEFINED);

        // `preserve == false` (clipped swapchain or rejected submit) leaves the bit clear.
        mark_presented_image(&mask, 0, false);
        assert!(!take_presented_image(&mask, 0, true));
        assert_eq!(mask.load(Ordering::Acquire), 0);

        // Successful present sets only that image's bit; siblings stay unpreserved.
        mark_presented_image(&mask, 1, true);
        assert!(!take_presented_image(&mask, 0, true));
        assert!(!take_presented_image(&mask, 2, true));
        assert!(take_presented_image(&mask, 1, true));
        assert_eq!(acquired_image_layout(true), vk::ImageLayout::PRESENT_SRC_KHR);

        // Second acquire without an intervening present (e.g. drop/discard) fails closed.
        assert!(!take_presented_image(&mask, 1, true));
        assert_eq!(mask.load(Ordering::Acquire), 0);

        // `allows_preserving == false` fails closed and still clears any stale bit.
        mark_presented_image(&mask, 2, true);
        assert!(!take_presented_image(&mask, 2, false));
        assert_eq!(mask.load(Ordering::Acquire), 0);

        // Independent slots and upper bound index 31 round-trip cleanly.
        mark_presented_image(&mask, 0, true);
        mark_presented_image(&mask, 7, true);
        mark_presented_image(&mask, 31, true);
        assert!(take_presented_image(&mask, 7, true));
        assert!(!take_presented_image(&mask, 7, true));
        assert!(take_presented_image(&mask, 31, true));
        assert!(take_presented_image(&mask, 0, true));
        assert_eq!(mask.load(Ordering::Acquire), 0);

        // Indices `>= 32` never shift-overflow, never mutate the mask, and fail closed.
        for oob in [32u32, 33, 64, u32::MAX] {
            assert_eq!(presented_image_bit(oob), None);
            mark_presented_image(&mask, oob, true);
            assert!(!take_presented_image(&mask, oob, true));
        }
        assert_eq!(mask.load(Ordering::Acquire), 0);
    }

    #[test]
    fn plan_swapchain_create_sets_clipped_false_only_for_preserving_fifo_and_mailbox() {
        let caps = vk::SurfaceCapabilitiesKHR {
            min_image_count: 2,
            max_image_count: 8,
            current_extent: vk::Extent2D { width: 800, height: 600 },
            min_image_extent: vk::Extent2D { width: 1, height: 1 },
            max_image_extent: vk::Extent2D { width: 4096, height: 4096 },
            supported_transforms: vk::SurfaceTransformFlagsKHR::IDENTITY,
            current_transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
            supported_composite_alpha: vk::CompositeAlphaFlagsKHR::OPAQUE,
            supported_usage_flags: vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_DST,
            ..Default::default()
        };
        let formats = [vk::SurfaceFormatKHR {
            format: texture_format_to_vk(TextureFormat::Bgra8UnormSrgb),
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        }];
        let all_modes = [
            vk::PresentModeKHR::FIFO,
            vk::PresentModeKHR::MAILBOX,
            vk::PresentModeKHR::IMMEDIATE,
            vk::PresentModeKHR::FIFO_RELAXED,
        ];
        let cfg_for = |present_mode| SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST,
            format: TextureFormat::Bgra8UnormSrgb,
            color_space: SurfaceColorSpace::Auto,
            width: 800,
            height: 600,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
        };

        for mode in [PresentMode::Fifo, PresentMode::Mailbox] {
            let non_pres = plan_swapchain_create(
                vk::SurfaceKHR::from_raw(0x88), &cfg_for(mode), &caps, &formats, &all_modes,
                false, false, vk::SwapchainKHR::null(),
            ).unwrap().expect("plan");
            assert!(!non_pres.allows_preserving && non_pres.create_info.clipped == vk::TRUE);
        }

        for mode in [PresentMode::Fifo, PresentMode::AutoVsync, PresentMode::Mailbox] {
            let plan = plan_swapchain_create(
                vk::SurfaceKHR::from_raw(0x88), &cfg_for(mode), &caps, &formats, &all_modes,
                false, true, vk::SwapchainKHR::null(),
            ).unwrap().expect("plan");
            assert!(plan.allows_preserving && plan.create_info.clipped == vk::FALSE);
        }

        for mode in [PresentMode::Immediate, PresentMode::FifoRelaxed, PresentMode::AutoNoVsync] {
            let plan = plan_swapchain_create(
                vk::SurfaceKHR::from_raw(0x88), &cfg_for(mode), &caps, &formats, &all_modes,
                false, true, vk::SwapchainKHR::null(),
            ).unwrap().expect("plan");
            assert!(!plan.allows_preserving && plan.create_info.clipped == vk::TRUE);
        }
    }

    #[test]
    fn pass_through_color_space_lowers_only_extended_srgb() {
        assert_eq!(
            vk_color_space_to_flags(vk::ColorSpaceKHR::PASS_THROUGH_EXT),
            SurfaceColorSpaces::PASS_THROUGH
        );
        let sf = |format, color_space| vk::SurfaceFormatKHR { format, color_space };
        let supported = [
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT),
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::EXTENDED_SRGB_NONLINEAR_EXT),
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::PASS_THROUGH_EXT),
            sf(vk::Format::A2B10G10R10_UNORM_PACK32, vk::ColorSpaceKHR::HDR10_ST2084_EXT),
            sf(vk::Format::B8G8R8A8_SRGB, vk::ColorSpaceKHR::SRGB_NONLINEAR),
        ];
        assert_eq!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Rgba16Float, SurfaceColorSpace::ExtendedSrgbLinear, true, &supported
            ).unwrap(),
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::PASS_THROUGH_EXT)
        );
        assert_eq!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Rgba16Float, SurfaceColorSpace::ExtendedSrgb, true, &supported
            ).unwrap(),
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::PASS_THROUGH_EXT)
        );
        assert_eq!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Rgba16Float, SurfaceColorSpace::ExtendedSrgbLinear, false, &supported
            ).unwrap(),
            sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT)
        );
        assert_eq!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Rgb10a2Unorm, SurfaceColorSpace::Bt2100Pq, true, &supported
            ).unwrap(),
            sf(vk::Format::A2B10G10R10_UNORM_PACK32, vk::ColorSpaceKHR::HDR10_ST2084_EXT)
        );
        assert_eq!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Bgra8UnormSrgb, SurfaceColorSpace::Srgb, true, &supported
            ).unwrap(),
            sf(vk::Format::B8G8R8A8_SRGB, vk::ColorSpaceKHR::SRGB_NONLINEAR)
        );
        let no_pt = [sf(vk::Format::R16G16B16A16_SFLOAT, vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT)];
        assert!(matches!(
            resolve_swapchain_surface_format_with_pass_through(
                TextureFormat::Rgba16Float, SurfaceColorSpace::ExtendedSrgbLinear, true, &no_pt
            ),
            Err(VulkanError::Unsupported(_))
        ));
        assert!(needs_wayland_color_handoff(SurfaceColorSpace::ExtendedSrgbLinear, false, true));
        assert!(needs_wayland_color_handoff(SurfaceColorSpace::ExtendedSrgb, false, true));
        assert!(!needs_wayland_color_handoff(SurfaceColorSpace::ExtendedSrgbLinear, true, true));
        assert!(!needs_wayland_color_handoff(SurfaceColorSpace::ExtendedSrgbLinear, true, false));
        assert!(!needs_wayland_color_handoff(SurfaceColorSpace::Srgb, false, true));
        assert!(!needs_wayland_color_handoff(SurfaceColorSpace::Auto, false, true));
    }
}
