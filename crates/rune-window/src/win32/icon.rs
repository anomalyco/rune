//! Win32 HICON and custom RGBA HCURSOR RAII wrappers.

use std::ffi::c_void;
use std::io;
use std::mem;
use std::ptr;
use std::sync::Arc;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleBitmap,
    CreateDIBSection, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW, HBITMAP, HDC,
    ReleaseDC, SetBitmapBits,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateIcon, CreateIconIndirect, DestroyCursor, DestroyIcon, GetIconInfo, HCURSOR, HICON,
    ICON_BIG, ICON_SMALL, ICONINFO, IMAGE_ICON, LR_DEFAULTSIZE, LoadImageW, SendMessageW,
    WM_SETICON,
};
use rune_win32::core::PCWSTR;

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

/// Owned GDI bitmap handle released via `DeleteObject` on drop.
struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned GDI bitmap handle not used after this guard drops.
            crate::win32::ignore(unsafe { DeleteObject(self.0) });
        }
    }
}

/// Borrowed screen device context released via `ReleaseDC(null, dc)` on drop.
struct ScreenDc(HDC);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` was returned by `GetDC(null)` and is released once on drop.
            crate::win32::ignore(unsafe { ReleaseDC(ptr::null_mut(), self.0) });
        }
    }
}

/// Creates a 32-bpp top-down BGRA `HCURSOR` with a matching 1-bpp AND mask (`AND = 0` where
/// `alpha > 0`, `AND = 1` where `alpha == 0`) via `CreateDIBSection` and `CreateIconIndirect`.
pub(super) fn create_bgra_hcursor(
    bgra: &[u8],
    width: u32,
    height: u32,
    hot_x: u32,
    hot_y: u32,
) -> io::Result<Arc<RaiiCursor>> {
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid BGRA cursor dimensions"));
    }
    let expected = (width as usize) * (height as usize) * 4;
    if bgra.len() != expected {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "BGRA cursor buffer size mismatch"));
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: `bmi` is a valid 32-bpp top-down `BI_RGB` descriptor and `&mut bits` receives the
    // DIB backing pointer; `OwnedBitmap` frees any non-null handle on exit.
    let hbm_color = OwnedBitmap(unsafe {
        CreateDIBSection(ptr::null_mut(), &bmi, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0)
    });
    if hbm_color.0.is_null() || bits.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreateDIBSection` allocated `expected` bytes and `bgra.len() == expected`.
    unsafe { ptr::copy_nonoverlapping(bgra.as_ptr(), bits.cast::<u8>(), expected) };

    let and_mask = build_icon_and_mask(bgra, width, height);
    // SAFETY: `and_mask` is 1-bpp WORD-aligned and covers `width * height` pixels.
    let hbm_mask = OwnedBitmap(unsafe {
        CreateBitmap(width as i32, height as i32, 1, 1, and_mask.as_ptr().cast::<c_void>())
    });
    if hbm_mask.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let icon_info = ICONINFO {
        fIcon: 0,
        xHotspot: hot_x.min(width - 1),
        yHotspot: hot_y.min(height - 1),
        hbmMask: hbm_mask.0,
        hbmColor: hbm_color.0,
    };
    // SAFETY: `hbmMask` and `hbmColor` stay alive for the duration of `CreateIconIndirect`, which
    // copies both bitmaps before `OwnedBitmap` deletes them.
    let created = unsafe { CreateIconIndirect(&icon_info) };
    if created.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(Arc::new(RaiiCursor { handle: created }))
}

/// Companion XOR or color plane read from a Win32 cursor for pure-XOR detection.
#[derive(Clone, Copy)]
pub(super) enum XorPlane<'a> {
    Mono { data: &'a [u8], stride: usize },
    Bgra32 { data: &'a [u8] },
}

/// Detects whether a Win32 cursor is strictly pure-XOR (`AND == 1` everywhere, zero alpha in any
/// color plane, and at least one non-zero XOR pixel), nearest-neighbor scales its core mask to
/// `target` when dimensions differ, and synthesizes a premultiplied 32-bpp BGRA replacement with
/// a 1-pixel 8-connected contrasting halo for the active `dark` theme.
///
/// Returns `None` for any cursor containing an opaque pixel (`AND == 0`) or non-zero alpha so
/// custom, black, inverted, and accessibility cursor schemes stay untouched.
pub(super) fn synthesize_outlined_from_pure_xor(
    width: u32,
    height: u32,
    and_mask: &[u8],
    and_stride: usize,
    xor_or_color: XorPlane<'_>,
    target: (u32, u32),
    dark: bool,
) -> Option<Vec<u8>> {
    let (tw_u32, th_u32) = target;
    if width == 0
        || height == 0
        || width > 512
        || height > 512
        || tw_u32 == 0
        || th_u32 == 0
        || tw_u32 > 512
        || th_u32 > 512
    {
        return None;
    }
    let (w, h) = (width as usize, height as usize);
    let min_stride = w.div_ceil(32) * 4;
    if and_stride < min_stride
        || and_stride % 4 != 0
        || and_mask.len() < and_stride.checked_mul(h)?
    {
        return None;
    }
    match xor_or_color {
        XorPlane::Mono { data, stride } => {
            if stride < min_stride || stride % 4 != 0 || data.len() < stride.checked_mul(h)? {
                return None;
            }
        }
        XorPlane::Bgra32 { data } => {
            if data.len() != w * h * 4 {
                return None;
            }
        }
    }

    let mut core = vec![false; w * h];
    let mut has_core = false;
    for y in 0..h {
        let and_row = y * and_stride;
        for x in 0..w {
            let and_bit = (and_mask[and_row + (x >> 3)] >> (7 - (x & 7))) & 1;
            if and_bit == 0 {
                return None;
            }
            let is_xor = match xor_or_color {
                XorPlane::Mono { data, stride } => {
                    ((data[y * stride + (x >> 3)] >> (7 - (x & 7))) & 1) != 0
                }
                XorPlane::Bgra32 { data } => {
                    let off = (y * w + x) * 4;
                    if data[off + 3] != 0 {
                        return None;
                    }
                    (data[off] | data[off + 1] | data[off + 2]) != 0
                }
            };
            if is_xor {
                core[y * w + x] = true;
                has_core = true;
            }
        }
    }
    if !has_core {
        return None;
    }
    let (tw, th) = (tw_u32 as usize, th_u32 as usize);
    let core = if (w, h) == (tw, th) {
        core
    } else {
        let mut scaled = vec![false; tw * th];
        let mut any_scaled = false;
        for y in 0..th {
            let sy = (y * h) / th;
            for x in 0..tw {
                let sx = (x * w) / tw;
                if core[sy * w + sx] {
                    scaled[y * tw + x] = true;
                    any_scaled = true;
                }
            }
        }
        if !any_scaled {
            return None;
        }
        scaled
    };

    let (core_px, halo_px) = if dark {
        ([255u8, 255, 255, 255], [0u8, 0, 0, 216])
    } else {
        ([0u8, 0, 0, 255], [216u8, 216, 216, 216])
    };
    let mut out = vec![0u8; tw * th * 4];
    for y in 0..th {
        let y0 = y.saturating_sub(1);
        let y1 = (y + 1).min(th - 1);
        for x in 0..tw {
            let idx = y * tw + x;
            let off = idx * 4;
            if core[idx] {
                out[off..off + 4].copy_from_slice(&core_px);
                continue;
            }
            let x0 = x.saturating_sub(1);
            let x1 = (x + 1).min(tw - 1);
            let mut has_neighbor = false;
            'nbr: for ny in y0..=y1 {
                for nx in x0..=x1 {
                    if core[ny * tw + nx] {
                        has_neighbor = true;
                        break 'nbr;
                    }
                }
            }
            if has_neighbor {
                out[off..off + 4].copy_from_slice(&halo_px);
            }
        }
    }
    Some(out)
}

/// Inspects a borrowed shared stock `HCURSOR` (never destroying it) and, if it is a pure-XOR
/// cursor, returns an owned 32-bpp BGRA replacement that avoids Windows 11 WDDM MPO hardware
/// cursor inversion artifacts.
pub(super) fn materialize_non_xor_stock_cursor(
    hcursor: HCURSOR,
    dark: bool,
    target: (u32, u32),
) -> Option<Arc<RaiiCursor>> {
    let (tw, th) = target;
    if hcursor.is_null() || tw == 0 || th == 0 || tw > 512 || th > 512 {
        return None;
    }
    let mut info = ICONINFO::default();
    // SAFETY: `hcursor` is a live borrowed cursor handle and `&mut info` is writable.
    if unsafe { GetIconInfo(hcursor, &mut info) } == 0 {
        return None;
    }
    let hbm_mask = OwnedBitmap(info.hbmMask);
    let hbm_color = OwnedBitmap(info.hbmColor);
    if hbm_mask.0.is_null() {
        return None;
    }

    let mut mask_bm = BITMAP::default();
    // SAFETY: `hbm_mask.0` is a live `HBITMAP` and `&raw mut mask_bm` holds `size_of::<BITMAP>()`
    // writable bytes.
    let got = unsafe {
        GetObjectW(
            hbm_mask.0,
            mem::size_of::<BITMAP>() as i32,
            (&raw mut mask_bm).cast::<c_void>(),
        )
    };
    if got == 0 || mask_bm.bmWidth <= 0 || mask_bm.bmHeight <= 0 {
        return None;
    }
    let w = mask_bm.bmWidth as usize;
    let mask_h = mask_bm.bmHeight as usize;
    let h = if hbm_color.0.is_null() {
        if mask_h % 2 != 0 {
            return None;
        }
        mask_h / 2
    } else {
        mask_h
    };
    if h == 0 || w > 512 || h > 512 {
        return None;
    }

    // SAFETY: `GetDC(null)` returns a screen DC released by `ScreenDc` on drop.
    let hdc = ScreenDc(unsafe { GetDC(ptr::null_mut()) });
    if hdc.0.is_null() {
        return None;
    }

    // `GetDIBits` writes two `RGBQUAD` palette entries for 1-bpp monochrome queries, exceeding
    // `BITMAPINFO`'s single-entry `bmiColors` array by 4 bytes without this trailing pair.
    #[repr(C)]
    struct BitmapInfo1Bpp {
        header: BITMAPINFOHEADER,
        _colors: [u32; 2],
    }
    let mut mask_bmi = BitmapInfo1Bpp {
        header: BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(mask_h as i32),
            biPlanes: 1,
            biBitCount: 1,
            biCompression: BI_RGB,
            ..Default::default()
        },
        _colors: [0; 2],
    };
    let and_stride = w.div_ceil(32) * 4;
    let mut mask_bytes = vec![0u8; and_stride * mask_h];
    // SAFETY: `hdc.0` and `hbm_mask.0` are live; `mask_bytes` holds `mask_h` DWORD-aligned 1-bpp
    // rows and `BitmapInfo1Bpp` provides the 2-entry color table `GetDIBits` populates.
    let mask_rows = unsafe {
        GetDIBits(
            hdc.0,
            hbm_mask.0,
            0,
            mask_h as u32,
            mask_bytes.as_mut_ptr().cast::<c_void>(),
            (&raw mut mask_bmi).cast::<BITMAPINFO>(),
            DIB_RGB_COLORS,
        )
    };
    if mask_rows == 0 {
        return None;
    }

    let bgra = if hbm_color.0.is_null() {
        let (and_mask, xor_mask) = mask_bytes.split_at(and_stride * h);
        synthesize_outlined_from_pure_xor(
            w as u32,
            h as u32,
            and_mask,
            and_stride,
            XorPlane::Mono { data: xor_mask, stride: and_stride },
            target,
            dark,
        )?
    } else {
        let mut color_bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut color_bytes = vec![0u8; w * h * 4];
        // SAFETY: `hdc.0` and `hbm_color.0` are live; `color_bytes` holds `w * h * 4` bytes for
        // the 32-bpp top-down `BI_RGB` query in `color_bmi`.
        let color_rows = unsafe {
            GetDIBits(
                hdc.0,
                hbm_color.0,
                0,
                h as u32,
                color_bytes.as_mut_ptr().cast::<c_void>(),
                &mut color_bmi,
                DIB_RGB_COLORS,
            )
        };
        if color_rows == 0 {
            return None;
        }
        synthesize_outlined_from_pure_xor(
            w as u32,
            h as u32,
            &mask_bytes,
            and_stride,
            XorPlane::Bgra32 { data: &color_bytes },
            target,
            dark,
        )?
    };
    drop(hdc);
    let hot_x =
        ((u64::from(info.xHotspot) * u64::from(tw)) / (w as u64)).min(u64::from(tw - 1)) as u32;
    let hot_y =
        ((u64::from(info.yHotspot) * u64::from(th)) / (h as u64)).min(u64::from(th - 1)) as u32;
    create_bgra_hcursor(&bgra, tw, th, hot_x, hot_y).ok()
}
