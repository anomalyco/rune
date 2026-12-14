//! Native overlay window styles, hit testing, and pointer observation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use super::{
    clicks, cloak, dark_mode, hwnd, last_error, layered, pointer_position, press_point,
    set_hwnd_exclude_from_capture, touch_input,
};
use crate::input::pointer_observer::FollowMode;
use crate::{OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};

struct Input {
    hwnd: HWND,
    regions: RefCell<Vec<[f32; 4]>>,
    scale: Cell<f32>,
    clicks: RefCell<VecDeque<clicks::Click>>,
    captured: Cell<bool>,
    visible: Cell<bool>,
    input: Cell<OverlayInput>,
    follow: Cell<FollowMode>,
    level: OverlayLevel,
    /// Fading out (`OverlayWindow::fade`): every click goes through.
    fading: Cell<bool>,
    /// Whether an active Windows 11 DWM system backdrop requires `WS_ACTIVECAPTION` asserted
    /// so DWM paints live material instead of its flat unfocused fallback.
    backdrop_active: Cell<bool>,
}
impl Input {
    fn track(&self) -> bool { self.input.get() == OverlayInput::Regions || self.follow.get().is_active() }
    fn continuous_click_through(&self) -> bool {
        self.input.get() == OverlayInput::None && self.follow.get() == FollowMode::Continuous
    }
    #[allow(unsafe_code)]
    fn local(&self, mut point: POINT) -> (f32, f32) {
        // SAFETY: `self.hwnd` is a live window owned by this thread and `point` is a valid local `POINT`.
        unsafe { windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut point); }
        (point.x as f32 / self.scale.get(), point.y as f32 / self.scale.get())
    }
    fn hit(&self, point: (f32, f32)) -> bool {
        !self.fading.get() && (self.captured.get() || match self.input.get() {
            OverlayInput::All => true,
            OverlayInput::Regions => self.regions.borrow().iter().any(|r| crate::overlay::options::contains(*r, point.0, point.1)),
            _ => false,
        })
    }
    #[allow(unsafe_code)]
    fn observe(&self, point: POINT) {
        if !self.visible.get() { return; }
        let local = self.local(point);
        {
            // SAFETY: `self.hwnd` is a live window owned by this thread; `GWL_EXSTYLE` toggles `WS_EX_TRANSPARENT`.
            unsafe {
                let style = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
                let next = if self.hit(local) { style & !WS_EX_TRANSPARENT } else { style | WS_EX_TRANSPARENT };
                if next != style { SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next as isize); }
            }
        }
    }
}

const SUBCLASS_ID: usize = 0x52554e45;

thread_local! {
    static INPUTS: RefCell<Vec<Rc<Input>>> = const { RefCell::new(Vec::new()) };
}

/// Synchronizes win32k/DWM's `WS_ACTIVECAPTION` frame bit directly through `DefWindowProcW`
/// without routing a synthetic `WM_NCACTIVATE` through winit's WndProc (which would corrupt
/// winit's `is_active` / `WindowEvent::Focused` tracking). Passing `lparam = -1` suppresses
/// classic non-client painting.
#[allow(unsafe_code)]
unsafe fn sync_nc_active(hwnd: HWND, active: bool) {
    if active {
        // SAFETY: `hwnd` is a live window owned by this thread; `DefWindowProcW` sets
        // `WS_ACTIVECAPTION` directly without repainting classic chrome or invoking winit.
        let _ = unsafe { DefWindowProcW(hwnd, WM_NCACTIVATE, 1, -1) };
    } else {
        // SAFETY: `GetActiveWindow` is safe on any thread.
        let is_really_active = unsafe { GetActiveWindow() == hwnd };
        if !is_really_active {
            // SAFETY: `hwnd` is a live inactive window owned by this thread; clears the synthetic
            // `WS_ACTIVECAPTION` bit directly without repainting classic chrome or invoking winit.
            let _ = unsafe { DefWindowProcW(hwnd, WM_NCACTIVATE, 0, -1) };
        }
    }
}

#[allow(unsafe_code)]
unsafe extern "system" fn subclass(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, data: usize) -> LRESULT {
    let ptr = data as *const Input;
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass; if it was still installed, reclaims the ref `new` gave it.
        unsafe {
            if RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(ptr));
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }
    // Hold a strong ref across `DefSubclassProc` so dropping `OverlayWindow` re-entrantly
    // cannot free `Input` while this frame is still on the stack.
    // SAFETY: `ptr` is the live `Rc<Input>` owned by the subclass until removal.
    let input: Rc<Input> = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match message {
        WM_NCHITTEST => {
            let p = POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 };
            return if input.hit(input.local(p)) { HTCLIENT as LRESULT } else { HTTRANSPARENT as LRESULT };
        }
        WM_NCACTIVATE if input.backdrop_active.get() => {
            // Let winit observe the genuine activation transition first without painting classic chrome.
            // SAFETY: `hwnd` is a live window owned by this thread; `lparam = -1` suppresses
            // classic non-client painting while forwarding the genuine `wparam` down the chain.
            let _ = unsafe { DefSubclassProc(hwnd, WM_NCACTIVATE, wparam, -1) };
            if wparam == 0 {
                // Re-assert WS_ACTIVECAPTION in win32k/DWM directly, bypassing winit's WndProc,
                // and return 1 (TRUE) so Win32 never blocks another window's activation.
                // SAFETY: `hwnd` is a live window owned by this thread; calling `DefWindowProcW`
                // directly updates DWM frame state without mutating winit's focus tracking.
                let _ = unsafe { DefWindowProcW(hwnd, WM_NCACTIVATE, 1, -1) };
            }
            return 1;
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
            let down = message != WM_LBUTTONUP;
            input.captured.set(down);
            let point = (lparam as i16 as f32 / input.scale.get(), (lparam >> 16) as i16 as f32 / input.scale.get());
            input.clicks.borrow_mut().push_back((down, point));
        }
        WM_CAPTURECHANGED => input.captured.set(false),
        _ => {}
    }
    let refresh_theme = message == WM_SETTINGCHANGE && dark_mode::should_refresh_color_policy(lparam);
    if message == WM_SETTINGCHANGE {
        crate::platform::scroll_bars::notify_wm_setting_change();
    }
    #[cfg(feature = "windows-system-material")]
    if matches!(message, WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
        crate::system_material::windows::notify_wm_setting_change();
    }
    if refresh_theme {
        dark_mode::with_system_theme_query_and_flush(|| {
            crate::platform::accent::on_windows_setting_change();
            // SAFETY: forwards the unhandled message to the next procedure in this window's subclass chain.
            unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
        })
    } else {
        if matches!(message, WM_SYSCOLORCHANGE | WM_THEMECHANGED) {
            crate::platform::accent::on_windows_setting_change();
        }
        // SAFETY: forwards the unhandled message to the next procedure in this window's subclass chain.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

/// Per-window input owner; the shared low-level hook observes but never consumes events.
pub(crate) struct OverlayWindow {
    watch: Option<crate::platform::win32::pointer::MouseWatch>,
    wake: Option<crate::Waker>,
    input: Rc<Input>,
    observing: bool,
    exclusion: OverlaySupport,
    keys: crate::KeyPolicy,
    /// When true, the window presents via `UpdateLayeredWindowIndirect` (`ULW_ALPHA`) and
    /// must never call `SetLayeredWindowAttributes`.
    layered_cpu: bool,
}
impl OverlayWindow {
    pub fn new(window: &winit::window::Window, interactive: bool, options: &OverlayOptions, wake: Option<crate::Waker>) -> Result<Self, String> {
        Self::new_with_mode(window, interactive, options, wake, false)
    }
    pub fn new_layered_cpu(window: &winit::window::Window, interactive: bool, options: &OverlayOptions, wake: Option<crate::Waker>) -> Result<Self, String> {
        Self::new_with_mode(window, interactive, options, wake, true)
    }
    #[allow(unsafe_code)]
    fn new_with_mode(window: &winit::window::Window, interactive: bool, options: &OverlayOptions, wake: Option<crate::Waker>, layered_cpu: bool) -> Result<Self, String> {
        let hwnd = hwnd(window).ok_or("the overlay window has no Win32 handle")?;
        let mode = options.input.resolved(interactive);
        if layered_cpu { overlay_styles_layered_cpu(hwnd, mode, options.keys); }
        else { overlay_styles(hwnd, mode, options.keys)?; }
        let exclusion = if options.exclude_from_capture {
            if set_hwnd_exclude_from_capture(hwnd, true) { OverlaySupport::Requested } else { OverlaySupport::Failed }
        } else { OverlaySupport::Unknown };
        let input = Rc::new(Input { hwnd, regions: RefCell::default(), scale: Cell::new(window.scale_factor() as f32), clicks: RefCell::default(), captured: Cell::new(false), visible: Cell::new(false), input: Cell::new(mode), follow: Cell::new(FollowMode::from_options(options)), level: options.level, fading: Cell::new(false), backdrop_active: Cell::new(false) });
        let data = Rc::into_raw(input.clone());
        // SAFETY: `data` is reclaimed exactly once, either by `Drop` or by `WM_NCDESTROY`,
        // whichever succeeds in removing the subclass.
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, data as usize) } == 0 {
            // SAFETY: `SetWindowSubclass` failed, so no subclass took ownership of `data`; reclaim the `Rc` created by `into_raw` above.
            unsafe { drop(Rc::from_raw(data)); }
            return Err(format!("SetWindowSubclass failed: {}", last_error()));
        }
        press_point::install_hwnd(hwnd);
        touch_input::install_hwnd(hwnd);
        Ok(Self { input, observing: false, exclusion, watch: None, wake, keys: options.keys, layered_cpu })
    }
    pub fn capture_exclusion(&self) -> OverlaySupport { self.exclusion }
    pub fn set_capture_exclusion(&mut self, exclude: bool) -> OverlaySupport {
        let applied = set_hwnd_exclude_from_capture(self.input.hwnd, exclude);
        self.exclusion = match (exclude, applied) { (true, true) => OverlaySupport::Requested, (true, false) => OverlaySupport::Failed, (false, _) => OverlaySupport::Unknown };
        self.exclusion
    }
    pub fn global_pointer(&self) -> OverlaySupport {
        if self.input.track() && self.watch.as_ref().is_none_or(|w| !w.supported()) { OverlaySupport::Failed }
        else { OverlaySupport::Supported }
    }
    pub fn take_pointer(&self) -> Option<(Option<(f32, f32)>, (i32, i32))> {
        let (x, y) = self.watch.as_ref()?.take()?;
        if self.input.continuous_click_through() {
            return Some((None, (x, y)));
        }
        self.input.observe(POINT { x, y });
        Some((Some(self.input.local(POINT { x, y })), (x, y)))
    }
    pub fn set_input(&mut self, input: OverlayInput) {
        self.input.input.set(input);
        self.refresh_watch();
        self.observe_current();
    }
    pub fn set_follow_mode(&mut self, follow: FollowMode) {
        self.input.follow.set(follow);
        self.refresh_watch();
    }

    fn current_pointer(&self) -> Option<(i32, i32)> {
        match &self.watch {
            Some(watch) => watch.current_point(),
            None => pointer_position(),
        }
    }
    fn observe_current(&self) {
        if let Some((x, y)) = self.current_pointer() { self.input.observe(POINT { x, y }); }
    }
    fn sync_watch_geometry(&self) {
        let Some(watch) = &self.watch else { return };
        if self.input.continuous_click_through() {
            watch.geometry_continuous();
        } else {
            watch.geometry(self.input.hwnd, self.input.follow.get());
        }
    }
    fn refresh_watch(&mut self) {
        if self.input.visible.get() && self.input.track() {
            if self.watch.is_none() { self.watch = Some(crate::platform::win32::pointer::MouseWatch::new(self.wake.clone())); }
            self.sync_watch_geometry();
        } else { self.watch.take(); }
    }
    pub fn take_click(&self, down: bool) -> Option<(f32, f32)> {
        clicks::take_click(&mut self.input.clicks.borrow_mut(), down)
    }
    /// Clears native pointer capture when an OS drag takes over mouse-up.
    pub fn pointer_released(&self) {
        self.input.captured.set(false);
        self.observe_current();
    }
    /// Refreshes the mouse hook's cached window rect and click-through state after a move or resize.
    pub fn update_geometry(&self) {
        if self.input.continuous_click_through() {
            self.sync_watch_geometry();
            return;
        }
        self.sync_watch_geometry();
        self.observe_current();
    }
    pub fn set_regions(&self, regions: &[[f32; 4]], scale: f32) {
        self.input.scale.set(scale);
        if self.input.regions.borrow().as_slice() != regions { *self.input.regions.borrow_mut() = regions.to_vec(); }
        self.sync_watch_geometry();
        if let Some((x, y)) = self.current_pointer() {
            self.input.observe(POINT { x, y });
            if let Some(watch) = &self.watch { watch.observe((x, y)); }
        }
    }
    /// Puts the window on screen without activating it, above other topmost windows. Rune shows
    /// and hides overlays with Win32 calls alone: winit never sees either, and a winit
    /// visibility change would also reset these styles. Errs when Windows leaves it hidden.
    #[allow(unsafe_code)]
    pub fn show(&mut self) -> Result<(), String> {
        let hwnd = self.input.hwnd;
        // Opaque again, after any fade-out.
        self.input.fading.set(false);
        if self.layered_cpu { overlay_styles_layered_cpu(hwnd, self.input.input.get(), self.keys); }
        else { overlay_styles(hwnd, self.input.input.get(), self.keys)?; }
        // SAFETY: Win32 calls on a live window owned by this thread.
        let visible = unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            IsWindowVisible(hwnd) != 0
        };
        if !visible { return Err("ShowWindow left the overlay window hidden".into()); }
        let mut cloaked = 0u32;
        // SAFETY: DWMWA_CLOAKED writes one u32 into `cloaked`.
        let read = unsafe {
            windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute(hwnd, windows_sys::Win32::Graphics::Dwm::DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4)
        };
        if read >= 0 && cloaked != 0 { return Err(format!("Windows cloaked the overlay window (DWMWA_CLOAKED {cloaked:#x})")); }
        self.input.visible.set(true);
        if self.input.backdrop_active.get() {
            // SAFETY: `hwnd` is a live visible overlay window owned by this thread.
            unsafe { sync_nc_active(hwnd, true) };
        }
        raise_levels();
        if !self.observing {
            INPUTS.with(|inputs| inputs.borrow_mut().push(self.input.clone()));
            self.refresh_watch();
            self.observing = true;
        }
        self.observe_current();
        Ok(())
    }
    /// Gives the shown window the foreground and the keys, for `request_keys`, when Windows lets
    /// this process take the foreground (it just had the user's input, or was given the right);
    /// otherwise the window stays as it is and takes the keys when clicked. False when its policy
    /// takes no keys or this process may not take the foreground.
    pub fn request_keys(&self) -> bool {
        self.input.visible.get() && crate::overlay::keys::can_take_keys(self.keys) && cloak::take_foreground(self.input.hwnd)
    }
    /// Keeps the shown window up at `alpha` (255 opaque) while it fades out, taking no clicks.
    #[allow(unsafe_code)]
    pub fn fade(&self, alpha: u8) {
        if !self.input.fading.replace(true) { self.observe_current(); }
        if self.layered_cpu { return; }
        #[cfg(feature = "windows-system-material")]
        if crate::system_material::windows::overlay_no_layered() { return; }
        // SAFETY: a Win32 call on a live layered window owned by this thread.
        unsafe { SetLayeredWindowAttributes(self.input.hwnd, 0, alpha, LWA_ALPHA); }
    }
    /// Updates whether this overlay keeps `WS_ACTIVECAPTION` asserted for Windows 11 DWM
    /// system backdrops (`WindowBackdrop::Mica` / `MicaAlt` / `Acrylic`).
    #[allow(unsafe_code)]
    pub fn set_backdrop_active(&self, active: bool) {
        if self.input.backdrop_active.replace(active) != active && self.input.visible.get() {
            // SAFETY: `self.input.hwnd` is a live visible overlay window owned by this thread.
            unsafe { sync_nc_active(self.input.hwnd, active) };
        }
    }
    #[allow(unsafe_code)]
    pub fn hide(&mut self) {
        // SAFETY: a Win32 call on a live window owned by this thread.
        unsafe { ShowWindow(self.input.hwnd, SW_HIDE); }
        self.input.visible.set(false);
        self.input.captured.set(false);
        self.watch.take();
        self.input.clicks.borrow_mut().clear();
        if !self.observing { return; }
        INPUTS.with(|inputs| inputs.borrow_mut().retain(|i| !Rc::ptr_eq(i, &self.input)));
        self.observing = false;
    }
}
impl Drop for OverlayWindow {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        self.hide();
        // SAFETY: removes the subclass installed in `new`; if it was still installed (not already
        // removed by `WM_NCDESTROY`), reclaims the `Rc` reference owned by the subclass.
        unsafe {
            if RemoveWindowSubclass(self.input.hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(Rc::as_ptr(&self.input)));
            }
        }
    }
}

/// A layered, topmost tool window that never activates, unless its policy takes keys
/// (`KeyPolicy::OnDemand`: a click or `request_keys` activates it); unless `mode` takes every
/// click, every click goes through (`Input::observe` lifts that over input regions). Windows composes a
/// layered window, its DirectComposition content included, only once it has layered
/// attributes: without them it stays invisible however often it is shown (#510 in Hex).
/// Opaque attributes leave the content's own alpha as the only transparency.
#[allow(unsafe_code)]
fn overlay_styles(hwnd: HWND, mode: OverlayInput, keys: crate::KeyPolicy) -> Result<(), String> {
    let through = if mode == OverlayInput::All { 0 } else { WS_EX_TRANSPARENT };
    let no_activate = if crate::overlay::keys::can_take_keys(keys) { 0 } else { WS_EX_NOACTIVATE };
    #[cfg(feature = "windows-system-material")]
    let skip_layered = crate::system_material::windows::overlay_no_layered();
    #[cfg(not(feature = "windows-system-material"))]
    let skip_layered = false;
    // SAFETY: style changes on a live window owned by this thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let base = if skip_layered { style & !WS_EX_LAYERED } else { style | WS_EX_LAYERED };
        let next = base | no_activate | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | through;
        if next != style { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize); }
        if !skip_layered && SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA) == 0 {
            return Err(format!("SetLayeredWindowAttributes failed: {}", last_error()));
        }
    }
    Ok(())
}

/// Style setup for a CPU layered overlay (`UpdateLayeredWindowIndirect` + `ULW_ALPHA`): sets
/// `WS_EX_LAYERED` without `WS_EX_NOREDIRECTIONBITMAP` and never calls
/// `SetLayeredWindowAttributes`.
#[allow(unsafe_code)]
fn overlay_styles_layered_cpu(hwnd: HWND, mode: OverlayInput, keys: crate::KeyPolicy) {
    // SAFETY: style changes on a live window owned by this thread.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let next = layered::overlay_layered_ex_style(style, mode, keys);
        if next != style { SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next as isize); }
    }
}

/// Whether `hwnd` is a shown overlay's window, whatever its `KeyPolicy`.
pub(crate) fn is_overlay(hwnd: HWND) -> bool {
    INPUTS.with(|inputs| inputs.borrow().iter().any(|input| input.hwnd == hwnd))
}

/// Keeps shown overlays above one another by level.
#[allow(unsafe_code)]
fn raise_levels() {
    let inputs = INPUTS.with(|inputs| inputs.borrow().clone());
    for level in [OverlayLevel::Status, OverlayLevel::AboveStatus, OverlayLevel::AboveOverlays] {
        for input in &inputs {
            if input.visible.get() && input.level == level {
                // SAFETY: a Win32 call on a live window owned by this thread.
                unsafe { SetWindowPos(input.hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
            }
        }
    }
}

#[cfg(test)]
#[path = "overlay_window_tests.rs"]
mod tests;
