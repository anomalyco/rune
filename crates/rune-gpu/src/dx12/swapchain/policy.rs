//! Pure DX12 swapchain policy helpers: waitable-object flags, in-place resize eligibility,
//! bounded frame-latency semaphore waits, color-space/alpha mapping, and dirty-rect clamping.

#![allow(unsafe_code)]

use rune_alloc::SmallVec;
use rune_win32::Win32::Foundation::{CloseHandle, HANDLE, LUID, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use rune_win32::Win32::System::Threading::WaitForSingleObject;

use crate::types;
use crate::win_com::dxgi::*;
use crate::win_com::{hr_message, is_invalid_handle};

use super::SurfaceError;

#[inline]
pub(crate) const fn mode_uses_waitable(mode: &types::Dx12UseFrameLatencyWaitableObject) -> bool {
    !matches!(mode, types::Dx12UseFrameLatencyWaitableObject::None)
}

/// Returns whether `ResizeBuffers` can reuse an existing swapchain; DXGI forbids toggling
/// `ALLOW_TEARING`, composition hosting, or `FRAME_LATENCY_WAITABLE_OBJECT` in place.
#[inline]
pub(crate) const fn can_resize_swapchain(
    cur_tearing: bool,
    cur_comp: bool,
    cur_waitable: bool,
    new_tearing: bool,
    new_comp: bool,
    new_waitable: bool,
) -> bool {
    cur_tearing == new_tearing && cur_comp == new_comp && cur_waitable == new_waitable
}

/// Computes DXGI swapchain flags for `present_mode` and `waitable_mode`:
/// omits `FRAME_LATENCY_WAITABLE_OBJECT` under `None` and enables `ALLOW_TEARING`
/// strictly for `PresentMode::Immediate`.
pub fn swapchain_flags_with_waitable(
    supports_allow_tearing: bool,
    present_mode: types::PresentMode,
    waitable_mode: &types::Dx12UseFrameLatencyWaitableObject,
) -> DXGI_SWAP_CHAIN_FLAG {
    let mut flags = if mode_uses_waitable(waitable_mode) {
        DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT
    } else {
        DXGI_SWAP_CHAIN_FLAG(0)
    };
    if supports_allow_tearing && present_mode == types::PresentMode::Immediate {
        flags |= DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING;
    }
    flags
}

/// Computes DXGI swapchain flags for `present_mode` with a waitable frame-latency object:
/// enables `ALLOW_TEARING` strictly for `PresentMode::Immediate`.
pub fn swapchain_flags(
    supports_allow_tearing: bool,
    present_mode: types::PresentMode,
) -> DXGI_SWAP_CHAIN_FLAG {
    swapchain_flags_with_waitable(
        supports_allow_tearing,
        present_mode,
        &types::Dx12UseFrameLatencyWaitableObject::Wait,
    )
}

/// Waits on `waitable` strictly when `waitable_mode` is `Wait`.
///
/// Under `DontWait`, the caller (e.g. `win32::Slot`) owns the waitable semaphore through a
/// Win32 thread-pool wait, so acquire must neither block nor consume a second permit.
pub(crate) fn wait_for_frame_latency(
    waitable_mode: &types::Dx12UseFrameLatencyWaitableObject,
    waitable: Option<HANDLE>,
    timeout_ms: u32,
) -> Result<(), SurfaceError> {
    if !matches!(waitable_mode, types::Dx12UseFrameLatencyWaitableObject::Wait) {
        return Ok(());
    }
    let Some(handle) = waitable else {
        return Ok(());
    };
    if is_invalid_handle(handle) {
        return Ok(());
    }
    // SAFETY: waiting on swapchain's waitable frame-latency handle (bounded by `timeout_ms`).
    let res = unsafe { WaitForSingleObject(handle, timeout_ms) };
    if res == WAIT_TIMEOUT {
        return Err(SurfaceError::Timeout);
    }
    if res != WAIT_OBJECT_0 {
        return Err(SurfaceError::Lost);
    }
    Ok(())
}

/// Maps DX12-supported `SurfaceColorSpace` variants to exact `DXGI_COLOR_SPACE_TYPE` values,
/// rejecting unsupported color spaces rather than mislabeling Display P3 or HLG.
pub fn map_surface_color_space(
    space: types::SurfaceColorSpace,
) -> Result<DXGI_COLOR_SPACE_TYPE, SurfaceError> {
    match space {
        types::SurfaceColorSpace::Auto | types::SurfaceColorSpace::Srgb => {
            Ok(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)
        }
        types::SurfaceColorSpace::ExtendedSrgbLinear => {
            Ok(DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709)
        }
        types::SurfaceColorSpace::Bt2100Pq => Ok(DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020),
        other => Err(SurfaceError::Other(format!(
            "SurfaceColorSpace::{other:?} is not supported by DXGI swapchains"
        ))),
    }
}

/// Validates `(format, space)` against the DXGI swapchain capabilities reported by
/// `build_surface_capabilities`, returning the non-sRGB swapchain `DXGI_FORMAT` and matching
/// `DXGI_COLOR_SPACE_TYPE` before any queue drain or swapchain mutation.
pub(super) fn validate_surface_format_and_color_space(
    format: types::TextureFormat,
    space: types::SurfaceColorSpace,
) -> Result<(DXGI_FORMAT, DXGI_COLOR_SPACE_TYPE), SurfaceError> {
    use types::{SurfaceColorSpaces as Scs, TextureFormat as Tf};
    let (non_srgb, supported) = match format {
        Tf::Bgra8UnormSrgb | Tf::Bgra8Unorm => (DXGI_FORMAT_B8G8R8A8_UNORM, Scs::SRGB),
        Tf::Rgba8UnormSrgb | Tf::Rgba8Unorm => (DXGI_FORMAT_R8G8B8A8_UNORM, Scs::SRGB),
        Tf::Rgb10a2Unorm => (DXGI_FORMAT_R10G10B10A2_UNORM, Scs::SRGB | Scs::BT2100_PQ),
        Tf::Rgba16Float => (DXGI_FORMAT_R16G16B16A16_FLOAT, Scs::SRGB | Scs::EXTENDED_SRGB_LINEAR),
        other => {
            return Err(SurfaceError::Other(format!(
                "TextureFormat::{other:?} is not supported by DXGI swapchains"
            )));
        }
    };
    let color_space = map_surface_color_space(space)?;
    if space.to_color_spaces().is_some_and(|flag| !supported.contains(flag)) {
        return Err(SurfaceError::Other(format!(
            "SurfaceColorSpace::{space:?} is not supported for DXGI swapchain format {format:?}"
        )));
    }
    Ok((non_srgb, color_space))
}

pub(super) fn map_alpha_mode(
    mode: types::CompositeAlphaMode,
    is_composition: bool,
) -> DXGI_ALPHA_MODE {
    if !is_composition {
        return DXGI_ALPHA_MODE_UNSPECIFIED;
    }
    match mode {
        types::CompositeAlphaMode::PreMultiplied => DXGI_ALPHA_MODE_PREMULTIPLIED,
        types::CompositeAlphaMode::Opaque | types::CompositeAlphaMode::Auto => {
            DXGI_ALPHA_MODE_IGNORE
        }
        _ => DXGI_ALPHA_MODE_PREMULTIPLIED,
    }
}

/// Clamps `rects` to `[0..width, 0..height)` and drops empty/degenerate rectangles.
pub(crate) fn clamp_dirty_rects(rects: &[RECT], width: u32, height: u32) -> SmallVec<RECT, 8> {
    let max_x = width.min(i32::MAX as u32) as i32;
    let max_y = height.min(i32::MAX as u32) as i32;
    rects
        .iter()
        .filter_map(|r| {
            let left = r.left.clamp(0, max_x);
            let top = r.top.clamp(0, max_y);
            let right = r.right.clamp(0, max_x);
            let bottom = r.bottom.clamp(0, max_y);
            if right > left && bottom > top {
                Some(RECT { left, top, right, bottom })
            } else {
                None
            }
        })
        .collect()
}

pub(super) struct WaitableHandle(HANDLE);
// SAFETY: Win32 waitable object handle is a kernel object safe to move across threads.
unsafe impl Send for WaitableHandle {}
// SAFETY: `WaitForSingleObject` on a kernel handle is thread-safe.
unsafe impl Sync for WaitableHandle {}

impl WaitableHandle {
    pub(super) fn from_raw(raw: HANDLE) -> Option<Self> {
        if is_invalid_handle(raw) { None } else { Some(Self(raw)) }
    }

    #[inline]
    pub(super) fn raw(&self) -> HANDLE {
        self.0
    }
}

impl Drop for WaitableHandle {
    fn drop(&mut self) {
        if !is_invalid_handle(self.0) {
            // SAFETY: owned waitable handle returned by `GetFrameLatencyWaitableObject`.
            unsafe { CloseHandle(self.0); }
        }
    }
}

/// Tracks the single outstanding swapchain frame, any in-flight wait on the
/// `FRAME_LATENCY_WAITABLE_OBJECT` handle, and whether a semaphore permit was already consumed
/// without a matching `Present1` call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FramePermitState {
    acquired: bool,
    wait_in_flight: bool,
    cached_waitable_permit: bool,
}

impl FramePermitState {
    /// Reserves the active-frame slot and returns `Ok(true)` when the caller must wait on the
    /// frame-latency waitable handle outside the surface mutex before completing acquisition.
    /// Sets `wait_in_flight` when returning `Ok(true)`, or `acquired` immediately when returning
    /// `Ok(false)` (including when reusing a cached permit).
    pub(crate) fn begin_acquire(&mut self, uses_wait: bool) -> Result<bool, SurfaceError> {
        if self.acquired || self.wait_in_flight {
            return Err(SurfaceError::Other(
                "cannot acquire a second DX12 surface texture while one is still active".into(),
            ));
        }
        if uses_wait && !self.cached_waitable_permit {
            self.wait_in_flight = true;
            Ok(true)
        } else {
            self.acquired = true;
            Ok(false)
        }
    }

    /// Completes a successful wait started by [`Self::begin_acquire`] for the same waitable
    /// handle generation: clears `wait_in_flight`, caches the consumed permit, and marks
    /// `acquired` only when `same_swapchain_gen` is true (returning `Outdated` otherwise so a
    /// concurrent in-place resize keeps the permit without returning a stale-generation acquire).
    pub(crate) fn on_wait_succeeded(&mut self, same_swapchain_gen: bool) -> Result<(), SurfaceError> {
        self.wait_in_flight = false;
        self.cached_waitable_permit = true;
        if same_swapchain_gen {
            self.acquired = true;
            Ok(())
        } else {
            Err(SurfaceError::Outdated)
        }
    }

    /// Completes a failed wait started by [`Self::begin_acquire`] for the same waitable handle
    /// generation, clearing `wait_in_flight` without caching a permit.
    pub(crate) fn on_wait_failed(&mut self) {
        self.wait_in_flight = false;
    }

    /// Acquires the active-frame slot synchronously, invoking `wait_fn` at most once per
    /// `Present1` when `uses_wait` is true.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn acquire_with(
        &mut self,
        uses_wait: bool,
        wait_fn: impl FnOnce() -> Result<(), SurfaceError>,
    ) -> Result<(), SurfaceError> {
        if self.begin_acquire(uses_wait)? {
            match wait_fn() {
                Ok(()) => self.on_wait_succeeded(true),
                Err(err) => {
                    self.on_wait_failed();
                    Err(err)
                }
            }
        } else {
            Ok(())
        }
    }

    /// Clears `acquired` across an in-place `ResizeBuffers` (which reuses the same waitable
    /// handle) while preserving both `wait_in_flight` and `cached_waitable_permit`.
    pub(crate) fn on_resize_existing(&mut self) {
        self.acquired = false;
    }

    /// Clears both the active-frame flag and any cached waitable permit when `Present1` runs.
    pub(crate) fn on_present_called(&mut self) {
        self.acquired = false;
        self.cached_waitable_permit = false;
    }

    /// Releases the active-frame flag while retaining any cached waitable permit so dropping an
    /// unpresented frame or rejecting `Present1` before submission never starves the semaphore.
    pub(crate) fn on_drop_unpresented(&mut self) {
        self.acquired = false;
    }
}

pub(super) const fn present_sync_and_flags(
    mode: types::PresentMode,
    allow_tearing: bool,
) -> (u32, DXGI_PRESENT) {
    match mode {
        types::PresentMode::Immediate if allow_tearing => (0, DXGI_PRESENT_ALLOW_TEARING),
        types::PresentMode::Immediate | types::PresentMode::Mailbox => (0, DXGI_PRESENT(0)),
        types::PresentMode::Fifo
        | types::PresentMode::FifoRelaxed
        | types::PresentMode::AutoVsync
        | types::PresentMode::AutoNoVsync => (1, DXGI_PRESENT(0)),
    }
}

/// Validates that `factory` contains `adapter_luid` via `EnumAdapterByLuid` BEFORE calling
/// `CreateSwapChainForHwnd` / `CreateSwapChainForComposition`.
pub fn ensure_factory_has_adapter_luid(
    factory: &IDXGIFactory4,
    adapter_luid: LUID,
) -> Result<(), SurfaceError> {
    // SAFETY: `factory` is a live `IDXGIFactory4`.
    match unsafe { factory.EnumAdapterByLuid::<IDXGIAdapter>(adapter_luid) } {
        Ok(_) => Ok(()),
        Err(err) => Err(SurfaceError::Other(format!(
            "DXGI factory lacks adapter LUID ({:#x}, {:#x}): {}",
            adapter_luid.HighPart,
            adapter_luid.LowPart,
            hr_message(err)
        ))),
    }
}

pub(super) fn build_swapchain_desc1(
    config: &types::SurfaceConfiguration,
    format: DXGI_FORMAT,
    buffer_count: u32,
    is_composition: bool,
    flags: DXGI_SWAP_CHAIN_FLAG,
) -> DXGI_SWAP_CHAIN_DESC1 {
    DXGI_SWAP_CHAIN_DESC1 {
        Width: config.width,
        Height: config.height,
        Format: format,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: buffer_count,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: map_alpha_mode(config.alpha_mode, is_composition),
        Flags: flags.0 as u32,
    }
}

#[must_use]
pub(super) fn build_default_config(
    caps: types::SurfaceCapabilities,
    width: u32,
    height: u32,
) -> Option<types::SurfaceConfiguration> {
    Some(types::SurfaceConfiguration {
        usage: types::TextureUsages::RENDER_ATTACHMENT,
        format: *caps.formats.first()?,
        color_space: Default::default(),
        width,
        height,
        present_mode: *caps.present_modes.first()?,
        desired_maximum_frame_latency: 2,
        alpha_mode: *caps.alpha_modes.first()?,
        view_formats: Vec::new(),
    })
}

#[must_use]
pub(super) fn build_surface_capabilities(
    supports_allow_tearing: bool,
    is_external_visual: bool,
) -> types::SurfaceCapabilities {
    let mut present_modes = vec![types::PresentMode::Fifo, types::PresentMode::Mailbox];
    if supports_allow_tearing {
        present_modes.push(types::PresentMode::Immediate);
    }
    let alpha_modes = if is_external_visual {
        vec![types::CompositeAlphaMode::PreMultiplied, types::CompositeAlphaMode::Opaque]
    } else {
        vec![types::CompositeAlphaMode::Opaque, types::CompositeAlphaMode::PreMultiplied]
    };
    let formats = vec![
        types::TextureFormat::Bgra8UnormSrgb,
        types::TextureFormat::Bgra8Unorm,
        types::TextureFormat::Rgba8UnormSrgb,
        types::TextureFormat::Rgba8Unorm,
        types::TextureFormat::Rgb10a2Unorm,
        types::TextureFormat::Rgba16Float,
    ];
    let format_capabilities = formats
        .iter()
        .map(|&format| types::SurfaceFormatCapabilities {
            format,
            color_spaces: match format {
                types::TextureFormat::Rgba16Float => {
                    types::SurfaceColorSpaces::SRGB | types::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR
                }
                types::TextureFormat::Rgb10a2Unorm => {
                    types::SurfaceColorSpaces::SRGB | types::SurfaceColorSpaces::BT2100_PQ
                }
                _ => types::SurfaceColorSpaces::SRGB,
            },
        })
        .collect();
    types::SurfaceCapabilities {
        formats,
        format_capabilities,
        present_modes,
        alpha_modes,
        usages: types::TextureUsages::RENDER_ATTACHMENT
            | types::TextureUsages::COPY_SRC
            | types::TextureUsages::COPY_DST,
    }
}

#[cfg(test)]
mod tests {
    use super::{FramePermitState, SurfaceError};
    use crate::dx12::{Dx12Error, is_dxgi_device_lost_hresult};
    use crate::win_com::HResult;

    #[test]
    fn dxgi_device_hung_and_driver_internal_error_classify_as_device_lost() {
        for code in [0x887A_0005u32, 0x887A_0006, 0x887A_0007, 0x887A_0020] {
            assert!(is_dxgi_device_lost_hresult(code), "expected device lost for {code:#010x}");
            let err = Dx12Error::from_win("test", &HResult(code as i32));
            assert!(err.is_device_lost(), "expected Dx12Error::DeviceLost for {code:#010x}");
        }
        for code in [0x0000_0000u32, 0x8007_000E, 0x887A_0001, 0x887A_000A] {
            assert!(!is_dxgi_device_lost_hresult(code), "unexpected device lost for {code:#010x}");
            let err = Dx12Error::from_win("test", &HResult(code as i32));
            assert!(!err.is_device_lost(), "unexpected Dx12Error::DeviceLost for {code:#010x}");
        }
    }

    #[test]
    fn frame_permit_state_reuses_waitable_permit_across_unpresented_drops_and_blocks_double_acquire() {
        let mut state = FramePermitState::default();
        let mut waits = 0u32;

        // Failed wait does not latch acquired or cache a waitable permit.
        let err = state.acquire_with(true, || {
            waits += 1;
            Err(SurfaceError::Timeout)
        });
        assert_eq!(err, Err(SurfaceError::Timeout));
        assert_eq!(waits, 1);

        // Acquiring without waitable mode never invokes wait_fn or caches a permit.
        assert_eq!(state.acquire_with(false, || { waits += 1; Ok(()) }), Ok(()));
        assert_eq!(waits, 1);
        state.on_drop_unpresented();

        // First successful wait consumes one semaphore permit and marks the frame acquired.
        assert_eq!(state.acquire_with(true, || { waits += 1; Ok(()) }), Ok(()));
        assert_eq!(waits, 2);

        // Double-acquire while a frame is still active fails without consuming another permit.
        assert!(matches!(
            state.acquire_with(true, || { waits += 1; Ok(()) }),
            Err(SurfaceError::Other(_))
        ));
        assert_eq!(waits, 2);

        // Dropping unpresented releases acquired while reusing the cached waitable permit.
        state.on_drop_unpresented();
        assert_eq!(state.acquire_with(true, || { waits += 1; Ok(()) }), Ok(()));
        assert_eq!(waits, 2);

        // Presenting clears both flags so the next acquire waits again.
        state.on_present_called();
        assert_eq!(state.acquire_with(true, || { waits += 1; Ok(()) }), Ok(()));
        assert_eq!(waits, 3);
    }

    #[test]
    fn frame_permit_state_keeps_wait_in_flight_across_resize_and_caches_permit_on_completion() {
        let mut state = FramePermitState::default();
        assert_eq!(state.begin_acquire(true), Ok(true));

        // In-place resize clears acquired but must preserve wait_in_flight so a second waiter
        // cannot enter WaitForSingleObject on the reused handle concurrently.
        state.on_resize_existing();
        assert!(matches!(state.begin_acquire(true), Err(SurfaceError::Other(_))));
        assert!(matches!(state.begin_acquire(false), Err(SurfaceError::Other(_))));

        // Original waiter succeeding after the resize reports Outdated while caching its permit.
        assert_eq!(state.on_wait_succeeded(false), Err(SurfaceError::Outdated));
        assert_eq!(state.begin_acquire(true), Ok(false));

        state.on_present_called();
        assert_eq!(state.begin_acquire(true), Ok(true));
    }

    #[test]
    fn frame_permit_state_wait_failed_clears_wait_in_flight_without_caching_permit() {
        let mut state = FramePermitState::default();
        assert_eq!(state.begin_acquire(true), Ok(true));

        state.on_resize_existing();
        assert!(matches!(state.begin_acquire(true), Err(SurfaceError::Other(_))));

        state.on_wait_failed();
        assert_eq!(state.begin_acquire(true), Ok(true));
        assert_eq!(state.on_wait_succeeded(true), Ok(()));

        state.on_drop_unpresented();
        assert_eq!(state.begin_acquire(true), Ok(false));
    }

    #[test]
    fn validate_surface_format_and_color_space_matches_capabilities() {
        use super::{
            build_surface_capabilities, map_surface_color_space,
            validate_surface_format_and_color_space,
        };
        use crate::types::{SurfaceColorSpace as Cs, TextureFormat as Tf};
        use crate::win_com::dxgi::{
            DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
        };

        let all_spaces = [
            Cs::Auto,
            Cs::Srgb,
            Cs::ExtendedSrgbLinear,
            Cs::DisplayP3,
            Cs::Bt2100Pq,
            Cs::Bt2100Hlg,
            Cs::ExtendedSrgb,
            Cs::ExtendedDisplayP3,
        ];
        for (tearing, ext) in [(false, false), (true, true)] {
            let caps = build_surface_capabilities(tearing, ext);
            for fc in &caps.format_capabilities {
                for space in all_spaces {
                    let expected = space == Cs::Auto
                        || space.to_color_spaces().is_some_and(|flag| fc.color_spaces.contains(flag));
                    let res = validate_surface_format_and_color_space(fc.format, space);
                    assert_eq!(res.is_ok(), expected, "format={:?} space={space:?} res={res:?}", fc.format);
                }
            }
        }

        assert_eq!(
            validate_surface_format_and_color_space(Tf::Bgra8UnormSrgb, Cs::Auto),
            Ok((DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709))
        );
        assert_eq!(
            validate_surface_format_and_color_space(Tf::Rgba8UnormSrgb, Cs::Srgb),
            Ok((DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709))
        );
        assert_eq!(
            validate_surface_format_and_color_space(Tf::Rgb10a2Unorm, Cs::Bt2100Pq),
            Ok((DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020))
        );
        assert_eq!(
            validate_surface_format_and_color_space(Tf::Rgba16Float, Cs::ExtendedSrgbLinear),
            Ok((DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_COLOR_SPACE_RGB_FULL_G10_NONE_P709))
        );

        for (fmt, space) in [
            (Tf::Bgra8UnormSrgb, Cs::ExtendedSrgbLinear),
            (Tf::Bgra8Unorm, Cs::Bt2100Pq),
            (Tf::Rgba8UnormSrgb, Cs::ExtendedSrgbLinear),
            (Tf::Rgba8Unorm, Cs::Bt2100Pq),
            (Tf::Rgb10a2Unorm, Cs::ExtendedSrgbLinear),
            (Tf::Rgba16Float, Cs::Bt2100Pq),
            (Tf::Depth32Float, Cs::Auto),
            (Tf::Bc1RgbaUnorm, Cs::Srgb),
            (Tf::NV12, Cs::Auto),
        ] {
            assert!(
                matches!(validate_surface_format_and_color_space(fmt, space), Err(SurfaceError::Other(_))),
                "expected Err for {fmt:?} + {space:?}"
            );
        }

        assert_eq!(map_surface_color_space(Cs::Auto), Ok(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709));
        assert!(matches!(map_surface_color_space(Cs::DisplayP3), Err(SurfaceError::Other(_))));
    }

    #[test]
    fn clamp_dirty_rects_stays_inline_up_to_eight_and_spills_past_eight() {
        use rune_win32::Win32::Foundation::RECT;

        use super::clamp_dirty_rects;

        let empty = clamp_dirty_rects(&[], 100, 100);
        assert!(empty.is_empty() && !empty.spilled());

        let mixed = [
            RECT { left: -10, top: -5, right: 50, bottom: 200 },
            RECT { left: 20, top: 20, right: 20, bottom: 40 },
            RECT { left: 120, top: 0, right: 150, bottom: 50 },
        ];
        let clamped = clamp_dirty_rects(&mixed, 100, 100);
        assert_eq!(clamped.len(), 1);
        assert!(!clamped.spilled());
        assert_eq!(
            (clamped[0].left, clamped[0].top, clamped[0].right, clamped[0].bottom),
            (0, 0, 50, 100),
        );

        let make = |n: usize| -> Vec<RECT> {
            (0..n as i32)
                .map(|i| RECT { left: i, top: 0, right: i + 1, bottom: 1 })
                .collect()
        };
        let inline = clamp_dirty_rects(&make(8), 100, 100);
        assert_eq!(inline.len(), 8);
        assert!(!inline.spilled());

        let spilled = clamp_dirty_rects(&make(9), 100, 100);
        assert_eq!(spilled.len(), 9);
        assert!(spilled.spilled());
    }
}
