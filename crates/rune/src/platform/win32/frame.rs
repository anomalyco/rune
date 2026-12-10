//! A custom frame for a window whose app draws its own titlebar (`App::titlebar`).
//!
//! The window keeps its standard styles (caption, sizing border, system menu, minimize and
//! maximize boxes), so Windows still gives it resize edges, Aero Snap, the snap layouts
//! flyout, the window menu and its animations; only the title bar goes. `WM_NCCALCSIZE`
//! hands the caption's band to the client area and keeps the side and bottom borders, which
//! Windows 10 and 11 draw invisibly outside the window, as resize edges. The top resize edge
//! is then a band inside the client area that `WM_NCHITTEST` reports as `HTTOP`. The top
//! inset stays zero on restored windows: Windows 11 draws its 1 px border over the client
//! area, and on Windows 10 any positive top non-client inset makes DWM paint a full native
//! title bar over the window.
//!
//! Rune draws the caption buttons as elements (`titlebar::caption`), and this procedure answers
//! hit tests over them as `HTMINBUTTON`, `HTMAXBUTTON` and `HTCLOSE`. Windows 11 shows its snap
//! layouts flyout over a window's `HTMAXBUTTON`, so they have to be non-client hits; the
//! pointer over them then arrives as non-client messages, which this procedure turns into the
//! buttons' `CaptionState` and their actions (`WM_SYSCOMMAND`), never letting the default
//! procedure draw classic buttons over them. A press captures the mouse until its release, as
//! a native caption button does: dragging off cancels, dragging back resumes, and a release
//! anywhere ends it. A window without a minimize or maximize box gets no hit for that button,
//! so no flyout and no action.
//!
//! winit sizes the window from its client size with `AdjustWindowRectEx`, which counts the
//! title bar this frame removed: the minimum and maximum track sizes, the size for a new scale
//! (`WM_GETDPISCALEDSIZE`, which Windows' `WM_DPICHANGED` rect then follows) and
//! `request_inner_size` are corrected here to the frame's borders.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SUBCLASSPROC, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::runtime::{DragHit, WindowMenu, drag_hit_at};
use crate::titlebar::{Caption, CaptionButton, CaptionState};

const SUBCLASS: usize = 0x5255_4e46;
const DRAG_SUBCLASS: usize = 0x5255_4e44;
/// `WM_MOUSEMOVE`'s flag for the (logical) left button held.
const MK_LBUTTON: WPARAM = 0x0001;

/// A window's custom frame: installed for its life, removed as the window is destroyed.
pub(crate) struct CustomFrame {
    state: Rc<State>,
}

struct State {
    /// The titlebar's height in points, which the caption buttons take.
    height: Cell<f32>,
    /// Whether Rune draws and hit-tests the caption buttons (`Titlebar::controls`).
    controls: Cell<bool>,
    caption: Cell<CaptionState>,
    /// Windows' rect for the new scale while `WM_DPICHANGED` runs: winit's own `SetWindowPos`
    /// lands on it (`WM_WINDOWPOSCHANGING`), so the window moves and resizes once.
    dpi_rect: Cell<Option<RECT>>,
    /// Committed bare `.window_drag()` hit-test region (top-to-bottom, window points), updated on
    /// layout commit so `WM_NCHITTEST` answers `HTCAPTION` for native touch and mouse dragging.
    drag_hits: RefCell<Vec<DragHit>>,
}

impl CustomFrame {
    /// Takes the title bar off `window`, keeping its client size.
    pub(crate) fn install(window: &winit::window::Window, height: f32, controls: bool) -> Option<Self> {
        let hwnd = super::hwnd(window)?;
        let state = Rc::new(State {
            height: Cell::new(height),
            controls: Cell::new(controls),
            caption: Cell::new(CaptionState::Idle),
            dpi_rect: Cell::new(None),
            drag_hits: RefCell::new(Vec::new()),
        });
        // SAFETY: `hwnd` is a live window this thread owns, and `subclass` reclaims its data as an `Rc<State>` at `WM_NCDESTROY`.
        unsafe { SubclassRef::<State>::install(hwnd, Some(subclass), SUBCLASS, &state) }?;
        FRAMED.with(|f| f.borrow_mut().push(hwnd as usize));
        let before = client_size(hwnd);
        // SAFETY: Win32 calls on a live window this thread owns.
        unsafe {
            SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            let grown = client_size(hwnd).1 - before.1;
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            if grown != 0 && IsZoomed(hwnd) == 0 && GetWindowRect(hwnd, &mut r) != 0 {
                SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, r.right - r.left, r.bottom - r.top - grown, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            }
        }
        Some(Self { state })
    }

    /// The caption buttons as they are now.
    pub(crate) fn caption(&self, window: &winit::window::Window) -> Caption {
        match super::hwnd(window) {
            Some(hwnd) => self.state.caption(hwnd),
            None => Caption { hidden: !self.state.controls.get(), ..Caption::new(self.state.height.get()) },
        }
    }

    /// A new titlebar height (`Cx::titlebar_height`): the buttons and the band they hit-test.
    pub(crate) fn set_height(&self, height: f32) {
        self.state.height.set(height);
    }

    /// Whether Rune draws and hit-tests the caption buttons (`Titlebar::controls`).
    pub(crate) fn set_controls(&self, controls: bool) {
        if self.state.controls.replace(controls) != controls && !controls {
            self.state.caption.set(CaptionState::Idle);
        }
    }

    /// Publishes the committed bare `.window_drag()` hit-test region (window points).
    pub(crate) fn set_drag_hits(&self, hits: Vec<DragHit>) {
        let mut slot = self.state.drag_hits.borrow_mut();
        if *slot != hits { *slot = hits; }
    }
}

/// Last basis synced into Win32's `WM_NCHITTEST` drag-region list, so idle frames and animations
/// that do not move titlebar drag geometry do zero work.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DragHitSync {
    synced: bool,
    commits: u64,
    drag_hit_gen: u64,
    zoom_bits: u32,
    scale_bits: u32,
    viewport_bits: (u32, u32),
    no_drag: bool,
}

impl DragHitSync {
    /// Returns true only when layout committed, titlebar drag/overlapping hit geometry changed, or
    /// zoom, DPI scale, viewport size, or fullscreen/window-modal suppression changed.
    pub(crate) fn needs_update(&mut self, commits: u64, drag_hit_gen: u64, zoom: f32, scale: f32, viewport: (f32, f32), no_drag: bool) -> bool {
        let next = Self { synced: true, commits, drag_hit_gen, zoom_bits: zoom.to_bits(), scale_bits: scale.to_bits(), viewport_bits: (viewport.0.to_bits(), viewport.1.to_bits()), no_drag };
        let due = *self != next;
        if due { *self = next; }
        due
    }
}

/// Lightweight `WM_NCHITTEST` subclass for windows without [`CustomFrame`] (such as borderless
/// windows) that contain `.window_drag()` regions. Installed lazily on the first non-empty drag
/// region and removed automatically on `WM_NCDESTROY`.
pub(crate) struct DragRegions {
    hits: Rc<RefCell<Vec<DragHit>>>,
}

impl DragRegions {
    /// Installs the hit-test subclass on `window` with `hits`.
    pub(crate) fn install(window: &winit::window::Window, hits: Vec<DragHit>) -> Option<Self> {
        let hwnd = super::hwnd(window)?;
        let hits = Rc::new(RefCell::new(hits));
        // SAFETY: `hwnd` is a live window this thread owns, and `drag_subclass` reclaims its data as an `Rc<RefCell<Vec<DragHit>>>` at `WM_NCDESTROY`.
        unsafe { SubclassRef::<RefCell<Vec<DragHit>>>::install(hwnd, Some(drag_subclass), DRAG_SUBCLASS, &hits) }?;
        Some(Self { hits })
    }

    /// Updates the committed bare `.window_drag()` hit-test region (window points).
    pub(crate) fn set(&self, hits: Vec<DragHit>) {
        let mut slot = self.hits.borrow_mut();
        if *slot != hits { *slot = hits; }
    }
}

/// A subclass's `data`: the `Rc<T>` Windows keeps alive until the subclass is removed at `WM_NCDESTROY`.
struct SubclassRef<T>(*const T);

impl<T> SubclassRef<T> {
    /// Installs `procedure` over `hwnd` with a new strong reference to `value`, or `None` when Windows refuses it.
    ///
    /// # Safety
    /// `hwnd` is a live window this thread owns, and `procedure` reclaims its `dwrefdata` as a `SubclassRef::<T>` at `WM_NCDESTROY`.
    unsafe fn install(hwnd: HWND, procedure: SUBCLASSPROC, id: usize, value: &Rc<T>) -> Option<Self> {
        let ptr = Rc::into_raw(value.clone());
        // SAFETY: Windows keeps `ptr` as this subclass's data until `remove` reclaims it.
        if unsafe { SetWindowSubclass(hwnd, procedure, id, ptr as usize) } != 0 {
            return Some(Self(ptr));
        }
        // SAFETY: never handed to Windows.
        unsafe { drop(Rc::from_raw(ptr)) };
        None
    }

    /// # Safety
    /// `data` is the `dwrefdata` of a subclass installed by [`Self::install`].
    unsafe fn from_data(data: usize) -> Self {
        Self(data as *const T)
    }

    /// A strong reference for this callback, so a re-entrant `WM_NCDESTROY` cannot free it mid-frame.
    fn value(self) -> Rc<T> {
        // SAFETY: the subclass owns a live `Rc<T>` at its data until `WM_NCDESTROY`.
        unsafe { Rc::increment_strong_count(self.0); Rc::from_raw(self.0) }
    }

    /// # Safety
    /// `self` is that subclass's data and `hwnd` is its window.
    unsafe fn remove(self, hwnd: HWND, procedure: SUBCLASSPROC, id: usize) {
        // SAFETY: removes this subclass from the window it was set on.
        if unsafe { RemoveWindowSubclass(hwnd, procedure, id) } != 0 {
            // SAFETY: the subclass is gone, so this reclaims the strong reference `install` gave it.
            unsafe { drop(Rc::from_raw(self.0)) };
        }
    }
}

/// The non-client hit for `WM_NCHITTEST`: the default procedure's answer unless it is the client, else `client`'s for the point in client pixels.
///
/// # Safety
/// `hwnd` is a live window this thread owns and `lparam` is that message's point.
unsafe fn hit_code(hwnd: HWND, wparam: WPARAM, lparam: LPARAM, client: impl FnOnce(POINT) -> u32) -> LRESULT {
    // SAFETY: forwards the message to the next window procedure as documented.
    let hit = unsafe { DefSubclassProc(hwnd, WM_NCHITTEST, wparam, lparam) };
    if hit != HTCLIENT as LRESULT { return hit; }
    client(screen_to_client(hwnd, lparam)) as LRESULT
}

unsafe extern "system" fn drag_subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
    // SAFETY: `data` is this subclass's data, installed by `install`.
    let subclass_ref = unsafe { SubclassRef::<RefCell<Vec<DragHit>>>::from_data(data) };
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass; if it was still installed, reclaims the ref `install` gave it.
        unsafe {
            subclass_ref.remove(hwnd, Some(drag_subclass), DRAG_SUBCLASS);
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    let hits = subclass_ref.value();
    // SAFETY: reads the message's documented parameters on a live window this thread owns.
    unsafe {
        match message {
            WM_NCHITTEST => return hit_code(hwnd, wparam, lparam, |point| drag_hit_code(GetDpiForWindow(hwnd), point, &hits.borrow())),
            // Borderless windows do not open a blocking system menu from `DefWindowProc`.
            WM_NCRBUTTONUP if wparam == HTCAPTION as WPARAM => return 0,
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

/// Sizes `window`'s client area to `size` points, as `request_inner_size` would for a window
/// with this frame. False when it has none, for winit to do it.
pub(crate) fn request_inner_size(window: &winit::window::Window, size: (f32, f32)) -> bool {
    let Some(hwnd) = super::hwnd(window).filter(|&h| installed(h)) else { return false };
    let scale = window.scale_factor();
    let (w, h) = ((f64::from(size.0) * scale).round() as i32, (f64::from(size.1) * scale).round() as i32);
    // SAFETY: Win32 calls on a live window this thread owns.
    unsafe {
        let was_zoomed = super::placement::resize_hwnd_no_activate(hwnd, |target| outer_size(w, h, borders(target, GetDpiForWindow(target))));
        if was_zoomed && window.is_maximized() { super::placement::notify_restored_size(hwnd); }
    }
    true
}

/// Whether the window has a window menu (`WS_SYSMENU`) for Alt+Space to open.
pub(crate) fn has_window_menu(window: &winit::window::Window) -> bool {
    // SAFETY: reads the style of a live window.
    super::hwnd(window).is_some_and(|hwnd| unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32 & WS_SYSMENU != 0)
}

/// Opens the window menu and carries out what the user picks: at `at` (the click), as a right-click
/// on a native title bar does, or from the keyboard, as Alt+Space does. Both are posted, so the
/// menu's modal loop runs from the message loop rather than inside the event loop's handler,
/// where neither a quit (`crate::quit`) nor the windows' timers could run until it closed.
pub(crate) fn window_menu(window: &winit::window::Window, menu: WindowMenu, at: Option<(i32, i32)>) {
    let Some(hwnd) = super::hwnd(window) else { return };
    if menu == WindowMenu::Keyboard {
        // SAFETY: posts to a live window this thread owns.
        unsafe { PostMessageW(hwnd, WM_SYSCOMMAND, SC_KEYMENU as WPARAM, LPARAM::from(b' ')); }
        return;
    }
    // Where the click was, in desktop pixels; the pointer may have moved since.
    let Some((x, y)) = at.or_else(super::pointer_position) else { return };
    let id = NEXT_MENU.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Screen points fit 16 bits each, as in every mouse message's.
    let point = ((y as u16 as u32) << 16 | x as u16 as u32) as usize;
    // SAFETY: Win32 calls on a live window this thread owns; the subclass keeps no pointer.
    unsafe {
        if SetWindowSubclass(hwnd, Some(menu_procedure), id, point) == 0 { return; }
        if PostMessageW(hwnd, menu_message(), id, 0) == 0 {
            RemoveWindowSubclass(hwnd, Some(menu_procedure), id);
        }
    }
}

/// The top right corner of `hwnd`'s client area, in desktop pixels.
fn client_top_right(hwnd: HWND) -> Option<(i32, i32)> {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: plain queries on a live window this thread owns.
    unsafe {
        if GetClientRect(hwnd, &mut r) == 0 { return None; }
        let mut p = POINT { x: r.right, y: r.top };
        (ClientToScreen(hwnd, &mut p) != 0).then_some((p.x, p.y))
    }
}

/// Each posted window menu's subclass id, named in its message.
static NEXT_MENU: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

fn menu_message() -> u32 {
    static MESSAGE: OnceLock<u32> = OnceLock::new();
    // SAFETY: the name is NUL-terminated.
    *MESSAGE.get_or_init(|| unsafe { RegisterWindowMessageW(windows_sys::core::w!("Rune::WindowMenu")) })
}

unsafe extern "system" fn menu_procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM, id: usize, point: usize) -> LRESULT {
    if (message == menu_message() && w == id) || message == WM_NCDESTROY {
        // SAFETY: removes this subclass, on the window it was set on.
        unsafe { RemoveWindowSubclass(hwnd, Some(menu_procedure), id) };
        if message != WM_NCDESTROY {
            let (x, y) = ((point & 0xffff) as u16 as i16 as i32, (point >> 16 & 0xffff) as u16 as i16 as i32);
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| track_window_menu(hwnd, x, y))).ok();
            return 0;
        }
    }
    // SAFETY: passes every other message on.
    unsafe { DefSubclassProc(hwnd, message, w, l) }
}

/// Shows the window menu at screen point (`x`, `y`) until it closes, and carries out the pick.
fn track_window_menu(hwnd: HWND, x: i32, y: i32) {
    let Some(_modal) = crate::popup_menu::enter_menu_loop() else { return };
    // SAFETY: `IsWindow` safely validates whether `hwnd` still refers to a live window.
    if unsafe { IsWindow(hwnd) == 0 } { return; }
    let _turns = crate::popup_menu::turns(hwnd);
    // SAFETY: Win32 calls on a live window this thread owns and its own system menu.
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if menu.is_null() { return; }
        let zoomed = IsZoomed(hwnd) != 0;
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let enable = |item: u32, on: bool| { EnableMenuItem(menu, item, MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED }); };
        enable(SC_RESTORE, zoomed);
        enable(SC_MOVE, !zoomed);
        enable(SC_SIZE, !zoomed && style & WS_THICKFRAME != 0);
        enable(SC_MINIMIZE, style & WS_MINIMIZEBOX != 0);
        enable(SC_MAXIMIZE, !zoomed && style & WS_MAXIMIZEBOX != 0);
        enable(SC_CLOSE, true);
        SetMenuDefaultItem(menu, SC_CLOSE, 0);
        let picked = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | crate::popup_menu::layout(), x, y, 0, hwnd, std::ptr::null());
        if picked != 0 && IsWindow(hwnd) != 0 { PostMessageW(hwnd, WM_SYSCOMMAND, picked as WPARAM, 0); }
    }
}

thread_local! {
    /// The windows on this thread with a custom frame. (`GetWindowSubclass` would say, but the
    /// system's version 5 comctl32 exports it only by ordinal.)
    static FRAMED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn installed(hwnd: HWND) -> bool {
    FRAMED.with(|f| f.borrow().contains(&(hwnd as usize)))
}

unsafe extern "system" fn subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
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
                let params = super::nccalcsize::NcCalcSize::from_lparam(lparam);
                let (outer, old_client) = (params.rect(0), params.rect(2));
                DefSubclassProc(hwnd, message, wparam, lparam);
                let mut client = nccalcsize_restored(outer, params.rect(0));
                if IsZoomed(hwnd) != 0 { fit_maximized(hwnd, &outer, &mut client); }
                params.set_rect(0, client);
                if super::dpi_drag::wants_valid_rects(hwnd) {
                    params.set_valid_rects(client, old_client);
                    return WVR_VALIDRECTS as LRESULT;
                }
                return 0;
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
                state.set(hwnd, CaptionState::Pressed { button, over: true });
                SetCapture(hwnd);
                return 0;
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
                let info = super::minmaxinfo::MinMaxInfo::from_lparam(lparam);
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
        if self.caption.replace(caption) != caption { invalidate(hwnd); }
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

    /// The caption buttons as the window is now: which it has, and the pointer's state.
    fn caption(&self, hwnd: HWND) -> Caption {
        // SAFETY: reads a live window's state and style.
        let (zoomed, style) = unsafe { (IsZoomed(hwnd) != 0, GetWindowLongPtrW(hwnd, GWL_STYLE) as u32) };
        Caption {
            height: self.height.get(),
            state: self.caption.get(),
            maximized: zoomed,
            minimizable: style & WS_MINIMIZEBOX != 0,
            maximizable: style & WS_MAXIMIZEBOX != 0,
            hidden: !framed(hwnd) || !self.controls.get(),
            mirrored: crate::labels::rtl(),
            layout: None,
            edges: crate::titlebar::linux::Sides::NONE,
        }
    }
}

/// The caption buttons draw with the next frame: winit turns the paint into a redraw.
fn invalidate(hwnd: HWND) {
    // SAFETY: a Win32 call on a live window this thread owns.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0); }
}

/// A window with a title bar style, so not full screen.
fn framed(hwnd: HWND) -> bool {
    // SAFETY: reads the style of a live window.
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    style & WS_CAPTION == WS_CAPTION
}

/// How `CustomFrame::subclass` handles messages while `WS_CAPTION` is stripped (full screen).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UnframedAction {
    /// Suppress `WM_ERASEBKGND` so GDI never fills the redirection bitmap with the class brush.
    EraseHandled,
    /// Forward `WM_NCACTIVATE` with `lparam = -1` so `DefWindowProc` never repaints a classic frame.
    SuppressNcActivate,
    /// Forward unchanged (`WM_NCCALCSIZE`, `WM_NCHITTEST`, input, etc.).
    Forward,
}

fn unframed_action(message: u32) -> UnframedAction {
    match message {
        WM_ERASEBKGND => UnframedAction::EraseHandled,
        WM_NCACTIVATE => UnframedAction::SuppressNcActivate,
        _ => UnframedAction::Forward,
    }
}

fn caption_button(hit: WPARAM) -> Option<CaptionButton> {
    match hit as u32 {
        HTMINBUTTON => Some(CaptionButton::Minimize),
        HTMAXBUTTON => Some(CaptionButton::Maximize),
        HTCLOSE => Some(CaptionButton::Close),
        _ => None,
    }
}

fn client_point(lparam: LPARAM) -> POINT {
    POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 }
}

/// The point a non-client mouse message carries (`lparam`), in client pixels.
fn screen_to_client(hwnd: HWND, lparam: LPARAM) -> POINT {
    let mut point = client_point(lparam);
    // SAFETY: converts the message's screen point on a live window this thread owns.
    unsafe { ScreenToClient(hwnd, &mut point) };
    point
}

/// The window's place for a hit test at `point` in client pixels.
struct HitWindow {
    caption: Caption,
    width: i32,
    dpi: u32,
    edge: i32,
    zoomed: bool,
    resizable: bool,
    point: POINT,
}

fn hit_window(state: &State, hwnd: HWND, point: POINT) -> HitWindow {
    // SAFETY: Win32 calls on a live window this thread owns.
    let (dpi, zoomed, resizable) = unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        (GetDpiForWindow(hwnd), IsZoomed(hwnd) != 0, style & WS_THICKFRAME != 0)
    };
    HitWindow { caption: state.caption(hwnd), width: client_size(hwnd).0, dpi, edge: frame_thickness(dpi), zoomed, resizable, point }
}

/// What a point in client pixels hits: the top resize edge, a caption button, a `.window_drag()` region, or the client.
fn hit_test(state: &State, hwnd: HWND, point: POINT) -> u32 {
    client_hit(&hit_window(state, hwnd, point), &state.drag_hits.borrow())
}

fn client_hit(w: &HitWindow, drag_hits: &[DragHit]) -> u32 {
    let p = w.point;
    if !w.zoomed && w.resizable && p.y >= 0 && p.y < w.edge {
        return if p.x < w.edge { HTTOPLEFT } else if p.x >= w.width - w.edge { HTTOPRIGHT } else { HTTOP };
    }
    match button_at(&w.caption, w.width, w.dpi, p) {
        Some(CaptionButton::Minimize) => HTMINBUTTON,
        Some(CaptionButton::Maximize) => HTMAXBUTTON,
        Some(CaptionButton::Close) => HTCLOSE,
        None if in_caption_strip(&w.caption, w.width, w.dpi, p) => HTCLIENT,
        None => drag_hit_code(w.dpi, p, drag_hits),
    }
}

/// `HTCAPTION` when client pixel `point` at `dpi` lands on a bare `.window_drag()` region in
/// `drag_hits`, else `HTCLIENT`.
fn drag_hit_code(dpi: u32, point: POINT, drag_hits: &[DragHit]) -> u32 {
    if dpi == 0 || drag_hits.is_empty() { return HTCLIENT; }
    let scale = dpi as f32 / 96.0;
    if drag_hit_at(drag_hits, point.x as f32 / scale, point.y as f32 / scale) { HTCAPTION } else { HTCLIENT }
}

/// The drawn button a non-client mouse message (`hit`, at `lparam`'s screen point) is for: only
/// when `hit_test` would answer that hit there. A caption button the system reports anywhere
/// else, as over a native caption it draws, is not Rune's.
fn own_caption_button(state: &State, hwnd: HWND, hit: WPARAM, lparam: LPARAM) -> Option<CaptionButton> {
    caption_button(hit)?;
    owned_button(&hit_window(state, hwnd, screen_to_client(hwnd, lparam)), hit)
}

fn owned_button(w: &HitWindow, hit: WPARAM) -> Option<CaptionButton> {
    caption_button(hit).filter(|_| client_hit(w, &[]) == hit as u32)
}

fn button_at(caption: &Caption, width: i32, dpi: u32, point: POINT) -> Option<CaptionButton> {
    if dpi == 0 { return None; }
    let scale = dpi as f32 / 96.0;
    caption.hit(width as f32 / scale, scale, (point.x as f32 / scale, point.y as f32 / scale))
}

/// Whether `point` (client pixels) falls inside any drawn caption button slot, enabled or dimmed.
fn in_caption_strip(caption: &Caption, width: i32, dpi: u32, point: POINT) -> bool {
    if dpi == 0 { return false; }
    let scale = dpi as f32 / 96.0;
    let (x, y) = (point.x as f32 / scale, point.y as f32 / scale);
    caption.rects(width as f32 / scale, scale)
        .any(|(_, [rx, ry, rw, rh])| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
}

/// The enabled caption button under a point in client pixels.
fn caption_hit(state: &State, hwnd: HWND, point: POINT) -> Option<CaptionButton> {
    // SAFETY: reads a live window's scale.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    button_at(&state.caption(hwnd), client_size(hwnd).0, dpi, point)
}

/// The sizing border's thickness: the top resize edge, and how far a maximized window's top
/// hangs off the display.
fn frame_thickness(dpi: u32) -> i32 {
    // SAFETY: reads system metrics.
    unsafe { GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi) }
}

/// What a restored custom frame adds around its client area given the standard frame's
/// `borders`: keeps the invisible side and bottom resize borders and leaves a 0 top inset,
/// which Windows 10 requires so DWM does not paint a full native title bar.
fn custom_borders(standard: RECT) -> RECT {
    RECT { top: 0, ..standard }
}

/// Restored client rect for `WM_NCCALCSIZE`: keeps the side and bottom borders computed by the
/// default procedure (`def_client`) and restores the top edge to `outer.top` (0 top inset).
fn nccalcsize_restored(outer: RECT, def_client: RECT) -> RECT {
    RECT { top: outer.top, ..def_client }
}

/// Outer window size `(width, height)` in pixels for a restored custom-framed window whose
/// client area is `(w, h)` and whose standard frame adds `standard`.
fn outer_size(w: i32, h: i32, standard: RECT) -> (i32, i32) {
    let b = custom_borders(standard);
    (w + b.left + b.right, h + b.top + b.bottom)
}

/// Outer window size for `WM_GETDPISCALEDSIZE` when scaling a restored client size `(w, h)`
/// from `old_dpi` to `new_dpi`, with standard frame borders `new_standard` at `new_dpi`.
fn dpi_scaled_outer_size(w: i32, h: i32, old_dpi: u32, new_dpi: u32, new_standard: RECT) -> SIZE {
    let ratio = f64::from(new_dpi) / f64::from(old_dpi.max(1));
    let (cx, cy) = outer_size((f64::from(w) * ratio).round() as i32, (f64::from(h) * ratio).round() as i32, new_standard);
    SIZE { cx, cy }
}

/// Corrects a `WM_GETMINMAXINFO` track height that winit sized for a standard title bar
/// (`after != before`) by subtracting the removed top frame height (`standard.top`).
fn adjust_track_height(before: i32, after: i32, standard: RECT) -> i32 {
    if after == before { return after; }
    let removed = standard.top - custom_borders(standard).top;
    (after - removed).max(1)
}

/// What the window's frame adds around its client area while it is restored, at `dpi`, each
/// edge as a positive width: a custom frame keeps the standard frame's sides and bottom and
/// leaves a 0 top inset so Windows 10 DWM does not paint a native title bar.
pub(super) fn restored_borders(hwnd: HWND, dpi: u32) -> RECT {
    let b = borders(hwnd, dpi);
    if !installed(hwnd) || !framed(hwnd) { return b; }
    custom_borders(b)
}

/// What a standard frame adds around the client area at `dpi`, each edge as a positive width,
/// including the attached Win32 menu bar height (`bMenu = TRUE`) when the window has one.
fn borders(hwnd: HWND, dpi: u32) -> RECT {
    // SAFETY: reads a live window's styles and menu attachment state.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let has_menu = (style & WS_CHILD) == 0 && !GetMenu(hwnd).is_null();
        borders_for_styles(style, ex, has_menu, dpi)
    }
}

/// Non-client border thicknesses at `dpi` for a window with `style`, `ex`, and `has_menu`.
pub(super) fn borders_for_styles(style: u32, ex: u32, has_menu: bool, dpi: u32) -> RECT {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: pure Win32 calculation into stack `RECT`.
    unsafe {
        AdjustWindowRectExForDpi(&mut r, style, i32::from(has_menu), ex, dpi);
    }
    RECT { left: -r.left, top: -r.top, right: r.right, bottom: r.bottom }
}

/// A maximized window hangs its frame off the display: the client area starts below the top
/// that hangs off, and leaves a pixel at an edge with an auto-hiding taskbar so the pointer
/// can still bring it up. `outer` is the window's new rect, on the display it maximizes on,
/// which may not be the one it is on yet.
fn fit_maximized(hwnd: HWND, outer: &RECT, client: &mut RECT) {
    // SAFETY: Win32 calls on a live window, its monitor and the shell's app bars.
    unsafe {
        client.top += frame_thickness(GetDpiForWindow(hwnd));
        let monitor = MonitorFromRect(outer, MONITOR_DEFAULTTONEAREST);
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(monitor, &mut info) == 0 { return; }
        for edge in [ABE_TOP, ABE_LEFT, ABE_BOTTOM, ABE_RIGHT] {
            let mut bar: APPBARDATA = std::mem::zeroed();
            bar.cbSize = size_of::<APPBARDATA>() as u32;
            bar.uEdge = edge;
            bar.rc = info.rcMonitor;
            let found = SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut bar) as HWND;
            if found.is_null() || IsWindow(found) == 0 { continue; }
            match edge {
                ABE_TOP => client.top += 1,
                ABE_LEFT => client.left += 1,
                ABE_BOTTOM => client.bottom -= 1,
                _ => client.right -= 1,
            }
        }
    }
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: fills `r` for a live window.
    unsafe { GetClientRect(hwnd, &mut r); }
    (r.right - r.left, r.bottom - r.top)
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
