//! Horizontal LCD subpixel geometry (`SubpixelOrder`), channel swapping for BGR panels, and
//! platform detection (Windows DirectWrite `IDWriteRenderingParams::GetPixelGeometry` /
//! `SPI_GETFONTSMOOTHINGORIENTATION`; Linux/BSD fontconfig `FC_RGBA`, Xft `Xft.rgba`, and
//! freedesktop XSETTINGS `Xft/RGBA`).
//!
//! Rune's GPU (`lcd_mask` in `outline.wgsl`) and CPU (`cpu_boot`) LCD blend paths read three
//! horizontal texels per pixel as `(R, G, B)` channel coverages. Because rasterizers emit spatial
//! left-to-right coverages (`-1/3, 0, +1/3`), BGR panels swap each pixel's outer two texels at
//! rasterize time (`[left, center, right]` -> `[right, center, left]`), leaving `.wgsl` shaders
//! and precompiled bytecode completely unchanged.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use crate::FontSmoothing;
pub use rune_text_types::raster::SubpixelOrder;

/// Per-`TextSystem` subpixel order resolution state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum SubpixelState {
    /// Not yet queried; probes the host lazily when an LCD mode is requested and
    /// `respect_user_smoothing` is true, or yields [`SubpixelOrder::Rgb`] otherwise.
    #[default]
    Auto,
    /// Host- or monitor-detected order (still yields [`SubpixelOrder::Rgb`] while
    /// `respect_user_smoothing` is false).
    Detected(SubpixelOrder),
    /// Caller override via [`crate::TextSystem::set_subpixel_order`]; always honoured.
    Explicit(SubpixelOrder),
}

impl SubpixelState {
    /// Effective subpixel order without performing any OS probe.
    #[inline]
    #[doc(hidden)] pub fn current(self, respect_user: bool) -> SubpixelOrder {
        match self {
            Self::Explicit(order) => order,
            Self::Detected(order) if respect_user => order,
            Self::Auto if respect_user => cached_system_order().unwrap_or(SubpixelOrder::Rgb),
            Self::Auto | Self::Detected(_) => SubpixelOrder::Rgb,
        }
    }

    /// Resolves `Auto` against the host OS when `respect_user` is true.
    #[inline]
    #[doc(hidden)] pub fn resolve(&mut self, respect_user: bool) -> SubpixelOrder {
        match *self {
            Self::Explicit(order) => order,
            Self::Detected(order) if respect_user => order,
            Self::Auto if respect_user => {
                let order = system_order();
                *self = Self::Detected(order);
                order
            }
            Self::Auto | Self::Detected(_) => SubpixelOrder::Rgb,
        }
    }
}

/// Process-wide cached host subpixel order (`0` = unprobed, `1` = RGB, `2` = BGR, `3` = Flat).
static SYSTEM_ORDER: AtomicU8 = AtomicU8::new(0);
/// Process-wide cached Windows system font smoothing (`0` = unprobed, `1` = DirectWrite, `2` = ClearType).
#[cfg(target_os = "windows")]
static SYSTEM_SMOOTHING: AtomicU8 = AtomicU8::new(0);
/// Monotonic generation bumped when the host broadcasts a font-smoothing settings change
/// (Windows `WM_SETTINGCHANGE`).
static SYSTEM_SMOOTHING_GEN: AtomicU64 = AtomicU64::new(0);

/// Returns the cached host subpixel order if already probed, without issuing any OS call.
#[inline]
pub fn cached_system_order() -> Option<SubpixelOrder> {
    SubpixelOrder::from_tag(SYSTEM_ORDER.load(Ordering::Relaxed))
}

/// Returns the host system's default subpixel order, probing once and caching the result.
pub fn system_order() -> SubpixelOrder {
    if let Some(cached) = cached_system_order() {
        return cached;
    }
    refresh_system_order()
}

/// Re-queries the host system's default subpixel order and updates the process-wide cache.
pub fn refresh_system_order() -> SubpixelOrder {
    let order = detect_system();
    SYSTEM_ORDER.store(order.to_tag(), Ordering::Relaxed);
    order
}

/// Returns the concrete [`FontSmoothing`] mode matching the host operating system's current
/// font-smoothing preference.
///
/// On Windows this reads `SPI_GETFONTSMOOTHING` and `SPI_GETFONTSMOOTHINGTYPE` (cached until
/// `WM_SETTINGCHANGE` invalidates it), returning [`FontSmoothing::ClearType`] for
/// `FE_FONTSMOOTHINGCLEARTYPE` and [`FontSmoothing::DirectWrite`] for standard smoothing or when
/// smoothing is disabled. On macOS and in a Mac's browser it returns [`FontSmoothing::On`];
/// elsewhere it returns [`FontSmoothing::WindfoilChromium`].
pub fn system_font_smoothing() -> FontSmoothing {
    #[cfg(target_os = "windows")]
    {
        match SYSTEM_SMOOTHING.load(Ordering::Relaxed) {
            1 => FontSmoothing::DirectWrite,
            2 => FontSmoothing::ClearType,
            _ => refresh_system_font_smoothing(),
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        FontSmoothing::default()
    }
}

/// Re-queries the host system's font-smoothing preference and updates the process-wide cache.
pub fn refresh_system_font_smoothing() -> FontSmoothing {
    #[cfg(target_os = "windows")]
    {
        let mode = match windows_platform::detect_cleartype_enabled() {
            Some(true) => FontSmoothing::ClearType,
            Some(false) | None => FontSmoothing::DirectWrite,
        };
        let tag = if mode == FontSmoothing::ClearType { 2 } else { 1 };
        SYSTEM_SMOOTHING.store(tag, Ordering::Relaxed);
        mode
    }
    #[cfg(not(target_os = "windows"))]
    {
        FontSmoothing::default()
    }
}

/// Invalidates cached host font-smoothing and subpixel-order state and bumps the change
/// generation (called on Windows `WM_SETTINGCHANGE`).
#[inline]
pub fn notify_system_font_smoothing_change() {
    SYSTEM_ORDER.store(0, Ordering::Relaxed);
    #[cfg(target_os = "windows")]
    SYSTEM_SMOOTHING.store(0, Ordering::Relaxed);
    SYSTEM_SMOOTHING_GEN.fetch_add(1, Ordering::Release);
}

/// Current host font-smoothing change generation.
#[inline]
pub fn system_font_smoothing_gen() -> u64 {
    SYSTEM_SMOOTHING_GEN.load(Ordering::Acquire)
}

/// Swaps the red and blue subpixel coverages (`[r, g, b]` <-> `[b, g, r]`) of every 3-texel
/// horizontal LCD pixel in `mask`, leaving the center green coverage untouched.
///
/// Any trailing 1- or 2-byte remainder (if `mask.len()` is not a multiple of 3) is left unchanged.
#[inline]
pub fn swap_lcd_bgr(mask: &mut [u8]) {
    for px in mask.as_chunks_mut::<3>().0 {
        px.swap(0, 2);
    }
}

/// Windows `DWRITE_PIXEL_GEOMETRY` values (`FLAT = 0`, `RGB = 1`, `BGR = 2`).
pub const DWRITE_GEOMETRY_FLAT: i32 = 0;
pub const DWRITE_GEOMETRY_RGB: i32 = 1;
pub const DWRITE_GEOMETRY_BGR: i32 = 2;

/// Maps a Windows `DWRITE_PIXEL_GEOMETRY` raw integer to [`SubpixelOrder`].
/// Unknown values conservatively map to [`SubpixelOrder::Flat`] (grayscale AA).
#[inline]
pub const fn from_dwrite_pixel_geometry(geometry: i32) -> SubpixelOrder {
    match geometry {
        DWRITE_GEOMETRY_RGB => SubpixelOrder::Rgb,
        DWRITE_GEOMETRY_BGR => SubpixelOrder::Bgr,
        _ => SubpixelOrder::Flat,
    }
}

/// Windows `FE_FONTSMOOTHINGORIENTATION*` constants returned by `SPI_GETFONTSMOOTHINGORIENTATION`.
pub const WINDOWS_ORIENTATION_BGR: u32 = 0;
pub const WINDOWS_ORIENTATION_RGB: u32 = 1;
/// Windows `FE_FONTSMOOTHINGCLEARTYPE` returned by `SPI_GETFONTSMOOTHINGTYPE`.
pub const WINDOWS_SMOOTHING_CLEARTYPE: u32 = 2;

/// Maps a Windows `SPI_GETFONTSMOOTHINGORIENTATION` value to [`SubpixelOrder`].
#[inline]
pub const fn from_windows_orientation(orientation: u32) -> Option<SubpixelOrder> {
    match orientation {
        WINDOWS_ORIENTATION_BGR => Some(SubpixelOrder::Bgr),
        WINDOWS_ORIENTATION_RGB => Some(SubpixelOrder::Rgb),
        _ => None,
    }
}

/// Maps Windows `SPI_GETFONTSMOOTHING` and `SPI_GETFONTSMOOTHINGTYPE` results to the concrete
/// [`FontSmoothing`] mode chosen by [`FontSmoothing::System`].
#[inline]
pub const fn from_windows_font_smoothing(enabled: bool, smoothing_type: u32) -> FontSmoothing {
    if enabled && smoothing_type == WINDOWS_SMOOTHING_CLEARTYPE {
        FontSmoothing::ClearType
    } else {
        FontSmoothing::DirectWrite
    }
}

/// Maps Windows `SPI_GETFONTSMOOTHING`, `SPI_GETFONTSMOOTHINGTYPE`, and
/// `SPI_GETFONTSMOOTHINGORIENTATION` results to [`SubpixelOrder`].
#[inline]
pub const fn from_windows_smoothing(enabled: bool, smoothing_type: u32, orientation: u32) -> SubpixelOrder {
    if !enabled || smoothing_type != WINDOWS_SMOOTHING_CLEARTYPE {
        return SubpixelOrder::Flat;
    }
    match from_windows_orientation(orientation) {
        Some(order) => order,
        None => SubpixelOrder::Rgb,
    }
}

/// Fontconfig `FC_RGBA_*` constants from `<fontconfig/fontconfig.h>`.
pub const FC_RGBA_UNKNOWN: i32 = 0;
pub const FC_RGBA_RGB: i32 = 1;
pub const FC_RGBA_BGR: i32 = 2;
pub const FC_RGBA_VRGB: i32 = 3;
pub const FC_RGBA_VBGR: i32 = 4;
pub const FC_RGBA_NONE: i32 = 5;

/// Maps a Fontconfig `FC_RGBA` integer to [`SubpixelOrder`].
/// Vertical stripe modes (`vrgb`, `vbgr`) and `none` map to [`SubpixelOrder::Flat`];
/// `unknown` (`0`) and unrecognised integers return `None`.
#[inline]
pub const fn from_fontconfig_rgba(fc_rgba: i32) -> Option<SubpixelOrder> {
    match fc_rgba {
        FC_RGBA_RGB => Some(SubpixelOrder::Rgb),
        FC_RGBA_BGR => Some(SubpixelOrder::Bgr),
        FC_RGBA_VRGB | FC_RGBA_VBGR | FC_RGBA_NONE => Some(SubpixelOrder::Flat),
        _ => None,
    }
}

/// Parses a Fontconfig / Xft / XSettings / GNOME subpixel order token
/// (`"rgb"`, `"bgr"`, `"vrgb"`, `"vbgr"`, `"none"`, case-insensitive).
/// Returns `None` for `"unknown"`, empty strings, or unrecognised values.
pub fn parse_rgba_name(value: &str) -> Option<SubpixelOrder> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("rgb") {
        Some(SubpixelOrder::Rgb)
    } else if trimmed.eq_ignore_ascii_case("bgr") {
        Some(SubpixelOrder::Bgr)
    } else if trimmed.eq_ignore_ascii_case("vrgb")
        || trimmed.eq_ignore_ascii_case("vbgr")
        || trimmed.eq_ignore_ascii_case("none")
    {
        Some(SubpixelOrder::Flat)
    } else {
        None
    }
}

/// Parses `Xft.rgba: <value>` from an X11 `RESOURCE_MANAGER` database string.
/// When multiple valid entries appear, the last one wins (matching Xrm precedence).
pub fn parse_xft_rgba(resources: &str) -> Option<SubpixelOrder> {
    resources
        .lines()
        .rev()
        .find_map(|line| {
            let line = line.trim_start();
            let rest = line.strip_prefix("Xft.rgba:")?;
            parse_rgba_name(rest)
        })
}

/// Parses `Xft/RGBA` (string setting) from a raw freedesktop `_XSETTINGS_SETTINGS` property blob
/// (spec v0.5, little- or big-endian). Returns `None` on missing key or malformed input.
pub fn parse_xsettings_rgba(bytes: &[u8]) -> Option<SubpixelOrder> {
    if bytes.len() < 12 {
        return None;
    }
    let little = match bytes[0] {
        b'l' => true,
        b'B' => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
        Some(if little { u16::from_le_bytes(s) } else { u16::from_be_bytes(s) })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
        Some(if little { u32::from_le_bytes(s) } else { u32::from_be_bytes(s) })
    };
    let pad4 = |n: usize| -> Option<usize> {
        let rem = n & 3;
        if rem == 0 { Some(n) } else { n.checked_add(4 - rem) }
    };

    let n_settings = read_u32(8)? as usize;
    let mut off = 12usize;
    // Minimum record size is 12 bytes (header 4 + last-change-serial 4 + int value 4).
    let max_records = (bytes.len() - off) / 12;
    let count = n_settings.min(max_records);

    for _ in 0..count {
        let kind = *bytes.get(off)?;
        let name_len = usize::from(read_u16(off.checked_add(2)?)?);
        let name_start = off.checked_add(4)?;
        let name_end = name_start.checked_add(name_len)?;
        let name = bytes.get(name_start..name_end)?;
        // After the 4-byte record header + padded name comes 4-byte last-change-serial.
        let serial_off = name_start.checked_add(pad4(name_len)?)?;
        let val_off = serial_off.checked_add(4)?;
        match kind {
            // XSettingsTypeInteger: 4 bytes.
            0 => {
                off = val_off.checked_add(4)?;
                if off > bytes.len() {
                    return None;
                }
            }
            // XSettingsTypeString: u32 len + bytes padded to 4.
            1 => {
                let val_len = read_u32(val_off)? as usize;
                let str_start = val_off.checked_add(4)?;
                let str_end = str_start.checked_add(val_len)?;
                let raw = bytes.get(str_start..str_end)?;
                if name == b"Xft/RGBA"
                    && let Ok(text) = std::str::from_utf8(raw)
                {
                    return parse_rgba_name(text);
                }
                off = str_start.checked_add(pad4(val_len)?)?;
                if off > bytes.len() {
                    return None;
                }
            }
            // XSettingsTypeColor: four u16 channels (8 bytes).
            2 => {
                off = val_off.checked_add(8)?;
                if off > bytes.len() {
                    return None;
                }
            }
            _ => return None,
        }
    }
    None
}

/// Queries the host OS's default display subpixel order without mutating the process cache.
pub fn detect_system() -> SubpixelOrder {
    #[cfg(target_os = "windows")]
    {
        windows_platform::detect_default()
    }
    #[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android"), not(target_feature = "crt-static")))]
    {
        unix_platform::detect_fontconfig().unwrap_or(SubpixelOrder::Rgb)
    }
    #[cfg(not(any(
        target_os = "windows",
        all(unix, not(target_vendor = "apple"), not(target_os = "android"), not(target_feature = "crt-static"))
    )))]
    {
        SubpixelOrder::Rgb
    }
}

/// Windows: queries ClearType pixel geometry for a specific `HMONITOR` via DirectWrite's
/// `IDWriteFactory::CreateMonitorRenderingParams`. Falls back to the system default if the
/// monitor query fails.
#[cfg(target_os = "windows")]
pub fn detect_windows_monitor(hmonitor: isize) -> Option<SubpixelOrder> {
    windows_platform::detect_monitor(hmonitor)
}

#[cfg(target_os = "windows")]
mod windows_platform {
    use super::*;
    use crate::dwrite_com::{
        DWRITE_FACTORY_TYPE_SHARED, IDWriteFactory, IDWriteRenderingParams, create_factory,
    };
    use rune_core::com::ComPtr;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        SPI_GETFONTSMOOTHING, SPI_GETFONTSMOOTHINGORIENTATION, SPI_GETFONTSMOOTHINGTYPE,
        SystemParametersInfoW,
    };

    /// Queries `SPI_GETFONTSMOOTHING` and `SPI_GETFONTSMOOTHINGTYPE` to determine whether the
    /// user has ClearType enabled. Returns `None` if `SystemParametersInfoW` fails.
    pub(super) fn detect_cleartype_enabled() -> Option<bool> {
        let mut enabled: i32 = 0;
        let mut smoothing_type: u32 = 0;
        // SAFETY: each output pointer refers to an aligned stack local of the exact size expected
        // by `SystemParametersInfoW` for its `SPI_GETFONTSMOOTHING*` action.
        unsafe {
            if SystemParametersInfoW(SPI_GETFONTSMOOTHING, 0, (&raw mut enabled).cast(), 0) == 0 {
                return None;
            }
            if enabled == 0 {
                return Some(false);
            }
            if SystemParametersInfoW(SPI_GETFONTSMOOTHINGTYPE, 0, (&raw mut smoothing_type).cast(), 0) == 0 {
                return None;
            }
        }
        Some(from_windows_font_smoothing(true, smoothing_type) == FontSmoothing::ClearType)
    }

    #[doc(hidden)] pub fn detect_default() -> SubpixelOrder {
        if detect_cleartype_enabled() == Some(false) {
            return SubpixelOrder::Flat;
        }
        let dwrite = create_factory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).and_then(|factory| {
            let mut raw = std::ptr::null_mut();
            // SAFETY: `factory` is a live `IDWriteFactory`; `CreateRenderingParams` writes an owned ref.
            let hr = unsafe { (factory.vtbl().CreateRenderingParams)(factory.as_raw(), &mut raw) };
            // SAFETY: `CreateRenderingParams` succeeded and transferred one owned reference.
            let params = hr.is_ok().then(|| unsafe { ComPtr::<IDWriteRenderingParams>::from_raw(raw) }).flatten()?;
            // SAFETY: `GetPixelGeometry` is a read-only COM method returning an `i32` enum.
            Some(from_dwrite_pixel_geometry(unsafe { (params.vtbl().GetPixelGeometry)(params.as_raw()) }))
        });
        if let Some(order) = dwrite {
            return order;
        }
        detect_spi().unwrap_or(SubpixelOrder::Rgb)
    }

    #[doc(hidden)] pub fn detect_monitor(hmonitor: isize) -> Option<SubpixelOrder> {
        if hmonitor == 0 {
            return None;
        }
        if detect_cleartype_enabled() == Some(false) {
            return Some(SubpixelOrder::Flat);
        }
        let hm = std::ptr::with_exposed_provenance_mut::<std::ffi::c_void>(hmonitor as usize);
        let factory = create_factory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)?;
        let mut raw = std::ptr::null_mut();
        // SAFETY: `hm` is a non-null monitor handle supplied by `MonitorFromWindow`; DirectWrite
        // returns an error `HRESULT` if the handle is invalid instead of dereferencing it.
        let hr = unsafe { (factory.vtbl().CreateMonitorRenderingParams)(factory.as_raw(), hm, &mut raw) };
        // SAFETY: `CreateMonitorRenderingParams` succeeded and transferred one owned reference.
        let params = hr.is_ok().then(|| unsafe { ComPtr::<IDWriteRenderingParams>::from_raw(raw) }).flatten()?;
        // SAFETY: `GetPixelGeometry` is a read-only COM method returning an `i32` enum.
        Some(from_dwrite_pixel_geometry(unsafe { (params.vtbl().GetPixelGeometry)(params.as_raw()) }))
    }

    fn detect_spi() -> Option<SubpixelOrder> {
        let mut enabled: i32 = 0;
        let mut smoothing_type: u32 = 0;
        let mut orientation: u32 = WINDOWS_ORIENTATION_RGB;
        // SAFETY: each output pointer refers to an aligned stack local of the exact size expected
        // by `SystemParametersInfoW` for its `SPI_GETFONTSMOOTHING*` action.
        unsafe {
            if SystemParametersInfoW(SPI_GETFONTSMOOTHING, 0, (&raw mut enabled).cast(), 0) == 0 {
                return None;
            }
            if enabled == 0 {
                return Some(SubpixelOrder::Flat);
            }
            if SystemParametersInfoW(SPI_GETFONTSMOOTHINGTYPE, 0, (&raw mut smoothing_type).cast(), 0) == 0 {
                return None;
            }
            if SystemParametersInfoW(SPI_GETFONTSMOOTHINGORIENTATION, 0, (&raw mut orientation).cast(), 0) == 0 {
                return None;
            }
        }
        Some(from_windows_smoothing(enabled != 0, smoothing_type, orientation))
    }
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android"), not(target_feature = "crt-static")))]
mod unix_platform {
    use super::*;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    const FC_MATCH_PATTERN: c_int = 0;
    const FC_MATCH_FONT: c_int = 1;
    const FC_RESULT_MATCH: c_int = 0;

    type FcPatternCreateFn = unsafe extern "C" fn() -> *mut c_void;
    type FcConfigSubstituteFn = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int;
    type FcDefaultSubstituteFn = unsafe extern "C" fn(*mut c_void);
    type FcPatternGetIntegerFn =
        unsafe extern "C" fn(*const c_void, *const c_char, c_int, *mut c_int) -> c_int;
    type FcPatternDestroyFn = unsafe extern "C" fn(*mut c_void);

    struct FcLib {
        pattern_create: FcPatternCreateFn,
        config_substitute: FcConfigSubstituteFn,
        default_substitute: FcDefaultSubstituteFn,
        pattern_get_integer: FcPatternGetIntegerFn,
        pattern_destroy: FcPatternDestroyFn,
    }

    fn fontconfig() -> Option<&'static FcLib> {
        static FC: OnceLock<Option<FcLib>> = OnceLock::new();
        FC.get_or_init(|| {
            // SAFETY: sonames are static NUL-terminated C strings. The handle stays open for the
            // lifetime of the process because fontconfig keeps internal global state and Rune's font collection
            // already loads the same shared library.
            let handle = unsafe {
                let h = libc::dlopen(c"libfontconfig.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if h.is_null() {
                    libc::dlopen(c"libfontconfig.so".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL)
                } else {
                    h
                }
            };
            if handle.is_null() {
                return None;
            }
            let sym = |name: &CStr| -> Option<*mut c_void> {
                // SAFETY: `handle` is a non-null `dlopen` handle and `name` is NUL-terminated.
                let ptr = unsafe { libc::dlsym(handle, name.as_ptr()) };
                (!ptr.is_null()).then_some(ptr)
            };
            let p_create = sym(c"FcPatternCreate")?;
            let p_sub = sym(c"FcConfigSubstitute")?;
            let p_def = sym(c"FcDefaultSubstitute")?;
            let p_get = sym(c"FcPatternGetInteger")?;
            let p_destroy = sym(c"FcPatternDestroy")?;
            // SAFETY: each symbol name matches libfontconfig's stable C ABI signature.
            unsafe {
                Some(FcLib {
                    pattern_create: std::mem::transmute::<*mut c_void, FcPatternCreateFn>(p_create),
                    config_substitute: std::mem::transmute::<*mut c_void, FcConfigSubstituteFn>(p_sub),
                    default_substitute: std::mem::transmute::<*mut c_void, FcDefaultSubstituteFn>(p_def),
                    pattern_get_integer: std::mem::transmute::<*mut c_void, FcPatternGetIntegerFn>(p_get),
                    pattern_destroy: std::mem::transmute::<*mut c_void, FcPatternDestroyFn>(p_destroy),
                })
            }
        })
        .as_ref()
    }

    #[doc(hidden)] pub fn detect_fontconfig() -> Option<SubpixelOrder> {
        let fc = fontconfig()?;
        // SAFETY: `pat` is freshly allocated by `FcPatternCreate` and always freed with
        // `FcPatternDestroy` before returning; passing NULL config selects fontconfig's current
        // global configuration per its documented contract.
        unsafe {
            let pat = (fc.pattern_create)();
            if pat.is_null() {
                return None;
            }
            let _ok_pat = (fc.config_substitute)(null_mut(), pat, FC_MATCH_PATTERN);
            (fc.default_substitute)(pat);
            let _ok_font = (fc.config_substitute)(null_mut(), pat, FC_MATCH_FONT);
            let mut rgba: c_int = FC_RGBA_UNKNOWN;
            let status = (fc.pattern_get_integer)(pat, c"rgba".as_ptr(), 0, &raw mut rgba);
            (fc.pattern_destroy)(pat);
            if status == FC_RESULT_MATCH {
                from_fontconfig_rgba(rgba)
            } else {
                None
            }
        }
    }
}
