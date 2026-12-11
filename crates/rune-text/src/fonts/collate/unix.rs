//! Linux and non-Apple Unix locale-aware name collation.
//!
//! Resolves the richest thread-safe platform collator available at runtime without linking any
//! collation tables or mutating process-global state (`setlocale` is never called):
//! 1. **System ICU (`libicui18n.so.<ver>` via `dlopen`):** uses `ucol_open` + `UCOL_SECONDARY`
//!    (case- and width-insensitive, accent-sensitive) + `UCOL_NUMERIC_COLLATION = UCOL_ON` +
//!    `ucol_strcollUTF8`, supporting every CLDR locale even in containers that only have
//!    `C.UTF-8` installed, with zero heap allocation per comparison.
//! 2. **POSIX per-thread `locale_t` (`newlocale` / `strcoll_l` / `freelocale`):** splits inputs
//!    into alternating ASCII digit runs and locale-lowercased text chunks (NUL-safe) whenever
//!    a genuine non-POSIX UTF-8 collation locale is installed for the chosen language.
//! 3. **Pure-Rust fallback (`super::fallback`):** used automatically when neither `libicui18n`
//!    nor a non-`C`/`POSIX` locale is installed (e.g. minimal containers or static musl).

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::cmp::Ordering;
use std::ffi::{CStr, c_void};
use std::fmt::Write as _;
use std::sync::OnceLock;

use super::fallback;

/// Stable ICU `UColAttribute` / `UColAttributeValue` values from `unicode/ucol.h`.
const UCOL_STRENGTH: i32 = 5;
const UCOL_NUMERIC_COLLATION: i32 = 7;
const UCOL_SECONDARY: i32 = 1;
const UCOL_ON: i32 = 17;

/// Major ICU versions probed in descending order (`libicui18n.so.<ver>`).
const ICU_MAJOR_MIN: u32 = 58;
const ICU_MAJOR_MAX: u32 = 85;

type UCollator = c_void;
type UColOpen = unsafe extern "C" fn(*const libc::c_char, *mut i32) -> *mut UCollator;
type UColClose = unsafe extern "C" fn(*mut UCollator);
type UColSetAttribute = unsafe extern "C" fn(*mut UCollator, i32, i32, *mut i32);
type UColStrcollUtf8 = unsafe extern "C" fn(
    *const UCollator,
    *const libc::c_char,
    i32,
    *const libc::c_char,
    i32,
    *mut i32,
) -> i32;

struct Icu {
    open: UColOpen,
    close: UColClose,
    set_attribute: UColSetAttribute,
    strcoll_utf8: UColStrcollUtf8,
}

// SAFETY: `Icu` holds plain function pointers from a `dlopen` handle intentionally kept resident
// for the lifetime of the process.
unsafe impl Send for Icu {}
// SAFETY: ICU's C collation API is thread-safe when each thread owns its own `UCollator`.
unsafe impl Sync for Icu {}

struct IcuCollator {
    icu: &'static Icu,
    raw: *mut UCollator,
}

impl IcuCollator {
    fn open(icu: &'static Icu, locale: *const libc::c_char) -> Option<Self> {
        let mut status = 0i32;
        // SAFETY: `locale` is either null (ICU default locale) or a valid NUL-terminated C string.
        let raw = unsafe { (icu.open)(locale, &mut status) };
        if raw.is_null() || status > 0 {
            if !raw.is_null() {
                // SAFETY: `raw` was returned non-null by `ucol_open` and is not used again.
                unsafe { (icu.close)(raw) };
            }
            return None;
        }
        let coll = Self { icu, raw };
        let mut attr_status = 0i32;
        // SAFETY: `coll.raw` is a live `UCollator` owned exclusively by this thread.
        unsafe {
            (icu.set_attribute)(coll.raw, UCOL_STRENGTH, UCOL_SECONDARY, &mut attr_status);
            if attr_status <= 0 {
                (icu.set_attribute)(coll.raw, UCOL_NUMERIC_COLLATION, UCOL_ON, &mut attr_status);
            }
        }
        (attr_status <= 0).then_some(coll)
    }

    fn compare(&self, a: &str, b: &str) -> Option<Ordering> {
        let a_len = i32::try_from(a.len()).ok()?;
        let b_len = i32::try_from(b.len()).ok()?;
        let a_ptr = if a.is_empty() {
            c"".as_ptr()
        } else {
            a.as_ptr().cast::<libc::c_char>()
        };
        let b_ptr = if b.is_empty() {
            c"".as_ptr()
        } else {
            b.as_ptr().cast::<libc::c_char>()
        };
        let mut status = 0i32;
        // SAFETY: `self.raw` is a live thread-local `UCollator`; `a_ptr`/`b_ptr` are valid for
        // `a_len`/`b_len` UTF-8 bytes through the call.
        let order = unsafe { (self.icu.strcoll_utf8)(self.raw, a_ptr, a_len, b_ptr, b_len, &mut status) };
        (status <= 0).then(|| order.cmp(&0))
    }

    /// Rejects `en_US_POSIX` / byte-order collation where `'Z' < 'a'` or `'z' < 'é'`.
    fn is_linguistic(&self) -> bool {
        self.compare("a", "Z") == Some(Ordering::Less) && self.compare("é", "z") == Some(Ordering::Less)
    }
}

impl Drop for IcuCollator {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was opened by `self.icu.open` (whose library stays loaded for
        // process lifetime) and is closed exactly once here.
        unsafe { (self.icu.close)(self.raw) };
    }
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
    let open_name = resolve("ucol_open");
    let close_name = resolve("ucol_close");
    let attr_name = resolve("ucol_setAttribute");
    let cmp_name = resolve("ucol_strcollUTF8");
    // SAFETY: each `*_name` ends with a single trailing NUL byte and no interior NULs; `handle`
    // is a live `libicui18n` handle whose exports follow `unicode/ucol.h`'s stable C ABI.
    unsafe {
        Some(Icu {
            open: load_sym(handle, CStr::from_bytes_with_nul(&open_name).ok()?)?,
            close: load_sym(handle, CStr::from_bytes_with_nul(&close_name).ok()?)?,
            set_attribute: load_sym(handle, CStr::from_bytes_with_nul(&attr_name).ok()?)?,
            strcoll_utf8: load_sym(handle, CStr::from_bytes_with_nul(&cmp_name).ok()?)?,
        })
    }
}

fn try_dlopen_icu(soname: &CStr, suffix: Option<u32>) -> Option<Icu> {
    // SAFETY: `soname` is NUL-terminated; `RTLD_LOCAL` avoids polluting global symbol lookup.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return None;
    }
    if let Some(icu) = suffix.and_then(|v| load_icu_syms(handle, Some(v))).or_else(|| load_icu_syms(handle, None)) {
        // Intentionally leak `handle` so thread-local `IcuCollator::drop` remains valid at exit.
        return Some(icu);
    }
    // SAFETY: `handle` is non-null from `dlopen` above and no symbols from it are retained.
    let _ = unsafe { libc::dlclose(handle) };
    None
}

fn icu() -> Option<&'static Icu> {
    static ICU: OnceLock<Option<Icu>> = OnceLock::new();
    ICU.get_or_init(|| {
        // One buffer for every versioned soname probe.
        let mut soname = String::with_capacity(24);
        for ver in (ICU_MAJOR_MIN..=ICU_MAJOR_MAX).rev() {
            soname.clear();
            write!(soname, "libicui18n.so.{ver}\0").ok();
            if let Ok(cstr) = CStr::from_bytes_with_nul(soname.as_bytes())
                && let Some(found) = try_dlopen_icu(cstr, Some(ver))
            {
                return Some(found);
            }
        }
        try_dlopen_icu(c"libicui18n.so", None)
    })
    .as_ref()
}

// `libc` 0.2 exports `newlocale`/`freelocale`/`locale_t`/`LC_COLLATE_MASK` on Unix targets but
// omits POSIX.1-2008 `strcoll_l`, so declare the standard `<string.h>` symbol directly.
unsafe extern "C" {
    fn strcoll_l(
        s1: *const libc::c_char,
        s2: *const libc::c_char,
        locale: libc::locale_t,
    ) -> libc::c_int;
}

struct PosixLocale(libc::locale_t);

impl PosixLocale {
    fn try_open(name: &CStr) -> Option<Self> {
        // SAFETY: `name` is NUL-terminated; passing null `base` creates an independent `locale_t`
        // without touching process-global `setlocale` state.
        let raw = unsafe { libc::newlocale(libc::LC_COLLATE_MASK, name.as_ptr(), std::ptr::null_mut()) };
        if raw.is_null() {
            return None;
        }
        let loc = Self(raw);
        // Reject `C`, `POSIX`, `C.UTF-8`, and musl's byte-wise `strcmp` stub.
        // SAFETY: `loc.0` is a live `locale_t` and all literals are NUL-terminated UTF-8.
        let is_linguistic = unsafe {
            strcoll_l(c"a".as_ptr(), c"Z".as_ptr(), loc.0) < 0
                && strcoll_l(c"é".as_ptr(), c"z".as_ptr(), loc.0) < 0
        };
        is_linguistic.then_some(loc)
    }

    fn compare_text(&self, a: &str, b: &str, turkish: bool, buf_a: &mut Vec<u8>, buf_b: &mut Vec<u8>) -> Ordering {
        // Split on interior NUL bytes so embedded `\0` neither truncates nor fails comparison.
        let mut sa = a.split('\0');
        let mut sb = b.split('\0');
        loop {
            match (sa.next(), sb.next()) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some(xa), Some(xb)) => {
                    buf_a.clear();
                    fallback::push_lowercase(xa, turkish, buf_a);
                    buf_a.push(0);
                    buf_b.clear();
                    fallback::push_lowercase(xb, turkish, buf_b);
                    buf_b.push(0);
                    // SAFETY: `self.0` is a live thread-local `locale_t`; both buffers are
                    // NUL-terminated (source segments had no `\0` and lowercasing adds none).
                    let order = unsafe {
                        strcoll_l(
                            buf_a.as_ptr().cast::<libc::c_char>(),
                            buf_b.as_ptr().cast::<libc::c_char>(),
                            self.0,
                        )
                    };
                    if order != 0 {
                        return order.cmp(&0);
                    }
                }
            }
        }
    }

    fn compare_natural(&self, a: &str, b: &str, turkish: bool, buf_a: &mut Vec<u8>, buf_b: &mut Vec<u8>) -> Ordering {
        let (mut ra, mut rb) = (a, b);
        loop {
            match (next_chunk(&mut ra), next_chunk(&mut rb)) {
                (None, None) => return Ordering::Equal,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
                (Some(Chunk::Digits(da)), Some(Chunk::Digits(db))) => {
                    let order = fallback::cmp_digits(da, db);
                    if order != Ordering::Equal {
                        return order;
                    }
                }
                (Some(Chunk::Digits(_)), Some(Chunk::Text(_))) => return Ordering::Less,
                (Some(Chunk::Text(_)), Some(Chunk::Digits(_))) => return Ordering::Greater,
                (Some(Chunk::Text(ta)), Some(Chunk::Text(tb))) => {
                    let order = self.compare_text(ta, tb, turkish, buf_a, buf_b);
                    if order != Ordering::Equal {
                        return order;
                    }
                }
            }
        }
    }
}

impl Drop for PosixLocale {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned non-null by `newlocale` and is freed once here.
        unsafe { libc::freelocale(self.0) };
    }
}

enum Chunk<'a> {
    Digits(&'a str),
    Text(&'a str),
}

fn next_chunk<'a>(rest: &mut &'a str) -> Option<Chunk<'a>> {
    let bytes = rest.as_bytes();
    let &first = bytes.first()?;
    if first.is_ascii_digit() {
        let end = bytes.iter().position(|b| !b.is_ascii_digit()).unwrap_or(bytes.len());
        let (head, tail) = rest.split_at(end);
        *rest = tail;
        Some(Chunk::Digits(head))
    } else {
        let end = bytes.iter().position(u8::is_ascii_digit).unwrap_or(bytes.len());
        let (head, tail) = rest.split_at(end);
        *rest = tail;
        Some(Chunk::Text(head))
    }
}

enum Backend {
    Icu(IcuCollator),
    Posix { loc: PosixLocale, turkish: bool },
    Fallback,
}

struct State {
    epoch: u64,
    tag: Option<String>,
    backend: Backend,
    buf_a: Vec<u8>,
    buf_b: Vec<u8>,
}

impl State {
    const fn empty() -> Self {
        Self {
            epoch: u64::MAX,
            tag: None,
            backend: Backend::Fallback,
            buf_a: Vec::new(),
            buf_b: Vec::new(),
        }
    }

    fn refresh(&mut self, now: u64) {
        self.epoch = now;
        let chosen = super::super::language::chosen_tag();
        self.backend = open_backend(chosen.as_deref());
        // Keep the chosen tag (or environment locale when unset) for the pure-Rust fallback path.
        self.tag = chosen.or_else(env_language_tag);
    }
}

fn env_language_tag() -> Option<String> {
    for key in ["LC_ALL", "LC_COLLATE", "LANG"] {
        if let Some(val) = rune_core::env::var(key)
            && !val.trim().is_empty()
        {
            return fallback::parse_posix_lang(&val);
        }
    }
    None
}

fn open_backend(tag: Option<&str>) -> Backend {
    if let Some(icu) = icu() {
        let opened = match tag {
            Some(t) => fallback::bcp47_to_icu_id(t)
                .and_then(|id| IcuCollator::open(icu, id.as_ptr().cast::<libc::c_char>())),
            None => IcuCollator::open(icu, std::ptr::null()),
        };
        if let Some(coll) = opened
            && coll.is_linguistic()
        {
            return Backend::Icu(coll);
        }
        // When no explicit language is set and the environment resolves to `en_US_POSIX` (`C`),
        // prefer CLDR root (`""`) so Latin diacritics still collate linguistically.
        if tag.is_none()
            && let Some(root) = IcuCollator::open(icu, c"".as_ptr())
            && root.is_linguistic()
        {
            return Backend::Icu(root);
        }
    }

    match tag {
        Some(t) => {
            for candidate in fallback::posix_locale_candidates(t) {
                if let Ok(cstr) = CStr::from_bytes_with_nul(&candidate)
                    && let Some(loc) = PosixLocale::try_open(cstr)
                {
                    return Backend::Posix {
                        loc,
                        turkish: fallback::uses_turkish_case(Some(t)),
                    };
                }
            }
        }
        None => {
            if let Some(loc) = PosixLocale::try_open(c"") {
                let env_tag = env_language_tag();
                return Backend::Posix {
                    loc,
                    turkish: fallback::uses_turkish_case(env_tag.as_deref()),
                };
            }
        }
    }

    Backend::Fallback
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State::empty()) };
}

pub(super) fn collate(a: &str, b: &str) -> Ordering {
    STATE.with_borrow_mut(|state| {
        let now = super::super::language::epoch();
        if state.epoch != now {
            state.refresh(now);
        }
        match &state.backend {
            Backend::Icu(coll) => coll
                .compare(a, b)
                .unwrap_or_else(|| fallback::compare(a, b, state.tag.as_deref())),
            Backend::Posix { loc, turkish } => {
                loc.compare_natural(a, b, *turkish, &mut state.buf_a, &mut state.buf_b)
            }
            Backend::Fallback => fallback::compare(a, b, state.tag.as_deref()),
        }
    })
}
