//! Dedicated non-`Clone`, redacted, capacity-zeroizing secret text ownership ([`SecretString`])
//! and password-field model ([`SecretInput`]).
//!
//! Ordinary [`TextEdit`] carries `Clone`, a public `text: String` field, rich marks, blocks, and
//! undo history so general editors stay ergonomic; callers that previously constructed a plain
//! `TextEdit`, applied `.secure()` late, and cloned `.text` into `String` draft events risked
//! leaving un-zeroized plaintext copies alive across view state. [`SecretString`] and
//! [`SecretInput`] close that gap at the type level:
//!
//! - **Non-`Clone` / non-`Copy`:** secrets cannot be implicitly duplicated into application
//!   events or drafts. (Note: building a view element via `rune::secret_input` still creates one
//!   frame-scoped `TextEdit` clone inside `InputSpec`, matching `rune::text_input`, which is
//!   volatile-zeroized by `TextEdit::drop` at frame teardown.)
//! - **Redacted:** `Debug` always emits `"Secret(***)"` (never content, byte length, or caret
//!   offsets), and `Display` / `Deref<Target = str>` / `AsRef<str>` are intentionally absent.
//! - **Capacity-zeroizing:** every drop, clear, replace, truncate, and growth reallocation wipes
//!   the full previous heap allocation (`capacity()` bytes) via volatile writes and a `SeqCst`
//!   compiler fence (`crate::wipe`) before freeing it.
//! - **Scoped short-lived exposure:** callers inspect plaintext only through
//!   [`expose_secret`](SecretString::expose_secret) (for example at form submit), or transfer
//!   ownership without copying via [`SecretInput::take_secret`].
//! - **Explicit reveal toggle:** [`SecretVisibility`] models the eye toggle (`Hidden` vs
//!   `Revealed`), and [`SecretInput::with_display`] exposes revealed text by short-lived borrow
//!   with zero plaintext clone while preserving masking, redaction, and no-undo/copy/cut/IME
//!   protections.
//!
//! Legacy [`TextEdit::drop`] volatile wiping remains intact so existing late-`.secure()` call
//! sites stay protected while migrating incrementally.

use std::fmt;
use std::ops::Range;

use parley::Layout;
use rune_text::{Ink, TextFlow};
use zeroize::Zeroizing;

use crate::budget::EditOrigin;
use crate::history::EditKind;
use crate::{EditOutcome, Ime, InputBudget, KeyEvent, MULTILINE_SECURE_MASK, Masking, TextEdit, wipe};

/// Static bullet slice for zero-allocation single-line password masking up to 64 scalars.
const STATIC_BULLETS: &str =
    "••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••";
const STATIC_BULLET_COUNT: usize = 64;
const _: () = assert!(STATIC_BULLETS.len() == STATIC_BULLET_COUNT * '•'.len_utf8());

/// Constant-time-over-shared-content equality for byte slices: never exits early on the first
/// differing byte, and folds `a.len() ^ b.len()` into `diff`. Note that iteration stops at
/// `min(a.len(), b.len())`, so byte length differences are not hidden from a timing observer.
fn ct_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= usize::from(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

/// A secret longer than `usize::MAX` bytes, outlined so the edit paths carry no panic formatting.
#[cold]
#[inline(never)]
#[track_caller]
fn capacity_overflow() -> ! {
    panic!("SecretString capacity overflow")
}

/// Owned, non-`Clone`, redacted UTF-8 secret buffer whose full heap capacity is overwritten with
/// volatile zeros and a `SeqCst` compiler fence on drop, clear, replace, truncate, and any
/// growth reallocation.
///
/// Intentionally omits `Clone`, `Copy`, `Display`, `Deref`, `AsRef<str>`, and `Hash` so plaintext
/// cannot be silently copied, formatted into logs, or fed into un-keyed hashers.
#[derive(Default)]
pub struct SecretString {
    buf: String,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SecretString>();
};

impl SecretString {
    /// Creates an empty secret with zero heap allocation.
    pub const fn empty() -> Self {
        Self { buf: String::new() }
    }

    /// Wraps `text` as a secret. Passing an owned `String` transfers ownership with zero copy;
    /// passing a `&str` allocates exact capacity once without intermediate reallocation.
    pub fn new(text: impl Into<String>) -> Self {
        Self { buf: text.into() }
    }

    /// Creates an empty secret with at least `capacity` bytes pre-allocated.
    pub fn with_capacity(capacity: usize) -> Self {
        Self { buf: String::with_capacity(capacity) }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    /// UTF-8 byte length of the secret.
    pub fn len(&self) -> usize {
        self.buf.len()
    }

    /// Unicode scalar (`char`) count of the secret (for single-line bullet masking).
    pub fn char_count(&self) -> usize {
        if self.buf.is_ascii() { self.buf.len() } else { self.buf.chars().count() }
    }

    /// Allocated heap capacity in bytes (all of which is volatile-zeroed on clear/replace/drop).
    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    /// Grants short-lived read-only access to the plaintext inside `f` without cloning.
    #[inline]
    pub fn expose_secret<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        f(&self.buf)
    }

    /// Constant-time-over-content equality against another [`SecretString`].
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.buf.as_bytes())
    }

    /// Constant-time-over-content equality against a borrowed string slice.
    pub fn ct_eq_str(&self, other: &str) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.as_bytes())
    }

    /// Wipes the full previous allocation and installs `next`.
    pub fn replace(&mut self, next: impl Into<String>) {
        let next = next.into();
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Wipes the full previous allocation and moves `src`'s buffer in with zero copy, leaving
    /// `src` empty (zero capacity).
    pub fn replace_from(&mut self, src: &mut String) {
        let next = std::mem::take(src);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Replaces contents with `s`, reusing the wiped allocation in place when `s.len() <= capacity`
    /// or allocating an exact fresh buffer and wiping the old allocation before freeing it.
    pub fn replace_str(&mut self, s: &str) {
        if s.len() <= self.buf.capacity() {
            wipe(&mut self.buf);
            self.buf.push_str(s);
        } else {
            let mut next = String::with_capacity(s.len());
            next.push_str(s);
            wipe(&mut self.buf);
            self.buf = next;
        }
    }

    /// Replaces UTF-8 byte `range` with `replacement`. Allocates a fresh exact buffer and wipes
    /// the entire previous allocation before freeing it so neither growth reallocations nor
    /// trailing shrunk bytes ever leave plaintext in heap memory.
    ///
    /// # Panics
    /// Panics if `range` is out of bounds, inverted, or does not lie on UTF-8 char boundaries.
    #[track_caller]
    pub fn replace_range(&mut self, range: Range<usize>, replacement: &str) {
        assert!(
            range.start <= range.end && range.end <= self.buf.len(),
            "SecretString::replace_range out of bounds"
        );
        assert!(
            self.buf.is_char_boundary(range.start) && self.buf.is_char_boundary(range.end),
            "SecretString::replace_range not on UTF-8 char boundary"
        );
        if range.start == range.end && replacement.is_empty() {
            return;
        }
        if (self.buf.len() - (range.end - range.start)).checked_add(replacement.len()).is_none() {
            capacity_overflow();
        }
        // `concat` sizes its buffer to the exact sum up front, so it never reallocates.
        let next = [&self.buf[..range.start], replacement, &self.buf[range.end..]].concat();
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Appends `s`. When growth is required, copies into a newly allocated buffer and wipes the
    /// entire previous allocation before freeing it instead of calling `realloc`.
    #[track_caller]
    pub fn push_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        let Some(needed) = self.buf.len().checked_add(s.len()) else {
            capacity_overflow();
        };
        if needed <= self.buf.capacity() {
            self.buf.push_str(s);
            return;
        }
        let cap = self.buf.capacity().saturating_mul(2).max(needed);
        let mut next = String::with_capacity(cap);
        next.push_str(&self.buf);
        next.push_str(s);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Appends a single Unicode scalar, wiping the temporary stack UTF-8 encoding buffer even on
    /// unwind.
    #[track_caller]
    pub fn push(&mut self, ch: char) {
        let mut enc = Zeroizing::new([0u8; 4]);
        let s = ch.encode_utf8(enc.as_mut_slice());
        self.push_str(s);
    }

    /// Ensures room for at least `additional` more bytes without leaving un-wiped plaintext behind
    /// on reallocation.
    #[track_caller]
    pub fn reserve(&mut self, additional: usize) {
        let Some(needed) = self.buf.len().checked_add(additional) else {
            capacity_overflow();
        };
        if needed <= self.buf.capacity() {
            return;
        }
        let cap = self.buf.capacity().saturating_mul(2).max(needed);
        let mut next = String::with_capacity(cap);
        next.push_str(&self.buf);
        wipe(&mut self.buf);
        self.buf = next;
    }

    /// Shortens the secret to `new_len` bytes, wiping removed bytes from heap memory.
    ///
    /// # Panics
    /// Panics if `new_len` is not on a UTF-8 char boundary when `new_len < self.len()`.
    #[track_caller]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.buf.len() {
            self.replace_range(new_len..self.buf.len(), "");
        }
    }

    /// Volatile-zeroes the entire capacity and sets length to `0`, keeping the wiped allocation
    /// available for reuse.
    pub fn clear(&mut self) {
        wipe(&mut self.buf);
    }

    /// Volatile-zeroes the entire capacity and immediately frees the heap allocation.
    pub fn clear_and_shrink(&mut self) {
        wipe(&mut self.buf);
        self.buf = String::new();
    }

    /// Moves the secret out with zero copy, leaving [`SecretString::empty`] behind.
    pub fn take(&mut self) -> Self {
        Self { buf: std::mem::take(&mut self.buf) }
    }

    fn into_inner(mut self) -> String {
        std::mem::take(&mut self.buf)
    }
}

impl From<String> for SecretString {
    fn from(buf: String) -> Self {
        Self { buf }
    }
}

impl From<&str> for SecretString {
    fn from(s: &str) -> Self {
        let mut buf = String::with_capacity(s.len());
        buf.push_str(s);
        Self { buf }
    }
}

impl PartialEq for SecretString {
    fn eq(&self, other: &Self) -> bool {
        self.ct_eq(other)
    }
}

impl Eq for SecretString {}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        wipe(&mut self.buf);
    }
}

/// Explicit visibility state for a [`SecretInput`] (eye toggle).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SecretVisibility {
    /// Masked as per-character bullets (`•`) in single-line mode or [`MULTILINE_SECURE_MASK`] in
    /// multi-line mode.
    #[default]
    Hidden,
    /// Explicitly revealed as plain characters while keeping non-`Clone` ownership, redacted
    /// `Debug`, zeroized buffers, and disabled undo, copy, cut, and IME.
    Revealed,
}

impl SecretVisibility {
    pub const fn is_revealed(self) -> bool {
        matches!(self, Self::Revealed)
    }

    /// Toggles between [`Hidden`](Self::Hidden) and [`Revealed`](Self::Revealed), returning the
    /// new visibility.
    pub fn toggle(&mut self) -> Self {
        *self = match *self {
            Self::Hidden => Self::Revealed,
            Self::Revealed => Self::Hidden,
        };
        *self
    }
}

/// Dedicated non-`Clone`, redacted, always-secure editing model for passwords, tokens, and keys.
///
/// Always initialized in secure mode from birth (never late-`.secure()`), with no `Clone`, no
/// `Display`, no `Hash`, and no public `.text` field. Inspect plaintext only inside
/// [`expose_secret`](Self::expose_secret) or move ownership out via
/// [`take_secret`](Self::take_secret). Defaults to single-line mode.
///
/// **Memoization.** `Hash` is intentionally omitted (matching [`SecretString`]) so revealed
/// plaintext is never fed into un-keyed hashers. Key `memo` views on
/// `(secret.revision(), secret.visibility(), secret.is_focused(), secret.selection_range())`.
///
/// **Drop wiping.** Dropping `SecretInput` drops its inner [`TextEdit`], whose `Drop` impl
/// performs a single volatile full-capacity wipe and cancels composition.
pub struct SecretInput {
    inner: TextEdit,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SecretInput>();
};

impl Default for SecretInput {
    fn default() -> Self {
        Self::empty()
    }
}

impl SecretInput {
    /// Creates an empty single-line secret input with zero heap allocation.
    pub fn empty() -> Self {
        let mut inner = TextEdit::new(String::new()).secure();
        inner.content_rev.reset();
        Self { inner }
    }

    /// Creates a single-line secret input initialized from `secret` (zero copy when given an
    /// owned [`SecretString`] or `String`). Preserves any embedded line breaks so callers can
    /// chain [`.multiline()`](Self::multiline) for multi-line keys or recovery phrases.
    pub fn new(secret: impl Into<SecretString>) -> Self {
        let text = secret.into().into_inner();
        let mut inner = TextEdit::new(text).secure();
        inner.content_rev.reset();
        Self { inner }
    }

    /// Configures single-line password mode (the default): per-character bullet mask and line
    /// breaks stripped on user input/paste.
    pub fn single_line(mut self) -> Self {
        self.set_single_line(true);
        self
    }

    /// Configures multi-line secret mode (for keys/tokens): fixed [`MULTILINE_SECURE_MASK`] when
    /// hidden so neither byte length nor line count is shown.
    pub fn multiline(mut self) -> Self {
        self.set_single_line(false);
        self
    }

    pub fn with_visibility(mut self, visibility: SecretVisibility) -> Self {
        self.set_visibility(visibility);
        self
    }

    pub fn with_input_budget(mut self, budget: InputBudget) -> Self {
        self.inner.set_input_budget(Some(budget));
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.inner.focused = focused;
        self
    }

    pub fn is_empty(&self) -> bool {
        self.inner.text.is_empty()
    }

    /// UTF-8 byte length of the current secret.
    pub fn len(&self) -> usize {
        self.inner.text.len()
    }

    /// Unicode scalar (`char`) count of the current secret.
    pub fn char_count(&self) -> usize {
        if self.inner.text.is_ascii() {
            self.inner.text.len()
        } else {
            self.inner.text.chars().count()
        }
    }

    /// Allocated heap capacity in bytes of the backing secret buffer.
    pub fn capacity(&self) -> usize {
        self.inner.text.capacity()
    }

    /// Monotonic counter incremented whenever content or visibility changes — including live
    /// user typing routed through `El::on_secret_edit`. Idle frames, focus syncs, and pure
    /// navigation keys leave `revision` unchanged.
    pub fn revision(&self) -> u64 {
        self.inner.content_rev.get()
    }

    pub fn is_focused(&self) -> bool {
        self.inner.focused
    }

    pub fn set_focused(&mut self, focused: bool) {
        self.inner.focused = focused;
    }

    pub fn is_single_line(&self) -> bool {
        self.inner.is_single_line()
    }

    pub fn set_single_line(&mut self, single_line: bool) {
        self.inner.set_single_line(single_line);
    }

    pub fn is_pristine(&self) -> bool {
        self.inner.is_pristine()
    }

    pub fn input_budget(&self) -> Option<InputBudget> {
        self.inner.input_budget()
    }

    pub fn set_input_budget(&mut self, budget: Option<InputBudget>) {
        self.inner.set_input_budget(budget);
    }

    pub fn visibility(&self) -> SecretVisibility {
        if self.inner.is_revealed() {
            SecretVisibility::Revealed
        } else {
            SecretVisibility::Hidden
        }
    }

    pub fn is_revealed(&self) -> bool {
        self.inner.is_revealed()
    }

    pub fn set_visibility(&mut self, visibility: SecretVisibility) {
        self.inner.set_revealed(visibility.is_revealed());
    }

    pub fn set_revealed(&mut self, revealed: bool) {
        self.set_visibility(if revealed {
            SecretVisibility::Revealed
        } else {
            SecretVisibility::Hidden
        });
    }

    /// Toggles the eye-toggle visibility (`Hidden` <-> `Revealed`) and returns the new state.
    pub fn toggle_visibility(&mut self) -> SecretVisibility {
        let mut vis = self.visibility();
        let next = vis.toggle();
        self.set_visibility(next);
        next
    }

    #[doc(hidden)]
    pub fn masking(&self) -> Masking {
        self.inner.masking()
    }

    /// Ordered selection `(start, end)` byte offsets clamped to char boundaries.
    pub fn selection_range(&self) -> (usize, usize) {
        self.inner.range()
    }

    pub fn has_selection(&self) -> bool {
        let (a, b) = self.inner.range();
        a != b
    }

    pub fn set_caret(&mut self, byte: usize) {
        self.inner.set_caret(byte);
    }

    pub fn set_selection(&mut self, anchor: usize, focus: usize) {
        self.inner.set_selection(anchor, focus);
    }

    /// Grants short-lived read-only access to the plaintext inside `f` (e.g. on form submit)
    /// without cloning into an un-zeroized `String`.
    #[inline]
    #[track_caller]
    pub fn expose_secret<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        assert!(self.inner.is_secure(), "SecretInput inner TextEdit must remain secure");
        f(&self.inner.text)
    }

    /// Borrows the display string inside `f`: masks as bullets when [`SecretVisibility::Hidden`],
    /// and borrows the plaintext directly with **zero** clone when [`SecretVisibility::Revealed`].
    pub fn with_display<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match self.inner.masking() {
            Masking::Hidden { multiline: false } => {
                let count = self.char_count();
                if count <= STATIC_BULLET_COUNT {
                    f(&STATIC_BULLETS[..count * '•'.len_utf8()])
                } else {
                    let mask = "•".repeat(count);
                    f(&mask)
                }
            }
            Masking::Hidden { multiline: true } if !self.inner.text.is_empty() => {
                f(MULTILINE_SECURE_MASK)
            }
            Masking::Hidden { multiline: true } => f(""),
            Masking::Plain | Masking::Shown => f(&self.inner.text),
        }
    }

    /// Constant-time-over-content equality against a [`SecretString`].
    pub fn ct_eq_secret(&self, other: &SecretString) -> bool {
        ct_eq_bytes(self.inner.text.as_bytes(), other.buf.as_bytes())
    }

    /// Constant-time-over-content equality against another [`SecretInput`].
    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(self.inner.text.as_bytes(), other.inner.text.as_bytes())
    }

    /// Moves the secret out with zero copy, resets the field to empty and
    /// [`SecretVisibility::Hidden`], and bumps [`revision`](Self::revision).
    pub fn take_secret(&mut self) -> SecretString {
        let buf = std::mem::take(&mut self.inner.text);
        self.inner.replace_text(String::new());
        self.inner.set_revealed(false);
        SecretString { buf }
    }

    /// Replaces the field's value after volatile-zeroing the entire old allocation.
    pub fn replace(&mut self, next: impl Into<SecretString>) {
        let text = next.into().into_inner();
        self.inner.replace_text(text);
    }

    /// Replaces the field's value from a borrowed slice after volatile-zeroing the old buffer.
    pub fn replace_str(&mut self, next: &str) {
        self.replace(SecretString::from(next));
    }

    /// Volatile-zeroes and frees the backing secret buffer, preserving focus and visibility.
    pub fn clear(&mut self) {
        self.inner.replace_text(String::new());
    }

    /// Volatile-zeroes and frees the backing secret buffer and resets visibility to
    /// [`SecretVisibility::Hidden`].
    pub fn clear_and_hide(&mut self) {
        self.inner.replace_text(String::new());
        self.inner.set_revealed(false);
    }

    /// For an exiting field: hides visibility, volatile-zeroes the plaintext, and keeps only its
    /// visible mask bullets so exit animations show no plaintext and no placeholder flash.
    pub fn conceal(&mut self) {
        self.inner.conceal();
    }

    /// Inserts sanitized text at the current selection (stripping line breaks in single-line mode
    /// and normalizing CR/CRLF to LF in multi-line mode via a zeroized temporary buffer), wiping
    /// the previous secret allocation before freeing it.
    pub fn insert(&mut self, s: &str) {
        self.inner.normalize_hidden_selection();
        let clean = self.inner.sanitize(s);
        self.inner.replace_with_origin(
            self.inner.range(),
            &clean,
            EditKind::Other,
            EditOrigin::Programmatic,
        );
    }

    /// Routes a keyboard event through secure editing (no undo, copy, cut, or formatting).
    pub fn key(&mut self, ev: &KeyEvent, layout: Option<&Layout<Ink>>) -> EditOutcome {
        self.inner.key(ev, layout)
    }

    /// Routes a keyboard event with a generic [`TextFlow`] layout.
    pub fn key_in(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>) -> EditOutcome {
        self.inner.key_in(ev, layout)
    }

    /// Pastes sanitized text at the current selection (subject to user [`InputBudget`]).
    pub fn paste(&mut self, s: &str) -> EditOutcome {
        self.inner.paste(s)
    }

    /// Handles an IME event (always cancels composition and commits nothing on a secret field).
    pub fn ime(&mut self, ev: &Ime) -> EditOutcome {
        self.inner.ime(ev)
    }

    /// Internal runtime bridge for `rune::secret_input`. Always enforces `is_secure() == true`
    /// even in release builds.
    #[doc(hidden)]
    #[track_caller]
    pub fn as_secure_edit(&self) -> &TextEdit {
        assert!(self.inner.is_secure(), "SecretInput inner TextEdit must remain secure");
        &self.inner
    }

    /// Internal runtime bridge for `El::on_secret_edit`. Re-enforces `is_secure() == true` in
    /// release builds without bumping `revision()` on read-only focus/selection syncs.
    #[doc(hidden)]
    pub fn as_secure_edit_mut(&mut self) -> &mut TextEdit {
        if !self.inner.is_secure() {
            self.inner.set_secure(true);
        }
        &mut self.inner
    }
}

impl fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[cfg(test)]
#[path = "secret_tests.rs"]
mod tests;