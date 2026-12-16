//! Win32 HICON and custom RGBA HCURSOR RAII wrappers.

use std::ffi::c_void;
use std::io;
use std::ptr;
use std::sync::Arc;

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleBitmap, DeleteObject, GetDC, ReleaseDC, SetBitmapBits,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIcon, CreateIconIndirect, DestroyCursor, DestroyIcon, HCURSOR, HICON, ICON_BIG,
    ICON_SMALL, ICONINFO, IMAGE_ICON, LR_DEFAULTSIZE, LoadImageW, SendMessageW, WM_SETICON,
};
use windows_sys::core::PCWSTR;

use crate::cursor::{CursorIcon, CustomCursorSource};
use crate::dpi::PhysicalSize;
use crate::icon::{BadIcon, Icon, IconData};

use super::{encode_wide, get_instance_handle};

/// Window icon slot (`ICON_SMALL` vs `ICON_BIG`) for `WM_SETICON`.
#[derive(Debug, Copy, Clone)]
pub(crate) enum IconType {
    Small = ICON_SMALL as isize,
    Big = ICON_BIG as isize,
}

#[derive(Debug)]
struct RaiiIcon {
    handle: HICON,
}

// SAFETY: Win32 HICON handles can be shared across threads and destroyed on drop.
unsafe impl Send for RaiiIcon {}
// SAFETY: Win32 HICON handles can be shared across threads and destroyed on drop.
unsafe impl Sync for RaiiIcon {}

impl Drop for RaiiIcon {
    fn drop(&mut self) {
        // SAFETY: `self.handle` is an owned Win32 HICON created by `CreateIcon` or `LoadImageW`.
        crate::win32::ignore(unsafe { DestroyIcon(self.handle) });
    }
}

/// Reference-counted owned Win32 `HICON`.
#[derive(Clone, Debug)]
pub(crate) struct WinIcon {
    inner: Arc<RaiiIcon>,
}

impl WinIcon {
    /// Materializes a Win32 `HICON` from a pure-data [`Icon`].
    pub(crate) fn from_icon(icon: &Icon) -> Result<Self, BadIcon> {
        match icon.data() {
            IconData::Rgba { rgba, width, height } => Self::from_rgba(rgba, *width, *height),
            IconData::WindowsResource { resource_id, size } => {
                Self::from_resource(*resource_id, *size)
            }
            IconData::WindowsResourceName { name, size } => Self::from_resource_name(name, *size),
        }
    }

    fn from_rgba(rgba: &[u8], width: u32, height: u32) -> Result<Self, BadIcon> {
        let and_mask = build_icon_and_mask(rgba, width, height);
        let mut bgra = rgba.to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        // SAFETY: `and_mask` is 1-bpp WORD-aligned and `bgra` covers `width * height` pixels at 32 bpp.
        let handle = unsafe {
            CreateIcon(ptr::null_mut(), width as i32, height as i32, 1, 32, and_mask.as_ptr(), bgra.as_ptr())
        };
        if handle.is_null() { return Err(BadIcon::OsError(io::Error::last_os_error())); }
        Ok(Self { inner: Arc::new(RaiiIcon { handle }) })
    }

    fn from_resource(resource_id: u16, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon> {
        Self::from_resource_ptr(std::ptr::without_provenance::<u16>(resource_id as usize), size)
    }

    fn from_resource_name(name: &str, size: Option<PhysicalSize<u32>>) -> Result<Self, BadIcon> {
        let wide = encode_wide(name);
        Self::from_resource_ptr(wide.as_ptr(), size)
    }

    fn from_resource_ptr(
        resource: PCWSTR,
        size: Option<PhysicalSize<u32>>,
    ) -> Result<Self, BadIcon> {
        let (width, height) = size.map_or((0, 0), |s| (s.width as i32, s.height as i32));
        // SAFETY: loads an icon resource from the current module instance.
        let handle = unsafe {
            LoadImageW(
                get_instance_handle(),
                resource,
                IMAGE_ICON,
                width,
                height,
                LR_DEFAULTSIZE,
            )
        };
        if handle.is_null() { return Err(BadIcon::OsError(io::Error::last_os_error())); }
        Ok(Self { inner: Arc::new(RaiiIcon { handle }) })
    }

    /// Assigns this icon to `hwnd`'s `Small` or `Big` slot via `WM_SETICON`.
    pub(crate) fn set_for_window(&self, hwnd: HWND, icon_type: IconType) {
        // SAFETY: `self.inner.handle` stays alive while retained by `WindowState`.
        crate::win32::ignore(unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                icon_type as usize,
                self.inner.handle as isize,
            )
        });
    }
}

/// Clears `hwnd`'s `Small` or `Big` icon slot via `WM_SETICON`.
pub(crate) fn unset_for_window(hwnd: HWND, icon_type: IconType) {
    // SAFETY: passing `LPARAM(0)` resets the icon slot to default.
    crate::win32::ignore(unsafe {
        SendMessageW(hwnd, WM_SETICON, icon_type as usize, 0)
    });
}

/// Owned Win32 `HCURSOR` destroyed automatically on drop.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RaiiCursor {
    handle: HCURSOR,
}

// SAFETY: Win32 HCURSOR handles can be shared across threads and destroyed on drop.
unsafe impl Send for RaiiCursor {}
// SAFETY: Win32 HCURSOR handles can be shared across threads and destroyed on drop.
unsafe impl Sync for RaiiCursor {}

impl Drop for RaiiCursor {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was created by `CreateIconIndirect`.
        crate::win32::ignore(unsafe { DestroyCursor(self.handle) });
    }
}

impl RaiiCursor {
    #[inline]
    pub(crate) fn as_raw_handle(&self) -> HCURSOR {
        self.handle
    }
}

/// Currently selected cursor shape stored in `WindowState`.
#[derive(Debug, Clone)]
pub(crate) enum SelectedCursor {
    Named(CursorIcon),
    Custom(Arc<RaiiCursor>),
}

impl Default for SelectedCursor {
    fn default() -> Self {
        Self::Named(CursorIcon::Default)
    }
}

/// Creates a Win32 `HCURSOR` from a validated RGBA [`CustomCursorSource`].
pub(crate) fn create_custom_cursor(source: &CustomCursorSource) -> io::Result<Arc<RaiiCursor>> {
    let mut bgra = source.rgba().to_vec();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let w = i32::from(source.width());
    let h = i32::from(source.height());

    // SAFETY: standard GDI/User32 bitmap-to-cursor creation with strict cleanup on every error path.
    unsafe {
        let hdc_screen = GetDC(ptr::null_mut());
        if hdc_screen.is_null() {
            return Err(io::Error::last_os_error());
        }
        let hbm_color = CreateCompatibleBitmap(hdc_screen, w, h);
        ReleaseDC(ptr::null_mut(), hdc_screen);
        if hbm_color.is_null() {
            return Err(io::Error::last_os_error());
        }
        if SetBitmapBits(hbm_color, bgra.len() as u32, bgra.as_ptr().cast::<c_void>()) == 0 {
            crate::win32::ignore(DeleteObject(hbm_color));
            return Err(io::Error::last_os_error());
        }

        let mask_stride_bytes = (((w + 15) >> 4) << 1) as usize;
        let mask_bits = vec![0xffu8; mask_stride_bytes * (h as usize)];
        let hbm_mask = CreateBitmap(w, h, 1, 1, mask_bits.as_ptr().cast::<c_void>());
        if hbm_mask.is_null() {
            crate::win32::ignore(DeleteObject(hbm_color));
            return Err(io::Error::last_os_error());
        }

        let icon_info = ICONINFO {
            fIcon: 0,
            xHotspot: u32::from(source.hotspot_x()),
            yHotspot: u32::from(source.hotspot_y()),
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };
        let created = CreateIconIndirect(&icon_info);
        crate::win32::ignore(DeleteObject(hbm_color));
        crate::win32::ignore(DeleteObject(hbm_mask));

        if created.is_null() { return Err(io::Error::last_os_error()); }
        Ok(Arc::new(RaiiCursor { handle: created }))
    }
}
/// Builds a 1-bpp WORD-aligned monochrome AND mask for Win32 `CreateIcon` (MSB-first,
/// `stride = ((width + 15) / 16) * 2` bytes/row; bit = `1` where `alpha == 0`, `0` where opaque).
pub(crate) fn build_icon_and_mask(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let stride = w.div_ceil(16) * 2;
    let mut mask = vec![0u8; stride * h];
    for y in 0..h {
        let row_off = y * stride;
        for x in 0..w {
            let alpha = rgba[(y * w + x) * 4 + 3];
            if alpha == 0 {
                mask[row_off + (x >> 3)] |= 0x80u8 >> (x & 7);
            }
        }
    }
    mask
}
