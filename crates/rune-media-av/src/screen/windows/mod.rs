//! Windows screen-capture permission, source enumeration, GDI thumbnails, and
//! `Windows.Graphics.Capture` streaming into [`NativeSurface`](crate::NativeSurface).
//!
//! - Uses `ScreenPickerKind::InApp` and reports [`MediaPermission::Granted`] (Windows desktop does
//!   not prompt for a global screen-capture consent grant before starting standard WGC).
//! - Enumerates displays via `EnumDisplayMonitors` / `GetMonitorInfoW` (querying physical pixel
//!   dimensions via `EnumDisplaySettingsExW` with `rcMonitor` fallback) and visible, non-cloaked,
//!   non-minimized, non-zero top-level windows via `EnumWindows` (loading `dwmapi.dll`
//!   `DwmGetWindowAttribute` at runtime for `DWMWA_CLOAKED`).
//! - Captures on-demand bounded thumbnails using `PrintWindow(PW_RENDERFULLCONTENT)` (windows) and
//!   `GetDC` + `BitBlt` / runtime-loaded `StretchBlt` (displays) into RAII-managed top-down 32-bpp
//!   `CreateDIBSection` buffers.
//! - Streams live BGRA frames on a dedicated MTA worker thread (`RoInitialize`) via runtime-loaded
//!   `combase.dll`, `d3d11.dll` (`CreateDirect3D11DeviceFromDXGIDevice`), and
//!   `Windows.Graphics.Capture` (`Direct3D11CaptureFramePool::CreateFreeThreaded`, returning
//!   [`ScreenCaptureError::Unsupported`](super::ScreenCaptureError::Unsupported) prior to Windows
//!   10 1903). Frames publish GPU-only through
//!   [`D3d11FrameBridge`](crate::native_surface::windows::D3d11FrameBridge) into
//!   [`NativeSurface::push_shared`](crate::NativeSurface::push_shared) when the capture device
//!   matches Rune's known presenting adapter LUID, falling back to a pooled staging BGRA copy via
//!   [`NativeSurface::push_bytes_with_recycler`](crate::NativeSurface::push_bytes_with_recycler) when the adapter LUID is
//!   unknown or mismatched, or when shared fences are unavailable.
//! - **Exclusion note:** `IGraphicsCaptureItemInterop::CreateForMonitor` does not accept a
//!   window exclusion list. To exclude this application's own windows from Windows display
//!   captures (honoring `ScreenCaptureConfig::exclude_self`), callers must call
//!   `SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)` on each of their own windows.
//!   Display captures with a non-empty `ScreenCaptureConfig::exclude_window_numbers` fail closed
//!   with [`ScreenCaptureError::Unsupported`].
//! - `ScreenCaptureConfig::show_cursor` toggles `IGraphicsCaptureSession2::IsCursorCaptureEnabled`
//!   when supported (Windows 10 2004+), degrading to a no-op on Windows 10 1903.
//!   `IsBorderRequired` is left at the Windows default.

use super::{
    ScreenCaptureConfig, ScreenCaptureError, ScreenListOptions, clean_string, fit_thumbnail_size,
};
use crate::frame::plane_pool::{FramePoolKey, PlaneBufferPool, PooledByteFrame};
use crate::native_surface::{ByteFrame, ColorInfo, Format};

#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod d3d11;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod enumerate;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod thumbnail;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod wgc;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod winrt;

/// Maximum capture width or height in pixels accepted by `NativeSurface`.
pub(in crate::screen) const MAX_CAPTURE_DIM: u32 = 16_384;

/// `MONITORINFOF_PRIMARY` (`WinUser.h`).
pub(in crate::screen) const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;

/// `WS_EX_TOOLWINDOW` (`WinUser.h`).
pub(in crate::screen) const EX_STYLE_TOOLWINDOW: u32 = 0x0000_0080;

/// `WS_EX_APPWINDOW` (`WinUser.h`).
pub(in crate::screen) const EX_STYLE_APPWINDOW: u32 = 0x0004_0000;

/// `DWMWA_CLOAKED` (`dwmapi.h`).
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(super) const DWMWA_CLOAKED: u32 = 14;

const HR_E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;
const HR_E_NOINTERFACE: i32 = 0x8000_4002_u32 as i32;
const HR_E_ACCESSDENIED_WINRT: i32 = 0x8000_0009_u32 as i32;
const HR_E_ACCESSDENIED: i32 = 0x8007_0005_u32 as i32;
const HR_E_NOT_SUPPORTED: i32 = 0x8007_0032_u32 as i32;
const HR_CLASS_E_CLASSNOTAVAILABLE: i32 = 0x8004_0111_u32 as i32;
const HR_REGDB_E_CLASSNOTREG: i32 = 0x8004_0154_u32 as i32;
const HR_DXGI_ERROR_DEVICE_REMOVED: i32 = 0x887A_0005_u32 as i32;
const HR_DXGI_ERROR_DEVICE_RESET: i32 = 0x887A_0007_u32 as i32;

#[cfg(target_os = "windows")]
const _: () = {
    use rune_win32::Win32::Graphics::Dwm::DWMWA_CLOAKED as WIN32_DWMWA_CLOAKED;
    use rune_win32::Win32::UI::WindowsAndMessaging::{WS_EX_APPWINDOW, WS_EX_TOOLWINDOW};
    assert!(EX_STYLE_TOOLWINDOW == WS_EX_TOOLWINDOW);
    assert!(EX_STYLE_APPWINDOW == WS_EX_APPWINDOW);
    assert!(14 == WIN32_DWMWA_CLOAKED as u32);
};

/// Parsed Windows screen-source identifier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::screen) enum ParsedSourceId {
    /// Monitor identified by its `MONITORINFOEXW::szDevice` name (for example `\\.\DISPLAY1`).
    DisplayDevice(String),
    /// Fallback monitor identifier when `szDevice` is empty, storing the non-zero `HMONITOR` bits.
    DisplayHandle(u64),
    /// Window identified by its non-zero truncated `HWND` (`hwnd as usize as u32`).
    Window(u32),
}

/// Formats a Windows monitor's stable [`ScreenSourceInfo::id`](super::ScreenSourceInfo::id).
///
/// Prefers the cleaned `MONITORINFOEXW::szDevice` name and falls back to the hex-encoded
/// `HMONITOR` value when `device_name` is blank. Returns an empty string if both are absent.
pub(in crate::screen) fn format_display_id(device_name: &str, hmonitor_id: u64) -> String {
    let cleaned = clean_string(device_name);
    if !cleaned.is_empty() {
        format!("display:{cleaned}")
    } else if hmonitor_id != 0 {
        format!("display:hmonitor:{hmonitor_id:x}")
    } else {
        String::new()
    }
}

/// Formats a Windows window handle (`hwnd as usize as u32`) into its stable
/// [`ScreenSourceInfo::id`](super::ScreenSourceInfo::id). Returns an empty string for `0`.
pub(in crate::screen) fn format_window_id(hwnd_id: u32) -> String {
    if hwnd_id == 0 {
        String::new()
    } else {
        format!("window:{hwnd_id}")
    }
}

/// Parses a Windows screen-source identifier produced by [`format_display_id`] or
/// [`format_window_id`].
pub(in crate::screen) fn parse_source_id(raw: &str) -> Option<ParsedSourceId> {
    if raw.as_bytes().contains(&0) {
        return None;
    }
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("display:") {
        if rest.is_empty() {
            return None;
        }
        if let Some(hex) = rest.strip_prefix("hmonitor:") {
            if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            return u64::from_str_radix(hex, 16)
                .ok()
                .filter(|&val| val != 0)
                .map(ParsedSourceId::DisplayHandle);
        }
        return Some(ParsedSourceId::DisplayDevice(rest.to_owned()));
    }
    if let Some(rest) = trimmed.strip_prefix("window:") {
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        return rest
            .parse::<u32>()
            .ok()
            .filter(|&val| val != 0)
            .map(ParsedSourceId::Window);
    }
    None
}

/// Formats a human-readable 1-based display label matching the macOS backend.
pub(in crate::screen) fn format_display_title(one_based_index: usize, is_primary: bool) -> String {
    if is_primary {
        format!("Display {one_based_index} (Main)")
    } else {
        format!("Display {one_based_index}")
    }
}

/// Snapshot of Win32 window attributes evaluated by [`should_include_window`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::screen) struct WindowCandidate<'a> {
    pub hwnd_id: u32,
    pub owner_pid: u32,
    pub title: &'a str,
    pub visible: bool,
    pub iconic: bool,
    pub cloaked: bool,
    pub ex_style: u32,
    pub width: i32,
    pub height: i32,
    pub is_shell_or_desktop: bool,
}

/// Returns `true` when a top-level Win32 window should be included in `ScreenSource::list`.
pub(in crate::screen) fn should_include_window(
    candidate: &WindowCandidate<'_>,
    current_pid: u32,
    options: &ScreenListOptions,
) -> bool {
    if candidate.hwnd_id == 0 {
        return false;
    }
    if options.exclude_desktop_windows && candidate.is_shell_or_desktop {
        return false;
    }
    if !candidate.visible || candidate.cloaked || candidate.iconic {
        return false;
    }
    if candidate.width <= 0 || candidate.height <= 0 {
        return false;
    }
    if candidate
        .title
        .chars()
        .all(|ch| ch == '\0' || ch.is_whitespace())
    {
        return false;
    }
    let is_tool = (candidate.ex_style & EX_STYLE_TOOLWINDOW) != 0;
    let is_app = (candidate.ex_style & EX_STYLE_APPWINDOW) != 0;
    if is_tool && !is_app {
        return false;
    }
    if options.exclude_self && candidate.owner_pid != 0 && candidate.owner_pid == current_pid {
        return false;
    }
    if options.exclude_window_numbers.contains(&candidate.hwnd_id) {
        return false;
    }
    true
}

/// Returns `true` for standard Windows desktop host window class names.
pub(in crate::screen) fn is_desktop_class_name(class_name: &str) -> bool {
    class_name.eq_ignore_ascii_case("Progman") || class_name.eq_ignore_ascii_case("WorkerW")
}

/// Extracts a human-readable application name from a full Win32 executable path.
pub(in crate::screen) fn app_name_from_image_path(path: &str) -> Option<String> {
    let cleaned = clean_string(path);
    let file_name = cleaned
        .rsplit(['\\', '/'])
        .find(|segment| !segment.is_empty())?;
    let stem = if file_name.len() > 4
        && file_name.as_bytes()[file_name.len() - 4..].eq_ignore_ascii_case(b".exe")
    {
        &file_name[..file_name.len() - 4]
    } else if file_name.eq_ignore_ascii_case(".exe") {
        ""
    } else {
        file_name
    };
    let stem = stem.trim();
    (!stem.is_empty()).then(|| stem.to_owned())
}

/// Computes non-negative `[width, height]` pixel dimensions from Win32 `RECT` coordinates.
pub(in crate::screen) fn rect_dimensions(left: i32, top: i32, right: i32, bottom: i32) -> [u32; 2] {
    let w = (i64::from(right) - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32;
    let h = (i64::from(bottom) - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32;
    [w, h]
}

/// Computes bounded thumbnail dimensions, returning `None` when source size or `max_size` is zero.
pub(in crate::screen) fn thumbnail_dimensions(
    src_w: u32,
    src_h: u32,
    max_size: u32,
) -> Option<[u32; 2]> {
    if src_w == 0 || src_h == 0 || max_size == 0 {
        return None;
    }
    Some(fit_thumbnail_size(src_w, src_h, max_size))
}

/// Swizzles packed 32-bpp BGRA pixels into opaque RGBA (`alpha = 255`).
pub(in crate::screen) fn bgra_to_opaque_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        out.extend_from_slice(&[px[2], px[1], px[0], 255]);
    }
    out
}

/// Box-downscales a packed top-down 32-bpp BGRA buffer to opaque RGBA (`dst_w` x `dst_h`).
pub(in crate::screen) fn downscale_bgra_to_opaque_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Option<Vec<u8>> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return None;
    }
    let expected = usize::try_from(src_w)
        .ok()?
        .checked_mul(usize::try_from(src_h).ok()?)?
        .checked_mul(4)?;
    if src.len() != expected {
        return None;
    }
    if src_w == dst_w && src_h == dst_h {
        return Some(bgra_to_opaque_rgba(src));
    }
    let out_len = usize::try_from(dst_w)
        .ok()?
        .checked_mul(usize::try_from(dst_h).ok()?)?
        .checked_mul(4)?;
    let mut out = Vec::with_capacity(out_len);
    let sw = u64::from(src_w);
    let sh = u64::from(src_h);
    let dw = u64::from(dst_w);
    let dh = u64::from(dst_h);
    let stride = src_w as usize * 4;
    for dy in 0..dh {
        let y0 = ((dy * sh) / dh).min(sh - 1);
        let y1 = (((dy + 1) * sh).div_ceil(dh)).clamp(y0 + 1, sh);
        for dx in 0..dw {
            let x0 = ((dx * sw) / dw).min(sw - 1);
            let x1 = (((dx + 1) * sw).div_ceil(dw)).clamp(x0 + 1, sw);
            let mut r = 0u64;
            let mut g = 0u64;
            let mut b = 0u64;
            let mut count = 0u64;
            for sy in y0..y1 {
                let row = sy as usize * stride;
                for sx in x0..x1 {
                    let off = row + sx as usize * 4;
                    b += u64::from(src[off]);
                    g += u64::from(src[off + 1]);
                    r += u64::from(src[off + 2]);
                    count += 1;
                }
            }
            let half = count / 2;
            out.push(((r + half) / count) as u8);
            out.push(((g + half) / count) as u8);
            out.push(((b + half) / count) as u8);
            out.push(255);
        }
    }
    Some(out)
}

/// Minimum interval in nanoseconds between published frames for `fps`.
pub(in crate::screen) const fn min_frame_interval_nanos(fps: u32) -> u64 {
    let clamped = if fps == 0 { 1 } else { fps };
    1_000_000_000 / clamped as u64
}

/// Acquires a tightly packed BGRA plane from `pool`, clears any recycled length, calls `fill` to
/// populate all `total_bytes` (`width * height * 4`), and wraps it in a [`PooledByteFrame`] that
/// returns the buffer to `pool` once the last consumer drops.
pub(super) fn acquire_pooled_bgra(
    pool: &PlaneBufferPool,
    width: u32,
    height: u32,
    total_bytes: usize,
    fill: impl FnOnce(&mut Vec<u8>),
) -> PooledByteFrame {
    let key = FramePoolKey {
        width,
        height,
        format: Format::Bgra,
    };
    let ([mut out, _], recycler) = pool.acquire_frame(key, [total_bytes, 0]);
    debug_assert!(out.capacity() >= total_bytes);
    out.clear();
    fill(&mut out);
    debug_assert_eq!(out.len(), total_bytes);
    PooledByteFrame::new(
        ByteFrame::new(
            width,
            height,
            Format::Bgra,
            ColorInfo::default(),
            [out, Vec::new()],
        ),
        recycler,
    )
}

/// Computes the clamped `[0, 0, width, height]` crop inside a captured WGC texture.
pub(in crate::screen) fn clamped_frame_crop(
    content_w: i32,
    content_h: i32,
    tex_w: u32,
    tex_h: u32,
) -> Option<[u32; 4]> {
    if content_w <= 0 || content_h <= 0 || tex_w == 0 || tex_h == 0 {
        return None;
    }
    let w = (content_w as u32).min(tex_w).min(MAX_CAPTURE_DIM);
    let h = (content_h as u32).min(tex_h).min(MAX_CAPTURE_DIM);
    (w > 0 && h > 0).then_some([0, 0, w, h])
}

/// Returns `true` when `hr` indicates missing WinRT / WGC runtime support (e.g. Windows < 10 1903).
pub(in crate::screen) const fn is_unsupported_hresult(hr: i32) -> bool {
    matches!(
        hr,
        HR_E_NOTIMPL
            | HR_E_NOINTERFACE
            | HR_E_NOT_SUPPORTED
            | HR_CLASS_E_CLASSNOTAVAILABLE
            | HR_REGDB_E_CLASSNOTREG
    )
}

/// Returns `true` when `hr` indicates Win32 or WinRT access denial (for example UIPI elevation).
pub(in crate::screen) const fn is_access_denied_hresult(hr: i32) -> bool {
    matches!(hr, HR_E_ACCESSDENIED | HR_E_ACCESSDENIED_WINRT)
}

/// Returns `true` when `hr` indicates the DXGI/D3D11 device was removed or reset.
pub(in crate::screen) const fn is_device_lost_hresult(hr: i32) -> bool {
    matches!(
        hr,
        HR_DXGI_ERROR_DEVICE_REMOVED | HR_DXGI_ERROR_DEVICE_RESET
    )
}

/// Maximum consecutive transient `Direct3D11CaptureFramePool::Recreate` failures tolerated before
/// failing the capture session instead of leaving frames permanently cropped.
pub(in crate::screen) const MAX_RECREATE_FAILURES: u32 = 3;

/// Validates that `config` can be enforced for the parsed Windows capture target.
///
/// `IGraphicsCaptureItemInterop::CreateForMonitor` cannot exclude individual windows, so display
/// captures fail closed with [`ScreenCaptureError::Unsupported`] when `exclude_window_numbers` is
/// non-empty instead of silently leaking excluded windows.
pub(in crate::screen) fn validate_capture_config(
    parsed: &ParsedSourceId,
    config: &ScreenCaptureConfig,
) -> Result<(), ScreenCaptureError> {
    let is_display = matches!(
        parsed,
        ParsedSourceId::DisplayDevice(_) | ParsedSourceId::DisplayHandle(_)
    );
    if is_display && !config.exclude_window_numbers.is_empty() {
        return Err(ScreenCaptureError::Unsupported(
            "excluding windows via exclude_window_numbers is not supported for Windows display capture"
                .into(),
        ));
    }
    Ok(())
}

/// Returns `true` only when both Rune's presenting adapter LUID and the capture device's actual
/// adapter LUID are known and equal, making cross-API shared-texture delivery safe.
pub(in crate::screen) const fn allows_shared_texture(
    expected_luid: Option<(i32, u32)>,
    actual_luid: Option<(i32, u32)>,
) -> bool {
    match (expected_luid, actual_luid) {
        (Some((eh, el)), Some((ah, al))) => eh == ah && el == al,
        _ => false,
    }
}

/// Increments `consecutive_failures` (saturating) and returns `true` once it reaches
/// [`MAX_RECREATE_FAILURES`].
pub(in crate::screen) const fn record_recreate_failure(consecutive_failures: &mut u32) -> bool {
    *consecutive_failures = consecutive_failures.saturating_add(1);
    *consecutive_failures >= MAX_RECREATE_FAILURES
}

/// Decodes a UTF-16 slice up to its first NUL code unit.
pub(in crate::screen) fn decode_utf16_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|&unit| unit == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
mod live {
    use super::super::{MediaPermission, PermissionCallback, ScreenPickerKind};

    pub(in crate::screen) const IS_SUPPORTED: bool = true;
    pub(in crate::screen) const PICKER_KIND: ScreenPickerKind = ScreenPickerKind::InApp;

    pub(in crate::screen) fn permission() -> MediaPermission {
        MediaPermission::Granted
    }

    pub(in crate::screen) fn request_permission(callback: PermissionCallback) {
        callback(MediaPermission::Granted);
    }
}

#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::screen) use enumerate::list;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::screen) use live::{IS_SUPPORTED, PICKER_KIND, permission, request_permission};
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::screen) use thumbnail::thumbnail;
#[cfg(all(target_os = "windows", feature = "windows-media"))]
pub(in crate::screen) use wgc::{WindowsSession, start};
