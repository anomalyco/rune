//! Word and Southeast Asian line-break boundaries in Thai, Lao, Khmer, Burmese, Chinese and
//! Japanese from Linux's system ICU (`libicuuc.so.<ver>` or `libicuuc.so` loaded via `dlopen`),
//! mirroring Apple's `libicucore.A.dylib` (`segmenter/macos.rs`) and Windows' `icu.dll`
//! (`segmenter/win32.rs`) backends. Parley takes `ubrk_open(UBRK_WORD, ...)` boundaries (filtered
//! for UAX #14 LB9/LB21) for both word navigation inside those runs and line-break opportunities
//! in Thai, Lao, Khmer and Burmese (`engine::analyze`), while double-click and word
//! movement take `UBRK_WORD` boundaries from [`words`]. The default Linux build therefore links
//! none of ICU4X's complex-script word or line dictionaries (~3.8 MB: ~2.0 MB CJK word data plus
//! ~1.8 MB Thai/Lao/Khmer/Burmese word and line data).
//!
//! ASCII, Latin, and other non-complex scripts stay on ICU4X's rule-based segmenter
//! (`WordSegmenter::new_for_non_complex_scripts`) and never `dlopen` `libicuuc.so` or spawn a
//! thread. Complex-script runs (`th`, `lo`, `km`, `my`, `ja`) load `libicuuc.so` once via
//! `OnceLock` and open thread-local `UBRK_WORD` iterators synchronously on demand, guaranteeing
//! exact first-use CJK double-click word selection and Southeast Asian line wrapping (including
//! Burmese `၏` word navigation) with zero stale cached Parley layouts. On minimal containers
//! without `libicuuc.so`, `OnceLock` latches `None` once and all calls fall back cleanly to
//! ICU4X's rule-based segmenter.
//!
//! Once loaded, each thread caches per-locale `UBreakIterator` instances via `ubrk_setText`
//! (detaching back to `EMPTY_U16` via `DetachGuard`, evicting immediately if detach fails),
//! falling back cleanly to `ubrk_open`/`ubrk_close` when `ubrk_setText` is not exported. The
//! opt-in `segmenter-dictionaries` feature links ICU4X's word and line dictionaries instead
//! (useful for minimal or air-gapped containers without system ICU).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_void};
use std::fmt::Write as _;
use std::sync::OnceLock;

const UBRK_WORD: i32 = 1;
const UBRK_DONE: i32 = -1;
/// Major ICU versions probed in descending order (`libicuuc.so.<ver>`), matching
/// `fonts/collate/unix.rs`.
const ICU_MAJOR_MIN: u32 = 58;
const ICU_MAJOR_MAX: u32 = 85;
/// Retain reusable per-thread scratch up to these capacities before shrinking after an unusually
/// large complex-script run.
const MAX_SCRATCH_UTF16: usize = 4096;
const MAX_SCRATCH_UNITS: usize = 1024;

/// Process-wide `libicuuc.so` break-iterator exports, loaded lazily on the first complex-script
/// query.
static ICU: OnceLock<Option<Icu>> = OnceLock::new();

/// Static empty UTF-16 buffer used to detach cached `UBreakIterator`s after each call so no
/// iterator ever retains a pointer into the reusable `utf16` scratch `Vec`.
static EMPTY_U16: [u16; 1] = [0];

/// Registers Linux's system ICU (`libicuuc.so`) word and Southeast Asian line-break segmenter
/// with Parley, once per process. Spawns zero threads and loads zero shared libraries; pure
/// ASCII/Latin launches never touch `libicuuc.so`.
pub(crate) fn install() {
}

/// Appends the word boundaries strictly inside `text` (ascending UTF-8 byte offsets) for one
/// dictionary language (`th`, `lo`, `km`, `my`, or `ja`).
///
/// Mirrors `segmenter/macos.rs` by querying `libicuuc.so`'s `UBRK_WORD` (`1`) iterator
/// synchronously on demand so Parley gets both exact first-use CJK/Burmese word navigation
/// boundaries (preserving Burmese `၏` boundaries that `UBRK_LINE` omits) and UAX #14 Southeast
/// Asian line-break opportunities (after LB9/LB21 filtering), falling back gracefully (leaving
/// `out` untouched) when `libicuuc.so` is unavailable.
pub(super) fn dictionary_words(text: &str, language: &str, out: &mut Vec<usize>) -> bool {
    if text.is_empty() {
        return true;
    }
    let Some(bounds) = word_bounds(text, language) else {
        return false;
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
    true
}

/// `text`'s word boundaries as strictly ascending UTF-8 byte offsets past `0`, ending with
/// `text.len()` (empty for empty `text`). ASCII and non-complex scripts stay on ICU4X's rule-based
/// segmenter without ever loading `libicuuc.so`; multi-scalar complex-script runs delegate their
/// strictly interior boundaries synchronously on demand to `ubrk_open(UBRK_WORD, ...)` with that
/// script's dictionary locale, falling back to rule-based boundaries when `libicuuc.so` is absent.
pub(crate) fn words(text: &str) -> Vec<usize> {
    super::words_with_complex_segmenter(text, |run, language, out| {
        let Some(bounds) = word_bounds(run, language) else {
            return false;
        };
        out.extend(bounds);
        true
    })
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
    set_text: Option<UbrkSetTextFn>,
    next: UbrkNextFn,
    close: UbrkCloseFn,
}

/// Loads symbol `name` from `handle` as function pointer type `F`.
///
/// # Safety
/// `handle` must be a live non-null `dlopen` handle, and `F` must match the exact C ABI signature
/// of the exported symbol `name`.
unsafe fn load_sym<F: Copy>(handle: *mut c_void, name: &CStr) -> Option<F> {
    // SAFETY: `handle` is live and `name` is NUL-terminated.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: per caller's contract `sym` matches `F`, and POSIX guarantees function pointers fit
    // in `*mut c_void`.
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&sym) })
}

fn load_icu_syms(handle: *mut c_void, suffix: Option<u32>) -> Option<Icu> {
    // Exact upper bound: `_` + up to 10 `u32` digits + the trailing NUL, so no regrowth.
    let resolve = |base: &str| -> Vec<u8> {
        let mut s = String::with_capacity(base.len() + 12);
        s.push_str(base);
        if let Some(ver) = suffix {
            write!(s, "_{ver}").ok();
        }
        s.push('\0');
        s.into_bytes()
    };
    let open_name = resolve("ubrk_open");
    let set_text_name = resolve("ubrk_setText");
    let next_name = resolve("ubrk_next");
    let close_name = resolve("ubrk_close");
    // SAFETY: each `*_name` ends with a single trailing NUL byte and no interior NULs; `handle`
    // is a live `libicuuc` handle whose exports follow `unicode/ubrk.h`'s stable C ABI.
    unsafe {
        Some(Icu {
            open: load_sym(handle, CStr::from_bytes_with_nul(&open_name).ok()?)?,
            set_text: load_sym(handle, CStr::from_bytes_with_nul(&set_text_name).ok()?),
            next: load_sym(handle, CStr::from_bytes_with_nul(&next_name).ok()?)?,
            close: load_sym(handle, CStr::from_bytes_with_nul(&close_name).ok()?)?,
        })
    }
}

fn try_dlopen_icu(soname: &CStr, suffix: Option<u32>) -> Option<Icu> {
    // SAFETY: `soname` is NUL-terminated; `RTLD_LOCAL` avoids polluting global symbol lookup.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return None;
    }
    if let Some(icu) = suffix
        .and_then(|v| load_icu_syms(handle, Some(v)))
        .or_else(|| load_icu_syms(handle, None))
    {
        // Intentionally leak `handle` so thread-local `OwnedBreakIterator::drop` remains valid at
        // process exit.
        return Some(icu);
    }
    // SAFETY: `handle` is non-null from `dlopen` above and no symbols from it are retained.
    let _ = unsafe { libc::dlclose(handle) };
    None
}

/// Resolves system ICU break-iterator exports once: Android NDK `libicu.so` first on Android
/// (API 31+, unversioned C ABI), then `libicuuc.so.<ver>` and `libicuuc.so`.
fn icu() -> Option<&'static Icu> {
    ICU.get_or_init(|| {
        #[cfg(target_os = "android")]
        if let Some(found) = try_dlopen_icu(c"libicu.so", None) {
            return Some(found);
        }
        // One buffer for every versioned soname probe.
        let mut soname = String::with_capacity(24);
        for ver in (ICU_MAJOR_MIN..=ICU_MAJOR_MAX).rev() {
            soname.clear();
            write!(soname, "libicuuc.so.{ver}\0").ok();
            if let Ok(cstr) = CStr::from_bytes_with_nul(soname.as_bytes())
                && let Some(found) = try_dlopen_icu(cstr, Some(ver))
            {
                return Some(found);
            }
        }
        try_dlopen_icu(c"libicuuc.so", None)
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

/// Thread-local reusable ICU break iterators (one per complex-script dictionary language).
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

rune_core::tls::thread_local! {
    static CACHE: RefCell<Option<IteratorCache>> = const { RefCell::new(None) };
}

/// Opens a fresh `UBreakIterator` for `slot` bound to `utf16`.
///
/// # Safety
/// `utf16` must stay live and unmodified until the returned iterator is detached via
/// `ubrk_setText` or dropped.
unsafe fn open_iterator(
    api: &Icu,
    slot: LangSlot,
    utf16: &[u16],
    utf16_len: i32,
) -> Option<OwnedBreakIterator> {
    let mut status = 0i32;
    // SAFETY: `slot.locale()` is a NUL-terminated `'static` C string and `utf16` stays live per
    // the caller contract.
    let raw = unsafe {
        (api.open)(
            UBRK_WORD,
            slot.locale().as_ptr(),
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

/// Fallback path when `ubrk_setText` is unavailable.
fn word_bounds_uncached(api: &Icu, text: &str, slot: LangSlot) -> Option<Vec<usize>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let utf16_len = i32::try_from(utf16.len()).ok()?;
    // SAFETY: `owned` is declared after `utf16` and dropped explicitly below before `utf16` ends.
    let owned = unsafe { open_iterator(api, slot, &utf16, utf16_len) }?;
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

/// Fast path reusing a thread-local per-locale `UBreakIterator` via `ubrk_setText` and detaching
/// back to `EMPTY_U16` after each call.
fn word_bounds_cached(
    api: &Icu,
    set_text: UbrkSetTextFn,
    text: &str,
    slot_kind: LangSlot,
) -> Option<Vec<usize>> {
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
                    let created = unsafe { open_iterator(api, slot_kind, &cache.utf16, utf16_len) };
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

/// Linux system ICU (`UBRK_WORD`) word boundaries in `text` for `language`, as strictly ascending
/// UTF-8 byte offsets past `0`. Returns `None` if `libicuuc.so` or the locale iterator is
/// unavailable.
fn word_bounds(text: &str, language: &str) -> Option<Vec<usize>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let api = icu()?;
    let slot = LangSlot::from_language(language);
    match api.set_text {
        Some(set_text) => word_bounds_cached(api, set_text, text, slot),
        None => word_bounds_uncached(api, text, slot),
    }
}

#[cfg(test)]
pub(super) fn icu_available_for_test() -> bool {
    icu().is_some()
}

#[cfg(test)]
pub(super) fn word_bounds_uncached_for_test(text: &str, language: &str) -> Option<Vec<usize>> {
    icu().and_then(|api| word_bounds_uncached(api, text, LangSlot::from_language(language)))
}

#[cfg(test)]
pub(super) fn try_dlopen_for_test(soname: &CStr, suffix: Option<u32>) -> bool {
    try_dlopen_icu(soname, suffix).is_some()
}