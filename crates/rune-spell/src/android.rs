//! Android spell checker over `android.view.textservice.SpellCheckerSession`
//! (`getSentenceSuggestions`), bridged from `dev.rune.RuneSpellChecker` via JNI.
//!
//! Android's system spell checker is strictly asynchronous: live paint queries (`wake.is_some()`)
//! enqueue a request and immediately return unchanged prefix misspellings so existing underlines
//! before the caret do not flicker while typing. When `SpellCheckerSession` delivers
//! `SentenceSuggestionsInfo` over JNI, [`deliver`] validates the `request_id`, converts UTF-16
//! spans safely to UTF-8 byte ranges across multi-byte characters and astral surrogate pairs,
//! caches deduplicated replacement suggestions (capped at 5), records the async arrival, and
//! wakes the window.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::fx::FxHashSet;

/// Async checking is handled natively by Android's `SpellCheckerSession` binder service, not a
/// Rust background worker thread.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) const OFF_THREAD: bool = false;

/// Maximum number of concurrent in-flight Android spellcheck requests retained before evicting
/// the oldest entries.
pub(crate) const MAX_IN_FLIGHT: usize = 64;

/// Maximum number of misspelled words whose cached replacement suggestions are kept in memory.
const MAX_SUGGESTION_WORDS: usize = 512;

/// Maximum number of user-learned words kept in process memory for the Android backend.
const MAX_LEARNED_WORDS: usize = 4096;

/// One misspelled span reported by Android's `SpellCheckerSession` (`SentenceSuggestionsInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawAndroidSpan {
    /// UTF-16 code-unit start offset within the checked string.
    pub offset_utf16: i32,
    /// UTF-16 code-unit length within the checked string.
    pub length_utf16: i32,
    /// Candidate replacement suggestions returned for this span, best first.
    pub suggestions: Vec<String>,
}

/// Platform dispatcher callback registered by `rune::platform::android` to forward an async
/// `(request_id, text, max_suggestions)` check to `dev.rune.RuneSpellChecker`.
///
/// Returns `true` when accepted by an active `SpellCheckerSession`, or `false` when no system
/// spell checker or Android view is currently available.
pub type DispatchFn = fn(u64, &str, usize) -> bool;

/// Maps UTF-16 code-unit `(offset, length)` spans from Android's `SentenceSuggestionsInfo` onto
/// validated UTF-8 `(start, end)` byte ranges within `text`.
///
/// Handles ASCII via a zero-allocation fast path, multi-byte BMP characters, astral emoji
/// surrogate pairs (including mid-surrogate clamping so malformed OEM offsets never split a UTF-8
/// scalar value), and out-of-bounds clamping.
pub(crate) struct Utf16SpanMapper {
    text_len: usize,
    utf16_len: usize,
    /// Maps UTF-16 index `u` -> UTF-8 start byte (floor boundary for low surrogates).
    start_map: Option<Vec<usize>>,
    /// Maps UTF-16 index `u` -> UTF-8 end byte (ceil boundary for low surrogates).
    end_map: Option<Vec<usize>>,
}

impl Utf16SpanMapper {
    pub(crate) fn new(text: &str) -> Self {
        if text.is_ascii() {
            return Self {
                text_len: text.len(),
                utf16_len: text.len(),
                start_map: None,
                end_map: None,
            };
        }
        let cap = text.len().saturating_add(1);
        let mut start_map = Vec::with_capacity(cap);
        let mut end_map = Vec::with_capacity(cap);
        for (byte_idx, ch) in text.char_indices() {
            let next_byte = byte_idx + ch.len_utf8();
            let units = ch.len_utf16();
            start_map.push(byte_idx);
            end_map.push(byte_idx);
            if units == 2 {
                // Low surrogate unit: floor start to character start, ceil end to character end.
                start_map.push(byte_idx);
                end_map.push(next_byte);
            }
        }
        let utf16_len = start_map.len();
        start_map.push(text.len());
        end_map.push(text.len());
        Self {
            text_len: text.len(),
            utf16_len,
            start_map: Some(start_map),
            end_map: Some(end_map),
        }
    }

    /// Converts a UTF-16 `(offset_utf16, length_utf16)` span into a valid non-empty UTF-8 byte
    /// range `(start, end)` inside the source string, clamping out-of-bounds endpoints and
    /// returning `None` for empty or completely out-of-bounds spans.
    pub(crate) fn to_utf8_range(&self, offset_utf16: i32, length_utf16: i32) -> Option<(usize, usize)> {
        if length_utf16 <= 0 || self.utf16_len == 0 {
            return None;
        }
        let start_i64 = i64::from(offset_utf16);
        let end_i64 = start_i64.saturating_add(i64::from(length_utf16));
        let limit_i64 = self.utf16_len as i64;
        if end_i64 <= 0 || start_i64 >= limit_i64 {
            return None;
        }
        let u0 = start_i64.max(0) as usize;
        let u1 = end_i64.min(limit_i64) as usize;
        if u0 >= u1 {
            return None;
        }
        let (a, b) = match (&self.start_map, &self.end_map) {
            (Some(starts), Some(ends)) => (*starts.get(u0)?, *ends.get(u1)?),
            _ => (u0, u1),
        };
        (a < b && b <= self.text_len).then_some((a, b))
    }
}

/// Normalizes replacement suggestions for misspelled `word`: trims surrounding whitespace, drops
/// empty entries and exact matches of `word`, deduplicates preserving first occurrence, and caps
/// the output at `max` entries.
pub(crate) fn normalize_suggestions(word: &str, raw: &[String], max: usize) -> Vec<String> {
    if max == 0 || raw.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(raw.len().min(max));
    for candidate in raw {
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed == word {
            continue;
        }
        if out.iter().any(|existing: &String| existing == trimmed) {
            continue;
        }
        out.push(trimmed.to_owned());
        if out.len() >= max {
            break;
        }
    }
    out
}

#[inline]
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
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

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn preserved_prefix_ranges(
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
    last_ranges
        .iter()
        .copied()
        .filter(|&(a, b)| {
            a < b
                && b <= prefix
                && text.get(a..b).is_some()
                && text[b..]
                    .chars()
                    .next()
                    .is_none_or(|ch| !ch.is_alphanumeric() && !matches!(ch, '\'' | '\u{2019}'))
        })
        .collect()
}

pub(crate) struct PendingRequest {
    pub(crate) request_id: u64,
    pub(crate) generation: u64,
    pub(crate) text_key: u64,
    pub(crate) text: String,
    pub(crate) wake: Weak<rune_core::live::Wake>,
    pub(crate) prev_had_marks: bool,
}

pub(crate) struct DeliveredBatch {
    pub(crate) generation: u64,
    pub(crate) text_key: u64,
    pub(crate) ranges: Vec<(usize, usize)>,
    pub(crate) wake: Option<Arc<rune_core::live::Wake>>,
    pub(crate) should_notify: bool,
}

/// Pure, lock-free-testable Android async spellcheck session state: tracks monotonic request IDs,
/// discards stale or superseded replies, caches deduplicated suggestions, and tracks learned words.
pub(crate) struct SessionState {
    next_request_id: u64,
    min_valid_request_id: u64,
    pending: Vec<PendingRequest>,
    suggestions: HashMap<Box<str>, Vec<String>>,
    learned: HashSet<Box<str>>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionState {
    pub(crate) fn new() -> Self {
        Self {
            next_request_id: 1,
            min_valid_request_id: 1,
            pending: Vec::new(),
            suggestions: HashMap::new(),
            learned: HashSet::new(),
        }
    }

    /// Allocates a fresh monotonic `request_id` for checking `text`, superseding any older
    /// in-flight request with the same `text_key` or from an older generation, and evicting the
    /// oldest in-flight request if `MAX_IN_FLIGHT` is exceeded.
    pub(crate) fn enqueue(
        &mut self,
        generation: u64,
        text_key: u64,
        text: String,
        wake: Weak<rune_core::live::Wake>,
        prev_had_marks: bool,
    ) -> u64 {
        self.pending
            .retain(|p| p.generation == generation && p.text_key != text_key);
        while self.pending.len() >= MAX_IN_FLIGHT {
            self.pending.remove(0);
        }
        let request_id = self.next_request_id;
        self.next_request_id = self.next_request_id.saturating_add(1).max(1);
        self.pending.push(PendingRequest {
            request_id,
            generation,
            text_key,
            text,
            wake,
            prev_had_marks,
        });
        request_id
    }

    /// Drops an enqueued request (for example when the platform dispatcher declined it because no
    /// system spell checker is available).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn cancel_request(&mut self, request_id: u64) {
        self.pending.retain(|p| p.request_id != request_id);
    }

    /// Processes an asynchronous reply for `request_id`, returning `None` if the request ID is
    /// stale, unknown, already delivered, superseded, evicted, or from an older `generation`.
    pub(crate) fn deliver(
        &mut self,
        current_generation: u64,
        request_id: u64,
        raw_spans: &[RawAndroidSpan],
    ) -> Option<DeliveredBatch> {
        if request_id == 0 || request_id < self.min_valid_request_id {
            return None;
        }
        let idx = self.pending.iter().position(|p| p.request_id == request_id)?;
        let pending = self.pending.remove(idx);
        if pending.generation != current_generation {
            return None;
        }

        let mapper = Utf16SpanMapper::new(&pending.text);
        let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(raw_spans.len());
        for span in raw_spans {
            let Some((a, b)) = mapper.to_utf8_range(span.offset_utf16, span.length_utf16) else {
                continue;
            };
            let Some(word) = pending.text.get(a..b) else {
                continue;
            };
            if self.learned.contains(word) {
                continue;
            }
            ranges.push((a, b));
            let normalized = normalize_suggestions(word, &span.suggestions, super::MAX_SUGGESTIONS);
            if !normalized.is_empty() {
                if self.suggestions.len() >= MAX_SUGGESTION_WORDS
                    && !self.suggestions.contains_key(word)
                {
                    self.suggestions.clear();
                }
                self.suggestions.insert(Box::from(word), normalized);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut ranges, |a, b| a < b);
        ranges.dedup();
        let has_marks = !ranges.is_empty();
        Some(DeliveredBatch {
            generation: pending.generation,
            text_key: pending.text_key,
            ranges,
            wake: pending.wake.upgrade(),
            should_notify: has_marks || pending.prev_had_marks,
        })
    }

    /// Returns cached replacement suggestions for `word`, or empty when none are cached or the
    /// word was learned.
    pub(crate) fn suggest(&self, word: &str) -> Vec<String> {
        let word = word.trim();
        if word.is_empty() || self.learned.contains(word) {
            return Vec::new();
        }
        self.suggestions.get(word).cloned().unwrap_or_default()
    }

    /// Marks `word` as learned so subsequent checks omit it and drops any cached suggestions and
    /// in-flight checks that might still flag it.
    pub(crate) fn learn(&mut self, word: &str) {
        let word = word.trim();
        if word.is_empty() {
            return;
        }
        if self.learned.len() >= MAX_LEARNED_WORDS {
            self.learned.clear();
        }
        self.learned.insert(Box::from(word));
        self.suggestions.remove(word);
        self.min_valid_request_id = self.next_request_id;
        self.pending.clear();
    }

    /// Invalidates every in-flight request and cached suggestion (e.g. on locale change, view
    /// detach, or session teardown).
    pub(crate) fn invalidate(&mut self) {
        self.min_valid_request_id = self.next_request_id;
        self.pending.clear();
        self.suggestions.clear();
    }

    #[cfg(test)]
    pub(crate) fn pending_len(&self) -> usize {
        self.pending.len()
    }
}

static DISPATCHER: Mutex<Option<DispatchFn>> = Mutex::new(None);
static SESSION: Mutex<Option<SessionState>> = Mutex::new(None);
static ASYNC_DONE: Mutex<Vec<(u64, u64, Vec<(usize, usize)>)>> = Mutex::new(Vec::new());
static ASYNC_HAS_DONE: AtomicBool = AtomicBool::new(false);

fn with_session<R>(f: impl FnOnce(&mut SessionState) -> R) -> R {
    let mut guard = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    let session = guard.get_or_insert_with(SessionState::new);
    f(session)
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
struct AndroidAsyncState {
    generation: u64,
    in_flight: FxHashSet<u64>,
    last_text: String,
    last_ranges: Rc<[(usize, usize)]>,
    last_had_marks: bool,
}

impl Default for AndroidAsyncState {
    fn default() -> Self {
        Self {
            generation: 0,
            in_flight: FxHashSet::default(),
            last_text: String::new(),
            last_ranges: Rc::from([]),
            last_had_marks: false,
        }
    }
}

rune_core::tls::thread_local! {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    static ASYNC_STATE: RefCell<AndroidAsyncState> = RefCell::new(AndroidAsyncState::default());
}

/// Registers (or clears) the Android JNI dispatcher invoked by [`request_misspelled`].
#[doc(hidden)]
pub fn set_dispatcher(dispatch: Option<DispatchFn>) {
    *DISPATCHER.lock().unwrap_or_else(|e| e.into_inner()) = dispatch;
}

/// Invalidates in-flight Android spellcheck requests, cached suggestions, and thread-local
/// checked caches (called on view attach/detach/destroy and Android locale changes).
#[doc(hidden)]
pub fn invalidate() {
    with_session(SessionState::invalidate);
    ASYNC_DONE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ASYNC_HAS_DONE.store(false, Ordering::Release);
    super::GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// Delivers asynchronous results from `dev.rune.RuneSpellChecker` over JNI.
///
/// Returns `true` when `request_id` matched a live pending request for the current generation,
/// or `false` if the reply was stale and discarded.
#[doc(hidden)]
pub fn deliver(request_id: u64, spans: &[RawAndroidSpan]) -> bool {
    let current_gen = super::generation();
    let batch = with_session(|session| session.deliver(current_gen, request_id, spans));
    let Some(batch) = batch else {
        return false;
    };
    ASYNC_DONE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((batch.generation, batch.text_key, batch.ranges));
    ASYNC_HAS_DONE.store(true, Ordering::Release);
    if batch.should_notify {
        super::note_async_arrival();
        if let Some(wake) = batch.wake {
            wake.notify();
        }
    }
    true
}

/// Drains completed async Android spell-check replies into the caller's `checked` cache.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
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
            st.in_flight.remove(&key);
            if item_gen == generation {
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

/// Schedules a non-blocking Android `SpellCheckerSession.getSentenceSuggestions` check for `text`
/// and immediately returns any unchanged prefix misspellings so existing squiggles before the
/// caret do not flicker while typing.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn request_misspelled(
    key: u64,
    generation: u64,
    text: &str,
    wake: &Arc<rune_core::live::Wake>,
) -> Rc<[(usize, usize)]> {
    let Some(dispatch) = *DISPATCHER.lock().unwrap_or_else(|e| e.into_inner()) else {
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
        if st.in_flight.len() > MAX_IN_FLIGHT {
            st.in_flight.clear();
        }
        let dispatch_now = st.in_flight.insert(key);
        (dispatch_now, Rc::from(fallback), st.last_had_marks)
    });

    if !should_dispatch {
        return fallback;
    }

    let req_id = with_session(|session| {
        session.enqueue(
            generation,
            key,
            text.to_owned(),
            Arc::downgrade(wake),
            prev_had_marks,
        )
    });

    if !dispatch(req_id, text, super::MAX_SUGGESTIONS) {
        with_session(|session| session.cancel_request(req_id));
        ASYNC_STATE.with_borrow_mut(|st| {
            if st.generation == generation {
                st.in_flight.remove(&key);
                st.last_ranges = Rc::from([]);
                st.last_had_marks = false;
            }
        });
        return Rc::from([]);
    }

    fallback
}

#[cfg(test)]
pub(crate) fn is_in_flight(key: u64) -> bool {
    ASYNC_STATE.with_borrow(|st| st.in_flight.contains(&key))
}

#[cfg(test)]
pub(crate) fn session_pending_len() -> usize {
    with_session(|s| s.pending_len())
}

/// Cold `wake: None` query when `text` is not yet in `CHECKED`: Android's `SpellCheckerSession`
/// is strictly asynchronous, so return empty without blocking the UI thread.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn misspelled(_text: &str) -> Vec<(usize, usize)> {
    Vec::new()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn suggest(word: &str) -> Vec<String> {
    with_session(|session| session.suggest(word))
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn learn(word: &str) {
    let word = word.trim();
    if word.is_empty() {
        return;
    }
    with_session(|session| session.learn(word));
    ASYNC_DONE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ASYNC_HAS_DONE.store(false, Ordering::Release);
    ASYNC_STATE.with_borrow_mut(|st| {
        st.in_flight.clear();
        st.last_text.clear();
        st.last_ranges = Rc::from([]);
        st.last_had_marks = false;
    });
}

/// Android's `SpellCheckerSession` follows the system spellchecker language settings.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn available() -> Vec<String> {
    Vec::new()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn preferred() -> Vec<String> {
    Vec::new()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn english_name(tag: &str) -> String {
    tag.to_owned()
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn name_in(_: &str, _: &str) -> Option<String> {
    None
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn sort_in<T>(_: &mut [(String, T)], _: &str) -> bool {
    false
}