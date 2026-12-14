//! Status-bar tap scroll-to-top sentinel for `RuneView`.
//!
//! UIKit dispatches status-bar taps by searching the key window for a single visible
//! `UIScrollView` with `scrollsToTop == YES`, `userInteractionEnabled == YES`, and
//! `contentOffset.y > 0`, then asking its delegate `scrollViewShouldScrollToTop:`.
//!
//! Because `-[UIScrollView _scrollToTopIfPossible:]` ignores scroll views with
//! `userInteractionEnabled == NO`, `RuneView` hosts a 1 pt-tall transparent
//! `RuneIosScrollToTopView` (`UIScrollView` subclass) with `userInteractionEnabled == YES`
//! whose `pointInside:withEvent:` unconditionally returns `NO`. That keeps the sentinel
//! eligible for UIKit status-bar taps while `-[UIView hitTest:withEvent:]` skips it for all
//! touches, Apple Pencil input, and hover along `y in 0..1`. When UIKit asks it to scroll to
//! top, the delegate forwards [`Event::ScrollToTop`] into Rune, re-asserts
//! `contentOffset.y = 1`, and returns `NO` so the sentinel stays armed for subsequent taps.

#![allow(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::sync::{Arc, OnceLock};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, Sel};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};

use crate::platform::ios::display_link::WakeSlot;
use crate::platform::ios::host::objc::rune_subclass;
use crate::platform::ios::machine::Event;

use super::step_view_retained;

/// `UIScrollViewContentInsetAdjustmentNever` (iOS 11+).
const CONTENT_INSET_ADJUSTMENT_NEVER: isize = 2;

fn scroll_to_top_view_class() -> &'static AnyClass {
    static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
    rune_subclass(
        &CLASS,
        c"RuneIosScrollToTopView",
        c"UIScrollView",
        |builder| {
            // SAFETY: method encoding and signature match `UIView.pointInside:withEvent:`
            // (`BOOL (*)(id, SEL, CGPoint, UIEvent *)`).
            unsafe {
                builder.add_method(
                    sel!(pointInside:withEvent:),
                    point_inside_with_event
                        as extern "C" fn(*mut AnyObject, Sel, CGPoint, *mut AnyObject) -> Bool,
                );
            }
        },
    )
}

extern "C" fn point_inside_with_event(
    _this: *mut AnyObject,
    _cmd: Sel,
    _point: CGPoint,
    _event: *mut AnyObject,
) -> Bool {
    Bool::NO
}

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
        fn scroll_view_should_scroll_to_top(&self, scroll_view: *mut AnyObject) -> Bool {
            let keep_scroll_view = if scroll_view.is_null() {
                None
            } else {
                // SAFETY: UIKit invokes `UIScrollViewDelegate` on the main thread with a live
                // sentinel `UIScrollView *`. Retaining it across `step_view_retained` keeps it
                // valid even if the scroll-to-top callback tears down the view.
                unsafe { Retained::retain(scroll_view) }
            };
            let caught = catch_unwind(AssertUnwindSafe(|| {
                if let Some(view) = self.ivars().slot.upgrade() {
                    // SAFETY: UIKit invokes `UIScrollViewDelegate` on the main thread with a
                    // strongly retained live `RuneView`.
                    unsafe { step_view_retained(&view, Event::ScrollToTop) };
                }
            }));
            if caught.is_err() {
                eprintln!("rune: RuneIosScrollToTopDelegate scrollViewShouldScrollToTop: panicked");
            }
            if let Some(sv) = keep_scroll_view {
                // SAFETY: `sv` is a strongly retained live sentinel `UIScrollView` on the main
                // thread; re-asserting `contentOffset.y = 1.0` keeps it armed for future taps.
                unsafe {
                    let _: () = msg_send![&*sv, setContentOffset: CGPoint { x: 0.0, y: 1.0 }];
                }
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

/// Owns the transparent sentinel `RuneIosScrollToTopView` and its `UIScrollViewDelegate` attached
/// to a `RuneView`.
#[derive(Default)]
pub(super) struct ScrollToTopSentinel {
    scroll_view: Option<Retained<AnyObject>>,
    _delegate: Option<Retained<ScrollToTopDelegate>>,
}

impl ScrollToTopSentinel {
    /// Creates and attaches the sentinel `RuneIosScrollToTopView` as a subview of `view`.
    pub(super) unsafe fn attach(view: &AnyObject, slot: Arc<WakeSlot>, width: f32) -> Self {
        if AnyClass::get(c"UIScrollView").is_none() {
            return Self::default();
        }
        let sv_cls = scroll_to_top_view_class();
        let w = CGFloat::from(width.max(1.0));
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: w,
                height: 1.0,
            },
        };
        // SAFETY: `RuneIosScrollToTopView` inherits `UIScrollView.alloc.initWithFrame:`, returning
        // a +1 retained instance on the main thread.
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
        // `userInteractionEnabled` stays `true` so UIKit's `-[UIScrollView _scrollToTopIfPossible:]`
        // accepts the sentinel while `RuneIosScrollToTopView`'s `pointInside:withEvent:` returns
        // `NO` so hit-testing skips it for all touches, Apple Pencil input, and hover.
        unsafe {
            let _: () = msg_send![&*scroll_view, setScrollsToTop: true];
            let _: () = msg_send![&*scroll_view, setScrollEnabled: true];
            let _: () = msg_send![&*scroll_view, setBounces: false];
            let _: () = msg_send![&*scroll_view, setShowsVerticalScrollIndicator: false];
            let _: () = msg_send![&*scroll_view, setShowsHorizontalScrollIndicator: false];
            let _: () = msg_send![&*scroll_view, setUserInteractionEnabled: true];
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

    /// Re-arms and registers the sentinel on the active `UIWindow` after `RuneView` moves to a
    /// window: updates frame width when `width > 0.0`, re-asserts `contentSize` and
    /// `contentOffset`, and toggles `scrollsToTop` (`false` -> `true`) when attached to a window.
    pub(super) unsafe fn sync_window(&self, width: f32) {
        let Some(scroll_view) = &self.scroll_view else {
            return;
        };
        // SAFETY: main-thread `UIScrollView` geometry and window-registration update.
        unsafe {
            let w = if width.is_finite() && width > 0.0 {
                let w = CGFloat::from(width.max(1.0));
                let frame = CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize {
                        width: w,
                        height: 1.0,
                    },
                };
                let _: () = msg_send![&**scroll_view, setFrame: frame];
                w
            } else {
                let frame: CGRect = msg_send![&**scroll_view, frame];
                frame.size.width.max(1.0)
            };
            let _: () = msg_send![
                &**scroll_view,
                setContentSize: CGSize { width: w, height: 2.0 }
            ];
            let _: () = msg_send![
                &**scroll_view,
                setContentOffset: CGPoint { x: 0.0, y: 1.0 }
            ];
            let window: *mut AnyObject = msg_send![&**scroll_view, window];
            if !window.is_null() {
                let _: () = msg_send![&**scroll_view, setScrollsToTop: false];
                let _: () = msg_send![&**scroll_view, setScrollsToTop: true];
            }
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

#[cfg(all(test, target_os = "ios"))]
mod tests {
    use super::*;

    #[test]
    fn sentinel_accepts_status_bar_taps_without_stealing_hit_testing() {
        let frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 390.0,
                height: 844.0,
            },
        };
        let cls = super::super::uiview::rune_view_class();
        // SAFETY: `RuneView` inherits `UIView.alloc.initWithFrame:`, returning a +1 retained
        // instance.
        let view: Retained<AnyObject> = unsafe {
            let alloc: *mut AnyObject = msg_send![cls, alloc];
            let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
            Retained::from_raw(raw).expect("RuneView initWithFrame: returned nil")
        };
        let slot = WakeSlot::new(&view);
        // SAFETY: attaching the sentinel to the live `RuneView` instance.
        let mut sentinel = unsafe { ScrollToTopSentinel::attach(&*view, slot, 390.0) };
        let sv = sentinel
            .scroll_view
            .as_ref()
            .expect("sentinel scroll view attached");
        let delegate = sentinel
            ._delegate
            .as_ref()
            .expect("sentinel delegate attached");

        let pt = CGPoint { x: 10.0, y: 0.5 };
        // SAFETY: querying standard UIKit properties and hit-testing on live `RuneView` / sentinel.
        unsafe {
            let user_interaction: Bool = msg_send![&**sv, isUserInteractionEnabled];
            assert!(
                user_interaction.as_bool(),
                "sentinel must have userInteractionEnabled = YES so UIKit accepts status-bar taps"
            );

            let scrolls_to_top: Bool = msg_send![&**sv, scrollsToTop];
            assert!(
                scrolls_to_top.as_bool(),
                "sentinel must have scrollsToTop = YES"
            );

            let inside: Bool =
                msg_send![&**sv, pointInside: pt, withEvent: ptr::null::<AnyObject>()];
            assert!(
                !inside.as_bool(),
                "sentinel pointInside:(10, 0.5) must return NO so touches and hover pass through"
            );

            let hit: *mut AnyObject =
                msg_send![&*view, hitTest: pt, withEvent: ptr::null::<AnyObject>()];
            assert_eq!(
                hit,
                Retained::as_ptr(&view).cast_mut(),
                "hitTest:(10, 0.5) must return RuneView rather than the sentinel"
            );

            let sv_ptr = Retained::as_ptr(sv).cast_mut();
            for tap in 1..=2 {
                let should: Bool = msg_send![&**delegate, scrollViewShouldScrollToTop: sv_ptr];
                assert!(
                    !should.as_bool(),
                    "tap {tap}: scrollViewShouldScrollToTop: must return NO"
                );
                let offset: CGPoint = msg_send![&**sv, contentOffset];
                assert!(
                    (offset.y - 1.0).abs() < 1e-6,
                    "tap {tap}: sentinel contentOffset.y must stay armed at 1.0, got {}",
                    offset.y
                );
            }
        }

        // SAFETY: detach delegate and remove sentinel subview before dropping `view`.
        unsafe { sentinel.teardown() };
    }
}
