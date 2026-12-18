//! Windows IANA time zone backend backed by `icu.dll` (`ucal_*`, Windows 10 1903+), lazily loaded
//! from `System32` on first non-UTC lookup and paired with a cached constant-offset span table.

#![allow(unsafe_code)]

use core::ffi::{CStr, c_char, c_void};
use std::sync::{Arc, Mutex, OnceLock};

use super::{MAX_OS_DATE_SECS, OffsetSpan, SpanCache, TimeZoneError};

const MAX_OS_DATE_MS: f64 = 8.64e15;
const UCAL_GREGORIAN: i32 = 1;
const UCAL_ZONE_OFFSET: i32 = 15;
const UCAL_DST_OFFSET: i32 = 16;
const UCAL_TZ_TRANSITION_NEXT: i32 = 0;
const UCAL_TZ_TRANSITION_PREVIOUS_INCLUSIVE: i32 = 3;

type Opaque = *mut c_void;

struct Icu {
    open: unsafe extern "C" fn(*const u16, i32, *const c_char, i32, *mut i32) -> Opaque,
    close: unsafe extern "C" fn(Opaque),
    set_millis: unsafe extern "C" fn(Opaque, f64, *mut i32),
    get: unsafe extern "C" fn(Opaque, i32, *mut i32) -> i32,
    canonical_id: unsafe extern "C" fn(*const u16, i32, *mut u16, i32, *mut i8, *mut i32) -> i32,
    transition_date: unsafe extern "C" fn(Opaque, i32, *mut f64, *mut i32) -> i8,
}

// SAFETY: `icu.dll` stays loaded for the process and its `ucal_*` exports are plain function pointers
// that are thread-safe when each query opens its own `UCalendar` handle.
unsafe impl Send for Icu {}
// SAFETY: same as `Send`.
unsafe impl Sync for Icu {}

fn icu() -> Option<&'static Icu> {
    use rune_win32::Win32::System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
    static ICU: OnceLock<Option<Icu>> = OnceLock::new();
    ICU.get_or_init(|| {
        let dll: Vec<u16> = "icu.dll\0".encode_utf16().collect();
        // SAFETY: loads `icu.dll` strictly from `System32` and resolves stable ICU4C `ucal_*`
        // exports; the handle stays loaded for the lifetime of the process.
        unsafe {
            let module = LoadLibraryExW(
                dll.as_ptr(),
                core::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if module.is_null() {
                return None;
            }
            Some(Icu {
                open: export(module, c"ucal_open")?,
                close: export(module, c"ucal_close")?,
                set_millis: export(module, c"ucal_setMillis")?,
                get: export(module, c"ucal_get")?,
                canonical_id: export(module, c"ucal_getCanonicalTimeZoneID")?,
                transition_date: export(module, c"ucal_getTimeZoneTransitionDate")?,
            })
        }
    })
    .as_ref()
}

/// # Safety
/// `F` must match the exact C ABI signature of `name` in `icu.dll`.
unsafe fn export<F: Copy>(
    module: rune_win32::Win32::Foundation::HMODULE,
    name: &CStr,
) -> Option<F> {
    // SAFETY: `module` is a loaded HMODULE and `name` is NUL-terminated.
    let found = unsafe {
        rune_win32::Win32::System::LibraryLoader::GetProcAddress(module, name.as_ptr().cast())
    }?;
    // SAFETY: caller guarantees `F` matches the resolved function pointer signature; both are
    // pointer-sized function pointers.
    Some(unsafe { core::mem::transmute_copy::<unsafe extern "system" fn() -> isize, F>(&found) })
}

struct CalGuard<'a> {
    icu: &'a Icu,
    ptr: Opaque,
}

impl Drop for CalGuard<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was returned by `ucal_open` and has not been closed yet.
        unsafe { (self.icu.close)(self.ptr) };
    }
}

#[derive(Clone)]
pub(super) struct WindowsTz {
    utf16: Arc<[u16]>,
    cache: Arc<Mutex<SpanCache>>,
}

pub(super) fn open(id: &str) -> Result<WindowsTz, TimeZoneError> {
    let icu = icu().ok_or(TimeZoneError::Unavailable)?;
    let utf16: Vec<u16> = id.encode_utf16().collect();
    let len = i32::try_from(utf16.len()).map_err(|_| TimeZoneError::InvalidName)?;
    let mut out = [0u16; 128];
    let mut is_sys = 0i8;
    let mut err = 0i32;
    // SAFETY: `utf16` has `len` UTF-16 units; `out` has capacity 128; `is_sys` and `err` are valid
    // out-pointers for the duration of the call.
    let written = unsafe {
        (icu.canonical_id)(
            utf16.as_ptr(),
            len,
            out.as_mut_ptr(),
            out.len() as i32,
            &mut is_sys,
            &mut err,
        )
    };
    if err > 0 || written <= 0 || is_sys == 0 {
        return Err(TimeZoneError::InvalidName);
    }
    Ok(WindowsTz {
        utf16: Arc::from(utf16),
        cache: Arc::new(Mutex::new(SpanCache::default())),
    })
}

impl WindowsTz {
    pub(super) fn span_at(&self, utc_secs: i64) -> Result<OffsetSpan, TimeZoneError> {
        if utc_secs < -MAX_OS_DATE_SECS || utc_secs > MAX_OS_DATE_SECS {
            return Err(TimeZoneError::OutOfRange);
        }
        if let Some(hit) = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(utc_secs)
        {
            return Ok(hit);
        }
        let icu = icu().ok_or(TimeZoneError::Unavailable)?;
        let len = i32::try_from(self.utf16.len()).map_err(|_| TimeZoneError::InvalidName)?;
        let mut err = 0i32;
        // SAFETY: `self.utf16` holds `len` UTF-16 units, locale is NUL-terminated ASCII, and `err`
        // is initialized to 0.
        let raw = unsafe {
            (icu.open)(
                self.utf16.as_ptr(),
                len,
                c"en_US".as_ptr(),
                UCAL_GREGORIAN,
                &mut err,
            )
        };
        if raw.is_null() || err > 0 {
            if !raw.is_null() {
                // SAFETY: `raw` was returned by `ucal_open` and will not be wrapped in `CalGuard`.
                unsafe { (icu.close)(raw) };
            }
            return Err(TimeZoneError::Unavailable);
        }
        let cal = CalGuard { icu, ptr: raw };
        err = 0;
        let ms = (utc_secs as f64) * 1_000.0;
        // SAFETY: `cal.ptr` is a live `UCalendar` and `err` is valid.
        let (zone_ms, dst_ms) = unsafe {
            (icu.set_millis)(cal.ptr, ms, &mut err);
            let z = (icu.get)(cal.ptr, UCAL_ZONE_OFFSET, &mut err);
            let d = (icu.get)(cal.ptr, UCAL_DST_OFFSET, &mut err);
            (z, d)
        };
        if err > 0 {
            return Err(TimeZoneError::OutOfRange);
        }
        let offset_secs = zone_ms
            .checked_add(dst_ms)
            .ok_or(TimeZoneError::OutOfRange)?
            / 1_000;
        let prev = query_transition(&cal, UCAL_TZ_TRANSITION_PREVIOUS_INCLUSIVE);
        let next = query_transition(&cal, UCAL_TZ_TRANSITION_NEXT);
        if prev.is_some_and(|s| s > utc_secs) || next.is_some_and(|e| e <= utc_secs) {
            return Ok(OffsetSpan {
                start: Some(utc_secs),
                end: utc_secs.checked_add(1),
                offset_secs,
            });
        }
        let span = OffsetSpan {
            start: prev,
            end: next,
            offset_secs,
        };
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(span);
        Ok(span)
    }
}

fn query_transition(cal: &CalGuard<'_>, kind: i32) -> Option<i64> {
    let mut tr = 0.0_f64;
    let mut err = 0i32;
    // SAFETY: `cal.ptr` is a live `UCalendar`; `tr` and `err` are valid out-pointers.
    let ok = unsafe { (cal.icu.transition_date)(cal.ptr, kind, &mut tr, &mut err) };
    (ok != 0 && err <= 0 && tr.is_finite() && tr.abs() <= MAX_OS_DATE_MS)
        .then(|| (tr as i64).div_euclid(1_000))
}
