//! The taskbar button's progress, overlay badge and flash (`crate::taskbar`), through the
//! shell's `ITaskbarList3`. The UI thread only compares and hands the state on: a thread of its
//! own (made on the first state that shows something, asleep on its channel in between) makes
//! the shell's object, which loads the shell's taskbar DLLs, draws the badges and makes the
//! calls, which go to Explorer.
//!
//! The badge is an icon drawn here with GDI at the taskbar's small-icon size for the window's
//! scale: a red disc with the count in white, anti-aliased, kept per count and size for the
//! run. A button Explorer makes again (it restarted) announces itself with
//! `TaskbarButtonCreated`; each window's subclass hears it and sends its state again.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, Sender, channel};

use rustc_hash::FxHashMap;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::UI::Shell::{ITaskbarList3, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_PAUSED, TBPFLAG, TaskbarList};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::core::PCWSTR;

use crate::taskbar::{Taskbar, TaskbarProgress};

const SUBCLASS: usize = 0x5255_4e54;
/// The badge's disc: Windows 11's critical red.
const DISC: [u8; 3] = [0xC4, 0x2B, 0x1C];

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
pub(crate) fn set(window: &winit::window::Window, state: Taskbar) {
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
        // SAFETY: the subclass keeps no pointer and goes at WM_NCDESTROY.
        unsafe { windows_sys::Win32::UI::Shell::SetWindowSubclass(hwnd, Some(procedure), SUBCLASS, 0); }
    }
    SHOWN.with_borrow_mut(|s| s.insert(key, state.clone()));
    send(Job { hwnd: key, before: before.unwrap_or_default(), state, reset });
}

fn send(job: Job) {
    worker().lock().unwrap_or_else(|e| e.into_inner()).send(job).ok();
}

fn run(from: Receiver<Job>) {
    // SAFETY: this thread's own single-threaded apartment, for the shell's object.
    if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() { return; }
    let started = crate::time::now();
    let Some(list) = list() else { return };
    eprintln!("rune: taskbar: the shell's object in {} µs off the UI thread", started.elapsed().as_micros());
    const MAX_BATCH: usize = 64;
    let mut icons = FxHashMap::default();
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
            apply(&list, &mut icons, HWND(job.hwnd as *mut _), &job.before, &job.state);
        }
    }
}
/// Maps [`crate::Attention`] to Win32 `FlashWindowEx` `(dwFlags, uCount)` parameters:
/// `Informational` flashes twice (`FLASHW_TRAY`), `Critical` flashes continuously until
/// foreground (`FLASHW_TRAY | FLASHW_TIMERNOFG`), and `None` stops flashing (`FLASHW_STOP`).
pub(crate) const fn flash_params(attention: Option<crate::Attention>) -> (u32, u32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHW_STOP, FLASHW_TIMERNOFG, FLASHW_TRAY};
    match attention {
        Some(crate::Attention::Informational) => (FLASHW_TRAY, 2),
        Some(crate::Attention::Critical) => (FLASHW_TRAY | FLASHW_TIMERNOFG, 0),
        None => (FLASHW_STOP, 0),
    }
}

/// Flashes `window`'s taskbar button for `attention` (`Informational` twice leaving it lit until
/// foreground, `Critical` continuously until foreground), or stops flashing (`None`). Nothing
/// flashes while Focus Assist (Do not disturb) holds notifications back, or for a window in front.
pub(crate) fn flash(window: &winit::window::Window, attention: Option<crate::Attention>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{FLASHWINFO, FlashWindowEx, GetForegroundWindow};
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
    use windows_sys::Win32::UI::Shell::{QUNS_ACCEPTS_NOTIFICATIONS, SHQueryUserNotificationState};
    let mut state = 0;
    // SAFETY: fills `state`.
    unsafe { SHQueryUserNotificationState(&mut state) >= 0 && state == QUNS_ACCEPTS_NOTIFICATIONS }
}

fn list() -> Option<ITaskbarList3> {
    // SAFETY: the shell's taskbar object in this thread's apartment, initialised before use as
    // its contract asks.
    unsafe {
        let list: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
        list.HrInit().ok()?;
        Some(list)
    }
}

fn apply(list: &ITaskbarList3, icons: &mut FxHashMap<(u32, i32), isize>, hwnd: HWND, before: &Taskbar, state: &Taskbar) {
    // SAFETY: shell calls about a window of this process (gone, they fail harmlessly).
    unsafe {
        if before.progress != state.progress {
            let flag: TBPFLAG = match state.progress {
                TaskbarProgress::None => TBPF_NOPROGRESS,
                TaskbarProgress::Busy => TBPF_INDETERMINATE,
                TaskbarProgress::Paused => TBPF_PAUSED,
                TaskbarProgress::Error => TBPF_ERROR,
            };
            // A paused or failed bar shows its value: full.
            if matches!(state.progress, TaskbarProgress::Paused | TaskbarProgress::Error) { list.SetProgressValue(hwnd, 1, 1).ok(); }
            list.SetProgressState(hwnd, flag).ok();
        }
        if before.badge != state.badge {
            let (count, description) = &state.badge;
            let icon = if *count == 0 { HICON::default() } else { HICON(badge_icon(icons, hwnd, *count) as *mut _) };
            const EMPTY_WIDE: &[u16] = &[0];
            let wide_buf = (!description.is_empty())
                .then(|| description.encode_utf16().chain([0]).collect::<Vec<u16>>());
            let desc_ptr = PCWSTR(wide_buf.as_deref().map_or(EMPTY_WIDE.as_ptr(), <[u16]>::as_ptr));
            list.SetOverlayIcon(hwnd, icon, desc_ptr).ok();
        }
    }
}

fn button_created() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is NUL-terminated.
    *MESSAGE.get_or_init(|| unsafe { windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows_sys::core::w!("TaskbarButtonCreated")) })
}

unsafe extern "system" fn procedure(hwnd: windows_sys::Win32::Foundation::HWND, msg: u32, w: usize, l: isize, _: usize, _: usize) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_NCDESTROY;
    if msg == WM_NCDESTROY {
        SHOWN.with(|s| s.try_borrow_mut().map(|mut s| s.remove(&(hwnd as isize))).ok());
        // SAFETY: removes this subclass from the window it was set on.
        unsafe { RemoveWindowSubclass(hwnd, Some(procedure), SUBCLASS) };
    } else if msg == button_created() {
        // A new button (Explorer restarted): it shows nothing until told again.
        if let Some(state) = SHOWN.with(|s| s.try_borrow().ok().and_then(|s| s.get(&(hwnd as isize)).cloned())) {
            send(Job { hwnd: hwnd as isize, before: Taskbar::default(), state, reset: true });
        }
    }
    // SAFETY: passes every message on.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

/// The overlay icon for `count` at the taskbar's small-icon size for `hwnd`'s scale.
fn badge_icon(icons: &mut FxHashMap<(u32, i32), isize>, hwnd: HWND, count: u32) -> isize {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::SM_CXSMICON;
    // SAFETY: reads the window's scale and a system metric.
    let size = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForWindow(hwnd.0).max(96)) }.max(16);
    let count = count.min(10);
    if let Some(&icon) = icons.get(&(count, size)) { return icon; }
    // An icon GDI couldn't make shows no badge, and is tried again the next time it's asked for.
    let Some(icon) = draw_badge(count, size) else { return 0 };
    icons.insert((count, size), icon);
    icon
}

/// A `size` square icon: the disc, and `count` (10 reads "9+") in white, its glyphs' coverage
/// from GDI's grayscale anti-aliasing. None when GDI can't make one (out of GDI objects or memory).
fn draw_badge(count: u32, size: i32) -> Option<isize> {
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, ICONINFO};
    let mut label_buf = [0u16; 2];
    let label: &mut [u16] = if count >= 10 {
        label_buf = [u16::from(b'9'), u16::from(b'+')];
        &mut label_buf
    } else {
        label_buf[0] = u16::from(b'0' + count as u8);
        &mut label_buf[..1]
    };
    // SAFETY: a plain C struct, all zeroes valid.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: size, biHeight: -size, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, biSizeImage: 0, biXPelsPerMeter: 0, biYPelsPerMeter: 0, biClrUsed: 0, biClrImportant: 0 };
    let n = (size * size) as usize;
    // SAFETY: GDI objects made, used and deleted here; each DIB section, made, holds `n` 32-bit
    // pixels at its non-null bits pointer.
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() { return None; }
        let mut text_bits = std::ptr::null_mut();
        let text = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut text_bits, std::ptr::null_mut(), 0);
        if text.is_null() || text_bits.is_null() {
            if !text.is_null() { DeleteObject(text); }
            DeleteDC(dc);
            return None;
        }
        let old = SelectObject(dc, text);
        let height = -(f64::from(size) * if label.len() > 1 { 0.62 } else { 0.78 }).round() as i32;
        let font = CreateFontW(height, 0, 0, 0, FW_BOLD as i32, 0, 0, 0, DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32, ANTIALIASED_QUALITY as u32, DEFAULT_PITCH as u32, windows_sys::core::w!("Segoe UI"));
        let old_font = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: size, bottom: size };
        DrawTextW(dc, label.as_mut_ptr(), label.len() as i32, &mut rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        GdiFlush();
        let coverage: Vec<u8> = std::slice::from_raw_parts(text_bits.cast::<u8>(), n * 4).chunks_exact(4).map(|p| p[1]).collect();
        SelectObject(dc, old_font);
        DeleteObject(font);
        SelectObject(dc, old);
        DeleteObject(text);
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if color.is_null() || bits.is_null() {
            if !color.is_null() { DeleteObject(color); }
            DeleteDC(dc);
            return None;
        }
        let out = std::slice::from_raw_parts_mut(bits.cast::<u8>(), n * 4);
        let r = f64::from(size) / 2.0;
        for (i, p) in out.chunks_exact_mut(4).enumerate() {
            let (x, y) = ((i % size as usize) as f64 + 0.5 - r, (i / size as usize) as f64 + 0.5 - r);
            let a = (r - (x * x + y * y).sqrt()).clamp(0.0, 1.0);
            let t = f64::from(coverage[i]) / 255.0;
            let mix = |disc: u8| (f64::from(disc) * (1.0 - t) + 255.0 * t) * a;
            // Premultiplied BGRA.
            p.copy_from_slice(&[mix(DISC[2]).round() as u8, mix(DISC[1]).round() as u8, mix(DISC[0]).round() as u8, (a * 255.0).round() as u8]);
        }
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        let icon = CreateIconIndirect(&ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color });
        DeleteObject(mask);
        DeleteObject(color);
        DeleteDC(dc);
        (!icon.is_null()).then_some(icon as isize)
    }
}
