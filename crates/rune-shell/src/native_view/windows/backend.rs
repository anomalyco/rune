//! Per-slot Windows (`HWND`) two-window RAII wrapper owning an outer clipping `HWND`
//! (`RuneNativeViewClip`) and an inner app-facing container `HWND` (`RuneNativeViewContainer`)
//! exposed through [`winit::raw_window_handle::HasWindowHandle`] (`Win32WindowHandle`).

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::num::NonZeroIsize;
use std::ptr;
use std::rc::{Rc, Weak};

use rune_win32::Win32::Foundation::{HMODULE, HWND};
use rune_win32::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, HGDIOBJ, HRGN, RGN_DIFF,
    RGN_ERROR, SetWindowRgn,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GW_CHILD, GWL_EXSTYLE, GetParent, GetWindow,
    GetWindowThreadProcessId, IsWindowVisible, SW_HIDE, SWP_NOACTIVATE, SWP_NOOWNERZORDER,
    SWP_NOZORDER, SetParent, SetWindowPos, ShowWindow, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_NOPARENTNOTIFY, WS_EX_TRANSPARENT, WS_VISIBLE,
};
use winit::raw_window_handle::{DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowHandle, WindowsDisplayHandle};

use crate::platform::win32::is_live_hwnd;

use super::super::NativeViewId;
use super::super::focus::{FocusDir, FocusInbox};
use super::focus::{enter_container, is_hwnd_inside};
use super::plan::{
    RoundRegionSpec, SlotDiff, WinAppliedState, WinClipRegion, WinRoundedClip, inert_ex_style,
};

/// Subtracts each intersecting positive-radius corner spandrel (`corner_box \ circle`) of `rc`
/// from `base` via `CombineRgn(..., RGN_DIFF)`. Returns `false` on any GDI failure.
///
/// # Safety
/// `base` must be a live mutable `HRGN` owned by the caller on the current thread. Every
/// temporary `HRGN` allocated here is deleted before returning.
unsafe fn apply_rounded_clip_to_rgn(
    base: HRGN,
    clip_w: i32,
    clip_h: i32,
    rc: WinRoundedClip,
) -> bool {
    let corners = [
        (rc.ellipses[0], rc.left, rc.top, true, true),
        (rc.ellipses[1], rc.right, rc.top, false, true),
        (rc.ellipses[2], rc.right, rc.bottom, false, false),
        (rc.ellipses[3], rc.left, rc.bottom, true, false),
    ];
    for (ellipse, cx, cy, is_left, is_top) in corners {
        if ellipse <= 0 {
            continue;
        }
        let rad = (ellipse as u32).div_ceil(2) as i32;
        let (bx0, bx1, ox0, ox1) = if is_left {
            (cx, cx.saturating_add(rad), cx, cx.saturating_add(ellipse))
        } else {
            (cx.saturating_sub(rad), cx, cx.saturating_sub(ellipse), cx)
        };
        let (by0, by1, oy0, oy1) = if is_top {
            (cy, cy.saturating_add(rad), cy, cy.saturating_add(ellipse))
        } else {
            (cy.saturating_sub(rad), cy, cy.saturating_sub(ellipse), cy)
        };
        let ix0 = bx0.max(0);
        let iy0 = by0.max(0);
        let ix1 = bx1.min(clip_w);
        let iy1 = by1.min(clip_h);
        if ix1 <= ix0 || iy1 <= iy0 {
            continue;
        }
        // SAFETY: creates two temporary `HRGN`s in `clip_hwnd`-local coordinates, computes the
        // corner spandrel `spandrel \ circle`, subtracts it from the live `base`, and releases
        // both temporaries before returning.
        unsafe {
            let spandrel = CreateRectRgn(ix0, iy0, ix1, iy1);
            if spandrel.is_null() {
                return false;
            }
            let circle = CreateRoundRectRgn(
                ox0,
                oy0,
                ox1.saturating_add(1),
                oy1.saturating_add(1),
                ellipse,
                ellipse,
            );
            if circle.is_null() {
                DeleteObject(spandrel as HGDIOBJ);
                return false;
            }
            let diff_ok = CombineRgn(spandrel, spandrel, circle, RGN_DIFF) != RGN_ERROR;
            DeleteObject(circle as HGDIOBJ);
            if !diff_ok {
                DeleteObject(spandrel as HGDIOBJ);
                return false;
            }
            let sub_ok = CombineRgn(base, base, spandrel, RGN_DIFF) != RGN_ERROR;
            DeleteObject(spandrel as HGDIOBJ);
            if !sub_ok {
                return false;
            }
        }
    }
    true
}
use super::wndproc::{
    CLIP_CLASS, CONTAINER_CLASS, ParkingWindow, SlotWndState, ensure_classes, get_window_long_ptr,
    register_hwnd, resize_direct_children, set_window_long_ptr, unregister_hwnd,
};

#[inline]
fn current_thread_id() -> u32 {
    // SAFETY: `GetCurrentThreadId` has no preconditions and returns the calling thread's ID.
    unsafe { GetCurrentThreadId() }
}

#[inline]
fn window_thread_id(hwnd: HWND) -> u32 {
    if hwnd.is_null() {
        return 0;
    }
    // SAFETY: `GetWindowThreadProcessId` accepts any `HWND` and a null process-ID pointer.
    unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) }
}

/// Per-slot Win32 RAII container owning `(clip_hwnd, container_hwnd)` on the creating UI thread.
///
/// While unmounted or detached from a closing host window, `clip_hwnd` stays parked as a hidden
/// `WS_CHILD` of a thread-local `HWND_MESSAGE` [`ParkingWindow`] so `container_hwnd` and any
/// app-owned child windows (such as WebView2 or native controls) survive window close and
/// reparenting. Dropping the last [`super::super::NativeView`] clone destroys `clip_hwnd` (and
/// its child `container_hwnd`) cleanly with zero `HWND` leaks.
#[doc(hidden)] pub struct Backend {
    alive: Cell<bool>,
    owner_thread: u32,
    hinstance: HMODULE,
    clip_hwnd: HWND,
    container_hwnd: HWND,
    attached_parent: Cell<Option<HWND>>,
    dcomp_visual: Cell<*mut std::ffi::c_void>,
    dcomp_device: Cell<*mut std::ffi::c_void>,
    dcomp_gen: Cell<u64>,
    last_region: Cell<Option<RoundRegionSpec>>,
    last_clip_region: RefCell<Option<WinClipRegion>>,
    state: Rc<SlotWndState>,
    // Declared last so `clip_hwnd` is destroyed in `Drop::drop` before the parking window drops.
    parking: Option<Rc<ParkingWindow>>,
}

impl Backend {
    #[doc(hidden)] pub fn new(id: NativeViewId) -> Self {
        let owner_thread = current_thread_id();
        let state = SlotWndState::new(id);
        // SAFETY: passing null to `GetModuleHandleW` returns the current executable's `HMODULE`.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        if !ensure_classes(hinstance) {
            return Self::unbacked(owner_thread, hinstance, state);
        }
        let Some(parking) = ParkingWindow::acquire(hinstance) else {
            return Self::unbacked(owner_thread, hinstance, state);
        };
        // SAFETY: `CLIP_CLASS` is registered above and `parking.hwnd()` is a live thread-owned
        // message-only window; the created child starts hidden (`WS_VISIBLE` omitted).
        let clip_hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                CLIP_CLASS.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                parking.hwnd(),
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if clip_hwnd.is_null() {
            return Self::unbacked(owner_thread, hinstance, state);
        }
        // SAFETY: `CONTAINER_CLASS` is registered above and `clip_hwnd` is a live child window on
        // this thread; `WS_VISIBLE` keeps `container_hwnd` visible whenever `clip_hwnd` is shown.
        let container_hwnd = unsafe {
            CreateWindowExW(
                0,
                CONTAINER_CLASS.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_VISIBLE,
                0,
                0,
                0,
                0,
                clip_hwnd,
                ptr::null_mut(),
                hinstance,
                ptr::null(),
            )
        };
        if container_hwnd.is_null() {
            // SAFETY: `clip_hwnd` was just created on this thread; destroy it to avoid leaking.
            unsafe {
                DestroyWindow(clip_hwnd);
            }
            return Self::unbacked(owner_thread, hinstance, state);
        }

        register_hwnd(clip_hwnd, &state);
        register_hwnd(container_hwnd, &state);

        Self {
            alive: Cell::new(true),
            owner_thread,
            hinstance,
            clip_hwnd,
            container_hwnd,
            attached_parent: Cell::new(None),
            dcomp_visual: Cell::new(ptr::null_mut()),
            dcomp_device: Cell::new(ptr::null_mut()),
            dcomp_gen: Cell::new(0),
            last_region: Cell::new(None),
            last_clip_region: RefCell::new(None),
            state,
            parking: Some(parking),
        }
    }

    fn unbacked(owner_thread: u32, hinstance: HMODULE, state: Rc<SlotWndState>) -> Self {
        state.clip_alive.set(false);
        state.container_alive.set(false);
        Self {
            alive: Cell::new(false),
            owner_thread,
            hinstance,
            clip_hwnd: ptr::null_mut(),
            container_hwnd: ptr::null_mut(),
            attached_parent: Cell::new(None),
            dcomp_visual: Cell::new(ptr::null_mut()),
            dcomp_device: Cell::new(ptr::null_mut()),
            dcomp_gen: Cell::new(0),
            last_region: Cell::new(None),
            last_clip_region: RefCell::new(None),
            state,
            parking: None,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn is_backed(&self) -> bool {
        self.alive.get()
            && self.state.clip_alive.get()
            && self.state.container_alive.get()
            && current_thread_id() == self.owner_thread
            && is_live_hwnd(self.clip_hwnd)
            && is_live_hwnd(self.container_hwnd)
    }

    #[doc(hidden)] pub fn in_window(&self) -> bool {
        if current_thread_id() != self.owner_thread {
            return false;
        }
        if self.dcomp_gen.get() != 0 && !self.dcomp_visual.get().is_null() {
            return true;
        }
        if !self.is_backed() {
            return false;
        }
        self.attached_parent.get().is_some_and(|parent| self.is_in_parent(parent))
    }

    #[inline]
    #[doc(hidden)] pub fn dcomp_visual(&self) -> Option<*mut std::ffi::c_void> {
        if current_thread_id() != self.owner_thread || self.dcomp_gen.get() == 0 {
            return None;
        }
        let ptr = self.dcomp_visual.get();
        (!ptr.is_null()).then_some(ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn dcomp_device(&self) -> Option<*mut std::ffi::c_void> {
        if current_thread_id() != self.owner_thread || self.dcomp_gen.get() == 0 {
            return None;
        }
        let ptr = self.dcomp_device.get();
        (!ptr.is_null()).then_some(ptr)
    }

    #[inline]
    #[doc(hidden)] pub fn dcomp_generation(&self) -> u64 {
        if current_thread_id() != self.owner_thread {
            return 0;
        }
        self.dcomp_gen.get()
    }

    #[doc(hidden)] pub fn set_dcomp_binding(
        &self,
        visual: *mut std::ffi::c_void,
        device: *mut std::ffi::c_void,
        generation: u64,
    ) -> bool {
        if current_thread_id() != self.owner_thread
            || visual.is_null()
            || device.is_null()
            || generation == 0
        {
            self.clear_dcomp_binding();
            return false;
        }
        self.dcomp_visual.set(visual);
        self.dcomp_device.set(device);
        self.dcomp_gen.set(generation);
        true
    }

    #[doc(hidden)] pub fn clear_dcomp_binding(&self) {
        self.dcomp_visual.set(ptr::null_mut());
        self.dcomp_device.set(ptr::null_mut());
        self.dcomp_gen.set(0);
    }

    /// Clears the DirectComposition binding only if its current generation equals `expected_gen`,
    /// so tearing down an old window's host never wipes a newer binding after reparenting.
    #[doc(hidden)] pub fn clear_dcomp_binding_if_gen(&self, expected_gen: u64) {
        if expected_gen != 0 && self.dcomp_gen.get() == expected_gen {
            self.clear_dcomp_binding();
        }
    }

    #[doc(hidden)] pub fn has_subviews(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        // SAFETY: `container_hwnd` is a live thread-owned window verified by `is_backed()`.
        unsafe { !GetWindow(self.container_hwnd, GW_CHILD).is_null() }
    }

    #[inline]
    #[doc(hidden)] pub fn supports_tab_focus(&self) -> bool {
        true
    }

    #[doc(hidden)] pub fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let hwnd = NonZeroIsize::new(self.container_hwnd as isize).ok_or(HandleError::Unavailable)?;
        let mut handle = Win32WindowHandle::new(hwnd);
        handle.hinstance = NonZeroIsize::new(self.hinstance as isize);
        let raw = RawWindowHandle::Win32(handle);
        // SAFETY: `self` owns the live `container_hwnd` on the current thread (`is_backed()`
        // verified both liveness and thread ownership); `WindowHandle` borrows `&self`, and
        // `alive` is cleared before teardown.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    #[doc(hidden)] pub fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawDisplayHandle::Windows(WindowsDisplayHandle::new());
        // SAFETY: `WindowsDisplayHandle` carries no raw pointer and `is_backed()` verified thread
        // ownership and window liveness; `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    #[doc(hidden)] pub fn set_inbox(&self, inbox: Weak<FocusInbox>) {
        *self.state.inbox.borrow_mut() = Some(inbox);
    }

    #[inline]
    #[doc(hidden)] pub fn clip_hwnd(&self) -> HWND {
        self.clip_hwnd
    }

    #[inline]
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn container_hwnd(&self) -> HWND {
        self.container_hwnd
    }

    #[doc(hidden)] pub fn is_in_parent(&self, parent: HWND) -> bool {
        if !self.is_backed() || !is_live_hwnd(parent) {
            return false;
        }
        // SAFETY: both `clip_hwnd` and `parent` are live Win32 windows verified above.
        unsafe { GetParent(self.clip_hwnd) == parent }
    }

    /// Attaches `clip_hwnd` as a direct child of `parent` (same thread only). Returns `true` if
    /// `clip_hwnd` is now a direct child of `parent`.
    #[doc(hidden)] pub fn attach_to_parent(&self, parent: HWND) -> bool {
        if !self.is_backed() || !is_live_hwnd(parent) {
            return false;
        }
        if window_thread_id(parent) != self.owner_thread {
            return false;
        }
        if self.is_in_parent(parent) {
            self.attached_parent.set(Some(parent));
            return true;
        }
        // SAFETY: both `clip_hwnd` and `parent` are live windows on the same UI thread;
        // `clip_hwnd` already carries `WS_CHILD` and never `WS_POPUP`.
        unsafe {
            SetParent(self.clip_hwnd, parent);
        }
        let ok = self.is_in_parent(parent);
        if ok {
            self.attached_parent.set(Some(parent));
        }
        ok
    }

    /// Hides `clip_hwnd` while leaving it attached to `parent` (so `in_window()` remains `true`
    /// across conditional unmounts and modal overlays). Returns `true` if focus resided inside.
    #[doc(hidden)] pub fn hide_if_in_parent(&self, parent: HWND) -> bool {
        if !self.is_in_parent(parent) {
            return false;
        }
        let had_focus = self.holds_focus();
        // SAFETY: `clip_hwnd` is a live thread-owned child of `parent`.
        unsafe {
            ShowWindow(self.clip_hwnd, SW_HIDE);
        }
        had_focus
    }

    /// Hides and reparents `clip_hwnd` back to the hidden `HWND_MESSAGE` parking window so the
    /// live `NativeView` slot and its app-owned child windows survive host window close.
    /// Returns `true` if keyboard focus resided inside `clip_hwnd`.
    #[doc(hidden)] pub fn detach_if_in_parent(&self, parent: HWND) -> bool {
        if !self.is_in_parent(parent) {
            return false;
        }
        let had_focus = self.holds_focus();
        // SAFETY: `clip_hwnd` is a live thread-owned child of `parent`.
        unsafe {
            ShowWindow(self.clip_hwnd, SW_HIDE);
        }
        if let Some(parking) = self.parking.as_ref()
            && is_live_hwnd(parking.hwnd())
        {
            // SAFETY: both `clip_hwnd` and `parking.hwnd()` are live windows on this thread.
            unsafe {
                SetParent(self.clip_hwnd, parking.hwnd());
            }
        }
        self.attached_parent.set(None);
        had_focus
    }

    /// Applies `inert` hit-test/input gating, inner container placement, child resizing, and
    /// rounded-corner `HRGN` (`SetWindowRgn`) for `next`. Outer `clip_hwnd` positioning, show,
    /// occlusion region, and Z-order are coordinated in `NativeViews::sync`.
    #[doc(hidden)] pub fn apply_inner_and_style(
        &self,
        prev: Option<&WinAppliedState>,
        next: &WinAppliedState,
    ) {
        if !self.is_backed() {
            return;
        }
        self.state.hit_enabled.set(next.hit_enabled);
        let diff = SlotDiff::compute(prev, next);

        if diff.hit_changed || diff.newly_shown {
            // SAFETY: `clip_hwnd` is a live thread-owned child window; `EnableWindow` sets/clears
            // `WS_DISABLED` for keyboard & mouse isolation, and `WS_EX_TRANSPARENT` lets pointer
            // hit-tests pass through to Rune's parent window while inert.
            unsafe {
                EnableWindow(self.clip_hwnd, i32::from(next.hit_enabled));
                let cur_ex = get_window_long_ptr(self.clip_hwnd, GWL_EXSTYLE) as u32;
                if let Some(next_ex) = inert_ex_style(cur_ex, next.hit_enabled, WS_EX_TRANSPARENT) {
                    set_window_long_ptr(self.clip_hwnd, GWL_EXSTYLE, next_ex as isize);
                }
            }
        }

        if diff.inner_changed || diff.newly_shown {
            // SAFETY: `container_hwnd` is a live thread-owned child of `clip_hwnd`.
            unsafe {
                SetWindowPos(
                    self.container_hwnd,
                    ptr::null_mut(),
                    next.inner_rect.x,
                    next.inner_rect.y,
                    next.inner_rect.w,
                    next.inner_rect.h,
                    SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                );
            }
            resize_direct_children(self.container_hwnd);
        }

        if diff.region_changed || next.region != self.last_region.get() {
            self.apply_region(next.region);
        }
    }

    fn apply_region(&self, spec: Option<RoundRegionSpec>) {
        if spec == self.last_region.get() {
            return;
        }
        match spec {
            Some(r) => {
                // SAFETY: `CreateRoundRectRgn` allocates a new GDI `HRGN` for our container's
                // clamped physical bounds. On `SetWindowRgn` success (`!= 0`), Windows assumes
                // ownership of `hrgn`; on failure (`0`), we delete `hrgn` to prevent a GDI leak.
                unsafe {
                    let hrgn = CreateRoundRectRgn(0, 0, r.right, r.bottom, r.ellipse, r.ellipse);
                    if !hrgn.is_null() {
                        if SetWindowRgn(self.container_hwnd, hrgn, 1) == 0 {
                            DeleteObject(hrgn as HGDIOBJ);
                        } else {
                            self.last_region.set(Some(r));
                        }
                    }
                }
            }
            None => {
                // SAFETY: passing null `HRGN` resets `container_hwnd` back to its full rectangular
                // region; Windows frees any previously owned region automatically.
                unsafe {
                    SetWindowRgn(self.container_hwnd, ptr::null_mut(), 1);
                }
                self.last_region.set(None);
            }
        }
    }

    /// Whether `clip_hwnd`'s last successfully applied occlusion region matches `spec`.
    #[doc(hidden)] pub fn clip_region_matches(&self, spec: Option<&WinClipRegion>) -> bool {
        self.last_clip_region.borrow().as_ref() == spec
    }

    /// Applies or clears the non-modal occlusion cutout `HRGN` on `clip_hwnd` (`SetWindowRgn`),
    /// subtracting each occluding overlay with `CombineRgn(..., RGN_DIFF)` so both painting and
    /// mouse hit-testing pass through the cutout to Rune's parent window.
    ///
    /// On any GDI allocation or combination failure, cleans up temporary regions and leaves
    /// `last_clip_region` unchanged so an incomplete region is never installed or cached.
    #[doc(hidden)] pub fn apply_clip_region(&self, spec: Option<&WinClipRegion>, redraw: bool) {
        if !self.is_backed() {
            return;
        }
        if self.last_clip_region.borrow().as_ref() == spec {
            return;
        }
        let redraw_flag = i32::from(redraw);
        match spec {
            Some(r) => {
                // SAFETY: allocates GDI `HRGN`s in `clip_hwnd`-local physical pixels and subtracts
                // each occluder via `CombineRgn(..., RGN_DIFF)`. Temporary hole regions are always
                // freed with `DeleteObject`; on any allocation or combine error we free `base` and
                // bail out without updating `last_clip_region`. Windows assumes ownership of `base`
                // on `SetWindowRgn` success (`!= 0`), and we delete `base` on failure (`0`).
                unsafe {
                    let (bx0, by0, bx1, by1) = match r.rounded {
                        Some(rc) => (
                            rc.left.max(0),
                            rc.top.max(0),
                            r.width.min(rc.right),
                            r.height.min(rc.bottom),
                        ),
                        None => (0, 0, r.width, r.height),
                    };
                    let base = if bx1 > bx0 && by1 > by0 {
                        CreateRectRgn(bx0, by0, bx1, by1)
                    } else {
                        CreateRectRgn(0, 0, 0, 0)
                    };
                    if base.is_null() {
                        return;
                    }
                    if let Some(rc) = r.rounded
                        && bx1 > bx0
                        && by1 > by0
                        && !apply_rounded_clip_to_rgn(base, r.width, r.height, rc)
                    {
                        DeleteObject(base as HGDIOBJ);
                        return;
                    }
                    for c in &r.cutouts {
                        let hole = if c.ellipse > 0 {
                            CreateRoundRectRgn(
                                c.left,
                                c.top,
                                c.right.saturating_add(1),
                                c.bottom.saturating_add(1),
                                c.ellipse,
                                c.ellipse,
                            )
                        } else {
                            CreateRectRgn(c.left, c.top, c.right, c.bottom)
                        };
                        if hole.is_null() {
                            DeleteObject(base as HGDIOBJ);
                            return;
                        }
                        let res = CombineRgn(base, base, hole, RGN_DIFF);
                        DeleteObject(hole as HGDIOBJ);
                        if res == RGN_ERROR {
                            DeleteObject(base as HGDIOBJ);
                            return;
                        }
                    }
                    if SetWindowRgn(self.clip_hwnd, base, redraw_flag) == 0 {
                        DeleteObject(base as HGDIOBJ);
                    } else {
                        *self.last_clip_region.borrow_mut() = Some(r.clone());
                    }
                }
            }
            None => {
                // SAFETY: passing null `HRGN` resets `clip_hwnd` back to its full rectangular
                // region; Windows frees any previously owned region automatically.
                let ok = unsafe { SetWindowRgn(self.clip_hwnd, ptr::null_mut(), redraw_flag) != 0 };
                if ok {
                    *self.last_clip_region.borrow_mut() = None;
                }
            }
        }
    }

    #[doc(hidden)] pub fn enter_in_window(&self, parent: HWND, dir: FocusDir) -> bool {
        if !self.is_backed() || !self.state.hit_enabled.get() || !self.is_in_parent(parent) {
            return false;
        }
        enter_container(parent, self.clip_hwnd, self.container_hwnd, dir)
    }

    #[doc(hidden)] pub fn contains_active_focus(&self, target: HWND) -> bool {
        if !self.is_backed() || !self.state.hit_enabled.get() {
            return false;
        }
        // SAFETY: `clip_hwnd` is a live thread-owned window verified by `is_backed()`.
        let visible_and_enabled =
            unsafe { IsWindowVisible(self.clip_hwnd) != 0 && IsWindowEnabled(self.clip_hwnd) != 0 };
        if !visible_and_enabled {
            return false;
        }
        is_hwnd_inside(target, self.container_hwnd, false)
    }

    #[doc(hidden)] pub fn holds_focus(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        // SAFETY: `GetFocus` queries the current thread's focused `HWND`.
        let focused = unsafe { rune_win32::Win32::UI::Input::KeyboardAndMouse::GetFocus() };
        is_hwnd_inside(focused, self.clip_hwnd, true)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        *self.state.inbox.borrow_mut() = None;
        self.attached_parent.set(None);
        self.clear_dcomp_binding();
        if current_thread_id() == self.owner_thread {
            if self.state.clip_alive.get() && is_live_hwnd(self.clip_hwnd) {
                // SAFETY: `clip_alive` confirms `clip_hwnd` has not received `WM_NCDESTROY`
                // (ruling out a recycled handle); destroying it also destroys its child
                // `container_hwnd` cleanly before `self.parking` drops.
                unsafe {
                    DestroyWindow(self.clip_hwnd);
                }
            }
            if self.state.container_alive.get() && is_live_hwnd(self.container_hwnd) {
                // SAFETY: `container_alive` confirms `container_hwnd` is still our live child
                // window (e.g. if reparented out of `clip_hwnd` before drop), never a recycled
                // handle.
                unsafe {
                    DestroyWindow(self.container_hwnd);
                }
            }
        }
        if self.state.container_alive.replace(false) {
            unregister_hwnd(self.container_hwnd);
        }
        if self.state.clip_alive.replace(false) {
            unregister_hwnd(self.clip_hwnd);
        }
        self.clip_hwnd = ptr::null_mut();
        self.container_hwnd = ptr::null_mut();
    }
}
