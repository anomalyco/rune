//! Input method events: what the platform's input method (dead keys, CJK, the emoji picker,
//! dictation) composes, for the focused `text_input` or an app's own editor (`App::on_ime`);
//! and a field's [`Composition`], stepped by those events.
use std::ops::Range;

use zeroize::Zeroize;

use rune_core::machine::Effects;

/// One input method event. Plain typing arrives as keys (`Key::Text`); these carry what an
/// input method composed.
#[derive(Clone, Debug, PartialEq)]
pub enum Ime {
    /// The composition so far (marked text), drawn at the caret and not yet part of the text,
    /// with the byte range of its cursor or selection in it, and its clauses as the input
    /// method splits it (a Japanese sentence's phrases, each converted on its own). Empty text
    /// ends the composition. With no clauses (an input method or platform that doesn't say), a
    /// cursor range that isn't empty is taken as the clause being converted.
    Preedit(String, Option<(usize, usize)>, Vec<Clause>),
    /// Text to insert at the caret, replacing the preedit.
    Commit(String),
    /// The input method takes this byte range of the text back to convert it again
    /// (reconversion: Japanese 変換 on committed text, macOS ⌃⇧R): the field selects it, and
    /// the composition that follows replaces it.
    Select(Range<usize>),
    /// The window's input method turned on for the caret that takes text (a focused
    /// `text_input` or an `El::ime_cursor` surface), or off again. Informational: Rune turns it
    /// on and off.
    Enabled,
    Disabled,
}

impl Drop for Ime {
    fn drop(&mut self) {
        match self {
            Self::Preedit(text, ..) | Self::Commit(text) => text.zeroize(),
            Self::Select(_) | Self::Enabled | Self::Disabled => {}
        }
    }
}

/// One clause of a composition: a byte range of the preedit, and whether it's the one being
/// converted (its candidates show; it draws with a thick underline).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Clause {
    range: Range<usize>,
    target: bool,
}

impl Clause {
    /// A clause over byte range `range` of the preedit, not the one being converted.
    pub fn new(range: Range<usize>) -> Clause {
        Clause { range, target: false }
    }

    /// The clause being converted.
    pub fn target(mut self) -> Clause {
        self.target = true;
        self
    }

    pub fn range(&self) -> Range<usize> {
        self.range.clone()
    }

    pub fn is_target(&self) -> bool {
        self.target
    }
}

/// A field's text around its selection, which the platform's input method reads to convert
/// committed text again (reconversion) and to convert with the context around the caret
/// (Windows' document feed). One paragraph, at most a KiB either side of the selection.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct ImeText {
    pub text: String,
    /// Where `text` starts in the field's text, in bytes.
    pub start: usize,
    /// The selection, a byte range of `text`.
    pub selection: Range<usize>,
}

impl ImeText {
    fn slice(t: &str, start: usize, end: usize, a: usize, b: usize) -> Self {
        Self { text: t[start..end].to_owned(), start, selection: a - start..b - start }
    }

    /// The word (UAX #29) around byte `at` of `text`, for reconversion with no selection.
    #[doc(hidden)]
    pub fn word_at(&self, at: usize) -> Range<usize> {
        use unicode_segmentation::UnicodeSegmentation;
        self.text.split_word_bound_indices().map(|(i, w)| i..i + w.len()).find(|r| r.start <= at && at < r.end && !self.text[r.clone()].trim().is_empty())
            .unwrap_or(at..at)
    }
}

/// Cold heap payload for an active IME composition so idle [`TextEdit`](crate::TextEdit)
/// fields pay only an 8-byte null-niche pointer instead of 72 bytes inline.
#[derive(Clone, PartialEq, Hash)]
pub(super) struct ComposingState {
    text: String,
    cursor: Option<(usize, usize)>,
    clauses: Vec<Clause>,
    display_map: crate::display_map::PreeditMapCache,
}

/// Whether a field's input method is composing: the marked text it draws at the caret, not
/// yet part of the field's text, the byte range of its cursor or selection in it, and its
/// clauses.
#[derive(Clone, Default, PartialEq, Hash)]
pub(super) enum Composition {
    #[default]
    Idle,
    Composing(Box<ComposingState>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Composition>() == 8);

/// What steps a [`Composition`]: the input method, or the field ending it on its own.
pub(super) enum Event<'a> {
    Ime(&'a Ime),
    /// The field let go of the composition while it showed (it blurred, the window went
    /// inactive, a click moved the caret): what it shows becomes text, as a browser's field and
    /// an `NSTextView` keep it, and the platform's input method is told to drop its copy.
    Finish,
    /// An edit or undo replaced the text under the composition, or the field turned secure:
    /// the composition goes, unwritten.
    Cancel,
}

/// What a composition step asks of its field.
#[derive(Debug, PartialEq)]
pub(super) enum Effect {
    /// Insert the committed text at the caret.
    Commit(String),
    /// Select this byte range of the text, for the input method to convert again.
    Select(Range<usize>),
}

impl Composition {
    pub(super) fn preedit(&self) -> Option<(&str, Option<(usize, usize)>)> {
        match self {
            Composition::Idle => None,
            Composition::Composing(state) => Some((state.text.as_str(), state.cursor)),
        }
    }

    #[inline]
    pub(crate) fn preedit_map_cache(&self) -> Option<&crate::display_map::PreeditMapCache> {
        match self {
            Composition::Idle => None,
            Composition::Composing(state) => Some(&state.display_map),
        }
    }

    #[inline]
    pub(crate) fn forget_display_map(&mut self) {
        if let Composition::Composing(state) = self {
            state.display_map.forget();
        }
    }

    #[inline]
    pub(crate) fn forget_display_map_if_stale(&mut self, model_len: usize, sel: (usize, usize)) {
        if let Composition::Composing(state) = self {
            state.display_map.forget_if_stale(model_len, sel);
        }
    }

    /// The composition's clauses, each a byte range of the preedit, the one being converted
    /// marked: the input method's, else one clause over the whole preedit with a cursor range
    /// that isn't empty as the target inside it. Empty when idle.
    pub(super) fn clauses(&self) -> Vec<Clause> {
        match self {
            Composition::Idle => Vec::new(),
            Composition::Composing(state) if !state.clauses.is_empty() => state.clauses.clone(),
            Composition::Composing(state) => match self.target() {
                Some((a, b)) => [
                    Clause::new(0..a),
                    Clause::new(a..b).target(),
                    Clause::new(b..state.text.len()),
                ]
                .into_iter()
                .filter(|c| !c.range.is_empty())
                .collect(),
                None => vec![Clause::new(0..state.text.len())],
            },
        }
    }

    /// The clause being converted, a byte range of the preedit: the input method's target
    /// clause, else a cursor range that isn't empty.
    pub(super) fn target(&self) -> Option<(usize, usize)> {
        let Composition::Composing(state) = self else { return None };
        if let Some(c) = state.clauses.iter().find(|c| c.target && c.range.end <= state.text.len()) {
            return Some((c.range.start, c.range.end));
        }
        match state.cursor {
            Some((a, b)) if a < b && b <= state.text.len() => Some((a, b)),
            _ => None,
        }
    }
}

/// Steps `composition`.
pub(super) fn step(composition: &mut Composition, event: Event<'_>) -> Effects<Effect> {
    let previous = std::mem::take(composition);
    match (previous, event) {
        (mut old, Event::Ime(Ime::Preedit(text, cursor, clauses))) => {
            wipe(&mut old);
            if !text.is_empty() {
                // Clauses that don't fit the text or a char boundary are the platform's mistake: dropped.
                let fits = |c: &Clause| {
                    c.range.start < c.range.end
                        && c.range.end <= text.len()
                        && text.is_char_boundary(c.range.start)
                        && text.is_char_boundary(c.range.end)
                };
                let clauses = if clauses.iter().all(fits) { clauses.clone() } else { Vec::new() };
                *composition = Composition::Composing(Box::new(ComposingState {
                    text: text.clone(),
                    cursor: *cursor,
                    clauses,
                    display_map: crate::display_map::PreeditMapCache::default(),
                }));
            }
            Effects::none()
        }
        (mut old, Event::Ime(Ime::Commit(text))) => {
            wipe(&mut old);
            Effects::one(Effect::Commit(text.clone()))
        }
        (Composition::Idle, Event::Ime(Ime::Select(range))) => {
            Effects::one(Effect::Select(range.clone()))
        }
        // Mid-composition the input method converts what it already has.
        (old @ Composition::Composing(_), Event::Ime(Ime::Select(_))) => {
            *composition = old;
            Effects::none()
        }
        (old, Event::Ime(Ime::Enabled | Ime::Disabled)) => {
            *composition = old;
            Effects::none()
        }
        (Composition::Composing(state), Event::Finish) => Effects::one(Effect::Commit(state.text)),
        (Composition::Idle, Event::Finish) => Effects::none(),
        (mut old, Event::Cancel) => {
            wipe(&mut old);
            Effects::none()
        }
    }
}

fn wipe(composition: &mut Composition) {
    if let Composition::Composing(state) = composition {
        state.text.zeroize();
    }
}

/// Default UTF-8 byte budget for a multi-line platform IME window (4 KiB).
#[doc(hidden)]
pub const IME_WINDOW_BYTES: usize = 4096;

#[inline]
fn splits_crlf(t: &str, idx: usize) -> bool {
    let bytes = t.as_bytes();
    idx > 0 && idx < bytes.len() && bytes[idx - 1] == b'\r' && bytes[idx] == b'\n'
}

fn snap_window_start(t: &str, raw: usize, a: usize, b: usize, max_bytes: usize) -> usize {
    let mut s = t.ceil_char_boundary(raw.min(a));
    if splits_crlf(t, s) {
        if s < a {
            s += 1;
        } else if b - (s - 1) <= max_bytes {
            s -= 1;
        }
    }
    s
}

fn snap_window_end(t: &str, raw: usize, b: usize, start: usize, max_bytes: usize) -> usize {
    let mut e = t.floor_char_boundary(raw.min(t.len()).max(b));
    if splits_crlf(t, e) {
        if e > b {
            e -= 1;
        } else if e < t.len() && (e + 1) - start <= max_bytes {
            e += 1;
        }
    }
    e
}

impl crate::TextEdit {
    /// Iterate the `\n`-delimited paragraphs of `self.text` with their byte range and [`crate::Block`].
    pub fn paragraphs(&self) -> Vec<crate::ParagraphInfo> {
        let line_count = 1 + crate::count_newlines(self.text.as_bytes());
        let mut out = Vec::with_capacity(line_count);
        let soft = self.soft_breaks.as_slice();
        let mut sb = 0usize;
        let mut is_soft = |line: usize| {
            let key = line as u32;
            while sb < soft.len() && soft[sb] < key {
                sb += 1;
            }
            soft.get(sb) == Some(&key)
        };
        let mut line_start = 0;
        let mut idx = 0;
        for (i, b) in self.text.bytes().enumerate() {
            if b == b'\n' {
                let block = self.blocks.get(idx);
                let soft_break = is_soft(idx);
                out.push(crate::ParagraphInfo {
                    index: idx,
                    range: line_start..i,
                    block,
                    soft_break,
                });
                line_start = i + 1;
                idx += 1;
            }
        }
        let block = self.blocks.get(idx);
        let soft_break = is_soft(idx);
        out.push(crate::ParagraphInfo {
            index: idx,
            range: line_start..self.text.len(),
            block,
            soft_break,
        });
        out
    }

    /// The input method's composition, drawn at the caret and not yet part of `text`, with the
    /// byte range of its cursor or selection in it.
    pub fn preedit(&self) -> Option<(&str, Option<(usize, usize)>)> {
        self.composition.preedit()
    }

    /// An input method is composing in this field.
    pub fn is_composing(&self) -> bool {
        self.composition != Composition::Idle
    }

    /// The clause the input method is converting, a byte range of the preedit, when it marks
    /// one.
    pub fn preedit_target(&self) -> Option<(usize, usize)> {
        self.composition.target()
    }

    /// The composition's clauses, each a byte range of the preedit, the one being converted
    /// marked (one clause over the whole preedit when the input method gives none). Empty when
    /// not composing.
    pub fn preedit_clauses(&self) -> Vec<Clause> {
        self.composition.clauses()
    }

    /// The text around the selection for the platform's input method to read (reconversion,
    /// document feed); none for a secret or mid-composition.
    #[doc(hidden)]
    pub fn ime_text(&self) -> Option<ImeText> {
        if self.secure || self.is_composing() { return None; }
        let (a, b) = self.range();
        let t = &self.text;
        let mut start = t[..a].rfind('\n').map_or(0, |i| i + 1).max(a.saturating_sub(1024));
        while !t.is_char_boundary(start) { start += 1; }
        let mut end = t[b..].find('\n').map_or(t.len(), |i| b + i).min(b + 1024);
        while !t.is_char_boundary(end) { end -= 1; }
        Some(ImeText::slice(t, start, end, a, b))
    }

    /// Ends the input method's composition without writing it, as an edit replacing the text
    /// under it does.
    pub fn cancel_composition(&mut self) {
        let _ = step(&mut self.composition, Event::Cancel);
    }

    /// Writes what the composition shows into the text and ends it, as a field that loses
    /// focus or the window mid-composition keeps it (a browser's field and an `NSTextView`
    /// do). True when there was one. The runtime tells the platform's input method to drop its
    /// own copy.
    pub fn finish_composition(&mut self) -> bool {
        if self.secure { self.cancel_composition(); return false; }
        let mut finished = false;
        for effect in step(&mut self.composition, Event::Finish) {
            if let Effect::Commit(mut s) = effect {
                self.commit_composed(&s);
                s.zeroize();
                finished = true;
            }
        }
        finished
    }

    /// A bounded multi-line slice around the selection for platform input methods that navigate
    /// across newlines (such as Android's `InputConnection`). Keeps `prev_start` steady while
    /// the selection stays inside `max_bytes` with edge margin so `restartInput` remains rare,
    /// clamps edges to UTF-8 scalar boundaries (never splitting a UTF-16 surrogate pair) and
    /// avoids splitting `\r\n`. Returns `None` when secure, mid-composition, or when the
    /// selection itself exceeds `max_bytes`.
    #[doc(hidden)]
    pub fn ime_text_window(&self, prev_start: Option<usize>, max_bytes: usize) -> Option<ImeText> {
        if self.secure || self.is_composing() {
            return None;
        }
        let (a, b) = self.range();
        let t = &self.text;
        let sel_len = b - a;
        if sel_len > max_bytes {
            return None;
        }
        let slack = max_bytes - sel_len;
        let margin = (max_bytes / 8).min(slack / 4);

        if let Some(ps) = prev_start
            && ps <= a
            && b - ps <= max_bytes
            && t.is_char_boundary(ps)
            && !splits_crlf(t, ps)
        {
            let kept_end = snap_window_end(t, ps.saturating_add(max_bytes), b, ps, max_bytes);
            let left_ok = ps == 0 || a - ps >= margin;
            let right_ok = kept_end == t.len() || kept_end - b >= margin;
            if left_ok && right_ok {
                return Some(ImeText::slice(t, ps, kept_end, a, b));
            }
        }

        if t.len() <= max_bytes {
            return Some(ImeText::slice(t, 0, t.len(), a, b));
        }

        let half = slack / 2;
        let start = snap_window_start(t, a.saturating_sub(half), a, b, max_bytes);
        let end = snap_window_end(t, start.saturating_add(max_bytes), b, start, max_bytes);
        Some(ImeText::slice(t, start, end, a, b))
    }
}

#[cfg(test)]
mod tests {
    use super::{IME_WINDOW_BYTES, Ime, splits_crlf};
    use crate::TextEdit;

    #[test]
    fn empty_secure_and_composing_states() {
        let mut edit = TextEdit::new("");
        let w = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
        assert_eq!(w.text, "");
        assert_eq!(w.start, 0);
        assert_eq!(w.selection, 0..0);

        edit.set_secure(true);
        edit.replace_text("secret\nline");
        assert_eq!(edit.ime_text_window(None, IME_WINDOW_BYTES), None);

        edit.set_secure(false);
        edit.replace_text("dagk\nhell");
        edit.set_caret(4);
        let _ = edit.ime(&Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
        assert_eq!(edit.ime_text_window(None, IME_WINDOW_BYTES), None);
    }

    #[test]
    fn small_multiline_fits_whole_while_ime_text_stays_single_paragraph() {
        let mut edit = TextEdit::new("dagk\nhell");
        edit.set_caret(4);
        let w = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
        assert_eq!(w.text, "dagk\nhell");
        assert_eq!(w.start, 0);
        assert_eq!(w.selection, 4..4);

        // Existing single-paragraph contract for desktop/iOS reconversion is untouched.
        let p = edit.ime_text().unwrap();
        assert_eq!(p.text, "dagk");
        assert_eq!(p.start, 0);
        assert_eq!(p.selection, 4..4);
    }

    #[test]
    fn origin_holds_inside_budget_and_re_centers_without_ping_pong() {
        let doc = "line123456\n".repeat(1200); // 13,200 bytes
        let mut edit = TextEdit::new(&doc);
        edit.set_caret(0);

        let w0 = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
        assert_eq!(w0.start, 0);
        assert_eq!(w0.text.len(), IME_WINDOW_BYTES);

        // Caret moving across hundreds of lines up to (4096 - 512) keeps origin at 0.
        let edge = IME_WINDOW_BYTES - (IME_WINDOW_BYTES / 8);
        for pos in [11, 110, 1100, 2200, edge] {
            edit.set_caret(pos);
            let w = edit.ime_text_window(Some(w0.start), IME_WINDOW_BYTES).unwrap();
            assert_eq!(w.start, 0, "origin should hold at pos={pos}");
            assert_eq!(w.selection, pos..pos);
        }

        // Stepping one byte past the margin re-centers with generous slack on both sides.
        edit.set_caret(edge + 1);
        let w1 = edit.ime_text_window(Some(w0.start), IME_WINDOW_BYTES).unwrap();
        assert!(w1.start > 0);
        assert!(w1.text.len() <= IME_WINDOW_BYTES);
        assert_eq!(w1.start + w1.selection.start, edge + 1);

        // Stepping back immediately must NOT ping-pong back to 0.
        edit.set_caret(edge);
        let w2 = edit.ime_text_window(Some(w1.start), IME_WINDOW_BYTES).unwrap();
        assert_eq!(w2.start, w1.start);
        assert_eq!(w2.start + w2.selection.start, edge);
    }

    #[test]
    fn eof_typing_above_budget_keeps_origin_steady() {
        let mut edit = TextEdit::new(&"a".repeat(5000));
        edit.set_caret(5000);
        let first = edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
        let origin = first.start;
        assert!(origin > 0);
        assert_eq!(first.start + first.text.len(), 5000);

        // Appending 1,500 bytes at EOF must keep the exact same origin (no per-keystroke shift).
        for _ in 0..1500 {
            edit.insert("x");
            let w = edit.ime_text_window(Some(origin), IME_WINDOW_BYTES).unwrap();
            assert_eq!(w.start, origin);
            assert!(w.text.len() <= IME_WINDOW_BYTES);
            assert_eq!(w.start + w.selection.end, edit.text.len());
        }
    }

    #[test]
    fn huge_doc_and_multibyte_emoji_and_crlf_stay_bounded_and_valid() {
        // 64+ KiB document of 4-byte emoji + CRLF pairs so raw slices frequently land mid-scalar
        // or between '\r' and '\n'.
        let unit = "😀aé日\r\n"; // 4 + 1 + 2 + 3 + 2 = 12 bytes
        let doc = unit.repeat(6000); // 72,000 bytes
        let mut edit = TextEdit::new(&doc);

        let mut prev = None;
        for step in (0..doc.len()).step_by(337) {
            let pos = doc.floor_char_boundary(step);
            edit.set_caret(pos);
            let w = edit.ime_text_window(prev, IME_WINDOW_BYTES).unwrap();
            assert!(w.text.len() <= IME_WINDOW_BYTES);
            assert!(doc.is_char_boundary(w.start));
            assert!(doc.is_char_boundary(w.start + w.text.len()));
            assert!(!splits_crlf(&doc, w.start));
            assert!(!splits_crlf(&doc, w.start + w.text.len()));
            assert_eq!(&doc[w.start..w.start + w.text.len()], w.text);
            assert_eq!(w.start + w.selection.start, pos);
            assert_eq!(w.selection.start, w.selection.end);
            // Valid Rust &str never starts/ends with an unpaired UTF-16 surrogate.
            assert!(char::decode_utf16(w.text.encode_utf16()).all(|r| r.is_ok()));
            prev = Some(w.start);
        }

        // Single-line text larger than budget is strictly bounded too.
        let single = "😀".repeat(2000); // 8,000 bytes
        let mut s_edit = TextEdit::new(&single);
        s_edit.set_caret(4000);
        let sw = s_edit.ime_text_window(None, IME_WINDOW_BYTES).unwrap();
        assert!(sw.text.len() <= IME_WINDOW_BYTES);
        assert_eq!(sw.start + sw.selection.start, 4000);

        // Oversized selection (e.g. Select All on 72 KiB) returns None instead of cloning.
        edit.set_selection(0, doc.len());
        assert_eq!(edit.ime_text_window(prev, IME_WINDOW_BYTES), None);

        // Invalid mid-char prev_start after external mutation safely re-centers.
        let emoji_doc = "😀".repeat(2000);
        let mut e2 = TextEdit::new(&emoji_doc);
        e2.set_caret(4000);
        let w = e2.ime_text_window(Some(2001), IME_WINDOW_BYTES).unwrap();
        assert!(emoji_doc.is_char_boundary(w.start));
        assert_eq!(w.start + w.selection.start, 4000);
    }

    #[test]
    fn exact_budget_crlf_boundary_and_shrink_no_ping_pong() {
        // Caret right between '\r' and '\n' with full-budget selection stays within max_bytes.
        let mut edit = TextEdit::new("ab\r\ncd");
        edit.anchor = 3; // between '\r' and '\n'
        edit.focus = 5;
        let w = edit.ime_text_window(None, 2).unwrap();
        assert_eq!(w.text.len(), 2);
        assert_eq!(w.start, 3);
        assert_eq!(w.selection, 0..2);

        // Crossing 4096 -> 4097 re-centers; deleting back to 4096 holds the new origin.
        let mut grow = TextEdit::new(&"z".repeat(IME_WINDOW_BYTES));
        grow.set_caret(IME_WINDOW_BYTES);
        let at_cap = grow.ime_text_window(Some(0), IME_WINDOW_BYTES).unwrap();
        assert_eq!(at_cap.start, 0);

        grow.insert("z");
        let over = grow.ime_text_window(Some(0), IME_WINDOW_BYTES).unwrap();
        assert!(over.start > 0);

        grow.set_selection(IME_WINDOW_BYTES, IME_WINDOW_BYTES + 1);
        grow.insert("");
        let back = grow.ime_text_window(Some(over.start), IME_WINDOW_BYTES).unwrap();
        assert_eq!(back.start, over.start);
    }
}
