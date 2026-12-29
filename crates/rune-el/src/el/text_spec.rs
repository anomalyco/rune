//! [`TextSpec`]: what a text element shows and how it lays out.
use crate::cold::Cold;
use crate::color::Color;
use crate::el::Align;
#[cfg(any(test, feature = "test-helpers"))]
use crate::text::Link;
use crate::tok::TextStyle;

mod decorations;
mod flags;
mod path;
mod ranges;
mod rich_copy;
mod shared_spans;
mod storage;
#[doc(hidden)] pub mod style_ref;
#[doc(hidden)] pub mod text_str;

pub use decorations::{LineFill, TextShadow, TextStroke};
pub use path::{TextAnchor, TextPath};
#[doc(hidden)] pub use decorations::{Elide, MAX_TEXT_SHADOW_BLUR, MAX_TEXT_STROKE_WIDTH};
pub use flags::{TextDir, TextDirEvent, TextFlags, step_text_dir};
#[doc(hidden)] pub use ranges::{Extract, LinkIds, sort_dedup_a11y_replacements, wipe_links, wipe_string};
pub use shared_spans::{SealedSpanProof, SharedSpans};
#[doc(hidden)] pub use shared_spans::spans_already_flat;
pub use rich_copy::{RichCopySpec, wipe_rich_copy_spec};
#[doc(hidden)] pub use storage::{InlineAnchor, TextCold, TextExtra, TextRare, TrailingLastLine};
pub use style_ref::StyleBox;
#[doc(hidden)] pub use style_ref::StyleRef;
pub use text_str::{InlineTextStr, IntoTextStr, TextStr};

/// What streaming text reveal ([`El::reveal`](crate::El::reveal)) schedules fade starts for.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RevealUnit {
    /// One fade start per whitespace-delimited word (default).
    #[default]
    Word = 0,
    /// One fade start per non-whitespace Unicode extended grapheme cluster (UAX #29), keeping
    /// combining marks and joined emoji intact and accelerating through long bursts.
    Grapheme = 1,
}

/// A text element's record. Hot fields stay inline (112 bytes on 64-bit, so `Rc<TextSpec>` fits
/// in two 64-byte cache lines); the 88-byte `TextStyle` is shared through an interned `StyleRef`
/// (accessible as `spec.style` via `Deref`), and rarely set extras (links, rings, pills, copy
/// rules, authored `source`, live text) wait behind `cold`, allocated on the first write.
#[derive(Clone)]
pub struct TextSpec {
    pub content: TextStr,
    pub spans: SharedSpans,
    /// Interned `TextStyle` (`None` = `BODY`), read as `spec.style` via `Deref<Target = StyleBox>`.
    #[doc(hidden)] pub style_ref: StyleRef,
    pub cold: Cold<TextCold>,
    /// Cached [`crate::text::shape_key`] when `flags.has(TextFlags::SHAPE_KEYED)` is set.
    #[doc(hidden)] pub shape_key: u64,
    pub color: Color,
    /// Display scale bits matching `shape_key` when `TextFlags::SHAPE_KEYED` is set.
    #[doc(hidden)] pub shape_scale: u32,
    /// Streaming word reveal: words that arrive after mount fade in over this many seconds
    /// (negative: no reveal tracking).
    pub reveal: f32,
    /// Wrapped lines shown before "…" ends the last (see [`El::max_lines`](crate::El::max_lines)); 0 for all.
    #[doc(hidden)] pub max_lines: u32,
    /// Packed internal booleans and small enums (`elide`, `case`, `dir`), keeping `TextSpec` at
    /// 112 bytes without allocating `TextCold` on plain text.
    #[doc(hidden)] pub flags: TextFlags,
    pub align: Align,
    /// Wrap at the element's width (its height follows the text).
    pub wrap: bool,
    /// One line, cut with an ellipsis when wider than the element.
    pub truncate: bool,
    /// Fade the overflowing trailing edge rather than replacing text with an ellipsis.
    pub truncate_fade: bool,
    /// Spread wrapped lines to fill the width (see [`El::justify`](crate::El::justify)).
    pub justify: bool,
    /// See [`El::selectable`](crate::El::selectable).
    #[doc(hidden)] pub selectable: bool,
    pub redacted: bool,
    /// See [`El::exact_lines`](crate::El::exact_lines): the height is its lines' own, unrounded,
    /// unless [`El::rounded_lines`](crate::El::rounded_lines) rounds it to device pixels.
    #[doc(hidden)] pub exact_lines: bool,
    /// See [`El::by_line`](crate::El::by_line): one shaped [`Layout`](crate::text::Layout) per line.
    #[doc(hidden)] pub by_line: bool,
    /// What streaming reveal schedules fade starts for (default: [`RevealUnit::Word`]).
    #[doc(hidden)] pub reveal_unit: RevealUnit,
}

impl std::ops::Deref for TextSpec {
    type Target = StyleBox;
    #[inline(always)]
    fn deref(&self) -> &StyleBox {
        self.style_ref.as_box()
    }
}

// Every text carries one of these: a field few texts set goes in `TextCold`, not here.
// 112 bytes on 64-bit so `Rc<TextSpec>` (+16-byte header) fits cleanly in two 64-byte cache lines.
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TextSpec>() == 112);
#[cfg(any(target_pointer_width = "64", target_pointer_width = "32"))]
const _: () = assert!(std::mem::size_of::<TextCold>() <= 96);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<TextRare>() <= 160);

impl TextSpec {
    /// A plain text showing `content`, in the body style.
    #[doc(hidden)] pub fn new(content: TextStr) -> TextSpec {
        TextSpec {
            content,
            spans: SharedSpans::EMPTY,
            style_ref: StyleRef::NONE,
            cold: Cold::NONE,
            shape_key: 0,
            color: Color::WHITE,
            shape_scale: 0,
            reveal: -1.0,
            max_lines: 0,
            flags: TextFlags::default(),
            align: Align::Start,
            wrap: false,
            truncate: false,
            truncate_fade: false,
            justify: false,
            selectable: false,
            redacted: false,
            exact_lines: true,
            by_line: false,
            reveal_unit: RevealUnit::Word,
        }
    }

    /// Whether two text specs share the exact same interned style allocation (or both use `BODY`).
    #[inline(always)]
    #[doc(hidden)] pub fn style_ptr_eq(a: &Self, b: &Self) -> bool {
        StyleRef::ptr_eq(&a.style_ref, &b.style_ref)
    }

    /// Replaces this text's style assuming the caller already proved `style` differs from it.
    #[inline]
    pub(crate) fn set_style_changed(&mut self, style: &TextStyle) {
        self.style_ref = if self.style_ref.is_none() {
            StyleRef::intern_non_body(style)
        } else {
            StyleRef::from_style_ref(style)
        };
    }

    /// Replaces this text's style, sharing repeated or default (`BODY`) styles via `StyleRef`.
    #[inline]
    #[doc(hidden)] pub fn set_style(&mut self, style: TextStyle) {
        if !self.style_ref.matches_ref(&style) {
            self.set_style_changed(&style);
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn shape(&self) -> Option<(u32, u64)> {
        if self.flags.has(TextFlags::SHAPE_KEYED) {
            Some((self.shape_scale, self.shape_key))
        } else {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_shape(&mut self, shape: Option<(u32, u64)>) {
        match shape {
            Some((scale, key)) => {
                self.shape_scale = scale;
                self.shape_key = key;
                self.flags.set(TextFlags::SHAPE_KEYED, true);
            }
            None => self.clear_shape(),
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn clear_shape(&mut self) {
        self.flags.set(TextFlags::SHAPE_KEYED, false);
        self.shape_scale = 0;
        self.shape_key = 0;
    }

    /// Marks shape hashing as deferred for an offscreen row while retaining `scale_bits` so
    /// subsequent unchanged rebuilds at the same display scale still prove `plain_reuse` parity.
    #[inline(always)]
    #[doc(hidden)] pub fn defer_shape_at_scale(&mut self, scale_bits: u32) {
        self.flags.set(TextFlags::SHAPE_KEYED, false);
        self.shape_scale = scale_bits;
        self.shape_key = 0;
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn inked(&self) -> bool { self.flags.has(TextFlags::INKED) }
    #[inline(always)]
    #[doc(hidden)] pub fn set_inked(&mut self, on: bool) { self.flags.set(TextFlags::INKED, on); }

    #[inline(always)]
    #[doc(hidden)] pub const fn wrap_anywhere(&self) -> bool { self.flags.has(TextFlags::WRAP_ANYWHERE) }
    #[inline(always)]
    #[doc(hidden)] pub fn set_wrap_anywhere(&mut self, on: bool) { self.flags.set(TextFlags::WRAP_ANYWHERE, on); }

    #[inline(always)]
    #[doc(hidden)] pub const fn elide(&self) -> Elide { self.flags.elide() }
    #[inline(always)]
    #[doc(hidden)] pub fn set_elide(&mut self, elide: Elide) { self.flags.set_elide(elide); }

    #[inline(always)]
    #[doc(hidden)] pub const fn case(&self) -> Option<crate::TextCase> { self.flags.case() }
    #[inline(always)]
    #[doc(hidden)] pub fn set_case(&mut self, case: Option<crate::TextCase>) {
        if case.is_some() && self.flags.has_sealed_isolates() {
            self.unseal_isolates();
        }
        self.flags.set_case(case);
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn dir(&self) -> TextDir { self.flags.dir() }
    #[inline(always)]
    #[doc(hidden)] pub fn set_dir(&mut self, dir: TextDir) { self.flags.set_dir(dir); }

    /// Updates [`Self::dir`] to `next`, preserving any cached shape key when both the previous
    /// and new directions resolve independently of `content` (every variant except
    /// [`TextDir::Plaintext`]) by toggling the outermost XOR masks in [`crate::text::directed`]
    /// and [`crate::text::byte_ordered`].
    #[inline]
    #[doc(hidden)] pub fn set_dir_preserving_shape(&mut self, next: TextDir) {
        let old = self.dir();
        if old == next {
            return;
        }
        self.set_dir(next);
        if self.redacted {
            self.clear_shape();
            return;
        }
        let dir_parts = |dir: TextDir| match dir {
            TextDir::Auto => Some((crate::text::BaseDirection::Auto, false)),
            TextDir::Fixed(flow) => Some((flow.base(), false)),
            TextDir::ByteOrder => Some((crate::text::BaseDirection::Ltr, true)),
            TextDir::Plaintext(_) => None,
        };
        if let (Some((scale_bits, key)), Some((old_base, old_bo)), Some((new_base, new_bo))) =
            (self.shape(), dir_parts(old), dir_parts(next))
        {
            let key = crate::text::directed(crate::text::byte_ordered(key, old_bo), old_base);
            let key = crate::text::byte_ordered(crate::text::directed(key, new_base), new_bo);
            self.set_shape(Some((scale_bits, key)));
        } else {
            self.clear_shape();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn take_source(&mut self) -> Option<Box<crate::text::CaseSource>> {
        if self.cold.get().is_some_and(|c| c.source.is_some()) {
            self.cold.source.take()
        } else {
            None
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_source(&mut self) {
        if self.cold.get().is_some_and(|c| c.source.is_some()) {
            self.cold.source = None;
        }
    }

    /// A glyph-less positioned text layer backed by `positioned` (selectable by default,
    /// leaving `content` empty so view builds copy zero bytes).
    #[doc(hidden)] pub fn new_positioned(positioned: crate::text::PositionedText) -> TextSpec {
        crate::el::used::mark_clipboard();
        crate::el::used::mark_selection();
        let mut spec = TextSpec::new(TextStr::EMPTY);
        spec.selectable = true;
        spec.flags.set(TextFlags::SELECTABLE_CURSOR, true);
        spec.cold.positioned = Some(positioned);
        spec
    }

    /// The backing `PositionedText`, when this text was created with `rune::positioned_text`.
    #[inline(always)]
    #[doc(hidden)] pub fn positioned(&self) -> Option<&crate::text::PositionedText> {
        self.cold.positioned.as_ref()
    }

    /// Whether this text's drawn bytes live directly in the sibling [`crate::el::InputSpec::edit`].
    #[inline(always)]
    #[doc(hidden)] pub const fn is_input_plain_content(&self) -> bool { self.flags.has(TextFlags::INPUT_PLAIN_CONTENT) }

    #[inline(always)]
    #[doc(hidden)] pub fn set_input_plain_content(&mut self, on: bool) { self.flags.set(TextFlags::INPUT_PLAIN_CONTENT, on); }

    /// The text's content bytes: `positioned.text()` when backed by `PositionedText`, else
    /// `self.content`. Callers that may see a plain `text_input` must use [`Self::display_str`].
    #[inline(always)]
    #[doc(hidden)] pub fn content_str(&self) -> &str {
        debug_assert!(!self.is_input_plain_content(), "INPUT_PLAIN_CONTENT TextSpec read without sibling InputSpec");
        self.cold.positioned.as_ref().map_or(self.content.as_str(), crate::text::PositionedText::text)
    }

    /// The text's content as UTF-8 bytes without re-validating inline [`TextStr`] storage:
    /// `positioned.text().as_bytes()` when backed by `PositionedText`, else `self.content.as_bytes()`.
    /// Callers that may see a plain `text_input` must use [`Self::display_str`].
    #[inline(always)]
    #[doc(hidden)] pub fn content_bytes(&self) -> &[u8] {
        debug_assert!(!self.is_input_plain_content(), "INPUT_PLAIN_CONTENT TextSpec read without sibling InputSpec");
        if self.cold.is_empty() {
            return self.content.as_bytes();
        }
        self.positioned().map_or_else(|| self.content.as_bytes(), |p| p.text().as_bytes())
    }

    /// Returns whether `self` and `other` hold identical UTF-8 content without re-validating inline
    /// [`TextStr`] storage, preserving [`TextStr`]'s pointer-equality fast paths when neither spec
    /// is backed by `PositionedText`. Callers that may see a plain `text_input` must use
    /// [`Self::display_str`].
    #[inline(always)]
    #[doc(hidden)] pub fn content_eq(&self, other: &Self) -> bool {
        debug_assert!(!self.is_input_plain_content(), "INPUT_PLAIN_CONTENT TextSpec read without sibling InputSpec");
        debug_assert!(!other.is_input_plain_content(), "INPUT_PLAIN_CONTENT TextSpec read without sibling InputSpec");
        if self.cold.is_empty() && other.cold.is_empty() {
            return self.content == other.content;
        }
        match (self.positioned(), other.positioned()) {
            (None, None) => self.content == other.content,
            (a, b) => {
                a.map_or_else(|| self.content.as_bytes(), |p| p.text().as_bytes())
                    == b.map_or_else(|| other.content.as_bytes(), |p| p.text().as_bytes())
            }
        }
    }

    /// Drawn text slice: borrows `input.edit.text` directly when `INPUT_PLAIN_CONTENT` is set
    /// (plain, non-secure, un-transformed, non-composing `text_input`), else [`Self::content_str`].
    #[inline(always)]
    #[doc(hidden)] pub fn display_str<'a>(&'a self, input: Option<&'a crate::el::InputSpec>) -> &'a str {
        if self.is_input_plain_content() && let Some(inp) = input {
            return inp.edit.text.as_str();
        }
        self.content_str()
    }

    /// Syncs a text field's display storage from `edit`: drops `self.content` and borrows
    /// `edit.text` directly when `edit.is_direct_display()`, registers a certified preedit hint
    /// for non-secure untransformed IME composition, and otherwise stores owned `edit.display().0`
    /// (always used for secure/revealed and display-transformed fields).
    #[doc(hidden)] pub fn sync_input_content(&mut self, edit: &mut crate::edit::TextEdit) {
        if edit.is_direct_display() {
            if !self.content.is_empty() || self.content.capacity() > 0 {
                if self.redacted { self.content.wipe(); }
                self.content = TextStr::EMPTY;
            }
            self.set_input_plain_content(true);
            self.clear_shape();
            if !self.redacted && !edit.text.is_empty() {
                let text_hash = edit
                    .certified_text_hash()
                    .unwrap_or_else(|| edit.certify_text_hash());
                let (ptr, len, model_id, rev) = (
                    edit.text.as_ptr().addr(),
                    edit.text.len(),
                    edit.model_id(),
                    edit.content_revision(),
                );
                let last = edit_last_tuple(edit);
                crate::text::edit::hints::note_edit_hint(ptr, len, model_id, rev, text_hash, last);
                if let Some(prev) = edit_prev_tuple(edit) {
                    crate::text::edit::hints::note_prev_edit_hint(ptr, len, model_id, rev, Some(prev));
                }
            }
        } else if !self.redacted && let Some(pre) = edit.certified_preedit_display() {
            let last = edit_last_tuple(edit);
            let model_id = edit.model_id();
            let rev = edit.content_revision();
            self.replace_content(TextStr::from(pre.text));
            if !self.content.is_empty() {
                let (ptr, len) = (self.content.as_ptr().addr(), self.content.len());
                crate::text::edit::hints::note_preedit_hint(
                    ptr,
                    len,
                    model_id,
                    rev,
                    pre.base_hash,
                    (pre.display_hash, pre.at, pre.removed, pre.inserted),
                    last,
                );
                if let Some(prev) = edit_prev_tuple(edit) {
                    crate::text::edit::hints::note_prev_edit_hint(ptr, len, model_id, rev, Some(prev));
                }
            }
        } else {
            self.replace_content(edit.display().0.into());
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub const fn greedy(&self) -> bool { self.flags.has(TextFlags::GREEDY) }

    #[inline(always)] #[doc(hidden)] pub const fn collapses_hard_breaks(&self) -> bool { !self.wrap && (self.truncate || self.truncate_fade) }

    /// Whether this text carries any display-only projection (`El::text_case`,
    /// `El::text_case_range`, static-text `El::conceal` / `El::replace_range`, or single-line truncation hard breaks).
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    #[doc(hidden)] pub fn has_display_projection(&self) -> bool {
        if self.case().is_none() && self.cold.get().is_none() {
            return self.collapses_hard_breaks()
                && crate::text::CaseSource::contains_hard_line_break_bytes(self.content.as_bytes());
        }
        self.has_display_projection_slow()
    }

    #[cold]
    #[inline(never)]
    fn has_display_projection_slow(&self) -> bool {
        self.case().is_some()
            || self.cold.get().is_some_and(|c| {
                !c.case_ranges.is_empty() || !c.concealed.is_empty() || !c.replacements.is_empty()
            })
            || (self.collapses_hard_breaks()
                && crate::text::CaseSource::contains_hard_line_break_bytes(self.content.as_bytes()))
    }

    #[inline(always)]
    fn content_str_with_cold<'a>(&'a self, cold: Option<&'a TextCold>) -> &'a str {
        debug_assert!(!self.is_input_plain_content(), "INPUT_PLAIN_CONTENT TextSpec read without sibling InputSpec");
        cold.and_then(|c| c.rare.get())
            .and_then(|r| r.extra.get())
            .and_then(|e| e.positioned.as_ref())
            .map_or(self.content.as_str(), crate::text::PositionedText::text)
    }

    /// Borrowed read-only layout inputs for `rune-text`.
    #[doc(hidden)] pub fn as_text_input(&self, scale: f32, input: bool) -> crate::text::TextInput<'_> {
        let cold = self.cold.get();
        let content = self.content_str_with_cold(cold);
        self.as_text_input_with_key_cold(content, self.shape_key_for(content, scale), input, cold)
    }

    /// Borrowed read-only layout inputs resolving plain input content against `input`.
    #[doc(hidden)] pub fn as_text_input_with<'a>(&'a self, input: Option<&'a crate::el::InputSpec>, scale: f32) -> crate::text::TextInput<'a> {
        let cold = self.cold.get();
        let single_line = input.is_some_and(|i| i.single_line);
        let content = if self.is_input_plain_content() && let Some(inp) = input {
            inp.edit.text.as_str()
        } else {
            self.content_str_with_cold(cold)
        };
        let shape_key = self.shape_key_with(input, content, scale);
        let mut out = self.as_text_input_with_key_cold(content, shape_key, input.is_some() && !single_line, cold);
        if single_line { out.by_paragraph = false; }
        out.masked_display = match input {
            Some(inp) => inp.edit.is_masked(),
            None => self.redacted && cold.is_some_and(|c| !c.secure_revealed && c.secure_concealed),
        };
        out
    }

    /// Borrowed read-only layout inputs over an already-resolved `content` slice.
    #[doc(hidden)] pub fn as_text_input_for<'a>(&'a self, content: &'a str, scale: f32, input: bool) -> crate::text::TextInput<'a> {
        self.as_text_input_with_key_cold(content, self.shape_key_for(content, scale), input, self.cold.get())
    }

    /// Borrowed read-only layout inputs for auxiliary text (such as a field's placeholder) whose
    /// bytes differ from this spec's shape-keyed content. Leaves `shape_key` unset without
    /// consulting [`Self::shape_key_for`], drops content-indexed spans, no-wrap ranges, and span
    /// styles, preserves `redacted` with `masked_display = false`, and applies `style`.
    #[doc(hidden)] pub fn as_text_input_unkeyed<'a>(&'a self, content: &'a str, style: TextStyle) -> crate::text::TextInput<'a> {
        let mut out = self.as_text_input_with_key_cold(content, None, false, self.cold.get());
        out.spans = &[];
        out.no_wrap_ranges = &[];
        out.span_styles = &[];
        out.span_boxes = &[];
        out.style = style;
        out
    }

    fn as_text_input_with_key_cold<'a>(
        &'a self,
        content: &'a str,
        shape_key: Option<u64>,
        input: bool,
        cold: Option<&'a TextCold>,
    ) -> crate::text::TextInput<'a> {
        let spans: &[crate::text::Span] =
            if self.spans.proof().is_paint_only_and_disjoint() { &[] } else { &self.spans };
        let rare = cold.and_then(|c| c.rare.get());
        let extra = rare.and_then(|r| r.extra.get());
        let mut out = crate::text::TextInput {
            shape_key,
            wrap_anywhere: self.wrap_anywhere(),
            pretty: self.pretty(),
            balance: !input && self.balance(),
            total_fit: self.total_fit(),
            redacted: self.redacted,
            by_line: self.by_line,
            by_paragraph: self.by_paragraph_with_extra(content, input, extra),
            dir: self.dir(),
            ..crate::text::TextInput::plain(content, spans, self.style)
        };
        if let Some(cold) = cold {
            out.mono_tab_columns = cold.mono_tab_columns;
            out.text_indent = cold.text_indent;
            out.language = cold.lang;
            if let Some(rare) = rare {
                out.no_wrap_ranges = &rare.no_wrap_ranges;
                out.span_styles = &rare.span_styles;
                if let Some(extra) = extra {
                    out.blocks = &extra.blocks;
                    out.code_block = extra.code_block_style.layout();
                    out.pills = &extra.pills;
                    out.span_boxes = &extra.span_boxes;
                    out.inline_boxes = &extra.inline_boxes;
                    out.line_widgets = &extra.line_widgets;
                    out.element_features = &extra.font_features;
                    out.line_height_mode = extra.line_height_mode;
                    out.word_break = extra.word_break; out.wrap_trailing_spaces = extra.wrap_trailing_spaces;
                    out.text_box_trim = extra.text_box_trim;
                    out.text_box_edge = extra.text_box_edge; out.word_spacing = extra.word_spacing; out.font_width = extra.font_width; out.font_synthesis = extra.font_synthesis;
                    out.hanging_indent = extra.hanging_indent;
                    out.line_layouts = &extra.line_layouts;
                }
            }
        }
        out
    }

    /// The palette its rich decorations draw in.
    #[doc(hidden)] pub fn rich_style(&self) -> crate::edit::RichStyle {
        self.cold.rich_style.unwrap_or_default()
    }

    /// Hashes what shaping depends on once, so measuring and laying the text out at each width
    /// this commit reuses it. Secure text keeps no content-derived key.
    #[doc(hidden)] pub fn key_shape(&mut self, scale: f32) {
        self.key_shape_with(None, scale);
    }

    /// Like [`Self::key_shape`], resolving plain input content against `input`.
    #[doc(hidden)] pub fn key_shape_with(&mut self, input: Option<&crate::el::InputSpec>, scale: f32) {
        if self.redacted {
            self.clear_shape();
            return;
        }
        let content = self.display_str(input);
        let certified_hash = if self.is_input_plain_content() {
            input.and_then(|inp| inp.edit.certified_text_hash())
        } else if let Some(inp) = input
            && !inp.edit.is_secure()
            && !inp.edit.has_display_transforms()
            && inp.edit.preedit().is_some()
            && inp.edit.certified_text_hash().is_some()
        {
            crate::text::edit::hints::hint_content_hash(content)
        } else {
            None
        };
        let key = if let Some(inp) = input
            && !inp.single_line
            && let Some(content_hash) = certified_hash
            && self.by_paragraph_for(content, true)
            && content.contains('\n')
        {
            self.para_input_shape_key(content, content_hash, scale)
        } else {
            self.fresh_shape_key_for(content, scale)
        };
        if let Some(content_hash) = certified_hash {
            crate::text::edit::hints::certify_edit_hint_shape(
                content.as_ptr().addr(),
                content.len(),
                content_hash,
                key,
            );
        }
        self.set_shape(Some((scale.to_bits(), key)));
    }

    /// The key [`Self::key_shape`] kept at `scale`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn shape_key(&self, scale: f32) -> Option<u64> {
        self.shape_key_for(self.content_str(), scale)
    }

    /// The key [`Self::key_shape_with`] kept at `scale`, checked against `content` in debug builds.
    #[doc(hidden)] pub fn shape_key_for(&self, content: &str, scale: f32) -> Option<u64> {
        self.shape_key_with(None, content, scale)
    }

    /// Like [`Self::shape_key_for`], allowing the certified multi-paragraph input fast-path key.
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    #[doc(hidden)] pub fn shape_key_with(
        &self,
        input: Option<&crate::el::InputSpec>,
        content: &str,
        scale: f32,
    ) -> Option<u64> {
        let (_, key) = self.shape().filter(|s| s.0 == scale.to_bits())?;
        #[cfg(debug_assertions)]
        {
            let fast_ok = input.is_none_or(|i| !i.single_line)
                && self.by_paragraph_for(content, true)
                && content.contains('\n')
                && key == self.para_input_shape_key(content, crate::edit::TextEdit::hash_bytes(content.as_bytes()), scale);
            debug_assert!(
                fast_ok || key == self.fresh_shape_key_for(content, scale),
                "a text changed after its shape key was taken",
            );
        }
        Some(key)
    }

    /// Explicit or inherited [`TextWrap`](crate::text::TextWrap), or `None` to follow the global
    /// [`crate::text::set_pretty_wrap`] default.
    #[inline]
    #[doc(hidden)] pub fn explicit_text_wrap(&self) -> Option<crate::text::TextWrap> {
        if self.flags.has(TextFlags::GREEDY) {
            return Some(crate::text::TextWrap::Greedy);
        }
        self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()).and_then(|e| e.text_wrap)
    }

    /// Sets this text's explicit [`TextWrap`](crate::text::TextWrap) mode without allocating cold
    /// storage for [`TextWrap::Greedy`](crate::text::TextWrap::Greedy).
    #[doc(hidden)] pub fn set_text_wrap_mode(&mut self, mode: crate::text::TextWrap) {
        match mode {
            crate::text::TextWrap::Greedy => {
                self.flags.set(TextFlags::GREEDY, true);
                if let Some(extra) = self.cold.get_mut_if_some().and_then(|c| c.rare.get_mut_if_some()).and_then(|r| r.extra.get_mut_if_some()) {
                    extra.text_wrap = None;
                }
            }
            crate::text::TextWrap::Pretty | crate::text::TextWrap::Balance => {
                self.flags.set(TextFlags::GREEDY, false);
                self.cold.text_wrap = Some(mode);
            }
        }
    }

    /// Resolved [`TextWrap`](crate::text::TextWrap), falling back to [`crate::text::pretty_wrap`].
    #[inline]
    #[doc(hidden)] pub fn resolved_text_wrap(&self) -> crate::text::TextWrap {
        self.explicit_text_wrap().unwrap_or_else(|| {
            if crate::text::pretty_wrap() { crate::text::TextWrap::Pretty } else { crate::text::TextWrap::Greedy }
        })
    }

    /// Whether its lines break as Chromium's `text-wrap-style: pretty` does.
    #[doc(hidden)] pub fn pretty(&self) -> bool {
        !self.redacted && !self.justify && self.resolved_text_wrap() == crate::text::TextWrap::Pretty
    }

    /// Whether its lines break as CSS `text-wrap: balance` does.
    #[doc(hidden)] pub fn balance(&self) -> bool {
        !self.redacted && !self.justify && self.resolved_text_wrap() == crate::text::TextWrap::Balance
    }

    /// Whether its justified lines break total-fit ([`El::justify_total_fit`](crate::El::justify_total_fit)).
    #[doc(hidden)] pub fn total_fit(&self) -> bool {
        self.justify && self.wrap && self.flags.has(TextFlags::TOTAL_FIT)
    }

    #[inline(always)]
    fn pills_with_cold(cold: Option<&TextCold>) -> &[crate::text::PillChip] {
        cold.and_then(|c| c.rare.get())
            .and_then(|r| r.extra.get())
            .map_or(&[], |e| e.pills.as_slice())
    }

    /// [`crate::text::shape_key`] of `content` with this text's style and attributes.
    #[doc(hidden)] pub fn fresh_shape_key_for(&self, content: &str, scale: f32) -> u64 {
        let cold = self.cold.get();
        let key = crate::text::shape_key(content, if self.spans.proof().is_paint_only() { &[] } else { &self.spans }, self.style, scale, self.wrap_anywhere(), Self::pills_with_cold(cold));
        self.mix_shape_attrs_cold(key, content, cold)
    }

    fn para_input_shape_key(&self, content: &str, text_hash: u64, scale: f32) -> u64 {
        let cold = self.cold.get();
        let style_key = crate::text::shape_key("", if self.spans.proof().is_paint_only() { &[] } else { &self.spans }, self.style, scale, self.wrap_anywhere(), Self::pills_with_cold(cold));
        let key = style_key.rotate_left(13)
            ^ text_hash.wrapping_mul(0x9e37_79b9_7f4a_7c15)
            ^ (content.len() as u64).wrapping_mul(0x517c_c1b7_2722_0a95)
            ^ 0x7061_7261_696e_7075;
        self.mix_shape_attrs_cold(key, content, cold)
    }

    fn mix_shape_attrs_cold(&self, mut key: u64, content: &str, cold: Option<&TextCold>) -> u64 {
        if let Some(cold) = cold {
            let rare = cold.rare.get();
            let extra = rare.and_then(|r| r.extra.get());
            if let Some(e) = extra {
                if !e.span_boxes.is_empty() { key = crate::text::mix_span_boxes(key, &e.span_boxes); }
                if !e.inline_boxes.is_empty() { key = crate::text::mix_inline_boxes(key, &e.inline_boxes); }
                if !e.line_widgets.is_empty() { key = crate::text::mix_line_widgets(key, &e.line_widgets); }
            }
            if let Some(r) = rare {
                if !r.no_wrap_ranges.is_empty() { key = crate::text::mix_no_wrap_ranges(key, &r.no_wrap_ranges); }
                if !r.span_styles.is_empty() { key = crate::text::mix_span_styles(key, &r.span_styles); }
            }
            if let Some(e) = extra && !e.font_features.is_empty() { key = crate::text::mix_element_features(key, &e.font_features); }
            if cold.mono_tab_columns != crate::text::DEFAULT_MONO_TAB_COLUMNS { key = crate::text::mix_mono_tab_columns(key, cold.mono_tab_columns); }
            if let Some(e) = extra && e.line_height_mode != crate::text::LineHeightMode::Relative { key = crate::text::mix_line_height_mode(key, e.line_height_mode); }
            if let Some(e) = extra { if e.word_break != crate::text::WordBreak::Normal { key = crate::text::mix_word_break(key, e.word_break); } if e.wrap_trailing_spaces { key = crate::text::mix_wrap_trailing_spaces(key, true); } }
            if let Some(e) = extra { if e.text_box_trim != crate::text::TextBoxTrim::None { key = crate::text::mix_text_box_trim(key, e.text_box_trim, e.text_box_edge); } key = crate::text::mix_font_extras(key, e.word_spacing, e.font_width, e.font_synthesis); }
            if cold.lang.is_some() { key = crate::text::mix_language(key, cold.lang); }
        }
        if self.total_fit() { key ^= 0x7475_7466_6974_0001; }
        crate::text::byte_ordered(crate::text::directed(key, self.base_for(content)), self.dir() == TextDir::ByteOrder)
    }

    /// The paragraph direction `content` lays out in as one layout.
    #[doc(hidden)] pub fn base_for(&self, content: &str) -> crate::text::BaseDirection {
        match self.dir() {
            TextDir::Fixed(flow) => flow.base(),
            TextDir::ByteOrder => crate::text::BaseDirection::Ltr,
            TextDir::Auto => crate::text::BaseDirection::Auto,
            // A paragraph with no strong character reads the way the element does.
            TextDir::Plaintext(flow) => match crate::Direction::of(content) {
                Some(crate::Direction::Rtl) => crate::text::BaseDirection::Rtl,
                Some(_) => crate::text::BaseDirection::Ltr,
                None => flow.unwrap_or_default().base(),
            },
        }
    }

    /// Whether it lays out one paragraph at a time ([`crate::text::ParagraphLayout`]).
    #[doc(hidden)] pub fn by_paragraph(&self, input: bool) -> bool {
        self.by_paragraph_for(self.content_str(), input)
    }

    #[inline]
    fn by_paragraph_with_extra(&self, content: &str, input: bool, extra: Option<&TextExtra>) -> bool {
        if !(input || self.by_line) || self.redacted || self.truncate || self.truncate_fade || self.max_lines != 0 {
            return false;
        }
        match extra {
            None => self.by_line || matches!(self.dir(), TextDir::Plaintext(_)) || content.contains('\n'),
            Some(e) => {
                e.live.is_none() && e.advance_in.is_none() && e.text_path.is_none()
                    && e.inline_boxes.is_empty() && !e.text_columns.is_active()
                    && e.text_box_trim == crate::text::TextBoxTrim::None
                    && (input || e.text_wrap != Some(crate::text::TextWrap::Balance))
                    && (self.by_line
                        || (input && (!e.line_widgets.is_empty() || !e.line_layouts.is_empty()))
                        || matches!(self.dir(), TextDir::Plaintext(_))
                        || content.contains('\n')
                        || (!e.code_block_style.layout().is_default()
                            && e.blocks.contains(&crate::edit::Block::Code)))
            }
        }
    }

    /// Like [`Self::by_paragraph`], inspecting an already-resolved `content` slice.
    #[doc(hidden)] pub fn by_paragraph_for(&self, content: &str, input: bool) -> bool {
        self.by_paragraph_with_extra(content, input, self.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.extra.get()))
    }

    /// Resets every field except `content` to match [`TextSpec::new`], leaving the caller in
    /// charge of replacing `content` with [`TextStr::EMPTY`] first to avoid a duplicate write.
    #[inline]
    pub(crate) fn reset_for_pool_except_content(&mut self) {
        debug_assert!(self.content.is_empty() && self.content.is_static());
        let Self {
            content: _,
            spans,
            style_ref,
            cold,
            shape_key,
            color,
            shape_scale,
            reveal,
            max_lines,
            flags,
            align,
            wrap,
            truncate,
            truncate_fade,
            justify,
            selectable,
            redacted,
            exact_lines,
            by_line,
            reveal_unit,
        } = self;
        *spans = SharedSpans::EMPTY;
        *style_ref = StyleRef::NONE;
        *cold = Cold::NONE;
        *shape_key = 0;
        *color = Color::WHITE;
        *shape_scale = 0;
        *reveal = -1.0;
        *max_lines = 0;
        *flags = TextFlags::default();
        *align = Align::Start;
        *wrap = false;
        *truncate = false;
        *truncate_fade = false;
        *justify = false;
        *selectable = false;
        *redacted = false;
        *exact_lines = true;
        *by_line = false;
        *reveal_unit = RevealUnit::Word;
    }

    /// Resets every field to match [`TextSpec::new`]`(TextStr::EMPTY)`, dropping owned string,
    /// span, style, and cold payloads in place (strictly outside any TLS pool borrow).
    #[inline]
    #[doc(hidden)] pub fn reset_for_pool(&mut self) {
        self.content = TextStr::EMPTY;
        self.reset_for_pool_except_content();
    }
}

impl std::fmt::Debug for TextSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown = if self.redacted { "[redacted]" } else if self.is_input_plain_content() { "[input]" } else { self.content_str() };
        f.debug_struct("TextSpec")
            .field("content", &shown)
            .field("style", &self.style)
            .field("color", &self.color)
            .field("align", &self.align)
            .field("spans", &self.spans)
            .field("wrap", &self.wrap)
            .field("reveal", &self.reveal)
            .field("reveal_unit", &self.reveal_unit)
            .field("truncate", &self.truncate)
            .field("max_lines", &self.max_lines)
            .field("truncate_fade", &self.truncate_fade)
            .field("justify", &self.justify)
            .field("selectable", &self.selectable)
            .finish_non_exhaustive()
    }
}

#[inline]
fn last_edit_tuple(le: crate::edit::LastEdit) -> (u64, u64, u64, u64, u32, u32, u32) {
    (le.prev_rev, le.new_rev, le.prev_hash, le.new_hash, le.at, le.removed, le.inserted)
}

#[inline]
fn edit_last_tuple(edit: &crate::edit::TextEdit) -> Option<(u64, u64, u64, u64, u32, u32, u32)> {
    edit.last_edit().map(last_edit_tuple)
}

#[inline]
fn edit_prev_tuple(edit: &crate::edit::TextEdit) -> Option<(u64, u64, u64, u64, u32, u32, u32)> {
    edit.prev_edit().map(last_edit_tuple)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cold::Empty;
    use crate::el::Flow;

    const ALL_DIRS: [TextDir; 7] = [
        TextDir::Auto,
        TextDir::Fixed(Flow::Ltr),
        TextDir::Fixed(Flow::Rtl),
        TextDir::ByteOrder,
        TextDir::Plaintext(None),
        TextDir::Plaintext(Some(Flow::Ltr)),
        TextDir::Plaintext(Some(Flow::Rtl)),
    ];

    #[test]
    fn set_dir_preserving_shape_matches_fresh_across_all_pairs_and_scales() {
        let contents = ["", "hello world", "مرحبا بالعالم", "12345", "line 1\nline 2"];
        let scales = [1.0f32, 1.5, 2.0];
        let text_hash = 0x1234_5678_9abc_def0u64;

        for &content in &contents {
            for &scale in &scales {
                for total_fit in [false, true] {
                    for &old in &ALL_DIRS {
                        for &next in &ALL_DIRS {
                            let mut spec = TextSpec::new(TextStr::from(content));
                            if total_fit {
                                spec.wrap = true;
                                spec.justify = true;
                                spec.flags.set(TextFlags::TOTAL_FIT, true);
                            }
                            spec.set_dir(old);
                            spec.key_shape(scale);
                            spec.set_dir_preserving_shape(next);
                            assert_eq!(spec.dir(), next);

                            let preserves = old == next
                                || (!matches!(old, TextDir::Plaintext(_))
                                    && !matches!(next, TextDir::Plaintext(_)));
                            if preserves {
                                assert_eq!(
                                    spec.shape(),
                                    Some((scale.to_bits(), spec.fresh_shape_key_for(content, scale))),
                                    "content={content:?} scale={scale} total_fit={total_fit} {old:?} -> {next:?}",
                                );
                            } else {
                                assert_eq!(
                                    spec.shape(),
                                    None,
                                    "Plaintext transition must clear shape: {old:?} -> {next:?}",
                                );
                            }

                            // Same guarantee for `para_input_shape_key`.
                            let mut para = TextSpec::new(TextStr::from(content));
                            para.set_dir(old);
                            let pk = para.para_input_shape_key(content, text_hash, scale);
                            para.set_shape(Some((scale.to_bits(), pk)));
                            para.set_dir_preserving_shape(next);
                            if preserves {
                                assert_eq!(
                                    para.shape(),
                                    Some((scale.to_bits(), para.para_input_shape_key(content, text_hash, scale))),
                                    "para key mismatch: {old:?} -> {next:?}",
                                );
                            } else {
                                assert_eq!(para.shape(), None);
                            }
                        }
                    }
                }
            }
        }

        // Unkeyed specs stay unkeyed, and redacted specs clear any cached key on change.
        let mut unkeyed = TextSpec::new(TextStr::from_static("plain"));
        unkeyed.set_dir_preserving_shape(TextDir::Fixed(Flow::Ltr));
        assert_eq!(unkeyed.dir(), TextDir::Fixed(Flow::Ltr));
        assert_eq!(unkeyed.shape(), None);

        let mut redacted = TextSpec::new(TextStr::from_static("secret"));
        redacted.set_shape(Some((1.0f32.to_bits(), 0xdead_beef)));
        redacted.redacted = true;
        redacted.set_dir_preserving_shape(TextDir::Fixed(Flow::Ltr));
        assert_eq!(redacted.shape(), None);
    }

    #[test]
    fn mix_shape_attrs_skips_cold_when_empty_with_exact_parity() {
        let empty = TextCold::EMPTY;
        let seed = 0x0123_4567_89ab_cdefu64;
        assert_eq!(crate::text::mix_span_boxes(seed, &empty.span_boxes), seed);
        assert_eq!(crate::text::mix_inline_boxes(seed, &empty.inline_boxes), seed);
        assert_eq!(crate::text::mix_line_widgets(seed, &empty.line_widgets), seed);
        assert_eq!(crate::text::mix_no_wrap_ranges(seed, &empty.no_wrap_ranges), seed);
        assert_eq!(crate::text::mix_span_styles(seed, &empty.span_styles), seed);
        assert_eq!(crate::text::mix_element_features(seed, &empty.font_features), seed);
        assert_eq!(crate::text::mix_mono_tab_columns(seed, empty.mono_tab_columns), seed);
        assert_eq!(crate::text::mix_line_height_mode(seed, empty.line_height_mode), seed);
        assert_eq!(crate::text::mix_language(seed, empty.lang), seed);

        for &dir in &ALL_DIRS {
            for total_fit in [false, true] {
                let mut plain = TextSpec::new(TextStr::from_static("hello مرحبا"));
                plain.set_dir(dir);
                if total_fit {
                    plain.wrap = true;
                    plain.justify = true;
                    plain.flags.set(TextFlags::TOTAL_FIT, true);
                }
                let mut allocated = plain.clone();
                allocated.cold.lang = None;
                assert!(plain.cold.get().is_none());
                assert!(allocated.cold.get().is_some());
                assert_eq!(
                    plain.mix_shape_attrs_cold(seed, "hello مرحبا", plain.cold.get()),
                    allocated.mix_shape_attrs_cold(seed, "hello مرحبا", allocated.cold.get()),
                    "dir={dir:?} total_fit={total_fit}",
                );
            }
        }
    }

    #[test]
    fn single_cold_as_text_input_and_mix_order_match_populated_specs() {
        let plain = TextSpec::new(TextStr::from_static("hello\nworld"));
        let mut alloc = plain.clone();
        alloc.cold.rare.extra.line_height_mode = crate::text::LineHeightMode::Relative;
        assert!(plain.cold.get().is_none());
        assert!(alloc.cold.get().is_some());
        for input in [false, true] {
            let a = plain.as_text_input(1.5, input);
            let b = alloc.as_text_input(1.5, input);
            assert_eq!(a.content, b.content);
            assert_eq!(a.mono_tab_columns, b.mono_tab_columns);
            assert_eq!(a.line_height_mode, b.line_height_mode);
            assert_eq!(a.text_indent.to_bits(), b.text_indent.to_bits());
            assert_eq!(a.hanging_indent, b.hanging_indent);
            assert_eq!(a.by_paragraph, b.by_paragraph);
            assert_eq!(a.language, b.language);
            assert_eq!(a.code_block, b.code_block);
        }

        // Combined cold/rare/extra attributes must preserve the exact `TextInput::fresh_shape_key` order.
        let mut rich = TextSpec::new(TextStr::from_static("hello world"));
        rich.cold.no_wrap_ranges.push((0, 5));
        rich.cold.font_features.push((*b"liga", 0));
        rich.cold.mono_tab_columns = std::num::NonZeroU8::new(8).unwrap();
        rich.cold.line_height_mode = crate::text::LineHeightMode::Absolute;
        rich.cold.word_break = crate::text::WordBreak::KeepHangul;
        rich.cold.wrap_trailing_spaces = true;
        rich.cold.lang = Some(crate::text::Language::parse("ja").unwrap());
        rich.cold.inline_boxes.push(crate::text::InlineBoxRun {
            at: 5,
            slot: crate::text::InlineBox::new(10.0, 10.0),
            child: 0,
        });
        assert_eq!(
            rich.fresh_shape_key_for("hello world", 2.0),
            rich.as_text_input(2.0, false).fresh_shape_key(2.0),
        );
    }

    #[test]
    fn wrap_trailing_spaces_is_zero_alloc_when_off_and_cleared_by_nowrap_and_single_line() {
        assert_eq!(std::mem::size_of::<TextSpec>(), 112);
        let plain = crate::text("hello   ").nowrap();
        let ps = plain.text.as_ref().unwrap();
        assert!(ps.cold.get().is_none(), "nowrap must not allocate cold storage");
        assert!(!ps.cold.wrap_trailing_spaces);

        let wrapped = crate::text("hello   ").wrap_trailing_spaces();
        let ws = wrapped.text.as_ref().unwrap();
        assert!(ws.wrap && ws.cold.wrap_trailing_spaces);
        assert_ne!(ws.fresh_shape_key_for("hello   ", 1.0), ps.fresh_shape_key_for("hello   ", 1.0));

        let cleared = wrapped.nowrap();
        let cs = cleared.text.as_ref().unwrap();
        assert!(!cs.wrap && !cs.cold.wrap_trailing_spaces);
        assert_eq!(cs.fresh_shape_key_for("hello   ", 1.0), ps.fresh_shape_key_for("hello   ", 1.0));

        let edit = crate::edit::TextEdit::new("hello   ");
        let style = crate::tok::TextStyle::new(14.0, 400.0);
        let sl_before = crate::text_input(&edit, style).single_line().wrap_trailing_spaces();
        assert!(!sl_before.text.as_ref().unwrap().cold.wrap_trailing_spaces);
        let sl_after = crate::text_input(&edit, style).wrap_trailing_spaces().single_line();
        assert!(!sl_after.text.as_ref().unwrap().cold.wrap_trailing_spaces);
    }
}
