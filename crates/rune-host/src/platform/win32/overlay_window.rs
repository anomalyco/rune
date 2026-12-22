//! Native overlay window styles, hit testing, and pointer observation.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use rune_win32::Win32::UI::WindowsAndMessaging::*;
use winit::platform::windows::{Win32Next, Win32OverlayHook, WindowExtWindows, set_hwnd_overlay_hook};

use super::{
    clicks, cloak, dark_mode, hwnd, last_error, layered, pointer_position, press_point,
    set_hwnd_exclude_from_capture, touch_input,
};
use crate::input::pointer_observer::FollowMode;
use crate::{OverlayInput, OverlayLevel, OverlayOptions, OverlaySupport};

#[doc(hidden)] pub struct Input {
    #[doc(hidden)] pub hwnd: HWND,
    #[doc(hidden)] pub regions: RefCell<Vec<[f32; 4]>>,
    #[doc(hidden)] pub scale: Cell<f32>,
    #[doc(hidden)] pub clicks: RefCell<VecDeque<clicks::Click>>,
    #[doc(hidden)] pub captured: Cell<bool>,
    #[doc(hidden)] pub visible: Cell<bool>,
    #[doc(hidden)] pub input: Cell<OverlayInput>,
    #[doc(hidden)] pub follow: Cell<FollowMode>,
    #[doc(hidden)] pub level: OverlayLevel,
    /// Fading out (`OverlayWindow::fade`): every click goes through.
    #[doc(hidden)] pub fading: Cell<bool>,
    /// Whether an active Windows 11 DWM system backdrop requires `WS_ACTIVECAPTION` asserted
    /// so DWM paints live material instead of its flat unfocused fallback.
    #[doc(hidden)] pub backdrop_active: Cell<bool>,
    #[doc(hidden)] pub destroyed: Cell<bool>,
}
impl Input {
    fn track(&self) -> bool { self.input.get() == OverlayInput::Regions || self.follow.get().is_active() }
    fn continuous_click_through(&self) -> bool {
        self.input.get() == OverlayInput::None && self.follow.get() == FollowMode::Continuous
    }
    #[allow(unsafe_code)]
    fn local(&self, mut point: POINT) -> (f32, f32) {
        // SAFETY: `self.hwnd` is a live window owned by this thread and `point` is a valid local `POINT`.
        unsafe { rune_win32::Win32::Graphics::Gdi::ScreenToClient(self.hwnd, &mut point); }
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
    #[doc(hidden)] pub fn observe(&self, point: POINT) {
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

struct OcclusionEntry {
    hwnd: usize,
    owner_id: u64,
    input: Weak<Input>,
    system_occluded: Cell<bool>,
    pending: Cell<Option<bool>>,
    wake: Option<crate::Waker>,
}

thread_local! {
    static INPUTS: RefCell<Vec<Rc<Input>>> = const { RefCell::new(Vec::new()) };
    static OCCLUSION: RefCell<Vec<OcclusionEntry>> = const { RefCell::new(Vec::new()) };
    static NEXT_OCCLUSION_OWNER: Cell<u64> = const { Cell::new(0) };
}

pub(crate) fn sample_system_occluded(hwnd: HWND) {
    let key = hwnd.addr();
    let owner = OCCLUSION.with(|list| {
        list.borrow().iter().find_map(|e| {
            (e.hwnd == key && e.input.upgrade().is_some_and(|inp| !inp.destroyed.get()))
                .then_some(e.owner_id)
        })
    });
    let Some(owner_id) = owner else { return };
    let occluded = super::occlusion::system_occluded_hwnd(hwnd);
    let flipped = OCCLUSION.with(|list| {
        let list = list.borrow();
        let entry = list.iter().find(|e| e.owner_id == owner_id)?;
        let inp = entry.input.upgrade()?;
        if inp.destroyed.get() || entry.system_occluded.replace(occluded) == occluded {
            return None;
        }
        if !inp.visible.get() {
            return None;
        }
        entry.pending.set(Some(occluded));
        Some((occluded, entry.wake.clone()))
    });
    if let Some((occluded, wake)) = flipped {
        if !occluded {
            super::paint_wake::request_internal_paint(hwnd);
        }
        if let Some(wake) = wake {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| wake())).ok();
        }
    }
}

/// Synchronizes win32k/DWM's `WS_ACTIVECAPTION` frame bit directly through `DefWindowProcW`
/// without routing a synthetic `WM_NCACTIVATE` through winit's WndProc (which would corrupt
/// winit's `is_active` / `WindowEvent::Focused` tracking). Passing `lparam = -1` suppresses
/// classic non-client painting.
#[allow(unsafe_code)]
#[doc(hidden)] pub unsafe fn sync_nc_active(hwnd: HWND, active: bool) {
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

#[doc(hidden)] pub struct OverlayHook(#[doc(hidden)] pub Rc<Input>);

impl Win32OverlayHook for OverlayHook {
    #[allow(unsafe_code)]
    fn around_message(
        &self,
        raw_hwnd: isize,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        next: &mut Win32Next<'_>,
    ) -> LRESULT {
        let hwnd = raw_hwnd as HWND;
        let input = &self.0;
        match message {
            WM_NCHITTEST => {
                let p = POINT { x: lparam as i16 as i32, y: (lparam >> 16) as i16 as i32 };
                return if input.hit(input.local(p)) { HTCLIENT as LRESULT } else { HTTRANSPARENT as LRESULT };
            }
            WM_NCACTIVATE if input.backdrop_active.get() => {
                let _ = next.call_suppress_nc_paint();
                if wparam == 0 {
                    // Re-assert WS_ACTIVECAPTION in win32k/DWM directly, bypassing RuneWndProc,
                    // and return 1 (TRUE) so Win32 never blocks another window's activation.
                    // SAFETY: `hwnd` is a live window owned by this thread; calling `DefWindowProcW`
                    // directly updates DWM frame state without mutating focus tracking.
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
        let sample = super::occlusion::is_occlusion_edge_message(message)
            || (message == WM_PAINT && super::paint_wake::repaint_owed(hwnd));
        let result = next.call();
        if sample {
            sample_system_occluded(hwnd);
        }
        result
    }

    fn on_ncdestroy(&self, _raw_hwnd: isize) {
        self.0.destroyed.set(true);
        let ptr = Rc::as_ptr(&self.0);
        OCCLUSION.with(|list| list.borrow_mut().retain(|e| !std::ptr::eq(e.input.as_ptr(), ptr)));
    }
}

/// Per-window input owner; the shared low-level hook observes but never consumes events.
#[doc(hidden)] pub struct OverlayWindow {
    watch: Option<crate::platform::win32::pointer::MouseWatch>,
    wake: Option<crate::Waker>,
    #[doc(hidden)] pub input: Rc<Input>,
    observing: bool,
    exclusion: OverlaySupport,
    keys: crate::KeyPolicy,
    /// When true, the window presents via `UpdateLayeredWindowIndirect` (`ULW_ALPHA`) and
    /// must never call `SetLayeredWindowAttributes`.
    layered_cpu: bool,
    occlusion_owner: u64,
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
        let input = Rc::new(Input { hwnd, regions: RefCell::default(), scale: Cell::new(window.scale_factor() as f32), clicks: RefCell::default(), captured: Cell::new(false), visible: Cell::new(false), input: Cell::new(mode), follow: Cell::new(FollowMode::from_options(options)), level: options.level, fading: Cell::new(false), backdrop_active: Cell::new(false), destroyed: Cell::new(false) });
        if !window.set_win32_overlay_hook(Some(Rc::new(OverlayHook(Rc::clone(&input))))) {
            return Err("failed to attach Win32OverlayHook".into());
        }
        let initial_occluded = super::occlusion::system_occluded_hwnd(hwnd);
        let key = hwnd.addr();
        let occlusion_owner = NEXT_OCCLUSION_OWNER.with(|next| {
            let id = next.get().wrapping_add(1).max(1);
            next.set(id);
            id
        });
        let entry_wake = wake.clone();
        let weak_input = Rc::downgrade(&input);
        OCCLUSION.with(|list| {
            let mut list = list.borrow_mut();
            list.retain(|e| e.hwnd != key);
            list.push(OcclusionEntry {
                hwnd: key,
                owner_id: occlusion_owner,
                input: weak_input,
                system_occluded: Cell::new(initial_occluded),
                pending: Cell::new(initial_occluded.then_some(true)),
                wake: entry_wake,
            });
        });
        dark_mode::ensure_theme_refresh_hook();
        press_point::install_hwnd(hwnd);
        touch_input::install_hwnd(hwnd);
        Ok(Self { input, observing: false, exclusion, watch: None, wake, keys: options.keys, layered_cpu, occlusion_owner })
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
    /// Whether this overlay was last observed as shell/session occluded (minimized, DWM
    /// shell/inherited cloaked, or in an inactive session).
    pub fn system_occluded(&self) -> bool {
        if self.input.destroyed.get() { return false; }
        let owner_id = self.occlusion_owner;
        OCCLUSION.with(|list| {
            list.borrow().iter().find(|e| e.owner_id == owner_id).is_some_and(|e| e.system_occluded.get())
        })
    }
    /// Drains any latched shell/session occlusion edge recorded for this overlay.
    pub fn take_system_occluded_change(&self) -> Option<bool> {
        if self.input.destroyed.get() { return None; }
        let owner_id = self.occlusion_owner;
        OCCLUSION.with(|list| {
            list.borrow().iter().find(|e| e.owner_id == owner_id).and_then(|e| e.pending.take())
        })
    }
    /// Re-samples `system_occluded_hwnd` directly, updating the cached bit and clearing any
    /// latched edge (used on `show()` and `WakeEvent::SessionRevalidate`).
    pub fn refresh_system_occluded(&self) -> bool {
        if self.input.destroyed.get() { return false; }
        let occluded = super::occlusion::system_occluded_hwnd(self.input.hwnd);
        let owner_id = self.occlusion_owner;
        OCCLUSION.with(|list| {
            if let Some(entry) = list.borrow().iter().find(|e| e.owner_id == owner_id) {
                entry.system_occluded.set(occluded);
                entry.pending.set(None);
            }
        });
        occluded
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
            rune_win32::Win32::Graphics::Dwm::DwmGetWindowAttribute(hwnd, rune_win32::Win32::Graphics::Dwm::DWMWA_CLOAKED as u32, (&raw mut cloaked).cast(), 4)
        };
        if read >= 0 && cloaked != 0 { return Err(format!("Windows cloaked the overlay window (DWMWA_CLOAKED {cloaked:#x})")); }
        self.input.visible.set(true);
        let _ = self.refresh_system_occluded();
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
        if crate::window::shell_hooks::system_material_windows_overlay_no_layered() { return; }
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
        if !self.input.destroyed.get() {
            // SAFETY: a Win32 call on a live window owned by this thread (`!destroyed`).
            unsafe { ShowWindow(self.input.hwnd, SW_HIDE); }
            let owner_id = self.occlusion_owner;
            OCCLUSION.with(|list| {
                if let Some(entry) = list.borrow().iter().find(|e| e.owner_id == owner_id) {
                    entry.system_occluded.set(false);
                    entry.pending.set(None);
                }
            });
        }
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
    fn drop(&mut self) {
        if !self.input.destroyed.get() {
            self.hide();
            let owner_id = self.occlusion_owner;
            OCCLUSION.with(|list| list.borrow_mut().retain(|e| e.owner_id != owner_id));
            if !self.input.destroyed.get() {
                let _ = set_hwnd_overlay_hook(self.input.hwnd as isize, None);
            }
        } else if self.observing {
            INPUTS.with(|inputs| inputs.borrow_mut().retain(|i| !Rc::ptr_eq(i, &self.input)));
            self.observing = false;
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
    let skip_layered = crate::window::shell_hooks::system_material_windows_overlay_no_layered();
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
#[doc(hidden)] pub fn is_overlay(hwnd: HWND) -> bool {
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
