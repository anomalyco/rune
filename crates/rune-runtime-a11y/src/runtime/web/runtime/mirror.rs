//! Cached browser DOM text-proxy mirror, UTF-16 windowing helpers, and preedit cursor decoding.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

/// Paired sibling credential input in the same form/scope, exposed beside the focused field
/// inside the browser bridge's hidden `<form>` so password managers can detect login forms
/// and fill username/email and password fields simultaneously.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct CredentialPeer {
    pub key: String,
    pub secure: bool,
    pub autofill: &'static str,
    pub html_type: &'static str,
}

/// Host actions required to reconcile the browser DOM text proxy with [`Mirror`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub struct WebSyncStep {
    pub cancel_ime: bool,
    pub sync_mirror: bool,
}

impl WebSyncStep {
    /// Combines a `web_edit_context` diff with any pending host IME reset so `cancelIme` runs first.
    #[inline]
    #[doc(hidden)]
    pub const fn finalize_live(changed: bool, mirror_cancel: bool, reset: bool) -> Self {
        let cancel_ime = mirror_cancel || reset;
        Self { cancel_ime, sync_mirror: changed || cancel_ime }
    }
}

/// The last context sent to the DOM. Secure text never enters this cache.
#[derive(Default)]
#[doc(hidden)]
pub struct Mirror {
    pub key: String,
    pub app_ime: bool,
    pub text: String,
    /// UTF-8 byte offset in the model; DOM offsets are UTF-16 relative to this window.
    pub base: usize,
    pub anchor: u32,
    pub focus: u32,
    pub secure: bool,
    pub single_line: bool,
    pub input_mode: crate::InputMode,
    pub enter_key_hint: Option<crate::EnterKeyHint>,
    pub autofill: Option<crate::Autofill>,
    pub autocapitalize: Option<crate::Autocapitalize>,
    pub autocorrect: Option<bool>,
    pub peer: Option<CredentialPeer>,
    pub test_id: String,
    /// True after the browser mutates the hidden input outside a Rust sync (a DOM edit or a
    /// deferred composition sync), so the next diff resyncs even if the model matches the cache.
    #[doc(hidden)]
    pub stale: bool,
    /// True while the mirrored built-in field has an open composition (`bridge.js` `h.composing`).
    #[doc(hidden)]
    pub composing: bool,
    /// Set by `web_edit_context` when `cancelIme` must precede the fast-path `sync()` call.
    pub(super) pending_cancel_ime: bool,
    /// True when `ime_reset` came solely from an empty preedit, or `text` reaches `edit.text.len()`.
    pub(super) empty_preedit_reset: bool,
    pub(super) at_end: bool,
    /// True when the model selection extends before `base` or past `base + text.len()`.
    pub(super) clamped_start: bool,
    pub(super) clamped_end: bool,
}

/// UTF-16 units of surrounding context mirrored on each side of the target range.
const CONTEXT_UNITS: usize = 512;
/// Maximum selected span (in UTF-16 units) mirrored in full. Longer selections mirror only a
/// bounded window around `edit.focus` with `anchor` clamped to the window edge so DOM mirror
/// updates and `setSelectionRange` stay bounded regardless of selection length.
#[doc(hidden)]
pub const MAX_MIRROR_SELECTION_UTF16: usize = CONTEXT_UNITS * 4;
/// UTF-16 units a window may grow by at each end to take in the rest of a line it cuts.
const LINE_MORE: usize = 2048;

fn exceeds_utf16(s: &str, limit: usize) -> bool {
    if s.len() <= limit {
        return false;
    }
    let mut units = 0;
    for ch in s.chars() {
        units += ch.len_utf16();
        if units > limit {
            return true;
        }
    }
    false
}

fn context_bounds(edit: &crate::TextEdit) -> (usize, usize, usize, usize) {
    let (a, b) = edit.range();
    let (raw_anchor, raw_focus) = if edit.anchor <= edit.focus { (a, b) } else { (b, a) };
    let (win_a, win_b) = if exceeds_utf16(&edit.text[a..b], MAX_MIRROR_SELECTION_UTF16) {
        (raw_focus, raw_focus)
    } else {
        (a, b)
    };
    let mut start = win_a;
    let mut units = 0;
    for (i, ch) in edit.text[..win_a].char_indices().rev() {
        if units + ch.len_utf16() > CONTEXT_UNITS {
            break;
        }
        units += ch.len_utf16();
        start = i;
    }
    let mut end = win_b;
    let mut units = 0;
    for ch in edit.text[win_b..].chars() {
        if units + ch.len_utf16() > CONTEXT_UNITS {
            break;
        }
        units += ch.len_utf16();
        end += ch.len_utf8();
    }
    (start, end, raw_anchor, raw_focus)
}

/// Read at most 512 UTF-16 units on each side, without scanning the document prefix.
/// When the selection exceeds [`MAX_MIRROR_SELECTION_UTF16`], mirrors only around `edit.focus`
/// and clamps the returned `anchor` UTF-16 offset to `0` or `text`'s UTF-16 length.
#[doc(hidden)]
pub fn context_window(edit: &crate::TextEdit) -> (usize, &str, u32, u32) {
    let (start, end, raw_anchor, raw_focus) = context_bounds(edit);
    let clamped_anchor = raw_anchor.clamp(start, end);
    let anchor = edit.text[start..clamped_anchor].encode_utf16().count() as u32;
    let focus = edit.text[start..raw_focus].encode_utf16().count() as u32;
    (start, &edit.text[start..end], anchor, focus)
}

/// Expands [`context_bounds`] to whole lines at either end where the line it cuts ends within
/// [`LINE_MORE`] more units, then clamps `raw_anchor` into the resulting window so a clamped
/// selection stays pinned to the window's edge (and clears the clamp flag if line expansion
/// reached `raw_anchor`).
fn mirror_window(edit: &crate::TextEdit) -> (usize, &str, u32, u32, bool, bool) {
    let (start, end, raw_anchor, raw_focus) = context_bounds(edit);
    let s = edit.text.as_str();
    // Only as far back and on as could be taken in (4 bytes a unit at most).
    let from = s.floor_char_boundary(start.saturating_sub(LINE_MORE * 4));
    let head = match s[from..start].rfind('\n') {
        Some(p) => from + p + 1,
        None if from == 0 => 0,
        None => start,
    };
    let to = s.ceil_char_boundary((end + LINE_MORE * 4).min(s.len()));
    let tail = match s[end..to].find('\n') {
        Some(p) => end + p,
        None if to == s.len() => to,
        None => end,
    };
    let units = |a: usize, b: usize| s[a..b].encode_utf16().count();
    let head = if units(head, start) <= LINE_MORE { head } else { start };
    let tail = if units(end, tail) <= LINE_MORE { tail } else { end };
    let clamped_start = raw_anchor < head;
    let clamped_end = raw_anchor > tail;
    let clamped_anchor = raw_anchor.clamp(head, tail);
    (
        head,
        &s[head..tail],
        units(head, clamped_anchor) as u32,
        units(head, raw_focus) as u32,
        clamped_start,
        clamped_end,
    )
}

impl Mirror {
    #[doc(hidden)]
    pub fn invalidate(&mut self) {
        self.stale = true;
    }

    #[doc(hidden)]
    pub fn take_cancel_ime(&mut self) -> bool {
        std::mem::take(&mut self.pending_cancel_ime)
    }

    /// True when the active selection extends beyond the mirrored text window on either side.
    #[inline]
    #[doc(hidden)]
    pub const fn is_clamped(&self) -> bool {
        self.clamped_start || self.clamped_end
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)]
    pub fn update(&mut self, key: &str, edit: Option<&crate::TextEdit>) -> bool {
        self.update_step(
            key,
            edit,
            false,
            crate::InputMode::Text,
            None,
            None,
            None,
            None,
            None,
            "",
            false,
            false,
        )
        .sync_mirror
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn update_step(
        &mut self,
        key: &str,
        edit: Option<&crate::TextEdit>,
        single_line: bool,
        input_mode: crate::InputMode,
        enter_key_hint: Option<crate::EnterKeyHint>,
        autofill: Option<crate::Autofill>,
        autocapitalize: Option<crate::Autocapitalize>,
        autocorrect: Option<bool>,
        peer: Option<CredentialPeer>,
        test_id: &str,
        app_ime: bool,
        reset: bool,
    ) -> WebSyncStep {
        self.pending_cancel_ime = false;
        self.empty_preedit_reset = false;
        let secure = edit.is_some_and(|e| e.is_secure());
        let now_composing = !key.is_empty() && !secure && edit.is_some_and(|e| e.is_composing());
        let was_composing = self.composing;
        let same_target = (!key.is_empty() && self.key == key && !self.app_ime && !app_ime)
            || (key.is_empty() && self.key.is_empty() && self.app_ime && app_ime);
        let (base, text, anchor, focus, at_end, clamped_start, clamped_end) = edit
            .filter(|_| !secure)
            .map(|e| {
                let (b, t, a, f, cs, ce) = mirror_window(e);
                (b, t, a, f, b + t.len() == e.text.len(), cs, ce)
            })
            .unwrap_or((0, "", 0, 0, false, false, false));
        let text_same = self.base == base
            && self.text == text
            && self.at_end == at_end
            && self.clamped_start == clamped_start
            && self.clamped_end == clamped_end
            && self.secure == secure
            && self.single_line == single_line
            && self.input_mode == input_mode
            && self.autofill == autofill;
        let meta_same = self.enter_key_hint == enter_key_hint
            && self.autocapitalize == autocapitalize
            && self.autocorrect == autocorrect
            && self.peer == peer
            && self.test_id == test_id;
        // Keep an active same-target composition intact while its backing buffer/element matches.
        if same_target && now_composing && !reset && text_same {
            self.composing = true;
            return WebSyncStep::default();
        }
        let target_changed = !same_target && (self.key != key || self.app_ime != app_ime);
        let cancel_ime = reset
            || (same_target && was_composing && !now_composing)
            || (same_target && (was_composing || now_composing) && !text_same)
            || (target_changed && was_composing);
        if !cancel_ime
            && !self.stale
            && !target_changed
            && text_same
            && meta_same
            && self.anchor == anchor
            && self.focus == focus
        {
            self.composing = false;
            return WebSyncStep::default();
        }
        self.stale = false;
        self.composing = false;
        self.key.clear();
        self.key.push_str(key);
        self.app_ime = app_ime;
        self.text.clear();
        self.text.push_str(text);
        self.at_end = at_end;
        self.clamped_start = clamped_start;
        self.clamped_end = clamped_end;
        self.base = base;
        self.anchor = anchor;
        self.focus = focus;
        self.secure = secure;
        self.single_line = single_line;
        self.input_mode = input_mode;
        self.enter_key_hint = enter_key_hint;
        self.autofill = autofill;
        self.autocapitalize = autocapitalize;
        self.autocorrect = autocorrect;
        self.peer = peer;
        self.test_id.clear();
        self.test_id.push_str(test_id);
        WebSyncStep { cancel_ime, sync_mirror: true }
    }
}

/// Reject offsets in the middle of a surrogate pair, rather than corrupting the Rust string.
#[doc(hidden)]
pub fn byte_at(text: &str, utf16: usize) -> Option<usize> {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units == utf16 {
            return Some(byte);
        }
        units += ch.len_utf16();
    }
    (units == utf16).then_some(text.len())
}

/// Converts optional UTF-16 preedit selection endpoints into an ordered UTF-8 byte range inside
/// `text`, falling back to the end of `text` if either endpoint is missing, out of range, or
/// splits a surrogate pair.
#[doc(hidden)]
pub fn preedit_cursor(
    text: &str,
    a_u16: Option<usize>,
    b_u16: Option<usize>,
) -> Option<(usize, usize)> {
    match a_u16.and_then(|u| byte_at(text, u)).zip(b_u16.and_then(|u| byte_at(text, u))) {
        Some((a, b)) => Some((a.min(b), a.max(b))),
        None => Some((text.len(), text.len())),
    }
}
