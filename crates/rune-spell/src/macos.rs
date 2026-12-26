//! AppKit's shared `NSSpellChecker`, which picks each text's language itself as Chromium's
//! does on macOS.
//!
//! Live paint queries (`wake.is_some()`) dispatch asynchronously through
//! `-[NSSpellChecker requestCheckingOfString:range:types:options:inSpellDocumentWithTag:completionHandler:]`
//! on the main thread so AppKit's `AppleSpell.service` XPC round-trip never blocks the UI thread
//! during typing while preserving AppKit's main-thread initialization contract and automatic
//! language identification.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::fx::FxHashSet as HashSet;
use rune_objc::app_kit::NSSpellChecker;
use rune_objc::foundation::{
    NSArray, NSDictionary, NSNumber, NSOrthography, NSTextCheckingResult, NSTextCheckingType,
    NSThread, NSUserDefaults,
};
use rune_objc::{
    AnyObject, BOOL, Class, NSInteger, NSRange, NSString, RcBlock, Retained, class, from_objc_bool,
    msg_send,
};

#[inline]
fn is_kind_of(obj: &AnyObject, cls: &Class) -> bool {
    // SAFETY: Every element read from Foundation/AppKit collections conforms to `NSObject`'s
    // `isKindOfClass:`, and `cls` is a valid registered `Class`.
    let ok: BOOL = unsafe { msg_send![obj, isKindOfClass: ptr::from_ref(cls)] };
    from_objc_bool(ok)
}

#[inline]
fn as_string(obj: &AnyObject) -> Option<String> {
    is_kind_of(obj, class!(NSString)).then(|| {
        // SAFETY: Verified above via `isKindOfClass:` that `obj` is an `NSString`.
        unsafe { NSString::read_ptr(ptr::from_ref(obj)) }
    })
}

#[inline]
fn shared_spell_checker() -> Option<Retained<NSSpellChecker>> {
    if !NSThread::is_main_thread() {
        return None;
    }
    // SAFETY: `NSThread::is_main_thread()` returned `true` above, enforcing
    // `NSSpellChecker::shared_spell_checker()`'s macOS main-thread contract.
    Some(unsafe { NSSpellChecker::shared_spell_checker() })
}

/// AppKit's `NSSpellChecker` must be initialized on the main thread; async XPC checking is
/// handled natively via `requestCheckingOfString:...`, not a Rust background thread.
pub(super) const OFF_THREAD: bool = false;

/// `NSNotFound`, the location of a range that found nothing.
const NOT_FOUND: usize = isize::MAX as usize;

/// Completed async results from AppKit's XPC reply queue: `(generation, text_key, byte_ranges)`.
/// `None` records a cancelled or failed reply so `drain_async` clears `in_flight` without caching
/// a false clean result.
type AsyncDoneEntry = (u64, u64, Option<Vec<(usize, usize)>>);
static ASYNC_DONE: Mutex<Vec<AsyncDoneEntry>> = Mutex::new(Vec::new());
static ASYNC_HAS_DONE: AtomicBool = AtomicBool::new(false);
static LATEST_REQUEST: AtomicU64 = AtomicU64::new(0);

#[inline]
fn record_async_done(generation: u64, key: u64, ranges: Option<Vec<(usize, usize)>>) {
    ASYNC_DONE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((generation, key, ranges));
    ASYNC_HAS_DONE.store(true, Ordering::Release);
}

#[inline]
fn catch_ffi_unwind(f: impl FnOnce()) {
    if let Err(payload) = catch_unwind(AssertUnwindSafe(f))
        && let Err(nested) = catch_unwind(AssertUnwindSafe(|| drop(payload)))
    {
        // A panicking `Drop` on a caught `panic_any` payload must never unwind into AppKit/XPC.
        std::mem::forget(nested);
    }
}

struct MacAsyncState {
    generation: u64,
    in_flight: HashSet<u64>,
    last_text: String,
    last_ranges: Rc<[(usize, usize)]>,
    last_had_marks: bool,
}

impl Default for MacAsyncState {
    fn default() -> Self {
        Self {
            generation: 0,
            in_flight: HashSet::default(),
            last_text: String::new(),
            last_ranges: Rc::from([]),
            last_had_marks: false,
        }
    }
}

thread_local! {
    static ASYNC_STATE: RefCell<MacAsyncState> = RefCell::new(MacAsyncState::default());
}

#[inline]
fn utf16_to_byte_map(text: &str) -> Vec<usize> {
    let mut bytes = Vec::with_capacity(text.len() + 1);
    for (i, c) in text.char_indices() {
        bytes.extend(std::iter::repeat_n(i, c.len_utf16()));
    }
    bytes.push(text.len());
    bytes
}

#[inline]
fn common_prefix_len(a: &str, b: &str) -> usize {
    let mut n = 0usize;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        n += ca.len_utf8();
    }
    n
}

fn preserved_prefix_ranges(
    last_text: &str,
    last_ranges: &[(usize, usize)],
    text: &str,
) -> Vec<(usize, usize)> {
    if last_ranges.is_empty() || last_text.is_empty() {
        return Vec::new();
    }
    let prefix = common_prefix_len(last_text, text);
    if prefix == 0 {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    last_ranges
        .iter()
        .copied()
        .filter(|&(a, b)| {
            b <= prefix && a < b && bytes.get(b).is_none_or(|&ch| !ch.is_ascii_alphanumeric())
        })
        .collect()
}

/// Drains completed async AppKit spell-check replies into the caller's `checked` cache.
pub(super) fn drain_async(generation: u64, checked: &mut super::CheckedCache) {
    if !ASYNC_HAS_DONE.swap(false, Ordering::AcqRel) {
        return;
    }
    let done = std::mem::take(&mut *ASYNC_DONE.lock().unwrap_or_else(|e| e.into_inner()));
    ASYNC_STATE.with_borrow_mut(|st| {
        if st.generation != generation {
            st.generation = generation;
            st.in_flight.clear();
            st.last_text.clear();
            st.last_ranges = Rc::from([]);
            st.last_had_marks = false;
        }
        for (item_gen, key, ranges) in done {
            if item_gen != generation {
                continue;
            }
            st.in_flight.remove(&key);
            if let Some(ranges) = ranges {
                checked.clear_overflow();
                let rc: Rc<[(usize, usize)]> = Rc::from(ranges);
                st.last_had_marks = !rc.is_empty();
                st.last_ranges = Rc::clone(&rc);
                checked.insert(key, rc);
            }
        }
    });
    checked.sync_gauge();
}

pub(super) fn make_completion(
    key: u64,
    generation: u64,
    req_id: u64,
    prev_had_marks: bool,
    text: &str,
    wake: &Arc<rune_core::live::Wake>,
) -> RcBlock<dyn Fn(NSInteger, *mut NSArray, *mut NSOrthography, NSInteger) + 'static> {
    let is_ascii = text.is_ascii();
    let text_len = text.len();
    let utf16_bytes = (!is_ascii).then(|| utf16_to_byte_map(text));
    let weak_wake: Weak<rune_core::live::Wake> = Arc::downgrade(wake);

    RcBlock::new(
        move |_seq: NSInteger,
              results: *mut NSArray,
              _orthography: *mut NSOrthography,
              _word_count: NSInteger| {
            let mut recorded = false;
            catch_ffi_unwind(|| {
                // SAFETY: AppKit passes null (on XPC failure/cancellation) or a valid
                // `NSArray<NSTextCheckingResult>` for the callback duration.
                let Some(arr) = (unsafe { results.as_ref() }) else {
                    record_async_done(generation, key, None);
                    recorded = true;
                    return;
                };
                let mut found = Vec::new();
                for idx in 0..arr.count() {
                    let Some(raw_item) = arr.object_at_index(idx) else {
                        continue;
                    };
                    if !is_kind_of(&raw_item, class!(NSTextCheckingResult)) {
                        continue;
                    }
                    // SAFETY: Verified above via `isKindOfClass:` that `raw_item` is an `NSTextCheckingResult`.
                    let item: Retained<NSTextCheckingResult> = unsafe { raw_item.cast() };
                    if item.result_type().contains(NSTextCheckingType::Spelling) {
                        let r = item.range();
                        if r.location == NOT_FOUND || r.length == 0 {
                            continue;
                        }
                        let (u0, u1) = (r.location, r.location.saturating_add(r.length));
                        if is_ascii {
                            if u0 < u1 && u1 <= text_len {
                                found.push((u0, u1));
                            }
                        } else if let Some(map) = utf16_bytes.as_deref()
                            && let (Some(&a), Some(&b)) = (map.get(u0), map.get(u1))
                            && a < b
                        {
                            found.push((a, b));
                        }
                    }
                }
                let has_marks = !found.is_empty();
                record_async_done(generation, key, Some(found));
                recorded = true;
                if req_id == LATEST_REQUEST.load(Ordering::Acquire) && (has_marks || prev_had_marks)
                {
                    super::note_async_arrival();
                    if let Some(w) = weak_wake.upgrade() {
                        w.notify();
                    }
                }
            });
            if !recorded {
                catch_ffi_unwind(|| record_async_done(generation, key, None));
            }
        },
    )
}

#[cfg(test)]
pub(super) fn test_next_request_id() -> u64 {
    LATEST_REQUEST.fetch_add(1, Ordering::AcqRel) + 1
}

#[cfg(test)]
pub(super) fn test_reset_async_state() {
    ASYNC_HAS_DONE.store(false, Ordering::Release);
    ASYNC_DONE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ASYNC_STATE.with_borrow_mut(|st| *st = MacAsyncState::default());
}

#[cfg(test)]
pub(super) fn test_seed_in_flight(generation: u64, key: u64) {
    ASYNC_STATE.with_borrow_mut(|st| {
        if st.generation != generation {
            *st = MacAsyncState {
                generation,
                ..MacAsyncState::default()
            };
        }
        st.in_flight.insert(key);
    });
}

#[cfg(test)]
pub(super) fn test_is_in_flight(key: u64) -> bool {
    ASYNC_STATE.with_borrow(|st| st.in_flight.contains(&key))
}

/// Schedules a non-blocking AppKit XPC spell check for `text` and immediately returns any
/// unchanged prefix misspellings so existing squiggles before the caret do not flicker while
/// typing. The UI thread never waits on `AppleSpell.service`.
pub(super) fn request_misspelled(
    key: u64,
    generation: u64,
    text: &str,
    wake: &Arc<rune_core::live::Wake>,
) -> Rc<[(usize, usize)]> {
    let Some(checker) = shared_spell_checker() else {
        return Rc::from([]);
    };
    let (should_dispatch, fallback, prev_had_marks) = ASYNC_STATE.with_borrow_mut(|st| {
        if st.generation != generation {
            st.generation = generation;
            st.in_flight.clear();
            st.last_text.clear();
            st.last_ranges = Rc::from([]);
            st.last_had_marks = false;
        }
        let fallback = preserved_prefix_ranges(&st.last_text, &st.last_ranges, text);
        st.last_text.clear();
        st.last_text.push_str(text);
        if st.in_flight.len() > 64 {
            st.in_flight.clear();
        }
        let dispatch = st.in_flight.insert(key);
        (dispatch, Rc::from(fallback), st.last_had_marks)
    });

    if !should_dispatch {
        return fallback;
    }

    let req_id = LATEST_REQUEST.fetch_add(1, Ordering::AcqRel) + 1;
    let string = NSString::from_str(text);
    let range = NSRange::new(0, string.length());
    let completion = make_completion(key, generation, req_id, prev_had_marks, text, wake);

    // SAFETY: `range` lies within `0..=string.length()`, `options` is `None`, and `completion` is
    // a `'static` `RcBlock` capturing only thread-safe owned state and catching panics, copied by AppKit.
    unsafe {
        let _ = checker.request_checking_of_string(
            &string,
            range,
            NSTextCheckingType::Spelling.bits(),
            None,
            0,
            Some(&*completion),
        );
    }

    fallback
}

/// Synchronous check used only when no wake handle is available (e.g. context menu `misspelled_at`
/// or headless snapshots/tests without a live event loop).
pub(super) fn misspelled(text: &str) -> Vec<(usize, usize)> {
    let Some(checker) = shared_spell_checker() else {
        return Vec::new();
    };
    let is_ascii = text.is_ascii();
    let bytes = (!is_ascii).then(|| utf16_to_byte_map(text));
    let utf16_len = bytes.as_ref().map_or(text.len(), |b| b.len() - 1);
    let string = NSString::from_str(text);
    let mut found = Vec::new();
    let mut from = 0usize;
    while from < utf16_len {
        let range = checker.check_spelling_of_string(&string, from as isize);
        if range.location == NOT_FOUND || range.length == 0 || range.location < from {
            break;
        }
        let (u0, u1) = (range.location, range.location + range.length);
        if is_ascii {
            if u0 < u1 && u1 <= text.len() {
                found.push((u0, u1));
            }
        } else if let Some(map) = bytes.as_deref()
            && let (Some(&a), Some(&b)) = (map.get(u0), map.get(u1))
        {
            found.push((a, b));
        }
        from = u1;
    }
    found
}

pub(super) fn suggest(word: &str) -> Vec<String> {
    let Some(checker) = shared_spell_checker() else {
        return Vec::new();
    };
    let string = NSString::from_str(word);
    let range = NSRange::new(0, string.length());
    let Some(guesses) = checker.guesses_for_word_range(range, &string, None, 0) else {
        return Vec::new();
    };
    (0..guesses.count())
        .filter_map(|idx| guesses.object_at_index(idx).as_deref().and_then(as_string))
        .collect()
}

/// None to choose: AppKit finds each text's language itself, as Desktop leaves it on macOS.
pub(super) fn available() -> Vec<String> {
    Vec::new()
}

pub(super) fn preferred() -> Vec<String> {
    Vec::new()
}

pub(super) fn english_name(tag: &str) -> String {
    tag.to_owned()
}

/// Unused: macOS has no dictionaries to choose, so no list names them.
pub(super) fn name_in(_: &str, _: &str) -> Option<String> {
    None
}

pub(super) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool {
    false
}

pub(super) fn learn(word: &str) {
    let Some(checker) = shared_spell_checker() else {
        return;
    };
    checker.learn_word(&NSString::from_str(word));
}

pub(super) fn system_substitution_prefs() -> crate::SystemSubstitutionPrefs {
    crate::SystemSubstitutionPrefs {
        smart_quotes: NSSpellChecker::is_automatic_quote_substitution_enabled(),
        smart_dashes: NSSpellChecker::is_automatic_dash_substitution_enabled(),
        text_replacement: NSSpellChecker::is_automatic_text_replacement_enabled(),
        smart_period: NSSpellChecker::is_automatic_period_substitution_enabled(),
    }
}

/// Loads user-defined macOS text replacements from `NSUserDefaults`'s
/// `NSUserDictionaryReplacementItems` merged with `NSSpellChecker.userReplacementsDictionary`.
pub(super) fn user_replacements() -> Vec<(String, String)> {
    let mut defaults_items = Vec::new();
    let defaults = NSUserDefaults::standard_user_defaults();
    let items_key = NSString::from_str("NSUserDictionaryReplacementItems");
    if let Some(arr) = defaults.array_for_key(&items_key) {
        let replace_key = NSString::from_str("replace");
        let with_key = NSString::from_str("with");
        let on_key = NSString::from_str("on");
        for idx in 0..arr.count() {
            let Some(entry) = arr.object_at_index(idx) else {
                continue;
            };
            if !is_kind_of(&entry, class!(NSDictionary)) {
                continue;
            }
            // SAFETY: Verified above via `isKindOfClass:` that `entry` is an `NSDictionary`.
            let dict: Retained<NSDictionary> = unsafe { entry.cast() };
            let enabled = match dict.object_for_str_key(&on_key) {
                Some(val) => {
                    if is_kind_of(&val, class!(NSNumber)) {
                        // SAFETY: Verified above via `isKindOfClass:` that `val` is an `NSNumber`.
                        unsafe { val.cast::<NSNumber>() }.bool_value()
                    } else if let Some(s) = as_string(&val) {
                        !matches!(s.as_str(), "0" | "NO" | "no" | "false" | "FALSE")
                    } else {
                        true
                    }
                }
                None => true,
            };
            let replace = dict
                .object_for_str_key(&replace_key)
                .as_deref()
                .and_then(as_string);
            let with = dict
                .object_for_str_key(&with_key)
                .as_deref()
                .and_then(as_string);
            if let (Some(r), Some(w)) = (replace, with) {
                defaults_items.push((r, w, enabled));
            }
        }
    }

    let mut checker_items = Vec::new();
    if let Some(checker) = shared_spell_checker() {
        let dict = checker.user_replacements_dictionary();
        let keys = dict.all_keys();
        for idx in 0..keys.count() {
            let Some(key) = keys.object_at_index(idx) else {
                continue;
            };
            let Some(key_str) = as_string(&key) else {
                continue;
            };
            // SAFETY: `key` is a retained key object returned by `dict.all_keys()`.
            if let Some(val) = unsafe { dict.object_for_key(key.as_ptr().cast_const()) }
                && let Some(val_str) = as_string(&val)
            {
                checker_items.push((key_str, val_str));
            }
        }
    }

    crate::substitutions::merge_replacement_pairs(defaults_items, checker_items)
}

pub(super) fn user_quotes(language: &str) -> Option<[String; 4]> {
    let checker = shared_spell_checker()?;
    let lang = NSString::from_str(language);
    let arr = checker.user_quotes_array_for_language(&lang);
    if arr.count() < 4 {
        return None;
    }
    Some([
        as_string(arr.object_at_index(0).as_deref()?)?,
        as_string(arr.object_at_index(1).as_deref()?)?,
        as_string(arr.object_at_index(2).as_deref()?)?,
        as_string(arr.object_at_index(3).as_deref()?)?,
    ])
}
