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
    ClipIvars, TabStopIvars, alloc_clip, alloc_container, alloc_tab_stop, cg_rect,
    resize_subviews_to_bounds,
};

#[doc(hidden)] pub struct Backend {
    alive: Cell<bool>,
    #[doc(hidden)] pub clip: Option<Retained<NSView>>,
    hit_enabled: Rc<Cell<bool>>,
    passes_scroll: Rc<Cell<bool>>,
    mask: Rc<RefCell<ClipMask>>,
    before: Option<Retained<NSView>>,
    container: Option<Retained<NSView>>,
    after: Option<Retained<NSView>>,
    inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

impl Backend {
    #[doc(hidden)] pub fn new(id: NativeViewId) -> Self {
        let inbox = Rc::new(RefCell::new(None));
        let hit_enabled = Rc::new(Cell::new(true));
        let passes_scroll = Rc::new(Cell::new(false));
        let mask = Rc::new(RefCell::new(ClipMask::default()));
        let empty = |inbox, hit_enabled, passes_scroll, mask| Self {
            alive: Cell::new(false),
            clip: None,
            hit_enabled,
            passes_scroll,
            mask,
            before: None,
            container: None,
            after: None,
            inbox,
        };
        if !NSThread::is_main_thread() {
            return empty(inbox, hit_enabled, passes_scroll, mask);
        }
        let zero = cg_rect([0.0; 4]);
        let Some(container) = alloc_container(zero) else {
            return empty(inbox, hit_enabled, passes_scroll, mask);
        };
        let Some(clip) = alloc_clip(
            ClipIvars {
                hit_enabled: Rc::clone(&hit_enabled),
                passes_scroll: Rc::clone(&passes_scroll),
                container: ObjcWeak::from_retained(&container),
                mask: Rc::clone(&mask),
            },
            zero,
        ) else {
            return empty(inbox, hit_enabled, passes_scroll, mask);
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
            return empty(inbox, hit_enabled, passes_scroll, mask);
        };
        let Some(after) = alloc_tab_stop(
            TabStopIvars {
                view_id: id,
                dir: FocusDir::Forward,
                hit_enabled: Rc::clone(&hit_enabled),
                inbox: Rc::clone(&inbox),
            },
            zero,
        ) else {
            return empty(inbox, hit_enabled, passes_scroll, mask);
        };
        clip.set_wants_layer(true);
        clip.set_hidden(true);
        if clip.responds_to_selector(sel!(setClipsToBounds:)) {
            // SAFETY: verified `setClipsToBounds:` exists on our live main-thread `NSView`.
            unsafe {
                let (): () = msg_send![&*clip, setClipsToBounds: YES];
            }
        }
        if let Some(layer) = clip.layer() {
            layer.set_masks_to_bounds(true);
        }
        container.set_wants_layer(true);
        // Mount sentinels inside `clip` as siblings of `container` so `container.subviews`
        // remains strictly application-owned and `has_subviews()` never counts sentinels.
        clip.add_subview(&before);
        clip.add_subview(&container);
        clip.add_subview(&after);
        Self {
            alive: Cell::new(true),
            clip: Some(clip),
            hit_enabled,
            passes_scroll,
            mask,
            before: Some(before),
            container: Some(container),
            after: Some(after),
            inbox,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn set_passes_scroll(&self, passes_scroll: bool) {
        self.passes_scroll.set(passes_scroll);
    }

    #[doc(hidden)] pub fn set_inbox(&self, inbox: Weak<FocusInbox>) {
        *self.inbox.borrow_mut() = Some(inbox);
    }

    #[doc(hidden)] pub fn clip_retained(&self) -> Option<Retained<NSView>> {
        self.clip.clone()
    }

    #[doc(hidden)] pub fn relink_key_views(&self) {
        let (Some(before), Some(container), Some(after)) =
            (self.before.as_ref(), self.container.as_ref(), self.after.as_ref())
        else {
            return;
        };
        link_key_views(before, container, after);
    }

    #[doc(hidden)] pub fn enter_in_window(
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
        if !self.hit_enabled.get() {
            return false;
        }
        enter_container(window, content_view, clip, before, container, after, dir)
    }

    #[doc(hidden)] pub fn contains_active_responder(&self, responder: Option<&NSResponder>) -> bool {
        if !self.is_backed() {
            return false;
        }
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return false;
        };
        if !self.hit_enabled.get() || clip.is_hidden() {
            return false;
        }
        is_responder_inside_container(responder, container)
    }

    #[doc(hidden)] pub fn holds_first_responder(&self) -> bool {
        let Some(clip) = self.clip.as_deref() else {
            return false;
        };
        let Some(win) = clip.window() else {
            return false;
        };
        is_responder_inside_view(win.first_responder().as_deref(), clip)
    }

    #[inline]
    #[doc(hidden)] pub fn is_backed(&self) -> bool {
        NSThread::is_main_thread() && self.alive.get() && self.container.is_some()
    }

    #[doc(hidden)] pub fn in_window(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        self.container.as_ref().is_some_and(|c| c.window().is_some())
    }

    #[doc(hidden)] pub fn has_subviews(&self) -> bool {
        if !self.is_backed() {
            return false;
        }
        self.container.as_ref().is_some_and(|c| c.subviews().count() > 0)
    }

    #[inline]
    #[doc(hidden)] pub fn supports_tab_focus(&self) -> bool {
        true
    }

    #[doc(hidden)] pub fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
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

    #[doc(hidden)] pub fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        if !self.is_backed() {
            return Err(HandleError::Unavailable);
        }
        let raw = RawDisplayHandle::AppKit(AppKitDisplayHandle::new());
        // SAFETY: `AppKitDisplayHandle` carries no raw pointer and `is_backed()` verified main
        // thread liveness; `DisplayHandle` borrows `&self`.
        Ok(unsafe { DisplayHandle::borrow_raw(raw) })
    }

    #[doc(hidden)] pub fn apply_state(&self, prev: Option<&AppliedState>, next: &AppliedState) {
        let (Some(clip_view), Some(container)) = (self.clip.as_deref(), self.container.as_ref()) else {
            return;
        };
        self.hit_enabled.set(next.hit_enabled);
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
        let inner_changed = prev.is_none_or(|p| p.inner_frame != next.inner_frame);
        let placement_changed = prev.is_none_or(|p| p.placement != next.placement);
        let cutouts_changed = prev.is_none_or(|p| p.cutouts != next.cutouts);
        let rounded_changed = prev.is_none_or(|p| p.rounded_clip != next.rounded_clip);
        let has_mask = !next.cutouts.is_empty() || next.rounded_clip.is_some();
        let mask_changed = placement_changed
            || cutouts_changed
            || rounded_changed
            || (has_mask
                && prev.is_none_or(|p| {
                    p.clip_frame[2] != next.clip_frame[2]
                        || p.clip_frame[3] != next.clip_frame[3]
                }))
            || (next.rounded_clip.is_some() && !next.cutouts.is_empty() && inner_changed);
        if mask_changed {
            let mask = ClipMask::new(next.clip_frame[2], next.clip_frame[3], next.cutouts.clone())
                .with_rounded_clip(next.rounded_clip);
            // Under-hosted views rely on Rune's canvas compositing above them rather than a
            // `CAShapeLayer` cutout mask, so apply only the ancestor rounded clip visually
            // (clearing when `None`) while still updating `ClipView`'s hit-test mask for
            // non-modal occluders.
            if let Some(layer) = clip_view.layer() {
                let cont_layer = container.layer();
                let cont_arg = cont_layer.as_deref().map(|l| (l.as_any_object(), next.inner_frame));
                let visual_mask;
                let applied = if next.placement == NativeViewPlacement::Under {
                    visual_mask = ClipMask::default().with_rounded_clip(next.rounded_clip);
                    &visual_mask
                } else {
                    &mask
                };
                // SAFETY: main-thread `CALayer` mask update on our layer-backed views.
                unsafe {
                    super::super::apple_mask::apply_clip_mask_layers(
                        layer.as_any_object(),
                        next.clip_frame[2],
                        next.clip_frame[3],
                        cont_arg,
                        applied,
                    );
                }
            }
            *self.mask.borrow_mut() = mask;
        }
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

    #[doc(hidden)] pub fn hide_if_in_host(&self, host: &NSView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        if !self.is_in_host(host) {
            return false;
        }
        let had_responder = self.holds_first_responder();
        clip.set_hidden(true);
        had_responder
    }

    #[doc(hidden)] pub fn detach_if_in_host(&self, host: &NSView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        if !self.is_in_host(host) {
            return false;
        }
        let had_responder = self.holds_first_responder();
        clip.remove_from_superview();
        had_responder
    }

    #[doc(hidden)] pub fn is_in_host(&self, host: &NSView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        let sup = clip.superview();
        sup.as_deref().is_some_and(|s| ptr::eq(s, host))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn clip_view(&self) -> Option<Retained<NSView>> {
        self.clip_retained()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn before_stop_view(&self) -> Option<Retained<NSView>> {
        self.before.clone()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn after_stop_view(&self) -> Option<Retained<NSView>> {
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
            clip.remove_from_superview();
        }
        self.after = None;
        self.container = None;
        self.before = None;
        self.clip = None;
    }
}
