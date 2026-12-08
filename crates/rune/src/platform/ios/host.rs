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
    use std::cell::RefCell;
    use std::ffi::{CStr, c_char, c_int, c_void};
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
    use objc2_foundation::NSString;

    use crate::app::App;

    use super::{
        AppLaunchStep, should_assign_default_scene_delegate, take_for_app_launch,
        take_for_scene_connect,
    };
    use crate::platform::ios::driver::{BoxedApp, IosApp};
    use crate::platform::ios::links;
    use crate::platform::ios::machine::Event;
    use crate::platform::ios::remote_notification;
    use crate::platform::ios::view::{create_rune_view, step_view_retained};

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
        let Some(bundle_cls) = AnyClass::get(c"NSBundle") else {
            return false;
        };
        // SAFETY: `NSBundle.mainBundle` and `objectForInfoDictionaryKey:` are valid main-thread
        // Foundation queries returning an autoreleased object or nil.
        unsafe {
            let bundle: *mut AnyObject = msg_send![bundle_cls, mainBundle];
            if bundle.is_null() {
                return false;
            }
            let key = NSString::from_str("UIApplicationSceneManifest");
            let val: *mut AnyObject = msg_send![bundle, objectForInfoDictionaryKey: &*key];
            if val.is_null() {
                return false;
            }
            AnyClass::get(c"NSDictionary").is_some_and(|dict_cls| {
                let is_dict: Bool = msg_send![val, isKindOfClass: dict_cls];
                is_dict.as_bool()
            })
        }
    }

    /// Reads an `NSString *`'s UTF-8 contents within the current autorelease scope.
    ///
    /// # Safety
    /// `ns_str` must be null or a live `NSString *` that stays alive while the slice is borrowed.
    unsafe fn nsstring_to_str<'a>(ns_str: *mut AnyObject) -> Option<&'a str> {
        if ns_str.is_null() {
            return None;
        }
        // SAFETY: caller guarantees `ns_str` is a live `NSString *`; `UTF8String` returns a
        // NUL-terminated UTF-8 buffer tied to the string / autorelease pool lifetime.
        unsafe {
            let utf8: *const c_char = msg_send![ns_str, UTF8String];
            if utf8.is_null() {
                return None;
            }
            CStr::from_ptr(utf8).to_str().ok()
        }
    }

    #[derive(Default)]
    struct AppDelegateIvars {
        window: RefCell<Option<Retained<AnyObject>>>,
    }

    #[derive(Default)]
    struct SceneDelegateIvars {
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
    fn scene_configuration_for_session(session: *mut AnyObject) -> Option<Retained<AnyObject>> {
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
                let role_str = nsstring_to_str(role);
                if should_assign_default_scene_delegate(!delegate_cls.is_null(), role_str) {
                    let _: () = msg_send![&**config, setDelegateClass: RuneSceneDelegate::class()];
                }
            }
            config
        }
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

    define_class!(
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "RuneIosSceneDelegate"]
        #[ivars = SceneDelegateIvars]
        struct RuneSceneDelegate;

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
                    let is_window_scene = !scene.is_null()
                        && AnyClass::get(c"UIWindowScene").is_some_and(|ws_cls| {
                            let is_ws: Bool = msg_send![scene, isKindOfClass: ws_cls];
                            is_ws.as_bool()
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
