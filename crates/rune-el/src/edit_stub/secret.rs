//! Non-`Clone`, redacted, capacity-zeroizing `SecretString`, `SecretVisibility`, and `SecretInput`
//! for `edit_stub` (preserving constant-time equality, volatile wiping across growth/truncation/
//! replace/drop, and bullet/multiline display masking when `text-edit` is disabled).

use std::fmt;
use std::ops::Range;

use rune_core::keys::KeyEvent;
use rune_core::wipe::{ct_eq_bytes, wipe, wipe_bytes};
use rune_text_types::{EditFlowRef, EditParagraph};

use super::text_edit::TextEdit;
use super::types::{EditOutcome, Ime, InputBudget, MULTILINE_SECURE_MASK, Masking};

const STATIC_BULLETS: &str =
    "••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••••";
const STATIC_BULLET_COUNT: usize = 64;
const _: () = assert!(STATIC_BULLETS.len() == STATIC_BULLET_COUNT * '•'.len_utf8());

#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn capacity_overflow() -> ! {
    panic!("SecretString capacity overflow")
}

struct WipeUtf8([u8; 4]);

impl Drop for WipeUtf8 {
    fn drop(&mut self) {
        wipe_bytes(&mut self.0);
    }
}

#[derive(Default)]
pub struct SecretString {
    buf: String,
}

impl SecretString {
    pub const fn empty() -> Self {
        Self { buf: String::new() }
    }

    pub fn new(text: impl Into<String>) -> Self {
        Self { buf: text.into() }
    }

    pub fn with_capacity(capacity: usize) -> Self {
        Self { buf: String::with_capacity(capacity) }
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn char_count(&self) -> usize {
        if self.buf.is_ascii() { self.buf.len() } else { self.buf.chars().count() }
    }

    pub fn capacity(&self) -> usize {
        self.buf.capacity()
    }

    #[inline]
    pub fn expose_secret<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        f(&self.buf)
    }

    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.buf.as_bytes())
    }

    pub fn ct_eq_str(&self, other: &str) -> bool {
        ct_eq_bytes(self.buf.as_bytes(), other.as_bytes())
    }

    pub fn replace(&mut self, next: impl Into<String>) {
        let next = next.into();
        wipe(&mut self.buf);
        self.buf = next;
    }

    pub fn replace_from(&mut self, src: &mut String) {
        let next = std::mem::take(src);
        wipe(&mut self.buf);
        self.buf = next;
    }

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

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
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
        let next = [&self.buf[..range.start], replacement, &self.buf[range.end..]].concat();
        wipe(&mut self.buf);
        self.buf = next;
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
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

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn push(&mut self, ch: char) {
        let mut enc = WipeUtf8([0u8; 4]);
        let s = ch.encode_utf8(&mut enc.0);
        self.push_str(s);
    }

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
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

    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn truncate(&mut self, new_len: usize) {
        if new_len < self.buf.len() {
            self.replace_range(new_len..self.buf.len(), "");
        }
    }

    pub fn clear(&mut self) {
        wipe(&mut self.buf);
    }

    pub fn clear_and_shrink(&mut self) {
        wipe(&mut self.buf);
        self.buf = String::new();
    }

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SecretVisibility {
    #[default]
    Hidden,
    Revealed,
}

impl SecretVisibility {
    pub const fn is_revealed(self) -> bool {
        matches!(self, Self::Revealed)
    }

    pub fn toggle(&mut self) -> Self {
        *self = match *self {
            Self::Hidden => Self::Revealed,
            Self::Revealed => Self::Hidden,
        };
        *self
    }
}

pub struct SecretInput {
    inner: TextEdit,
}

impl Default for SecretInput {
    fn default() -> Self {
        Self::empty()
    }
}

impl SecretInput {
    pub fn empty() -> Self {
        Self { inner: TextEdit::new(String::new()).secure() }
    }

    pub fn new(secret: impl Into<SecretString>) -> Self {
        Self { inner: TextEdit::new(secret.into().into_inner()).secure() }
    }

    pub fn single_line(mut self) -> Self {
        self.set_single_line(true);
        self
    }

    pub fn multiline(mut self) -> Self {
        self.set_single_line(false);
        self
    }

    pub fn with_visibility(mut self, visibility: SecretVisibility) -> Self {
        self.set_visibility(visibility);
        self
    }

    pub fn with_input_budget(mut self, budget: InputBudget) -> Self {
        self.set_input_budget(Some(budget));
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.inner.focused = focused;
        self
    }

    pub fn is_empty(&self) -> bool { self.inner.text.is_empty() }
    pub fn len(&self) -> usize { self.inner.text.len() }
    pub fn char_count(&self) -> usize {
        if self.inner.text.is_ascii() { self.inner.text.len() } else { self.inner.text.chars().count() }
    }
    pub fn capacity(&self) -> usize { self.inner.text.capacity() }
    pub fn revision(&self) -> u64 { self.inner.content_revision() }
    pub fn is_focused(&self) -> bool { self.inner.focused }
    pub fn set_focused(&mut self, focused: bool) { self.inner.focused = focused; }
    pub fn is_single_line(&self) -> bool { self.inner.is_single_line() }
    pub fn set_single_line(&mut self, single_line: bool) { self.inner.set_single_line(single_line); }
    pub fn is_pristine(&self) -> bool { self.inner.is_pristine() }
    pub fn input_budget(&self) -> Option<InputBudget> { self.inner.input_budget() }
    pub fn set_input_budget(&mut self, budget: Option<InputBudget>) { self.inner.set_input_budget(budget); }

    pub fn visibility(&self) -> SecretVisibility {
        if self.inner.is_revealed() { SecretVisibility::Revealed } else { SecretVisibility::Hidden }
    }

    pub fn is_revealed(&self) -> bool { self.inner.is_revealed() }

    pub fn set_visibility(&mut self, visibility: SecretVisibility) {
        self.inner.set_revealed(visibility.is_revealed());
    }

    pub fn set_revealed(&mut self, revealed: bool) {
        self.inner.set_revealed(revealed);
    }

    pub fn toggle_visibility(&mut self) -> SecretVisibility {
        let next = !self.inner.is_revealed();
        self.inner.set_revealed(next);
        self.visibility()
    }

    pub fn masking(&self) -> Masking { self.inner.masking() }
    pub fn selection_range(&self) -> (usize, usize) { self.inner.range() }
    pub fn has_selection(&self) -> bool {
        let (a, b) = self.inner.range();
        a != b
    }
    pub fn set_caret(&mut self, byte: usize) { self.inner.set_caret(byte); }
    pub fn set_selection(&mut self, anchor: usize, focus: usize) { self.inner.set_selection(anchor, focus); }

    pub fn expose_secret<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        assert!(self.inner.is_secure(), "SecretInput inner TextEdit must remain secure");
        f(&self.inner.text)
    }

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

    pub fn ct_eq_secret(&self, other: &SecretString) -> bool {
        ct_eq_bytes(self.inner.text.as_bytes(), other.buf.as_bytes())
    }

    pub fn ct_eq(&self, other: &Self) -> bool {
        ct_eq_bytes(self.inner.text.as_bytes(), other.inner.text.as_bytes())
    }

    pub fn take_secret(&mut self) -> SecretString {
        self.inner.anchor = 0;
        self.inner.focus = 0;
        SecretString { buf: std::mem::take(&mut self.inner.text) }
    }

    pub fn replace(&mut self, next: impl Into<SecretString>) {
        self.inner.replace_text(next.into().into_inner());
    }

    pub fn replace_str(&mut self, next: &str) {
        if next.len() <= self.inner.text.capacity() {
            wipe(&mut self.inner.text);
            self.inner.text.push_str(next);
            self.inner.anchor = 0;
            self.inner.focus = 0;
        } else {
            let mut buf = String::with_capacity(next.len());
            buf.push_str(next);
            self.inner.replace_text(buf);
        }
    }

    pub fn clear(&mut self) { self.inner.clear(); }

    pub fn clear_and_hide(&mut self) {
        self.inner.clear();
        self.inner.set_revealed(false);
    }

    pub fn conceal(&mut self) { self.inner.conceal(); }
    pub fn insert(&mut self, _s: &str) {}
    pub fn key(&mut self, _ev: &KeyEvent, _layout: Option<&dyn EditParagraph>) -> EditOutcome { EditOutcome::default() }
    pub fn key_in(&mut self, _ev: &KeyEvent, _layout: Option<EditFlowRef<'_>>) -> EditOutcome { EditOutcome::default() }
    pub fn paste(&mut self, _s: &str) -> EditOutcome { EditOutcome::default() }
    pub fn ime(&mut self, _ev: &Ime) -> EditOutcome { EditOutcome::default() }
    pub fn as_secure_edit(&self) -> &TextEdit { &self.inner }
    pub fn as_secure_edit_mut(&mut self) -> &mut TextEdit { &mut self.inner }
}

impl fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}
