//! macOS CoreSpotlight indexing and `NSApplicationDelegate` `continueUserActivity` hook.
//!
//! `CoreSpotlight.framework` is loaded lazily via `dlopen` on first use so apps that never touch
//! Spotlight pay zero framework-load cost at launch and never require extra linker flags.
//! Opening a Spotlight result arrives via AppKit's
//! `application:continueUserActivity:restorationHandler:`, added once to winit's application
//! delegate class (leaving any app-supplied implementation untouched) and routed into Rune's
//! incoming-open inbox for [`App::on_spotlight_open`](crate::App::on_spotlight_open).

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use block2::RcBlock;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{MainThreadMarker, class, msg_send, sel};
use objc2_app_kit::NSApplication;
use objc2_foundation::{NSArray, NSData, NSError, NSString, NSURL};

use super::queue::{Completion, Op, SerialQueue, Step};
use super::{
    SPOTLIGHT_ACTION_TYPE, SPOTLIGHT_ACTIVITY_ID_KEY, SpotlightError, SpotlightItem,
    effective_domain,
};

const CORESPOTLIGHT_PATH: &CStr =
    c"/System/Library/Frameworks/CoreSpotlight.framework/CoreSpotlight";

pub(super) struct CoreSpotlight {
    index_cls: &'static AnyClass,
    item_cls: &'static AnyClass,
    attr_set_cls: &'static AnyClass,
    action_type: String,
    activity_id_key: String,
}

// SAFETY: Objective-C `AnyClass` pointers live for the duration of the process and are safe to
// share across threads; `String` is `Send + Sync`.
unsafe impl Send for CoreSpotlight {}
// SAFETY: all fields are immutable static class pointers or `String`s.
unsafe impl Sync for CoreSpotlight {}

static CORESPOTLIGHT: OnceLock<Option<CoreSpotlight>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The delegate class Rune added `application:continueUserActivity:restorationHandler:` to.
    static HOOKED: Cell<*const AnyClass> = const { Cell::new(std::ptr::null()) };
}

unsafe extern "C" {
    fn class_addMethod(
        class: *const AnyClass,
        selector: Sel,
        implementation: *const c_void,
        types: *const c_char,
    ) -> Bool;
}

/// Objective-C runtime type encoding for
/// `- (BOOL)application:(NSApplication *)app continueUserActivity:(NSUserActivity *)activity restorationHandler:(void (^)(NSArray *))handler`.
/// `BOOL` is `bool` (`B`) on Apple Silicon and `signed char` (`c`) on Intel.
pub(super) const fn continue_user_activity_type_encoding() -> &'static CStr {
    if cfg!(target_arch = "aarch64") {
        c"B@:@@@?"
    } else {
        c"c@:@@@?"
    }
}

unsafe fn read_nsstring_symbol(handle: *mut c_void, name: &CStr) -> Option<String> {
    // SAFETY: `handle` came from a successful `dlopen`; `name` is a NUL-terminated C string.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: CoreSpotlight exports `CSSearchableItemActionType` and
    // `CSSearchableItemActivityIdentifier` as live `NSString * const` global pointers.
    unsafe {
        let ptr: *const NSString = *(sym as *const *const NSString);
        ptr.as_ref().map(NSString::to_string)
    }
}

fn load() -> Option<&'static CoreSpotlight> {
    CORESPOTLIGHT
        .get_or_init(|| {
            // SAFETY: loading Apple's system CoreSpotlight framework once for the process. The
            // handle is intentionally never `dlclose`d because Objective-C classes stay registered
            // for the process lifetime.
            let handle = unsafe {
                libc::dlopen(CORESPOTLIGHT_PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL)
            };
            if handle.is_null() {
                return None;
            }
            let index_cls = AnyClass::get(c"CSSearchableIndex")?;
            let item_cls = AnyClass::get(c"CSSearchableItem")?;
            let attr_set_cls = AnyClass::get(c"CSSearchableItemAttributeSet")?;
            let (action_type, activity_id_key) = autoreleasepool(|_| {
                // SAFETY: `handle` is the loaded CoreSpotlight framework handle.
                unsafe {
                    (
                        read_nsstring_symbol(handle, c"CSSearchableItemActionType")
                            .unwrap_or_else(|| SPOTLIGHT_ACTION_TYPE.to_owned()),
                        read_nsstring_symbol(handle, c"CSSearchableItemActivityIdentifier")
                            .unwrap_or_else(|| SPOTLIGHT_ACTIVITY_ID_KEY.to_owned()),
                    )
                }
            });
            Some(CoreSpotlight {
                index_cls,
                item_cls,
                attr_set_cls,
                action_type,
                activity_id_key,
            })
        })
        .as_ref()
}

fn default_index(cs: &CoreSpotlight) -> Result<Retained<AnyObject>, SpotlightError> {
    // SAFETY: `+[CSSearchableIndex isIndexingAvailable]` and
    // `+[CSSearchableIndex defaultSearchableIndex]` are documented thread-safe class methods.
    unsafe {
        let available: Bool = msg_send![cs.index_cls, isIndexingAvailable];
        if !available.as_bool() {
            return Err(SpotlightError::Unsupported);
        }
        let index: Option<Retained<AnyObject>> = msg_send![cs.index_cls, defaultSearchableIndex];
        index.ok_or(SpotlightError::Unsupported)
    }
}

pub(super) fn is_available() -> bool {
    let Some(cs) = load() else { return false };
    autoreleasepool(|_| default_index(cs).is_ok())
}

struct SendNsArray(Retained<NSArray<AnyObject>>);

// SAFETY: `NSArray::from_retained_slice` produces an immutable `NSArray` of immutable
// `CSSearchableItem` objects; Objective-C reference counting is atomic and `CSSearchableIndex`
// accepts the array from any queue.
unsafe impl Send for SendNsArray {}

static QUEUE: OnceLock<Arc<SerialQueue<SendNsArray>>> = OnceLock::new();

fn queue() -> &'static Arc<SerialQueue<SendNsArray>> {
    QUEUE.get_or_init(|| SerialQueue::new(dispatch_macos_step))
}

unsafe fn nserror_to_result(error: *mut NSError) -> Result<(), SpotlightError> {
    // SAFETY: CoreSpotlight passes nil on success or a live `NSError *` on failure.
    match unsafe { error.as_ref() } {
        Some(err) => Err(SpotlightError::Failed(err.localizedDescription().to_string())),
        None => Ok(()),
    }
}

fn log_completion(op: &'static str) -> Completion {
    Box::new(move |result| {
        if let Err(err) = result {
            eprintln!("rune: spotlight {op} failed: {err}");
        }
    })
}

fn step_completion_block(
    queue: Arc<SerialQueue<SendNsArray>>,
    step_id: u64,
) -> RcBlock<dyn Fn(*mut NSError)> {
    let fired = AtomicBool::new(false);
    RcBlock::new(move |error: *mut NSError| {
        if fired.swap(true, Ordering::AcqRel) {
            return;
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            autoreleasepool(|_| {
                // SAFETY: CoreSpotlight passes nil on success or a live `NSError *` on failure.
                let outcome = unsafe { nserror_to_result(error) };
                queue.complete(step_id, outcome);
            });
        }));
        if result.is_err() {
            eprintln!("rune: spotlight completion handler panicked");
        }
    })
}

fn dispatch_macos_step(
    queue: &Arc<SerialQueue<SendNsArray>>,
    step_id: u64,
    step: Step<SendNsArray>,
) {
    let Some(cs) = load() else {
        queue.complete(step_id, Err(SpotlightError::Unsupported));
        return;
    };
    let dispatch_res: Result<(), SpotlightError> = autoreleasepool(|_| {
        let index = default_index(cs)?;
        let done = step_completion_block(Arc::clone(queue), step_id);
        match step {
            Step::Index(ns_items) => {
                // SAFETY: `indexSearchableItems:completionHandler:` copies the completion block
                // and runs asynchronously on CoreSpotlight's queue.
                unsafe {
                    let _: () = msg_send![
                        &*index,
                        indexSearchableItems: &*ns_items.0,
                        completionHandler: &*done
                    ];
                }
            }
            Step::DeleteIds(ids) => {
                let ns_ids: Vec<Retained<NSString>> =
                    ids.iter().map(|id| NSString::from_str(id)).collect();
                let array = NSArray::from_retained_slice(&ns_ids);
                // SAFETY: `deleteSearchableItemsWithIdentifiers:completionHandler:` copies the block.
                unsafe {
                    let _: () = msg_send![
                        &*index,
                        deleteSearchableItemsWithIdentifiers: &*array,
                        completionHandler: &*done
                    ];
                }
            }
            Step::DeleteDomain(domain) => {
                let ns_domains = [NSString::from_str(&domain)];
                let array = NSArray::from_retained_slice(&ns_domains);
                // SAFETY: `deleteSearchableItemsWithDomainIdentifiers:completionHandler:` copies the block.
                unsafe {
                    let _: () = msg_send![
                        &*index,
                        deleteSearchableItemsWithDomainIdentifiers: &*array,
                        completionHandler: &*done
                    ];
                }
            }
            Step::DeleteAll => {
                // SAFETY: `deleteAllSearchableItemsWithCompletionHandler:` copies the completion block.
                unsafe {
                    let _: () =
                        msg_send![&*index, deleteAllSearchableItemsWithCompletionHandler: &*done];
                }
            }
        }
        Ok(())
    });
    if let Err(err) = dispatch_res {
        queue.complete(step_id, Err(err));
    }
}

fn file_nsurl(url_or_path: &str) -> Option<Retained<NSURL>> {
    if url_or_path.starts_with("file://") {
        let ns = NSString::from_str(url_or_path);
        let url = NSURL::URLWithString(&ns)?;
        url.isFileURL().then_some(url)
    } else {
        Some(NSURL::fileURLWithPath(&NSString::from_str(url_or_path)))
    }
}

pub(super) unsafe fn build_attribute_set(
    cs: &CoreSpotlight,
    item: &SpotlightItem,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller holds an autoreleasepool and valid CoreSpotlight class pointers.
    unsafe {
        let alloc: Allocated<AnyObject> = msg_send![cs.attr_set_cls, alloc];
        let uti_ns = NSString::from_str(&item.content_type);
        let responds_uttype: Bool =
            msg_send![cs.attr_set_cls, instancesRespondToSelector: sel!(initWithContentType:)];
        let ut_obj: Option<Retained<AnyObject>> = if responds_uttype.as_bool() {
            AnyClass::get(c"UTType")
                .and_then(|ut_cls| msg_send![ut_cls, typeWithIdentifier: &*uti_ns])
        } else {
            None
        };
        let attrs: Option<Retained<AnyObject>> = match ut_obj {
            Some(ut_obj) => msg_send![alloc, initWithContentType: &*ut_obj],
            None => msg_send![alloc, initWithItemContentType: &*uti_ns],
        };
        let attrs = attrs?;
        let title = NSString::from_str(&item.title);
        let _: () = msg_send![&*attrs, setTitle: &*title];
        if let Some(desc) = &item.description {
            let desc = NSString::from_str(desc);
            let _: () = msg_send![&*attrs, setContentDescription: &*desc];
        }
        if !item.keywords.is_empty() {
            let words: Vec<Retained<NSString>> =
                item.keywords.iter().map(|k| NSString::from_str(k)).collect();
            let array = NSArray::from_retained_slice(&words);
            let _: () = msg_send![&*attrs, setKeywords: &*array];
        }
        if let Some(png) = &item.thumbnail_png {
            let data = NSData::with_bytes(png);
            let _: () = msg_send![&*attrs, setThumbnailData: &*data];
        }
        if let Some(url_str) = &item.thumbnail_url
            && let Some(url) = file_nsurl(url_str)
        {
            let _: () = msg_send![&*attrs, setThumbnailURL: &*url];
        }
        Some(attrs)
    }
}

pub(super) unsafe fn build_searchable_item_with_default_domain(
    cs: &CoreSpotlight,
    item: &SpotlightItem,
    default_domain: Option<&str>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller holds an autoreleasepool and valid CoreSpotlight class pointers.
    unsafe {
        let attrs = build_attribute_set(cs, item)?;
        let id = NSString::from_str(&item.id);
        let domain = effective_domain(item, default_domain).map(NSString::from_str);
        let alloc: Allocated<AnyObject> = msg_send![cs.item_cls, alloc];
        let cs_item: Option<Retained<AnyObject>> = msg_send![
            alloc,
            initWithUniqueIdentifier: &*id,
            domainIdentifier: domain.as_deref(),
            attributeSet: &*attrs
        ];
        let cs_item = cs_item?;
        if let Some(secs) = item.expiration_unix_secs {
            let date: Option<Retained<AnyObject>> =
                msg_send![class!(NSDate), dateWithTimeIntervalSince1970: secs as f64];
            if let Some(date) = date {
                let _: () = msg_send![&*cs_item, setExpirationDate: &*date];
            }
        }
        Some(cs_item)
    }
}

#[cfg(test)]
pub(super) unsafe fn build_searchable_item(
    cs: &CoreSpotlight,
    item: &SpotlightItem,
) -> Option<Retained<AnyObject>> {
    // SAFETY: forwards to `build_searchable_item_with_default_domain` with identical invariants.
    unsafe { build_searchable_item_with_default_domain(cs, item, None) }
}

fn build_items_array(
    cs: &CoreSpotlight,
    items: &[SpotlightItem],
    default_domain: Option<&str>,
) -> Result<SendNsArray, SpotlightError> {
    let mut built = Vec::with_capacity(items.len());
    for item in items {
        // SAFETY: caller holds an autoreleasepool with loaded CoreSpotlight classes.
        let cs_item = unsafe { build_searchable_item_with_default_domain(cs, item, default_domain) }
            .ok_or_else(|| {
                SpotlightError::Failed(format!("could not build CSSearchableItem for {:?}", item.id))
            })?;
        built.push(cs_item);
    }
    Ok(SendNsArray(NSArray::from_retained_slice(&built)))
}

pub(super) fn index(items: &[SpotlightItem]) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    let prepared = autoreleasepool(|_| -> Result<Option<SendNsArray>, SpotlightError> {
        default_index(cs)?;
        if items.is_empty() {
            Ok(None)
        } else {
            Ok(Some(build_items_array(cs, items, None)?))
        }
    })?;
    if let Some(ns_items) = prepared {
        queue().enqueue(Op::Index { items: ns_items, on_done: log_completion("index") });
    }
    Ok(())
}

pub(super) fn delete(ids: &[String]) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    autoreleasepool(|_| default_index(cs).map(|_| ()))?;
    if ids.is_empty() {
        return Ok(());
    }
    queue().enqueue(Op::DeleteIds { ids: ids.to_vec(), on_done: log_completion("delete") });
    Ok(())
}

pub(super) fn delete_domain(domain: &str) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    autoreleasepool(|_| default_index(cs).map(|_| ()))?;
    queue().enqueue(Op::DeleteDomain {
        domain: domain.to_owned(),
        on_done: log_completion("delete_domain"),
    });
    Ok(())
}

pub(super) fn delete_all() -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    autoreleasepool(|_| default_index(cs).map(|_| ()))?;
    queue().enqueue(Op::DeleteAll { on_done: log_completion("delete_all") });
    Ok(())
}

pub(super) fn replace_domain(
    domain: String,
    items: &[SpotlightItem],
    on_done: Completion,
) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    let prepared = autoreleasepool(|_| -> Result<Option<SendNsArray>, SpotlightError> {
        default_index(cs)?;
        if items.is_empty() {
            Ok(None)
        } else {
            Ok(Some(build_items_array(cs, items, Some(domain.as_str()))?))
        }
    })?;
    queue().enqueue(Op::ReplaceDomain { domain, items: prepared, on_done });
    Ok(())
}

pub(super) fn is_spotlight_activity_type(activity_type: &str) -> bool {
    if activity_type == SPOTLIGHT_ACTION_TYPE {
        return true;
    }
    CORESPOTLIGHT
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|cs| cs.action_type == activity_type)
}

/// Extracts the CoreSpotlight unique item identifier from an `NSUserActivity`, returning `None`
/// for non-Spotlight activities (such as universal links or Handoff), missing `userInfo`,
/// non-string values, or empty identifiers.
pub(super) fn extract_spotlight_id_from_user_activity(activity: &AnyObject) -> Option<String> {
    autoreleasepool(|_| {
        // SAFETY: `activity` is a live `NSUserActivity`; `activityType` and `userInfo` return
        // Objective-C objects or nil.
        unsafe {
            let activity_type: Option<Retained<NSString>> = msg_send![activity, activityType];
            let activity_type = activity_type?.to_string();
            if !is_spotlight_activity_type(&activity_type) {
                return None;
            }
            let user_info: Option<Retained<AnyObject>> = msg_send![activity, userInfo];
            let user_info = user_info?;
            let primary_key = CORESPOTLIGHT
                .get()
                .and_then(Option::as_ref)
                .map_or(SPOTLIGHT_ACTIVITY_ID_KEY, |cs| cs.activity_id_key.as_str());
            let mut val: *mut AnyObject =
                msg_send![&*user_info, objectForKey: &*NSString::from_str(primary_key)];
            if val.is_null() && primary_key != SPOTLIGHT_ACTIVITY_ID_KEY {
                val = msg_send![
                    &*user_info,
                    objectForKey: &*NSString::from_str(SPOTLIGHT_ACTIVITY_ID_KEY)
                ];
            }
            let val = val.as_ref()?;
            let is_string: Bool = msg_send![val, isKindOfClass: class!(NSString)];
            if !is_string.as_bool() {
                return None;
            }
            let id = (&*(val as *const AnyObject).cast::<NSString>()).to_string();
            (!id.trim().is_empty()).then_some(id)
        }
    })
}

extern "C" fn continue_user_activity(
    _self: *mut AnyObject,
    _cmd: Sel,
    _application: *mut AnyObject,
    user_activity: *mut AnyObject,
    _restoration_handler: *mut AnyObject,
) -> Bool {
    if !ACTIVE.load(Ordering::Acquire) {
        return Bool::NO;
    }
    let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: AppKit passes a live `NSUserActivity` or nil on the main thread.
        let activity = unsafe { user_activity.as_ref() }?;
        let id = extract_spotlight_id_from_user_activity(activity)?;
        Some(crate::open_url::incoming::receive_spotlight_open(id))
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: spotlight continueUserActivity handler panicked");
        Some(false)
    })
    .unwrap_or(false);
    Bool::new(handled)
}

/// Whether the current `NSApplication` delegate already implements
/// `application:continueUserActivity:restorationHandler:` from outside Rune.
pub(crate) fn delegate_handled_elsewhere() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    let selector = sel!(application:continueUserActivity:restorationHandler:);
    // SAFETY: main-thread AppKit delegate query.
    unsafe {
        let delegate: *mut AnyObject = msg_send![&app, delegate];
        let Some(delegate) = delegate.as_ref() else { return false };
        let class = delegate.class();
        if HOOKED.with(|hooked| std::ptr::eq(hooked.get(), class)) {
            return false;
        }
        let responds: Bool = msg_send![delegate, respondsToSelector: selector];
        responds.as_bool()
    }
}

/// Adds `application:continueUserActivity:restorationHandler:` to winit's application delegate
/// class once (when not already implemented) and marks Spotlight routing active. Main thread only.
pub(crate) fn install_delegate() -> bool {
    let Some(mtm) = MainThreadMarker::new() else { return false };
    let app = NSApplication::sharedApplication(mtm);
    let selector = sel!(application:continueUserActivity:restorationHandler:);
    // SAFETY: AppKit calls and ObjC runtime class mutation on the main thread. The added IMP
    // matches AppKit's `application:continueUserActivity:restorationHandler:` ABI.
    unsafe {
        let delegate: *mut AnyObject = msg_send![&app, delegate];
        let Some(delegate) = delegate.as_ref() else { return false };
        let class = delegate.class();
        if !HOOKED.with(|hooked| std::ptr::eq(hooked.get(), class)) {
            let answers: Bool = msg_send![delegate, respondsToSelector: selector];
            if answers.as_bool() {
                return false;
            }
            let types = continue_user_activity_type_encoding();
            let imp = continue_user_activity
                as extern "C" fn(
                    *mut AnyObject,
                    Sel,
                    *mut AnyObject,
                    *mut AnyObject,
                    *mut AnyObject,
                ) -> Bool;
            if !class_addMethod(class, selector, imp as *const c_void, types.as_ptr()).as_bool() {
                eprintln!("rune: could not add continueUserActivity handler to the app delegate");
                return false;
            }
            HOOKED.with(|hooked| hooked.set(class));
            // AppKit caches which optional methods its delegate answers when it is set.
            let _: () = msg_send![&app, setDelegate: delegate];
        }
    }
    ACTIVE.store(true, Ordering::Release);
    true
}

/// Deactivates Rune's `continueUserActivity` routing when no window listens for Spotlight opens.
pub(crate) fn remove_delegate() {
    ACTIVE.store(false, Ordering::Release);
}

#[cfg(test)]
pub(super) fn load_for_test() -> Option<&'static CoreSpotlight> {
    load()
}
