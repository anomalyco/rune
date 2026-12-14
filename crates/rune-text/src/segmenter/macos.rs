//! Word and line-break boundaries in Thai, Lao, Khmer, Burmese, Chinese and Japanese from Apple's
//! system ICU (`/usr/lib/libicucore.A.dylib`, always present in the dyld shared cache on macOS
//! and iOS), mirroring Windows' `icu.dll` (`segmenter/win32.rs`) and Linux's `libicuuc.so`
//! (`segmenter/unix.rs`) backends. Apple builds link none of ICU4X's
//! complex-script dictionaries (about 3.8 MB: 2.0 MB CJK word data plus 1.8 MB
//! Thai/Lao/Khmer/Burmese word and line data). Parley takes these boundaries for both word breaks
//! inside those runs and line-break opportunities in Thai, Lao, Khmer and Burmese
//! (`parley_engine::dictionary`), and selection / word motion take them from [`words`].
//!
//! Using `libicucore`'s `UBRK_WORD` directly (rather than `CFStringTokenizer`, whose Japanese
//! tokenizer runs Apple's MeCab morpheme splitter and splits compounds such as `日本語` into
//! `日本` + `語`) matches Chromium's, Safari `Intl.Segmenter`'s, Windows `icu.dll`'s and ICU4X's
//! shared `cjdict` word boundaries.
//!
//! Unlike Windows (`win32.rs`, which defers loading `icu.dll` off the UI thread),
//! `libicucore.A.dylib` is already in the dyld shared cache at process start, so it loads
//! synchronously via `dlopen(..., RTLD_LAZY | RTLD_LOCAL)` on first complex-script use with zero
//! warmup thread and zero symbol pollution for apps that bundle their own ICU. ASCII and
//! non-complex-script inputs stay on ICU4X's lightweight rule-based segmenter without touching
//! `libicucore`. The `segmenter-dictionaries` feature links ICU4X's dictionaries instead.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::OnceLock;

/// Retain reusable per-thread scratch up to these capacities before shrinking after an unusually
/// large complex-script run.
const MAX_SCRATCH_UTF16: usize = 4096;
const MAX_SCRATCH_UNITS: usize = 1024;

/// Gives Parley Apple's system ICU word boundaries (macOS and iOS), once per process.
pub(crate) fn install() {
    parley_engine::dictionary::set_dictionary_segmenter(dictionary_words);
}

/// Appends the word boundaries strictly inside `text` (ascending UTF-8 byte offsets) for one
/// dictionary language (`th`, `lo`, `km`, `my`, or `ja`).
pub(super) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) {
    if text.is_empty() {
        return;
    }
    let Some(bounds) = word_bounds(text, language) else {
        return;
    };
    // ICU's word iterator can end a token where UAX #14 forbids a line break: after standalone
    // marks with no base letter (U+0E31 U+0308; LineBreakTest 17.0.0, case 14571), and before a
    // non-starter, combining mark or ZWJ (LB9, LB21: U+17D6 U+17D6; 16.0.0, cases 16121 and
    // 16123).
    out.extend(
        bounds
            .into_iter()
            .filter(|&b| super::is_valid_dictionary_boundary(text, b)),
    );
}

/// `text`'s word boundaries as strictly ascending UTF-8 byte offsets past `0`, ending with
/// `text.len()` (empty for empty `text`). ASCII and non-complex scripts run on ICU4X's rule-based
/// segmenter without touching `libicucore`; complex-script runs delegate their strictly interior
/// boundaries to `ubrk_open(UBRK_WORD, ...)` with that script's dictionary locale.
pub(crate) fn words(text: &str) -> Vec<usize> {
    super::words_with_complex_segmenter(text, |run, language, out| {
        let Some(bounds) = word_bounds(run, language) else {
            return false;
        };
        out.extend(bounds);
        true
    })
}

/// Darwin `<dlfcn.h>` constants (resolved from `libSystem.B.dylib`, always linked on macOS and iOS).
const RTLD_LAZY: c_int = 0x1;
const RTLD_LOCAL: c_int = 0x4;

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type UBreakIterator = c_void;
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
    set_text: UbrkSetTextFn,
    next: UbrkNextFn,
    close: UbrkCloseFn,
}

/// Resolves Apple's unversioned ICU break-iterator symbols once from the dyld shared cache.
fn icu() -> Option<&'static Icu> {
    static ICU: OnceLock<Option<Icu>> = OnceLock::new();
    ICU.get_or_init(|| {
        // SAFETY: NUL-terminated absolute path to Apple's system ICU in the dyld shared cache;
        // `RTLD_LOCAL` avoids exposing symbols globally, and the handle is intentionally kept for
        // the process lifetime so cached function pointers stay valid.
        let handle = unsafe { dlopen(c"/usr/lib/libicucore.A.dylib".as_ptr(), RTLD_LAZY | RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is non-null, each symbol name is NUL-terminated, and Apple compiles
        // `libicucore` with `--disable-renaming` using the standard `unicode/ubrk.h` C ABI.
        unsafe {
            let load = |name: &CStr| -> Option<*mut c_void> {
                let sym = dlsym(handle, name.as_ptr());
                (!sym.is_null()).then_some(sym)
            };
            let open = load(c"ubrk_open")?;
            let set_text = load(c"ubrk_setText")?;
            let next = load(c"ubrk_next")?;
            let close = load(c"ubrk_close")?;
            Some(Icu {
                open: std::mem::transmute::<*mut c_void, UbrkOpenFn>(open),
                set_text: std::mem::transmute::<*mut c_void, UbrkSetTextFn>(set_text),
                next: std::mem::transmute::<*mut c_void, UbrkNextFn>(next),
                close: std::mem::transmute::<*mut c_void, UbrkCloseFn>(close),
            })
        }
    })
    .as_ref()
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum LangSlot {
    Th = 0,
    Lo = 1,
    Km = 2,
    My = 3,
    Ja = 4,
    Root = 5,
}

impl LangSlot {
    const COUNT: usize = 6;

    fn from_language(language: &str) -> Self {
        match language {
            "th" => Self::Th,
            "lo" => Self::Lo,
            "km" => Self::Km,
            "my" => Self::My,
            "ja" => Self::Ja,
            _ => Self::Root,
        }
    }

    fn locale(self) -> &'static CStr {
        match self {
            Self::Th => c"th",
            Self::Lo => c"lo",
            Self::Km => c"km",
            Self::My => c"my",
            Self::Ja => c"ja",
            Self::Root => c"",
        }
    }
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

/// Thread-local reusable ICU break iterators (one per dictionary language).
/// `UBreakIterator` is not thread-safe; keeping one cache per thread avoids both mutex contention
/// and per-run iterator initialization while allocating nothing on ASCII-only threads.
struct IteratorCache {
    /// `None` = uninitialized; `Some(None)` = ICU failed to open the iterator for this locale.
    slots: [Option<Option<OwnedBreakIterator>>; LangSlot::COUNT],
    utf16: Vec<u16>,
    units: Vec<usize>,
}

impl IteratorCache {
    fn new() -> Self {
        Self {
            slots: [const { None }; LangSlot::COUNT],
            utf16: Vec::new(),
            units: Vec::new(),
        }
    }
}

thread_local! {
    static CACHE: RefCell<Option<IteratorCache>> = const { RefCell::new(None) };
}

/// Static empty UTF-16 buffer used to detach cached `UBreakIterator`s after each call so no
/// iterator ever retains a pointer into the reusable `utf16` scratch `Vec`.
static EMPTY_U16: [u16; 1] = [0];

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

/// System ICU (`UBRK_WORD`) word boundaries in `text` for `language`, as strictly ascending UTF-8
/// byte offsets past `0`. Returns `None` if `libicucore` or the locale iterator is unavailable.
fn word_bounds(text: &str, language: &str) -> Option<Vec<usize>> {
    const UBRK_WORD: i32 = 1;
    const UBRK_DONE: i32 = -1;

    if text.is_empty() {
        return Some(Vec::new());
    }
    let icu = icu()?;
    let slot_kind = LangSlot::from_language(language);

    CACHE.with_borrow_mut(|cell| {
        let cache = cell.get_or_insert_with(IteratorCache::new);
        let slot_idx = slot_kind as usize;
        // Skip UTF-16 encoding when ICU already failed to open this locale on this thread.
        if matches!(cache.slots[slot_idx], Some(None)) {
            return None;
        }

        let result = (|| {
            cache.utf16.clear();
            cache.utf16.extend(text.encode_utf16());
            let utf16_len = i32::try_from(cache.utf16.len()).ok()?;
            let max_unit = cache.utf16.len();

            let slot = &mut cache.slots[slot_idx];
            let it = match slot {
                Some(Some(existing)) => {
                    let it = existing.raw;
                    let mut status = 0i32;
                    // SAFETY: `it` is a live `UBreakIterator` and `cache.utf16` stays pinned until
                    // `DetachGuard` detaches or closes it below.
                    unsafe { (icu.set_text)(it, cache.utf16.as_ptr(), utf16_len, &mut status) };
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
                    let mut status = 0i32;
                    // SAFETY: `slot_kind.locale()` is a NUL-terminated `'static` C string and
                    // `cache.utf16` stays valid until `DetachGuard` detaches or closes it below.
                    let raw = unsafe {
                        (icu.open)(
                            UBRK_WORD,
                            slot_kind.locale().as_ptr(),
                            cache.utf16.as_ptr(),
                            utf16_len,
                            &mut status,
                        )
                    };
                    // ICU's warnings are negative (e.g. locale fallback) and failures positive (`U_FAILURE`).
                    let created = if raw.is_null() || status > 0 {
                        if !raw.is_null() {
                            // SAFETY: an iterator ICU allocated despite failing is still ours to close.
                            unsafe { (icu.close)(raw) };
                        }
                        None
                    } else {
                        Some(OwnedBreakIterator { raw, close: icu.close })
                    };
                    slot.insert(created).as_ref()?.raw
                }
            };

            {
                let _detach = DetachGuard {
                    slot,
                    set_text: icu.set_text,
                };
                cache.units.clear();
                let mut last = 0usize;
                loop {
                    // SAFETY: `it` is a live iterator currently bound to `cache.utf16`.
                    let at = unsafe { (icu.next)(it) };
                    if at == UBRK_DONE {
                        break;
                    }
                    if at > 0 {
                        let unit = (at as usize).min(max_unit);
                        if unit > last {
                            cache.units.push(unit);
                            last = unit;
                        }
                    }
                }
            }

            Some(super::utf16_to_utf8_offsets(text, &cache.units))
        })();

        trim_scratch(cache);
        result
    })
}