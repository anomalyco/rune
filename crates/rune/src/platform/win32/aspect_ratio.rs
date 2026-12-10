//! Keeps a Win32 window's content (client) area at a requested aspect ratio during user
//! edge/corner drags by intercepting `WM_SIZING` in a per-window subclass.
//!
//! Geometry adjustment lives in pure cross-platform functions tested on every host; only the
//! `SetWindowSubclass` wiring runs on Windows.

/// Which edge or corner of the window is being dragged in `WM_SIZING` (`WMSZ_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SizingEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl SizingEdge {
    /// Decodes Win32's `WMSZ_*` `wParam` value (1..=8) into a [`SizingEdge`].
    pub(crate) const fn from_wmsz(wparam: u32) -> Option<Self> {
        match wparam {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Top),
            4 => Some(Self::TopLeft),
            5 => Some(Self::TopRight),
            6 => Some(Self::Bottom),
            7 => Some(Self::BottomLeft),
            8 => Some(Self::BottomRight),
            _ => None,
        }
    }
}

/// Adjusts a proposed Win32 `WM_SIZING` outer rectangle `[left, top, right, bottom]` so the
/// **content** (client) area holds `ratio = (w, h)` while keeping the opposite edge(s) or corner
/// anchored and respecting `min_content` / `max_content` pixel limits.
///
/// `chrome = (chrome_w, chrome_h)` is the non-client frame delta (`outer_size - client_size`),
/// covering standard frames, `CustomFrame` (`App::titlebar`), and borderless windows alike.
pub(crate) fn adjust_sizing_rect(
    rect: [i32; 4],
    edge: SizingEdge,
    chrome: (i32, i32),
    ratio: (f32, f32),
    min_content: Option<(i32, i32)>,
    max_content: Option<(i32, i32)>,
) -> [i32; 4] {
    if !ratio.0.is_finite() || !ratio.1.is_finite() || ratio.0 <= 0.0 || ratio.1 <= 0.0 {
        return rect;
    }
    let r = f64::from(ratio.0) / f64::from(ratio.1);
    if !r.is_finite() || r <= 0.0 {
        return rect;
    }

    let chrome_w = chrome.0.max(0);
    let chrome_h = chrome.1.max(0);
    let prop_w = (i64::from(rect[2]) - i64::from(rect[0]) - i64::from(chrome_w)).max(1) as f64;
    let prop_h = (i64::from(rect[3]) - i64::from(rect[1]) - i64::from(chrome_h)).max(1) as f64;

    let (min_w, min_h) = min_content.map_or((1, 1), |(w, h)| (w.max(1), h.max(1)));
    let max_box = max_content.map(|(w, h)| (w.max(min_w), h.max(min_h)));

    // Width interval along the ray `h = w / r` that satisfies both min and max content limits.
    let w_lo = f64::from(min_w).max(f64::from(min_h) * r).max(1.0).max(r);
    let w_hi = match max_box {
        Some((mx_w, mx_h)) => f64::from(mx_w).min(f64::from(mx_h) * r),
        None => f64::INFINITY,
    };

    let (raw_w, raw_h) = match edge {
        SizingEdge::Left | SizingEdge::Right => (prop_w, prop_w / r),
        SizingEdge::Top | SizingEdge::Bottom => (prop_h * r, prop_h),
        SizingEdge::TopLeft
        | SizingEdge::TopRight
        | SizingEdge::BottomLeft
        | SizingEdge::BottomRight => {
            // Orthogonal projection of (prop_w, prop_h) onto the aspect ray (r, 1): smooth across
            // the diagonal, exact along the ray, and symmetric under swapping width and height.
            let h = (prop_w * r + prop_h) / (r * r + 1.0);
            (h * r, h)
        }
    };

    let (mut cw, mut ch) = if w_lo <= w_hi {
        let clamped_w = raw_w.clamp(w_lo, w_hi);
        let clamped_h = clamped_w / r;
        (clamped_w.round().max(1.0) as i32, clamped_h.round().max(1.0) as i32)
    } else {
        // Incompatible min/max box where no exact aspect-ratio size fits: clamp strictly to the
        // limit box so the window never violates min_size/max_size.
        (raw_w.round().max(1.0) as i32, raw_h.round().max(1.0) as i32)
    };

    cw = cw.max(min_w);
    ch = ch.max(min_h);
    if let Some((mx_w, mx_h)) = max_box {
        cw = cw.min(mx_w);
        ch = ch.min(mx_h);
    }

    let outer_w = cw.saturating_add(chrome_w);
    let outer_h = ch.saturating_add(chrome_h);

    match edge {
        SizingEdge::Left => [rect[2].saturating_sub(outer_w), rect[1], rect[2], rect[1].saturating_add(outer_h)],
        SizingEdge::Right => [rect[0], rect[1], rect[0].saturating_add(outer_w), rect[1].saturating_add(outer_h)],
        SizingEdge::Top => [rect[0], rect[3].saturating_sub(outer_h), rect[0].saturating_add(outer_w), rect[3]],
        SizingEdge::Bottom => [rect[0], rect[1], rect[0].saturating_add(outer_w), rect[1].saturating_add(outer_h)],
        SizingEdge::TopLeft => [rect[2].saturating_sub(outer_w), rect[3].saturating_sub(outer_h), rect[2], rect[3]],
        SizingEdge::TopRight => [rect[0], rect[3].saturating_sub(outer_h), rect[0].saturating_add(outer_w), rect[3]],
        SizingEdge::BottomLeft => [rect[2].saturating_sub(outer_w), rect[1], rect[2], rect[1].saturating_add(outer_h)],
        SizingEdge::BottomRight => [rect[0], rect[1], rect[0].saturating_add(outer_w), rect[1].saturating_add(outer_h)],
    }
}

/// The edge and ratio the aspect-ratio subclass applies to one `WM_SIZING` message, or `None` to
/// forward it unchanged: no active `ratio`, a `wmsz` (`wParam`) outside `WMSZ_*`, a null rect
/// pointer (`lparam`), or a maximized window. `is_zoomed` runs last, only when every other check
/// passes.
pub(crate) fn sizing_target(
    ratio: Option<(f32, f32)>,
    wmsz: usize,
    lparam: isize,
    is_zoomed: impl FnOnce() -> bool,
) -> Option<(SizingEdge, (f32, f32))> {
    let ratio = ratio?;
    let edge = SizingEdge::from_wmsz(u32::try_from(wmsz).ok()?)?;
    (lparam != 0 && !is_zoomed()).then_some((edge, ratio))
}

#[cfg(target_os = "windows")]
mod native {
    #![allow(unsafe_code)]

    use std::cell::Cell;
    use std::rc::Rc;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowRect, IsZoomed, MINMAXINFO, WM_GETMINMAXINFO, WM_NCDESTROY,
        WM_SIZING,
    };

    use super::{adjust_sizing_rect, sizing_target};

    const SUBCLASS: usize = 0x5255_4e41;

    /// Rewrites the proposed window rect of one `WM_SIZING` message with `adjust`. The rect is
    /// copied out by one raw read, adjusted as a local value and stored by one raw write, so no
    /// Rust reference to the OS buffer exists at any point.
    ///
    /// # Safety
    ///
    /// `lparam` must be the non-null `lParam` of a `WM_SIZING` message that this thread is
    /// dispatching, so it addresses a live, aligned, readable and writable `RECT`.
    pub(super) unsafe fn adjust_sizing_lparam(
        lparam: LPARAM,
        adjust: impl FnOnce([i32; 4]) -> [i32; 4],
    ) {
        let rect = std::ptr::with_exposed_provenance_mut::<RECT>(lparam as usize);
        // SAFETY: the caller's contract keeps `rect` valid and aligned for reads during this
        // dispatch; the copy ends the access before `adjust` runs.
        let old = unsafe { rect.read() };
        let [left, top, right, bottom] = adjust([old.left, old.top, old.right, old.bottom]);
        // SAFETY: the caller's contract keeps `rect` valid and aligned for writes during this
        // dispatch; the write ends the access before this returns.
        unsafe {
            rect.write(RECT {
                left,
                top,
                right,
                bottom,
            })
        };
    }

    /// Per-window `WM_SIZING` aspect-ratio subclass guard. Installed lazily when a window has a
    /// content aspect ratio, and removed automatically on `Drop` or `WM_NCDESTROY`.
    pub(crate) struct AspectRatio {
        hwnd: HWND,
        ratio: Rc<Cell<Option<(f32, f32)>>>,
    }

    impl AspectRatio {
        /// Installs the `WM_SIZING` subclass on `window` with an initial sanitized `ratio`.
        /// Must be installed after `CustomFrame` so querying `WM_GETMINMAXINFO` through
        /// `DefSubclassProc` observes `CustomFrame`'s adjusted track limits.
        pub(crate) fn install(window: &winit::window::Window, ratio: (f32, f32)) -> Option<Self> {
            let hwnd = crate::platform::win32::hwnd(window)?;
            let state = Rc::new(Cell::new(Some(ratio)));
            let data = Rc::into_raw(state.clone());
            // SAFETY: `data` is reclaimed exactly once, either by `Drop` or `WM_NCDESTROY`,
            // whichever succeeds in removing the subclass.
            if unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS, data as usize) } == 0 {
                // SAFETY: `SetWindowSubclass` failed, so Windows does not hold `data`.
                drop(unsafe { Rc::from_raw(data) });
                return None;
            }
            Some(Self { hwnd, ratio: state })
        }

        /// Updates or clears the active content aspect ratio.
        pub(crate) fn set(&self, ratio: Option<(f32, f32)>) {
            self.ratio.set(ratio);
        }
    }

    impl Drop for AspectRatio {
        fn drop(&mut self) {
            // SAFETY: removes this subclass from the window on the owning UI thread; if it was
            // still installed, reclaims the `Rc` reference handed to `SetWindowSubclass`.
            unsafe {
                if RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS) != 0 {
                    drop(Rc::from_raw(Rc::as_ptr(&self.ratio)));
                }
            }
        }
    }

    unsafe extern "system" fn subclass(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _: usize,
        data: usize,
    ) -> LRESULT {
        let ptr = data as *const Cell<Option<(f32, f32)>>;
        if message == WM_NCDESTROY {
            // SAFETY: removes this subclass; if still installed, reclaims the ref `install` gave it.
            unsafe {
                if RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS) != 0 {
                    drop(Rc::from_raw(ptr));
                }
                return DefSubclassProc(hwnd, message, wparam, lparam);
            }
        }
        // Hold a strong ref across `DefSubclassProc` so re-entrant `WM_NCDESTROY` or `Drop`
        // cannot free the `Cell` while this stack frame reads it.
        // SAFETY: `ptr` is the live `Rc<Cell<Option<(f32, f32)>>>` owned by the subclass until removal.
        let state: Rc<Cell<Option<(f32, f32)>>> = unsafe {
            Rc::increment_strong_count(ptr);
            Rc::from_raw(ptr)
        };
        if message == WM_SIZING
            && let Some((edge, ratio)) = sizing_target(state.get(), wparam, lparam, || {
                // SAFETY: `hwnd` is the live window this subclass procedure is dispatching for.
                unsafe { IsZoomed(hwnd) != 0 }
            })
        {
            // SAFETY: Win32 calls on a live window owned by this thread. `sizing_target` passed,
            // so `lparam` is the non-null `*mut RECT` of this `WM_SIZING` dispatch; the nested
            // `WM_GETMINMAXINFO` forward gets a different, local buffer, and the OS rect is only
            // touched afterwards through raw reads and writes.
            unsafe {
                let (mut wr, mut cr): (RECT, RECT) = (std::mem::zeroed(), std::mem::zeroed());
                if GetWindowRect(hwnd, &mut wr) != 0 && GetClientRect(hwnd, &mut cr) != 0 {
                    let chrome_w = ((wr.right - wr.left) - (cr.right - cr.left)).max(0);
                    let chrome_h = ((wr.bottom - wr.top) - (cr.bottom - cr.top)).max(0);
                    let mut mmi: MINMAXINFO = std::mem::zeroed();
                    DefSubclassProc(hwnd, WM_GETMINMAXINFO, 0, (&raw mut mmi) as LPARAM);
                    let min_content =
                        (mmi.ptMinTrackSize.x > 0 && mmi.ptMinTrackSize.y > 0).then(|| {
                            (
                                (mmi.ptMinTrackSize.x - chrome_w).max(1),
                                (mmi.ptMinTrackSize.y - chrome_h).max(1),
                            )
                        });
                    let max_content =
                        (mmi.ptMaxTrackSize.x > 0 && mmi.ptMaxTrackSize.y > 0).then(|| {
                            (
                                (mmi.ptMaxTrackSize.x - chrome_w).max(1),
                                (mmi.ptMaxTrackSize.y - chrome_h).max(1),
                            )
                        });
                    adjust_sizing_lparam(lparam, |rect| {
                        adjust_sizing_rect(
                            rect,
                            edge,
                            (chrome_w, chrome_h),
                            ratio,
                            min_content,
                            max_content,
                        )
                    });
                    return 1;
                }
            }
        }
        // SAFETY: forwards unhandled messages to the next window procedure in the subclass chain.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

#[cfg(target_os = "windows")]
pub(crate) use native::AspectRatio;

#[cfg(test)]
#[path = "aspect_ratio_tests.rs"]
mod tests;
