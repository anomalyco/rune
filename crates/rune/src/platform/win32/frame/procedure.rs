//! Dispatches non-client messages for a window with a custom titlebar.

use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::DefSubclassProc;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::menu::{client_top_right, track_window_menu};
use super::{
    FRAMED, SUBCLASS, State, SubclassRef, UnframedAction, adjust_track_height, borders, caption_hit,
    client_point, client_size, dpi_scaled_outer_size, fit_maximized, framed, hit_code, hit_test,
    nccalcsize_restored, own_caption_button, screen_to_client, unframed_action,
};
use crate::platform::win32::{dpi_drag, minmaxinfo, nccalcsize, paint_wake};
use crate::titlebar::{CaptionButton, CaptionState};

/// `WM_MOUSEMOVE`'s flag for the (logical) left button held.
const MK_LBUTTON: WPARAM = 0x0001;

pub(super) unsafe extern "system" fn subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
    // SAFETY: `data` is this subclass's data, installed by `install`.
    let subclass_ref = unsafe { SubclassRef::<State>::from_data(data) };
    if message == WM_NCDESTROY {
        FRAMED.with(|f| f.borrow_mut().retain(|&h| h != hwnd as usize));
        // SAFETY: removes this subclass; if it was still installed, reclaims the ref `install` gave it.
        unsafe {
            subclass_ref.remove(hwnd, Some(subclass), SUBCLASS);
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    let state: Rc<State> = subclass_ref.value();
    let state: &State = &state;
    if !framed(hwnd) {
        // Full screen: no frame to adjust, but keep suppressing GDI background erases and
        // non-client repaints so the classic frame cannot flash across transitions.
        // SAFETY: forwards to the next window procedure as documented for each message.
        return unsafe {
            match unframed_action(message) {
                UnframedAction::EraseHandled => 1,
                UnframedAction::SuppressNcActivate => DefSubclassProc(hwnd, message, wparam, -1),
                UnframedAction::Forward => DefSubclassProc(hwnd, message, wparam, lparam),
            }
        };
    }
    // SAFETY: each arm reads the message's own parameters as Windows documents them, on a
    // live window this thread owns; pointer parameters stay raw (`nccalcsize`, `minmaxinfo`, raw
    // place reads and writes), so no reference to an OS buffer crosses `DefSubclassProc`.
    unsafe {
        match message {
            WM_NCCALCSIZE if wparam != 0 => {
                let params = nccalcsize::NcCalcSize::from_lparam(lparam);
                let (outer, old_client) = (params.rect(0), params.rect(2));
                DefSubclassProc(hwnd, message, wparam, lparam);
                let mut client = nccalcsize_restored(outer, params.rect(0));
                if IsZoomed(hwnd) != 0 { fit_maximized(hwnd, &outer, &mut client); }
                params.set_rect(0, client);
                if dpi_drag::wants_valid_rects(hwnd) {
                    params.set_valid_rects(client, old_client);
                    return WVR_VALIDRECTS as LRESULT;
                }
                return 0;
            }
            WM_NCCALCSIZE => {
                let rect = nccalcsize::NcCalcRect::from_lparam(lparam);
                let outer = rect.get();
                DefSubclassProc(hwnd, message, wparam, lparam);
                let mut client = nccalcsize_restored(outer, rect.get());
                if IsZoomed(hwnd) != 0 {
                    fit_maximized(hwnd, &outer, &mut client);
                }
                rect.set(client);
                return 0;
            }
            // Suppress oleacc/UIA's synthesized non-client TitleBar proxy (Rune's client tree owns
            // custom caption controls).
            WM_GETOBJECT if (lparam as i32) == OBJID_TITLEBAR => {
                return windows_sys::Win32::Foundation::E_NOINTERFACE as LRESULT;
            }
            WM_NCHITTEST => return hit_code(hwnd, wparam, lparam, |point| hit_test(state, hwnd, point)),
            // The default procedure would paint the classic frame's background first.
            WM_ERASEBKGND => return 1,
            WM_NCMOUSEMOVE => {
                let button = own_caption_button(state, hwnd, wparam, lparam);
                // A press keeps the mouse; a move here means it lost it (WM_CAPTURECHANGED).
                if !matches!(state.caption.get(), CaptionState::Pressed { .. }) {
                    state.set(hwnd, button.map_or(CaptionState::Idle, CaptionState::Hovered));
                }
                if button.is_some() {
                    let mut track = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE | TME_NONCLIENT, hwndTrack: hwnd, dwHoverTime: 0 };
                    TrackMouseEvent(&mut track);
                    return 0;
                }
            }
            WM_NCMOUSELEAVE if matches!(state.caption.get(), CaptionState::Hovered(_)) => state.set(hwnd, CaptionState::Idle),
            // Captured by a press: the pointer moves on or off its button, wherever it goes, and
            // never hovers another. The view never sees these moves.
            WM_MOUSEMOVE if let CaptionState::Pressed { button, .. } = state.caption.get() => {
                if wparam & MK_LBUTTON == 0 {
                    // The button went up where no release reached the window.
                    state.release(hwnd, button, false);
                } else {
                    let over = caption_hit(state, hwnd, client_point(lparam)) == Some(button);
                    state.set(hwnd, CaptionState::Pressed { button, over });
                }
                return 0;
            }
            WM_MOUSEMOVE if matches!(state.caption.get(), CaptionState::Hovered(_)) => state.set(hwnd, CaptionState::Idle),
            // Only a press on a button Rune drew: a caption button the system reports anywhere
            // else is the system's own, and its default procedure handles it.
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if let Some(button) = own_caption_button(state, hwnd, wparam, lparam) => {
                state.caption_dblclk.note_client_down();
                state.set(hwnd, CaptionState::Pressed { button, over: true });
                SetCapture(hwnd);
                return 0;
            }
            WM_NCLBUTTONDOWN => {
                state.caption_dblclk.note_nc_down(wparam, GetDpiForWindow(hwnd), screen_to_client(hwnd, lparam), &state.drag_hits.borrow());
            }
            // `.window_drag_only()` keeps `HTCAPTION` for native drag, Snap, and right-click
            // window menu while suppressing Windows' caption double-click zoom/restore (including
            // cross-region `DragOnly -> Drag` within Windows' native double-click slop).
            WM_NCLBUTTONDBLCLK
                if state.caption_dblclk.should_suppress_dblclk(
                    wparam,
                    GetDpiForWindow(hwnd),
                    screen_to_client(hwnd, lparam),
                    &state.drag_hits.borrow(),
                ) =>
            {
                return 0;
            }
            WM_LBUTTONDOWN => {
                state.caption_dblclk.note_client_down();
            }
            WM_LBUTTONUP if let CaptionState::Pressed { button, .. } = state.caption.get() => {
                state.release(hwnd, button, caption_hit(state, hwnd, client_point(lparam)) == Some(button));
                return 0;
            }
            WM_NCLBUTTONUP => {
                if let CaptionState::Pressed { button, .. } = state.caption.get() {
                    state.release(hwnd, button, own_caption_button(state, hwnd, wparam, lparam) == Some(button));
                    return 0;
                }
                if own_caption_button(state, hwnd, wparam, lparam).is_some() { return 0; }
            }
            // Another window took the mouse, or a menu or drag loop cancelled the press.
            WM_CAPTURECHANGED | WM_CANCELMODE if matches!(state.caption.get(), CaptionState::Pressed { .. }) => {
                state.set(hwnd, CaptionState::Idle);
                if message == WM_CANCELMODE { ReleaseCapture(); }
            }
            // Alt+Space right to left: the window menu at the window's top right corner, laid
            // out right to left, where a right-to-left window's opens; Windows' own keyboard
            // menu would open left to right at the top left.
            WM_SYSCOMMAND if wparam & 0xFFF0 == SC_KEYMENU as WPARAM && lparam == LPARAM::from(b' ') && crate::labels::rtl() => {
                if let Some((x, y)) = client_top_right(hwnd) {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| track_window_menu(hwnd, x, y))).ok();
                }
                return 0;
            }
            WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_NCRBUTTONDBLCLK if own_caption_button(state, hwnd, wparam, lparam).is_some() => return 0,
            // A right-click or touch long-press on `HTCAPTION` opens the window menu through
            // `track_window_menu`, keeping Rune's event-loop turns and RTL layout active.
            WM_NCRBUTTONUP if wparam == HTCAPTION as WPARAM => {
                let p = client_point(lparam);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| track_window_menu(hwnd, p.x, p.y))).ok();
                return 0;
            }
            // The default would repaint a title bar this window doesn't have.
            WM_NCACTIVATE => return DefSubclassProc(hwnd, message, wparam, -1),
            WM_GETMINMAXINFO => {
                let info = minmaxinfo::MinMaxInfo::from_lparam(lparam);
                let (min, max) = info.track_heights();
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                // winit sized them for a title bar: take it back off what it set.
                let (standard, (set_min, set_max)) = (borders(hwnd, GetDpiForWindow(hwnd)), info.track_heights());
                info.set_track_heights(adjust_track_height(min, set_min, standard), adjust_track_height(max, set_max, standard));
                return result;
            }
            WM_GETDPISCALEDSIZE if IsZoomed(hwnd) == 0 => {
                let dpi = wparam as u32;
                let (w, h) = client_size(hwnd);
                std::ptr::with_exposed_provenance_mut::<SIZE>(lparam as usize).write(dpi_scaled_outer_size(w, h, GetDpiForWindow(hwnd), dpi, borders(hwnd, dpi)));
                return 1;
            }
            // winit sizes the window for a title bar; Windows' rect (from WM_GETDPISCALEDSIZE)
            // is right. A maximized window keeps its size.
            WM_DPICHANGED => {
                if IsZoomed(hwnd) == 0 { state.dpi_rect.set(Some(std::ptr::with_exposed_provenance::<RECT>(lparam as usize).read())); }
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                state.dpi_rect.set(None);
                return result;
            }
            WM_WINDOWPOSCHANGING if let Some(r) = state.dpi_rect.get() => {
                let pos = std::ptr::with_exposed_provenance_mut::<WINDOWPOS>(lparam as usize);
                if (*pos).flags & SWP_NOMOVE == 0 { ((*pos).x, (*pos).y) = (r.left, r.top); }
                if (*pos).flags & SWP_NOSIZE == 0 { ((*pos).cx, (*pos).cy) = (r.right - r.left, r.bottom - r.top); }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

impl State {
    fn set(&self, hwnd: HWND, caption: CaptionState) {
        if self.caption.replace(caption) != caption { wake_paint(hwnd); }
    }

    /// Ends a press on `button`: it acts when released `over` it.
    fn release(&self, hwnd: HWND, button: CaptionButton, over: bool) {
        // Idle first: releasing the capture sends WM_CAPTURECHANGED.
        self.set(hwnd, CaptionState::Idle);
        // SAFETY: Win32 calls on a live window this thread owns.
        unsafe {
            ReleaseCapture();
            if !over { return; }
            let command = match button {
                CaptionButton::Minimize => SC_MINIMIZE,
                CaptionButton::Maximize if IsZoomed(hwnd) != 0 => SC_RESTORE,
                CaptionButton::Maximize => SC_MAXIMIZE,
                CaptionButton::Close => SC_CLOSE,
            };
            PostMessageW(hwnd, WM_SYSCOMMAND, command as WPARAM, 0);
        }
    }
}

/// The caption buttons draw with the next frame: schedule an internal paint without marking
/// the OS update region dirty, so unchanged pixels incur zero full-window DIB copies.
fn wake_paint(hwnd: HWND) {
    paint_wake::request_internal_paint(hwnd);
}
