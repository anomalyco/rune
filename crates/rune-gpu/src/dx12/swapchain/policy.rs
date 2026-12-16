//! Pure DX12 swapchain policy helpers: waitable-object flags, in-place resize eligibility,
//! bounded frame-latency semaphore waits, color-space/alpha mapping, and dirty-rect clamping.

#![allow(unsafe_code)]

use windows_sys::Win32::Foundation::{HANDLE, RECT, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::WaitForSingleObject;

use crate::types;
use crate::win_com::dxgi::*;
use crate::win_com::is_invalid_handle;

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
pub(crate) fn clamp_dirty_rects(rects: &[RECT], width: u32, height: u32) -> Vec<RECT> {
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
