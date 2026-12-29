//! Native tint-colored `UIView` selection handle indicators.

use rune_objc::{AnyObject, CGFloat, CGPoint, CGRect, CGSize, NO, Retained, YES, lookup_class, msg_send};

use crate::runtime::selection::touch_ui::HandleAnchor;

use super::{HANDLE_LOLLIPOP_DIAMETER_PT, HANDLE_STEM_WIDTH_PT, HandleOverlayPose};

struct HandleIndicator {
    stem: Retained<AnyObject>,
    dot: Retained<AnyObject>,
}

impl HandleIndicator {
    unsafe fn new(parent: &AnyObject) -> Option<Self> {
        let view_cls = lookup_class(c"UIView")?;
        let zero = CGRect::default();
        let make_subview = || -> Option<Retained<AnyObject>> {
            let alloc: *mut AnyObject = unsafe { msg_send![view_cls, alloc] };
            let raw: *mut AnyObject = unsafe { msg_send![alloc, initWithFrame: zero] };
            // SAFETY: `raw` is null or a +1 owned `UIView` from `initWithFrame:`.
            let v = unsafe { Retained::from_retained(raw)? };
            unsafe {
                let _: () = msg_send![&*v, setUserInteractionEnabled: NO];
                let _: () = msg_send![&*v, setHidden: YES];
                let _: () = msg_send![&*v, setIsAccessibilityElement: NO];
                let _: () = msg_send![parent, addSubview: v.as_ptr()];
            }
            Some(v)
        };
        let stem = make_subview()?;
        let dot = make_subview()?;
        unsafe {
            let layer: *mut AnyObject = msg_send![&*dot, layer];
            if !layer.is_null() {
                let radius = (HANDLE_LOLLIPOP_DIAMETER_PT * 0.5) as CGFloat;
                let _: () = msg_send![layer, setCornerRadius: radius];
            }
        }
        Some(Self { stem, dot })
    }

    unsafe fn apply(&self, parent: &AnyObject, anchor: Option<HandleAnchor>, dot_at_top: bool) {
        let Some(a) = anchor.filter(|a| a.visible) else {
            unsafe {
                let _: () = msg_send![&*self.stem, setHidden: YES];
                let _: () = msg_send![&*self.dot, setHidden: YES];
            }
            return;
        };
        let tint: *mut AnyObject = unsafe { msg_send![parent, tintColor] };
        let h = (a.bottom - a.top).max(2.0);
        let stem_rect = CGRect {
            origin: CGPoint {
                x: (a.x - HANDLE_STEM_WIDTH_PT * 0.5) as CGFloat,
                y: a.top as CGFloat,
            },
            size: CGSize {
                width: HANDLE_STEM_WIDTH_PT as CGFloat,
                height: h as CGFloat,
            },
        };
        let dot_d = HANDLE_LOLLIPOP_DIAMETER_PT;
        let dot_y = if dot_at_top {
            a.top - dot_d * 0.85
        } else {
            a.bottom - dot_d * 0.15
        };
        let dot_rect = CGRect {
            origin: CGPoint {
                x: (a.x - dot_d * 0.5) as CGFloat,
                y: dot_y as CGFloat,
            },
            size: CGSize {
                width: dot_d as CGFloat,
                height: dot_d as CGFloat,
            },
        };
        unsafe {
            if !tint.is_null() {
                let _: () = msg_send![&*self.stem, setBackgroundColor: tint];
                let _: () = msg_send![&*self.dot, setBackgroundColor: tint];
            }
            let _: () = msg_send![&*self.stem, setFrame: stem_rect];
            let _: () = msg_send![&*self.dot, setFrame: dot_rect];
            let _: () = msg_send![&*self.stem, setHidden: NO];
            let _: () = msg_send![&*self.dot, setHidden: NO];
            let _: () = msg_send![parent, bringSubviewToFront: self.stem.as_ptr()];
            let _: () = msg_send![parent, bringSubviewToFront: self.dot.as_ptr()];
        }
    }

    unsafe fn remove(self) {
        unsafe {
            let _: () = msg_send![&*self.stem, removeFromSuperview];
            let _: () = msg_send![&*self.dot, removeFromSuperview];
        }
    }
}

/// Owns the two non-interactive native iOS selection handle indicators (`start` and `end`).
#[derive(Default)]
pub(in crate::platform::ios) struct SelectionHandlesOverlay {
    start: Option<HandleIndicator>,
    end: Option<HandleIndicator>,
}

impl SelectionHandlesOverlay {
    /// Updates handle positions and visibility from `pose`.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread with a live `RuneView`.
    pub(in crate::platform::ios) unsafe fn apply(
        &mut self,
        view: &AnyObject,
        pose: HandleOverlayPose,
    ) {
        if pose.start.is_none() && pose.end.is_none() {
            if let Some(s) = self.start.as_ref() {
                unsafe { s.apply(view, None, true) };
            }
            if let Some(e) = self.end.as_ref() {
                unsafe { e.apply(view, None, false) };
            }
            return;
        }
        if self.start.is_none() {
            self.start = unsafe { HandleIndicator::new(view) };
        }
        if self.end.is_none() {
            self.end = unsafe { HandleIndicator::new(view) };
        }
        if let Some(s) = self.start.as_ref() {
            unsafe { s.apply(view, pose.start, true) };
        }
        if let Some(e) = self.end.as_ref() {
            unsafe { e.apply(view, pose.end, false) };
        }
    }

    /// Removes indicator subviews during detach or teardown.
    ///
    /// # Safety
    /// Must be called on UIKit's main thread.
    pub(in crate::platform::ios) unsafe fn teardown(&mut self) {
        if let Some(s) = self.start.take() {
            unsafe { s.remove() };
        }
        if let Some(e) = self.end.take() {
            unsafe { e.remove() };
        }
    }
}
