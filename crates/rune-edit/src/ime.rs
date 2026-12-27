//! Input method events: what the platform's input method (dead keys, CJK, the emoji picker,
//! dictation) composes, for the focused `text_input` or an app's own editor (`App::on_ime`);
//! and a field's [`Composition`], stepped by those events.
use std::borrow::Cow;
use std::ops::Range;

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
            Self::Preedit(text, ..) | Self::Commit(text) => crate::wipe(text),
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

/// A focused field's text window around its selection, exposed to platform input methods for
/// reconversion and context-aware conversion (such as Windows' document feed and macOS
/// reconversion).
///
/// Always retains the entire active selection (which may span multiple paragraphs), plus up to
/// 1 KiB of surrounding context on each side clamped to paragraph boundaries (`'\n'`) when
/// produced by `Runtime::ime_text` (or a multi-line byte-budgeted window on hosts that request
/// cross-paragraph context).
#[derive(Clone, Debug, PartialEq)]
pub struct ImeText {
    /// Context window around the selection.
    pub text: String,
    /// Byte offset where `text` starts in the field's full text.
    pub start: usize,
    /// Active selection as a byte range within `text`.
    pub selection: Range<usize>,
}

impl ImeText {
    fn slice(t: &str, start: usize, end: usize, a: usize, b: usize) -> Self {
        Self { text: t[start..end].to_owned(), start, selection: a - start..b - start }
    }

    /// Returns the UAX #29 word byte range within [`Self::text`] containing byte `at`, or
    /// `at..at` when `at` does not fall inside a non-whitespace word (for reconversion with an
    /// empty selection).
    pub fn word_at(&self, at: usize) -> Range<usize> {
        rune_text_types::segmenter::split_word_bound_indices(&self.text)
            .map(|(i, w)| i..i + w.len())
            .find(|r| r.start <= at && at < r.end && !self.text[r.clone()].trim().is_empty())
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
pub(super) enum Effect<'a> {
    /// Insert the committed text at the caret (`Borrowed` from `Ime::Commit`, `Owned` on `Finish`).
    Commit(Cow<'a, str>),
    /// Select this byte range of the text, for the input method to convert again.
    Select(Range<usize>),
}

impl Composition {
    /// Wipes any active preedit buffer in place and returns to `Idle` without routing through
    /// `ime::step`, so `TextEdit::drop` never pulls the full IME state machine into binaries that
    /// never construct editable fields.
    #[inline]
    pub(super) fn clear_for_drop(&mut self) {
        if let Self::Composing(state) = self {
            crate::wipe(&mut state.text);
            *self = Self::Idle;
        }
    }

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
        if let Some(c) = state.clauses.iter().find(|c| {
            c.target
                && c.range.start < c.range.end
                && c.range.end <= state.text.len()
                && state.text.is_char_boundary(c.range.start)
                && state.text.is_char_boundary(c.range.end)
        }) {
            return Some((c.range.start, c.range.end));
        }
        match state.cursor {
            Some((a, b))
                if a < b
                    && b <= state.text.len()
                    && state.text.is_char_boundary(a)
                    && state.text.is_char_boundary(b) =>
            {
                Some((a, b))
            }
            _ => None,
        }
    }
}

/// Steps `composition`.
pub(super) fn step<'a>(composition: &mut Composition, event: Event<'a>) -> Effects<Effect<'a>> {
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
                let cursor = (*cursor).map(|(a, b)| {
                    let a = text.floor_char_boundary(a.min(text.len()));
                    let b = text.floor_char_boundary(b.min(text.len()));
                    (a.min(b), a.max(b))
                });
                *composition = Composition::Composing(Box::new(ComposingState {
                    text: text.clone(),
                    cursor,
                    clauses,
                    display_map: crate::display_map::PreeditMapCache::default(),
                }));
            }
            Effects::none()
        }
        (mut old, Event::Ime(Ime::Commit(text))) => {
            wipe(&mut old);
            Effects::one(Effect::Commit(Cow::Borrowed(text.as_str())))
        }
        (Composition::Idle, Event::Ime(Ime::Select(range))) => {
            Effects::one(Effect::Select(range.clone()))
        }
        // Mid-composition reconversion (such as Windows `IMR_CONFIRMRECONVERTSTRING` arriving
        // while a composition is already open) moves the underlying replacement range while
        // keeping the active composition intact and dropping its cached preedit display map.
        (mut old @ Composition::Composing(_), Event::Ime(Ime::Select(range))) => {
            old.forget_display_map();
            *composition = old;
            Effects::one(Effect::Select(range.clone()))
        }
        (old, Event::Ime(Ime::Enabled | Ime::Disabled)) => {
            *composition = old;
            Effects::none()
        }
        (Composition::Composing(state), Event::Finish) => Effects::one(Effect::Commit(Cow::Owned(state.text))),
        (Composition::Idle, Event::Finish) => Effects::none(),
        (mut old, Event::Cancel) => {
            wipe(&mut old);
            Effects::none()
        }
    }
}

fn wipe(composition: &mut Composition) {
    if let Composition::Composing(state) = composition {
        crate::wipe(&mut state.text);
    }
}

/// Maximum bytes of context returned on each side of the selection by [`TextEdit::ime_text`].
pub(super) const IME_TEXT_CONTEXT_BYTES: usize = 1024;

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

    /// The field's text with any active IME preedit spliced in place of the current selection.
    ///
    /// Returns a borrowed view of [`Self::text`] with zero allocation when no preedit is active.
    /// Concealed and replacement display transforms are not applied; byte offsets match
    /// `El::spans_with_preedit`.
    pub fn text_with_preedit(&self) -> std::borrow::Cow<'_, str> {
        let Some((pre, _)) = self.preedit() else {
            return std::borrow::Cow::Borrowed(&self.text);
        };
        let (a, b) = self.range();
        if pre.is_empty() && a == b {
            return std::borrow::Cow::Borrowed(&self.text);
        }
        let mut out = String::with_capacity((self.text.len() - (b - a)) + pre.len());
        out.push_str(&self.text[..a]);
        out.push_str(pre);
        out.push_str(&self.text[b..]);
        std::borrow::Cow::Owned(out)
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
        if self.secure || self.is_composing() {
            return None;
        }
        let (a, b) = self.range();
        let t = &self.text;
        // Clamp to the 1 KiB context window on UTF-8 boundaries before searching for LF so long
        // paragraphs scan at most 1 KiB on each side while preserving exact boundary behavior.
        let lo = t.ceil_char_boundary(a.saturating_sub(IME_TEXT_CONTEXT_BYTES));
        let start = t[lo..a].rfind('\n').map_or(lo, |i| lo + i + 1);
        let hi = t.floor_char_boundary(b.saturating_add(IME_TEXT_CONTEXT_BYTES).min(t.len()));
        let end = t[b..hi].find('\n').map_or(hi, |i| b + i);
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
            if let Effect::Commit(s) = effect {
                self.commit_composed(&s);
                if let Cow::Owned(mut owned) = s {
                    crate::wipe(&mut owned);
                }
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
#[path = "ime_tests.rs"]
mod tests;
