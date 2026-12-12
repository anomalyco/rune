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

/// Surface configuration extracted from [`crate::App`] for iOS `RuneView` / `LayerHost`
/// attachment and preserved across resize, scale/orientation changes, foreground resume, and
/// surface reattachment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct IosSurfaceConfig {
    pub(super) wide_color: bool,
    pub(super) wide_color_blend: crate::WideColorBlend,
    pub(super) wide_color_depth: crate::WideColorDepth,
    pub(super) frame_latency: Option<u32>,
}

impl IosSurfaceConfig {
    pub(super) fn from_app<S: 'static>(app: &crate::App<S>) -> Self {
        Self {
            wide_color: app.wide_color,
            wide_color_blend: app.wide_color_blend,
            wide_color_depth: app.wide_color_depth,
            frame_latency: app.frame_latency,
        }
    }

    /// Resolves this iOS surface configuration's `desired_maximum_frame_latency` (`1` for
    /// `.frame_latency(1)`, `2` by default or for `.frame_latency(2)`, clamped to `1..=2`).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn effective_frame_latency(self) -> u32 {
        crate::window::effective_frame_latency(
            self.frame_latency,
            true,
            crate::window::FRAME_LATENCY,
            None,
        )
    }

    /// Resulting `CAMetalLayer.maximumDrawableCount` on iOS (`2` for `.frame_latency(1)`, `3`
    /// by default or for `.frame_latency(2)` — always strictly inside Metal's valid `2..=3`
    /// range so `setMaximumDrawableCount:` never raises an `NSException`).
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn metal_drawable_count(self) -> usize {
        self.effective_frame_latency().clamp(1, 2) as usize + 1
    }
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod native {
    mod scene;

    use std::cell::RefCell;
    use std::ffi::{CStr, c_char, c_int, c_void};
    use std::ptr;
    use std::sync::{Mutex, OnceLock};

    use block2::Block;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Sel};
    use objc2::{ClassType, MainThreadMarker, msg_send, sel};
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    use objc2_foundation::{NSBundle, NSDictionary, NSString};

    use crate::app::App;
    use crate::platform::ios::chrome;
    use crate::platform::ios::driver::{BoxedApp, IosApp};
    use crate::platform::ios::links;
    use crate::platform::ios::remote_notification;
    use crate::platform::ios::view::create_rune_view;

    use super::objc::rune_subclass;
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

    /// Wraps the pending `Box<dyn IosApp>` handed from `run()` into `RuneIosAppDelegate` (or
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

    const DELEGATE_STATE_IVAR: &CStr = c"_runeAppDelegateState";

    #[derive(Default)]
    struct AppDelegateState {
        window: RefCell<Option<Retained<AnyObject>>>,
    }

    unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut AppDelegateState {
        let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) else {
            return ptr::null_mut();
        };
        // SAFETY: `_runeAppDelegateState` is registered as `*mut c_void` on `RuneIosAppDelegate`.
        let raw: *mut c_void = unsafe { ivar.load_ptr::<*mut c_void>(obj).read() };
        raw.cast::<AppDelegateState>()
    }

    unsafe fn set_delegate_state_ptr(obj: &AnyObject, ptr: *mut AppDelegateState) {
        if let Some(ivar) = obj.class().instance_variable(DELEGATE_STATE_IVAR) {
            // SAFETY: `_runeAppDelegateState` is registered as `*mut c_void` on `RuneIosAppDelegate`.
            unsafe { ivar.load_ptr::<*mut c_void>(obj).write(ptr.cast::<c_void>()) };
        }
    }

    unsafe fn ensure_delegate_state(obj: &AnyObject) -> *mut AppDelegateState {
        // SAFETY: `obj` is a live `RuneIosAppDelegate` on UIKit's main thread.
        let existing = unsafe { delegate_state_ptr(obj) };
        if !existing.is_null() {
            return existing;
        }
        let state = Box::into_raw(Box::new(AppDelegateState::default()));
        // SAFETY: `obj` is a live `RuneIosAppDelegate` on UIKit's main thread.
        unsafe { set_delegate_state_ptr(obj, state) };
        state
    }

    /// Registers `RuneIosAppDelegate` as a `UIResponder` subclass conforming to
    /// `UIApplicationDelegate` so UIKit invokes `buildMenuWithBuilder:`, `validateCommand:`,
    /// `canPerformAction:withSender:`, and `runeMenuCommand:` on it in addition to app-lifecycle
    /// delegate callbacks.
    fn app_delegate_objc_class() -> &'static AnyClass {
        static CLASS: OnceLock<&'static AnyClass> = OnceLock::new();
        rune_subclass(&CLASS, c"RuneIosAppDelegate", c"UIResponder", |builder| {
            builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR);
            if let Some(proto) = AnyProtocol::get(c"UIApplicationDelegate") {
                let _added = builder.add_protocol(proto);
            }
            // SAFETY: all method encodings and signatures match UIKit's `UIResponder` and
            // `UIApplicationDelegate` Objective-C ABI contracts.
            unsafe {
                builder.add_method(
                    sel!(window),
                    app_delegate_window as extern "C" fn(*mut AnyObject, Sel) -> *mut AnyObject,
                );
                builder.add_method(
                    sel!(setWindow:),
                    app_delegate_set_window as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
                );
                builder.add_method(
                    sel!(application:didFinishLaunchingWithOptions:),
                    app_delegate_did_finish_launching
                        as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> Bool,
                );
                builder.add_method(
                    sel!(application:configurationForConnectingSceneSession:options:),
                    app_delegate_config_for_scene
                        as extern "C" fn(
                            *mut AnyObject,
                            Sel,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut AnyObject,
                        ) -> *mut AnyObject,
                );
                builder.add_method(
                    sel!(application:openURL:options:),
                    app_delegate_open_url
                        as extern "C" fn(
                            *mut AnyObject,
                            Sel,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut AnyObject,
                        ) -> Bool,
                );
                builder.add_method(
                    sel!(application:continueUserActivity:restorationHandler:),
                    app_delegate_continue_user_activity
                        as extern "C" fn(
                            *mut AnyObject,
                            Sel,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut AnyObject,
                        ) -> Bool,
                );
                builder.add_method(
                    sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:),
                    app_delegate_did_register_remote_notifications
                        as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                );
                builder.add_method(
                    sel!(application:didFailToRegisterForRemoteNotificationsWithError:),
                    app_delegate_did_fail_remote_notifications
                        as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                );
                builder.add_method(
                    sel!(application:didReceiveRemoteNotification:fetchCompletionHandler:),
                    app_delegate_did_receive_remote_notification
                        as extern "C" fn(
                            *mut AnyObject,
                            Sel,
                            *mut AnyObject,
                            *mut AnyObject,
                            *mut Block<dyn Fn(usize)>,
                        ),
                );
                builder.add_method(
                    sel!(buildMenuWithBuilder:),
                    app_delegate_build_menu as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
                );
                builder.add_method(
                    sel!(validateCommand:),
                    app_delegate_validate_command
                        as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
                );
                builder.add_method(
                    sel!(canPerformAction:withSender:),
                    app_delegate_can_perform_action
                        as extern "C" fn(*mut AnyObject, Sel, Sel, *mut AnyObject) -> Bool,
                );
                builder.add_method(
                    sel!(runeMenuCommand:),
                    app_delegate_perform_menu_command
                        as extern "C" fn(*mut AnyObject, Sel, *mut AnyObject),
                );
                builder.add_method(
                    sel!(dealloc),
                    app_delegate_dealloc as extern "C" fn(*mut AnyObject, Sel),
                );
            }
        })
    }

    extern "C" fn app_delegate_window(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return ptr::null_mut();
            }
            // SAFETY: `this` is a live `RuneIosAppDelegate` on UIKit's main thread.
            let state = unsafe { delegate_state_ptr(&*this) };
            if state.is_null() {
                return ptr::null_mut();
            }
            // SAFETY: `state` lives until `app_delegate_dealloc` on the main thread.
            unsafe { &*state }
                .window
                .borrow()
                .as_ref()
                .map_or(ptr::null_mut(), |w| Retained::as_ptr(w) as *mut AnyObject)
        }))
        .unwrap_or(ptr::null_mut())
    }

    extern "C" fn app_delegate_set_window(this: *mut AnyObject, _cmd: Sel, window: *mut AnyObject) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return;
            }
            // SAFETY: `this` is a live `RuneIosAppDelegate` and `window` is a valid `UIWindow *` or nil.
            let (state, retained) = unsafe { (ensure_delegate_state(&*this), Retained::retain(window)) };
            // SAFETY: `state` lives until `app_delegate_dealloc` on the main thread.
            let old_window = std::mem::replace(&mut *unsafe { &*state }.window.borrow_mut(), retained);
            drop(old_window);
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate setWindow callback panicked");
        }
    }

    extern "C" fn app_delegate_did_finish_launching(
        this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> Bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return Bool::NO;
            }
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
                let state = ensure_delegate_state(&*this);
                let window_to_show = window.clone();
                let old_window = (*state).window.borrow_mut().replace(window);
                drop(old_window);
                let _: () = msg_send![&*window_to_show, makeKeyAndVisible];
            }
            settle_incoming();
            Bool::YES
        }))
        .unwrap_or(Bool::NO)
    }

    extern "C" fn app_delegate_config_for_scene(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        session: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> *mut AnyObject {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scene_configuration_for_session(session)
                .map_or(ptr::null_mut(), Retained::autorelease_return)
        }))
        .unwrap_or(ptr::null_mut())
    }

    extern "C" fn app_delegate_open_url(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        url: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> Bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSURL *` on the main thread.
            Bool::new(unsafe { links::handle_nsurl(url) })
        }))
        .unwrap_or(Bool::NO)
    }

    extern "C" fn app_delegate_continue_user_activity(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        activity: *mut AnyObject,
        _restoration_handler: *mut AnyObject,
    ) -> Bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSUserActivity *` on the main thread.
            Bool::new(unsafe { links::handle_user_activity(activity) })
        }))
        .unwrap_or(Bool::NO)
    }

    extern "C" fn app_delegate_did_register_remote_notifications(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        device_token: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSData *` device token on the main thread.
            unsafe { remote_notification::did_register_device_token(device_token) };
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate remote notification token callback panicked");
        }
    }

    extern "C" fn app_delegate_did_fail_remote_notifications(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        error: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSError *` on the main thread.
            unsafe { remote_notification::did_fail_to_register(error) };
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate remote notification error callback panicked");
        }
    }

    extern "C" fn app_delegate_did_receive_remote_notification(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        user_info: *mut AnyObject,
        completion_handler: *mut Block<dyn Fn(usize)>,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSDictionary *` and
            // `void (^)(UIBackgroundFetchResult)` completion block on the main thread.
            unsafe {
                remote_notification::did_receive_remote_notification(
                    user_info,
                    completion_handler,
                );
            }
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate remote notification callback panicked");
        }
    }

    extern "C" fn app_delegate_build_menu(
        this: *mut AnyObject,
        _cmd: Sel,
        builder: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() || builder.is_null() {
                return;
            }
            // SAFETY: `this` is a live `RuneIosAppDelegate` subclassing `UIResponder` on the main thread.
            unsafe {
                if let Some(superclass) = AnyClass::get(c"UIResponder") {
                    let has_super: bool = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(buildMenuWithBuilder:)
                    ];
                    if has_super {
                        let _: () = msg_send![super(&*this, superclass), buildMenuWithBuilder: builder];
                    }
                }
                crate::native_menu::ios::build_menu_with_builder(builder);
            }
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate buildMenuWithBuilder callback panicked");
        }
    }

    extern "C" fn app_delegate_validate_command(
        this: *mut AnyObject,
        _cmd: Sel,
        command: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() || command.is_null() {
                return;
            }
            // SAFETY: `this` is a live `RuneIosAppDelegate` subclassing `UIResponder` on the main thread.
            unsafe {
                if let Some(superclass) = AnyClass::get(c"UIResponder") {
                    let has_super: bool = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(validateCommand:)
                    ];
                    if has_super {
                        let _: () = msg_send![super(&*this, superclass), validateCommand: command];
                    }
                }
                let _handled = crate::native_menu::ios::handle_validate_command(command);
            }
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate validateCommand callback panicked");
        }
    }

    extern "C" fn app_delegate_can_perform_action(
        this: *mut AnyObject,
        _cmd: Sel,
        action: Sel,
        sender: *mut AnyObject,
    ) -> Bool {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return Bool::NO;
            }
            if action == sel!(runeMenuCommand:) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread.
                return Bool::new(unsafe {
                    crate::native_menu::ios::can_perform_menu_command(sender)
                });
            }
            // SAFETY: forward unrecognized selectors to `UIResponder`'s superclass implementation.
            unsafe {
                if let Some(superclass) = AnyClass::get(c"UIResponder") {
                    let has_super: bool = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(canPerformAction:withSender:)
                    ];
                    if has_super {
                        return msg_send![
                            super(&*this, superclass),
                            canPerformAction: action,
                            withSender: sender
                        ];
                    }
                }
                Bool::NO
            }
        }))
        .unwrap_or(Bool::NO)
    }

    extern "C" fn app_delegate_perform_menu_command(
        _this: *mut AnyObject,
        _cmd: Sel,
        sender: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers `runeMenuCommand:` on the main thread with a live `UICommand *`.
            unsafe { crate::native_menu::ios::handle_perform_command(sender) };
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate menu command callback panicked");
        }
    }

    extern "C" fn app_delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
        if this.is_null() {
            return;
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: `dealloc` runs once on the main thread before `[super dealloc]`.
            unsafe {
                let state = delegate_state_ptr(&*this);
                if !state.is_null() {
                    set_delegate_state_ptr(&*this, ptr::null_mut());
                    drop(Box::from_raw(state));
                }
            }
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate dealloc callback panicked");
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: forward teardown to `UIResponder`'s `dealloc` on the main thread.
            unsafe {
                if let Some(superclass) = AnyClass::get(c"UIResponder") {
                    let _: () = msg_send![super(&*this, superclass), dealloc];
                }
            }
        }))
        .is_err()
        {
            eprintln!("rune: iOS app delegate super dealloc panicked");
        }
    }

    /// Installs a `UIViewController` hosting a fresh `RuneView` as `window`'s root view
    /// controller without presenting `window` yet so the caller can store `window` before
    /// `makeKeyAndVisible`.
    unsafe fn attach_root_rune_view(
        window: &AnyObject,
        app: Box<dyn IosApp>,
        bounds: CGRect,
    ) -> Option<Retained<AnyObject>> {
        let initial_chrome = app.current_system_chrome();
        // SAFETY: called on UIKit's main thread with a live `UIWindow`.
        unsafe {
            let vc = chrome::new_root_view_controller(initial_chrome)?;
            let rune_view = create_rune_view(app, bounds);
            let () = msg_send![&*vc, setView: &*rune_view];
            let () = msg_send![window, setRootViewController: &*vc];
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
    /// for existing selectors without replacing them): `window`, `setWindow:`,
    /// `application:didFinishLaunchingWithOptions:`,
    /// `application:configurationForConnectingSceneSession:options:`,
    /// `application:openURL:options:`,
    /// `application:continueUserActivity:restorationHandler:`,
    /// `application:didRegisterForRemoteNotificationsWithDeviceToken:`,
    /// `application:didFailToRegisterForRemoteNotificationsWithError:`,
    /// `application:didReceiveRemoteNotification:fetchCompletionHandler:`,
    /// `buildMenuWithBuilder:`, `validateCommand:`, `canPerformAction:withSender:`, and
    /// `runeMenuCommand:`.
    ///
    /// `UNUserNotificationCenter.delegate` is untouched and remains free for the app to own.
    pub fn app_delegate_class() -> *const c_void {
        (app_delegate_objc_class() as *const AnyClass).cast::<c_void>()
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
        let _app_cls = app_delegate_objc_class();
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
