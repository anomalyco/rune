use std::cell::RefCell;
use std::ptr;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol};
use objc2::{ClassType, DefinedClass, MainThreadOnly, define_class, extern_protocol, msg_send};
use objc2_core_foundation::CGRect;
use objc2_foundation::{NSSet, NSString};

use crate::platform::ios::links;
use crate::platform::ios::machine::Event;
use crate::platform::ios::view::step_view_retained;

use super::super::{should_assign_default_scene_delegate, take_for_scene_connect};
use super::{MainThreadApp, PENDING_APP, attach_root_rune_view, settle_incoming};

extern_protocol!(
    // SAFETY: `UISceneDelegate` is a UIKit protocol inheriting from `NSObject`; every method
    // on it is `@optional`.
    unsafe trait UISceneDelegate: NSObjectProtocol {}
);

extern_protocol!(
    // SAFETY: `UIWindowSceneDelegate` is a UIKit protocol inheriting from `UISceneDelegate`;
    // every method and property on it is `@optional`.
    unsafe trait UIWindowSceneDelegate: UISceneDelegate {}
);

/// Copies an `NSString *`'s contents into a Rust `String`.
///
/// # Safety
/// `ns_str` must be null or a live `NSString *` valid for the call.
unsafe fn nsstring_to_string(ns_str: *mut AnyObject) -> Option<String> {
    // SAFETY: caller guarantees `ns_str` is null or a live Objective-C object.
    unsafe { ns_str.as_ref() }
        .and_then(|obj| obj.downcast_ref::<NSString>())
        .map(ToString::to_string)
}

#[derive(Default)]
pub(super) struct SceneDelegateIvars {
    window: RefCell<Option<Retained<AnyObject>>>,
    rune_view: RefCell<Option<Retained<AnyObject>>>,
}

fn step_scene_view(ivars: &SceneDelegateIvars, event: Event) {
    let view = ivars.rune_view.borrow().clone();
    if let Some(view) = view {
        // SAFETY: called on UIKit's main thread with a strongly retained live `RuneView` and
        // no `RefCell` borrows held across the callback.
        unsafe { step_view_retained(&view, event) };
    }
}

/// Resolves the `UISceneConfiguration` for a connecting `UISceneSession`, preserving any
/// delegate class declared in `Info.plist` and defaulting primary application window scenes
/// with no configured delegate class to `RuneIosSceneDelegate`.
pub(super) fn scene_configuration_for_session(session: *mut AnyObject) -> Option<Retained<AnyObject>> {
    if session.is_null() {
        return None;
    }
    // SAFETY: UIKit invokes `application:configurationForConnectingSceneSession:options:`
    // on the main thread with a live `UISceneSession *`.
    unsafe {
        let existing: *mut AnyObject = msg_send![session, configuration];
        let existing_name: *mut AnyObject = if !existing.is_null() {
            let existing_delegate: *const AnyClass = msg_send![existing, delegateClass];
            if !existing_delegate.is_null() {
                return Retained::retain(existing);
            }
            msg_send![existing, name]
        } else {
            ptr::null_mut()
        };

        let role: *mut AnyObject = msg_send![session, role];
        let Some(cfg_cls) = AnyClass::get(c"UISceneConfiguration") else {
            return Retained::retain(existing);
        };
        let config: Option<Retained<AnyObject>> = msg_send![
            cfg_cls,
            configurationWithName: existing_name,
            sessionRole: role
        ];
        if let Some(ref config) = config {
            let delegate_cls: *const AnyClass = msg_send![&**config, delegateClass];
            let role_str = nsstring_to_string(role);
            if should_assign_default_scene_delegate(
                !delegate_cls.is_null(),
                role_str.as_deref(),
            ) {
                let _: () = msg_send![&**config, setDelegateClass: RuneSceneDelegate::class()];
            }
        }
        config
    }
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneIosSceneDelegate"]
    #[ivars = SceneDelegateIvars]
    pub(super) struct RuneSceneDelegate;

    // SAFETY: `RuneSceneDelegate` subclasses `NSObject`, which implements `NSObjectProtocol`.
    unsafe impl NSObjectProtocol for RuneSceneDelegate {}

    // SAFETY: `RuneSceneDelegate` is `MainThreadOnly`, implements optional `UISceneDelegate`
    // selectors with matching Objective-C ABIs, and `UISceneDelegate` has no required methods.
    // Registering both `UISceneDelegate` and `UIWindowSceneDelegate` before
    // `objc_registerClassPair` satisfies UIKit's `conformsToProtocol:` check on iOS 13..27.
    unsafe impl UISceneDelegate for RuneSceneDelegate {}

    // SAFETY: `RuneSceneDelegate` exposes `window` / `setWindow:` and `UIWindowSceneDelegate`
    // inherits `UISceneDelegate` with no required methods.
    unsafe impl UIWindowSceneDelegate for RuneSceneDelegate {}

    impl RuneSceneDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Option<Retained<Self>> {
            let this = this.set_ivars(SceneDelegateIvars::default());
            // SAFETY: `NSObject`'s `init` initializes a freshly allocated instance.
            unsafe { msg_send![super(this), init] }
        }

        #[unsafe(method(window))]
        fn window(&self) -> *mut AnyObject {
            self.ivars()
                .window
                .borrow()
                .as_ref()
                .map_or(ptr::null_mut(), |w| Retained::as_ptr(w) as *mut AnyObject)
        }

        #[unsafe(method(setWindow:))]
        fn set_window(&self, window: *mut AnyObject) {
            // SAFETY: UIKit retains/passes a valid `UIWindow *` or `nil`.
            let retained = unsafe { Retained::retain(window) };
            let clear_view = self
                .ivars()
                .window
                .borrow()
                .as_ref()
                .is_some_and(|cur| Retained::as_ptr(cur) as *mut AnyObject != window);
            let old_view = if clear_view {
                self.ivars().rune_view.borrow_mut().take()
            } else {
                None
            };
            let old_window = std::mem::replace(&mut *self.ivars().window.borrow_mut(), retained);
            drop(old_view);
            drop(old_window);
        }

        #[unsafe(method(scene:willConnectToSession:options:))]
        fn will_connect_to_session(
            &self,
            scene: *mut AnyObject,
            _session: *mut AnyObject,
            connection_options: *mut AnyObject,
        ) {
            // SAFETY: UIKit invokes `scene:willConnectToSession:options:` on the main thread.
            unsafe {
                let is_window_scene = scene
                    .as_ref()
                    .and_then(|obj| obj.downcast_ref::<NSObject>())
                    .is_some_and(|obj| {
                        AnyClass::get(c"UIWindowScene")
                            .is_some_and(|ws_cls| obj.isKindOfClass(ws_cls))
                    });
                let already_has_window = self.ivars().window.borrow().is_some();
                let took_pending = if let Some(MainThreadApp(app)) =
                    take_for_scene_connect(&PENDING_APP, is_window_scene, already_has_window)
                {
                    if let Some(window_cls) = AnyClass::get(c"UIWindow") {
                        let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                        let window_raw: *mut AnyObject =
                            msg_send![window_alloc, initWithWindowScene: scene];
                        if let Some(window) = Retained::from_raw(window_raw) {
                            let bounds: CGRect = msg_send![&*window, bounds];
                            if let Some(rune_view) = attach_root_rune_view(&window, app, bounds)
                            {
                                let window_to_show = window.clone();
                                let old_view =
                                    self.ivars().rune_view.borrow_mut().replace(rune_view);
                                let old_window =
                                    self.ivars().window.borrow_mut().replace(window);
                                drop(old_view);
                                drop(old_window);
                                let _: () = msg_send![&*window_to_show, makeKeyAndVisible];
                            }
                        }
                    }
                    true
                } else {
                    false
                };

                if !connection_options.is_null() {
                    let contexts: *mut AnyObject = msg_send![connection_options, URLContexts];
                    let _ = links::handle_url_contexts(contexts);
                    let activities: *mut AnyObject =
                        msg_send![connection_options, userActivities];
                    if let Some(activities) =
                        activities.as_ref().and_then(|o| o.downcast_ref::<NSSet>())
                    {
                        let all = activities.allObjects();
                        for idx in 0..all.count() {
                            let act = all.objectAtIndex(idx);
                            let _ =
                                links::handle_user_activity(Retained::as_ptr(&act).cast_mut());
                        }
                    }
                }

                if took_pending {
                    settle_incoming();
                }
            }
        }

        #[unsafe(method(sceneDidDisconnect:))]
        fn did_disconnect(&self, _scene: *mut AnyObject) {
            let old_view = self.ivars().rune_view.borrow_mut().take();
            let old_window = self.ivars().window.borrow_mut().take();
            drop(old_view);
            drop(old_window);
        }

        #[unsafe(method(sceneDidBecomeActive:))]
        fn did_become_active(&self, _scene: *mut AnyObject) {
            step_scene_view(self.ivars(), Event::BecomeActive);
        }

        #[unsafe(method(sceneWillResignActive:))]
        fn will_resign_active(&self, _scene: *mut AnyObject) {
            step_scene_view(self.ivars(), Event::ResignActive);
        }

        #[unsafe(method(sceneWillEnterForeground:))]
        fn will_enter_foreground(&self, _scene: *mut AnyObject) {
            step_scene_view(self.ivars(), Event::Foregrounded);
        }

        #[unsafe(method(sceneDidEnterBackground:))]
        fn did_enter_background(&self, _scene: *mut AnyObject) {
            step_scene_view(self.ivars(), Event::Backgrounded);
        }

        #[unsafe(method(scene:openURLContexts:))]
        fn open_url_contexts(&self, _scene: *mut AnyObject, contexts: *mut AnyObject) {
            // SAFETY: UIKit delivers a live `NSSet<UIOpenURLContext *> *` on the main thread.
            let _ = unsafe { links::handle_url_contexts(contexts) };
        }

        #[unsafe(method(scene:continueUserActivity:))]
        fn continue_user_activity(&self, _scene: *mut AnyObject, activity: *mut AnyObject) {
            // SAFETY: UIKit delivers a live `NSUserActivity *` on the main thread.
            let _ = unsafe { links::handle_user_activity(activity) };
        }
    }
);
