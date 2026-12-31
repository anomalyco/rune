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
    pub(super) prewarm_effects: crate::PrewarmEffects,
}

impl IosSurfaceConfig {
    #[cfg(test)]
    pub(super) fn from_app<S: 'static>(app: &crate::App<S>) -> Self {
        Self {
            wide_color: app.wide_color,
            wide_color_blend: app.wide_color_blend,
            wide_color_depth: app.wide_color_depth,
            frame_latency: app.frame_latency,
            prewarm_effects: app.prewarm_effects,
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

    use rune_objc::foundation::{NSBundle, NSString, NSThread};
    use rune_objc::{
        AnyObject, BOOL, Block, CGPoint, CGRect, CGSize, Class, NO, Retained, Sel, YES, class,
        from_objc_bool, ivar_ptr_mut, lookup_class, msg_send, msg_send_super, objc_bool, sel,
    };

    use crate::platform::ios::chrome;
    use crate::platform::ios::driver::{BoxedApp, IosApp};
    use crate::platform::ios::links;
    use crate::platform::ios::remote_notification;
    use crate::platform::ios::view::create_rune_view;

    use super::objc::{add_method, is_kind_of, lookup_protocol, rune_subclass};
    use super::{AppLaunchStep, take_for_app_launch};
    use scene::{rune_scene_delegate_class, scene_configuration_for_session};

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
        NSBundle::main_bundle()
            .object_for_info_dictionary_key(&key)
            // SAFETY: `val` is a live retained Foundation object from `Info.plist`.
            .is_some_and(|val| unsafe { is_kind_of(&val, class!(NSDictionary)) })
    }

    const DELEGATE_STATE_IVAR: &CStr = c"_runeAppDelegateState";

    #[derive(Default)]
    struct AppDelegateState {
        window: RefCell<Option<Retained<AnyObject>>>,
    }

    unsafe fn delegate_state_ptr(obj: &AnyObject) -> *mut AppDelegateState {
        // SAFETY: `_runeAppDelegateState` is registered as `*mut c_void` on `RuneIosAppDelegate`.
        let Some(slot) = (unsafe {
            ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR)
        }) else {
            return ptr::null_mut();
        };
        // SAFETY: `slot` points to the initialized `*mut c_void` ivar.
        unsafe { slot.read() }.cast::<AppDelegateState>()
    }

    unsafe fn set_delegate_state_ptr(obj: &AnyObject, value: *mut AppDelegateState) {
        // SAFETY: `_runeAppDelegateState` is registered as `*mut c_void` on `RuneIosAppDelegate`.
        if let Some(slot) = unsafe {
            ivar_ptr_mut::<*mut c_void>(ptr::from_ref(obj).cast_mut(), DELEGATE_STATE_IVAR)
        } {
            // SAFETY: `slot` points to the `*mut c_void` ivar.
            unsafe { slot.write(value.cast::<c_void>()) };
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
    fn app_delegate_objc_class() -> &'static Class {
        static CLASS: OnceLock<&'static Class> = OnceLock::new();
        rune_subclass(&CLASS, c"RuneIosAppDelegate", c"UIResponder", |builder| {
            if let Some(proto) = lookup_protocol(c"UIApplicationDelegate") {
                let _added = builder.add_protocol(proto);
            }
            // SAFETY: all ivar/method encodings and signatures match UIKit's `UIResponder` and
            // `UIApplicationDelegate` Objective-C ABI contracts.
            unsafe {
                builder.add_ivar::<*mut c_void>(DELEGATE_STATE_IVAR, c"^v");
                add_method!(builder, sel!(window), c"@@:", app_delegate_window => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
                add_method!(builder, sel!(setWindow:), c"v@:@", app_delegate_set_window => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
                add_method!(builder, sel!(application:didFinishLaunchingWithOptions:), c"B@:@@", app_delegate_did_finish_launching => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject) -> BOOL);
                add_method!(builder, sel!(application:configurationForConnectingSceneSession:options:), c"@@:@@@", app_delegate_config_for_scene => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> *mut AnyObject);
                add_method!(builder, sel!(application:openURL:options:), c"B@:@@@", app_delegate_open_url => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> BOOL);
                add_method!(builder, sel!(application:continueUserActivity:restorationHandler:), c"B@:@@@?", app_delegate_continue_user_activity => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject) -> BOOL);
                add_method!(builder, sel!(application:didRegisterForRemoteNotificationsWithDeviceToken:), c"v@:@@", app_delegate_did_register_remote_notifications => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
                add_method!(builder, sel!(application:didFailToRegisterForRemoteNotificationsWithError:), c"v@:@@", app_delegate_did_fail_remote_notifications => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
                add_method!(builder, sel!(application:didReceiveRemoteNotification:fetchCompletionHandler:), c"v@:@@@?", app_delegate_did_receive_remote_notification => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut Block<dyn Fn(usize)>));
                add_method!(builder, sel!(buildMenuWithBuilder:), c"v@:@", app_delegate_build_menu => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
                add_method!(builder, sel!(validateCommand:), c"v@:@", app_delegate_validate_command => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
                add_method!(builder, sel!(canPerformAction:withSender:), c"B@::@", app_delegate_can_perform_action => extern "C-unwind" fn(*mut AnyObject, Sel, Sel, *mut AnyObject) -> BOOL);
                add_method!(builder, sel!(runeMenuCommand:), c"v@:@", app_delegate_perform_menu_command => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
                add_method!(builder, sel!(dealloc), c"v@:", app_delegate_dealloc => extern "C-unwind" fn(*mut AnyObject, Sel));
            }
        })
    }

    extern "C-unwind" fn app_delegate_window(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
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
                .map_or(ptr::null_mut(), Retained::as_ptr)
        }))
        .unwrap_or(ptr::null_mut())
    }

    extern "C-unwind" fn app_delegate_set_window(
        this: *mut AnyObject,
        _cmd: Sel,
        window: *mut AnyObject,
    ) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return;
            }
            // SAFETY: `this` is a live `RuneIosAppDelegate` and `window` is a valid `UIWindow *` or nil.
            let (state, retained) =
                unsafe { (ensure_delegate_state(&*this), Retained::retain_raw(window)) };
            // SAFETY: `state` lives until `app_delegate_dealloc` on the main thread.
            let old_window = std::mem::replace(&mut *unsafe { &*state }.window.borrow_mut(), retained);
            drop(old_window);
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS app delegate setWindow callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_did_finish_launching(
        this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return NO;
            }
            let pending = match take_for_app_launch(&PENDING_APP, has_scene_manifest()) {
                AppLaunchStep::DeferToScene => return YES,
                AppLaunchStep::LegacyWindow(pending) => pending,
            };
            let Some(MainThreadApp(app)) = pending else {
                settle_incoming();
                return YES;
            };
            // SAFETY: running on UIKit's main thread inside `didFinishLaunchingWithOptions:`.
            unsafe {
                let bounds = main_screen_bounds();
                let Some(window_cls) = lookup_class(c"UIWindow") else {
                    settle_incoming();
                    return NO;
                };
                let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                let window_raw: *mut AnyObject = msg_send![window_alloc, initWithFrame: bounds];
                let Some(window) = Retained::from_retained(window_raw) else {
                    settle_incoming();
                    return NO;
                };
                if attach_root_rune_view(&window, app, bounds).is_none() {
                    settle_incoming();
                    return NO;
                }
                let state = ensure_delegate_state(&*this);
                let window_to_show = window.clone();
                let old_window = (*state).window.borrow_mut().replace(window);
                drop(old_window);
                let _: () = msg_send![&*window_to_show, makeKeyAndVisible];
            }
            settle_incoming();
            YES
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn app_delegate_config_for_scene(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        session: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> *mut AnyObject {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scene_configuration_for_session(session).map_or(ptr::null_mut(), Retained::autorelease)
        }))
        .unwrap_or(ptr::null_mut())
    }

    extern "C-unwind" fn app_delegate_open_url(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        url: *mut AnyObject,
        _options: *mut AnyObject,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSURL *` on the main thread.
            objc_bool(unsafe { links::handle_nsurl(url) })
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn app_delegate_continue_user_activity(
        _this: *mut AnyObject,
        _cmd: Sel,
        _app: *mut AnyObject,
        activity: *mut AnyObject,
        _restoration_handler: *mut AnyObject,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: UIKit delivers a live `NSUserActivity *` on the main thread.
            objc_bool(unsafe { links::handle_user_activity(activity) })
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn app_delegate_did_register_remote_notifications(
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
            rune_core::eprintln_lossy!("rune: iOS app delegate remote notification token callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_did_fail_remote_notifications(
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
            rune_core::eprintln_lossy!("rune: iOS app delegate remote notification error callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_did_receive_remote_notification(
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
            rune_core::eprintln_lossy!("rune: iOS app delegate remote notification callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_build_menu(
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
                if let Some(superclass) = lookup_class(c"UIResponder") {
                    let has_super: BOOL = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(buildMenuWithBuilder:)
                    ];
                    if from_objc_bool(has_super) {
                        let _: () =
                            msg_send_super![this, superclass, buildMenuWithBuilder: builder];
                    }
                }
                crate::native_menu::ios::build_menu_with_builder(builder);
            }
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS app delegate buildMenuWithBuilder callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_validate_command(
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
                if let Some(superclass) = lookup_class(c"UIResponder") {
                    let has_super: BOOL = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(validateCommand:)
                    ];
                    if from_objc_bool(has_super) {
                        let _: () = msg_send_super![this, superclass, validateCommand: command];
                    }
                }
                let _handled = crate::native_menu::ios::handle_validate_command(command);
            }
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS app delegate validateCommand callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_can_perform_action(
        this: *mut AnyObject,
        _cmd: Sel,
        action: Sel,
        sender: *mut AnyObject,
    ) -> BOOL {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if this.is_null() {
                return NO;
            }
            if action == sel!(runeMenuCommand:) {
                // SAFETY: UIKit calls `canPerformAction:withSender:` on the main thread.
                return objc_bool(unsafe {
                    crate::native_menu::ios::can_perform_menu_command(sender)
                });
            }
            // SAFETY: forward unrecognized selectors to `UIResponder`'s superclass implementation.
            unsafe {
                if let Some(superclass) = lookup_class(c"UIResponder") {
                    let has_super: BOOL = msg_send![
                        superclass,
                        instancesRespondToSelector: sel!(canPerformAction:withSender:)
                    ];
                    if from_objc_bool(has_super) {
                        return msg_send_super![
                            this,
                            superclass,
                            canPerformAction: action,
                            withSender: sender
                        ];
                    }
                }
                NO
            }
        }))
        .unwrap_or(NO)
    }

    extern "C-unwind" fn app_delegate_perform_menu_command(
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
            rune_core::eprintln_lossy!("rune: iOS app delegate menu command callback panicked");
        }
    }

    extern "C-unwind" fn app_delegate_dealloc(this: *mut AnyObject, _cmd: Sel) {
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
            rune_core::eprintln_lossy!("rune: iOS app delegate dealloc callback panicked");
        }
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: forward teardown to `UIResponder`'s `dealloc` on the main thread.
            unsafe {
                if let Some(superclass) = lookup_class(c"UIResponder") {
                    let _: () = msg_send_super![this, superclass, dealloc];
                }
            }
        }))
        .is_err()
        {
            rune_core::eprintln_lossy!("rune: iOS app delegate super dealloc panicked");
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
            let () = msg_send![&*vc, setView: rune_view.as_ptr()];
            let () = msg_send![window, setRootViewController: vc.as_ptr()];
            Some(rune_view)
        }
    }

    unsafe fn main_screen_bounds() -> CGRect {
        if let Some(screen_cls) = lookup_class(c"UIScreen") {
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
        ptr::from_ref(app_delegate_objc_class()).cast::<c_void>()
    }

    /// Forces registration of Rune's `UIWindowSceneDelegate` Objective-C class and returns its
    /// `Class` pointer so an app can attach extra delegate selectors (for example via
    /// `class_addMethod`) before calling [`crate::App::run`] / [`crate::run`], or instantiate and
    /// forward to it from a custom scene delegate, without relying on the class name or waiting
    /// for the first frame.
    ///
    /// The returned class is an `NSObject` subclass conforming to `UISceneDelegate` and
    /// `UIWindowSceneDelegate`. Selectors already implemented by Rune remain owned by Rune
    /// (`class_addMethod` returns `NO` for existing selectors without replacing them): `init`,
    /// `window`, `setWindow:`, `scene:willConnectToSession:options:`, `sceneDidDisconnect:`,
    /// `sceneDidBecomeActive:`, `sceneWillResignActive:`, `sceneWillEnterForeground:`,
    /// `sceneDidEnterBackground:`, `scene:openURLContexts:`, `scene:continueUserActivity:`, and
    /// `dealloc`.
    ///
    /// # Forwarding from a custom scene delegate
    ///
    /// Forwarding is supported when an app needs to inspect callbacks Rune already owns (such as
    /// non-web `NSUserActivity` payloads in `scene:willConnectToSession:options:` on a cold start
    /// and `scene:continueUserActivity:` on a warm start). Declare your own
    /// `UISceneDelegateClassName` in `Info.plist` (Rune preserves an explicit delegate class in
    /// `application:configurationForConnectingSceneSession:options:`), allocate and initialize
    /// one instance of the returned class per scene on the main thread (`[[cls alloc] init]`),
    /// retain it for the scene's lifetime, and forward `window`, `setWindow:`, and every
    /// `UISceneDelegate` / `UIWindowSceneDelegate` selector listed above to it on the main thread.
    /// Forwarding `scene:willConnectToSession:options:` creates the scene's `UIWindow` and
    /// attaches the root `RuneView`, and forwarding `sceneDidDisconnect:` releases them.
    pub fn scene_delegate_class() -> *const c_void {
        ptr::from_ref(rune_scene_delegate_class()).cast::<c_void>()
    }

    /// Starts UIKit's `UIApplicationMain` event loop hosting `app` in a full-screen `RuneView`.
    ///
    /// Starts `embed::prewarm()` before `BoxedApp::new` (`init`) and `UIApplicationMain` unless
    /// opted out via `CpuFirst::Only` / `RUNE_CPU_FIRST=only` or a caller-supplied `App::with_gpu`.
    pub(crate) fn run(app: crate::platform::target_hooks::ErasedIosApp) -> Result<(), String> {
        if !NSThread::is_main_thread() {
            return Err("rune: iOS apps must call rune::run / App::run on the main thread".into());
        }
        let env_cpu_first = crate::env::var("RUNE_CPU_FIRST");
        if super::should_auto_prewarm(
            app.cpu_first,
            env_cpu_first.as_deref(),
            app.has_gpu,
        ) {
            crate::platform::embed::prewarm_with_features(app.compositor_features);
        }
        crate::open_url::incoming::prepare();
        crate::app::remote_notification::prepare();
        let mut incoming = None;
        let prepared = app.prepare(&mut |sinks| {
            incoming = Some(crate::open_url::incoming::listen_mobile(sinks));
        });
        let boxed = MainThreadApp(BoxedApp::new(prepared, incoming.unwrap_or_default()));
        *crate::sync::lock_unpoisoned(&PENDING_APP) = Some(boxed);
        // Force class + protocol registration before UIKit looks up delegate classes by name.
        let _app_cls = app_delegate_objc_class();
        let _scene_cls = rune_scene_delegate_class();
        let delegate_name = NSString::from_str("RuneIosAppDelegate");
        // SAFETY: called on the main thread with null principal class (default `UIApplication`) and
        // our registered `RuneIosAppDelegate` class name.
        let status =
            unsafe { UIApplicationMain(0, ptr::null_mut(), ptr::null(), delegate_name.as_objc_ptr()) };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("UIApplicationMain exited with status {status}"))
        }
    }
}

#[cfg(target_os = "ios")]
pub use native::{app_delegate_class, scene_delegate_class};
#[cfg(target_os = "ios")]
pub(crate) use native::run;
