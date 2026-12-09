//! macOS (`AppKit`) native view hosting (`NSView`).
//!
//! Each [`NativeView`](super::NativeView) owns a pair of flipped `NSView`s on the main thread:
//! - an outer `RuneNativeViewClip` view positioned at the visible clipped rectangle, which clips
//!   its child (`clipsToBounds` + `layer.masksToBounds`), applies opacity and `hidden`, and
//!   suppresses `hitTest:` / accessibility when `El::inert` is active, flanked by two zero-size,
//!   hit-test- and accessibility-transparent `RuneNativeViewTabStop` key-view sentinels;
//! - an inner `RuneNativeViewContainer` view exposed to the app via `HasWindowHandle`
//!   (`AppKitWindowHandle`), positioned at `(rect.x - clip.x, rect.y - clip.y, rect.w, rect.h)`
//!   so scroll/ancestor clipping never resizes the hosted child view, applying corner radius and
//!   continuous corner curve, and sizing every direct app subview to match its own `bounds`.
//!
//! Per-window [`NativeViews`] mounts active clip wrappers inside a transparent, flipped
//! `RuneNativeViewHost` above the `CAMetalLayer` (`zPosition = 2.0`, above `system_material`'s
//! `1.0`), synchronizes all geometry, clip, alpha, hidden, and z-order updates inside the same
//! `CATransaction` as the Metal drawable, and coordinates deferred AppKit first-responder
//! handoff and KVO click-in sync.

#![allow(unsafe_code)]

mod backend;
mod focus;
mod views;
mod watch;

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::CGRect;

use crate::system_material::{PresentFlag, STATIC_SETTLE_FRAMES, material_sync_flag};

use super::focus::{FocusInbox, PlatformFocusEvent, ResponderCommand};
use super::{
    AppliedState, NativeViewDraw, NativeViewId, NativeViewInner, dedup_last_indices,
    shown_matches_draws,
};
pub(crate) use self::backend::Backend;
use self::views::{AUTORESIZE_WIDTH_HEIGHT, HostIvars, HostView, Transaction};
use self::watch::{DispatchState, FirstResponderWatch};

/// `NSWindowOrderingMode::NSWindowAbove`.
const NS_WINDOW_ABOVE: isize = 1;
/// Above `system_material::macos`'s `CAMetalLayer` (`zPosition = 1.0`).
const HOST_Z_POSITION: f64 = 2.0;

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
    inbox: Rc<FocusInbox>,
    dispatch: Rc<DispatchState>,
    watch: Rc<RefCell<Option<FirstResponderWatch>>>,
}

impl NativeViews {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        let inbox = Rc::new(FocusInbox::default());
        let dispatch = DispatchState::new(Rc::clone(&inbox));
        Self {
            active: false,
            view: None,
            host: None,
            metal: None,
            flag,
            static_frames: 0,
            tracked: Vec::new(),
            shown: Vec::new(),
            inbox,
            dispatch,
            watch: Rc::new(RefCell::new(None)),
        }
    }

    /// Installs the event-loop wake callback triggered when a hosted native view reports a focus
    /// transition (`Entered`, `Refused`, `ClickedIn`, or `TabbedOut`).
    pub(crate) fn set_wake(&self, wake: Rc<dyn Fn()>) {
        self.inbox.set_wake(Some(wake));
    }

    /// Schedules a deferred AppKit first-responder command onto the main dispatch queue so
    /// synchronous responder callbacks never re-enter an active frame or `CATransaction`.
    pub(crate) fn schedule_focus(&self, cmd: ResponderCommand) {
        self.dispatch.schedule(cmd);
    }

    /// Drains all inbound focus events emitted by hosted native views in this window.
    pub(crate) fn take_focus_events(&self) -> Vec<PlatformFocusEvent> {
        self.inbox.take_all()
    }

    /// Whether `window.firstResponder` currently sits inside any hosted native view in this
    /// window (used when a pointer press lands directly on winit's content view).
    pub(crate) fn has_hosted_first_responder(&self) -> bool {
        self.dispatch.has_hosted_first_responder()
    }

    /// Schedules restoring first responder to winit's content view after a click lands outside
    /// every hosted native view, unless a newer `Enter` command is already queued.
    pub(crate) fn schedule_reclaim_on_rune_press(&self) {
        self.dispatch.schedule_reclaim_if_idle(None);
    }

    fn ensure_responder_watch(&self) {
        let Some(parent) = self.view.as_ref() else {
            return;
        };
        // SAFETY: main-thread `-[NSView window]` read on retained content view.
        let win_ptr: *mut AnyObject = unsafe { msg_send![&**parent, window] };
        let Some(window) = (unsafe { Retained::retain(win_ptr) }) else {
            *self.watch.borrow_mut() = None;
            return;
        };
        let mut slot = self.watch.borrow_mut();
        if slot.as_ref().is_some_and(|w| w.watches_ptr(Retained::as_ptr(&window))) {
            return;
        }
        *slot = FirstResponderWatch::attach(&window, &self.dispatch);
    }

    fn sync_dispatch_slots(&self) {
        let slots = self
            .tracked
            .iter()
            .map(|t| (t.id, t.weak.clone()))
            .collect();
        self.dispatch.set_slots(slots);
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
        *self.watch.borrow_mut() = None;
        if let Some(host) = self.host.take() {
            for entry in self.tracked.drain(..) {
                if let Some(inner) = entry.weak.upgrade() {
                    let _had = inner.backend.detach_if_in_host(&host);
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
        self.dispatch.clear();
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
                let host: Retained<HostView> = msg_send![
                    super(mtm.alloc::<HostView>().set_ivars(HostIvars {
                        watch: Rc::downgrade(&self.watch),
                    })),
                    initWithFrame: bounds
                ];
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
        // SAFETY: retains our live `HostView` as `AnyObject` for deferred responder dispatch.
        let host_obj =
            unsafe { Retained::retain(Retained::as_ptr(&host).cast::<AnyObject>().cast_mut()) };
        self.dispatch.set_views(Some(parent), host_obj);
        self.ensure_responder_watch();
        Some(host)
    }

    fn sync_draws(&mut self, draws: &[NativeViewDraw], scale: f32) {
        self.tracked.retain(|t| t.weak.strong_count() > 0);
        let mut needs_reclaim = false;
        if draws.is_empty() {
            if let Some(host) = self.host.as_deref() {
                for entry in &mut self.tracked {
                    if entry.applied.take().is_some()
                        && let Some(inner) = entry.weak.upgrade()
                        && inner.backend.hide_if_in_host(host)
                    {
                        needs_reclaim = true;
                    }
                }
            }
            self.sync_dispatch_slots();
            if needs_reclaim {
                self.dispatch.schedule_reclaim_if_idle(None);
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
            let went_inert =
                prev.is_some_and(|p| p.hit_enabled) && !state.hit_enabled && inner.backend.holds_first_responder();
            let weak_inbox = Rc::downgrade(&self.inbox);
            *inner.inbox.borrow_mut() = Some(weak_inbox.clone());
            inner.backend.set_inbox(weak_inbox);
            inner.backend.apply_state(prev, state);
            if !was_in_host {
                inner.backend.relink_key_views();
            }
            if went_inert {
                needs_reclaim = true;
            }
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
                && inner.backend.hide_if_in_host(&host)
            {
                needs_reclaim = true;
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

        self.sync_dispatch_slots();
        if needs_reclaim {
            self.dispatch.schedule_reclaim_if_idle(None);
        }
        self.shown = next_shown;
    }

    #[cfg(test)]
    pub(super) fn flush_pending_focus(&self) {
        self.dispatch.flush();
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