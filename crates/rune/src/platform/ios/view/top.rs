//! Status-bar tap scroll-to-top sentinel for `RuneView`.
//!
//! UIKit dispatches status-bar taps by searching the key window for a single visible
//! `UIScrollView` with `scrollsToTop == YES` whose `contentOffset.y > 0`, then asking its
//! delegate `scrollViewShouldScrollToTop:`. `RuneView` hosts a transparent, non-interactive
//! 1 pt-tall sentinel `UIScrollView` spanning the top edge; when UIKit asks it to scroll to
//! top, the delegate forwards [`Event::ScrollToTop`] into Rune and returns `NO` so the sentinel
//! remains permanently armed at `contentOffset.y = 1`.

#![allow(unsafe_code)]

use std::ptr;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

use super::super::display_link::WakeSlot;
use super::super::machine::Event;
use super::step_view_retained;

/// `UIScrollViewContentInsetAdjustmentNever` (iOS 11+).
const CONTENT_INSET_ADJUSTMENT_NEVER: isize = 2;

struct ScrollToTopIvars {
    slot: Arc<WakeSlot>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "RuneIosScrollToTopDelegate"]
    #[ivars = ScrollToTopIvars]
    struct ScrollToTopDelegate;

    impl ScrollToTopDelegate {
        #[unsafe(method(scrollViewShouldScrollToTop:))]
        fn scroll_view_should_scroll_to_top(&self, _scroll_view: *mut AnyObject) -> Bool {
            if let Some(view) = self.ivars().slot.upgrade() {
                // SAFETY: UIKit invokes `UIScrollViewDelegate` on the main thread with a strongly
                // retained live `RuneView`.
                unsafe { step_view_retained(&view, Event::ScrollToTop) };
            }
            // Return NO so UIKit leaves the sentinel's `contentOffset.y = 1` armed for future taps.
            Bool::NO
        }
    }
);

impl ScrollToTopDelegate {
    fn new(slot: Arc<WakeSlot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ScrollToTopIvars { slot });
        // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// Owns the transparent sentinel `UIScrollView` and its `UIScrollViewDelegate` attached to a
/// `RuneView`.
#[derive(Default)]
pub(super) struct ScrollToTopSentinel {
    scroll_view: Option<Retained<AnyObject>>,
    _delegate: Option<Retained<ScrollToTopDelegate>>,
}

impl ScrollToTopSentinel {
    /// Creates and attaches the sentinel `UIScrollView` as a subview of `view`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>, width: f32) -> Self {
        let Some(sv_cls) = AnyClass::get(c"UIScrollView") else {
            return Self::default();
        };
        let w = CGFloat::from(width.max(1.0));
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: w,
                height: 1.0,
            },
        };
        // SAFETY: `UIScrollView.alloc.initWithFrame:` returns a +1 retained instance on main thread.
        let scroll_view: Option<Retained<AnyObject>> = unsafe {
            let alloc: *mut AnyObject = msg_send![sv_cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
            Retained::from_raw(raw)
        };
        let Some(scroll_view) = scroll_view else {
            return Self::default();
        };
        let delegate = ScrollToTopDelegate::new(slot);
        // SAFETY: all selectors are standard UIKit `UIView` / `UIScrollView` properties.
        unsafe {
            let _: () = msg_send![&*scroll_view, setScrollsToTop: true];
            let _: () = msg_send![&*scroll_view, setScrollEnabled: true];
            let _: () = msg_send![&*scroll_view, setBounces: false];
            let _: () = msg_send![&*scroll_view, setShowsVerticalScrollIndicator: false];
            let _: () = msg_send![&*scroll_view, setShowsHorizontalScrollIndicator: false];
            let _: () = msg_send![&*scroll_view, setUserInteractionEnabled: false];
            let _: () = msg_send![&*scroll_view, setOpaque: false];
            let _: () = msg_send![&*scroll_view, setBackgroundColor: ptr::null::<AnyObject>()];
            let _: () = msg_send![&*scroll_view, setAccessibilityElementsHidden: true];
            let has_adj: bool = msg_send![
                &*scroll_view,
                respondsToSelector: sel!(setContentInsetAdjustmentBehavior:)
            ];
            if has_adj {
                let _: () = msg_send![
                    &*scroll_view,
                    setContentInsetAdjustmentBehavior: CONTENT_INSET_ADJUSTMENT_NEVER
                ];
            }
            let _: () = msg_send![
                &*scroll_view,
                setContentSize: CGSize { width: w, height: 2.0 }
            ];
            let _: () = msg_send![
                &*scroll_view,
                setContentOffset: CGPoint { x: 0.0, y: 1.0 }
            ];
            let _: () = msg_send![&*scroll_view, setDelegate: &*delegate];
            let _: () = msg_send![view, addSubview: &*scroll_view];
        }
        Self {
            scroll_view: Some(scroll_view),
            _delegate: Some(delegate),
        }
    }

    /// Keeps the sentinel spanning the full width of `RuneView` so status-bar taps anywhere along
    /// the top edge hit it (including on iPad / landscape).
    pub(super) unsafe fn sync_width(&self, width: f32) {
        let Some(scroll_view) = &self.scroll_view else {
            return;
        };
        let w = CGFloat::from(width.max(1.0));
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: w,
                height: 1.0,
            },
        };
        // SAFETY: main-thread `UIScrollView` geometry update.
        unsafe {
            let _: () = msg_send![&**scroll_view, setFrame: frame];
            let _: () = msg_send![
                &**scroll_view,
                setContentSize: CGSize { width: w, height: 2.0 }
            ];
            let _: () = msg_send![
                &**scroll_view,
                setContentOffset: CGPoint { x: 0.0, y: 1.0 }
            ];
        }
    }

    /// Detaches the delegate and removes the sentinel from its superview during teardown.
    pub(super) unsafe fn teardown(&mut self) {
        if let Some(scroll_view) = self.scroll_view.take() {
            // SAFETY: main-thread cleanup before releasing `scroll_view` and `_delegate`.
            unsafe {
                let _: () = msg_send![&*scroll_view, setDelegate: ptr::null::<AnyObject>()];
                let _: () = msg_send![&*scroll_view, removeFromSuperview];
            }
        }
        self._delegate = None;
    }
}