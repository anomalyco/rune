use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;
use std::sync::OnceLock;

use rune_objc::foundation::NSSet;
use rune_objc::{
    AnyObject, CGRect, Class, Retained, Sel, class, ivar_ptr_mut, lookup_class, msg_send,
    msg_send_super, sel,
};

use crate::platform::ios::host::objc::{
    IVARS_SLOT, add_boxed_ivars_slot, add_method, dealloc_boxed_ivars, downcast_ref, is_kind_of,
    lookup_protocol, read_boxed_ivars, read_nsstring_if_kind, rune_subclass,
};
use crate::platform::ios::links;
use crate::platform::ios::machine::Event;
use crate::platform::ios::view::step_view_retained;

use super::super::{should_assign_default_scene_delegate, take_for_scene_connect};
use super::{MainThreadApp, PENDING_APP, attach_root_rune_view, settle_incoming};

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
pub(super) fn scene_configuration_for_session(
    session: *mut AnyObject,
) -> Option<Retained<AnyObject>> {
    if session.is_null() {
        return None;
    }
    // SAFETY: UIKit invokes `application:configurationForConnectingSceneSession:options:`
    // on the main thread with a live `UISceneSession *`.
    unsafe {
        let existing: *mut AnyObject = msg_send![session, configuration];
        let existing_name: *mut AnyObject = if !existing.is_null() {
            let existing_delegate: *const Class = msg_send![existing, delegateClass];
            if !existing_delegate.is_null() {
                return Retained::retain_raw(existing);
            }
            msg_send![existing, name]
        } else {
            ptr::null_mut()
        };

        let role: *mut AnyObject = msg_send![session, role];
        let Some(cfg_cls) = lookup_class(c"UISceneConfiguration") else {
            return Retained::retain_raw(existing);
        };
        let raw_cfg: *mut AnyObject = msg_send![
            cfg_cls,
            configurationWithName: existing_name,
            sessionRole: role
        ];
        let config = Retained::retain_raw(raw_cfg);
        if let Some(ref config) = config {
            let delegate_cls: *const Class = msg_send![&**config, delegateClass];
            let role_str = role.as_ref().and_then(|obj| read_nsstring_if_kind(obj));
            if should_assign_default_scene_delegate(
                !delegate_cls.is_null(),
                role_str.as_deref(),
            ) {
                let _: () = msg_send![
                    &**config,
                    setDelegateClass: ptr::from_ref(rune_scene_delegate_class())
                ];
            }
        }
        config
    }
}

/// Registers `RuneIosSceneDelegate` as an `NSObject` subclass conforming to `UISceneDelegate`
/// and `UIWindowSceneDelegate`.
pub(super) fn rune_scene_delegate_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    rune_subclass(&CLASS, c"RuneIosSceneDelegate", c"NSObject", |builder| {
        add_boxed_ivars_slot(builder);
        // Registering both `UISceneDelegate` and `UIWindowSceneDelegate` before
        // `objc_registerClassPair` satisfies UIKit's `conformsToProtocol:` check on iOS 13..27.
        for proto_name in [c"NSObject", c"UISceneDelegate", c"UIWindowSceneDelegate"] {
            if let Some(proto) = lookup_protocol(proto_name) {
                let _ = builder.add_protocol(proto);
            }
        }
        // SAFETY: method signatures match `UIWindowSceneDelegate`, `UISceneDelegate`, and `NSObject`.
        unsafe {
            add_method!(builder, sel!(init), c"@@:", scene_init => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(window), c"@@:", scene_window => extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject);
            add_method!(builder, sel!(setWindow:), c"v@:@", scene_set_window => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(
                builder,
                sel!(scene:willConnectToSession:options:),
                c"v@:@@@",
                scene_will_connect => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject, *mut AnyObject)
            );
            add_method!(builder, sel!(sceneDidDisconnect:), c"v@:@", scene_did_disconnect => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(sceneDidBecomeActive:), c"v@:@", scene_did_become_active => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(sceneWillResignActive:), c"v@:@", scene_will_resign_active => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(sceneWillEnterForeground:), c"v@:@", scene_will_enter_foreground => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(sceneDidEnterBackground:), c"v@:@", scene_did_enter_background => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject));
            add_method!(builder, sel!(scene:openURLContexts:), c"v@:@@", scene_open_url_contexts => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(builder, sel!(scene:continueUserActivity:), c"v@:@@", scene_continue_user_activity => extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject));
            add_method!(
                builder,
                sel!(dealloc),
                c"v@:",
                dealloc_boxed_ivars::<SceneDelegateIvars> => unsafe extern "C-unwind" fn(*mut AnyObject, Sel)
            );
        }
    })
}

extern "C-unwind" fn scene_init(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `NSObject`'s `init` initializes a freshly allocated `RuneIosSceneDelegate`.
    let this: *mut AnyObject = unsafe { msg_send_super![this, class!(NSObject), init] };
    if this.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `IVARS_SLOT` is declared on `RuneIosSceneDelegate` and freed in `dealloc`.
    if let Some(slot) = unsafe { ivar_ptr_mut::<*mut c_void>(this, IVARS_SLOT) } {
        let boxed = Box::into_raw(Box::new(SceneDelegateIvars::default())).cast::<c_void>();
        // SAFETY: `this` is newly initialized and exclusively owned.
        unsafe { slot.write(boxed) };
    }
    this
}

extern "C-unwind" fn scene_window(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) }) else {
        return ptr::null_mut();
    };
    ivars
        .window
        .borrow()
        .as_ref()
        .map_or(ptr::null_mut(), Retained::as_ptr)
}

extern "C-unwind" fn scene_set_window(this: *mut AnyObject, _cmd: Sel, window: *mut AnyObject) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` and `window` is a valid `UIWindow *` or nil.
    let Some(ivars) = (unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) }) else {
        return;
    };
    // SAFETY: UIKit retains/passes a valid `UIWindow *` or `nil`.
    let retained = unsafe { Retained::retain_raw(window) };
    let clear_view = ivars
        .window
        .borrow()
        .as_ref()
        .is_some_and(|cur| cur.as_ptr() != window);
    let old_view = if clear_view {
        ivars.rune_view.borrow_mut().take()
    } else {
        None
    };
    let old_window = std::mem::replace(&mut *ivars.window.borrow_mut(), retained);
    drop(old_view);
    drop(old_window);
}

extern "C-unwind" fn scene_will_connect(
    this: *mut AnyObject,
    _cmd: Sel,
    scene: *mut AnyObject,
    _session: *mut AnyObject,
    connection_options: *mut AnyObject,
) {
    // SAFETY: UIKit invokes `scene:willConnectToSession:options:` on the main thread.
    let Some(ivars) = (unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) }) else {
        return;
    };
    // SAFETY: UIKit passes live `UIScene *` and `UISceneConnectionOptions *` on the main thread.
    unsafe {
        let is_window_scene = scene.as_ref().is_some_and(|obj| {
            lookup_class(c"UIWindowScene").is_some_and(|ws_cls| is_kind_of(obj, ws_cls))
        });
        let already_has_window = ivars.window.borrow().is_some();
        let took_pending = if let Some(MainThreadApp(app)) =
            take_for_scene_connect(&PENDING_APP, is_window_scene, already_has_window)
        {
            if let Some(window_cls) = lookup_class(c"UIWindow") {
                let window_alloc: *mut AnyObject = msg_send![window_cls, alloc];
                let window_raw: *mut AnyObject =
                    msg_send![window_alloc, initWithWindowScene: scene];
                if let Some(window) = Retained::from_retained(window_raw) {
                    let bounds: CGRect = msg_send![&*window, bounds];
                    if let Some(rune_view) = attach_root_rune_view(&window, app, bounds) {
                        let window_to_show = window.clone();
                        let old_view = ivars.rune_view.borrow_mut().replace(rune_view);
                        let old_window = ivars.window.borrow_mut().replace(window);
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
            let activities: *mut AnyObject = msg_send![connection_options, userActivities];
            if let Some(activities) = activities
                .as_ref()
                .and_then(|o| downcast_ref::<NSSet>(o, class!(NSSet)))
            {
                let all = activities.all_objects();
                for idx in 0..all.count() {
                    if let Some(act) = all.object_at_index(idx) {
                        let _ = links::handle_user_activity(act.as_ptr());
                    }
                }
            }
        }

        if took_pending {
            settle_incoming();
        }
    }
}

extern "C-unwind" fn scene_did_disconnect(this: *mut AnyObject, _cmd: Sel, _scene: *mut AnyObject) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) } {
        let old_view = ivars.rune_view.borrow_mut().take();
        let old_window = ivars.window.borrow_mut().take();
        drop(old_view);
        drop(old_window);
    }
}

extern "C-unwind" fn scene_did_become_active(
    this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) } {
        step_scene_view(ivars, Event::BecomeActive);
    }
}

extern "C-unwind" fn scene_will_resign_active(
    this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) } {
        step_scene_view(ivars, Event::ResignActive);
    }
}

extern "C-unwind" fn scene_will_enter_foreground(
    this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) } {
        step_scene_view(ivars, Event::Foregrounded);
    }
}

extern "C-unwind" fn scene_did_enter_background(
    this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
) {
    // SAFETY: `this` is a live `RuneIosSceneDelegate` on UIKit's main thread.
    if let Some(ivars) = unsafe { read_boxed_ivars::<SceneDelegateIvars>(this) } {
        step_scene_view(ivars, Event::Backgrounded);
    }
}

extern "C-unwind" fn scene_open_url_contexts(
    _this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
    contexts: *mut AnyObject,
) {
    // SAFETY: UIKit delivers a live `NSSet<UIOpenURLContext *> *` on the main thread.
    let _ = unsafe { links::handle_url_contexts(contexts) };
}

extern "C-unwind" fn scene_continue_user_activity(
    _this: *mut AnyObject,
    _cmd: Sel,
    _scene: *mut AnyObject,
    activity: *mut AnyObject,
) {
    // SAFETY: UIKit delivers a live `NSUserActivity *` on the main thread.
    let _ = unsafe { links::handle_user_activity(activity) };
}
