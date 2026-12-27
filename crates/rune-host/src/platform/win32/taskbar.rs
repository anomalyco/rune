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
    OverlayBadgeKind, Taskbar, TaskbarProgress, overlay_payload, rasterize_badge_bgra,
};
use winit::platform::windows::WindowExtWindows;
/// Maximum number of cached `(OverlayBadgeKind, size)` overlay icons before evicting old handles.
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
    icons: FxHashMap<(OverlayBadgeKind, i32), OwnedIcon>,
}

impl IconCache {
    fn get_or_draw(&mut self, kind: OverlayBadgeKind, size: i32) -> HICON {
        if let Some(icon) = self.icons.get(&(kind, size)) {
            return icon.hicon();
        }
        // An icon GDI couldn't make shows no badge, and is tried again the next time it's asked for.
        let Some(icon) = draw_badge(kind, size) else {
            return std::ptr::null_mut();
        };
        if self.icons.len() >= MAX_CACHED_ICONS {
            self.icons.clear();
        }
        let handle = icon.hicon();
        self.icons.insert((kind, size), icon);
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
        if before.badge != state.badge {
            let (kind, description) = overlay_payload(state);
            let icon = kind.map_or_else(std::ptr::null_mut, |kind| badge_icon(icons, hwnd, kind));
            const EMPTY_WIDE: &[u16] = &[0];
            let wide_buf = (!description.is_empty())
                .then(|| description.encode_utf16().chain([0]).collect::<Vec<u16>>());
            let desc_ptr = wide_buf.as_deref().map_or(EMPTY_WIDE.as_ptr(), <[u16]>::as_ptr);
            let _ = (list.vtbl().SetOverlayIcon)(list.as_raw(), hwnd, icon, desc_ptr);
        }
    }
}

/// The overlay icon for `kind` at the taskbar's small-icon size for `hwnd`'s scale.
fn badge_icon(icons: &mut IconCache, hwnd: HWND, kind: OverlayBadgeKind) -> HICON {
    use rune_win32::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use rune_win32::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: reads the window's scale and a system metric.
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd).max(96)) }.max(16);
    icons.get_or_draw(kind, size)
}

/// A `size` square icon: the red disc, plus white anti-aliased digits for [`OverlayBadgeKind::Count`]
/// (`10` reads `"9+"`) or an unnumbered red disc for [`OverlayBadgeKind::Dot`]. None when GDI
/// can't make one (out of GDI objects or memory).
fn draw_badge(kind: OverlayBadgeKind, size: i32) -> Option<OwnedIcon> {
    use rune_win32::Win32::Graphics::Gdi::*;
    use rune_win32::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    if size <= 0 {
        return None;
    }
    // SAFETY: a plain C struct, all zeroes valid.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, biSizeImage: 0, biXPelsPerMeter: 0, biYPelsPerMeter: 0, biClrUsed: 0, biClrImportant: 0 };
    let dim = size as usize;
    let n = dim * dim;
    // SAFETY: GDI objects made, used and deleted here; each DIB section, made, holds `n` 32-bit
    // pixels at its non-null bits pointer.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() { return None; }
        let coverage = if let Some((mut label_buf, label_len)) = kind.label_utf16() {
            let label = &mut label_buf[..label_len];
            let mut text_bits = std::ptr::null_mut();
            let text = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut text_bits, std::ptr::null_mut(), 0);
            if text.is_null() || text_bits.is_null() {
                if !text.is_null() { DeleteObject(text); }
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, text);
            let height = -(f64::from(size) * if label.len() > 1 { 0.62 } else { 0.78 }).round() as i32;
            let font = CreateFontW(height, 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, ANTIALIASED_QUALITY as u32, DEFAULT_PITCH as u32, rune_win32::core::w!("Segoe UI"));
            let old_font = SelectObject(dc, font);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, 0x00FF_FFFF);
            let mut rect = rune_win32::Win32::Foundation::RECT { left: 0, top: 0, right: size, bottom: size };
            DrawTextW(dc, label.as_mut_ptr(), label.len() as i32, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
            GdiFlush();
            let cov: Vec<u8> = std::slice::from_raw_parts(text_bits.cast::<u8>(), n * 4).chunks_exact(4).map(|p| p[1]).collect();
            SelectObject(dc, old_font);
            DeleteObject(font);
            SelectObject(dc, old);
            DeleteObject(text);
            Some(cov)
        } else {
            None
        };
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            if !color.is_null() { DeleteObject(color); }
            DeleteDC(dc);
            return None;
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), n * 4);
        rasterize_badge_bgra(dim, coverage.as_deref(), out);
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let icon = CreateIconIndirect(&ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color });
        DeleteObject(mask);
        DeleteObject(color);
        DeleteDC(dc);
        (!icon.is_null()).then(|| OwnedIcon(icon as isize))
    }
}

#[cfg(test)]
mod tests {
    use super::{IconCache, MAX_CACHED_ICONS, draw_badge};
    use crate::window::taskbar_types::OverlayBadgeKind;

    #[test]
    fn owned_icon_and_cache_reuse_and_evict_deterministically() {
        assert!(draw_badge(OverlayBadgeKind::Dot, 0).is_none());
        assert!(draw_badge(OverlayBadgeKind::Count(1), -1).is_none());

        let dot = draw_badge(OverlayBadgeKind::Dot, 16).expect("dot HICON");
        assert!(!dot.hicon().is_null());
        let count = draw_badge(OverlayBadgeKind::Count(3), 16).expect("count HICON");
        assert!(!count.hicon().is_null());
        let overflow = draw_badge(OverlayBadgeKind::Count(10), 24).expect("9+ HICON");
        assert!(!overflow.hicon().is_null());
        drop(dot);
        drop(count);
        drop(overflow);

        let mut cache = IconCache::default();
        let h_dot = cache.get_or_draw(OverlayBadgeKind::Dot, 16);
        assert!(!h_dot.is_null());
        assert_eq!(cache.get_or_draw(OverlayBadgeKind::Dot, 16), h_dot);

        let h_count = cache.get_or_draw(OverlayBadgeKind::Count(1), 16);
        assert!(!h_count.is_null());
        assert_ne!(h_count, h_dot);
        assert_eq!(cache.icons.len(), 2);

        // Filling past MAX_CACHED_ICONS evicts and drops prior OwnedIcon handles cleanly.
        for size in 17..(17 + MAX_CACHED_ICONS as i32) {
            let h = cache.get_or_draw(OverlayBadgeKind::Dot, size);
            assert!(!h.is_null());
        }
        assert!(cache.icons.len() <= MAX_CACHED_ICONS);
        assert_eq!(cache.icons.len(), 2);
    }
}
