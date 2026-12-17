//! macOS Apple Event handlers for get-URL and open-documents deliveries.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::mem;

use rune_objc::foundation::{NSNotificationCenter, NSThread, NSURL};
use rune_objc::{
    AnyObject, Class, Imp, NSString, Sel, autoreleasepool, class, msg_send, register_once, sel,
};

/// `'GURL'`: `kInternetEventClass` and `kAEGetURL`.
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
/// `'aevt'`: `kCoreEventClass`.
const CORE_EVENT: u32 = u32::from_be_bytes(*b"aevt");
/// `'odoc'`: `kAEOpenDocuments`.
const OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
/// `'----'`: `keyDirectObject`, the event's direct parameter.
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");
/// `'list'`: `typeAEList`, an Apple Event descriptor list.
const TYPE_AE_LIST: u32 = u32::from_be_bytes(*b"list");
/// File descriptor types valid in an open-documents event (`typeFileURL`, `typeBookmarkData`,
/// `typeAlias`, `typeFSRef`, `typeFSS`). Checking the type before `fileURLValue` avoids
/// Apple Event Manager's legacy HFS-path coercion turning arbitrary `typeUnicodeText` strings
/// into bogus root-relative file URLs.
const TYPE_FILE_URL: u32 = u32::from_be_bytes(*b"furl");
const TYPE_BOOKMARK_DATA: u32 = u32::from_be_bytes(*b"bmrk");
const TYPE_ALIAS: u32 = u32::from_be_bytes(*b"alis");
const TYPE_FS_REF: u32 = u32::from_be_bytes(*b"fsrf");
const TYPE_FSS: u32 = u32::from_be_bytes(*b"fss ");
/// Posted by AppKit after installing its default core Apple Event handlers and before
/// dispatching queued launch Apple Events.
const WILL_FINISH_LAUNCHING: &str = "NSApplicationWillFinishLaunchingNotification";

static FILES_INSTALLED: AtomicBool = AtomicBool::new(false);

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn AEGetEventHandler(class: u32, id: u32, handler: *mut *const c_void, refcon: *mut *mut c_void, system: u8) -> i16;
}

/// The URL string of a get-URL event.
#[doc(hidden)] pub fn url_of(event: &AnyObject) -> Option<String> {
    // SAFETY: `event` is an NSAppleEventDescriptor; both messages are nil-safe and return
    // an autoreleased object or nil, released with the pool.
    autoreleasepool(|| unsafe {
        let param: *mut AnyObject = msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT];
        let string: *const AnyObject = msg_send![param.as_ref()?, stringValue];
        (!string.is_null()).then(|| NSString::read_ptr(string))
    })
}

/// Extracts one file path from an `NSAppleEventDescriptor`, coercing `typeFileURL`,
/// `typeAlias`, `typeFSRef` and `typeBookmarkData` via `fileURLValue`. Skips non-file URLs.
fn path_of_descriptor(desc: &AnyObject) -> Option<PathBuf> {
    // SAFETY: `desc` is an NSAppleEventDescriptor; `descriptorType` returns its OSType.
    let desc_type: u32 = unsafe { msg_send![desc, descriptorType] };
    if !matches!(desc_type, TYPE_FILE_URL | TYPE_BOOKMARK_DATA | TYPE_ALIAS | TYPE_FS_REF | TYPE_FSS) {
        return None;
    }
    // SAFETY: `desc` is an NSAppleEventDescriptor; `fileURLValue` returns an autoreleased
    // `NSURL` or nil valid for the caller's autorelease pool.
    let url: &NSURL = unsafe {
        let ptr: *mut NSURL = msg_send![desc, fileURLValue];
        ptr.as_ref()?
    };
    if !url.is_file_url() { return None; }
    let resolved;
    let url = if url.is_file_reference_url() {
        resolved = url.file_path_url()?;
        &*resolved
    } else {
        url
    };
    let path = url.path()?.to_string_utf8();
    (!path.is_empty()).then(|| PathBuf::from(path))
}

/// The file paths of an open-documents (`'aevt'`/`'odoc'`) Apple Event.
#[doc(hidden)] pub fn files_of(event: &AnyObject) -> Vec<PathBuf> {
    // SAFETY: `event` is an NSAppleEventDescriptor; every message is nil-safe and returns
    // autoreleased objects released with the pool.
    autoreleasepool(|| unsafe {
        let param: *mut AnyObject = msg_send![event, paramDescriptorForKeyword: DIRECT_OBJECT];
        let Some(param) = param.as_ref() else { return Vec::new() };
        let desc_type: u32 = msg_send![param, descriptorType];
        if desc_type == TYPE_AE_LIST {
            let count: isize = msg_send![param, numberOfItems];
            if count <= 0 { return Vec::new(); }
            let mut out = Vec::with_capacity((count as usize).min(1024));
            // Apple Event descriptor lists are 1-indexed.
            for index in 1..=count {
                let item: *mut AnyObject = msg_send![param, descriptorAtIndex: index];
                if let Some(path) = item.as_ref().and_then(path_of_descriptor) {
                    out.push(path);
                }
            }
            out
        } else {
            path_of_descriptor(param).into_iter().collect()
        }
    })
}

unsafe extern "C-unwind" fn get_url(
    _: *mut AnyObject,
    _: Sel,
    event: *mut AnyObject,
    _reply: *mut AnyObject,
) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit passes the event, or nil.
        if let Some(url) = unsafe { event.as_ref() }.and_then(url_of) { super::INBOX.receive(url); }
    }));
    if caught.is_err() { eprintln!("rune: open-url handler panicked"); }
}

unsafe extern "C-unwind" fn open_documents(
    _: *mut AnyObject,
    _: Sel,
    event: *mut AnyObject,
    _reply: *mut AnyObject,
) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit passes the event, or nil.
        let files = unsafe { event.as_ref() }.map(files_of).unwrap_or_default();
        if !files.is_empty() { super::FILES_INBOX.receive(files); }
    }));
    if caught.is_err() { eprintln!("rune: open-files handler panicked"); }
}

unsafe extern "C-unwind" fn will_finish_launching(
    _: *mut AnyObject,
    _: Sel,
    _notification: *mut AnyObject,
) {
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // AppKit installs its own default core Apple Event handlers (`'aevt'`/`'odoc'`)
        // during `finishLaunching` right before posting this notification and dispatching
        // queued launch events; re-install Rune's handler while active so launch files arrive.
        if FILES_INSTALLED.load(Ordering::Acquire) {
            let _ = install_files_event_handler();
        }
    }));
    if caught.is_err() { eprintln!("rune: open-files launch observer panicked"); }
}

#[doc(hidden)] pub fn handled_elsewhere() -> bool {
    let (mut handler, mut refcon) = (std::ptr::null(), std::ptr::null_mut());
    // SAFETY: reads the installed handler into the two out-pointers; 0 is noErr.
    unsafe { AEGetEventHandler(GET_URL, GET_URL, &mut handler, &mut refcon, 0) == 0 }
}

#[doc(hidden)] pub fn files_handled_elsewhere() -> bool {
    let (mut handler, mut refcon) = (std::ptr::null(), std::ptr::null_mut());
    // SAFETY: reads the installed handler into the two out-pointers; 0 is noErr.
    unsafe { AEGetEventHandler(CORE_EVENT, OPEN_DOCUMENTS, &mut handler, &mut refcon, 0) == 0 }
}

#[derive(Copy, Clone)]
struct SendPtr(*mut AnyObject);

// SAFETY: The singleton handler instances have no mutable ivars and are kept alive for the process.
unsafe impl Send for SendPtr {}
// SAFETY: Handlers are only ever messaged on the main thread via Foundation dispatch.
unsafe impl Sync for SendPtr {}

/// Rune's handler object, made once and never released (the event manager doesn't retain it).
fn handler() -> Option<*mut AnyObject> {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    static HANDLER: OnceLock<SendPtr> = OnceLock::new();
    let made = HANDLER.get_or_init(|| {
        let cls = register_once(&CLS, class!(NSObject), c"RuneOpenUrlHandler", |builder| {
            // SAFETY: `get_url` matches `void (*)(id, SEL, id, id)`.
            let imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                    Imp,
                >(get_url)
            };
            // SAFETY: the function matches `handleGetURLEvent:withReplyEvent:` (two objects, void).
            unsafe {
                let _ = builder.add_method(sel!(handleGetURLEvent:withReplyEvent:), imp, c"v@:@@");
            }
        });
        // SAFETY: `new` on an NSObject subclass; the +1 reference is kept for the process.
        SendPtr(unsafe { msg_send![cls, new] })
    }).0;
    (!made.is_null()).then_some(made)
}

/// Rune's open-documents handler object, made once and never released (the event manager
/// doesn't retain it).
fn files_handler() -> Option<*mut AnyObject> {
    static CLS: OnceLock<&'static Class> = OnceLock::new();
    static HANDLER: OnceLock<SendPtr> = OnceLock::new();
    let made = HANDLER.get_or_init(|| {
        let cls = register_once(&CLS, class!(NSObject), c"RuneOpenFilesHandler", |builder| {
            // SAFETY: `open_documents` matches `void (*)(id, SEL, id, id)`.
            let open_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject),
                    Imp,
                >(open_documents)
            };
            // SAFETY: `will_finish_launching` matches `void (*)(id, SEL, id)`.
            let launch_imp = unsafe {
                mem::transmute::<
                    unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject),
                    Imp,
                >(will_finish_launching)
            };
            // SAFETY: the functions match `handleOpenDocuments:withReplyEvent:` (two objects,
            // void) and `willFinishLaunching:` (one object, void).
            unsafe {
                let _ = builder.add_method(sel!(handleOpenDocuments:withReplyEvent:), open_imp, c"v@:@@");
                let _ = builder.add_method(sel!(willFinishLaunching:), launch_imp, c"v@:@");
            }
        });
        // SAFETY: `new` on an NSObject subclass; the +1 reference is kept for the process.
        SendPtr(unsafe { msg_send![cls, new] })
    }).0;
    (!made.is_null()).then_some(made)
}

fn manager() -> *mut AnyObject {
    // SAFETY: a class method returning the process's shared manager.
    unsafe { msg_send![class!(NSAppleEventManager), sharedAppleEventManager] }
}

/// Makes Rune's object the handler of get-URL Apple events. Main thread only.
#[doc(hidden)] pub fn install() -> bool {
    if !NSThread::is_main_thread() { return false; }
    let Some(handler) = handler() else { return false };
    // SAFETY: Foundation calls on the main thread, with the handler alive for the process.
    autoreleasepool(|| unsafe {
        let Some(manager) = manager().as_ref() else { return false };
        let _: () = msg_send![manager, setEventHandler: handler, andSelector: sel!(handleGetURLEvent:withReplyEvent:),
            forEventClass: GET_URL, andEventID: GET_URL];
        true
    })
}

#[doc(hidden)] pub fn remove() {
    if !NSThread::is_main_thread() { return; }
    // SAFETY: Foundation calls on the main thread.
    autoreleasepool(|| unsafe {
        if let Some(manager) = manager().as_ref() {
            let _: () = msg_send![manager, removeEventHandlerForEventClass: GET_URL, andEventID: GET_URL];
        }
    })
}

fn install_files_event_handler() -> bool {
    if !NSThread::is_main_thread() { return false; }
    let Some(handler) = files_handler() else { return false };
    // SAFETY: Foundation calls on the main thread, with the handler alive for the process.
    autoreleasepool(|| unsafe {
        let Some(manager) = manager().as_ref() else { return false };
        let _: () = msg_send![manager, setEventHandler: handler, andSelector: sel!(handleOpenDocuments:withReplyEvent:),
            forEventClass: CORE_EVENT, andEventID: OPEN_DOCUMENTS];
        true
    })
}

/// Makes Rune's object the handler of open-documents Apple events, and re-applies it on
/// `NSApplicationWillFinishLaunchingNotification` after AppKit installs its default core
/// event handlers. Main thread only.
#[doc(hidden)] pub fn files_install() -> bool {
    if !install_files_event_handler() { return false; }
    let Some(handler) = files_handler() else { return false };
    FILES_INSTALLED.store(true, Ordering::Release);
    autoreleasepool(|| {
        let center = NSNotificationCenter::default_center();
        let name = NSString::from_str(WILL_FINISH_LAUNCHING);
        // SAFETY: `handler` is the process-lifetime `RuneOpenFilesHandler` implementing
        // `willFinishLaunching:`; remove any prior observer before adding it.
        unsafe {
            let handler_ref = &*handler;
            center.remove_observer_name_object(handler_ref, Some(&name), None);
            center.add_observer_selector(handler_ref, sel!(willFinishLaunching:), Some(&name), None);
        }
    });
    true
}

#[doc(hidden)] pub fn files_remove() {
    if !NSThread::is_main_thread() { return; }
    FILES_INSTALLED.store(false, Ordering::Release);
    autoreleasepool(|| {
        if let Some(handler) = files_handler() {
            let center = NSNotificationCenter::default_center();
            let name = NSString::from_str(WILL_FINISH_LAUNCHING);
            // SAFETY: `handler` is the process-lifetime `RuneOpenFilesHandler` instance.
            center.remove_observer_name_object(unsafe { &*handler }, Some(&name), None);
        }
        // SAFETY: Foundation calls on the main thread.
        unsafe {
            if let Some(manager) = manager().as_ref() {
                let _: () = msg_send![manager, removeEventHandlerForEventClass: CORE_EVENT, andEventID: OPEN_DOCUMENTS];
            }
        }
    });
}
