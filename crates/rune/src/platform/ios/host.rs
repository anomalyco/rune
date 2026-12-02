//! Standalone iOS application entry point (`rune::run` / `App::run` -> `UIApplicationMain`) and
//! `UIApplicationDelegate` / `UISceneDelegate` URL scheme + universal link hooks.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{c_char, c_int};
use std::ptr;
use std::sync::Mutex;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject};
use objc2::{ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send};
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2_foundation::NSString;

use crate::app::App;

use super::driver::{BoxedApp, IosApp};
use super::links;
use super::view::create_rune_view;

#[link(name = "UIKit", kind = "framework")]
unsafe extern "C" {
    fn UIApplicationMain(
        argc: c_int,
        argv: *mut *mut c_char,
        principal_class_name: *const AnyObject,
        delegate_class_name: *const AnyObject,
    ) -> c_int;
}

/// Wraps the pending `Box<dyn IosApp>` handed from `run()` into `RuneAppDelegate` (or
/// `RuneIosSceneDelegate` when an app's `Info.plist` uses `UIApplicationSceneManifest`) on the
/// same UIKit main thread.
struct MainThreadApp(Box<dyn IosApp>);

// SAFETY: only stored on the main thread immediately before `UIApplicationMain` and taken on the
// main thread inside `application:didFinishLaunchingWithOptions:` or
// `scene:willConnectToSession:options:`.
unsafe impl Send for MainThreadApp {}

static PENDING_APP: Mutex<Option<MainThreadApp>> = Mutex::new(None);

#[derive(Default)]
struct DelegateIvars {
    window: RefCell<Option<Retained<AnyObject>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneIosAppDelegate"]
    #[ivars = DelegateIvars]
    struct RuneAppDelegate;

    impl RuneAppDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Option<Retained<Self>> {
            let this = this.set_ivars(DelegateIvars::default());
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
            *self.ivars().window.borrow_mut() = retained;
        }

        #[unsafe(method(application:didFinishLaunchingWithOptions:))]
        fn did_finish_launching(
            &self,
            _app: *mut AnyObject,
            _options: *mut AnyObject,
        ) -> Bool {
            let pending = PENDING_APP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            let Some(MainThreadApp(app)) = pending else {
                crate::open_url::incoming::settle();
                return Bool::YES;
            };
            // SAFETY: running on UIKit's main thread inside `didFinishLaunchingWithOptions:`.
            unsafe {
                let bounds = main_screen_bounds();
                let Some(window_cls) = AnyClass::get(c"UIWindow") else {
                    crate::open_url::incoming::settle();
                    return Bool::NO;
                };
                let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                let window_raw: *mut AnyObject = msg_send![window_alloc, initWithFrame: bounds];
                let Some(window) = Retained::from_raw(window_raw) else {
                    crate::open_url::incoming::settle();
                    return Bool::NO;
                };
                if !attach_root_rune_view(&window, app, bounds) {
                    crate::open_url::incoming::settle();
                    return Bool::NO;
                }
                *self.ivars().window.borrow_mut() = Some(window);
            }
            crate::open_url::incoming::settle();
            Bool::YES
        }

        #[unsafe(method(application:openURL:options:))]
        fn open_url(
            &self,
            _app: *mut AnyObject,
            url: *mut AnyObject,
            _options: *mut AnyObject,
        ) -> Bool {
            // SAFETY: UIKit delivers a live `NSURL *` on the main thread.
            Bool::new(unsafe { links::handle_nsurl(url) })
        }

        #[unsafe(method(application:continueUserActivity:restorationHandler:))]
        fn continue_user_activity(
            &self,
            _app: *mut AnyObject,
            activity: *mut AnyObject,
            _restoration_handler: *mut AnyObject,
        ) -> Bool {
            // SAFETY: UIKit delivers a live `NSUserActivity *` on the main thread.
            Bool::new(unsafe { links::handle_user_activity(activity) })
        }
    }
);

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "RuneIosSceneDelegate"]
    #[ivars = DelegateIvars]
    struct RuneSceneDelegate;

    impl RuneSceneDelegate {
        #[unsafe(method_id(init))]
        fn init(this: Allocated<Self>) -> Option<Retained<Self>> {
            let this = this.set_ivars(DelegateIvars::default());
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
            *self.ivars().window.borrow_mut() = retained;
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
                if !scene.is_null()
                    && let Some(ws_cls) = AnyClass::get(c"UIWindowScene")
                    && {
                        let is_ws: Bool = msg_send![scene, isKindOfClass: ws_cls];
                        is_ws.as_bool()
                    }
                    && let Some(MainThreadApp(app)) = PENDING_APP
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take()
                    && let Some(window_cls) = AnyClass::get(c"UIWindow")
                {
                    let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                    let window_raw: *mut AnyObject =
                        msg_send![window_alloc, initWithWindowScene: scene];
                    if let Some(window) = Retained::from_raw(window_raw) {
                        let bounds: CGRect = msg_send![&*window, bounds];
                        if attach_root_rune_view(&window, app, bounds) {
                            *self.ivars().window.borrow_mut() = Some(window);
                        }
                    }
                    crate::open_url::incoming::settle();
                }

                if !connection_options.is_null() {
                    let contexts: *mut AnyObject = msg_send![connection_options, URLContexts];
                    let _ = links::handle_url_contexts(contexts);
                    let activities: *mut AnyObject = msg_send![connection_options, userActivities];
                    if !activities.is_null() {
                        let all: *mut AnyObject = msg_send![activities, allObjects];
                        if !all.is_null() {
                            let count: usize = msg_send![all, count];
                            for idx in 0..count {
                                let act: *mut AnyObject = msg_send![all, objectAtIndex: idx];
                                let _ = links::handle_user_activity(act);
                            }
                        }
                    }
                }
            }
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

unsafe fn attach_root_rune_view(
    window: &AnyObject,
    app: Box<dyn IosApp>,
    bounds: CGRect,
) -> bool {
    let Some(vc_cls) = AnyClass::get(c"UIViewController") else {
        return false;
    };
    // SAFETY: called on UIKit's main thread with a live `UIWindow`.
    unsafe {
        let vc: Retained<AnyObject> = msg_send![vc_cls, new];
        let rune_view = create_rune_view(app, bounds);
        let _: () = msg_send![&*vc, setView: &*rune_view];
        let _: () = msg_send![window, setRootViewController: &*vc];
        let _: () = msg_send![window, makeKeyAndVisible];
    }
    true
}

unsafe fn main_screen_bounds() -> CGRect {
    if let Some(screen_cls) = AnyClass::get(c"UIScreen") {
        // SAFETY: `UIScreen.mainScreen.bounds` is a standard main-thread UIKit query.
        let screen: *mut AnyObject = unsafe { msg_send![screen_cls, mainScreen] };
        if !screen.is_null() {
            return unsafe { msg_send![screen, bounds] };
        }
    }
    CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 390.0, height: 844.0 },
    }
}

/// Starts UIKit's `UIApplicationMain` event loop hosting `app` in a full-screen `RuneView`.
pub(crate) fn run<S: 'static>(app: App<S>) -> Result<(), String> {
    if MainThreadMarker::new().is_none() {
        return Err("rune: iOS apps must call rune::run / App::run on the main thread".into());
    }
    crate::open_url::incoming::prepare();
    *PENDING_APP.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(MainThreadApp(BoxedApp::new(app)));
    // Force class registration before UIKit looks up delegate classes by name.
    let _app_cls = RuneAppDelegate::class();
    let _scene_cls = RuneSceneDelegate::class();
    let delegate_name = NSString::from_str("RuneIosAppDelegate");
    // SAFETY: called on the main thread with null principal class (default `UIApplication`) and
    // our registered `RuneIosAppDelegate` class name.
    let status = unsafe {
        UIApplicationMain(
            0,
            ptr::null_mut(),
            ptr::null(),
            (&*delegate_name as *const NSString).cast::<AnyObject>(),
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(format!("UIApplicationMain exited with status {status}"))
    }
}