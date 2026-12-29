use super::*;
use std::mem::transmute;
use std::sync::atomic::{AtomicBool, Ordering};

type ObjHandlerImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, &Block<dyn Fn(*mut AnyObject)>);
type AuthHandlerImp =
    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, usize, &Block<dyn Fn(BOOL, *mut AnyObject)>);
type ObjArgImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject);
type ObjGetterImp = unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject;

unsafe extern "C" {
    fn dispatch_release(object: *mut std::ffi::c_void);
}

struct TestQueue(CenterQueue);

impl TestQueue {
    fn new(label: &std::ffi::CStr) -> Self {
        // SAFETY: `label` is a valid NUL-terminated C string and null selects a serial queue.
        let raw = unsafe { dispatch_queue_create(label.as_ptr(), std::ptr::null()) };
        assert!(!raw.is_null(), "dispatch_queue_create returned null");
        Self(CenterQueue(raw))
    }

    fn flush(&self) {
        let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
        enqueue_on(self.0, move || {
            tx.send(()).ok();
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("serial notification queue must drain");
    }
}

impl Drop for TestQueue {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            // SAFETY: `self.0.0` owns one retain count from `dispatch_queue_create`; tests flush
            // all work before dropping so no new `enqueue_on` runs after release.
            unsafe { dispatch_release(self.0.0) };
        }
    }
}

unsafe fn new_obj(cls: &'static Class) -> Retained<AnyObject> {
    // SAFETY: caller guarantees `cls` is a registered Objective-C class responding to `+new`.
    let raw: *mut AnyObject = unsafe { msg_send![cls, new] };
    // SAFETY: `+new` returns an owned `+1` instance.
    unsafe { Retained::from_retained(raw) }.expect("Objective-C +new returned NULL")
}

unsafe fn first_id(array: *mut AnyObject) -> String {
    // SAFETY: caller passes a non-empty `NSArray<NSString *>` inside an autorelease pool.
    unsafe {
        let obj: *mut AnyObject = msg_send![array, objectAtIndex: 0usize];
        string(obj).unwrap_or_default()
    }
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

    static PANIC_ADD_RAN: AtomicBool = AtomicBool::new(false);
    unsafe fn panic_add(_: &Notification) {
        PANIC_ADD_RAN.store(true, Ordering::SeqCst);
        panic!("post add callback panic");
    }
    UNWOUND.store(false, Ordering::SeqCst);
    PANIC_ADD_RAN.store(false, Ordering::SeqCst);
    let q = TestQueue::new(c"dev.rune.notify.test.panic");
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        enqueue_post_on(
            q.0,
            Notification::new("n-panic", "Title"),
            move || Some(new_obj(cls)),
            panic_add,
        );
    }
    // First flush drains the auth request (which synchronously enqueues `add`); second drains `add`
    // and proves the queue keeps serving work after `panic_add` is caught.
    q.flush();
    q.flush();
    assert!(PANIC_ADD_RAN.load(Ordering::SeqCst), "panic_add must have executed on the queue");
    assert!(
        !UNWOUND.load(Ordering::SeqCst),
        "post completion block unwound across ObjC FFI boundary"
    );
}

#[test]
fn post_skips_add_when_cancelled_or_superseded_before_auth_completes() {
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

    let q = TestQueue::new(c"dev.rune.notify.test.race");

    MODE.store(MODE_DELIVER, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        enqueue_post_on(q.0, Notification::new("n-race", "Deliver"), move || Some(new_obj(cls)), record_add);
    }
    q.flush();
    q.flush();
    assert!(ADD_CALLED.load(Ordering::SeqCst), "uncancelled post must invoke add");

    MODE.store(MODE_CANCEL, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        enqueue_post_on(q.0, Notification::new("n-race", "Cancelled"), move || Some(new_obj(cls)), record_add);
    }
    q.flush();
    q.flush();
    assert!(!ADD_CALLED.load(Ordering::SeqCst), "cancelled post must not invoke add");

    MODE.store(MODE_SUPERSEDE, Ordering::SeqCst);
    ADD_CALLED.store(false, Ordering::SeqCst);
    // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
    unsafe {
        enqueue_post_on(q.0, Notification::new("n-race", "Superseded"), move || Some(new_obj(cls)), record_add);
    }
    q.flush();
    q.flush();
    assert!(!ADD_CALLED.load(Ordering::SeqCst), "superseded post must not invoke add");
    pending_posts().lock().unwrap_or_else(|e| e.into_inner()).remove("n-race");
}

#[test]
fn enqueue_post_and_remove_serialize_on_queue() {
    use std::sync::mpsc::{self, Receiver, SyncSender};
    use std::time::Duration;

    static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    static ADD_ENTERED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
    static REMOVE_QUEUED_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);
    static AUTH_STARTED_TX: Mutex<Option<SyncSender<()>>> = Mutex::new(None);
    static AUTH_GATE_RX: Mutex<Option<Receiver<()>>> = Mutex::new(None);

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
        if let Some(rx) = take(&AUTH_GATE_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("remove must be enqueued before auth finishes"); }
        done.call((YES, std::ptr::null_mut()));
    }
    unsafe extern "C-unwind" fn remove_pending_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        record("remove_pending");
    }
    unsafe extern "C-unwind" fn remove_delivered_serialize(_: *mut AnyObject, _: Sel, _: *mut AnyObject) {
        record("remove_delivered");
    }
    unsafe fn slow_add(_: &Notification) {
        record("add_enter");
        if let Some(tx) = take(&ADD_ENTERED_TX) { tx.send(()).expect("signal add_fn entered"); }
        if let Some(rx) = take(&REMOVE_QUEUED_RX) { rx.recv_timeout(Duration::from_secs(5)).expect("enqueue_remove_on must return without waiting on add_fn"); }
        record("add_exit");
    }
    fn run_post(q: CenterQueue, cls: &'static Class, id: &str, title: &str) {
        // SAFETY: `cls` implements `requestAuthorizationWithOptions:completionHandler:`.
        unsafe {
            enqueue_post_on(q, Notification::new(id, title), move || Some(new_obj(cls)), slow_add);
        }
    }
    fn run_remove(q: CenterQueue, cls: &'static Class, id: &str) {
        // SAFETY: `cls` implements both remove selectors.
        unsafe {
            enqueue_remove_on(Some(q), &[id], move || Some(new_obj(cls)));
        }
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

    let q = TestQueue::new(c"dev.rune.notify.test.serialize");

    // Case 1: `enqueue_remove_on` called while `add_fn` is running returns immediately (no lock
    // held across `add_fn`) and its center removal executes strictly AFTER `add_fn` finishes.
    EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let (add_entered_tx, add_entered_rx) = mpsc::sync_channel::<()>(1);
    let (remove_queued_tx, remove_queued_rx) = mpsc::sync_channel::<()>(1);
    set(&ADD_ENTERED_TX, Some(add_entered_tx));
    set(&REMOVE_QUEUED_RX, Some(remove_queued_rx));
    set(&AUTH_STARTED_TX, None);
    set(&AUTH_GATE_RX, None);

    run_post(q.0, cls, "n-serialize-race", "In-progress");
    add_entered_rx.recv_timeout(Duration::from_secs(5)).expect("post must enter add_fn");
    run_remove(q.0, cls, "n-serialize-race");
    remove_queued_tx.send(()).expect("release add_fn after enqueue_remove_on returned");
    q.flush();
    assert_eq!(
        std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
        ["add_enter", "add_exit", "remove_pending", "remove_delivered"],
        "remove must linearize strictly after an in-progress add_fn finishes"
    );

    // Case 2: `enqueue_remove_on` arrives while authorization is in flight; `add_fn` is skipped.
    let (auth_started_tx, auth_started_rx) = mpsc::sync_channel::<()>(1);
    let (auth_gate_tx, auth_gate_rx) = mpsc::sync_channel::<()>(1);
    set(&ADD_ENTERED_TX, None);
    set(&REMOVE_QUEUED_RX, None);
    set(&AUTH_STARTED_TX, Some(auth_started_tx));
    set(&AUTH_GATE_RX, Some(auth_gate_rx));

    run_post(q.0, cls, "n-serialize-cancel", "Cancelled");
    auth_started_rx.recv_timeout(Duration::from_secs(5)).expect("post must start auth");
    run_remove(q.0, cls, "n-serialize-cancel");
    auth_gate_tx.send(()).expect("release auth after enqueue_remove_on returned");
    q.flush();
    q.flush();
    assert_eq!(
        std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
        ["remove_pending", "remove_delivered"],
        "remove during in-flight auth must cancel post before add_fn starts"
    );

    // Case 3: `remove` followed by `post` for the same ID executes `remove` strictly before `add`.
    set(&AUTH_STARTED_TX, None);
    set(&AUTH_GATE_RX, None);
    run_remove(q.0, cls, "n-serialize-repost");
    run_post(q.0, cls, "n-serialize-repost", "Repost");
    q.flush();
    q.flush();
    assert_eq!(
        std::mem::take(&mut *EVENTS.lock().unwrap_or_else(|e| e.into_inner())),
        ["remove_pending", "remove_delivered", "add_enter", "add_exit"],
        "remove before post must finish before the subsequent add runs"
    );
}

#[test]
fn enqueue_remove_runs_off_calling_thread_without_self_deadlock() {
    use std::sync::mpsc::{self, SyncSender};
    use std::thread::ThreadId;
    use std::time::Duration;

    // Models `UNUserNotificationServiceConnection`'s serial queue being held by the calling thread
    // (e.g. the main thread inside `applicationDidFinishLaunching:` on macOS 27.3) while
    // `removePendingNotificationRequestsWithIdentifiers:` synchronously waits on that same queue.
    static SERVICE_LOCK: Mutex<()> = Mutex::new(());
    static ENTERED_TX: Mutex<Option<SyncSender<ThreadId>>> = Mutex::new(None);
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

    unsafe extern "C-unwind" fn remove_pending_sync(_: *mut AnyObject, _: Sel, ids: *mut AnyObject) {
        let tx = ENTERED_TX.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(tx) = tx {
            tx.send(std::thread::current().id()).expect("signal worker entered remove_pending");
        }
        let _guard = SERVICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `ids` is a non-empty `NSArray<NSString *>` inside `enqueue_on`'s autorelease pool.
        let id = unsafe { first_id(ids) };
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(format!("pending:{id}"));
    }
    unsafe extern "C-unwind" fn remove_delivered_sync(_: *mut AnyObject, _: Sel, ids: *mut AnyObject) {
        let _guard = SERVICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `ids` is a non-empty `NSArray<NSString *>` inside `enqueue_on`'s autorelease pool.
        let id = unsafe { first_id(ids) };
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(format!("delivered:{id}"));
    }
    unsafe extern "C-unwind" fn request_auth_ok(_: *mut AnyObject, _: Sel, _: usize, done: &Block<dyn Fn(BOOL, *mut AnyObject)>) {
        done.call((YES, std::ptr::null_mut()));
    }
    unsafe fn record_add(n: &Notification) {
        LOG.lock().unwrap_or_else(|e| e.into_inner()).push(format!("add:{}", n.id));
    }

    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    let cls = *CLASS.get_or_init(|| {
        const NAME: &std::ffi::CStr = c"RuneMacDeadlockCenter";
        if let Some(cls) = lookup_class(NAME) {
            return cls;
        }
        let mut b = ClassBuilder::new(class!(NSObject), NAME).expect("deadlock test center class");
        // SAFETY: all three methods match UNUserNotificationCenter's Objective-C selector ABIs.
        unsafe {
            b.add_method(sel!(removePendingNotificationRequestsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_pending_sync), c"v@:@");
            b.add_method(sel!(removeDeliveredNotificationsWithIdentifiers:), transmute::<ObjArgImp, Imp>(remove_delivered_sync), c"v@:@");
            b.add_method(sel!(requestAuthorizationWithOptions:completionHandler:), transmute::<AuthHandlerImp, Imp>(request_auth_ok), c"v@:Q@?");
        }
        b.register()
    });

    LOG.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let (entered_tx, entered_rx) = mpsc::sync_channel::<ThreadId>(1);
    *ENTERED_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(entered_tx);

    let q = TestQueue::new(c"dev.rune.notify.test.deadlock");
    let caller = std::thread::current().id();
    {
        let _held = SERVICE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: `cls` implements both remove selectors and `requestAuthorizationWithOptions:`.
        unsafe {
            enqueue_remove_on(Some(q.0), &["run-1"], move || Some(new_obj(cls)));
        }
        let worker = entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("remove must run asynchronously on a background thread");
        assert_ne!(worker, caller, "remove must not execute on the calling thread");

        // While the worker is blocked inside `removePending…` waiting on `SERVICE_LOCK`, further
        // `remove` and `post` calls from the caller must not block on `pending_posts` or `q`.
        // SAFETY: `cls` implements both remove selectors and `requestAuthorizationWithOptions:`.
        unsafe {
            enqueue_remove_on(Some(q.0), &["run-2"], move || Some(new_obj(cls)));
            enqueue_post_on(q.0, Notification::new("run-2", "After"), move || Some(new_obj(cls)), record_add);
        }
    }

    q.flush();
    q.flush();
    assert_eq!(
        std::mem::take(&mut *LOG.lock().unwrap_or_else(|e| e.into_inner())),
        ["pending:run-1", "delivered:run-1", "pending:run-2", "delivered:run-2", "add:run-2"],
    );

    // Also verify the shared process-lifetime queue initializes and dispatches off-thread.
    let shared = center_queue().expect("shared center_queue must initialize");
    let (tx, rx) = mpsc::sync_channel::<ThreadId>(1);
    enqueue_on(shared, move || {
        tx.send(std::thread::current().id()).ok();
    });
    let shared_worker = rx.recv_timeout(Duration::from_secs(5)).expect("shared queue must run");
    assert_ne!(shared_worker, caller);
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
