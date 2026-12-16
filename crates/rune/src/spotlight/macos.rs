//! macOS CoreSpotlight indexing and `NSApplicationDelegate` `continueUserActivity` hook.
//!
//! `CoreSpotlight.framework` is loaded lazily via `dlopen` on first use so apps that never touch
//! Spotlight pay zero framework-load cost at launch and never require extra linker flags.
//! Opening a Spotlight result arrives via AppKit's
//! `application:continueUserActivity:restorationHandler:`, added once to winit's application
//! delegate class (leaving any app-supplied implementation untouched) and routed into Rune's
//! incoming-open inbox for [`App::on_spotlight_open`](crate::App::on_spotlight_open).

#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use rune_objc::foundation::{NSArray, NSData, NSDate, NSError, NSThread, NSURL};
use rune_objc::{
    AnyObject, BOOL, Class, NSString, RcBlock, Retained, autoreleasepool, class, from_objc_bool,
    lookup_class, msg_send, sel,
};

use super::queue::{Completion, Op, SerialQueue, Step};
use super::{
    SPOTLIGHT_ACTION_TYPE, SPOTLIGHT_ACTIVITY_ID_KEY, SpotlightError, SpotlightItem,
    effective_domain,
};

const CORESPOTLIGHT_PATH: &CStr =
    c"/System/Library/Frameworks/CoreSpotlight.framework/CoreSpotlight";

pub(super) struct CoreSpotlight {
    index_cls: &'static Class,
    item_cls: &'static Class,
    attr_set_cls: &'static Class,
    action_type: String,
    activity_id_key: String,
}

static CORESPOTLIGHT: OnceLock<Option<CoreSpotlight>> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);

unsafe fn read_nsstring_symbol(handle: *mut c_void, name: &CStr) -> Option<String> {
    // SAFETY: `handle` came from a successful `dlopen`; `name` is a NUL-terminated C string.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: CoreSpotlight exports `CSSearchableItemActionType` and
    // `CSSearchableItemActivityIdentifier` as live `NSString * const` global pointers.
    unsafe {
        let str_ptr: *const AnyObject = *sym.cast::<*const AnyObject>();
        (!str_ptr.is_null()).then(|| NSString::read_ptr(str_ptr))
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
            let index_cls = lookup_class(c"CSSearchableIndex")?;
            let item_cls = lookup_class(c"CSSearchableItem")?;
            let attr_set_cls = lookup_class(c"CSSearchableItemAttributeSet")?;
            let (action_type, activity_id_key) = autoreleasepool(|| {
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
    // `+[CSSearchableIndex defaultSearchableIndex]` are documented thread-safe class methods;
    // `defaultSearchableIndex` returns a `+0` singleton or nil.
    unsafe {
        let available: BOOL = msg_send![cs.index_cls, isIndexingAvailable];
        if !from_objc_bool(available) {
            return Err(SpotlightError::Unsupported);
        }
        let raw: *mut AnyObject = msg_send![cs.index_cls, defaultSearchableIndex];
        Retained::retain_raw(raw).ok_or(SpotlightError::Unsupported)
    }
}

pub(super) fn is_available() -> bool {
    let Some(cs) = load() else { return false };
    autoreleasepool(|| default_index(cs).is_ok())
}

struct SendNsArray(Retained<NSArray>);

// SAFETY: `NSArray::from_ptrs` produces an immutable `NSArray` of immutable `CSSearchableItem`
// objects; Objective-C reference counting is atomic and `CSSearchableIndex` accepts the array
// from any queue.
unsafe impl Send for SendNsArray {}

static QUEUE: OnceLock<Arc<SerialQueue<SendNsArray>>> = OnceLock::new();

fn queue() -> &'static Arc<SerialQueue<SendNsArray>> {
    QUEUE.get_or_init(|| SerialQueue::new(dispatch_macos_step))
}

unsafe fn nserror_to_result(error: *mut NSError) -> Result<(), SpotlightError> {
    // SAFETY: CoreSpotlight passes nil on success or a live `NSError *` on failure.
    match unsafe { error.as_ref() } {
        Some(err) => Err(SpotlightError::Failed(err.localized_description().to_string_utf8())),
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
            autoreleasepool(|| {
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
    let dispatch_res: Result<(), SpotlightError> = autoreleasepool(|| {
        let index = default_index(cs)?;
        let done = step_completion_block(Arc::clone(queue), step_id);
        match step {
            Step::Index(ns_items) => {
                // SAFETY: `indexSearchableItems:completionHandler:` copies the completion block
                // and runs asynchronously on CoreSpotlight's queue.
                unsafe {
                    let _: () = msg_send![
                        index.as_ptr(),
                        indexSearchableItems: ns_items.0.as_ptr(),
                        completionHandler: done.as_ptr()
                    ];
                }
            }
            Step::DeleteIds(ids) => {
                let ns_ids: Vec<NSString> = ids.iter().map(|id| NSString::from_str(id)).collect();
                let ptrs: Vec<*const AnyObject> = ns_ids.iter().map(NSString::as_objc_ptr).collect();
                // SAFETY: `ns_ids` keeps every `NSString` alive across `NSArray::from_ptrs`.
                let array = unsafe { NSArray::from_ptrs(&ptrs) };
                // SAFETY: `deleteSearchableItemsWithIdentifiers:completionHandler:` copies the block.
                unsafe {
                    let _: () = msg_send![
                        index.as_ptr(),
                        deleteSearchableItemsWithIdentifiers: array.as_ptr(),
                        completionHandler: done.as_ptr()
                    ];
                }
            }
            Step::DeleteDomain(domain) => {
                let ns_domain = NSString::from_str(&domain);
                let ptrs = [ns_domain.as_objc_ptr()];
                // SAFETY: `ns_domain` stays alive across `NSArray::from_ptrs`.
                let array = unsafe { NSArray::from_ptrs(&ptrs) };
                // SAFETY: `deleteSearchableItemsWithDomainIdentifiers:completionHandler:` copies the block.
                unsafe {
                    let _: () = msg_send![
                        index.as_ptr(),
                        deleteSearchableItemsWithDomainIdentifiers: array.as_ptr(),
                        completionHandler: done.as_ptr()
                    ];
                }
            }
            Step::DeleteAll => {
                // SAFETY: `deleteAllSearchableItemsWithCompletionHandler:` copies the completion block.
                unsafe {
                    let _: () = msg_send![
                        index.as_ptr(),
                        deleteAllSearchableItemsWithCompletionHandler: done.as_ptr()
                    ];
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
        let url = NSURL::with_string(&ns)?;
        url.is_file_url().then_some(url)
    } else {
        Some(NSURL::file_url_with_path(&NSString::from_str(url_or_path)))
    }
}

pub(super) unsafe fn build_attribute_set(
    cs: &CoreSpotlight,
    item: &SpotlightItem,
) -> Option<Retained<AnyObject>> {
    let uti_ns = NSString::from_str(&item.content_type);
    // SAFETY: caller holds an autoreleasepool and valid CoreSpotlight class pointers.
    // `alloc`/`init*` returns `+1` (releasing the shell on nil); `typeWithIdentifier:` returns `+0`.
    let attrs = unsafe {
        let alloc: *mut AnyObject = msg_send![cs.attr_set_cls, alloc];
        let responds_uttype: BOOL =
            msg_send![cs.attr_set_cls, instancesRespondToSelector: sel!(initWithContentType:)];
        let ut_obj: Option<Retained<AnyObject>> = if from_objc_bool(responds_uttype) {
            lookup_class(c"UTType").and_then(|ut_cls| {
                let raw: *mut AnyObject =
                    msg_send![ut_cls, typeWithIdentifier: uti_ns.as_objc_ptr()];
                Retained::retain_raw(raw)
            })
        } else {
            None
        };
        let raw: *mut AnyObject = match ut_obj {
            Some(ut_obj) => msg_send![alloc, initWithContentType: ut_obj.as_ptr()],
            None => msg_send![alloc, initWithItemContentType: uti_ns.as_objc_ptr()],
        };
        Retained::from_retained(raw)?
    };
    let title = NSString::from_str(&item.title);
    // SAFETY: `attrs` is a live `CSSearchableItemAttributeSet` and all arguments are valid objects.
    unsafe {
        let _: () = msg_send![attrs.as_ptr(), setTitle: title.as_objc_ptr()];
        if let Some(desc) = &item.description {
            let desc = NSString::from_str(desc);
            let _: () = msg_send![attrs.as_ptr(), setContentDescription: desc.as_objc_ptr()];
        }
        if !item.keywords.is_empty() {
            let words: Vec<NSString> =
                item.keywords.iter().map(|k| NSString::from_str(k)).collect();
            let ptrs: Vec<*const AnyObject> = words.iter().map(NSString::as_objc_ptr).collect();
            let array = NSArray::from_ptrs(&ptrs);
            let _: () = msg_send![attrs.as_ptr(), setKeywords: array.as_ptr()];
        }
        if let Some(png) = &item.thumbnail_png {
            let data = NSData::with_bytes(png);
            let _: () = msg_send![attrs.as_ptr(), setThumbnailData: data.as_ptr()];
        }
        if let Some(url_str) = &item.thumbnail_url
            && let Some(url) = file_nsurl(url_str)
        {
            let _: () = msg_send![attrs.as_ptr(), setThumbnailURL: url.as_ptr()];
        }
    }
    Some(attrs)
}

pub(super) unsafe fn build_searchable_item_with_default_domain(
    cs: &CoreSpotlight,
    item: &SpotlightItem,
    default_domain: Option<&str>,
) -> Option<Retained<AnyObject>> {
    // SAFETY: caller holds an autoreleasepool and valid CoreSpotlight class pointers.
    let attrs = unsafe { build_attribute_set(cs, item) }?;
    let id = NSString::from_str(&item.id);
    let domain = effective_domain(item, default_domain).map(NSString::from_str);
    let domain_ptr = domain.as_ref().map_or(ptr::null(), NSString::as_objc_ptr);
    // SAFETY: `alloc`/`initWithUniqueIdentifier:domainIdentifier:attributeSet:` returns `+1` or nil.
    let cs_item = unsafe {
        let alloc: *mut AnyObject = msg_send![cs.item_cls, alloc];
        let raw: *mut AnyObject = msg_send![
            alloc,
            initWithUniqueIdentifier: id.as_objc_ptr(),
            domainIdentifier: domain_ptr,
            attributeSet: attrs.as_ptr()
        ];
        Retained::from_retained(raw)?
    };
    if let Some(secs) = item.expiration_unix_secs {
        let date = NSDate::with_time_interval_since_1970(secs as f64);
        // SAFETY: `cs_item` is a live `CSSearchableItem` and `date` is a live `NSDate`.
        unsafe {
            let _: () = msg_send![cs_item.as_ptr(), setExpirationDate: date.as_ptr()];
        }
    }
    Some(cs_item)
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
    let ptrs: Vec<*const AnyObject> = built.iter().map(|it| it.as_ptr().cast_const()).collect();
    // SAFETY: `built` keeps every `CSSearchableItem` alive across `NSArray::from_ptrs`.
    Ok(SendNsArray(unsafe { NSArray::from_ptrs(&ptrs) }))
}

pub(super) fn index(items: &[SpotlightItem]) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    let prepared = autoreleasepool(|| -> Result<Option<SendNsArray>, SpotlightError> {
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
    autoreleasepool(|| default_index(cs).map(|_| ()))?;
    if ids.is_empty() {
        return Ok(());
    }
    queue().enqueue(Op::DeleteIds { ids: ids.to_vec(), on_done: log_completion("delete") });
    Ok(())
}

pub(super) fn delete_domain(domain: &str) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    autoreleasepool(|| default_index(cs).map(|_| ()))?;
    queue().enqueue(Op::DeleteDomain {
        domain: domain.to_owned(),
        on_done: log_completion("delete_domain"),
    });
    Ok(())
}

pub(super) fn delete_all() -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    autoreleasepool(|| default_index(cs).map(|_| ()))?;
    queue().enqueue(Op::DeleteAll { on_done: log_completion("delete_all") });
    Ok(())
}

pub(super) fn replace_domain(
    domain: String,
    items: &[SpotlightItem],
    on_done: Completion,
) -> Result<(), SpotlightError> {
    let cs = load().ok_or(SpotlightError::Unsupported)?;
    let prepared = autoreleasepool(|| -> Result<Option<SendNsArray>, SpotlightError> {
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
    autoreleasepool(|| {
        // SAFETY: `activity` is a live `NSUserActivity`; `activityType` and `userInfo` return
        // `+0` Objective-C objects or nil.
        unsafe {
            let activity_type_raw: *const AnyObject = msg_send![activity, activityType];
            let activity_type = NSString::retain_ptr(activity_type_raw)?.to_string_utf8();
            if !is_spotlight_activity_type(&activity_type) {
                return None;
            }
            let user_info_raw: *mut AnyObject = msg_send![activity, userInfo];
            let user_info = Retained::retain_raw(user_info_raw)?;
            let primary_key = CORESPOTLIGHT
                .get()
                .and_then(Option::as_ref)
                .map_or(SPOTLIGHT_ACTIVITY_ID_KEY, |cs| cs.activity_id_key.as_str());
            let primary_ns = NSString::from_str(primary_key);
            let mut val: *mut AnyObject =
                msg_send![user_info.as_ptr(), objectForKey: primary_ns.as_objc_ptr()];
            if val.is_null() && primary_key != SPOTLIGHT_ACTIVITY_ID_KEY {
                let fallback_ns = NSString::from_str(SPOTLIGHT_ACTIVITY_ID_KEY);
                val = msg_send![user_info.as_ptr(), objectForKey: fallback_ns.as_objc_ptr()];
            }
            if val.is_null() {
                return None;
            }
            let is_string: BOOL =
                msg_send![val, isKindOfClass: ptr::from_ref(class!(NSString))];
            if !from_objc_bool(is_string) {
                return None;
            }
            let id = NSString::read_ptr(val.cast_const());
            (!id.trim().is_empty()).then_some(id)
        }
    })
}

fn handle_continue_user_activity(activity: &AnyObject) -> bool {
    if !ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let id = extract_spotlight_id_from_user_activity(activity)?;
        Some(crate::open_url::incoming::receive_spotlight_open(id))
    }))
    .unwrap_or_else(|_| {
        eprintln!("rune: spotlight continueUserActivity handler panicked");
        Some(false)
    })
    .unwrap_or(false)
}

// TODO(rune-objc): pass `handle_continue_user_activity` directly once `rune-window` migrates.
fn handle_continue_user_activity_objc2(activity: &objc2::runtime::AnyObject) -> bool {
    // SAFETY: `objc2::runtime::AnyObject` and `rune_objc::AnyObject` are both align-1 ZST
    // `#[repr(C)]` wrappers over `objc_object`; `activity` is a live borrowed `+0` `NSUserActivity`.
    let activity = unsafe { &*ptr::from_ref(activity).cast::<AnyObject>() };
    handle_continue_user_activity(activity)
}

/// Whether the current `NSApplication` delegate already implements
/// `application:continueUserActivity:restorationHandler:` from outside Rune.
pub(crate) fn delegate_handled_elsewhere() -> bool {
    winit::platform::macos::has_foreign_continue_user_activity_delegate()
}

/// Registers Spotlight routing directly on `RuneApplicationDelegate` (when no foreign delegate
/// owns `application:continueUserActivity:restorationHandler:`). Main thread only.
pub(crate) fn install_delegate() -> bool {
    if !NSThread::is_main_thread() {
        return false;
    }
    if !winit::platform::macos::set_continue_user_activity_handler(Some(
        handle_continue_user_activity_objc2,
    )) {
        return false;
    }
    ACTIVE.store(true, Ordering::Release);
    true
}

/// Deactivates Rune's `continueUserActivity` routing when no window listens for Spotlight opens.
pub(crate) fn remove_delegate() {
    ACTIVE.store(false, Ordering::Release);
    let _ = winit::platform::macos::set_continue_user_activity_handler(None);
}

#[cfg(test)]
pub(super) fn load_for_test() -> Option<&'static CoreSpotlight> {
    load()
}
