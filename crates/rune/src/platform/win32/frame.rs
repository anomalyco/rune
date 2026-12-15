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

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect, ScreenToClient};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi};
use windows_sys::Win32::UI::Shell::{ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, DefSubclassProc, RemoveWindowSubclass, SHAppBarMessage, SUBCLASSPROC, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::runtime::{DragHit, DragHitKind, drag_hit_at};
use crate::titlebar::{Caption, CaptionButton, CaptionState};

mod menu;
mod procedure;

pub(crate) use menu::{has_window_menu, window_menu};
use procedure::subclass;

const SUBCLASS: usize = 0x5255_4e46;
const DRAG_SUBCLASS: usize = 0x5255_4e44;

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
    /// Committed bare `.window_drag()` / `.window_drag_only()` hit-test region (top-to-bottom,
    /// window points), updated on layout commit so `WM_NCHITTEST` answers `HTCAPTION` for native
    /// touch and mouse dragging.
    drag_hits: RefCell<Vec<DragHit>>,
    /// Tracks whether the previous `HTCAPTION` press allowed double-click zoom so cross-region
    /// `window_drag_only()` -> `window_drag()` double-clicks never maximize.
    caption_dblclk: CaptionDoubleClickGuard,
}

/// Tracks whether the previous `WM_NCLBUTTONDOWN` on `HTCAPTION` allowed double-click zoom, so
/// a fast cross-region `window_drag_only()` -> `window_drag()` double-click within Windows'
/// native slop never maximizes or restores the window.
struct CaptionDoubleClickGuard {
    last_allows: Cell<bool>,
}

impl CaptionDoubleClickGuard {
    fn new() -> Self {
        Self { last_allows: Cell::new(true) }
    }

    fn note_nc_down(&self, wparam: WPARAM, dpi: u32, point: POINT, drag_hits: &[DragHit]) {
        let allows = if wparam == HTCAPTION as WPARAM {
            !suppress_caption_double_click(dpi, point, drag_hits)
        } else {
            true
        };
        self.last_allows.set(allows);
    }

    fn note_client_down(&self) {
        self.last_allows.set(true);
    }

    fn should_suppress_dblclk(&self, wparam: WPARAM, dpi: u32, point: POINT, drag_hits: &[DragHit]) -> bool {
        if wparam != HTCAPTION as WPARAM {
            return false;
        }
        let first_allowed = self.last_allows.replace(true);
        !first_allowed || suppress_caption_double_click(dpi, point, drag_hits)
    }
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
            caption_dblclk: CaptionDoubleClickGuard::new(),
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

struct DragRegionsState {
    hits: RefCell<Vec<DragHit>>,
    caption_dblclk: CaptionDoubleClickGuard,
}

/// Lightweight `WM_NCHITTEST` subclass for windows without [`CustomFrame`] (such as borderless
/// windows) that contain `.window_drag()` / `.window_drag_only()` regions. Installed lazily on
/// the first non-empty drag region and removed automatically on `WM_NCDESTROY`.
pub(crate) struct DragRegions {
    state: Rc<DragRegionsState>,
}

impl DragRegions {
    /// Installs the hit-test subclass on `window` with `hits`.
    pub(crate) fn install(window: &winit::window::Window, hits: Vec<DragHit>) -> Option<Self> {
        let hwnd = super::hwnd(window)?;
        let state = Rc::new(DragRegionsState {
            hits: RefCell::new(hits),
            caption_dblclk: CaptionDoubleClickGuard::new(),
        });
        // SAFETY: `hwnd` is a live window this thread owns, and `drag_subclass` reclaims its data as an `Rc<DragRegionsState>` at `WM_NCDESTROY`.
        unsafe { SubclassRef::<DragRegionsState>::install(hwnd, Some(drag_subclass), DRAG_SUBCLASS, &state) }?;
        Some(Self { state })
    }

    /// Updates the committed bare `.window_drag()` / `.window_drag_only()` hit-test region (window points).
    pub(crate) fn set(&self, hits: Vec<DragHit>) {
        let mut slot = self.state.hits.borrow_mut();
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
    let subclass_ref = unsafe { SubclassRef::<DragRegionsState>::from_data(data) };
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass; if it was still installed, reclaims the ref `install` gave it.
        unsafe {
            subclass_ref.remove(hwnd, Some(drag_subclass), DRAG_SUBCLASS);
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    let state = subclass_ref.value();
    // SAFETY: reads the message's documented parameters on a live window this thread owns.
    unsafe {
        match message {
            WM_NCHITTEST => return hit_code(hwnd, wparam, lparam, |point| drag_hit_code(GetDpiForWindow(hwnd), point, &state.hits.borrow())),
            WM_NCLBUTTONDOWN => {
                state.caption_dblclk.note_nc_down(wparam, GetDpiForWindow(hwnd), screen_to_client(hwnd, lparam), &state.hits.borrow());
            }
            WM_NCLBUTTONDBLCLK
                if state.caption_dblclk.should_suppress_dblclk(
                    wparam,
                    GetDpiForWindow(hwnd),
                    screen_to_client(hwnd, lparam),
                    &state.hits.borrow(),
                ) =>
            {
                return 0;
            }
            WM_LBUTTONDOWN => {
                state.caption_dblclk.note_client_down();
            }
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

thread_local! {
    /// The windows on this thread with a custom frame. (`GetWindowSubclass` would say, but the
    /// system's version 5 comctl32 exports it only by ordinal.)
    static FRAMED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn installed(hwnd: HWND) -> bool {
    FRAMED.with(|f| f.borrow().contains(&(hwnd as usize)))
}

impl State {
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
            system_bar: false,
        }
    }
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

/// Classifies client pixel `point` at `dpi` against `drag_hits`.
fn drag_hit_kind(dpi: u32, point: POINT, drag_hits: &[DragHit]) -> DragHitKind {
    if dpi == 0 || drag_hits.is_empty() { return DragHitKind::Client; }
    let scale = dpi as f32 / 96.0;
    drag_hit_at(drag_hits, point.x as f32 / scale, point.y as f32 / scale)
}

/// `HTCAPTION` when client pixel `point` at `dpi` lands on a bare `.window_drag()` or
/// `.window_drag_only()` region in `drag_hits`, else `HTCLIENT`.
fn drag_hit_code(dpi: u32, point: POINT, drag_hits: &[DragHit]) -> u32 {
    match drag_hit_kind(dpi, point, drag_hits) {
        DragHitKind::Caption { .. } => HTCAPTION,
        DragHitKind::Client => HTCLIENT,
    }
}

/// Whether `WM_NCLBUTTONDBLCLK` on `HTCAPTION` at client pixel `point` must be suppressed
/// because the point landed on an [`El::window_drag_only`](crate::El::window_drag_only) region.
fn suppress_caption_double_click(dpi: u32, point: POINT, drag_hits: &[DragHit]) -> bool {
    matches!(drag_hit_kind(dpi, point, drag_hits), DragHitKind::Caption { double_click: false })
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
