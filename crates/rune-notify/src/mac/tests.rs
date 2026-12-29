use super::*;
use std::mem::transmute;
use std::sync::atomic::{AtomicBool, Ordering};

type ObjHandlerImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, &Block<dyn Fn(*mut AnyObject)>);
type AuthHandlerImp =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, usize, &Block<dyn Fn(BOOL, *mut AnyObject)>);
type ObjArgImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
type ObjGetterImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;

unsafe fn new_obj(cls: &'static Class) -> Retained<AnyObject> {
    // SAFETY: caller guarantees `cls` is a registered Objective-C class responding to `+new`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `+new` returns an owned `+1` instance.
    unsafe { Retained::from_retained(raw) }.expect("Objective-C +new returned NULL")
}

static UNWOUND: AtomicBool = AtomicBool::new(false);

unsafe extern "C-unwind" fn get_settings_catching(_this: *mut AnyObject, _cmd: Sel, done: &Block<dyn Fn(*mut AnyObject)>) {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        done.call((std::ptr::null_mut(),));
    }));
    if res.is_err() {
        UNWOUND.store(true, Ordering::SeqCst);
    }
}

unsafe extern "C-unwind" fn request_auth_catching(
    _this: *mut AnyObject,
    _cmd: Sel,
    _options: usize,
    done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
) {
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        done.call((YES, std::ptr::null_mut()));
    }));
    if res.is_err() {
        UNWOUND.store(true, Ordering::SeqCst);
    }
}

fn panic_center_class() -> &'static Class {
    const NAME: &std::ffi::CStr = c"RuneMacPanicCompletionCenter";
    if let Some(cls) = lookup_class(NAME) {
        return cls;
    }
    let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("panic test center class");
    // SAFETY: both methods match the Objective-C ABI of UNUserNotificationCenter's selectors.
    unsafe {
        b.add_method(
            sel!(getNotificationSettingsWithCompletionHandler:),
            transmute::<ObjHandlerImp, Imp>(get_settings_catching),
            c"v@:@?",
        );
        b.add_method(
            sel!(requestAuthorizationWithOptions:completionHandler:),
            transmute::<AuthHandlerImp, Imp>(request_auth_catching),
            c"v@:Q@?",
        );
    }
    b.register()
}

#[test]
fn panicking_completion_callbacks_do_not_unwind_across_objc_blocks() {
    let cls = panic_center_class();
    UNWOUND.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `getNotificationSettingsWithCompletionHandler:` and invokes the
    // block synchronously inside this autorelease pool.
    autoreleasepool(|| unsafe {
        let center = new_obj(cls);
        permission_on(center.as_ptr(), |_| {
            panic!("permission callback panic");
        });
    });
    assert!(
        !UNWOUND.load(Ordering::SeqCst),
        "permission_on completion block unwound across ObjC FFI boundary"
    );

    for opts in [PermissionOptions::new(), PermissionOptions::new().sound(true)] {
        UNWOUND.store(false, Ordering::SeqCst);
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        autoreleasepool(|| unsafe {
            let center = new_obj(cls);
            request_permission_on(center.as_ptr(), opts, |_| {
                panic!("request_permission callback panic");
            });
        });
        assert!(
            !UNWOUND.load(Ordering::SeqCst),
            "request_permission_on completion block unwound across ObjC FFI boundary"
        );
    }

    unsafe fn panic_add(_: &Notification) {
        panic!("post add callback panic");
    }
    UNWOUND.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(cls);
        post_on(center.as_ptr(), Notification::new("n-panic", "Title"), panic_add);
    });
    assert!(
        !UNWOUND.load(Ordering::SeqCst),
        "post completion block unwound across ObjC FFI boundary"
    );
}

#[test]
fn post_on_skips_add_when_cancelled_or_superseded_before_auth_completes() {
    use std::sync::atomic::AtomicU8;

    const MODE_DELIVER: u8 = 0;
    const MODE_CANCEL: u8 = 1;
    const MODE_SUPERSEDE: u8 = 2;

    static MODE: AtomicU8 = AtomicU8::new(MODE_DELIVER);
    static ADD_CALLED: AtomicBool = AtomicBool::new(false);

    unsafe extern "C-unwind" fn request_auth_race(
        _this: *mut AnyObject,
        _cmd: Sel,
        _options: usize,
        done: &Block<dyn Fn(BOOL, *mut AnyObject)>,
    ) {
        match MODE.load(Ordering::SeqCst) {
            MODE_CANCEL => {
                pending_posts()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove("n-race");
            }
            MODE_SUPERSEDE => {
                let seq = pending_posts()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .post("n-race");
                assert_ne!(seq, 0);
            }
            _ => {}
        }
        done.call((YES, std::ptr::null_mut()));
    }

    unsafe fn record_add(_: &Notification) {
        ADD_CALLED.store(true, Ordering::SeqCst);
    }

    const NAME: &std::ffi::CStr = c"RuneMacRaceCompletionCenter";
    let cls = lookup_class(NAME).unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("race test center class");
        // SAFETY: `request_auth_race` matches `requestAuthorizationWithOptions:completionHandler:`.
        unsafe {
            b.add_method(
                sel!(requestAuthorizationWithOptions:completionHandler:),
                transmute::<AuthHandlerImp, Imp>(request_auth_race),
                c"v@:Q@?",
            );
        }
        b.register()
    });

    MODE.store(MODE_DELIVER, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(cls);
        post_on(center.as_ptr(), Notification::new("n-race", "Deliver"), record_add);
    });
    assert!(ADD_CALLED.load(Ordering::SeqCst), "uncancelled post must invoke add");

    MODE.store(MODE_CANCEL, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(cls);
        post_on(center.as_ptr(), Notification::new("n-race", "Cancelled"), record_add);
    });
    assert!(!ADD_CALLED.load(Ordering::SeqCst), "cancelled post must not invoke add");

    MODE.store(MODE_SUPERSEDE, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(cls);
        post_on(center.as_ptr(), Notification::new("n-race", "Superseded"), record_add);
    });
    assert!(!ADD_CALLED.load(Ordering::SeqCst), "superseded post must not invoke add");
    pending_posts().lock().unwrap_or_else(|e| e.into_inner()).remove("n-race");
}

#[test]
fn post_on_and_remove_on_serialize_under_pending_posts_lock() {
    use std::sync::mpsc::{self, Receiver, SyncSender};
    use std::time::Duration;

    static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    static ADD_ENTERED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
    static REMOVE_STARTING_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    static AUTH_STARTED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
    static AUTH_GATE_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    static REMOVE_ENTERED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
    static HOLD_REMOVE_PENDING: AtomicBool = AtomicBool::new(false);

    fn record(event: &'static str) {
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
    fn take<T>(slot: &Mutex<Option<T>>) -> Option<T> {
        slot.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    fn set<T>(slot: &Mutex<Option<T>>, value: Option<T>) {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = value;
    }
    unsafe extern "C-unwind" fn request_auth_serialize(_: *mut AnyObject, _: Sel, _: usize, done: &Block<dyn Fn(BOOL, *mut AnyObject)>) {
        if let Some(tx) = take(&AUTH_STARTED_TX) { tx.send(()).expect("signal auth started"); }
        if let Some(rx) = take(&AUTH_GATE_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("remove_on must enter center removal"); }
        done.call((YES, std::ptr::null_mut()));
    }
    unsafe extern "C-unwind" fn remove_pending_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        record("remove_pending");
        if let Some(tx) = take(&REMOVE_ENTERED_TX) { tx.send(()).expect("signal remove_pending entered"); }
        if HOLD_REMOVE_PENDING.load(Ordering::SeqCst) { std::thread::sleep(Duration::from_millis(25)); }
    }
    unsafe extern "C-unwind" fn remove_delivered_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        record("remove_delivered");
    }
    unsafe fn slow_add(_: &Notification) {
        record("add_enter");
        if let Some(tx) = take(&ADD_ENTERED_TX) { tx.send(()).expect("signal add_fn entered"); }
        if let Some(rx) = take(&REMOVE_STARTING_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("remover thread must start racing"); }
        std::thread::sleep(Duration::from_millis(25));
        record("add_exit");
    }
    fn run_post(cls: &'static Class, id: &str, title: &str) {
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        autoreleasepool(|| unsafe {
            let c = new_obj(cls);
            post_on(c.as_ptr(), Notification::new(id, title), slow_add);
        });
    }
    fn run_remove(cls: &'static Class, id: &str) {
        // SAFETY: `cls` implements both remove selectors inside this autorelease pool.
        autoreleasepool(|| unsafe {
            let c = new_obj(cls);
            remove_on(c.as_ptr(), &[id]);
        });
    }

    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let cls = *CLASS.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneMacSerializeCenter";
        if let Some(cls) = lookup_class(NAME) {
            return cls;
        }
        let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("serialize test center class");
        // SAFETY: all three methods match UNUserNotificationCenter's Objective-C selector ABIs.
        unsafe {
            b.add_method(sel!(requestAuthorizationWithOptions:completionHandler:), transmute::<AuthHandlerImp, Imp>(request_auth_serialize), c"v@:Q@?");
            b.add_method(sel!(removePendingNotificationRequestsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_pending_serialize), c"v@:@");
            b.add_method(sel!(removeDeliveredNotificationsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_delivered_serialize), c"v@:@");
        }
        b.register()
    });

    // Case 1: `remove_on` races with an in-progress `add_fn`; it must linearize strictly AFTER `add_fn`.
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    HOLD_REMOVE_PENDING.store(false, Ordering::SeqCst);
    let (add_entered_tx, add_entered_rx) = mpsc::sync_channel::<()>(1);
    let (remove_starting_tx, remove_starting_rx) = mpsc::sync_channel::<()>(1);
    set(&ADD_ENTERED_TX, Some(add_entered_tx));
    set(&REMOVE_STARTING_RX, Some(remove_starting_rx));
    set(&AUTH_STARTED_TX, None);
    set(&AUTH_GATE_RX, None);
    set(&REMOVE_ENTERED_TX, None);

    let remover = std::thread::spawn(move || {
        add_entered_rx.recv_timeout(Duration::from_secs(5)).expect("post_on must enter add_fn");
        remove_starting_tx.send(()).expect("signal remover is calling remove_on");
        run_remove(cls, "n-serialize-race");
    });
    run_post(cls, "n-serialize-race", "In-progress");
    remover.join().expect("remover thread must not panic");
    assert_eq!(
        std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
        ["add_enter", "add_exit", "remove_pending", "remove_delivered"],
        "remove_on must linearize strictly after an in-progress add_fn finishes"
    );

    // Case 2: `remove_on` wins `pending_posts` first; `post_on` must wait and cancel before `add_fn`.
    HOLD_REMOVE_PENDING.store(true, Ordering::SeqCst);
    let (auth_started_tx, auth_started_rx) = mpsc::sync_channel::<()>(1);
    let (remove_entered_tx, remove_entered_rx) = mpsc::sync_channel::<()>(1);
    set(&ADD_ENTERED_TX, None);
    set(&REMOVE_STARTING_RX, None);
    set(&AUTH_STARTED_TX, Some(auth_started_tx));
    set(&AUTH_GATE_RX, Some(remove_entered_rx));
    set(&REMOVE_ENTERED_TX, Some(remove_entered_tx));

    let remover = std::thread::spawn(move || {
        auth_started_rx.recv_timeout(Duration::from_secs(5)).expect("post_on must start auth");
        run_remove(cls, "n-serialize-cancel");
    });
    run_post(cls, "n-serialize-cancel", "Cancelled");
    remover.join().expect("remover thread must not panic");
    assert_eq!(
        std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
        ["remove_pending", "remove_delivered"],
        "remove_on winning pending_posts must cancel post_on before add_fn starts"
    );
}

#[test]
fn configure_content_sets_thread_identifier_and_interruption_level() {
    use crate::Urgency;

    let note = Notification::new("n-grp", "Build ready")
        .body("All green")
        .group("repo:rune")
        .urgency(Urgency::TimeSensitive);

    // SAFETY: `UNMutableNotificationContent` is a Foundation/UserNotifications value class that
    // does not require a `.app` bundle; all selectors match its Objective-C properties.
    autoreleasepool(|| unsafe {
        let content = new_obj(class!(UNMutableNotificationContent));
        let ptr = content.as_ptr();
        configure_content(ptr, &note);
        assert_eq!(string(msg_send![ptr, title]).as_deref(), Some("Build ready"));
        assert_eq!(string(msg_send![ptr, body]).as_deref(), Some("All green"));
        assert_eq!(string(msg_send![ptr, threadIdentifier]).as_deref(), Some("repo:rune"));
        let has_level: BOOL = msg_send![ptr, respondsToSelector: sel!(interruptionLevel)];
        if from_objc_bool(has_level) {
            let level: usize = msg_send![ptr, interruptionLevel];
            assert_eq!(level, crate::model::un_interruption_level(Urgency::TimeSensitive));
        }
    });
}

#[test]
fn delivered_on_and_remove_group_on_read_metadata_and_filter_group() {
    use crate::DeliveredNotification;

    static REMOVED: Mutex<Vec<String>> = Mutex::new(Vec::new());

    unsafe extern "C-unwind" fn notif_request(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
        this
    }
    unsafe extern "C-unwind" fn notif_content(this: *mut AnyObject, _cmd: Sel) -> *mut AnyObject {
        this
    }
    unsafe extern "C-unwind" fn item_a_id(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("n-1") }
    }
    unsafe extern "C-unwind" fn item_a_title(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("First") }
    }
    unsafe extern "C-unwind" fn item_a_thread(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("team-a") }
    }
    unsafe extern "C-unwind" fn item_b_id(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("n-2") }
    }
    unsafe extern "C-unwind" fn item_b_title(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("Second") }
    }
    unsafe extern "C-unwind" fn item_b_thread(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        // SAFETY: invoked inside `extract_delivered`'s autorelease pool.
        unsafe { ns("") }
    }

    fn item_class(
        name: &std::ffi::CStr,
        id_fn: ObjGetterImp,
        title_fn: ObjGetterImp,
        thread_fn: ObjGetterImp,
    ) -> &'static Class {
        if let Some(cls) = lookup_class(name) {
            return cls;
        }
        let mut b = ClassBuilder::new(class!(NSObject), name).expect("fake delivered item");
        // SAFETY: zero-arg ObjC getters returning object pointers.
        unsafe {
            b.add_method(sel!(request), transmute::<ObjGetterImp, Imp>(notif_request), c"@@:");
            b.add_method(sel!(content), transmute::<ObjGetterImp, Imp>(notif_content), c"@@:");
            b.add_method(sel!(identifier), transmute::<ObjGetterImp, Imp>(id_fn), c"@@:");
            b.add_method(sel!(title), transmute::<ObjGetterImp, Imp>(title_fn), c"@@:");
            b.add_method(sel!(threadIdentifier), transmute::<ObjGetterImp, Imp>(thread_fn), c"@@:");
        }
        b.register()
    }

    unsafe extern "C-unwind" fn get_delivered(
        _this: *mut AnyObject,
        _cmd: Sel,
        done: &Block<dyn Fn(*mut AnyObject)>,
    ) {
        let cls_a = item_class(c"RuneMacDeliveredItemA", item_a_id, item_a_title, item_a_thread);
        let cls_b = item_class(c"RuneMacDeliveredItemB", item_b_id, item_b_title, item_b_thread);
        // SAFETY: constructs an `NSArray` of two stand-in notifications inside an autorelease pool.
        autoreleasepool(|| unsafe {
            let a = new_obj(cls_a);
            let b = new_obj(cls_b);
            let items = [a.as_ptr(), b.as_ptr()];
            let array: *mut AnyObject =
                msg_send![class!(NSArray), arrayWithObjects: items.as_ptr(), count: items.len()];
            done.call((array,));
        });
    }

    let center_cls = lookup_class(c"RuneMacDeliveredCenter").unwrap_or_else(|| {
        let mut b = ClassBuilder::new(class!(NSObject), c"RuneMacDeliveredCenter")
            .expect("delivered test center");
        // SAFETY: matches `getDeliveredNotificationsWithCompletionHandler:`.
        unsafe {
            b.add_method(
                sel!(getDeliveredNotificationsWithCompletionHandler:),
                transmute::<ObjHandlerImp, Imp>(get_delivered),
                c"v@:@?",
            );
        }
        b.register()
    });

    let (tx, rx) = std::sync::mpsc::channel();
    // SAFETY: `center_cls` implements `getDeliveredNotificationsWithCompletionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(center_cls);
        delivered_on(center.as_ptr(), move |list| {
            tx.send(list).ok();
        });
    });
    assert_eq!(
        rx.recv(),
        Ok(vec![
            DeliveredNotification {
                id: "n-1".into(),
                group: Some("team-a".into()),
                title: "First".into(),
            },
            DeliveredNotification {
                id: "n-2".into(),
                group: None,
                title: "Second".into(),
            },
        ])
    );

    fn record_remove(ids: &[&str]) {
        REMOVED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend(ids.iter().map(|s| (*s).to_owned()));
    }
    REMOVED.lock().unwrap_or_else(|e| e.into_inner()).clear();
    // SAFETY: `center_cls` implements `getDeliveredNotificationsWithCompletionHandler:`.
    autoreleasepool(|| unsafe {
        let center = new_obj(center_cls);
        remove_group_on(center.as_ptr(), "team-a", record_remove);
    });
    assert_eq!(*REMOVED.lock().unwrap_or_else(|e| e.into_inner()), vec!["n-1".to_owned()]);
}

#[test]
fn a_stuck_notification_service_blocks_neither_remove_nor_flush() {
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    static ENTERED_TX: Mutex<Option<Sender<()>>> = Mutex::new(None);
    static REPLY_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);

    fn record(event: &'static str) {
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).push(event);
    }
    // Stands in for the center waiting on a service that answers only once the test lets it.
    unsafe extern "C-unwind" fn remove_pending_stuck(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        let entered = ENTERED_TX.lock().unwrap_or_else(|e| e.into_inner()).take();
        let reply = REPLY_RX.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = entered {
            tx.send(()).ok();
        }
        if let Some(rx) = reply {
            rx.recv_timeout(Duration::from_secs(10)).ok();
        }
        record("remove_pending");
    }
    unsafe extern "C-unwind" fn remove_delivered_stuck(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        record("remove_delivered");
    }
    unsafe fn stuck_center() -> *mut AnyObject {
        const NAME: &std::ffi::CStr = c"RuneMacStuckCenter";
        let cls = lookup_class(NAME).unwrap_or_else(|| {
            let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("stuck test center class");
            // SAFETY: both methods match UNUserNotificationCenter's Objective-C selector ABIs.
            unsafe {
                b.add_method(sel!(removePendingNotificationRequestsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_pending_stuck), c"v@:@");
                b.add_method(sel!(removeDeliveredNotificationsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_delivered_stuck), c"v@:@");
            }
            b.register()
        });
        // SAFETY: `cls` is registered above; the leaked instance outlives the queued job.
        unsafe { msg_send![cls, new] }
    }

    let (entered_tx, entered_rx) = mpsc::channel();
    let (reply_tx, reply_rx) = mpsc::channel();
    *ENTERED_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(entered_tx);
    *REPLY_RX.lock().unwrap_or_else(|e| e.into_inner()) = Some(reply_rx);

    remove_from(stuck_center, &["n-stuck"]);
    entered_rx.recv_timeout(Duration::from_secs(5)).expect("the queued removal must start");
    assert!(
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
        "remove must return while the service is still stuck"
    );

    // Callers never take a lock the stuck removal holds, and later work waits its turn.
    remove_from(stuck_center, &["n-stuck"]);
    queue::run("a test job", || record("later"));
    assert!(!queue::flush(Duration::from_millis(20)), "flush must give up at its timeout");

    reply_tx.send(()).expect("the stuck removal must still be waiting");
    assert!(queue::flush(Duration::from_secs(10)), "flush must see the queue drain");
    assert_eq!(
        *EVENTS.lock().unwrap_or_else(|e| e.into_inner()),
        ["remove_pending", "remove_delivered", "remove_pending", "remove_delivered", "later"]
    );
}
