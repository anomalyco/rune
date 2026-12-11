//! AppKit's shared `NSSpellChecker`, which picks each text's language itself as Chromium's
//! does on macOS.
//!
//! Live paint queries (`wake.is_some()`) dispatch asynchronously through
//! `-[NSSpellChecker requestCheckingOfString:range:types:options:inSpellDocumentWithTag:completionHandler:]`
//! on the main thread so AppKit's `AppleSpell.service` XPC round-trip never blocks the UI thread
//! during typing while preserving AppKit's main-thread initialization contract and automatic
//! language identification.
use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use block2::RcBlock;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSSpellChecker;
use objc2_foundation::{
    NSArray, NSDictionary, NSInteger, NSNumber, NSOrthography, NSRange, NSString,
    NSTextCheckingResult, NSTextCheckingType, NSUserDefaults,
};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

/// AppKit's `NSSpellChecker` must be initialized on the main thread; async XPC checking is
/// handled natively via `requestCheckingOfString:...`, not a Rust background thread.
pub(super) const OFF_THREAD: bool = false;

/// `NSNotFound`, the location of a range that found nothing.
const NOT_FOUND: usize = isize::MAX as usize;

/// Completed async results from AppKit's XPC reply queue: `(generation, text_key, byte_ranges)`.
static ASYNC_DONE: Mutex<Vec<(u64, u64, Vec<(usize, usize)>)>> = Mutex::new(Vec::new());
static ASYNC_HAS_DONE: AtomicBool = AtomicBool::new(false);
static LATEST_REQUEST: AtomicU64 = AtomicU64::new(0);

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

fn preserved_prefix_ranges(last_text: &str, last_ranges: &[(usize, usize)], text: &str) -> Vec<(usize, usize)> {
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
pub(super) fn drain_async(generation: u64, checked: &mut HashMap<u64, Rc<[(usize, usize)]>>) {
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
            st.in_flight.remove(&key);
            if item_gen == generation {
                if checked.len() > 256 {
                    checked.clear();
                }
                let rc: Rc<[(usize, usize)]> = Rc::from(ranges);
                st.last_had_marks = !rc.is_empty();
                st.last_ranges = Rc::clone(&rc);
                checked.insert(key, rc);
            }
        }
    });
}

/// Schedules a non-blocking AppKit XPC spell check for `text` and immediately returns any
/// unchanged prefix misspellings so existing squiggles before the caret do not flicker while
/// typing. The UI thread never waits on `AppleSpell.service`.
#[allow(unsafe_code)]
pub(super) fn request_misspelled(
    key: u64,
    generation: u64,
    text: &str,
    wake: &Arc<rune_core::live::Wake>,
) -> Rc<[(usize, usize)]> {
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
    let is_ascii = text.is_ascii();
    let text_len = text.len();
    let utf16_bytes = (!is_ascii).then(|| utf16_to_byte_map(text));
    let weak_wake: Weak<rune_core::live::Wake> = Arc::downgrade(wake);

    let string = NSString::from_str(text);
    let range = NSRange::new(0, string.length());
    let checker = NSSpellChecker::sharedSpellChecker();

    let completion = RcBlock::new(
        move |_seq: NSInteger,
              results: NonNull<NSArray<NSTextCheckingResult>>,
              _orthography: NonNull<NSOrthography>,
              _word_count: NSInteger| {
            // SAFETY: AppKit passes a valid NSArray<NSTextCheckingResult> for the callback duration.
            let arr = unsafe { results.as_ref() };
            let mut found = Vec::new();
            for item in arr.iter() {
                if item.resultType().contains(NSTextCheckingType::Spelling) {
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
            ASYNC_DONE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((generation, key, found));
            ASYNC_HAS_DONE.store(true, Ordering::Release);
            if req_id == LATEST_REQUEST.load(Ordering::Acquire) && (has_marks || prev_had_marks) {
                super::note_async_arrival();
                if let Some(w) = weak_wake.upgrade() {
                    w.notify();
                }
            }
        },
    );

    // SAFETY: `options` is `None`; `completion` is a valid RcBlock copied by AppKit.
    unsafe {
        checker.requestCheckingOfString_range_types_options_inSpellDocumentWithTag_completionHandler(
            &string,
            range,
            NSTextCheckingType::Spelling.0,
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
    let is_ascii = text.is_ascii();
    let bytes = (!is_ascii).then(|| utf16_to_byte_map(text));
    let utf16_len = bytes.as_ref().map_or(text.len(), |b| b.len() - 1);
    let string = NSString::from_str(text);
    let mut found = Vec::new();
    let mut from = 0usize;
    let checker = NSSpellChecker::sharedSpellChecker();
    while from < utf16_len {
        let range = checker.checkSpellingOfString_startingAt(&string, from as isize);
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
    let string = NSString::from_str(word);
    let range = NSRange::new(0, string.length());
    let checker = NSSpellChecker::sharedSpellChecker();
    let Some(guesses) =
        checker.guessesForWordRange_inString_language_inSpellDocumentWithTag(range, &string, None, 0)
    else {
        return Vec::new();
    };
    guesses.iter().map(|g| g.to_string()).collect()
}

/// None to choose: AppKit finds each text's language itself, as Desktop leaves it on macOS.
pub(super) fn available() -> Vec<String> { Vec::new() }

pub(super) fn preferred() -> Vec<String> { Vec::new() }

pub(super) fn english_name(tag: &str) -> String { tag.to_owned() }

/// Unused: macOS has no dictionaries to choose, so no list names them.
pub(super) fn name_in(_: &str, _: &str) -> Option<String> { None }

pub(super) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool { false }

pub(super) fn learn(word: &str) {
    NSSpellChecker::sharedSpellChecker().learnWord(&NSString::from_str(word));
}

pub(super) fn system_substitution_prefs() -> crate::SystemSubstitutionPrefs {
    crate::SystemSubstitutionPrefs {
        smart_quotes: NSSpellChecker::isAutomaticQuoteSubstitutionEnabled(),
        smart_dashes: NSSpellChecker::isAutomaticDashSubstitutionEnabled(),
        text_replacement: NSSpellChecker::isAutomaticTextReplacementEnabled(),
    }
}

/// Loads user-defined macOS text replacements from `NSUserDefaults`'s
/// `NSUserDictionaryReplacementItems` merged with `NSSpellChecker.userReplacementsDictionary`.
pub(super) fn user_replacements() -> Vec<(String, String)> {
    let mut defaults_items = Vec::new();
    let defaults = NSUserDefaults::standardUserDefaults();
    let items_key = NSString::from_str("NSUserDictionaryReplacementItems");
    if let Some(arr) = defaults.arrayForKey(&items_key) {
        let replace_key = NSString::from_str("replace");
        let with_key = NSString::from_str("with");
        let on_key = NSString::from_str("on");
        let replace_obj: &AnyObject = &replace_key;
        let with_obj: &AnyObject = &with_key;
        let on_obj: &AnyObject = &on_key;
        for idx in 0..arr.count() {
            let entry = arr.objectAtIndex(idx);
            let Some(dict) = entry.downcast_ref::<NSDictionary>() else {
                continue;
            };
            let enabled = match dict.objectForKey(on_obj) {
                Some(val) => {
                    if let Some(num) = val.downcast_ref::<NSNumber>() {
                        num.boolValue()
                    } else if let Some(s) = val.downcast_ref::<NSString>() {
                        !matches!(s.to_string().as_str(), "0" | "NO" | "no" | "false" | "FALSE")
                    } else {
                        true
                    }
                }
                None => true,
            };
            let replace = dict
                .objectForKey(replace_obj)
                .and_then(|v| v.downcast_ref::<NSString>().map(ToString::to_string));
            let with = dict
                .objectForKey(with_obj)
                .and_then(|v| v.downcast_ref::<NSString>().map(ToString::to_string));
            if let (Some(r), Some(w)) = (replace, with) {
                defaults_items.push((r, w, enabled));
            }
        }
    }

    let mut checker_items = Vec::new();
    let dict = NSSpellChecker::sharedSpellChecker().userReplacementsDictionary();
    let keys = dict.allKeys();
    for idx in 0..keys.count() {
        let key = keys.objectAtIndex(idx);
        if let Some(val) = dict.objectForKey(&key) {
            checker_items.push((key.to_string(), val.to_string()));
        }
    }

    crate::substitutions::merge_replacement_pairs(defaults_items, checker_items)
}

pub(super) fn user_quotes(language: &str) -> Option<[String; 4]> {
    let lang = NSString::from_str(language);
    let arr = NSSpellChecker::sharedSpellChecker().userQuotesArrayForLanguage(&lang);
    if arr.count() < 4 {
        return None;
    }
    Some([
        arr.objectAtIndex(0).to_string(),
        arr.objectAtIndex(1).to_string(),
        arr.objectAtIndex(2).to_string(),
        arr.objectAtIndex(3).to_string(),
    ])
}
