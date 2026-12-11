//! Standalone iOS application entry point (`rune::run` / `App::run` -> `UIApplicationMain`) and
//! `UIApplicationDelegate` / `UIWindowSceneDelegate` launch, lifecycle, URL scheme, and universal
//! link hooks.

use std::sync::Mutex;

/// Objective-C subclass registration shared by Rune's UIKit classes (declared here so the classes
/// registered from `view` and `text` reach one helper inside `platform::ios`).
#[cfg(target_os = "ios")]
#[path = "objc.rs"]
pub(super) mod objc;

/// `UIWindowSceneSessionRoleApplication` string value identifying a primary app window scene.
pub(super) const APP_WINDOW_SCENE_ROLE: &str = "UIWindowSceneSessionRoleApplication";

/// Action `RuneIosAppDelegate::application:didFinishLaunchingWithOptions:` takes for `PENDING_APP`
/// based on whether the app's `Info.plist` declares `UIApplicationSceneManifest`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AppLaunchStep<A> {
    /// `UIApplicationSceneManifest` is present: UIKit invokes `didFinishLaunchingWithOptions:`
    /// before `scene:willConnectToSession:options:`, so leave `PENDING_APP` intact and let
    /// `RuneIosSceneDelegate` create the scene-backed `UIWindow`, harvest `connectionOptions`, and
    /// settle `open_url::incoming`.
    DeferToScene,
    /// Legacy non-scene launch: attach `app` (if present) to a legacy `UIWindow` and settle
    /// `open_url::incoming`.
    LegacyWindow(Option<A>),
}

/// Resolves whether `did_finish_launching` should consume `slot` or defer to `RuneIosSceneDelegate`.
pub(super) fn take_for_app_launch<A>(
    slot: &Mutex<Option<A>>,
    has_scene_manifest: bool,
) -> AppLaunchStep<A> {
    if has_scene_manifest {
        return AppLaunchStep::DeferToScene;
    }
    AppLaunchStep::LegacyWindow(crate::sync::lock_unpoisoned(slot).take())
}

/// Consumes `slot` for `scene:willConnectToSession:options:` only when connecting a `UIWindowScene`
/// to a delegate that does not already hold a `UIWindow`.
pub(super) fn take_for_scene_connect<A>(
    slot: &Mutex<Option<A>>,
    is_window_scene: bool,
    already_has_window: bool,
) -> Option<A> {
    if !is_window_scene || already_has_window {
        return None;
    }
    crate::sync::lock_unpoisoned(slot).take()
}

/// Returns `true` when `application:configurationForConnectingSceneSession:options:` should attach
/// `RuneIosSceneDelegate` as the default delegate class for a scene configuration (primary
/// application window scene with no delegate class already set by `Info.plist`).
pub(super) fn should_assign_default_scene_delegate(
    has_delegate_class: bool,
    role: Option<&str>,
) -> bool {
    !has_delegate_class && role == Some(APP_WINDOW_SCENE_ROLE)
}

/// Whether iOS `App::run` should start `embed::prewarm()` before launching `UIApplicationMain`.
pub(super) fn should_auto_prewarm(
    cpu_first: crate::CpuFirst,
    env_cpu_first: Option<&str>,
    has_gpu: bool,
) -> bool {
    cpu_first.resolve(env_cpu_first).mobile_auto_prewarm(has_gpu)
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    mod scene;

    use std::cell::RefCell;
    use std::ffi::{c_char, c_int, c_void};
    use std::ptr;
    use std::sync::Mutex;

    use block2::Block;
    use objc2::rc::{Allocated, Retained};
    use objc2::runtime::{AnyClass, AnyObject, Bool, NSObject, NSObjectProtocol};
    use objc2::{
        ClassType, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, extern_protocol,
        msg_send,
    };
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSBundle, NSDictionary, NSString};

    use crate::app::App;
    use crate::platform::ios::driver::{BoxedApp, IosApp};
    use crate::platform::ios::links;
    use crate::platform::ios::remote_notification;
    use crate::platform::ios::view::create_rune_view;

    use super::{AppLaunchStep, take_for_app_launch};
    use scene::{RuneSceneDelegate, scene_configuration_for_session};

    #[link(name = "UIKit", kind = "framework")]
    unsafe extern "C" {
        fn UIApplicationMain(
            argc: c_int,
            argv: *mut *mut c_char,
            principal_class_name: *const AnyObject,
            delegate_class_name: *const AnyObject,
        ) -> c_int;
    }

    extern_protocol!(
        // SAFETY: `UIApplicationDelegate` is a UIKit protocol inheriting from `NSObject`; every
        // method and property on it is `@optional`.
        unsafe trait UIApplicationDelegate: NSObjectProtocol {}
    );

    /// Wraps the pending `Box<dyn IosApp>` handed from `run()` into `RuneAppDelegate` (or
    /// `RuneIosSceneDelegate` when an app's `Info.plist` uses `UIApplicationSceneManifest`) on the
    /// same UIKit main thread.
    struct MainThreadApp(Box<dyn IosApp>);

    // SAFETY: only stored on the main thread immediately before `UIApplicationMain` and taken on
    // the main thread inside `application:didFinishLaunchingWithOptions:` or
    // `scene:willConnectToSession:options:`.
    unsafe impl Send for MainThreadApp {}

    static PENDING_APP: Mutex<Option<MainThreadApp>> = Mutex::new(None);

    fn settle_incoming() {
        crate::open_url::incoming::settle();
        crate::app::remote_notification::settle();
    }

    fn has_scene_manifest() -> bool {
        let key = NSString::from_str("UIApplicationSceneManifest");
        NSBundle::mainBundle()
            .objectForInfoDictionaryKey(&key)
            .is_some_and(|val| val.downcast_ref::<NSDictionary>().is_some())
    }

    #[derive(Default)]
    struct AppDelegateIvars {
        window: RefCell<Option<Retained<AnyObject>>>,
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RuneIosAppDelegate"]
        #[ivars = AppDelegateIvars]
        struct RuneAppDelegate;

        // SAFETY: `RuneAppDelegate` subclasses `NSObject`, which implements `NSObjectProtocol`.
        unsafe impl NSObjectProtocol for RuneAppDelegate {}

        // SAFETY: `RuneAppDelegate` is `MainThreadOnly`, implements optional
        // `UIApplicationDelegate` selectors with matching Objective-C ABIs, and `UIKit`'s
        // `UIApplicationDelegate` protocol has no required methods.
        unsafe impl UIApplicationDelegate for RuneAppDelegate {}

        impl RuneAppDelegate {
            #[unsafe(method_id(init))]
            fn init(this: Allocated<Self>) -> Option<Retained<Self>> {
                let this = this.set_ivars(AppDelegateIvars::default());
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
                let old_window = std::mem::replace(&mut *self.ivars().window.borrow_mut(), retained);
                drop(old_window);
            }

            #[unsafe(method(application:didFinishLaunchingWithOptions:))]
            fn did_finish_launching(
                &self,
                _app: *mut AnyObject,
                _options: *mut AnyObject,
            ) -> Bool {
                let pending = match take_for_app_launch(&PENDING_APP, has_scene_manifest()) {
                    AppLaunchStep::DeferToScene => return Bool::YES,
                    AppLaunchStep::LegacyWindow(pending) => pending,
                };
                let Some(MainThreadApp(app)) = pending else {
                    settle_incoming();
                    return Bool::YES;
                };
                // SAFETY: running on UIKit's main thread inside `didFinishLaunchingWithOptions:`.
                unsafe {
                    let bounds = main_screen_bounds();
                    let Some(window_cls) = AnyClass::get(c"UIWindow") else {
                        settle_incoming();
                        return Bool::NO;
                    };
                    let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                    let window_raw: *mut AnyObject = msg_send![window_alloc, initWithFrame: bounds];
                    let Some(window) = Retained::from_raw(window_raw) else {
                        settle_incoming();
                        return Bool::NO;
                    };
                    if attach_root_rune_view(&window, app, bounds).is_none() {
                        settle_incoming();
                        return Bool::NO;
                    }
                    let window_to_show = window.clone();
                    let old_window = self.ivars().window.borrow_mut().replace(window);
                    drop(old_window);
                    let _: () = msg_send![&*window_to_show, makeKeyAndVisible];
                }
                settle_incoming();
                Bool::YES
            }

            #[unsafe(method_id(application:configurationForConnectingSceneSession:options:))]
            fn configuration_for_connecting_scene_session(
                &self,
                _app: *mut AnyObject,
                session: *mut AnyObject,
                _options: *mut AnyObject,
            ) -> Option<Retained<AnyObject>> {
                // Delegate to a helper so early returns avoid `method_id`'s `RetainedReturnValue` wrapper.
                scene_configuration_for_session(session)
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

            #[unsafe(method(application:didRegisterForRemoteNotificationsWithDeviceToken:))]
            fn did_register_for_remote_notifications(
                &self,
                _app: *mut AnyObject,
                device_token: *mut AnyObject,
            ) {
                // SAFETY: UIKit delivers a live `NSData *` device token on the main thread.
                unsafe { remote_notification::did_register_device_token(device_token) };
            }

            #[unsafe(method(application:didFailToRegisterForRemoteNotificationsWithError:))]
            fn did_fail_to_register_for_remote_notifications(
                &self,
                _app: *mut AnyObject,
                error: *mut AnyObject,
            ) {
                // SAFETY: UIKit delivers a live `NSError *` on the main thread.
                unsafe { remote_notification::did_fail_to_register(error) };
            }

            #[unsafe(method(application:didReceiveRemoteNotification:fetchCompletionHandler:))]
            fn did_receive_remote_notification(
                &self,
                _app: *mut AnyObject,
                user_info: *mut AnyObject,
                completion_handler: *mut Block<dyn Fn(usize)>,
            ) {
                // SAFETY: UIKit delivers a live `NSDictionary *` and
                // `void (^)(UIBackgroundFetchResult)` completion block on the main thread.
                unsafe {
                    remote_notification::did_receive_remote_notification(
                        user_info,
                        completion_handler,
                    );
                }
            }
        }
    );

    /// Installs a `UIViewController` hosting a fresh `RuneView` as `window`'s root view
    /// controller without presenting `window` yet so the caller can store `window` before
    /// `makeKeyAndVisible`.
    unsafe fn attach_root_rune_view(
        window: &AnyObject,
        app: Box<dyn IosApp>,
        bounds: CGRect,
    ) -> Option<Retained<AnyObject>> {
        let vc_cls = AnyClass::get(c"UIViewController")?;
        // SAFETY: called on UIKit's main thread with a live `UIWindow`.
        unsafe {
            let vc: Retained<AnyObject> = msg_send![vc_cls, new];
            let rune_view = create_rune_view(app, bounds);
            let _: () = msg_send![&*vc, setView: &*rune_view];
            let _: () = msg_send![window, setRootViewController: &*vc];
            Some(rune_view)
        }
    }

    unsafe fn main_screen_bounds() -> CGRect {
        if let Some(screen_cls) = AnyClass::get(c"UIScreen") {
            // SAFETY: `UIScreen.mainScreen.bounds` is a standard main-thread UIKit query.
            let screen: *mut AnyObject = unsafe { msg_send![screen_cls, mainScreen] };
            if !screen.is_null() {
                // SAFETY: `screen` is a non-null `UIScreen *` on the main thread.
                return unsafe { msg_send![screen, bounds] };
            }
        }
        CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 390.0, height: 844.0 },
        }
    }

    /// Forces registration of Rune's `UIApplicationDelegate` Objective-C class and returns its
    /// `Class` pointer so an app can attach extra delegate selectors (for example via
    /// `class_addMethod`) before calling [`crate::App::run`] / [`crate::run`], without relying on
    /// the class name or waiting for the first frame.
    ///
    /// Selectors already implemented by Rune remain owned by Rune (`class_addMethod` returns `NO`
    /// for existing selectors without replacing them): `init`, `window`, `setWindow:`,
    /// `application:didFinishLaunchingWithOptions:`,
    /// `application:configurationForConnectingSceneSession:options:`,
    /// `application:openURL:options:`,
    /// `application:continueUserActivity:restorationHandler:`,
    /// `application:didRegisterForRemoteNotificationsWithDeviceToken:`,
    /// `application:didFailToRegisterForRemoteNotificationsWithError:`, and
    /// `application:didReceiveRemoteNotification:fetchCompletionHandler:`.
    ///
    /// `UNUserNotificationCenter.delegate` is untouched and remains free for the app to own.
    pub fn app_delegate_class() -> *const c_void {
        (RuneAppDelegate::class() as *const AnyClass).cast::<c_void>()
    }

    /// Starts UIKit's `UIApplicationMain` event loop hosting `app` in a full-screen `RuneView`.
    ///
    /// Starts `embed::prewarm()` before `BoxedApp::new` (`init`) and `UIApplicationMain` unless
    /// opted out via `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or a caller-supplied `App::with_gpu`.
    pub(crate) fn run<S: 'static>(app: App<S>) -> Result<(), String> {
        if MainThreadMarker::new().is_none() {
            return Err("rune: iOS apps must call rune::run / App::run on the main thread".into());
        }
        let env_cpu_first = crate::env::var("RUNE_CPU_FIRST");
        if super::should_auto_prewarm(
            app.cpu_first,
            env_cpu_first.as_deref(),
            app.gpu.is_some(),
        ) {
            crate::platform::embed::prewarm();
        }
        crate::open_url::incoming::prepare();
        crate::app::remote_notification::prepare();
        *crate::sync::lock_unpoisoned(&PENDING_APP) = Some(MainThreadApp(BoxedApp::new(app)));
        // Force class + protocol registration before UIKit looks up delegate classes by name.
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
}

#[cfg(target_os = "ios")]
pub use native::app_delegate_class;
#[cfg(target_os = "ios")]
pub(crate) use native::run;
