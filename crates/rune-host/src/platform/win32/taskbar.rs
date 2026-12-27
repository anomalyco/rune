//! The taskbar button's progress, overlay badge and flash (`crate::taskbar`), through the
//! shell's `ITaskbarList3`. The UI thread only compares and hands the state on: a thread of its
//! own (made on the first state that shows something, asleep on its channel in between) makes
//! the shell's object, which loads the shell's taskbar DLLs, draws the badges and makes the
//! calls, which go to Explorer.
//!
//! The badge is an icon drawn here with GDI at the taskbar's small-icon size for the window's
//! scale: a red disc (with the count in white for [`crate::taskbar::AppBadge::Count`], or an
//! unnumbered red disc for [`crate::taskbar::AppBadge::Dot`]), anti-aliased, kept per badge kind
//! and size for the run. A button Explorer makes again (it restarted) announces itself with
//! `TaskbarButtonCreated`; each window's subclass hears it and sends its state again.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use rune_core::com::{ComPtr, co_create};
use rune_core::fx::FxHashMap;
use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
use rune_win32::Win32::UI::Shell::{TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, TBPFLAG};
use rune_win32::Win32::UI::WindowsAndMessaging::HICON;

use super::win_com::ComGuard;
use super::win_com::shell::{CLSID_TASKBAR_LIST, ITaskbarList3};

use crate::window::taskbar_types::{
    BADGE_GLYPH_SUPERSAMPLE, OverlayBadgeKind, Taskbar, TaskbarBadgeStyle, TaskbarIcon,
    TaskbarProgress, center_glyph_coverage, overlay_payload, rasterize_badge_bgra_styled,
    rasterize_overlay_icon_bgra,
};
use winit::platform::windows::WindowExtWindows;
/// Maximum number of cached `(OverlayBadgeKind, TaskbarBadgeStyle, size)` overlay icons before
/// evicting old handles.
const MAX_CACHED_ICONS: usize = 64;

/// Owning wrapper for a Win32 `HICON` allocated via `CreateIconIndirect`, calling `DestroyIcon`
/// deterministically on drop so cached overlay icons never leak USER/GDI handles.
struct OwnedIcon(isize);

impl OwnedIcon {
    fn hicon(&self) -> HICON {
        self.0 as HICON
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is a non-null `HICON` created by `CreateIconIndirect` and owned
            // exclusively by this wrapper; `ITaskbarList3::SetOverlayIcon` copies the icon data
            // synchronously, so destroying the handle once here on eviction or drop is safe.
            unsafe {
                rune_win32::Win32::UI::WindowsAndMessaging::DestroyIcon(self.0 as HICON);
            }
        }
    }
}

/// Bounded per-worker cache of rendered taskbar overlay icons. Dropping or evicting entries runs
/// [`OwnedIcon::drop`] so every created `HICON` is destroyed deterministically.
#[derive(Default)]
struct IconCache {
    icons: FxHashMap<(OverlayBadgeKind, TaskbarBadgeStyle, i32), OwnedIcon>,
}

impl IconCache {
    fn get_or_draw(
        &mut self,
        kind: OverlayBadgeKind,
        style: TaskbarBadgeStyle,
        size: i32,
    ) -> HICON {
        let key = (kind, style, size);
        if let Some(icon) = self.icons.get(&key) {
            return icon.hicon();
        }
        // An icon GDI couldn't make shows no badge, and is tried again the next time it's asked for.
        let Some(icon) = draw_badge(kind, style, size) else {
            return std::ptr::null_mut();
        };
        if self.icons.len() >= MAX_CACHED_ICONS {
            self.icons.clear();
        }
        let handle = icon.hicon();
        self.icons.insert(key, icon);
        handle
    }
}

/// One state for the worker to show: the window, what it showed, what it shows now, and whether
/// `before` resets the taskbar button baseline (new window or `TaskbarButtonCreated`).
struct Job {
    hwnd: isize,
    before: Taskbar,
    state: Taskbar,
    reset: bool,
}

thread_local! {
    /// What each window shows, to skip a call that changes nothing and to send again to a new button.
    static SHOWN: RefCell<FxHashMap<isize, Taskbar>> = RefCell::new(FxHashMap::default());
}

fn worker() -> &'static std::sync::Mutex<Sender<Job>> {
    static WORKER: OnceLock<std::sync::Mutex<Sender<Job>>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (to, from) = channel();
        if let Err(e) = std::thread::Builder::new().name("rune-taskbar".into()).spawn(move || run(from)) { eprintln!("rune: taskbar: {e}"); }
        std::sync::Mutex::new(to)
    })
}

/// Shows `state` on `window`'s taskbar button. Call it on the UI thread.
#[doc(hidden)] pub fn set(window: &winit::window::Window, state: Taskbar) {
    let Some(hwnd) = super::hwnd(window) else { return };
    let key = hwnd as isize;
    let before = SHOWN.with_borrow(|s| match s.get(&key) {
        Some(prev) if prev == &state => None,
        Some(prev) => Some(Some(prev.clone())),
        None if state == Taskbar::default() => None,
        None => Some(None),
    });
    let Some(before) = before else { return };
    let reset = before.is_none();
    if reset {
        struct ShownCleanup(isize);
        impl Drop for ShownCleanup {
            fn drop(&mut self) {
                SHOWN.with(|s| s.try_borrow_mut().map(|mut s| s.remove(&self.0)).ok());
            }
        }
        let cleanup = ShownCleanup(key);
        window.set_win32_taskbar_button_created_hook(Some(Box::new(move |h| {
            let _ = &cleanup;
            if let Some(state) = SHOWN.with(|s| s.try_borrow().ok().and_then(|s| s.get(&h).cloned())) {
                send(Job { hwnd: h, before: Taskbar::default(), state, reset: true });
            }
        })));
    }
    SHOWN.with_borrow_mut(|s| s.insert(key, state.clone()));
    send(Job { hwnd: key, before: before.unwrap_or_default(), state, reset });
}

fn send(job: Job) {
    worker().lock().unwrap_or_else(|e| e.into_inner()).send(job).ok();
}

fn run(from: Receiver<Job>) {
    // Declare apartment guard first so `list` drops before `CoUninitialize`.
    let Ok(_com) = ComGuard::enter_sta() else { return };
    let started = crate::time::now();
    let Some(list) = list() else { return };
    eprintln!("rune: taskbar: the shell's object in {} µs off the UI thread", started.elapsed().as_micros());
    const MAX_BATCH: usize = 64;
    let mut icons = IconCache::default();
    let mut batch: Vec<Job> = Vec::new();
    while let Ok(first) = from.recv() {
        batch.clear();
        batch.push(first);
        for _ in 1..MAX_BATCH {
            let Ok(next) = from.try_recv() else { break };
            if let Some(prev) = batch.iter_mut().find(|j| j.hwnd == next.hwnd) {
                if next.reset || next.before != prev.state {
                    // Explorer restarted (`TaskbarButtonCreated`) or a fresh window baseline
                    // arrived: reset `before` too so every active field is re-applied to the new
                    // button even when `before == prev.state == Taskbar::default()`.
                    prev.before = next.before;
                }
                // Advance to the latest target `state` while preserving `prev.before` on normal
                // incremental transitions.
                prev.state = next.state;
            } else {
                batch.push(next);
            }
        }
        for job in batch.drain(..) {
            apply(&list, &mut icons, job.hwnd as HWND, &job.before, &job.state);
        }
    }
}
/// Maps [`crate::Attention`] to Win32 `FlashWindowEx` `(dwFlags, uCount)` parameters:
/// `Informational` flashes twice (`FLASHW_TRAY`), `Critical` flashes continuously until
/// foreground (`FLASHW_TRAY | FLASHW_TIMERNOFG`), and `None` stops flashing (`FLASHW_STOP`).
#[doc(hidden)] pub const fn flash_params(attention: Option<crate::Attention>) -> (u32, u32) {
    use rune_win32::Win32::UI::WindowsAndMessaging::{FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY};
    match attention {
        Some(crate::Attention::Informational) => (FLASHW_TRAY, 2),
        Some(crate::Attention::Critical) => (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
        None => (FLASHW_STOP, 0),
    }
}

/// Flashes `window`'s taskbar button for `attention` (`Informational` twice leaving it lit until
/// foreground, `Critical` continuously until foreground), or stops flashing (`None`). Nothing
/// flashes while Focus Assist (Do not disturb) holds notifications back, or for a window in front.
#[doc(hidden)] pub fn flash(window: &winit::window::Window, attention: Option<crate::Attention>) {
    use rune_win32::Win32::UI::WindowsAndMessaging::{FLASHWINFO, FlashWindowEx, GetForegroundWindow};
    let Some(hwnd) = super::hwnd(window) else { return };
    let (dw_flags, u_count) = flash_params(attention);
    // SAFETY: plain calls on a live window this thread owns.
    unsafe {
        if attention.is_some() && (GetForegroundWindow() == hwnd || !accepts_notifications()) { return; }
        let info = FLASHWINFO { cbSize: size_of::<FLASHWINFO>() as u32, hwnd, dwFlags: dw_flags, uCount: u_count, dwTimeout: 0 };
        FlashWindowEx(&info);
    }
}

/// Whether the person takes notifications now: not in Focus Assist, a full-screen app, a
/// presentation or the first hour after setup (`SHQueryUserNotificationState`).
fn accepts_notifications() -> bool {
    use rune_win32::Win32::UI::Shell::{QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState};
    let mut state = 0;
    // SAFETY: fills `state`.
    unsafe { SHQueryUserNotificationState(&mut state) >= 0 && state == QUNS_ACCEPTS_NOTIFICATIONS }
}

fn list() -> Option<ComPtr<ITaskbarList3>> {
    // SAFETY: the shell's taskbar object in this thread's apartment, initialised before use as
    // its contract asks.
    unsafe {
        let list: ComPtr<ITaskbarList3> = co_create(&CLSID_TASKBAR_LIST, CLSCTX_INPROC_SERVER).ok()?;
        (list.vtbl().base.base.HrInit)(list.as_raw()).ok().ok()?;
        Some(list)
    }
}

fn apply(
    list: &ComPtr<ITaskbarList3>,
    icons: &mut IconCache,
    hwnd: HWND,
    before: &Taskbar,
    state: &Taskbar,
) {
    // SAFETY: shell calls about a window of this process (gone, they fail harmlessly).
    unsafe {
        if before.progress != state.progress {
            const PROGRESS_TOTAL: u64 = 10_000;
            match state.progress.normalized() {
                TaskbarProgress::Value(v) => {
                    let completed = (f64::from(v) * PROGRESS_TOTAL as f64).round() as u64;
                    let prev_completed = match before.progress.normalized() {
                        TaskbarProgress::Value(prev) => {
                            Some((f64::from(prev) * PROGRESS_TOTAL as f64).round() as u64)
                        }
                        _ => None,
                    };
                    if prev_completed != Some(completed) {
                        let _ = (list.vtbl().SetProgressValue)(
                            list.as_raw(),
                            hwnd,
                            completed,
                            PROGRESS_TOTAL,
                        );
                    }
                    // Keep `TBPF_NORMAL` intact across value-only updates so the bar does not flicker.
                    if prev_completed.is_none() {
                        let _ = (list.vtbl().SetProgressState)(list.as_raw(), hwnd, TBPF_NORMAL);
                    }
                }
                other => {
                    let flag: TBPFLAG = match other {
                        TaskbarProgress::None => TBPF_NOPROGRESS,
                        TaskbarProgress::Busy => TBPF_INDETERMINATE,
                        TaskbarProgress::Paused => TBPF_PAUSED,
                        TaskbarProgress::Error => TBPF_ERROR,
                        TaskbarProgress::Value(_) => TBPF_NORMAL,
                    };
                    // A paused or failed bar shows its value: full.
                    if matches!(other, TaskbarProgress::Paused | TaskbarProgress::Error) {
                        let _ = (list.vtbl().SetProgressValue)(list.as_raw(), hwnd, 1, 1);
                    }
                    let _ = (list.vtbl().SetProgressState)(list.as_raw(), hwnd, flag);
                }
            }
        }
        let overlay_changed = before.overlay_icon != state.overlay_icon
            || (state.overlay_icon.is_none()
                && (before.badge != state.badge
                    || (state.badge.is_some() && before.badge_style != state.badge_style)));
        if overlay_changed {
            let mut custom_icon: Option<OwnedIcon> = None;
            let (icon, description) = if let Some((overlay, desc)) = state.overlay_icon.as_deref() {
                custom_icon = draw_overlay_icon(overlay, overlay_icon_size(hwnd));
                let handle = custom_icon.as_ref().map_or_else(std::ptr::null_mut, OwnedIcon::hicon);
                (handle, desc.as_str())
            } else {
                let (kind, desc) = overlay_payload(state);
                let handle = kind.map_or_else(std::ptr::null_mut, |kind| {
                    badge_icon(icons, hwnd, kind, state.badge_style)
                });
                (handle, desc)
            };
            const EMPTY_WIDE: &[u16] = &[0];
            let wide_buf = (!description.is_empty())
                .then(|| description.encode_utf16().chain([0]).collect::<Vec<u16>>());
            let desc_ptr = wide_buf.as_deref().map_or(EMPTY_WIDE.as_ptr(), <[u16]>::as_ptr);
            let _ = (list.vtbl().SetOverlayIcon)(list.as_raw(), hwnd, icon, desc_ptr);
            drop(custom_icon);
        }
    }
}

/// The taskbar's small-icon size in physical pixels for `hwnd`'s DPI.
fn overlay_icon_size(hwnd: HWND) -> i32 {
    use rune_win32::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use rune_win32::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: reads the window's scale and a system metric.
    unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd).max(96)) }.max(16)
}

/// The overlay icon for `kind` and `style` at the taskbar's small-icon size for `hwnd`'s scale.
fn badge_icon(
    icons: &mut IconCache,
    hwnd: HWND,
    kind: OverlayBadgeKind,
    style: TaskbarBadgeStyle,
) -> HICON {
    icons.get_or_draw(kind, style, overlay_icon_size(hwnd))
}

fn top_down_bgra_info(size: i32) -> rune_win32::Win32::Graphics::Gdi::BITMAPINFO {
    use rune_win32::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER};
    // SAFETY: a plain C struct, all zeroes valid.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: size,
        biHeight: -size,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    info
}

/// Rasterizes `kind`'s glyph label with GDI at [`BADGE_GLYPH_SUPERSAMPLE`]× into an oversized
/// scratch DIB, then centers its actual ink bounding box and downsamples to `size × size`.
///
/// # Safety
/// `dc` must be a valid, non-null memory device context owned by the current thread.
unsafe fn render_badge_coverage(
    dc: rune_win32::Win32::Graphics::Gdi::HDC,
    label: &mut [u16],
    size: i32,
    scale: f32,
) -> Option<Vec<u8>> {
    use rune_win32::Win32::Graphics::Gdi::*;
    let dim = usize::try_from(size).ok()?;
    let disc_px = f64::from(size) * f64::from(scale.clamp(0.0, 1.0));
    if disc_px < 1.0 {
        return Some(vec![0u8; dim.checked_mul(dim)?]);
    }
    let ss = BADGE_GLYPH_SUPERSAMPLE;
    // 1.5× the 2× badge slot leaves generous headroom so Segoe UI's tall cell never clips.
    let src_size = size.checked_mul(3)?;
    let src_dim = usize::try_from(src_size).ok()?;
    let src_n = src_dim.checked_mul(src_dim)?;
    let src_bytes = src_n.checked_mul(4)?;
    let info = top_down_bgra_info(src_size);
    // SAFETY: `dc` is a valid memory DC; the DIB section is zero-initialized and holds `src_bytes`
    // bytes at its non-null pointer; every GDI object created here is deselected and deleted before
    // returning.
    unsafe {
        let mut text_bits = std::ptr::null_mut();
        let text = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut text_bits, std::ptr::null_mut(), 0);
        if text.is_null() || text_bits.is_null() {
            if !text.is_null() {
                DeleteObject(text);
            }
            return None;
        }
        let old = SelectObject(dc, text);
        let factor = if label.len() > 1 { 0.62 } else { 0.78 };
        let height = -((disc_px * ss as f64 * factor).round().max(1.0)) as i32;
        let font = CreateFontW(
            height,
            0,
            0,
            0,
            FW_BOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            DEFAULT_PITCH as u32,
            rune_win32::core::w!("Segoe UI"),
        );
        let old_font = if font.is_null() { std::ptr::null_mut() } else { SelectObject(dc, font) };
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = rune_win32::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: src_size,
            bottom: src_size,
        };
        DrawTextW(
            dc,
            label.as_mut_ptr(),
            label.len() as i32,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
        );
        GdiFlush();
        let raw: Vec<u8> = std::slice::from_raw_parts(text_bits.cast::<u8>(), src_bytes)
            .chunks_exact(4)
            .map(|p| p[1])
            .collect();
        if !font.is_null() {
            SelectObject(dc, old_font);
            DeleteObject(font);
        }
        SelectObject(dc, old);
        DeleteObject(text);
        Some(center_glyph_coverage(&raw, src_dim, dim, ss))
    }
}

/// Allocates a `size × size` 32-bit premultiplied-BGRA `HICON` populated by `fill`.
///
/// # Safety
/// `dc` must be a valid, non-null memory device context owned by the current thread.
unsafe fn create_bgra_icon(
    dc: rune_win32::Win32::Graphics::Gdi::HDC,
    size: i32,
    fill: impl FnOnce(&mut [u8]) -> bool,
) -> Option<OwnedIcon> {
    use rune_win32::Win32::Graphics::Gdi::{CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject};
    use rune_win32::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let dim = usize::try_from(size).ok()?;
    let byte_len = dim.checked_mul(dim)?.checked_mul(4)?;
    let info = top_down_bgra_info(size);
    // SAFETY: `dc` is a valid memory DC; the DIB section holds `byte_len` bytes at `bits`; both
    // temporary bitmaps are deleted after `CreateIconIndirect` copies them.
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            if !color.is_null() {
                DeleteObject(color);
            }
            return None;
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), byte_len);
        if !fill(out) {
            DeleteObject(color);
            return None;
        }
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let icon = CreateIconIndirect(&ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        });
        if !mask.is_null() {
            DeleteObject(mask);
        }
        DeleteObject(color);
        (!icon.is_null()).then(|| OwnedIcon(icon as isize))
    }
}

/// A `size` square icon: the styled disc, plus centered anti-aliased digits for
/// [`OverlayBadgeKind::Count`] (`10` reads `"9+"`) or an unnumbered disc for
/// [`OverlayBadgeKind::Dot`]. None when GDI can't make one (out of GDI objects or memory).
fn draw_badge(kind: OverlayBadgeKind, style: TaskbarBadgeStyle, size: i32) -> Option<OwnedIcon> {
    use rune_win32::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
    if size <= 0 {
        return None;
    }
    let dim = size as usize;
    // SAFETY: creates a thread-local memory DC and deletes it on every exit path.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let coverage = if let Some((mut label_buf, label_len)) = kind.label_utf16() {
            let Some(cov) = render_badge_coverage(dc, &mut label_buf[..label_len], size, style.scale_factor()) else {
                DeleteDC(dc);
                return None;
            };
            Some(cov)
        } else {
            None
        };
        let icon = create_bgra_icon(dc, size, |out| {
            rasterize_badge_bgra_styled(dim, coverage.as_deref(), style, out);
            true
        });
        DeleteDC(dc);
        icon
    }
}

/// A `size` square icon built from a caller-supplied [`TaskbarIcon`]. Returns `None` when `size`
/// is non-positive, `icon` has no valid bitmap, or GDI cannot allocate the icon.
fn draw_overlay_icon(icon: &TaskbarIcon, size: i32) -> Option<OwnedIcon> {
    use rune_win32::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
    if size <= 0 {
        return None;
    }
    let dim = size as usize;
    // SAFETY: creates a thread-local memory DC and deletes it before returning.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return None;
        }
        let created = create_bgra_icon(dc, size, |out| rasterize_overlay_icon_bgra(icon, dim, out));
        DeleteDC(dc);
        created
    }
}

#[cfg(test)]
mod tests {
    use super::{IconCache, MAX_CACHED_ICONS, draw_badge, render_badge_coverage};
    use crate::window::taskbar_types::{OverlayBadgeKind, TaskbarBadgeStyle};

    #[test]
    fn owned_icon_and_cache_reuse_and_evict_deterministically() {
        let style = TaskbarBadgeStyle::default();
        assert!(draw_badge(OverlayBadgeKind::Dot, style, 0).is_none());
        assert!(draw_badge(OverlayBadgeKind::Count(1), style, -1).is_none());

        let dot = draw_badge(OverlayBadgeKind::Dot, style, 16).expect("dot HICON");
        assert!(!dot.hicon().is_null());
        let count = draw_badge(OverlayBadgeKind::Count(3), style, 16).expect("count HICON");
        assert!(!count.hicon().is_null());
        let overflow = draw_badge(OverlayBadgeKind::Count(10), style, 24).expect("9+ HICON");
        assert!(!overflow.hicon().is_null());
        drop(dot);
        drop(count);
        drop(overflow);

        let mut cache = IconCache::default();
        let h_dot = cache.get_or_draw(OverlayBadgeKind::Dot, style, 16);
        assert!(!h_dot.is_null());
        assert_eq!(cache.get_or_draw(OverlayBadgeKind::Dot, style, 16), h_dot);

        let h_count = cache.get_or_draw(OverlayBadgeKind::Count(1), style, 16);
        assert!(!h_count.is_null());
        assert_ne!(h_count, h_dot);
        assert_eq!(cache.icons.len(), 2);

        // Filling past MAX_CACHED_ICONS evicts and drops prior OwnedIcon handles cleanly.
        for size in 17..(17 + MAX_CACHED_ICONS as i32) {
            let h = cache.get_or_draw(OverlayBadgeKind::Dot, style, size);
            assert!(!h.is_null());
        }
        assert!(cache.icons.len() <= MAX_CACHED_ICONS);
        assert_eq!(cache.icons.len(), 2);
    }

    #[test]
    fn rendered_digits_are_centered_across_dpi_scales() {
        use rune_win32::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
        // SAFETY: creates a thread-local memory DC for glyph coverage rendering and deletes it.
        let dc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
        assert!(!dc.is_null());
        for size in [16i32, 20, 24, 32] {
            let dim = size as usize;
            for n in 1..=10u8 {
                let (mut buf, len) = OverlayBadgeKind::Count(n).label_utf16().expect("label");
                // SAFETY: `dc` is a valid non-null memory DC owned by this thread.
                let cov = unsafe { render_badge_coverage(dc, &mut buf[..len], size, 1.0) }
                    .expect("coverage");
                let (mut min_x, mut min_y, mut max_x, mut max_y) = (dim, dim, 0usize, 0usize);
                for (i, &v) in cov.iter().enumerate() {
                    if v >= 16 {
                        min_x = min_x.min(i % dim);
                        min_y = min_y.min(i / dim);
                        max_x = max_x.max(i % dim);
                        max_y = max_y.max(i / dim);
                    }
                }
                assert!(min_x <= max_x, "empty glyph for count={n} size={size}");
                let left = min_x;
                let right = dim - 1 - max_x;
                let top = min_y;
                let bottom = dim - 1 - max_y;
                assert!(
                    left.abs_diff(right) <= 1,
                    "count={n} size={size} off-center horizontally: left={left} right={right}"
                );
                assert!(
                    top.abs_diff(bottom) <= 1,
                    "count={n} size={size} off-center vertically: top={top} bottom={bottom}"
                );
            }
        }
        // SAFETY: `dc` was created above on this thread and has no selected custom objects.
        unsafe {
            DeleteDC(dc);
        }
    }

    #[cfg(feature = "desktop-shell")]
    #[test]
    fn styled_badge_cache_and_custom_overlay_icon() {
        use super::draw_overlay_icon;
        use crate::window::taskbar_types::TaskbarIcon;
        use rune_core::color::Color;

        let mut cache = IconCache::default();
        let default_style = TaskbarBadgeStyle::default();
        let blue_style = TaskbarBadgeStyle::new().fill(Color::srgb(0x0078D4)).scale(0.75);
        let h_default = cache.get_or_draw(OverlayBadgeKind::Dot, default_style, 16);
        let h_blue = cache.get_or_draw(OverlayBadgeKind::Dot, blue_style, 16);
        assert!(!h_default.is_null());
        assert!(!h_blue.is_null());
        assert_ne!(h_default, h_blue);
        assert_eq!(cache.icons.len(), 2);

        let valid = TaskbarIcon::rgba(8, 8, [0x00, 0xAA, 0xFF, 0xFF].repeat(64));
        assert!(draw_overlay_icon(&valid, 16).is_some());
        assert!(draw_overlay_icon(&valid, 0).is_none());

        let invalid = TaskbarIcon::rgba(8, 8, vec![0u8; 4]);
        assert!(draw_overlay_icon(&invalid, 16).is_none());
    }
}
