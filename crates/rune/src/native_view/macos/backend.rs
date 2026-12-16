//! Per-slot macOS (`AppKit`) container wrapper owning `ClipView`, `ContainerView`, and
//! flanking zero-size `TabStopView` key-view exit sentinels.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::rc::{Rc, Weak};

use rune_objc::app_kit::{NSResponder, NSView, NSWindow};
use rune_objc::foundation::NSThread;
use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
use rune_objc::{Retained, Weak as ObjcWeak, YES, msg_send, sel};
use winit::raw_window_handle::{
    AppKitDisplayHandle, AppKitWindowHandle, DisplayHandle, HandleError, RawDisplayHandle,
    RawWindowHandle, WindowHandle,
};

use super::super::cutout::ClipMask;
use super::super::focus::{FocusDir, FocusInbox};
use super::super::{AppliedState, NativeViewId, NativeViewPlacement};
use super::focus::{
    enter_container, is_responder_inside_container, is_responder_inside_view, link_key_views,
};
use super::views::{
    ClipIvars, ClipView, HostView, TabStopIvars, alloc_clip, alloc_container, alloc_tab_stop,
    cg_rect, resize_subviews_to_bounds,
};

pub(crate) struct Backend {
    alive: Cell<bool>,
    // TODO(rune-objc): switch to `rune_objc::Retained<NSView>` once `native_view/macos/mod.rs` migrates.
    pub(super) clip: Option<objc2::rc::Retained<ClipView>>,
    before: Option<Retained<NSView>>,
    container: Option<Retained<NSView>>,
    after: Option<Retained<NSView>>,
    inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

impl Backend {
    pub(crate) fn new(id: NativeViewId) -> Self {
        let inbox = Rc::new(RefCell::new(None));
        let empty = |inbox| Self {
            alive: Cell::new(false),
            clip: None,
            before: None,
            container: None,
            after: None,
            inbox,
        };
        if !NSThread::is_main_thread() {
            return empty(inbox);
        }
        let zero = cg_rect([0.0; 4]);
        let hit_enabled = Rc::new(Cell::new(true));
        let Some(container) = alloc_container(zero) else {
            return empty(inbox);
        };
        let Some(clip) = alloc_clip(
            ClipIvars {
                hit_enabled: Rc::clone(&hit_enabled),
                container: ObjcWeak::from_retained(&container),
                mask: Rc::new(RefCell::new(ClipMask::default())),
            },
            zero,
        ) else {
            return empty(inbox);
        };
        let Some(before) = alloc_tab_stop(
            TabStopIvars {
                view_id: id,
                dir: FocusDir::Backward,
                hit_enabled: Rc::clone(&hit_enabled),
                inbox: Rc::clone(&inbox),
            },
            zero,
        ) else {
            return empty(inbox);
        };
        let Some(after) = alloc_tab_stop(
            TabStopIvars {
                view_id: id,
                dir: FocusDir::Forward,
                hit_enabled,
                inbox: Rc::clone(&inbox),
            },
            zero,
        ) else {
            return empty(inbox);
        };
        let clip_view = clip.as_rune_view();
        clip_view.set_wants_layer(true);
        clip_view.set_hidden(true);
        if clip_view.responds_to_selector(sel!(setClipsToBounds:)) {
            // SAFETY: verified `setClipsToBounds:` exists on our live main-thread `NSView`.
            unsafe {
                let (): () = msg_send![clip_view, setClipsToBounds: YES];
            }
        }
        if let Some(layer) = clip_view.layer() {
            layer.set_masks_to_bounds(true);
        }
        container.set_wants_layer(true);
        // Mount sentinels inside `clip` as siblings of `container` so `container.subviews`
        // remains strictly application-owned and `has_subviews()` never counts sentinels.
        clip_view.add_subview(&before);
        clip_view.add_subview(&container);
        clip_view.add_subview(&after);
        Self {
            alive: Cell::new(true),
            clip: Some(clip),
            before: Some(before),
            container: Some(container),
            after: Some(after),
            inbox,
        }
    }

    pub(super) fn set_inbox(&self, inbox: Weak<FocusInbox>) {
        *self.inbox.borrow_mut() = Some(inbox);
    }

    pub(super) fn clip_retained(&self) -> Option<Retained<NSView>> {
        let clip = self.clip.as_ref()?;
        // SAFETY: `clip` is a live `NSView` owned by `self`; `retain_raw` adds a `+1` reference.
        unsafe { Retained::retain_raw(clip.as_rune_view().as_ptr()) }
    }

    pub(super) fn relink_key_views(&self) {
        let (Some(before), Some(container), Some(after)) =
            (self.before.as_ref(), self.container.as_ref(), self.after.as_ref())
        else {
            return;
        };
        link_key_views(before, container, after);
    }

    pub(super) fn enter_in_window(
        &self,
        window: &NSWindow,
        content_view: &NSView,
        dir: FocusDir,
    ) -> bool {
        if !self.is_backed() {
            return false;
        }
        let (Some(clip), Some(before), Some(container), Some(after)) = (
            self.clip.as_ref(),
            self.before.as_ref(),
            self.container.as_ref(),
            self.after.as_ref(),
        ) else {
            return false;
        };
        if !clip.hit_enabled().get() {
            return false;
        }
        enter_container(window, content_view, clip.as_rune_view(), before, container, after, dir)
    }

    pub(super) fn contains_active_responder(&self, responder: Option<&NSResponder>) -> bool {
        if !self.is_backed() {
            return false;
        }
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return false;
        };
        if !clip.hit_enabled().get() || clip.as_rune_view().is_hidden() {
            return false;
        }
        is_responder_inside_container(responder, container)
    }

    pub(super) fn holds_first_responder(&self) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        let clip_view = clip.as_rune_view();
        let Some(win) = clip_view.window() else {
            return false;
        };
        is_responder_inside_view(win.first_responder().as_deref(), clip_view)
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        NSThread::is_main_thread() && self.alive.get() && self.container.is_some()
    }

    pub(crate) fn in_window(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        self.container.as_ref().is_some_and(|c| c.window().is_some())
    }

    pub(crate) fn has_subviews(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        self.container.as_ref().is_some_and(|c| c.subviews().count() > 0)
    }

    #[inline]
    pub(crate) fn supports_tab_focus(&self) -> bool {
        true
    }

    pub(crate) fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let Some(container) = self.container.as_ref() else {
            return Err(HandleError::Unavailable);
        };
        let ptr = container.as_non_null().cast::<c_void>();
        let raw = RawWindowHandle::AppKit(AppKitWindowHandle::new(ptr));
        // SAFETY: `self` owns a live retained `ContainerView` (`NSView`) on the main thread; the
        // returned `WindowHandle` borrows `&self`, and `alive` is cleared before teardown.
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }

    pub(crate) fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        // SAFETY: `AppKitDisplayHandle` carries no raw pointer and `is_backed()` verified main
        // thread liveness; `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    pub(super) fn apply_state(&self, prev: Option<&AppliedState>, next: &AppliedState) {
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return;
        };
        let clip_view = clip.as_rune_view();
        clip.hit_enabled().set(next.hit_enabled);
        if prev.is_none() {
            clip_view.set_hidden(false);
        }
        if prev.is_none_or(|p| p.alpha != next.alpha) {
            // SAFETY: `clip_view` is a live `NSView` on the AppKit main thread.
            unsafe {
                let (): () = msg_send![clip_view, setAlphaValue: next.alpha];
            }
        }
        let clip_changed = prev.is_none_or(|p| p.clip_frame != next.clip_frame);
        if clip_changed {
            clip_view.set_frame(cg_rect(next.clip_frame));
        }
        let placement_changed = prev.is_none_or(|p| p.placement != next.placement);
        let cutouts_changed = prev.is_none_or(|p| p.cutouts != next.cutouts);
        let mask_changed = placement_changed
            || cutouts_changed
            || (!next.cutouts.is_empty()
                && prev.is_none_or(|p| {
                    p.clip_frame[2] != next.clip_frame[2]
                        || p.clip_frame[3] != next.clip_frame[3]
                }));
        if mask_changed {
            let mask = ClipMask::new(next.clip_frame[2], next.clip_frame[3], next.cutouts.clone());
            // Under-hosted views rely on Rune's canvas compositing above them rather than a
            // `CAShapeLayer` cutout mask, so clear `CALayer.mask` to `nil` while still updating
            // `ClipView`'s hit-test mask for non-modal occluders.
            if let Some(layer) = clip_view.layer() {
                if next.placement == NativeViewPlacement::Under {
                    layer.set_mask(None);
                } else {
                    // SAFETY: main-thread `CALayer` mask update on our layer-backed `ClipView`.
                    unsafe {
                        super::super::apple_mask::apply_clip_mask(
                            layer.as_any_object(),
                            next.clip_frame[2],
                            next.clip_frame[3],
                            &mask,
                        );
                    }
                }
            }
            *clip.mask().borrow_mut() = mask;
        }
        let inner_changed = prev.is_none_or(|p| p.inner_frame != next.inner_frame);
        if inner_changed {
            container.set_frame(cg_rect(next.inner_frame));
            resize_subviews_to_bounds(container);
        }
        let corner_changed =
            prev.is_none_or(|p| p.radius != next.radius || p.continuous != next.continuous);
        if corner_changed
            && let Some(layer) = container.layer()
        {
            layer.set_corner_radius(next.radius);
            // SAFETY: QuartzCore corner-curve constants are valid process-global `NSString *`.
            unsafe {
                let curve = if next.continuous {
                    kCACornerCurveContinuous
                } else {
                    kCACornerCurveCircular
                };
                layer.set_corner_curve(curve);
            }
            layer.set_masks_to_bounds(next.radius > 0.0);
        }
        if clip_changed || inner_changed {
            // SAFETY: `clip_view` is a live `NSView` on the AppKit main thread.
            unsafe {
                let (): () = msg_send![clip_view, layoutSubtreeIfNeeded];
            }
        }
    }

    pub(super) fn hide_if_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        if !self.is_in_host(host) {
            return false;
        }
        let had_responder = self.holds_first_responder();
        clip.as_rune_view().set_hidden(true);
        had_responder
    }

    pub(super) fn detach_if_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        if !self.is_in_host(host) {
            return false;
        }
        let had_responder = self.holds_first_responder();
        clip.as_rune_view().remove_from_superview();
        had_responder
    }

    pub(super) fn is_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        let sup = clip.as_rune_view().superview();
        sup.as_deref().is_some_and(|s| ptr::eq(s, host.as_rune_view()))
    }

    #[cfg(test)]
    pub(in crate::native_view) fn clip_view(&self) -> Option<Retained<NSView>> {
        self.clip_retained()
    }

    #[cfg(test)]
    pub(in crate::native_view) fn before_stop_view(&self) -> Option<Retained<NSView>> {
        self.before.clone()
    }

    #[cfg(test)]
    pub(in crate::native_view) fn after_stop_view(&self) -> Option<Retained<NSView>> {
        self.after.clone()
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        *self.inbox.borrow_mut() = None;
        if NSThread::is_main_thread()
            && let Some(clip) = self.clip.as_ref()
        {
            clip.as_rune_view().remove_from_superview();
        }
        self.after = None;
        self.container = None;
        self.before = None;
        self.clip = None;
    }
}
