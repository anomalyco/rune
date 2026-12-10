//! Platform-independent Windows notification helpers: XML 1.0 escaping, permission-error mapping,
//! post gating, WinRT apartment-init balancing, `AppUserModelId` registry value updates, event
//! registration token detachment, and bounded toast click-handler retention. Compiled on Windows
//! and in tests on every host so logic runs deterministically without WinRT or registry mutation.

use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;

use super::{DEFAULT_CLICK_RETENTION, Identity, MAX_CLICK_RETENTION, Permission};

/// Win32/COM `S_OK` (`0x0000_0000`).
pub(crate) const HRESULT_S_OK: i32 = 0;
/// Win32/COM `S_FALSE` (`0x0000_0001`).
pub(crate) const HRESULT_S_FALSE: i32 = 1;
/// `HRESULT_FROM_WIN32(ERROR_NOT_FOUND)` (`0x8007_0490`), returned by `ToastNotifier::Setting()`
/// when a newly registered `AppUserModelID` has no per-app `Notifications\Settings\<AUMID>` key
/// yet.
pub(crate) const HRESULT_ERROR_NOT_FOUND: i32 = 0x8007_0490_u32 as i32;
/// `RPC_E_CHANGED_MODE` (`0x8001_0106`), returned by `RoInitialize` / `CoInitializeEx` when the
/// calling thread already belongs to an apartment with a different concurrency model.
pub(crate) const HRESULT_RPC_E_CHANGED_MODE: i32 = 0x8001_0106_u32 as i32;

/// Maps an error `HRESULT` from `ToastNotifier::Setting()` to [`Permission`].
///
/// Windows creates `HKCU\...\Notifications\Settings\<AUMID>` lazily on the first toast delivery,
/// so a newly registered sender (fresh install, dev build, or secondary profile) yields
/// `ERROR_NOT_FOUND` (`0x8007_0490`). Because Windows enables notifications by default for a
/// registered `AppUserModelID`, `ERROR_NOT_FOUND` maps to [`Permission::Allowed`] while every
/// other failure maps to [`Permission::Unavailable`].
pub(crate) const fn permission_from_setting_error_code(hr: i32) -> Permission {
    if hr == HRESULT_ERROR_NOT_FOUND {
        Permission::Allowed
    } else {
        Permission::Unavailable
    }
}

/// Outcome of calling `RoInitialize` (or `CoInitializeEx`) on the current thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApartmentInit {
    /// Returned `S_OK` or `S_FALSE` (non-negative `HRESULT`); caller incremented the thread's
    /// apartment reference count and must balance with a matching uninitialize call.
    InitializedNeedsUninit,
    /// Returned `RPC_E_CHANGED_MODE`; the thread already has an active apartment in another
    /// concurrency model, so WinRT calls can proceed and caller must NOT uninitialize.
    AlreadyInitializedOtherMode,
    /// Initialization failed with another error `HRESULT`; WinRT is unavailable and caller must
    /// NOT uninitialize.
    Failed,
}

/// Classifies a `RoInitialize` / `CoInitializeEx` `HRESULT` under COM/WinRT's balancing contract.
pub(crate) const fn classify_apartment_init(hr: i32) -> ApartmentInit {
    if hr >= 0 {
        ApartmentInit::InitializedNeedsUninit
    } else if hr == HRESULT_RPC_E_CHANGED_MODE {
        ApartmentInit::AlreadyInitializedOtherMode
    } else {
        ApartmentInit::Failed
    }
}

/// RAII guard that runs `uninit` on drop only when the matching apartment initialization returned
/// `S_OK` or `S_FALSE` (non-negative `HRESULT`).
///
/// `!Send` via `PhantomData<*const ()>` so uninitialization always runs on the thread that
/// initialized the apartment.
#[must_use = "dropping the apartment guard immediately uninitializes the WinRT apartment"]
pub(crate) struct ApartmentGuard<F: FnOnce()> {
    uninit: Option<F>,
    _not_send: PhantomData<*const ()>,
}

impl<F: FnOnce()> ApartmentGuard<F> {
    /// Enters the calling thread's apartment via `init` (returning a raw `HRESULT` value) and
    /// schedules `uninit` on drop only for `S_OK` / `S_FALSE`.
    ///
    /// Returns `Some` with no teardown callback on `RPC_E_CHANGED_MODE`, and `None` on any other
    /// failure `HRESULT`.
    pub(crate) fn enter(init: impl FnOnce() -> i32, uninit: F) -> Option<Self> {
        match classify_apartment_init(init()) {
            ApartmentInit::InitializedNeedsUninit => Some(Self {
                uninit: Some(uninit),
                _not_send: PhantomData,
            }),
            ApartmentInit::AlreadyInitializedOtherMode => Some(Self {
                uninit: None,
                _not_send: PhantomData,
            }),
            ApartmentInit::Failed => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn needs_uninit(&self) -> bool {
        self.uninit.is_some()
    }
}

impl<F: FnOnce()> Drop for ApartmentGuard<F> {
    fn drop(&mut self) {
        if let Some(uninit) = self.uninit.take() {
            uninit();
        }
    }
}

/// Returns the display name recorded for `identity`, falling back to `identity.id` when empty.
pub(crate) fn display_name(identity: &Identity) -> &str {
    if identity.name.is_empty() {
        identity.id.as_str()
    } else {
        identity.name.as_str()
    }
}

/// Writes `DisplayName` and, when `identity.icon` is `Some`, updates `IconUri`.
///
/// When `identity.icon` is `None`, any existing `IconUri` registry value (for example one written
/// by an installer) is left untouched instead of being removed.
pub(crate) fn write_app_id_values<E>(
    identity: &Identity,
    mut set_string: impl FnMut(&str, &str) -> Result<(), E>,
    format_err: impl Fn(&str, E) -> String,
) -> Result<(), String> {
    set_string("DisplayName", display_name(identity)).map_err(|e| format_err("DisplayName", e))?;
    if let Some(icon) = &identity.icon {
        let uri = icon.to_string_lossy();
        set_string("IconUri", uri.as_ref()).map_err(|e| format_err("IconUri", e))?;
    }
    Ok(())
}

/// Minimum configurable Windows toast click-handler retention cap.
const MIN_CLICK_RETENTION: usize = 1;

/// Returns whether `post()` should proceed to `ToastNotifier::Show` for the mapped [`Permission`]
/// from `ToastNotifier::Setting()`.
///
/// Only `Allowed` (including `ERROR_NOT_FOUND` for freshly registered `AppUserModelID`s that have
/// no per-app settings key yet) and `Provisional` proceed; `Denied` and `Unavailable` return
/// `false` so callers can distinguish suppressed notifications from delivered ones.
pub(crate) const fn should_post_for_permission(permission: Permission) -> bool {
    permission.is_allowed()
}

/// Returns whether `c` is a legal XML 1.0 `Char` (W3C XML 1.0 §2.2:
/// `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`).
///
/// Rust `char` already excludes UTF-16 surrogates (`U+D800..=U+DFFF`) and code points above
/// `U+10FFFF`, leaving illegal C0 controls (below `0x20` except `\t`, `\n`, `\r`) and the BMP
/// noncharacters `U+FFFE` and `U+FFFF`.
pub(crate) const fn is_xml_1_0_char(c: char) -> bool {
    matches!(
        c as u32,
        0x09 | 0x0A | 0x0D | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x1_0000..=0x10_FFFF
    )
}

/// Zero-allocation `Display` adapter that XML-escapes text for Windows Toast elements and
/// attributes while stripping XML 1.0 illegal characters and DEL/C1 controls.
pub(crate) struct XmlEscaped<'a>(pub(crate) &'a str);

impl fmt::Display for XmlEscaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Kept characters are written as whole runs; only an escape or a stripped character
        // breaks a run, so plain text costs one `write_str` instead of one `write_char` each.
        let s = self.0;
        let mut start = 0;
        for (i, c) in s.char_indices() {
            let replacement = match c {
                '&' => "&amp;",
                '<' => "&lt;",
                '>' => "&gt;",
                '"' => "&quot;",
                '\'' => "&apos;",
                c if is_xml_1_0_char(c) && (!c.is_control() || matches!(c, '\t' | '\n' | '\r')) => continue,
                _ => "",
            };
            f.write_str(&s[start..i])?;
            f.write_str(replacement)?;
            start = i + c.len_utf8();
        }
        f.write_str(&s[start..])
    }
}

/// Escapes text for Windows Toast XML elements and attributes, stripping XML 1.0 illegal
/// characters (`U+FFFE`, `U+FFFF`, and illegal C0 controls) as well as DEL / C1 control characters
/// (`U+007F..=U+009F`), while preserving `\t`, `\n`, and `\r`.
#[cfg(test)]
pub(crate) fn escape_xml(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len());
    write!(out, "{}", XmlEscaped(s)).ok();
    out
}

/// Clamps a requested Windows click-handler retention limit into `1..=MAX_CLICK_RETENTION`.
pub(crate) const fn clamp_click_retention(limit: usize) -> usize {
    if limit < MIN_CLICK_RETENTION {
        MIN_CLICK_RETENTION
    } else if limit > MAX_CLICK_RETENTION {
        MAX_CLICK_RETENTION
    } else {
        limit
    }
}

/// Tracks a WinRT event registration token (`i64` in `windows` 0.62) so `Activated` is detached at
/// most once across explicit cleanup and `Drop`.
#[derive(Debug)]
pub(crate) struct EventToken {
    token: Option<i64>,
}

impl EventToken {
    pub(crate) const fn new(token: i64) -> Self {
        Self { token: Some(token) }
    }

    /// Consumes the stored registration token once, passing it to `remove` if still attached.
    pub(crate) fn detach_with(&mut self, remove: impl FnOnce(i64)) {
        if let Some(token) = self.token.take() {
            remove(token);
        }
    }

    #[cfg(test)]
    pub(crate) const fn is_attached(&self) -> bool {
        self.token.is_some()
    }
}

/// One tracked Windows toast handle paired with its notification id and Windows toast tag.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TrackedToast<T> {
    pub(crate) id: String,
    pub(crate) tag: String,
    pub(crate) handle: T,
}

/// Bounded FIFO store of active Windows toast handles kept alive for their `Activated` callbacks.
///
/// Mutating operations return displaced [`TrackedToast`] values instead of dropping them in place
/// so callers release mutex locks before invoking WinRT `RemoveActivated` / COM release (avoiding
/// deadlocks with in-flight `Activated` callbacks).
#[derive(Debug)]
pub(crate) struct PostedTracker<T> {
    entries: VecDeque<TrackedToast<T>>,
    limit: usize,
}

impl<T> PostedTracker<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            limit: DEFAULT_CLICK_RETENTION,
        }
    }

    #[cfg(test)]
    pub(crate) const fn limit(&self) -> usize {
        self.limit
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Updates the retention cap (clamped to `1..=MAX_CLICK_RETENTION`) and returns any oldest
    /// entries evicted by shrinking the cap, in FIFO eviction order.
    pub(crate) fn set_limit(&mut self, limit: usize) -> (usize, Vec<TrackedToast<T>>) {
        let clamped = clamp_click_retention(limit);
        self.limit = clamped;
        // The oldest entries past the cap, front first, collected into an exact-size `Vec`.
        let excess = self.entries.len().saturating_sub(clamped);
        let evicted = self.entries.drain(..excess).collect();
        (clamped, evicted)
    }

    /// Inserts a newly posted toast, replacing any existing entry with the same `tag` before
    /// enforcing the retention cap (so replacing a toast at capacity never evicts an unrelated
    /// older toast).
    ///
    /// Returns every displaced entry (replaced same-tag entries first, then oldest evicted
    /// entries) for post-lock detachment.
    pub(crate) fn insert(&mut self, id: String, tag: String, handle: T) -> Vec<TrackedToast<T>> {
        let mut displaced = self.remove_tag(&tag);
        while self.entries.len() >= self.limit {
            if let Some(old) = self.entries.pop_front() {
                displaced.push(old);
            }
        }
        self.entries.push_back(TrackedToast { id, tag, handle });
        displaced
    }

    /// Removes and returns all tracked entries matching `tag`.
    pub(crate) fn remove_tag(&mut self, tag: &str) -> Vec<TrackedToast<T>> {
        let mut removed = Vec::new();
        let mut idx = 0;
        while idx < self.entries.len() {
            if self.entries[idx].tag == tag {
                if let Some(old) = self.entries.remove(idx) {
                    removed.push(old);
                }
            } else {
                idx += 1;
            }
        }
        removed
    }

    /// Resolves the original notification `id` for `tag`, if still tracked.
    pub(crate) fn id_for_tag(&self, tag: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|entry| entry.tag == tag)
            .map(|entry| entry.id.as_str())
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
