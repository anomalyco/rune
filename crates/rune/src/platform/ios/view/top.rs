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
    use std::ffi::c_void;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use rune_transfer::drag_out::{DragOperation, DragOperations, DragOutStart, DragOutcome};

    use crate::file_dialog::DialogOutcome;
    use crate::platform::embed::EmbedFrame;
    use crate::platform::ios::drag_drop::DropSessionKind;
    use crate::platform::ios::driver::IosApp;
    use crate::platform::ios::edit_actions::EditAction;
    use crate::platform::ios::keys::MappedKey;
    use crate::platform::ios::picker::IosModalPick;
    use crate::platform::ios::text::session::SessionSnapshot;
    use crate::popup_menu::Show as PopupShow;
    use crate::runtime::selection::touch_ui::{Handle, TouchSelectionSnapshot};
    use crate::runtime::{AppDriver, KeyboardEdit, KeyboardTarget, PointerTarget, RuntimeCore, Waker};
    use crate::time::Instant;
    use crate::{ColorScheme, Haptic, KeyModifierState, Mods, SystemAccent, TouchPhase};

    use super::*;

    /// Runs `f` synchronously on UIKit's main thread, forwarding any panic back to the caller.
    fn run_on_main_thread<F: FnOnce() + Send>(f: F) {
        if objc2::MainThreadMarker::new().is_some() {
            objc2::rc::autoreleasepool(|_| f());
            return;
        }

        #[link(name = "System", kind = "dylib")]
        unsafe extern "C" {
            static _dispatch_main_q: u8;
            fn dispatch_sync_f(
                queue: *const u8,
                context: *mut c_void,
                work: extern "C" fn(*mut c_void),
            );
        }

        struct SyncState<F> {
            f: Option<F>,
            panic: Option<Box<dyn std::any::Any + Send>>,
        }

        extern "C" fn trampoline<F: FnOnce()>(ctx: *mut c_void) {
            // SAFETY: `ctx` points to the stack-pinned `SyncState<F>` alive for the full duration
            // of `dispatch_sync_f`, which blocks the caller until `trampoline` returns.
            let state = unsafe { &mut *ctx.cast::<SyncState<F>>() };
            if let Some(f) = state.f.take() {
                let res = catch_unwind(AssertUnwindSafe(|| {
                    objc2::rc::autoreleasepool(|_| f());
                }));
                if let Err(payload) = res {
                    state.panic = Some(payload);
                }
            }
        }

        let mut state = SyncState {
            f: Some(f),
            panic: None,
        };
        // SAFETY: `_dispatch_main_q` is libdispatch's process-lifetime main dispatch queue, and
        // `dispatch_sync_f` blocks until `trampoline` returns so `&mut state` outlives the call.
        // Because `MainThreadMarker::new().is_none()` above, we are not on the main thread and
        // cannot deadlock against `_dispatch_main_q`.
        unsafe {
            dispatch_sync_f(
                &raw const _dispatch_main_q,
                (&raw mut state).cast::<c_void>(),
                trampoline::<F>,
            );
        }
        if let Some(payload) = state.panic {
            std::panic::resume_unwind(payload);
        }
    }

    struct MockScrollTopApp {
        attach_calls: Arc<AtomicUsize>,
        scroll_top_calls: Arc<AtomicUsize>,
        presented: Arc<AtomicU64>,
    }

    impl IosApp for MockScrollTopApp {
        fn connect_waker(&mut self, _wake: Waker) {}
        #[allow(clippy::too_many_arguments)]
        unsafe fn attach_layer(
            &mut self,
            _layer: *mut c_void,
            _viewport: (f32, f32),
            _scale: f32,
            _dark: bool,
            _safe_area: [f32; 4],
            _keyboard_inset: f32,
            _wake: Waker,
        ) -> Result<(), String> {
            self.attach_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn detach_layer(&mut self) {}
        fn resize(&mut self, _viewport: (f32, f32), _scale: f32) {}
        fn set_dark(&mut self, _dark: bool) {}
        fn set_accent(&mut self, _accent: SystemAccent) {}
        fn set_reduced_motion(&mut self, _reduced: bool) {}
        fn set_increased_contrast(&mut self, _increased: bool) {}
        fn set_reduced_transparency(&mut self, _reduced: bool) {}
        fn set_bold_text(&mut self, _enabled: bool) {}
        fn set_button_shapes(&mut self, _enabled: bool) {}
        fn set_differentiate_without_color(&mut self, _enabled: bool) {}
        fn set_invert_colors(&mut self, _enabled: bool) {}
        fn set_text_scale(&mut self, _scale: f32) {}
        fn set_hour_cycle(&mut self, _cycle: crate::HourCycle) {}
        fn set_large_content_viewer_enabled(&mut self, _enabled: bool) {}
        fn set_safe_area(&mut self, _insets: [f32; 4]) {}
        fn set_keyboard_inset(&mut self, _points: f32) {}
        fn animate_keyboard_inset(
            &mut self,
            _target: f32,
            _duration_secs: f32,
            _curve: crate::KeyboardCurve,
        ) {
        }
        fn take_keyboard_dismiss_request(&mut self) -> bool { false }
        fn set_display_features(&mut self, _features: Vec<crate::DisplayFeature>) {}
        fn set_network_status(&mut self, _status: crate::NetworkStatus) -> bool { false }
        fn sync_edr_headroom(&mut self, _headroom: crate::EdrHeadroom) {}
        fn set_visible(&mut self, _visible: bool) {}
        fn set_active(&mut self, _active: bool) {}
        fn trim_memory(&mut self, _all: bool, _memory_warning: bool) -> bool { false }
        fn notify_clock_change(&mut self, _kind: crate::ClockChangeKind) {}
        fn scroll_to_top(&mut self) -> bool {
            self.scroll_top_calls.fetch_add(1, Ordering::SeqCst);
            false
        }
        fn will_terminate(&mut self) {}
        fn touch(
            &mut self,
            _id: u64,
            _phase: TouchPhase,
            _x: f32,
            _y: f32,
            _time_secs: f64,
            _telemetry: crate::el::PointerTelemetry,
        ) {
        }
        fn pointer_hover(
            &mut self,
            _x: f32,
            _y: f32,
            _telemetry: crate::el::PointerTelemetry,
        ) -> bool {
            false
        }
        fn pointer_leave(&mut self) -> bool { false }
        fn pointer_target_at(&self, _x: f32, _y: f32) -> PointerTarget { PointerTarget::default() }
        fn current_pointer_target(&self) -> PointerTarget { PointerTarget::default() }
        fn system_context_menu_at(
            &self,
            _x: f32,
            _y: f32,
        ) -> Option<crate::SystemContextMenuTarget> {
            None
        }
        fn invoke_system_context_menu_action(&mut self, _path: &str, _action_id: &str) -> bool {
            false
        }
        fn cancel_pointer(&mut self) {}
        fn large_content_item_at(
            &self,
            _x: f32,
            _y: f32,
        ) -> Option<crate::runtime::LargeContentItem> {
            None
        }
        fn activate_large_content_item(
            &mut self,
            _id: rune_motion::NodeId,
            _point: (f32, f32),
        ) -> bool {
            false
        }
        fn has_drop_targets(&self) -> bool { false }
        fn drop_hover_enter(
            &mut self,
            _kind: &DropSessionKind,
            _at: (f32, f32),
            _allowed: DragOperations,
        ) -> Option<DragOperation> {
            None
        }
        fn drop_hover_move(
            &mut self,
            _at: (f32, f32),
            _allowed: DragOperations,
        ) -> (bool, Option<DragOperation>) {
            (false, None)
        }
        fn drop_hover_leave(&mut self) {}
        fn deliver_drop(
            &mut self,
            _paths: Vec<PathBuf>,
            _text: Option<String>,
            _at: (f32, f32),
            _allowed: DragOperations,
            _operation: Option<DragOperation>,
        ) {
        }
        fn begin_drag_out_at(&mut self, _x: f32, _y: f32) -> Option<DragOutStart> { None }
        fn finish_drag_out(&mut self, _path: String, _outcome: DragOutcome) {}
        fn key(&mut self, _key: MappedKey, _pressed: bool, _repeat: bool) {}
        fn modifiers_changed(&mut self, _mods: Mods, _modifier_state: KeyModifierState) {}
        fn keys_lost(&mut self) {}
        fn can_perform_edit_action(&mut self, _action: EditAction) -> bool { false }
        fn perform_edit_action(&mut self, _action: EditAction) -> bool { false }
        fn touch_selection_snapshot(&self) -> Option<TouchSelectionSnapshot> { None }
        fn touch_handle_grab(&mut self, _handle: Handle, _x: f32, _y: f32) -> bool { false }
        fn touch_handle_drag(&mut self, _x: f32, _y: f32) -> bool { false }
        fn touch_handle_release(&mut self) {}
        fn take_text_menu(&mut self) -> Option<PopupShow> { None }
        fn has_open_text_menu(&self) -> bool { false }
        fn open_selection_text_menu(&mut self) -> bool { false }
        fn resolve_text_menu(&mut self, _picked: Option<&str>) {}
        fn sample_text_session(&mut self) -> Option<SessionSnapshot> { None }
        fn queue_keyboard_edit(&mut self, _target: KeyboardTarget, _edit: KeyboardEdit) {}
        fn queue_keyboard_closed(&mut self, _target: KeyboardTarget) {}
        fn frame_at(&mut self, _at: Instant) -> Option<EmbedFrame> { None }
        fn drain_background_remote_notifications(&mut self) {}
        fn take_haptics(&mut self) -> Vec<Haptic> { Vec::new() }
        fn native_view_draws(&self) -> (&[crate::NativeViewDraw], f32) { (&[], 1.0) }
        fn take_native_view_focus_command(
            &mut self,
        ) -> Option<crate::native_view::focus::ResponderCommand> {
            None
        }
        fn apply_native_view_focus_events(
            &mut self,
            _events: Vec<crate::native_view::focus::PlatformFocusEvent>,
        ) -> bool {
            false
        }
        #[cfg(feature = "accessibility")]
        fn runtime_core_mut(&mut self) -> Option<(&mut RuntimeCore, &str)> { None }
        #[cfg(feature = "accessibility")]
        fn send_escape(&mut self) -> bool { false }
        #[cfg(feature = "accessibility")]
        fn perform_magic_tap(&mut self, _target: Option<accesskit::NodeId>) -> bool { false }
        fn take_file_dialog(&mut self) -> Option<IosModalPick> { None }
        fn answer_file_dialog(&mut self, _id: u64, _outcome: DialogOutcome) {}
        fn cancel_file_dialogs(&mut self) {}
        fn take_share(&mut self, _waker: Waker) -> Option<crate::share::Shown> { None }
        fn take_look_up(&mut self) -> Option<crate::LookUpRequest> { None }
        fn cancel_shares(&mut self) {}
        fn current_system_chrome(&self) -> crate::SystemChrome { crate::SystemChrome::default() }
        fn take_system_chrome_change(&mut self) -> Option<crate::SystemChrome> { None }
        fn take_inspect_socket(&mut self) -> Option<String> { None }
        fn receive_frame_captures(&mut self) -> bool { false }
        fn cancel_frame_captures(&mut self, _error: crate::CaptureError) {}
        fn inspect_key(&self) -> &str { "scroll-top-test" }
        fn inspect_input_denied(&self) -> bool { false }
        fn inspect_has_surface(&self) -> bool { self.attach_calls.load(Ordering::SeqCst) > 0 }
        fn inspect_presented_counter(&self) -> Arc<AtomicU64> { Arc::clone(&self.presented) }
        fn inspect_rt(&self) -> Option<&RuntimeCore> { None }
        fn inspect_with_driver(&mut self, _f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {}
        fn inspect_set_color_scheme(&mut self, _scheme: ColorScheme) {}
        fn shutdown(&mut self) {}
    }

    struct DestroyViewOnDrop(Retained<AnyObject>);

    impl Drop for DestroyViewOnDrop {
        fn drop(&mut self) {
            // SAFETY: runs on UIKit's main thread inside `run_on_main_thread` to detach `RuneView`
            // from its window and tear down observers, display link, and sentinel cleanly.
            unsafe {
                let _: () = msg_send![&*self.0, removeFromSuperview];
                step_view_retained(&self.0, Event::Destroy);
            }
        }
    }

    #[test]
    fn sentinel_accepts_status_bar_taps_without_stealing_hit_testing() {
        run_on_main_thread(|| {
            let frame = CGRect {
                origin: CGPoint { x: 0.0, y: 0.0 },
                size: CGSize {
                    width: 390.0,
                    height: 844.0,
                },
            };
            let attach_calls = Arc::new(AtomicUsize::new(0));
            let scroll_top_calls = Arc::new(AtomicUsize::new(0));
            let app = MockScrollTopApp {
                attach_calls: Arc::clone(&attach_calls),
                scroll_top_calls: Arc::clone(&scroll_top_calls),
                presented: Arc::new(AtomicU64::new(0)),
            };
            let view = DestroyViewOnDrop(super::super::create_rune_view(Box::new(app), frame));

            // Clone retained handles to the sentinel and its delegate before ending the `RefCell`
            // borrow so `did_move_to_window` and `scrollViewShouldScrollToTop:` can borrow
            // `ViewCell` mutably.
            let (sv, delegate) = {
                // SAFETY: `view.0` is a live `RuneView` on UIKit's main thread with an installed
                // `ViewCell`.
                let cell = unsafe { super::super::cell_ptr(&*view.0) };
                assert!(!cell.is_null(), "create_rune_view must install ViewCell");
                // SAFETY: `cell` stays alive while `view.0` is retained on the main thread.
                let guard = unsafe { (*cell).inner.borrow() };
                let inner = guard.as_ref().expect("ViewInner present before destroy");
                let sv = inner
                    .scroll_top
                    .scroll_view
                    .as_ref()
                    .expect("sentinel scroll view attached");
                let delegate = inner
                    .scroll_top
                    ._delegate
                    .as_ref()
                    .expect("sentinel delegate attached");
                (Retained::clone(sv), Retained::clone(delegate))
            };

            let window_cls = AnyClass::get(c"UIWindow").expect("UIWindow class available on iOS");
            // SAFETY: `UIWindow.alloc.initWithFrame:` returns a +1 retained instance on main thread.
            let window: Retained<AnyObject> = unsafe {
                let alloc: *mut AnyObject = msg_send![window_cls, alloc];
                let raw: *mut AnyObject = msg_send![alloc, initWithFrame: frame];
                Retained::from_raw(raw).expect("UIWindow initWithFrame: returned nil")
            };

            let pt = CGPoint { x: 10.0, y: 0.5 };
            // SAFETY: UIKit main-thread property, hierarchy, hit-test, and delegate verification.
            unsafe {
                // Perturb sentinel state before window attachment so attaching to `UIWindow` proves
                // `did_move_to_window` -> `sync_window` re-arms `contentOffset` and toggles
                // `scrollsToTop` back to `YES`.
                let _: () = msg_send![&*sv, setScrollsToTop: false];
                let _: () = msg_send![&*sv, setContentOffset: CGPoint { x: 0.0, y: 0.0 }];
                let _: () = msg_send![&*window, addSubview: &*view.0];

                assert_eq!(
                    attach_calls.load(Ordering::SeqCst),
                    1,
                    "adding RuneView to UIWindow must deliver WindowAttached / AttachSurface"
                );
                let sv_window: *mut AnyObject = msg_send![&*sv, window];
                assert_eq!(
                    sv_window,
                    Retained::as_ptr(&window).cast_mut(),
                    "sentinel must be attached to the hosting UIWindow"
                );

                let user_interaction: Bool = msg_send![&*sv, isUserInteractionEnabled];
                assert!(
                    user_interaction.as_bool(),
                    "sentinel must have userInteractionEnabled = YES so UIKit accepts status-bar taps"
                );

                let scrolls_to_top: Bool = msg_send![&*sv, scrollsToTop];
                assert!(
                    scrolls_to_top.as_bool(),
                    "didMoveToWindow -> sync_window must re-enable scrollsToTop = YES on UIWindow"
                );

                let armed_offset: CGPoint = msg_send![&*sv, contentOffset];
                assert!(
                    (armed_offset.y - 1.0).abs() < 1e-6,
                    "didMoveToWindow -> sync_window must re-arm contentOffset.y = 1.0, got {}",
                    armed_offset.y
                );

                let inside: Bool =
                    msg_send![&*sv, pointInside: pt, withEvent: ptr::null::<AnyObject>()];
                assert!(
                    !inside.as_bool(),
                    "sentinel pointInside:(10, 0.5) must return NO so touches and hover pass through"
                );

                let hit: *mut AnyObject =
                    msg_send![&*view.0, hitTest: pt, withEvent: ptr::null::<AnyObject>()];
                assert_eq!(
                    hit,
                    Retained::as_ptr(&view.0).cast_mut(),
                    "hitTest:(10, 0.5) must return RuneView rather than the sentinel"
                );

                let sv_ptr = Retained::as_ptr(&sv).cast_mut();
                for tap in 1..=2 {
                    let should: Bool = msg_send![&*delegate, scrollViewShouldScrollToTop: sv_ptr];
                    assert!(
                        !should.as_bool(),
                        "tap {tap}: scrollViewShouldScrollToTop: must return NO"
                    );
                    assert_eq!(
                        scroll_top_calls.load(Ordering::SeqCst),
                        tap,
                        "tap {tap}: scrollViewShouldScrollToTop: must deliver Event::ScrollToTop into Rune"
                    );
                    let offset: CGPoint = msg_send![&*sv, contentOffset];
                    assert!(
                        (offset.y - 1.0).abs() < 1e-6,
                        "tap {tap}: sentinel contentOffset.y must stay armed at 1.0, got {}",
                        offset.y
                    );
                }
            }
            drop(sv);
            drop(delegate);
            drop(view);
            drop(window);
        });
    }
}
