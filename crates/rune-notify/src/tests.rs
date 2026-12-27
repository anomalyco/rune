#![allow(unsafe_code)]

use super::*;
use std::sync::{Arc, Mutex};

/// The handler is process-wide, so tests that install one take turns and leave none behind.
pub(super) fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn clear() {
    *handler().lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Not on Linux, where a desktop's notification server would take the post.
#[cfg(not(target_os = "linux"))]
#[test]
fn a_bare_test_binary_cannot_post() {
    // Not a .app bundle, so it never reaches UNUserNotificationCenter (which would throw).
    assert!(!available());
    assert!(!post(&Notification::new("n-1", "Response ready").body("Fix the build")));
    remove(&["n-1"]);
}

/// A handler that panics is logged and the click dropped: it must not unwind through the
/// platform callback (`extern "C-unwind"` on macOS, `extern "system"` on Windows) that delivered it.
#[test]
fn a_panicking_handler_does_not_unwind_out_of_deliver() {
    let _exclusive = exclusive();
    on_click(|_| panic!("a handler's panic must not reach the platform callback"));
    deliver(Click { id: "n-1".into(), info: Vec::new() });
    clear();
}

/// A handler that reaches for the same state it is called under would self-deadlock if `deliver`
/// kept the lock: it installs a replacement, which then takes the next click.
#[test]
fn a_handler_that_installs_another_completes_and_installs_it() {
    let _exclusive = exclusive();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    on_click(move |_| {
        // A `Fn`, so each call hands the new handler its own handle.
        let sink = sink.clone();
        on_click(move |c| sink.lock().unwrap_or_else(|e| e.into_inner()).push(c.id));
    });
    // A hang is the failure mode, so the click runs on a thread the test can time out on.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        deliver(Click { id: "n-1".into(), info: Vec::new() });
        tx.send(()).ok();
    });
    assert!(rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(), "deliver deadlocked on the handler lock");

    deliver(Click { id: "n-2".into(), info: Vec::new() });
    assert_eq!(*seen.lock().unwrap_or_else(|e| e.into_inner()), ["n-2".to_owned()]);
    clear();
}

#[test]
fn click_reads_user_info() {
    let click = Click { id: "n-1".into(), info: vec![("session".into(), "ses_1".into())] };
    assert_eq!(click.get("session"), Some("ses_1"));
    assert_eq!(click.get("server"), None);
}

#[test]
fn notification_sound_defaults_false_and_can_opt_in() {
    let silent = Notification::new("n-1", "Quiet");
    assert!(!silent.sound);
    let loud = silent.clone().sound(true);
    assert!(loud.sound);
    assert!(!loud.sound(false).sound);
}

#[test]
fn permission_is_allowed_covers_allowed_and_provisional() {
    assert!(Permission::Allowed.is_allowed());
    assert!(Permission::Provisional.is_allowed());
    assert!(!Permission::NotDetermined.is_allowed());
    assert!(!Permission::Denied.is_allowed());
    assert!(!Permission::Unavailable.is_allowed());
}

#[test]
fn permission_options_default_silent_const_and_toggleable() {
    const DEFAULT_NEW: PermissionOptions = PermissionOptions::new();
    const WITH_SOUND: PermissionOptions = PermissionOptions::new().sound(true);
    const SILENCED: PermissionOptions = WITH_SOUND.sound(false);

    assert_eq!(DEFAULT_NEW, PermissionOptions::default());
    assert!(!DEFAULT_NEW.has_sound());
    assert!(WITH_SOUND.has_sound());
    assert!(!SILENCED.has_sound());
    assert_eq!(SILENCED, DEFAULT_NEW);
    assert_ne!(WITH_SOUND, DEFAULT_NEW);
}

#[test]
fn un_authorization_status_maps_to_permission() {
    assert_eq!(permission_from_un_authorization_status(0), Permission::NotDetermined);
    assert_eq!(permission_from_un_authorization_status(1), Permission::Denied);
    assert_eq!(permission_from_un_authorization_status(2), Permission::Allowed);
    assert_eq!(permission_from_un_authorization_status(3), Permission::Provisional);
    assert_eq!(permission_from_un_authorization_status(4), Permission::Allowed);
    assert_eq!(permission_from_un_authorization_status(-1), Permission::Unavailable);
    assert_eq!(permission_from_un_authorization_status(99), Permission::Unavailable);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unavailable_process_reports_unavailable_permission() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (tx, rx) = std::sync::mpsc::channel();
    permission(move |p| {
        tx.send(p).ok();
    });
    assert_eq!(rx.recv(), Ok(Permission::Unavailable));

    let (tx, rx) = std::sync::mpsc::channel();
    request_permission(move |p| {
        tx.send(p).ok();
    });
    assert_eq!(rx.recv(), Ok(Permission::Unavailable));

    let (tx, rx) = std::sync::mpsc::channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = calls.clone();
    request_permission_with_options(PermissionOptions::new().sound(true), move |p| {
        calls_cb.fetch_add(1, Ordering::SeqCst);
        tx.send(p).ok();
    });
    assert_eq!(rx.recv(), Ok(Permission::Unavailable));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_toast_xml_honors_sound_option() {
    let silent_xml = windows::xml(&Notification::new("n-1", "Quiet").body("Body"), None);
    assert!(silent_xml.contains("<audio silent=\"true\"/>"));
    let sound_xml = windows::xml(&Notification::new("n-2", "Loud").body("Body").sound(true), None);
    assert!(!sound_xml.contains("<audio silent=\"true\"/>"));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_toast_xml_strips_illegal_xml_1_0_chars() {
    let note = Notification::new("n-xml", "Title\u{FFFE}\x00\tOK\r\n")
        .body("Body\u{FFFF}\x0B\x0C\x1F\u{FFFD}&<>")
        .action("act\u{FFFE}", "Open\u{FFFF}\x07")
        .reply("rep\u{FFFE}", "Hint\u{FFFF}\x01", "Send\x08");
    let xml = windows::xml(&note, None);
    assert!(!xml.contains('\u{FFFE}'));
    assert!(!xml.contains('\u{FFFF}'));
    assert!(!xml.contains('\0'));
    assert!(!xml.contains('\x0B'));
    assert!(!xml.contains('\x0C'));
    assert!(!xml.contains('\x1F'));
    assert!(!xml.contains('\x07'));
    assert!(!xml.contains('\x01'));
    assert!(!xml.contains('\x08'));
    assert!(xml.contains("<text>Title\tOK\r\n</text>"));
    assert!(xml.contains("<text>Body\u{FFFD}&amp;&lt;&gt;</text>"));
    assert!(xml.contains("content=\"Open\""));
    assert!(xml.contains("placeHolderContent=\"Hint\""));
    assert!(xml.contains("content=\"Send\""));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_toast_xml_with_images_emits_escaped_avatar_and_hero() {
    let note = Notification::new("n-img", "Alice").body("Sent a photo");
    let xml = windows::xml_with_images(
        &note,
        None,
        Some("file:///C:/Users/A & B/\"av\"<1>.png"),
        Some("file:///C:/Users/A & B/pic'2'>.jpg"),
    );
    assert!(xml.contains(
        "<image placement=\"appLogoOverride\" hint-crop=\"circle\" src=\"file:///C:/Users/A &amp; B/&quot;av&quot;&lt;1&gt;.png\"/>"
    ));
    assert!(xml.contains(
        "<image placement=\"hero\" src=\"file:///C:/Users/A &amp; B/pic&apos;2&apos;&gt;.jpg\"/>"
    ));
}

#[cfg(target_os = "windows")]
#[test]
fn windows_set_click_retention_clamps_and_restores_default() {
    let _exclusive = exclusive();
    assert_eq!(set_click_retention(0), 1);
    assert_eq!(set_click_retention(128), 128);
    assert_eq!(set_click_retention(usize::MAX), MAX_CLICK_RETENTION);
    assert_eq!(set_click_retention(DEFAULT_CLICK_RETENTION), DEFAULT_CLICK_RETENTION);
}

#[cfg(not(target_os = "windows"))]
#[test]
fn non_windows_set_click_retention_is_noop() {
    assert_eq!(set_click_retention(128), 0);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_notification_setting_maps_to_permission() {
    use windows::NotificationSetting;
    assert_eq!(windows::permission_from_setting(NotificationSetting::ENABLED), Permission::Allowed);
    assert_eq!(windows::permission_from_setting(NotificationSetting::DISABLED_FOR_APPLICATION), Permission::Denied);
    assert_eq!(windows::permission_from_setting(NotificationSetting::DISABLED_FOR_USER), Permission::Denied);
    assert_eq!(windows::permission_from_setting(NotificationSetting::DISABLED_BY_GROUP_POLICY), Permission::Denied);
    assert_eq!(windows::permission_from_setting(NotificationSetting::DISABLED_BY_MANIFEST), Permission::Denied);
    assert_eq!(windows::permission_from_setting(NotificationSetting(99)), Permission::Unavailable);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_setting_error_maps_error_not_found_to_allowed() {
    use rune_core::com::HResult;
    use rune_win32::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NOT_FOUND};

    assert_eq!(
        windows::permission_from_setting_error(HResult::from_win32(ERROR_NOT_FOUND)),
        Permission::Allowed
    );
    assert_eq!(
        windows::permission_from_setting_error(HResult::from_win32(ERROR_FILE_NOT_FOUND)),
        Permission::Unavailable
    );
    assert_eq!(windows::permission_from_setting_error(HResult::E_ACCESSDENIED), Permission::Unavailable);
    assert_eq!(windows::permission_from_setting_error(HResult::E_FAIL), Permission::Unavailable);
}

#[cfg(target_os = "windows")]
#[test]
fn windows_enter_winrt_apartment_balances_fresh_mta_and_sta_threads() {
    use std::ptr;
    use rune_win32::Win32::Foundation::{S_FALSE, S_OK};
    use rune_win32::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
    };

    // 1. Fresh worker thread: enters MTA and tears it down cleanly on drop.
    std::thread::spawn(|| {
        let guard = windows::enter_winrt_apartment().expect("fresh thread enters WinRT MTA");
        assert!(guard.needs_uninit());
        drop(guard);
        // SAFETY: dedicated thread whose MTA guard already dropped; verified STA init is balanced
        // immediately below.
        unsafe {
            assert_eq!(
                CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32),
                S_OK,
                "dropping guard on a fresh thread must balance RoUninitialize"
            );
            CoUninitialize();
        }
    })
    .join()
    .expect("fresh thread panicked");

    // 2. Already-MTA thread: S_FALSE is balanced without tearing down or leaking the outer MTA.
    std::thread::spawn(|| {
        // SAFETY: dedicated thread with no prior COM init; every successful call is balanced below.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32), S_OK);
        }
        {
            let guard = windows::enter_winrt_apartment().expect("MTA thread increments refcount");
            assert!(guard.needs_uninit());
        }
        // SAFETY: verifies the outer MTA reference remains alive (S_FALSE) and no extra ref leaked.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32), S_FALSE);
            CoUninitialize();
            CoUninitialize();
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_OK);
            CoUninitialize();
        }
    })
    .join()
    .expect("MTA thread panicked");

    // 3. Already-STA thread: RPC_E_CHANGED_MODE reuses STA without calling RoUninitialize.
    std::thread::spawn(|| {
        // SAFETY: dedicated thread with no prior COM init; every successful call is balanced below.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_OK);
        }
        {
            let guard = windows::enter_winrt_apartment().expect("STA thread reuses existing apartment");
            assert!(!guard.needs_uninit());
        }
        // SAFETY: verifies STA was neither uninitialized nor leaked on RPC_E_CHANGED_MODE.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_FALSE);
            CoUninitialize();
            CoUninitialize();
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32), S_OK);
            CoUninitialize();
        }
    })
    .join()
    .expect("STA thread panicked");
}

#[cfg(target_os = "windows")]
#[test]
fn windows_mta_worker_isolates_caller_sta_and_uninitialized_threads() {
    use std::ptr;
    use rune_win32::Win32::Foundation::{S_FALSE, S_OK};
    use rune_win32::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize,
    };

    // 1. Fresh uninitialized thread (like startup before WebView2/wry OLE/STA init):
    let worker_tid_1 = std::thread::spawn(|| {
        let caller_tid = std::thread::current().id();
        let worker_tid = windows::run_in_winrt_mta(move || {
            let tid = std::thread::current().id();
            assert_ne!(tid, caller_tid, "WinRT work must run on the dedicated MTA worker");
            // SAFETY: verifies the dedicated worker thread already belongs to the MTA (`S_FALSE`)
            // and immediately balances the temporary reference.
            unsafe {
                assert_eq!(
                    CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32),
                    S_FALSE,
                    "dedicated WinRT worker thread must hold a live MTA apartment"
                );
                CoUninitialize();
            }
            tid
        })
        .expect("WinRT MTA worker must execute task");

        // SAFETY: dedicated fresh caller thread whose apartment must remain untouched so
        // STA/OLE consumers can initialize STA cleanly (`S_OK`).
        unsafe {
            assert_eq!(
                CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32),
                S_OK,
                "caller thread must not have been forced into MTA"
            );
            CoUninitialize();
        }
        worker_tid
    })
    .join()
    .expect("fresh caller thread panicked");

    // 2. Already-STA thread (like an active UI thread): WinRT work runs on the same persistent
    // MTA worker thread without perturbing or uninitializing the caller's STA apartment.
    let worker_tid_2 = std::thread::spawn(|| {
        let caller_tid = std::thread::current().id();
        // SAFETY: dedicated thread with no prior COM init; balanced below.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_OK);
        }
        let worker_tid = windows::run_in_winrt_mta(move || {
            let tid = std::thread::current().id();
            assert_ne!(tid, caller_tid);
            tid
        })
        .expect("WinRT MTA worker must execute task from STA caller");

        // SAFETY: verifies the caller's STA apartment is still active (`S_FALSE`) and has no
        // leaked reference after balancing both STA refs.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_FALSE);
            CoUninitialize();
            CoUninitialize();
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_MULTITHREADED as u32), S_OK);
            CoUninitialize();
        }
        worker_tid
    })
    .join()
    .expect("STA caller thread panicked");

    assert_eq!(
        worker_tid_1, worker_tid_2,
        "all WinRT calls must share the single persistent MTA worker thread"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_mta_worker_keeps_retained_winrt_toast_objects_valid_across_calls() {
    use rune_core::com::{ComPtr, ComResult};
    use std::ptr;
    use windows::IToastNotification;
    use rune_win32::Win32::Foundation::{S_FALSE, S_OK};
    use rune_win32::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize,
    };

    let (toast, token) = std::thread::spawn(|| {
        windows::run_in_winrt_mta(|| -> ComResult<(ComPtr<IToastNotification>, i64)> {
            let doc = windows::new_xml_document()?;
            windows::load_xml(
                &doc,
                "<toast><visual><binding template=\"ToastGeneric\"><text>Hello</text></binding></visual></toast>",
            )?;
            let toast = windows::create_toast_notification(&doc)?;
            windows::set_toast_tag(&toast, "retained-tag")?;
            windows::set_toast_group(&toast, "rune")?;
            let token = windows::on_toast_activated(&toast, move |_args| Ok(()))?;
            Ok((toast, token))
        })
        .expect("WinRT MTA worker must execute")
        .expect("creating WinRT ToastNotification inside persistent MTA must succeed")
    })
    .join()
    .expect("producer thread panicked");

    std::thread::spawn(move || {
        // SAFETY: dedicated thread entering STA; balanced below.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_OK);
        }
        let (tag, group) = windows::run_in_winrt_mta(move || -> ComResult<(String, String)> {
            let tag = windows::toast_tag(&toast)?;
            let group = windows::toast_group(&toast)?;
            windows::remove_toast_activated(&toast, token)?;
            drop(toast);
            Ok((tag, group))
        })
        .expect("WinRT MTA worker must execute")
        .expect("retained ToastNotification must remain valid across calls");
        assert_eq!(tag, "retained-tag");
        assert_eq!(group, "rune");

        // SAFETY: verifies STA remains active (`S_FALSE`) and balances both refs cleanly.
        unsafe {
            assert_eq!(CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32), S_FALSE);
            CoUninitialize();
            CoUninitialize();
        }
    })
    .join()
    .expect("consumer STA thread panicked");
}

#[cfg(target_os = "macos")]
#[test]
fn macos_auth_options_include_sound_only_when_requested() {
    const UN_AUTH_BADGE: usize = 1 << 0;
    const UN_AUTH_SOUND: usize = 1 << 1;
    const UN_AUTH_ALERT: usize = 1 << 2;
    assert_eq!(mac::auth_options(false), UN_AUTH_BADGE | UN_AUTH_ALERT);
    assert_eq!(mac::auth_options(true), UN_AUTH_BADGE | UN_AUTH_ALERT | UN_AUTH_SOUND);
}

/// The delegate's click method, called the way UNUserNotificationCenter calls it, with a stand-in
/// response that answers `notification`, `request`, `content`, `identifier` and `userInfo`.
#[cfg(target_os = "macos")]
#[test]
fn a_click_reaches_the_handler_and_completes() {
    let _exclusive = exclusive();
    use rune_objc::{AnyObject, ClassBuilder, Imp, RcBlock, Sel, autoreleasepool, class, lookup_class, msg_send, sel};
    type GetterImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;

    unsafe extern "C-unwind" fn this(this: *mut AnyObject, _: Sel) -> *mut AnyObject {
        this
    }
    unsafe extern "C-unwind" fn identifier(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `did_receive`'s autorelease pool, so `mac::ns` returns an autoreleased `NSString`.
        unsafe { mac::ns("n-7") }
    }
    unsafe extern "C-unwind" fn user_info(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `did_receive`'s autorelease pool, so `mac::dictionary` returns an autoreleased `NSDictionary`.
        unsafe { mac::dictionary(&[("session".into(), "ses_7".into()), ("server".into(), "http://127.0.0.1:4096".into())]) }
    }
    unsafe extern "C-unwind" fn action_identifier(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `did_receive`'s autorelease pool, so `mac::ns` returns an autoreleased `NSString`.
        unsafe { mac::ns("com.apple.UNNotificationDefaultActionIdentifier") }
    }

    let fake = lookup_class(c"RuneMacFakeResponse").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacFakeResponse").unwrap();
        // SAFETY: each function matches the Objective-C ABI for a zero-argument getter returning an object pointer.
        unsafe {
            b.add_method(sel!(notification), std::mem::transmute::<GetterImp, Imp>(this), c"@@:");
            b.add_method(sel!(request), std::mem::transmute::<GetterImp, Imp>(this), c"@@:");
            b.add_method(sel!(content), std::mem::transmute::<GetterImp, Imp>(this), c"@@:");
            b.add_method(sel!(identifier), std::mem::transmute::<GetterImp, Imp>(identifier), c"@@:");
            b.add_method(sel!(userInfo), std::mem::transmute::<GetterImp, Imp>(user_info), c"@@:");
            b.add_method(sel!(actionIdentifier), std::mem::transmute::<GetterImp, Imp>(action_identifier), c"@@:");
        }
        b.register()
    });

    let got = Arc::new(Mutex::new(Vec::new()));
    let sink = got.clone();
    on_click(move |c| sink.lock().unwrap().push(c));
    let completed = Arc::new(Mutex::new(false));
    let flag = completed.clone();
    let done = RcBlock::new(move || *flag.lock().unwrap() = true);
    // SAFETY: `fake` and `delegate_class()` are registered `NSObject` subclasses; `response`,
    // `delegate`, and `done` match the delegate selector inside this autorelease pool.
    autoreleasepool(|| unsafe {
        let response: *mut AnyObject = msg_send![fake, new];
        let delegate: *mut AnyObject = msg_send![mac::delegate_class(), new];
        let center: *mut AnyObject = std::ptr::null_mut();
        let _: () = msg_send![
            delegate,
            userNotificationCenter: center,
            didReceiveNotificationResponse: response,
            withCompletionHandler: done.as_ptr()
        ];
    });
    clear();

    let got = got.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, "n-7");
    assert_eq!(got[0].get("session"), Some("ses_7"));
    assert_eq!(got[0].info.len(), 2);
    assert!(*completed.lock().unwrap(), "the completion handler runs");
}

/// Authorization requests include both alert and badge (so macOS does not hide the Dock badge set
/// via `NSDockTile.badgeLabel`) and omit sound. Uses a stand-in center object so the test never
/// touches `UNUserNotificationCenter` or asks the user for permission.
#[cfg(target_os = "macos")]
#[test]
fn authorization_requests_alert_and_badge_without_sound() {
    use rune_objc::{AnyObject, BOOL, Block, ClassBuilder, Imp, NO, RcBlock, Sel, autoreleasepool, class, lookup_class, msg_send, sel};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    type AuthImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, usize, &Block<dyn Fn(BOOL, *mut AnyObject)>);

    static SEEN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C-unwind" fn request_auth(
        _this: *mut AnyObject,
        _cmd: Sel,
        options: usize,
        done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
    ) {
        SEEN.store(options, Ordering::SeqCst);
        done.call((NO, std::ptr::null_mut()));
    }

    let fake = lookup_class(c"RuneMacFakeCenter").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacFakeCenter").unwrap();
        // SAFETY: `request_auth` matches the Objective-C ABI for
        // `requestAuthorizationWithOptions:completionHandler:`.
        unsafe {
            b.add_method(
                sel!(requestAuthorizationWithOptions:completionHandler:),
                std::mem::transmute::<AuthImp, Imp>(request_auth),
                c"v@:Q@?",
            );
        }
        b.register()
    });

    SEEN.store(0, Ordering::SeqCst);
    let completed = Arc::new(AtomicBool::new(false));
    let flag = completed.clone();
    let done = RcBlock::new(move |_granted: BOOL, _error: *mut AnyObject| {
        flag.store(true, Ordering::SeqCst);
    });
    // SAFETY: `fake` is a registered `NSObject` subclass implementing the selector; `&done` is a
    // valid ObjC completion block invoked synchronously inside this autorelease pool.
    autoreleasepool(|| unsafe {
        let center: *mut AnyObject = msg_send![fake, new];
        mac::request_authorization(center, &done);
    });

    const UN_AUTH_BADGE: usize = 1 << 0;
    const UN_AUTH_SOUND: usize = 1 << 1;
    const UN_AUTH_ALERT: usize = 1 << 2;
    let options = SEEN.load(Ordering::SeqCst);
    assert!(completed.load(Ordering::SeqCst), "the completion handler runs");
    assert_ne!(options & UN_AUTH_BADGE, 0, "must request UNAuthorizationOptionBadge so Dock badges stay visible");
    assert_ne!(options & UN_AUTH_ALERT, 0, "must request UNAuthorizationOptionAlert for banners");
    assert_eq!(options & UN_AUTH_SOUND, 0, "must stay silent and omit UNAuthorizationOptionSound");
    assert_eq!(options, UN_AUTH_BADGE | UN_AUTH_ALERT);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_permission_reads_authorization_status_from_center() {
    use rune_objc::{AnyObject, Block, ClassBuilder, Imp, Retained, Sel, autoreleasepool, class, lookup_class, msg_send, sel};
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    type StatusImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> isize;
    type SettingsImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, &Block<dyn Fn(*mut AnyObject)>);

    static STATUS: AtomicIsize = AtomicIsize::new(0);
    static PASS_NULL: AtomicBool = AtomicBool::new(false);

    unsafe extern "C-unwind" fn authorization_status(_this: *mut AnyObject, _cmd: Sel) -> isize {
        STATUS.load(Ordering::SeqCst)
    }

    let _ = lookup_class(c"RuneMacFakeNotificationSettings").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacFakeNotificationSettings").unwrap();
        // SAFETY: `authorization_status` matches `- (UNAuthorizationStatus)authorizationStatus`.
        unsafe {
            b.add_method(sel!(authorizationStatus), std::mem::transmute::<StatusImp, Imp>(authorization_status), c"q@:");
        }
        b.register()
    });

    unsafe extern "C-unwind" fn get_settings(_this: *mut AnyObject, _cmd: Sel, done: &Block<dyn Fn(*mut AnyObject)>) {
        if PASS_NULL.load(Ordering::SeqCst) {
            done.call((std::ptr::null_mut(),));
            return;
        }
        let cls = lookup_class(c"RuneMacFakeNotificationSettings").unwrap();
        // SAFETY: `cls` is a registered `NSObject` subclass; `new` returns a `+1` retained object.
        let settings = unsafe {
            let raw: *mut AnyObject = msg_send![cls, new];
            Retained::from_retained(raw)
        }
        .unwrap();
        done.call((settings.as_ptr(),));
    }

    let center_cls = lookup_class(c"RuneMacFakeSettingsCenter").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacFakeSettingsCenter").unwrap();
        // SAFETY: `get_settings` matches `getNotificationSettingsWithCompletionHandler:`.
        unsafe {
            b.add_method(
                sel!(getNotificationSettingsWithCompletionHandler:),
                std::mem::transmute::<SettingsImp, Imp>(get_settings),
                c"v@:@?",
            );
        }
        b.register()
    });

    let cases = [
        (0, false, Permission::NotDetermined),
        (1, false, Permission::Denied),
        (2, false, Permission::Allowed),
        (3, false, Permission::Provisional),
        (4, false, Permission::Allowed),
        (0, true, Permission::Unavailable),
    ];
    for (raw, pass_null, expected) in cases {
        STATUS.store(raw, Ordering::SeqCst);
        PASS_NULL.store(pass_null, Ordering::SeqCst);
        let (tx, rx) = std::sync::mpsc::channel();
        // SAFETY: `center_cls` is a registered `NSObject` subclass implementing
        // `getNotificationSettingsWithCompletionHandler:`.
        autoreleasepool(|| unsafe {
            let raw: *mut AnyObject = msg_send![center_cls, new];
            let center = Retained::from_retained(raw).unwrap();
            mac::permission_on(center.as_ptr(), move |p| {
                tx.send(p).ok();
            });
        });
        assert_eq!(rx.recv(), Ok(expected));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_request_permission_requests_alert_and_badge_and_maps_result() {
    use rune_objc::{AnyObject, BOOL, Block, ClassBuilder, Imp, NO, Retained, Sel, YES, autoreleasepool, class, lookup_class, msg_send, sel};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    type AuthImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, usize, &Block<dyn Fn(BOOL, *mut AnyObject)>);

    static SEEN_OPTIONS: AtomicUsize = AtomicUsize::new(0);
    static GRANT: AtomicBool = AtomicBool::new(false);

    unsafe extern "C-unwind" fn request_auth(
        _this: *mut AnyObject,
        _cmd: Sel,
        options: usize,
        done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
    ) {
        SEEN_OPTIONS.store(options, Ordering::SeqCst);
        let granted = if GRANT.load(Ordering::SeqCst) { YES } else { NO };
        done.call((granted, std::ptr::null_mut()));
    }

    let center_cls = lookup_class(c"RuneMacFakeRequestPermCenter").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacFakeRequestPermCenter").unwrap();
        // SAFETY: `request_auth` matches `requestAuthorizationWithOptions:completionHandler:`.
        unsafe {
            b.add_method(
                sel!(requestAuthorizationWithOptions:completionHandler:),
                std::mem::transmute::<AuthImp, Imp>(request_auth),
                c"v@:Q@?",
            );
        }
        b.register()
    });

    let cases = [
        (PermissionOptions::new(), (1usize << 0) | (1usize << 2)),
        (PermissionOptions::new().sound(true), (1usize << 0) | (1usize << 1) | (1usize << 2)),
    ];
    for (opts, expected_options) in cases {
        for (grant, expected) in [(true, Permission::Allowed), (false, Permission::Denied)] {
            SEEN_OPTIONS.store(0, Ordering::SeqCst);
            GRANT.store(grant, Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            // SAFETY: `center_cls` is a registered `NSObject` subclass implementing
            // `requestAuthorizationWithOptions:completionHandler:`.
            autoreleasepool(|| unsafe {
                let raw: *mut AnyObject = msg_send![center_cls, new];
                let center = Retained::from_retained(raw).unwrap();
                mac::request_permission_on(center.as_ptr(), opts, move |p| {
                    tx.send(p).ok();
                });
            });
            assert_eq!(rx.recv(), Ok(expected));
            assert_eq!(SEEN_OPTIONS.load(Ordering::SeqCst), expected_options);
            assert_eq!(SEEN_OPTIONS.load(Ordering::SeqCst), mac::auth_options(opts.has_sound()));
        }
    }
}

#[test]
fn pending_generations_remove_cancels_inflight_post() {
    let mut pending = dispatch::PendingGenerations::default();
    let seq_a = pending.post("notif-a");
    let seq_b = pending.post("notif-b");
    assert!(pending.is_current("notif-a", seq_a));
    assert!(pending.is_current("notif-b", seq_b));

    pending.remove("notif-a");
    assert!(!pending.is_current("notif-a", seq_a));
    assert!(!pending.complete("notif-a", seq_a));
    assert!(pending.is_current("notif-b", seq_b));
    assert!(pending.complete("notif-b", seq_b));
    assert_eq!(pending.len(), 0);
}

#[test]
fn pending_generations_newer_post_supersedes_earlier_for_same_id() {
    let mut pending = dispatch::PendingGenerations::default();
    let seq1 = pending.post("notif-1");
    let seq2 = pending.post("notif-1");
    assert_ne!(seq1, seq2);
    assert!(!pending.is_current("notif-1", seq1));
    assert!(pending.is_current("notif-1", seq2));

    // Stale callback #1 is rejected without disturbing #2.
    assert!(!pending.complete("notif-1", seq1));
    assert!(pending.is_current("notif-1", seq2));
    // Newer callback #2 is admitted once and then cleared.
    assert!(pending.complete("notif-1", seq2));
    assert!(!pending.is_current("notif-1", seq2));
    assert!(!pending.complete("notif-1", seq2));
    assert_eq!(pending.len(), 0);
}

#[test]
fn pending_generations_post_after_remove_allows_new_while_old_stays_cancelled() {
    let mut pending = dispatch::PendingGenerations::default();
    let seq1 = pending.post("notif-repost");
    pending.remove("notif-repost");
    let seq3 = pending.post("notif-repost");

    assert_ne!(seq1, seq3);
    assert!(!pending.is_current("notif-repost", seq1));
    assert!(!pending.complete("notif-repost", seq1));
    assert!(pending.is_current("notif-repost", seq3));
    assert!(pending.complete("notif-repost", seq3));
    assert_eq!(pending.len(), 0);
}

#[test]
fn pending_generations_stays_bounded_under_many_unique_and_repeated_ids() {
    let mut pending = dispatch::PendingGenerations::default();
    let total = dispatch::PENDING_GENERATIONS_MAX * 8;
    let mut seqs = Vec::with_capacity(total);
    for i in 0..total {
        let id = format!("unique-{i}");
        let seq = pending.post(&id);
        seqs.push((id, seq));
        assert!(pending.len() <= dispatch::PENDING_GENERATIONS_MAX);
    }
    assert_eq!(pending.len(), dispatch::PENDING_GENERATIONS_MAX);

    let evicted = total - dispatch::PENDING_GENERATIONS_MAX;
    for (id, seq) in &seqs[..evicted] {
        assert!(!pending.is_current(id, *seq), "evicted generation {id} must not be current");
    }
    for (id, seq) in &seqs[evicted..] {
        assert!(pending.is_current(id, *seq), "recent generation {id} must stay current");
    }

    // Repeated posts for a single ID never grow the tracker past one entry.
    let mut single = dispatch::PendingGenerations::new(4);
    let mut last = 0;
    for _ in 0..2048 {
        last = single.post("same-id");
        assert_eq!(single.len(), 1);
    }
    assert!(single.is_current("same-id", last));
    assert!(single.complete("same-id", last));
    assert_eq!(single.len(), 0);
}

#[test]
fn notification_group_and_urgency_defaults_and_builder_methods() {
    let default_note = Notification::new("n-1", "Hello");
    assert_eq!(default_note.group, None);
    assert_eq!(default_note.urgency, Urgency::Normal);

    let grouped = default_note
        .clone()
        .group("channel:builds")
        .urgency(Urgency::TimeSensitive);
    assert_eq!(grouped.group.as_deref(), Some("channel:builds"));
    assert_eq!(grouped.urgency, Urgency::TimeSensitive);

    // Passing an empty group string clears the group.
    let cleared = grouped.group("").urgency(Urgency::Low);
    assert_eq!(cleared.group, None);
    assert_eq!(cleared.urgency, Urgency::Low);

    let critical = Notification::new("n-2", "Outage").urgency(Urgency::Critical);
    assert_eq!(critical.urgency, Urgency::Critical);
}

#[cfg(any(target_os = "ios", target_os = "macos", test))]
#[test]
fn apple_interruption_level_maps_all_urgency_variants() {
    assert_eq!(model::un_interruption_level(Urgency::Low), 0);
    assert_eq!(model::un_interruption_level(Urgency::Normal), 1);
    assert_eq!(model::un_interruption_level(Urgency::TimeSensitive), 2);
    assert_eq!(model::un_interruption_level(Urgency::Critical), 3);
}

#[cfg(not(target_os = "linux"))]
#[test]
fn unavailable_process_returns_empty_delivered_and_ignores_remove_group() {
    let (tx, rx) = std::sync::mpsc::channel();
    delivered(move |list| {
        tx.send(list).ok();
    });
    assert_eq!(rx.recv(), Ok(Vec::new()));
    remove_group("chat-1");
    remove_group("");
}

#[test]
fn click_from_url_with_scheme_validates_before_adoption() {
    // Works cross-platform before any `register`/`adopt` call seeds `SCHEME`.
    let click = click_from_url_with_scheme(
        "opencode://notification/run-1?session=ses_1&server=sidecar",
        "opencode",
    )
    .expect("valid protocol link");
    assert_eq!(click.id, "run-1");
    assert_eq!(click.get("session"), Some("ses_1"));
    assert_eq!(click.get("server"), Some("sidecar"));

    let mixed = click_from_url_with_scheme("OpenCode://Notification/run-2/?k=v", "OPENCODE")
        .expect("mixed-case scheme/host and single trailing slash");
    assert_eq!(mixed.id, "run-2");
    assert_eq!(mixed.get("k"), Some("v"));

    let encoded = click_from_url_with_scheme("opencode://notification/run%201%3A2", "opencode")
        .expect("percent-encoded non-separator id");
    assert_eq!(encoded.id, "run 1:2");

    for bad_scheme in [
        "",
        "   ",
        " opencode",
        "opencode ",
        "open code",
        "open\tcode",
        "a",
        "1bad",
    ] {
        assert!(
            click_from_url_with_scheme("opencode://notification/1", bad_scheme).is_none(),
            "must reject invalid scheme {bad_scheme:?}"
        );
    }
    for disallowed in [
        "http",
        "https",
        "HTTPS",
        "file",
        "javascript",
        "data",
        "mailto",
    ] {
        let url = format!("{disallowed}://notification/1");
        assert!(
            click_from_url_with_scheme(&url, "opencode").is_none(),
            "must reject {url} against opencode"
        );
        assert!(
            click_from_url_with_scheme(&url, disallowed).is_none(),
            "must reject disallowed scheme {disallowed}"
        );
    }
    for bad_url in [
        "evil://notification/1",
        "opencode://other/1",
        "opencode://notification",
        "opencode://notification/",
        "opencode://notification/?k=v",
        "opencode://notification/a/b",
        "opencode://notification//1",
        "opencode://notification/1//",
        "opencode://notification/.",
        "opencode://notification/..",
        "opencode://notification/%2e%2e",
        "opencode://notification/a%2fb",
        "opencode://notification/a%2Fb",
        "opencode://notification/a\\b",
        "opencode://notification/a%5cb",
        "opencode://notification/1#frag",
        "opencode://notification/1?k=v#frag",
        "opencode://notification/1\0",
        "opencode://notification/1%00",
        "opencode://notification/1%0a",
    ] {
        assert!(
            click_from_url_with_scheme(bad_url, "opencode").is_none(),
            "must reject {bad_url:?}"
        );
    }

    #[cfg(not(target_os = "windows"))]
    assert!(click_from_url("opencode://notification/1").is_none());
}

#[cfg(target_os = "windows")]
#[test]
fn windows_register_and_adopt_reject_disallowed_activation_schemes() {
    assert_eq!(windows::valid_scheme("OpenCode").as_deref(), Ok("opencode"));
    for blocked in ["https", "HTTPS", "http", "file", "javascript", "mailto"] {
        assert!(
            windows::valid_scheme(blocked).is_err(),
            "valid_scheme must reject {blocked:?}"
        );
        let identity = Identity::new("com.example.app", "Example").activation(blocked);
        assert!(
            register(&identity).is_err(),
            "register must reject disallowed scheme {blocked:?}"
        );
        assert!(
            adopt(&identity).is_err(),
            "adopt must reject disallowed scheme {blocked:?}"
        );
    }
}
