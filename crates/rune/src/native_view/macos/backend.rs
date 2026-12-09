//! Per-slot macOS (`AppKit`) container wrapper owning `ClipView`, `ContainerView`, and
//! flanking zero-size `TabStopView` key-view exit sentinels.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::NonNull;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, msg_send, sel};
use winit::raw_window_handle::{AppKitWindowHandle, HandleError, RawWindowHandle, WindowHandle};

use super::super::focus::{FocusDir, FocusInbox};
use super::super::{AppliedState, NativeViewId};
use super::focus::{
    enter_container, is_responder_inside_container, is_responder_inside_view, link_key_views,
};
use super::views::{
    ClipIvars, ClipView, ContainerView, HostView, TabStopIvars, TabStopView, cg_rect,
    resize_subviews_to_bounds,
};

#[inline]
fn as_obj<T: objc2::Message>(v: &Retained<T>) -> &AnyObject {
    // SAFETY: every Objective-C `Message` object shares `AnyObject`'s layout.
    unsafe { &*Retained::as_ptr(v).cast::<AnyObject>() }
}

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
            let clip: Retained<ClipView> = msg_send![
                super(mtm.alloc::<ClipView>().set_ivars(ClipIvars {
                    hit_enabled: Rc::clone(&hit_enabled),
                })),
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

            let before: Retained<TabStopView> = msg_send![
                super(mtm.alloc::<TabStopView>().set_ivars(TabStopIvars {
                    view_id: id,
                    dir: FocusDir::Backward,
                    hit_enabled: Rc::clone(&hit_enabled),
                    inbox: Rc::clone(&inbox),
                })),
                initWithFrame: zero
            ];
            let container: Retained<ContainerView> =
                msg_send![super(mtm.alloc::<ContainerView>().set_ivars(())), initWithFrame: zero];
            let _: () = msg_send![&*container, setWantsLayer: true];
            let after: Retained<TabStopView> = msg_send![
                super(mtm.alloc::<TabStopView>().set_ivars(TabStopIvars {
                    view_id: id,
                    dir: FocusDir::Forward,
                    hit_enabled,
                    inbox: Rc::clone(&inbox),
                })),
                initWithFrame: zero
            ];
            // Mount sentinels inside `clip` as siblings of `container` so `container.subviews`
            // remains strictly application-owned and `has_subviews()` never counts sentinels.
            let _: () = msg_send![&*clip, addSubview: &*before];
            let _: () = msg_send![&*clip, addSubview: &*container];
            let _: () = msg_send![&*clip, addSubview: &*after];
            (clip, before, container, after)
        };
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

    pub(super) fn clip_retained(&self) -> Option<Retained<AnyObject>> {
        let clip = self.clip.as_ref()?;
        // SAFETY: retains our live `ClipView` as `AnyObject` on the main thread.
        unsafe { Retained::retain(Retained::as_ptr(clip).cast::<AnyObject>().cast_mut()) }
    }

    pub(super) fn relink_key_views(&self) {
        let (Some(before), Some(container), Some(after)) =
            (self.before.as_ref(), self.container.as_ref(), self.after.as_ref())
        else {
            return;
        };
        // SAFETY: main-thread key-view linking among live retained sibling views.
        unsafe { link_key_views(as_obj(before), as_obj(container), as_obj(after)) };
    }

    pub(super) fn enter_in_window(
        &self,
        window: &AnyObject,
        content_view: &AnyObject,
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
        // SAFETY: main-thread key-view selection on live retained `NSView`s in `window`.
        unsafe {
            enter_container(
                window,
                content_view,
                as_obj(clip),
                as_obj(before),
                as_obj(container),
                as_obj(after),
                dir,
            )
        }
    }

    pub(super) fn contains_active_responder(&self, responder: *mut AnyObject) -> bool {
        if !self.is_backed() {
            return false;
        }
        let (Some(clip), Some(container)) = (self.clip.as_ref(), self.container.as_ref()) else {
            return false;
        };
        if !clip.ivars().hit_enabled.get() {
            return false;
        }
        // SAFETY: main-thread `isHidden` and ancestry query on live views.
        unsafe {
            let hidden: bool = msg_send![&**clip, isHidden];
            if hidden {
                return false;
            }
            is_responder_inside_container(responder, as_obj(container))
        }
    }

    pub(super) fn holds_first_responder(&self) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: main-thread `window` / `firstResponder` ancestry query on live `ClipView`.
        unsafe {
            let win: *mut AnyObject = msg_send![&**clip, window];
            let Some(win) = win.as_ref() else {
                return false;
            };
            let resp: *mut AnyObject = msg_send![win, firstResponder];
            is_responder_inside_view(resp, as_obj(clip))
        }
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

    pub(super) fn apply_state(&self, prev: Option<AppliedState>, next: AppliedState) {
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

    pub(super) fn hide_if_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        if !self.is_in_host(host) {
            return false;
        }
        let had_responder = self.holds_first_responder();
        // SAFETY: main-thread `-[NSView setHidden:]` on our live wrapper still inside `host`.
        unsafe {
            let _: () = msg_send![&**clip, setHidden: true];
        }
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
        // SAFETY: main-thread removal of our live wrapper from `host`.
        unsafe {
            let _: () = msg_send![&**clip, removeFromSuperview];
        }
        had_responder
    }

    pub(super) fn is_in_host(&self, host: &HostView) -> bool {
        let Some(clip) = self.clip.as_ref() else {
            return false;
        };
        // SAFETY: main-thread pointer identity check against `-[NSView superview]`.
        let sup: *mut AnyObject = unsafe { msg_send![&**clip, superview] };
        let host_ptr = (host as *const HostView).cast::<AnyObject>().cast_mut();
        sup == host_ptr
    }

    #[cfg(test)]
    pub(in crate::native_view) fn clip_ptr(&self) -> Option<*mut AnyObject> {
        self.clip.as_ref().map(|c| Retained::as_ptr(c).cast::<AnyObject>().cast_mut())
    }

    #[cfg(test)]
    pub(in crate::native_view) fn before_stop_ptr(&self) -> Option<*mut AnyObject> {
        self.before.as_ref().map(|v| Retained::as_ptr(v).cast::<AnyObject>().cast_mut())
    }

    #[cfg(test)]
    pub(in crate::native_view) fn after_stop_ptr(&self) -> Option<*mut AnyObject> {
        self.after.as_ref().map(|v| Retained::as_ptr(v).cast::<AnyObject>().cast_mut())
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.alive.set(false);
        *self.inbox.borrow_mut() = None;
        if MainThreadMarker::new().is_some()
            && let Some(clip) = self.clip.as_ref()
        {
            // SAFETY: main-thread teardown detaches `clip` (and its child `container` /
            // sentinels) when the last `NativeView` clone drops.
            unsafe {
                let _: () = msg_send![&**clip, removeFromSuperview];
            }
        }
        self.after = None;
        self.container = None;
        self.before = None;
        self.clip = None;
    }
}

