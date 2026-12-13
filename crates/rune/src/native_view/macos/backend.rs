//! Per-slot macOS (`AppKit`) container wrapper owning `ClipView`, `ContainerView`, and
//! flanking zero-size `TabStopView` key-view exit sentinels.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::rc::{Rc, Weak};

use objc2::rc::{Retained, Weak as ObjcWeak};
use objc2::runtime::AnyObject;
use objc2::{ClassType, DefinedClass, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{NSResponder, NSView, NSWindow};
use objc2_foundation::NSObjectProtocol;
use winit::raw_window_handle::{AppKitDisplayHandle, AppKitWindowHandle, DisplayHandle, HandleError, RawDisplayHandle, RawWindowHandle, WindowHandle};

use super::super::cutout::ClipMask;
use super::super::focus::{FocusDir, FocusInbox};
use super::super::{AppliedState, NativeViewId, NativeViewPlacement};
use super::focus::{
    enter_container, is_responder_inside_container, is_responder_inside_view, link_key_views,
};
use super::views::{
    ClipIvars, ClipView, ContainerView, HostView, TabStopIvars, TabStopView, cg_rect,
    resize_subviews_to_bounds,
};

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static AnyObject;
    static kCACornerCurveCircular: &'static AnyObject;
}

pub(crate) struct Backend {
    alive: Cell<bool>,
    pub(super) clip: Option<Retained<ClipView>>,
    before: Option<Retained<TabStopView>>,
    container: Option<Retained<ContainerView>>,
    after: Option<Retained<TabStopView>>,
    inbox: Rc<RefCell<Option<Weak<FocusInbox>>>>,
}

impl Backend {
    pub(crate) fn new(id: NativeViewId) -> Self {
        let inbox = Rc::new(RefCell::new(None));
        let Some(mtm) = MainThreadMarker::new() else {
            return Self {
                alive: Cell::new(false),
                clip: None,
                before: None,
                container: None,
                after: None,
                inbox,
            };
        };
        let zero = cg_rect([0.0; 4]);
        let hit_enabled = Rc::new(Cell::new(true));
        // SAFETY: `mtm` proves we are on the AppKit main thread; `initWithFrame:` is `NSView`'s
        // designated initializer immediately following `set_ivars`.
        let (clip, before, container, after) = unsafe {
            let container: Retained<ContainerView> =
                msg_send![super(mtm.alloc::<ContainerView>().set_ivars(())), initWithFrame: zero];
            let container_view = Retained::into_super(Retained::clone(&container));
            let clip: Retained<ClipView> = msg_send![
                super(mtm.alloc::<ClipView>().set_ivars(ClipIvars {
                    hit_enabled: Rc::clone(&hit_enabled),
                    container: ObjcWeak::from_retained(&container_view),
                    mask: Rc::new(RefCell::new(ClipMask::default())),
                })),
                initWithFrame: zero
            ];
            let before: Retained<TabStopView> = msg_send![
                super(mtm.alloc::<TabStopView>().set_ivars(TabStopIvars {
                    view_id: id,
                    dir: FocusDir::Backward,
                    hit_enabled: Rc::clone(&hit_enabled),
                    inbox: Rc::clone(&inbox),
                })),
                initWithFrame: zero
            ];
            let after: Retained<TabStopView> = msg_send![
                super(mtm.alloc::<TabStopView>().set_ivars(TabStopIvars {
                    view_id: id,
                    dir: FocusDir::Forward,
                    hit_enabled,
                    inbox: Rc::clone(&inbox),
                })),
                initWithFrame: zero
            ];
            (clip, before, container, after)
        };
        clip.setWantsLayer(true);
        clip.setHidden(true);
        if clip.as_super().respondsToSelector(sel!(setClipsToBounds:)) {
            clip.setClipsToBounds(true);
        }
        // SAFETY: main-thread `CALayer` `masksToBounds` write on our layer-backed `ClipView`.
        unsafe {
            let clip_layer: *mut AnyObject = msg_send![&*clip, layer];
            if let Some(layer) = clip_layer.as_ref() {
                let _: () = msg_send![layer, setMasksToBounds: true];
            }
        }
        container.setWantsLayer(true);
        // Mount sentinels inside `clip` as siblings of `container` so `container.subviews`
        // remains strictly application-owned and `has_subviews()` never counts sentinels.
        clip.addSubview(before.as_super());
        clip.addSubview(container.as_super());
        clip.addSubview(after.as_super());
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
        self.clip.clone().map(Retained::into_super)
    }

    pub(super) fn relink_key_views(&self) {
        let (Some(before), Some(container), Some(after)) =
            (self.before.as_ref(), self.container.as_ref(), self.after.as_ref())
        else {
            return;
        };
        link_key_views(before.as_super(), container.as_super(), after.as_super());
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
        if !clip.ivars().hit_enabled.get() {
            return false;
        }
        enter_container(
            window,
            content_view,
            clip.as_super(),
            before.as_super(),
            container.as_super(),
            after.as_super(),
            dir,
        )
    }

    pub(super) fn contains_active_responder(&self, responder: Option<&NSResponder>) -> bool {
        if !self.is_backed() {
            return false;
        }
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return false;
        };
        if !clip.ivars().hit_enabled.get() || clip.isHidden() {
            return false;
        }
        is_responder_inside_container(responder, container.as_super())
    }

    pub(super) fn holds_first_responder(&self) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        let Some(win) = clip.window() else {
            return false;
        };
        is_responder_inside_view(win.firstResponder().as_deref(), clip.as_super())
    }

    #[inline]
    pub(crate) fn is_backed(&self) -> bool {
        MainThreadMarker::new().is_some() && self.alive.get() && self.container.is_some()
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
        let ptr = NonNull::new(Retained::as_ptr(container).cast::<c_void>().cast_mut())
            .ok_or(HandleError::Unavailable)?;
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
        clip.ivars().hit_enabled.set(next.hit_enabled);
        if prev.is_none() {
            clip.setHidden(false);
        }
        if prev.is_none_or(|p| p.alpha != next.alpha) {
            clip.setAlphaValue(next.alpha);
        }
        let clip_changed = prev.is_none_or(|p| p.clip_frame != next.clip_frame);
        if clip_changed {
            clip.setFrame(cg_rect(next.clip_frame));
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
            // SAFETY: main-thread `CALayer` mask update on our layer-backed `ClipView`.
            // Under-hosted views rely on Rune's canvas compositing above them rather than a
            // `CAShapeLayer` cutout mask, so clear `CALayer.mask` to `nil` while still updating
            // `ClipView`'s hit-test mask for non-modal occluders.
            unsafe {
                let clip_layer: *mut AnyObject = msg_send![&**clip, layer];
                if let Some(layer) = clip_layer.as_ref() {
                    if next.placement == NativeViewPlacement::Under {
                        let nil: *const AnyObject = ptr::null();
                        let _: () = msg_send![layer, setMask: nil];
                    } else {
                        super::super::apple_mask::apply_clip_mask(
                            layer,
                            next.clip_frame[2],
                            next.clip_frame[3],
                            &mask,
                        );
                    }
                }
            }
            *clip.ivars().mask.borrow_mut() = mask;
        }
        let inner_changed = prev.is_none_or(|p| p.inner_frame != next.inner_frame);
        if inner_changed {
            container.setFrame(cg_rect(next.inner_frame));
            resize_subviews_to_bounds(container);
        }
        let corner_changed =
            prev.is_none_or(|p| p.radius != next.radius || p.continuous != next.continuous);
        if corner_changed {
            // SAFETY: main-thread `CALayer` corner property setters on our layer-backed container.
            unsafe {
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
        }
        if clip_changed || inner_changed {
            clip.layoutSubtreeIfNeeded();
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
        clip.setHidden(true);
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
        clip.removeFromSuperview();
        had_responder
    }

    pub(super) fn is_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: `clip` is a live `NSView` on the main thread; its superview (when attached) is
        // live for the duration of this call.
        let sup = unsafe { clip.superview() };
        sup.as_deref().is_some_and(|s| ptr::eq(s, host.as_super()))
    }

    #[cfg(test)]
    pub(in crate::native_view) fn clip_view(&self) -> Option<Retained<NSView>> {
        self.clip.clone().map(Retained::into_super)
    }

    #[cfg(test)]
    pub(in crate::native_view) fn before_stop_view(&self) -> Option<Retained<NSView>> {
        self.before.clone().map(Retained::into_super)
    }

    #[cfg(test)]
    pub(in crate::native_view) fn after_stop_view(&self) -> Option<Retained<NSView>> {
        self.after.clone().map(Retained::into_super)
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        *self.inbox.borrow_mut() = None;
        if MainThreadMarker::new().is_some()
            && let Some(clip) = self.clip.as_ref()
        {
            clip.removeFromSuperview();
        }
        self.after = None;
        self.container = None;
        self.before = None;
        self.clip = None;
    }
}

