//! Word and Southeast Asian line-break boundaries in Thai, Lao, Khmer, Burmese, Chinese and
//! Japanese from Windows' own ICU (`icu.dll`, Windows 10 1903 and later). Parley takes Southeast
//! Asian (`th`, `lo`, `km`, `my`) line-break opportunities from `ubrk_open(UBRK_LINE, ...)` and
//! CJK (`ja`) word boundaries from `ubrk_open(UBRK_WORD, ...)` (`parley_engine::dictionary`),
//! while double-click and word movement take `UBRK_WORD` boundaries from [`words`]. The default
//! Windows build therefore links none of ICU4X's complex-script word or line dictionaries (~3.8 MB:
//! ~2.0 MB CJK word data plus ~1.8 MB Thai/Lao/Khmer/Burmese word and line data).
//!
//! ASCII, Latin, and other non-complex scripts stay on ICU4X's rule-based segmenter
//! (`WordSegmenter::new_for_non_complex_scripts`) and never load `icu.dll` or spawn a thread.
//! Each complex-script language (`th`, `lo`, `km`, `my`, `ja`) tracks its own explicit load state
//! (`Unloaded | Warming | Ready | Unavailable`):
//! - Word selection (`words`) and CJK (`ja`) dictionary words warm lazily in the background on
//!   first encounter after `first_frame_presented()` via `rune_core::task::spawn`, returning
//!   rule-based boundaries until ready so cold launch and non-SEA frames never stall on `icu.dll`.
//! - Southeast Asian (`th`, `lo`, `km`, `my`) Parley line-break queries (`dictionary_words`) load
//!   `icu.dll` and query `UBRK_LINE` on demand so spaceless SEA paragraphs wrap cleanly on the
//!   first layout, falling back gracefully (leaving `out` untouched) when `icu.dll` is unavailable.
//!
//! Once loaded, each thread caches per-kind, per-locale `UBreakIterator` instances via
//! `ubrk_setText` (detaching back to `EMPTY_U16` after each run), falling back cleanly to
//! `ubrk_open`/`ubrk_close` when `ubrk_setText` is not exported. The opt-in
//! `segmenter-dictionaries` feature links ICU4X's word and line dictionaries instead.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

#[cfg(test)]
use super::win32_state::LangLoadState;
use super::win32_state::{ComplexLang, LangLoadEffect, LangLoadEvent, LangLoadTable};

const UBRK_WORD: i32 = 1;
const UBRK_LINE: i32 = 2;
const UBRK_DONE: i32 = -1;
/// Retain reusable per-thread scratch up to these capacities before shrinking after an unusually
/// large complex-script run.
const MAX_SCRATCH_UTF16: usize = 4096;
const MAX_SCRATCH_UNITS: usize = 1024;

/// ICU break iterator kind cached per `(BreakKind, ComplexLang)` slot on each thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum BreakKind {
    Word = 0,
    Line = 1,
}

impl BreakKind {
    const COUNT: usize = 2;

    const fn ubrk_type(self) -> i32 {
        match self {
            Self::Word => UBRK_WORD,
            Self::Line => UBRK_LINE,
        }
    }
}

/// Whether `lang` requires dictionary lookup for UAX #14 line breaking (class `SA`: Thai, Lao,
/// Khmer, Burmese). Chinese and Japanese (`Ja`) break lines by Unicode rules and only use
/// dictionary boundaries for word selection and movement.
const fn is_sea_line_break_lang(lang: ComplexLang) -> bool {
    matches!(
        lang,
        ComplexLang::Th | ComplexLang::Lo | ComplexLang::Km | ComplexLang::My
    )
}

/// Per-language lazy load state table (`th`, `lo`, `km`, `my`, `ja`).
static LANG_STATES: LangLoadTable = LangLoadTable::new();

/// Process-wide `icu.dll` break-iterator exports, loaded lazily on the first complex-script query
/// or background warm job.
static ICU: OnceLock<Option<Icu>> = OnceLock::new();

/// Static empty UTF-16 buffer used to detach cached `UBreakIterator`s after each call so no
/// iterator ever retains a pointer into the reusable `utf16` scratch `Vec`.
static EMPTY_U16: [u16; 1] = [0];

/// Registers Windows' `icu.dll` word and Southeast Asian line-break segmenter with Parley, once
/// per process. Spawns zero threads and loads zero DLLs; pure ASCII/Latin launches never touch
/// `icu.dll`.
pub(crate) fn install() {
    parley_engine::dictionary::set_dictionary_segmenter(dictionary_words);
}

/// Opens the cold-launch `icu.dll` gate once the first frame is on screen and dispatches
/// background warm jobs only for complex-script languages encountered before presentation. Pure
/// ASCII/Latin launches spawn zero threads and load zero DLLs.
pub(crate) fn first_frame_presented() {
    let pending = LANG_STATES.mark_first_frame_presented();
    if pending == 0 {
        return;
    }
    for lang in ComplexLang::ALL {
        if pending & lang.bit() != 0 {
            ensure_ready(lang);
        }
    }
}

/// Appends the dictionary boundaries strictly inside `text` (ascending UTF-8 byte offsets) for one
/// dictionary language (`th`, `lo`, `km`, `my`, or `ja`).
///
/// Southeast Asian runs (`th`, `lo`, `km`, `my`) query `icu.dll`'s `UBRK_LINE` (`2`) iterator on
/// demand so Parley wraps spaceless paragraphs on the first layout without baked ICU4X line
/// dictionaries, falling back gracefully (leaving `out` untouched) when `icu.dll` is unavailable.
/// CJK (`ja`) runs break lines by rule and keep the lazy background-warm `UBRK_WORD` (`1`) path.
pub(super) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) {
    if text.is_empty() {
        return;
    }
    let Some(lang) = ComplexLang::from_language(language) else {
        return;
    };
    let bounds = if is_sea_line_break_lang(lang) {
        sea_line_bounds(text, lang)
    } else {
        if !ensure_ready(lang) {
            return;
        }
        word_bounds(text, lang)
    };
    let Some(bounds) = bounds else {
        return;
    };
    // ICU's iterators can still emit a boundary where UAX #14 forbids a line break: after
    // standalone marks with no base letter (U+0E31 U+0308; LineBreakTest 17.0.0, case 14571), and
    // before a non-starter, combining mark or ZWJ (LB9, LB21: U+17D6 U+17D6; 16.0.0, cases 16121
    // and 16123).
    out.extend(
        bounds
            .into_iter()
            .filter(|&b| super::is_valid_dictionary_boundary(text, b)),
    );
}

/// `text`'s word boundaries as strictly ascending UTF-8 byte offsets past `0`, ending with
/// `text.len()` (empty for empty `text`). ASCII and non-complex scripts stay on ICU4X's rule-based
/// segmenter without ever loading `icu.dll`; multi-scalar complex-script runs lazily warm their
/// language in the background and delegate interior boundaries once `Ready`.
pub(crate) fn words(text: &str) -> Vec<usize> {
    super::words_with_complex_segmenter(text, |run, language, out| {
        let Some(lang) = ComplexLang::from_language(language) else {
            return false;
        };
        if !ensure_ready(lang) {
            return false;
        }
        let Some(bounds) = word_bounds(run, lang) else {
            return false;
        };
        out.extend(bounds);
        true
    })
}

/// Queries `icu.dll`'s `UBRK_LINE` (`2`) iterator synchronously for a Southeast Asian language
/// (`th`, `lo`, `km`, `my`), advancing its `LANG_STATES` slot to `Ready` or `Unavailable` on first
/// use so subsequent word queries reuse the settled state without redundant background warming.
fn sea_line_bounds(text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    match LANG_STATES.transition(lang, LangLoadEvent::Encountered) {
        LangLoadEffect::UseIcu => icu_bounds(BreakKind::Line, text, lang),
        LangLoadEffect::SpawnWarmAndFallback => {
            let mut guard = WarmGuard {
                lang,
                completed: false,
            };
            let bounds = icu_bounds(BreakKind::Line, text, lang);
            guard.completed = true;
            let event = if bounds.is_some() {
                LangLoadEvent::WarmSucceeded
            } else {
                LangLoadEvent::WarmFailed
            };
            LANG_STATES.transition(lang, event);
            bounds
        }
        LangLoadEffect::Fallback => {
            if icu_known_unavailable() {
                return None;
            }
            icu_bounds(BreakKind::Line, text, lang)
        }
    }
}

/// Returns `true` when `lang`'s `icu.dll` dictionary is ready for synchronous use. Before
/// `first_frame_presented()`, records `lang` in the pending bitmask while leaving its slot
/// `Unloaded` (avoiding Windows DLL loader-lock contention during cold launch). Once the first
/// frame is out, the first encounter transitions `Unloaded -> Warming`, dispatches one background
/// warm job on `rune_core::task::spawn`, and returns `false` so the caller never stalls.
fn ensure_ready(lang: ComplexLang) -> bool {
    match LANG_STATES.encounter(lang) {
        LangLoadEffect::UseIcu => true,
        LangLoadEffect::Fallback => false,
        LangLoadEffect::SpawnWarmAndFallback => {
            if icu_known_unavailable() {
                LANG_STATES.transition(lang, LangLoadEvent::WarmFailed);
                return false;
            }
            if rune_core::task::spawn(lang.task_name(), move || warm_language(lang)).is_err() {
                LANG_STATES.transition(lang, LangLoadEvent::SpawnFailed);
            }
            false
        }
    }
}

/// Ensures an unexpected unwind during warming never wedges a language in `Warming`.
struct WarmGuard {
    lang: ComplexLang,
    completed: bool,
}

impl Drop for WarmGuard {
    fn drop(&mut self) {
        if !self.completed {
            LANG_STATES.transition(self.lang, LangLoadEvent::WarmFailed);
        }
    }
}

/// Loads `icu.dll` and opens one uncached word iterator for `lang` on a background pool worker so
/// ICU populates its process-wide dictionary cache without touching the UI thread or retaining a
/// TLS iterator on the worker thread.
fn warm_language(lang: ComplexLang) {
    let mut guard = WarmGuard {
        lang,
        completed: false,
    };
    let ok = icu()
        .is_some_and(|api| bounds_uncached(api, BreakKind::Word, lang.sample(), lang).is_some());
    guard.completed = true;
    let event = if ok {
        LangLoadEvent::WarmSucceeded
    } else {
        LangLoadEvent::WarmFailed
    };
    LANG_STATES.transition(lang, event);
}

type UBreakIterator = c_void;
type RawProc = unsafe extern "system" fn() -> isize;
type UbrkOpenFn = unsafe extern "C" fn(
    kind: i32,
    locale: *const c_char,
    text: *const u16,
    len: i32,
    status: *mut i32,
) -> *mut UBreakIterator;
type UbrkSetTextFn = unsafe extern "C" fn(
    bi: *mut UBreakIterator,
    text: *const u16,
    len: i32,
    status: *mut i32,
);
type UbrkNextFn = unsafe extern "C" fn(bi: *mut UBreakIterator) -> i32;
type UbrkCloseFn = unsafe extern "C" fn(bi: *mut UBreakIterator);

struct Icu {
    open: UbrkOpenFn,
    set_text: Option<UbrkSetTextFn>,
    next: UbrkNextFn,
    close: UbrkCloseFn,
}

/// Returns `true` if a prior load attempt already proved `icu.dll` is missing on this host.
fn icu_known_unavailable() -> bool {
    ICU.get().is_some_and(Option::is_none)
}

/// Resolves `icu.dll`'s break-iterator functions once from `System32`.
fn icu() -> Option<&'static Icu> {
    ICU.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let name: Vec<u16> = "icu.dll\0".encode_utf16().collect();
        // SAFETY: `name` is NUL-terminated; `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts the search to
        // System32, and the handle is intentionally kept for the process lifetime so resolved
        // function pointers stay valid.
        let module = unsafe {
            LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live HMODULE and every export name is NUL-terminated.
        let (open, set_text, next, close) = unsafe {
            (
                GetProcAddress(module, c"ubrk_open".as_ptr().cast())?,
                GetProcAddress(module, c"ubrk_setText".as_ptr().cast()),
                GetProcAddress(module, c"ubrk_next".as_ptr().cast())?,
                GetProcAddress(module, c"ubrk_close".as_ptr().cast())?,
            )
        };
        // SAFETY: `ubrk_open` implements ICU's documented `unicode/ubrk.h` C ABI.
        let open = unsafe { std::mem::transmute::<RawProc, UbrkOpenFn>(open) };
        let set_text = set_text.map(|proc| {
            // SAFETY: `ubrk_setText` implements ICU's documented `unicode/ubrk.h` C ABI.
            unsafe { std::mem::transmute::<RawProc, UbrkSetTextFn>(proc) }
        });
        // SAFETY: `ubrk_next` implements ICU's documented `unicode/ubrk.h` C ABI.
        let next = unsafe { std::mem::transmute::<RawProc, UbrkNextFn>(next) };
        // SAFETY: `ubrk_close` implements ICU's documented `unicode/ubrk.h` C ABI.
        let close = unsafe { std::mem::transmute::<RawProc, UbrkCloseFn>(close) };
        Some(Icu {
            open,
            set_text,
            next,
            close,
        })
    })
    .as_ref()
}

/// Owned ICU `UBreakIterator` closed automatically when dropped or when the owning thread exits.
struct OwnedBreakIterator {
    raw: *mut UBreakIterator,
    close: UbrkCloseFn,
}

impl Drop for OwnedBreakIterator {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was opened by `ubrk_open` and is closed exactly once on drop.
        unsafe { (self.close)(self.raw) };
    }
}

/// Detaches a cached `UBreakIterator` back to `EMPTY_U16` when the iteration scope leaves,
/// closing and evicting the iterator from `slot` if `ubrk_setText` fails (`status > 0`) so no
/// broken iterator can ever retain a dangling pointer into `cache.utf16`.
struct DetachGuard<'a> {
    slot: &'a mut Option<Option<OwnedBreakIterator>>,
    set_text: UbrkSetTextFn,
}

impl Drop for DetachGuard<'_> {
    fn drop(&mut self) {
        let Some(Some(owned)) = self.slot.as_ref() else {
            return;
        };
        let mut status = 0i32;
        // SAFETY: `owned.raw` is live and `EMPTY_U16` has `'static` lifetime; length `0` detaches
        // any prior UTF-16 buffer pointer.
        unsafe { (self.set_text)(owned.raw, EMPTY_U16.as_ptr(), 0, &mut status) };
        if status > 0 {
            // Detach failed: close and evict the iterator now while `cache.utf16` is still live.
            *self.slot = None;
        }
    }
}

/// Thread-local reusable ICU break iterators (one per `(BreakKind, ComplexLang)` pair).
/// `UBreakIterator` is not thread-safe; keeping one cache per thread avoids both mutex contention
/// and per-run iterator initialization while allocating nothing on ASCII-only threads.
struct IteratorCache {
    /// Indexed by `[BreakKind as usize][ComplexLang as usize]`.
    /// `None` = uninitialized; `Some(None)` = ICU failed to open the iterator for this pair.
    slots: [[Option<Option<OwnedBreakIterator>>; ComplexLang::COUNT]; BreakKind::COUNT],
    utf16: Vec<u16>,
    units: Vec<usize>,
}

impl IteratorCache {
    fn new() -> Self {
        Self {
            slots: [[const { None }; ComplexLang::COUNT]; BreakKind::COUNT],
            utf16: Vec::new(),
            units: Vec::new(),
        }
    }
}

thread_local! {
    static CACHE: RefCell<Option<IteratorCache>> = const { RefCell::new(None) };
}

/// Opens a fresh `UBreakIterator` of `kind` for `lang` bound to `utf16`.
///
/// # Safety
/// `utf16` must stay live and unmodified until the returned iterator is detached via
/// `ubrk_setText` or dropped.
unsafe fn open_iterator(
    api: &Icu,
    kind: BreakKind,
    lang: ComplexLang,
    utf16: &[u16],
    utf16_len: i32,
) -> Option<OwnedBreakIterator> {
    let mut status = 0i32;
    // SAFETY: `lang.locale()` is a NUL-terminated `'static` C string and `utf16` stays live per
    // the caller contract.
    let raw = unsafe {
        (api.open)(
            kind.ubrk_type(),
            lang.locale().as_ptr(),
            utf16.as_ptr(),
            utf16_len,
            &mut status,
        )
    };
    // ICU's warnings are negative (e.g. locale fallback) and failures positive (`U_FAILURE`).
    if raw.is_null() || status > 0 {
        if !raw.is_null() {
            // SAFETY: an iterator ICU allocated despite failing is still ours to close.
            unsafe { (api.close)(raw) };
        }
        return None;
    }
    Some(OwnedBreakIterator {
        raw,
        close: api.close,
    })
}

/// Collects strictly ascending UTF-16 break offsets past `0` from `it` into `units`.
///
/// # Safety
/// `it` must be a live `UBreakIterator` currently bound to a UTF-16 buffer of length `max_unit`.
unsafe fn collect_units(
    next: UbrkNextFn,
    it: *mut UBreakIterator,
    max_unit: usize,
    units: &mut Vec<usize>,
) {
    units.clear();
    let mut last = 0usize;
    loop {
        // SAFETY: caller guarantees `it` is a live iterator bound to its UTF-16 buffer.
        let at = unsafe { next(it) };
        if at == UBRK_DONE {
            break;
        }
        if at > 0 {
            let unit = (at as usize).min(max_unit);
            if unit > last {
                units.push(unit);
                last = unit;
            }
        }
    }
}

/// Fallback path when `ubrk_setText` is unavailable (and used by background warming so worker
/// threads retain no TLS iterator cache).
fn bounds_uncached(
    api: &Icu,
    kind: BreakKind,
    text: &str,
    lang: ComplexLang,
) -> Option<Vec<usize>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let utf16_len = i32::try_from(utf16.len()).ok()?;
    // SAFETY: `owned` is declared after `utf16` and dropped explicitly below before `utf16` ends.
    let owned = unsafe { open_iterator(api, kind, lang, &utf16, utf16_len) }?;
    let mut units = Vec::new();
    // SAFETY: `owned.raw` is a live iterator currently bound to `utf16`.
    unsafe { collect_units(api.next, owned.raw, utf16.len(), &mut units) };
    drop(owned);
    Some(super::utf16_to_utf8_offsets(text, &units))
}

/// Shrinks oversized per-thread scratch buffers back to their steady-state cap after any active
/// iterator has been detached or closed.
fn trim_scratch(cache: &mut IteratorCache) {
    if cache.utf16.capacity() > MAX_SCRATCH_UTF16 {
        cache.utf16.clear();
        cache.utf16.shrink_to(MAX_SCRATCH_UTF16);
    }
    if cache.units.capacity() > MAX_SCRATCH_UNITS {
        cache.units.clear();
        cache.units.shrink_to(MAX_SCRATCH_UNITS);
    }
}

/// Fast path reusing a thread-local per-kind, per-locale `UBreakIterator` via `ubrk_setText` and
/// detaching back to `EMPTY_U16` after each call.
fn bounds_cached(
    api: &Icu,
    set_text: UbrkSetTextFn,
    kind: BreakKind,
    text: &str,
    lang: ComplexLang,
) -> Option<Vec<usize>> {
    CACHE.with_borrow_mut(|cell| {
        let cache = cell.get_or_insert_with(IteratorCache::new);
        let kind_idx = kind as usize;
        let slot_idx = lang as usize;
        // Skip UTF-16 encoding when ICU already failed to open this iterator on this thread.
        if matches!(cache.slots[kind_idx][slot_idx], Some(None)) {
            return None;
        }

        let result = (|| {
            cache.utf16.clear();
            cache.utf16.extend(text.encode_utf16());
            let utf16_len = i32::try_from(cache.utf16.len()).ok()?;
            let max_unit = cache.utf16.len();

            let slot = &mut cache.slots[kind_idx][slot_idx];
            let it = match slot {
                Some(Some(existing)) => {
                    let it = existing.raw;
                    let mut status = 0i32;
                    // SAFETY: `it` is a live `UBreakIterator` and `cache.utf16` stays pinned until
                    // `DetachGuard` detaches or closes it below.
                    unsafe { set_text(it, cache.utf16.as_ptr(), utf16_len, &mut status) };
                    if status > 0 {
                        // Bind failed: close and evict the iterator now while `cache.utf16` is
                        // still live so it can never retain a dangling pointer.
                        *slot = None;
                        return None;
                    }
                    it
                }
                Some(None) => return None,
                None => {
                    // SAFETY: `cache.utf16` stays live until `DetachGuard` detaches or closes the
                    // iterator below.
                    let created =
                        unsafe { open_iterator(api, kind, lang, &cache.utf16, utf16_len) };
                    slot.insert(created).as_ref()?.raw
                }
            };

            {
                let _detach = DetachGuard { slot, set_text };
                // SAFETY: `it` is a live iterator currently bound to `cache.utf16`.
                unsafe { collect_units(api.next, it, max_unit, &mut cache.units) };
            }

            Some(super::utf16_to_utf8_offsets(text, &cache.units))
        })();

        trim_scratch(cache);
        result
    })
}

/// Windows ICU (`UBRK_WORD` or `UBRK_LINE`) boundaries in `text` for `lang`, as strictly ascending
/// UTF-8 byte offsets past `0`. Returns `None` if `icu.dll` or the iterator is unavailable.
fn icu_bounds(kind: BreakKind, text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let api = icu()?;
    match api.set_text {
        Some(set_text) => bounds_cached(api, set_text, kind, text, lang),
        None => bounds_uncached(api, kind, text, lang),
    }
}

/// Windows ICU (`UBRK_WORD`) word boundaries in `text` for `lang`, as strictly ascending UTF-8
/// byte offsets past `0`. Returns `None` if `icu.dll` or the locale iterator is unavailable.
fn word_bounds(text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    icu_bounds(BreakKind::Word, text, lang)
}

#[cfg(test)]
pub(super) fn lang_state_for_test(lang: ComplexLang) -> LangLoadState {
    LANG_STATES.state(lang)
}

#[cfg(test)]
pub(super) fn word_bounds_uncached_for_test(text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    icu().and_then(|api| bounds_uncached(api, BreakKind::Word, text, lang))
}

#[cfg(test)]
pub(super) fn line_bounds_for_test(text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    icu_bounds(BreakKind::Line, text, lang)
}

#[cfg(test)]
pub(super) fn line_bounds_uncached_for_test(text: &str, lang: ComplexLang) -> Option<Vec<usize>> {
    icu().and_then(|api| bounds_uncached(api, BreakKind::Line, text, lang))
}
