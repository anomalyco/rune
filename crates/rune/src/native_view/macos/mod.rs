//! macOS (`AppKit`) native view hosting (`NSView`).
//!
//! Each [`NativeView`](super::NativeView) owns a pair of flipped `NSView`s on the main thread:
//! - an outer `RuneNativeViewClip` view positioned at the visible clipped rectangle, which clips
//!   its child (`clipsToBounds` + `layer.masksToBounds`), applies opacity and `hidden`, and
//!   suppresses `hitTest:` / accessibility when `El::inert` is active;
//! - an inner `RuneNativeViewContainer` view exposed to the app via `HasWindowHandle`
//!   (`AppKitWindowHandle`), positioned at `(rect.x - clip.x, rect.y - clip.y, rect.w, rect.h)`
//!   so scroll/ancestor clipping never resizes the hosted child view, applying corner radius and
//!   continuous corner curve, and sizing every direct app subview to match its own `bounds`.
//!
//! Per-window [`NativeViews`] mounts active clip wrappers inside a transparent, flipped
//! `RuneNativeViewHost` above the `CAMetalLayer` (`zPosition = 2.0`, above `system_material`'s
//! `1.0`) and synchronizes all geometry, clip, alpha, hidden, and z-order updates inside the same
//! `CATransaction` as the Metal drawable, sharing [`PresentFlag`] with `system_material::macos`.

#![allow(unsafe_code)]

mod views;

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{DefinedClass, MainThreadMarker, msg_send, sel};
use objc2_core_foundation::CGRect;
use winit::raw_window_handle::{AppKitWindowHandle, HandleError, RawWindowHandle, WindowHandle};

use crate::system_material::{PresentFlag, STATIC_SETTLE_FRAMES, material_sync_flag};

use super::{
    AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, dedup_last_indices,
    shown_matches_draws,
};
use self::views::{
    AUTORESIZE_WIDTH_HEIGHT, ClipIvars, ClipView, ContainerView, HostView, Transaction, cg_rect,
    resize_subviews_to_bounds,
};

/// `NSWindowOrderingMode::NSWindowAbove`.
const NS_WINDOW_ABOVE: isize = 1;
/// Above `system_material::macos`'s `CAMetalLayer` (`zPosition = 1.0`).
const HOST_Z_POSITION: f64 = 2.0;

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static AnyObject;
    static kCACornerCurveCircular: &'static AnyObject;
}

pub(crate) struct Backend {
    alive: Cell<bool>,
    clip: Option<Retained<ClipView>>,
    container: Option<Retained<ContainerView>>,
}

impl Backend {
    pub(crate) fn new() -> Self {
        let Some(mtm) = MainThreadMarker::new() else {
            return Self { alive: Cell::new(false), clip: None, container: None };
        };
        let zero = cg_rect([0.0; 4]);
        // SAFETY: `mtm` proves we are on the AppKit main thread; `initWithFrame:` is `NSView`'s
        // designated initializer immediately following `set_ivars`.
        let (clip, container) = unsafe {
            let clip: Retained<ClipView> = msg_send![
                super(mtm.alloc::<ClipView>().set_ivars(ClipIvars { hit_enabled: Cell::new(true) })),
                initWithFrame: zero
            ];
            let _: () = msg_send![&*clip, setWantsLayer: true];
            let _: () = msg_send![&*clip, setHidden: true];
            let has_clips: bool = msg_send![&*clip, respondsToSelector: sel!(setClipsToBounds:)];
            if has_clips {
                let _: () = msg_send![&*clip, setClipsToBounds: true];
            }
            let clip_layer: *mut AnyObject = msg_send![&*clip, layer];
            if let Some(layer) = clip_layer.as_ref() {
                let _: () = msg_send![layer, setMasksToBounds: true];
            }

            let container: Retained<ContainerView> =
                msg_send![super(mtm.alloc::<ContainerView>().set_ivars(())), initWithFrame: zero];
            let _: () = msg_send![&*container, setWantsLayer: true];
            let _: () = msg_send![&*clip, addSubview: &*container];
            (clip, container)
        };
        Self { alive: Cell::new(true), clip: Some(clip), container: Some(container) }
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        MainThreadMarker::new().is_some() && self.alive.get() && self.container.is_some()
    }

    pub(crate) fn in_window(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        let Some(container) = self.container.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[NSView window]` query on a live retained container.
        let win: *mut AnyObject = unsafe { msg_send![&**container, window] };
        !win.is_null()
    }

    pub(crate) fn has_subviews(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        let Some(container) = self.container.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `-[NSView subviews]` count query on a live retained container.
        unsafe {
            let subviews: *mut AnyObject = msg_send![&**container, subviews];
            let Some(subviews) = subviews.as_ref() else {
                return false;
            };
            let count: usize = msg_send![subviews, count];
            count > 0
        }
    }

    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let Some(container) = self.container.as_ref() else {
            return Err(HandleError::Unavailable);
        };
        let ptr = NonNull::new(Retained::as_ptr(container).cast::<c_void>().cast_mut())
            .ok_or(HandleError::Unavailable)?;
        let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(ptr));
        // SAFETY: `self` owns a live retained `ContainerView` (`NSView`) on the main thread; the
        // returned `WindowHandle` borrows `&self`, and `alive` is cleared before teardown.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    fn apply_state(&self, prev: Option<AppliedState>, next: AppliedState) {
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return;
        };
        clip.ivars().hit_enabled.set(next.hit_enabled);
        // SAFETY: AppKit `NSView` and `CALayer` setters on the main thread.
        unsafe {
            if prev.is_none() {
                let _: () = msg_send![&**clip, setHidden: false];
            }
            if prev.is_none_or(|p| p.alpha != next.alpha) {
                let _: () = msg_send![&**clip, setAlphaValue: next.alpha];
            }
            let clip_changed = prev.is_none_or(|p| p.clip_frame != next.clip_frame);
            if clip_changed {
                let _: () = msg_send![&**clip, setFrame: cg_rect(next.clip_frame)];
            }
            let inner_changed = prev.is_none_or(|p| p.inner_frame != next.inner_frame);
            if inner_changed {
                let _: () = msg_send![&**container, setFrame: cg_rect(next.inner_frame)];
                resize_subviews_to_bounds(container);
            }
            let corner_changed =
                prev.is_none_or(|p| p.radius != next.radius || p.continuous != next.continuous);
            if corner_changed {
                let layer: *mut AnyObject = msg_send![&**container, layer];
                if let Some(layer) = layer.as_ref() {
                    let _: () = msg_send![layer, setCornerRadius: next.radius];
                    let curve: &AnyObject = if next.continuous {
                        kCACornerCurveContinuous
                    } else {
                        kCACornerCurveCircular
                    };
                    let _: () = msg_send![layer, setCornerCurve: curve];
                    let _: () = msg_send![layer, setMasksToBounds: next.radius > 0.0];
                }
            }
            if clip_changed || inner_changed {
                let _: () = msg_send![&**clip, layoutSubtreeIfNeeded];
            }
        }
    }

    fn hide_if_in_host(&self, host: &HostView) {
        let Some(clip) = self.clip.as_ref() else {
            return;
        };
        if !self.is_in_host(host) {
            return;
        }
        // SAFETY: main-thread `-[NSView setHidden:]` on our live wrapper still inside `host`.
        unsafe {
            let _: () = msg_send![&**clip, setHidden: true];
        }
    }

    fn detach_if_in_host(&self, host: &HostView) {
        let Some(clip) = self.clip.as_ref() else {
            return;
        };
        if !self.is_in_host(host) {
            return;
        }
        // SAFETY: main-thread removal of our live wrapper from `host`.
        unsafe {
            let _: () = msg_send![&**clip, removeFromSuperview];
        }
    }

    fn is_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: main-thread pointer identity check against `-[NSView superview]`.
        let sup: *mut AnyObject = unsafe { msg_send![&**clip, superview] };
        let host_ptr = (host as *const HostView).cast::<AnyObject>().cast_mut();
        sup == host_ptr
    }

    #[cfg(test)]
    pub(super) fn clip_ptr(&self) -> Option<*mut AnyObject> {
        self.clip.as_ref().map(|c| Retained::as_ptr(c).cast::<AnyObject>().cast_mut())
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        if MainThreadMarker::new().is_some()
            && let Some(clip) = self.clip.as_ref()
        {
            // SAFETY: main-thread teardown detaches `clip` (and its child `container`) when the
            // last `NativeView` clone drops.
            unsafe {
                let _: () = msg_send![&**clip, removeFromSuperview];
            }
        }
        self.container = None;
        self.clip = None;
    }
}

struct Tracked {
    id: NativeViewId,
    weak: Weak<NativeViewInner>,
    applied: Option<AppliedState>,
}

/// Per-window macOS coordinator for hosted [`El::native_view`](crate::El::native_view) containers.
pub(crate) struct NativeViews {
    active: bool,
    view: Option<Retained<AnyObject>>,
    host: Option<Retained<HostView>>,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    static_frames: u8,
    tracked: Vec<Tracked>,
    shown: Vec<AppliedState>,
}

impl NativeViews {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            active: false,
            view: None,
            host: None,
            metal: None,
            flag,
            static_frames: 0,
            tracked: Vec::new(),
            shown: Vec::new(),
        }
    }

    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    /// Whether hosted native views currently require a synchronous full frame (blocking
    /// `only_loops` and `Gate::QuietTimer`).
    pub(crate) fn requires_sync(&self) -> bool {
        if self.flag.get().written() {
            return true;
        }
        if !self.active {
            return !self.shown.is_empty();
        }
        self.host.is_none() || self.static_frames < STATIC_SETTLE_FRAMES
    }

    /// Whether `present` would be a pure pass-through with no native views to update and no active
    /// `CATransaction` presentation flag.
    pub(crate) fn presents_plainly(&self) -> bool {
        !self.active && self.shown.is_empty() && !self.flag.get().written()
    }

    fn needs_reparent_or_prune(&self, draws: &[NativeViewDraw]) -> bool {
        let Some(host) = self.host.as_deref() else {
            return !draws.is_empty();
        };
        if self.tracked.iter().any(|t| t.weak.strong_count() == 0) {
            return true;
        }
        draws.iter().any(|d| {
            d.upgrade_inner()
                .is_some_and(|inner| inner.backend.is_backed() && !inner.backend.is_in_host(host))
        })
    }

    /// Reconciles `CAMetalLayer.presentsWithTransaction` after a frame build. Returns `true` when
    /// transactions flipped from off to on so the caller can reacquire a drawable bound to the
    /// upcoming `CATransaction`.
    pub(crate) fn update_draws(
        &mut self,
        draws: &[NativeViewDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
    ) -> bool {
        if !self.active {
            if draws.is_empty() {
                return false;
            }
            let Some(view) = crate::platform::macos::content_view(window) else {
                return false;
            };
            // SAFETY: winit's content view outlives this retain, which only adds a reference.
            let Some(view) =
                (unsafe { Retained::retain(Retained::as_ptr(&view).cast::<AnyObject>().cast_mut()) })
            else {
                return false;
            };
            self.view = Some(view);
            self.metal = crate::gpu::with_layer(surface, objc2::Message::retain);
            self.active = true;
            self.static_frames = 0;
            if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                crate::platform::macos::present_with_transaction(surface, on);
                return on;
            }
            return false;
        }
        if draws.is_empty() {
            self.active = false;
            self.static_frames = 0;
            if !self.shown.is_empty() && !self.flag.get().written() {
                if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
            } else if self.shown.is_empty()
                && let Some(on) = self.update_flag(|f| f.native_views(false))
            {
                crate::platform::macos::present_with_transaction(surface, on);
            }
            return false;
        }
        let changed = self.host.is_none()
            || !shown_matches_draws(&self.shown, draws, scale)
            || self.needs_reparent_or_prune(draws);
        match material_sync_flag(changed, &mut self.static_frames) {
            Some(true) => {
                if let Some(on) = self.update_flag(|f| f.native_views(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
                false
            }
            Some(false) => {
                if let Some(on) = self.update_flag(|f| f.native_views(false)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                }
                false
            }
            None => false,
        }
    }

    /// Presents the frame with hosted native views matching `draws` inside one action-disabled
    /// `CATransaction`. Skips opening a transaction when every shown view already matches `draws`.
    pub(crate) fn present(&mut self, draws: &[NativeViewDraw], scale: f32, present: impl FnOnce()) {
        if !self.active && self.shown.is_empty() {
            return present();
        }
        let effective = if self.active { draws } else { &[] };
        if self.host.is_some()
            && shown_matches_draws(&self.shown, effective, scale)
            && !self.needs_reparent_or_prune(effective)
        {
            return present();
        }
        let mut tx = Transaction::begin();
        self.sync_draws(effective, scale);
        present();
        tx.commit();
        if !self.active
            && let Some(on) = self.update_flag(|f| f.native_views(false))
            && let Some(metal) = self.metal.as_deref()
        {
            // SAFETY: live `CAMetalLayer` on the main thread.
            unsafe {
                let _: () = msg_send![metal, setPresentsWithTransaction: Bool::new(on)];
            }
        }
    }

    /// Synchronizes hosted native views for a CPU-rendered macOS window inside an action-disabled
    /// `CATransaction` surrounding `present`.
    pub(crate) fn present_cpu<R>(
        &mut self,
        window: &winit::window::Window,
        draws: &[NativeViewDraw],
        scale: f32,
        present: impl FnOnce() -> R,
    ) -> R {
        if draws.is_empty() && self.shown.is_empty() {
            self.active = false;
            return present();
        }
        if self.view.is_none()
            && let Some(view) = crate::platform::macos::content_view(window)
        {
            // SAFETY: winit's content view outlives this retain.
            self.view = unsafe {
                Retained::retain(Retained::as_ptr(&view).cast::<AnyObject>().cast_mut())
            };
        }
        self.active = !draws.is_empty();
        if self.host.is_some()
            && shown_matches_draws(&self.shown, draws, scale)
            && !self.needs_reparent_or_prune(draws)
        {
            return present();
        }
        let mut tx = Transaction::begin();
        self.sync_draws(draws, scale);
        let out = present();
        tx.commit();
        out
    }

    /// Detaches every tracked view still owned by this window's host (without destroying live
    /// [`NativeView`](super::NativeView) slots) and removes the host view.
    pub(crate) fn detach_all(&mut self) {
        if let Some(host) = self.host.take() {
            for entry in self.tracked.drain(..) {
                if let Some(inner) = entry.weak.upgrade() {
                    inner.backend.detach_if_in_host(&host);
                }
            }
            if MainThreadMarker::new().is_some() {
                // SAFETY: removes the host view added by this struct on the main thread.
                unsafe {
                    let _: () = msg_send![&*host, removeFromSuperview];
                }
            }
        } else {
            self.tracked.clear();
        }
        self.shown.clear();
        self.view = None;
        self.metal = None;
        self.active = false;
        self.static_frames = 0;
    }

    fn ensure_host(&mut self) -> Option<Retained<HostView>> {
        let mtm = MainThreadMarker::new()?;
        let parent = self.view.clone()?;
        if self.host.is_none() {
            // SAFETY: main-thread `NSView` allocation & insertion above winit's subviews.
            unsafe {
                let bounds: CGRect = msg_send![&*parent, bounds];
                let host: Retained<HostView> =
                    msg_send![super(mtm.alloc::<HostView>().set_ivars(())), initWithFrame: bounds];
                let _: () = msg_send![&*host, setAutoresizingMask: AUTORESIZE_WIDTH_HEIGHT];
                let _: () = msg_send![&*host, setWantsLayer: true];
                let _: () = msg_send![
                    &*parent,
                    addSubview: &*host,
                    positioned: NS_WINDOW_ABOVE,
                    relativeTo: ptr::null::<AnyObject>()
                ];
                self.host = Some(host);
            }
        }
        let host = self.host.clone()?;
        // Keep the host layer strictly above `system_material`'s Metal layer (`zPosition = 1.0`).
        // SAFETY: main-thread `CALayer` `zPosition` write on our own host view's layer.
        unsafe {
            let layer: *mut AnyObject = msg_send![&*host, layer];
            if let Some(layer) = layer.as_ref() {
                let _: () = msg_send![layer, setZPosition: HOST_Z_POSITION];
            }
        }
        Some(host)
    }

    fn sync_draws(&mut self, draws: &[NativeViewDraw], scale: f32) {
        self.tracked.retain(|t| t.weak.strong_count() > 0);
        if draws.is_empty() {
            if let Some(host) = self.host.as_deref() {
                for entry in &mut self.tracked {
                    if entry.applied.take().is_some()
                        && let Some(inner) = entry.weak.upgrade()
                    {
                        inner.backend.hide_if_in_host(host);
                    }
                }
            }
            self.shown.clear();
            return;
        }
        let Some(host) = self.ensure_host() else {
            return;
        };
        let winners = dedup_last_indices(draws);
        let mut next_shown = Vec::with_capacity(winners.len());
        let mut visible_clips: Vec<*mut AnyObject> = Vec::with_capacity(winners.len());
        let mut seen_ids: Vec<NativeViewId> = Vec::with_capacity(winners.len());

        for idx in winners {
            let draw = &draws[idx];
            let Some(inner) = draw.upgrade_inner() else {
                continue;
            };
            let Some(clip) = inner.backend.clip.as_ref() else {
                continue;
            };
            let state = AppliedState::from_draw(draw, scale);
            let was_in_host = inner.backend.is_in_host(&host);
            if !was_in_host {
                // SAFETY: attaches `clip` to `host` on the main thread.
                unsafe {
                    let _: () = msg_send![&*host, addSubview: &**clip];
                }
            }
            let prev = if let Some(entry) = self.tracked.iter_mut().find(|t| t.id == draw.view_id) {
                let prev = if was_in_host { entry.applied } else { None };
                entry.applied = Some(state);
                prev
            } else {
                self.tracked.push(Tracked {
                    id: draw.view_id,
                    weak: draw.weak.clone(),
                    applied: Some(state),
                });
                None
            };
            inner.backend.apply_state(prev, state);
            visible_clips.push(Retained::as_ptr(clip).cast::<AnyObject>().cast_mut());
            seen_ids.push(draw.view_id);
            next_shown.push(state);
        }

        // Hide previously shown slots absent from this frame (leaving them in `host` so
        // `in_window()` remains true and web views survive conditional unmount or modal cover).
        for entry in &mut self.tracked {
            if !seen_ids.contains(&entry.id)
                && entry.applied.take().is_some()
                && let Some(inner) = entry.weak.upgrade()
            {
                inner.backend.hide_if_in_host(&host);
            }
        }

        // Match AppKit subview stacking to Rune's paint order only when the order differs.
        if visible_clips.len() > 1 && !subview_order_matches(&host, &visible_clips) {
            let mut prev: *const AnyObject = ptr::null();
            for clip_ptr in visible_clips {
                // SAFETY: every pointer in `visible_clips` is a live `ClipView` subview of `host`
                // held by a live `NativeViewInner` during this frame.
                unsafe {
                    let _: () = msg_send![
                        &*host,
                        addSubview: clip_ptr,
                        positioned: NS_WINDOW_ABOVE,
                        relativeTo: prev
                    ];
                }
                prev = clip_ptr;
            }
        }

        self.shown = next_shown;
    }

    #[cfg(test)]
    pub(super) fn sync_into_view(
        &mut self,
        parent: &AnyObject,
        draws: &[NativeViewDraw],
        scale: f32,
    ) {
        if self.view.is_none() {
            // SAFETY: test passes a live offscreen `NSView` on the main thread.
            self.view = unsafe { Retained::retain((parent as *const AnyObject).cast_mut()) };
        }
        self.active = !draws.is_empty();
        let mut tx = Transaction::begin();
        self.sync_draws(draws, scale);
        tx.commit();
    }

    #[cfg(test)]
    pub(super) fn host_ptr(&self) -> Option<*mut AnyObject> {
        self.host.as_ref().map(|h| Retained::as_ptr(h).cast::<AnyObject>().cast_mut())
    }

    #[cfg(test)]
    pub(super) fn tracked_len(&self) -> usize {
        self.tracked.len()
    }
}

fn subview_order_matches(host: &HostView, wanted: &[*mut AnyObject]) -> bool {
    // SAFETY: main-thread read of `-[NSView subviews]`.
    unsafe {
        let subviews: *mut AnyObject = msg_send![host, subviews];
        let Some(subviews) = subviews.as_ref() else {
            return false;
        };
        let count: usize = msg_send![subviews, count];
        let mut cursor = 0usize;
        for i in 0..count {
            if cursor == wanted.len() {
                return true;
            }
            let child: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
            if child == wanted[cursor] {
                cursor += 1;
            }
        }
        cursor == wanted.len()
    }
}

impl Drop for NativeViews {
    fn drop(&mut self) {
        self.detach_all();
    }
}