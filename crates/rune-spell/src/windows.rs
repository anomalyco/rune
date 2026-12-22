//! Windows' spell checking API: one checker per chosen dictionary (`super::languages`), made on
//! each thread that checks and made again when the choice changes.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;

use rune_core::com::{ComInterface, ComPtr, Guid, HResult, IUnknownVtbl, co_create};
use rune_win32::Win32::Globalization::{
    CORRECTIVE_ACTION, CORRECTIVE_ACTION_GET_SUGGESTIONS, CORRECTIVE_ACTION_REPLACE,
    GetLocaleInfoEx, GetUserPreferredUILanguages, LOCALE_SENGLISHDISPLAYNAME, MUI_LANGUAGE_NAME,
};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use rune_win32::core::{BOOL, PCWSTR, PWSTR};

const CLSID_SPELL_CHECKER_FACTORY: Guid = Guid::from_u128(0x7ab36653_1796_484b_bdfa_e74f1db7c1dc);

#[repr(C)]
#[allow(non_snake_case)]
struct IEnumStringVtbl {
    base: IUnknownVtbl,
    Next: unsafe extern "system" fn(*mut c_void, u32, *mut PWSTR, *mut u32) -> HResult,
    _skip: usize,
    _reset: usize,
    _clone: usize,
}
struct IEnumString;
// SAFETY: `IEnumStringVtbl` matches the canonical 7-slot `IEnumString` ABI.
unsafe impl ComInterface for IEnumString {
    type Vtbl = IEnumStringVtbl;
    const IID: Guid = Guid::from_u128(0x00000101_0000_0000_c000_000000000046);
}

#[repr(C)]
#[allow(non_snake_case)]
struct ISpellCheckerFactoryVtbl {
    base: IUnknownVtbl,
    SupportedLanguages: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    IsSupported: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut BOOL) -> HResult,
    CreateSpellChecker: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HResult,
}
struct ISpellCheckerFactory;
// SAFETY: `ISpellCheckerFactoryVtbl` matches the canonical 6-slot `ISpellCheckerFactory` ABI.
unsafe impl ComInterface for ISpellCheckerFactory {
    type Vtbl = ISpellCheckerFactoryVtbl;
    const IID: Guid = Guid::from_u128(0x8e018a9d_2415_4677_bf08_794ea61f94bb);
}

#[repr(C)]
#[allow(non_snake_case)]
struct ISpellCheckerVtbl {
    base: IUnknownVtbl,
    _language_tag: usize,
    Check: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HResult,
    Suggest: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut *mut c_void) -> HResult,
    Add: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    _rest: [usize; 10],
}
struct ISpellChecker;
// SAFETY: `ISpellCheckerVtbl` matches the canonical 17-slot `ISpellChecker` ABI.
unsafe impl ComInterface for ISpellChecker {
    type Vtbl = ISpellCheckerVtbl;
    const IID: Guid = Guid::from_u128(0xb6fd0b71_e2bc_4653_8d05_f197e412770b);
}

#[repr(C)]
#[allow(non_snake_case)]
struct IEnumSpellingErrorVtbl {
    base: IUnknownVtbl,
    Next: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
}
struct IEnumSpellingError;
// SAFETY: `IEnumSpellingErrorVtbl` matches the canonical 4-slot `IEnumSpellingError` ABI.
unsafe impl ComInterface for IEnumSpellingError {
    type Vtbl = IEnumSpellingErrorVtbl;
    const IID: Guid = Guid::from_u128(0x803e3bd4_2828_4410_8290_418d1d73c762);
}

#[repr(C)]
#[allow(non_snake_case)]
struct ISpellingErrorVtbl {
    base: IUnknownVtbl,
    StartIndex: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    Length: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    CorrectiveAction: unsafe extern "system" fn(*mut c_void, *mut CORRECTIVE_ACTION) -> HResult,
    _replacement: usize,
}
struct ISpellingError;
// SAFETY: `ISpellingErrorVtbl` matches the canonical 7-slot `ISpellingError` ABI.
unsafe impl ComInterface for ISpellingError {
    type Vtbl = ISpellingErrorVtbl;
    const IID: Guid = Guid::from_u128(0xb7c82d61_fbe8_4b47_9b27_6c0d2e0de0a3);
}

const _: () = {
    assert!(size_of::<IEnumStringVtbl>() == 7 * size_of::<usize>());
    assert!(size_of::<ISpellCheckerFactoryVtbl>() == 6 * size_of::<usize>());
    assert!(size_of::<ISpellCheckerVtbl>() == 17 * size_of::<usize>());
    assert!(size_of::<IEnumSpellingErrorVtbl>() == 4 * size_of::<usize>());
    assert!(size_of::<ISpellingErrorVtbl>() == 7 * size_of::<usize>());
};

struct CoGuard(bool);

impl Drop for CoGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances a successful `CoInitializeEx` (`S_OK` / `S_FALSE`) on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Each check is a cross-process call per misspelled word: lines go to the checker thread.
pub(super) const OFF_THREAD: bool = true;

/// A thread's checkers, for the generation they were made in.
struct Checkers {
    generation: u64,
    list: Vec<ComPtr<ISpellChecker>>,
}

thread_local! {
    // Never released: releasing the checkers' out-of-process provider as the thread exits can
    // wait on it forever, holding the process open. A changed choice makes new ones while the
    // thread runs, where releasing the old ones is safe.
    static FACTORY: std::mem::ManuallyDrop<Option<ComPtr<ISpellCheckerFactory>>> = std::mem::ManuallyDrop::new(factory());
    static CHECKERS: std::mem::ManuallyDrop<RefCell<Checkers>> =
        const { std::mem::ManuallyDrop::new(RefCell::new(Checkers { generation: u64::MAX, list: Vec::new() })) };
}

#[cfg(test)]
static FACTORY_INITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn factory_init_count() -> usize {
    FACTORY_INITS.load(std::sync::atomic::Ordering::Acquire)
}

fn factory() -> Option<ComPtr<ISpellCheckerFactory>> {
    #[cfg(test)]
    FACTORY_INITS.fetch_add(1, std::sync::atomic::Ordering::Release);
    // SAFETY: The window's thread already has an apartment; a headless one may not.
    let hr = HResult(unsafe { CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) });
    let needs_uninit = match hr {
        HResult::S_OK | HResult::S_FALSE => true,
        HResult::RPC_E_CHANGED_MODE => false,
        _ => return None,
    };
    let com = CoGuard(needs_uninit);
    // SAFETY: COM is initialized on this thread (or already initialized in another apartment).
    let created = unsafe { co_create::<ISpellCheckerFactory>(&CLSID_SPELL_CHECKER_FACTORY, CLSCTX_INPROC_SERVER) }.ok();
    if created.is_some() {
        // Keep the apartment count alive alongside the `ManuallyDrop` factory/checker refs so
        // Windows TLS teardown never calls `CoUninitialize` under the loader lock while live COM
        // references stay intentionally unreleased; on failure (or unwind), `com` drops here.
        std::mem::forget(com);
    }
    created
}

/// Drops this thread's cached `ISpellChecker` instances while the COM apartment thread remains
/// alive, resetting the generation sentinel so the next check recreates them lazily.
///
/// Safe on any live thread (the `rune-spell` worker or a UI thread resting after `suggest` /
/// `learn`)—never during thread-exit TLS teardown, where releasing the out-of-process
/// spellcheck provider can deadlock.
pub(super) fn clear_checkers_current_thread() {
    let dropped = CHECKERS
        .try_with(|checkers| {
            checkers.try_borrow_mut().ok().map(|mut checkers| {
                checkers.generation = u64::MAX;
                std::mem::take(&mut checkers.list)
            })
        })
        .ok()
        .flatten();
    drop(dropped);
}

/// Runs `f` over this thread's checkers for the chosen dictionaries.
fn with_checkers<T>(f: impl FnOnce(&[ComPtr<ISpellChecker>]) -> T) -> T {
    super::register_rest_hook_once();
    CHECKERS.with(|checkers| {
        let mut checkers = checkers.borrow_mut();
        let generation = super::generation();
        if checkers.generation != generation {
            let list = FACTORY.with(|factory| {
                let Some(factory) = &**factory else { return Vec::new() };
                super::languages()
                    .into_iter()
                    .filter_map(|tag| {
                        let wide = to_wide(&tag);
                        let mut out = ptr::null_mut();
                        // SAFETY: the factory is this thread's, and `wide` outlives its call.
                        let hr = unsafe { (factory.vtbl().CreateSpellChecker)(factory.as_raw(), wide.as_ptr(), &mut out) };
                        // SAFETY: `CreateSpellChecker` succeeded and transferred one owned reference.
                        hr.is_ok().then(|| unsafe { ComPtr::<ISpellChecker>::from_raw(out) }).flatten()
                    })
                    .collect()
            });
            *checkers = Checkers { generation, list };
        }
        f(&checkers.list)
    })
}

/// The dictionaries Windows has: those of the languages added in Settings › Time & language.
pub(super) fn available() -> Vec<String> {
    FACTORY.with(|factory| {
        let Some(factory) = &**factory else { return Vec::new() };
        let mut out = ptr::null_mut();
        // SAFETY: the factory is this thread's; `out` receives an owned `IEnumString`.
        let hr = unsafe { (factory.vtbl().SupportedLanguages)(factory.as_raw(), &mut out) };
        if hr.is_err() {
            return Vec::new();
        }
        // SAFETY: `SupportedLanguages` succeeded and transferred one owned reference.
        let Some(list) = (unsafe { ComPtr::<IEnumString>::from_raw(out) }) else {
            return Vec::new();
        };
        // SAFETY: `list` is a live enumerator on this thread.
        unsafe { strings(&list) }
    })
}

/// The user's display languages, most preferred first.
pub(super) fn preferred() -> Vec<String> {
    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: the first call sizes the buffer the second fills; the buffer outlives both.
    unsafe {
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, ptr::null_mut(), &mut len) == 0 || len == 0 {
            return Vec::new();
        }
        let mut buffer = vec![0u16; len as usize];
        if GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len) == 0 {
            return Vec::new();
        }
        buffer.split(|&c| c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
    }
}

/// The language's English name, "French (France)".
pub(super) fn english_name(tag: &str) -> String {
    let name = to_wide(tag);
    let mut buffer = [0u16; 128];
    // SAFETY: `name` and `buffer` outlive the call, which writes at most the buffer's length.
    let len = unsafe { GetLocaleInfoEx(name.as_ptr(), LOCALE_SENGLISHDISPLAYNAME, buffer.as_mut_ptr(), buffer.len() as i32) };
    if len <= 1 {
        return tag.to_owned();
    }
    String::from_utf16_lossy(&buffer[..len as usize - 1])
}

/// `tag`'s name in `locale`'s language from the ICU in Windows, as Chromium's
/// `Intl.DisplayNames(locale, { type: "language" })` asks its own: full length, dialect names.
pub(super) fn name_in(tag: &str, locale: &str) -> Option<String> {
    let icu = icu()?;
    let (locale, tag) = (icu_id(locale)?, icu_id(tag)?);
    let mut contexts = [UDISPCTX_LENGTH_FULL, UDISPCTX_DIALECT_NAMES, UDISPCTX_NO_SUBSTITUTE];
    let mut buffer = [0u16; 256];
    let mut error = 0;
    // SAFETY: icu.dll's C API with NUL-terminated ids, a context array and a buffer that outlive
    // the calls; the display names object is closed before returning.
    let len = unsafe {
        let names = (icu.open)(locale.as_ptr(), contexts.as_mut_ptr(), contexts.len() as i32, &mut error);
        if names.is_null() || error > 0 {
            return None;
        }
        let len = (icu.name)(names, tag.as_ptr(), buffer.as_mut_ptr(), buffer.len() as i32, &mut error);
        (icu.close)(names);
        len
    };
    (error <= 0 && len > 0 && len as usize <= buffer.len()).then(|| String::from_utf16_lossy(&buffer[..len as usize]))
}

/// Sorts `items` by their names as `locale` sorts text, with ICU's collator, as
/// `String.localeCompare` does. False, leaving them as they were, where there's no collator.
pub(super) fn sort_in<T>(items: &mut [(String, T)], locale: &str) -> bool {
    let (Some(icu), Some(locale)) = (icu(), icu_id(locale)) else { return false };
    let mut error = 0;
    // SAFETY: icu.dll's C API; `Collator` closes the collator, unwinding out of the sort included.
    let collator = unsafe { (icu.collator)(locale.as_ptr(), &mut error) };
    if collator.is_null() || error > 0 {
        return false;
    }
    let collator = Collator { at: collator, icu };
    if items.len() < 2 {
        return true;
    }
    let mut a_buf = Vec::new();
    let mut b_buf = Vec::new();
    let mut order: Vec<usize> = (0..items.len()).collect();
    rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| {
        a_buf.clear();
        a_buf.extend(items[a].0.encode_utf16());
        b_buf.clear();
        b_buf.extend(items[b].0.encode_utf16());
        // SAFETY: the collator is live, and the strings outlive the call.
        let ord = unsafe {
            (icu.collate)(
                collator.at,
                a_buf.as_ptr(),
                a_buf.len() as i32,
                b_buf.as_ptr(),
                b_buf.len() as i32,
            )
        };
        ord < 0 || (ord == 0 && a < b)
    });
    super::sort::apply_permutation(items, &mut order);
    true
}

/// An open ICU collator, closed when dropped so a panic in the sort doesn't leak it.
struct Collator<'a> {
    at: Opaque,
    icu: &'a Icu,
}

impl Drop for Collator<'_> {
    fn drop(&mut self) {
        // SAFETY: `at` was opened by this `icu` and is closed once, here, and used no more.
        unsafe { (self.icu.close_collator)(self.at) };
    }
}

const UDISPCTX_DIALECT_NAMES: i32 = 1;
const UDISPCTX_LENGTH_FULL: i32 = 0x200;
const UDISPCTX_NO_SUBSTITUTE: i32 = 0x301;

type Opaque = *mut std::ffi::c_void;

/// The few calls of icu.dll (Windows 10 1903 and later) these use, loaded on first use.
struct Icu {
    open: unsafe extern "C" fn(*const u8, *mut i32, i32, *mut i32) -> Opaque,
    name: unsafe extern "C" fn(Opaque, *const u8, *mut u16, i32, *mut i32) -> i32,
    close: unsafe extern "C" fn(Opaque),
    collator: unsafe extern "C" fn(*const u8, *mut i32) -> Opaque,
    collate: unsafe extern "C" fn(Opaque, *const u16, i32, *const u16, i32) -> i32,
    close_collator: unsafe extern "C" fn(Opaque),
}

// SAFETY: the function pointers are plain exports of a module that stays loaded.
unsafe impl Send for Icu {}
// SAFETY: as above; ICU's C API is thread-safe for separately opened objects.
unsafe impl Sync for Icu {}

fn icu() -> Option<&'static Icu> {
    use rune_win32::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    static ICU: std::sync::OnceLock<Option<Icu>> = std::sync::OnceLock::new();
    ICU.get_or_init(|| {
        let dll: Vec<u16> = "icu.dll".encode_utf16().chain([0]).collect();
        // SAFETY: loads a system DLL from System32, kept for the process, and reads exports whose
        // C signatures are ICU's stable API (uldn_openForContext, uldn_localeDisplayName,
        // uldn_close, ucol_open, ucol_strcoll, ucol_close).
        unsafe {
            let module = LoadLibraryExW(dll.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if module.is_null() {
                return None;
            }
            Some(Icu {
                open: export(module, c"uldn_openForContext")?,
                name: export(module, c"uldn_localeDisplayName")?,
                close: export(module, c"uldn_close")?,
                collator: export(module, c"ucol_open")?,
                collate: export(module, c"ucol_strcoll")?,
                close_collator: export(module, c"ucol_close")?,
            })
        }
    })
    .as_ref()
}

/// Export `name` of `module` as the function pointer type `F`.
///
/// # Safety
/// `F` must be a function pointer type with the export's exact signature.
unsafe fn export<F: Copy>(module: rune_win32::Win32::Foundation::HMODULE, name: &std::ffi::CStr) -> Option<F> {
    // SAFETY: the module is loaded; the name is NUL-terminated.
    let found = unsafe { rune_win32::Win32::System::LibraryLoader::GetProcAddress(module, name.as_ptr().cast()) }?;
    // SAFETY: per this function's contract, both are function pointers of the same size.
    Some(unsafe { std::mem::transmute_copy::<unsafe extern "system" fn() -> isize, F>(&found) })
}

/// A BCP 47 tag as an ICU locale id (`en-029` as `en_029`), NUL-terminated.
fn icu_id(tag: &str) -> Option<Vec<u8>> {
    tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_').then(|| tag.bytes().map(|b| if b == b'-' { b'_' } else { b }).chain([0]).collect())
}

/// Reads a COM string list to its end.
///
/// # Safety
/// `list` must be a live enumerator on this thread.
unsafe fn strings(list: &ComPtr<IEnumString>) -> Vec<String> {
    let mut found = Vec::new();
    loop {
        let mut one: PWSTR = ptr::null_mut();
        let mut fetched = 0u32;
        // SAFETY: per this function's contract; each string handed over is freed once read.
        unsafe {
            let hr = (list.vtbl().Next)(list.as_raw(), 1, &mut one, &mut fetched);
            if hr.is_err() || fetched == 0 || one.is_null() {
                break;
            }
            let mut len = 0usize;
            while *one.add(len) != 0 {
                len += 1;
            }
            found.extend(String::from_utf16(std::slice::from_raw_parts(one, len)).ok());
            CoTaskMemFree(one.cast());
        }
    }
    found
}

pub(super) fn misspelled(text: &str) -> Vec<(usize, usize)> {
    if !super::has_checkable_word(text) {
        return Vec::new();
    }
    with_checkers(|checkers| {
        // A word is misspelled when every dictionary says so, as Chromium's multilingual checking.
        let mut lists = checkers.iter().map(|checker| check(checker, text));
        let Some(first) = lists.next() else { return Vec::new() };
        // Narrowed in place: no new list per dictionary.
        lists.fold(first, |mut found, other| {
            found.retain(|range| other.contains(range));
            found
        })
    })
}

/// One dictionary's misspelled words in `text`, as byte ranges.
fn check(checker: &ComPtr<ISpellChecker>, text: &str) -> Vec<(usize, usize)> {
    // Each UTF-16 unit's byte offset, and the text's end.
    let mut bytes = Vec::with_capacity(text.len() + 1);
    for (i, c) in text.char_indices() {
        bytes.extend(std::iter::repeat_n(i, c.len_utf16()));
    }
    bytes.push(text.len());
    let mut found = Vec::new();
    let wide = to_wide(text);
    // SAFETY: the checker is this thread's, and `wide` outlives the call.
    unsafe {
        let mut raw_errors = ptr::null_mut();
        if (checker.vtbl().Check)(checker.as_raw(), wide.as_ptr(), &mut raw_errors).is_err() {
            return found;
        }
        let Some(errors) = ComPtr::<IEnumSpellingError>::from_raw(raw_errors) else {
            return found;
        };
        loop {
            let mut raw_error = ptr::null_mut();
            if (errors.vtbl().Next)(errors.as_raw(), &mut raw_error).is_err() {
                break;
            }
            let Some(error) = ComPtr::<ISpellingError>::from_raw(raw_error) else { break };
            // A repeated word ("the the") is a delete: Chromium leaves it unmarked.
            let mut action: CORRECTIVE_ACTION = 0;
            if (error.vtbl().CorrectiveAction)(error.as_raw(), &mut action).is_err()
                || (action != CORRECTIVE_ACTION_GET_SUGGESTIONS && action != CORRECTIVE_ACTION_REPLACE)
            {
                continue;
            }
            let (mut start, mut len) = (0u32, 0u32);
            if (error.vtbl().StartIndex)(error.as_raw(), &mut start).is_err()
                || (error.vtbl().Length)(error.as_raw(), &mut len).is_err()
            {
                continue;
            }
            let (a, b) = (start as usize, start as usize + len as usize);
            if let (Some(&a), Some(&b)) = (bytes.get(a), bytes.get(b))
                && a < b
            {
                found.push((a, b));
            }
        }
    }
    found
}

pub(super) fn suggest(word: &str) -> Vec<String> {
    if !super::has_checkable_word(word) {
        return Vec::new();
    }
    // One UTF-16 copy of the word for every dictionary, not one per dictionary.
    let word = to_wide(word);
    with_checkers(|checkers| {
        let mut found: Vec<String> = Vec::new();
        for checker in checkers {
            let mut raw = ptr::null_mut();
            // SAFETY: as in `check`; the list is read to its end on this thread.
            let more = unsafe {
                if (checker.vtbl().Suggest)(checker.as_raw(), word.as_ptr(), &mut raw).is_ok()
                    && let Some(list) = ComPtr::<IEnumString>::from_raw(raw)
                {
                    strings(&list)
                } else {
                    Vec::new()
                }
            };
            for s in more {
                if !found.contains(&s) {
                    found.push(s);
                }
            }
        }
        found
    })
}

pub(super) fn learn(word: &str) {
    if word.trim().is_empty() {
        return;
    }
    let word = to_wide(word);
    with_checkers(|checkers| {
        for checker in checkers {
            // SAFETY: the checker is this thread's, and the word outlives the call.
            let _hr = unsafe { (checker.vtbl().Add)(checker.as_raw(), word.as_ptr()) };
        }
    });
}
