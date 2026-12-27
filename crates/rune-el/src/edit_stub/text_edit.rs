//! Inert stub `TextEdit` type matching `rune_edit::TextEdit`'s public API when `text-edit` is off.

use std::borrow::Cow;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::{Arc, Weak};

use rune_core::Affinity;
use rune_core::color::Color;
use rune_core::keys::{KeyEvent, KeyPlatform};
use rune_core::tok::TextStyle;
use rune_text_types::{Block, EditFlowRef, EditParagraph, Flow, Link, Span};

use super::types::{
    Caret, CaretStamp, Clause, DisplayMap, DraggedSlice, EditCmd, EditOutcome, History, HtmlImage,
    HtmlOptions, HtmlPill, Ime, ImeText, InputBudget, LastEdit, MULTILINE_SECURE_MASK, Mark,
    MarkRange, Masking, ParagraphInfo, PreeditDisplay, QuoteStyle, RichStyle, SavedCaret,
    TextReplacement, TextSubstitutions,
};

#[derive(Clone, Default, PartialEq)]
pub struct TextEdit {
    pub text: String,
    pub anchor: usize,
    pub focus: usize,
    pub focused: bool,
    #[doc(hidden)]
    pub affinity: Affinity,
    secure: bool,
    revealed: bool,
    line_mode: Option<bool>,
}

impl fmt::Debug for TextEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("TextEdit");
        if self.secure {
            s.field("text", &"[redacted]")
                .field("anchor", &"[redacted]")
                .field("focus", &"[redacted]");
        } else {
            s.field("text", &self.text)
                .field("anchor", &self.anchor)
                .field("focus", &self.focus);
        }
        s.field("focused", &self.focused)
            .field("secure", &self.secure)
            .field("revealed", &self.revealed)
            .finish_non_exhaustive()
    }
}

impl Hash for TextEdit {
    fn hash<H: Hasher>(&self, h: &mut H) {
        match self.masking() {
            Masking::Hidden { multiline: true } => {
                (!self.text.is_empty()).hash(h);
                (self.anchor != self.focus).hash(h);
            }
            Masking::Hidden { multiline: false } => {
                self.text.chars().count().hash(h);
                self.anchor.hash(h);
                self.focus.hash(h);
            }
            Masking::Plain | Masking::Shown => {
                self.text.hash(h);
                self.anchor.hash(h);
                self.focus.hash(h);
            }
        }
        self.focused.hash(h);
        self.affinity.hash(h);
        self.secure.hash(h);
        self.revealed.hash(h);
        self.is_single_line().hash(h);
    }
}

impl Drop for TextEdit {
    #[inline(never)]
    fn drop(&mut self) {
        rune_core::wipe(&mut self.text);
    }
}

impl TextEdit {
    pub const MAX_HISTORY_STEPS: usize = 128;

    /// Recommended `String` capacity (in bytes) for a non-secure `TextEdit` holding `len` UTF-8
    /// bytes, mirroring `rune_edit::TextEdit::editing_capacity` when `text-edit` is disabled.
    ///
    /// Clamps headroom to `isize::MAX as usize` whenever `len <= isize::MAX as usize` (matching
    /// `String::with_capacity`'s ceiling) and saturates at `usize::MAX` otherwise.
    #[inline]
    pub const fn editing_capacity(len: usize) -> usize {
        const MIN_LEN: usize = 64 * 1024;
        const MIN_SLACK: usize = 16 * 1024;
        const ALIGN: usize = 4096;
        if len < MIN_LEN {
            return len;
        }
        let eighth = len >> 3;
        let slack = if eighth > MIN_SLACK {
            eighth
        } else {
            MIN_SLACK
        };
        let target = len.saturating_add(slack);
        let cap = match target.checked_next_multiple_of(ALIGN) {
            Some(aligned) => aligned,
            None => target,
        };
        if len <= isize::MAX as usize && cap > isize::MAX as usize {
            isize::MAX as usize
        } else {
            cap
        }
    }

    pub fn new(text: impl Into<String>) -> TextEdit {
        Self { text: text.into(), ..Self::default() }
    }
    pub fn from_parts(text: impl Into<String>, _marks: Vec<MarkRange>, _blocks: Vec<Block>) -> TextEdit {
        Self::new(text)
    }
    pub fn rich(self) -> Self { self }
    pub fn is_rich(&self) -> bool { false }
    pub fn from_html(html_str: &str) -> TextEdit { Self::new(html_str) }
    pub fn from_html_with_color(html_str: &str) -> TextEdit { Self::new(html_str) }
    pub fn from_html_with_images<F>(html_str: &str, mut _import_image: F) -> TextEdit
    where F: FnMut(&str, Option<&str>) -> Option<HtmlPill> {
        Self::new(html_str)
    }
    pub fn from_html_with<I, E>(html_str: &str, mut _options: HtmlOptions<I, E>) -> TextEdit
    where I: FnMut(&str, Option<&str>) -> Option<HtmlPill> {
        Self::new(html_str)
    }
    pub fn to_html(&self) -> String { String::new() }
    pub fn to_html_with_images<F>(&self, mut _export_image: F) -> String
    where F: FnMut(&str, &str) -> Option<HtmlImage> {
        String::new()
    }
    pub fn to_html_with<I, E>(&self, mut _options: HtmlOptions<I, E>) -> String
    where E: FnMut(&str, &str) -> Option<HtmlImage> {
        String::new()
    }
    pub fn selected_html(&self) -> String { String::new() }
    pub fn selected_html_range(&self, _range: Range<usize>) -> String { String::new() }
    pub fn selected_html_with_images<F>(&self, mut _export_image: F) -> String
    where F: FnMut(&str, &str) -> Option<HtmlImage> {
        String::new()
    }
    pub fn selected_html_with<I, E>(&self, mut _options: HtmlOptions<I, E>) -> String
    where E: FnMut(&str, &str) -> Option<HtmlImage> {
        String::new()
    }
    pub fn marks(&self) -> &[MarkRange] { &[] }
    pub fn blocks(&self) -> &[Block] { &[] }
    pub fn set_marks(&mut self, _marks: Vec<MarkRange>) {}
    pub fn set_blocks(&mut self, _blocks: Vec<Block>) {}
    pub fn soft_breaks(&self) -> &[u32] { &[] }
    pub fn with_soft_breaks(self, _lines: Vec<u32>) -> Self { self }
    pub fn set_soft_breaks(&mut self, _lines: Vec<u32>) {}
    pub fn clear_typing_style(&mut self) {}
    pub fn replace_text(&mut self, text: impl Into<String>) {
        let next = text.into();
        rune_core::wipe(&mut self.text);
        self.text = next;
        self.anchor = 0;
        self.focus = 0;
    }
    pub fn amend_text(&mut self, text: impl Into<String>) { self.replace_text(text); }
    pub fn replace_text_recorded(&mut self, text: impl Into<String>) { self.replace_text(text); }
    #[doc(hidden)]
    pub fn set_drag_anchor(&mut self, _id: u64, _origin: (usize, usize), _additive_base: Option<Vec<SavedCaret>>) {}
    #[doc(hidden)]
    pub fn clear_drag_anchor(&mut self) {}
    #[doc(hidden)]
    pub fn has_drag_anchor(&mut self, _id: u64) -> bool { false }
    #[doc(hidden)]
    pub fn extend_drag_anchor(&mut self, _id: u64, _at: (usize, usize), _affinity: Affinity, _node_is_secure: bool) {}
    #[doc(hidden)]
    pub fn step_drag_anchor(
        &mut self,
        _id: u64,
        _drawn_rev: u64,
        _node_is_secure: bool,
        _resolve: impl FnOnce(&Self) -> Option<((usize, usize), Affinity)>,
    ) -> bool {
        false
    }
    #[doc(hidden)]
    pub fn prune_drag_amend_steps(&mut self, _id: u64, _drawn_rev: u64) {}
    #[doc(hidden)]
    pub fn map_amend_range_from(&self, _id: u64, _drawn_rev: u64, _range: (usize, usize)) -> Option<(usize, usize)> { None }
    pub fn is_pristine(&self) -> bool { true }
    pub fn mark_edited(&mut self) {}
    pub fn has_history(&self) -> bool { false }
    pub fn same_model(&self, other: &TextEdit) -> bool { std::ptr::eq(self, other) }
    pub fn weak_history(&self) -> Weak<History> { Weak::new() }
    pub fn matches_history(&self, _weak: &Weak<History>) -> bool { false }
    pub fn clear(&mut self) { rune_core::wipe(&mut self.text); self.anchor = 0; self.focus = 0; }

    #[doc(hidden)]
    pub fn view_snapshot(&self) -> TextEdit { self.clone() }
    #[doc(hidden)]
    pub fn view_snapshot_certified(&self) -> TextEdit {
        self.view_snapshot()
    }
    #[doc(hidden)]
    pub fn refresh_view_snapshot_into(&self, dst: &mut TextEdit) {
        if self.secure || dst.secure {
            *dst = self.view_snapshot();
        } else {
            dst.clone_from(self);
        }
    }
    #[doc(hidden)]
    pub fn refresh_view_snapshot_certified_into(&self, dst: &mut TextEdit) {
        self.refresh_view_snapshot_into(dst);
    }
    #[doc(hidden)]
    pub fn reset_for_non_secure_pool(&mut self) -> bool {
        if self.secure {
            return false;
        }
        self.clear();
        self.focused = false;
        self.revealed = false;
        self.line_mode = None;
        true
    }
    pub fn line_home_end(&self) -> bool { false }
    pub fn set_line_home_end(&mut self, _on: bool) {}
    pub fn with_line_home_end(self, _on: bool) -> Self { self }
    pub fn range(&self) -> (usize, usize) {
        let a = self.text.floor_char_boundary(self.anchor.min(self.focus));
        let b = self.text.floor_char_boundary(self.anchor.max(self.focus));
        (a, b)
    }
    pub fn set_caret(&mut self, byte: usize) { self.set_selection(byte, byte); }
    pub fn set_selection(&mut self, anchor: usize, focus: usize) {
        self.anchor = self.text.floor_char_boundary(anchor);
        self.focus = self.text.floor_char_boundary(focus);
    }
    pub fn selected(&self) -> &str {
        let (a, b) = self.range();
        self.text.get(a..b).unwrap_or("")
    }
    pub fn insert(&mut self, _s: &str) {}
    pub fn insert_user(&mut self, _s: &str) {}
    pub fn line_of_byte(&self, _byte: usize) -> usize { 0 }
    pub fn line_range(&self, _line_idx: usize) -> Range<usize> { 0..0 }

    pub fn set_input_budget(&mut self, _budget: Option<InputBudget>) {}
    pub fn with_input_budget(self, _budget: InputBudget) -> Self { self }
    pub fn input_budget(&self) -> Option<InputBudget> { None }
    pub fn set_max_len(&mut self, _max: Option<usize>) {}
    pub fn max_len(&self) -> Option<usize> { None }

    #[doc(hidden)]
    pub fn apply_commands(
        &mut self,
        _cmds: &[EditCmd],
        _layout: Option<EditFlowRef<'_>>,
        _read_only: bool,
        _kill_buffer: Option<&mut String>,
        _page_lines: usize,
    ) -> EditOutcome { EditOutcome::default() }
    #[doc(hidden)]
    pub fn apply_command(
        &mut self,
        _cmd: EditCmd,
        _layout: Option<EditFlowRef<'_>>,
        _read_only: bool,
        _kill_buffer: Option<&mut String>,
        _page_lines: usize,
    ) -> EditOutcome { EditOutcome::default() }

    pub fn forced_dir(&self) -> Option<Flow> { None }
    pub fn force_dir(&mut self, _flow: Flow) {}
    pub fn clear_dir(&mut self) {}

    fn clamp_display_range(&self, start: usize, end: usize) -> Option<(u32, u32)> {
        if self.is_masked() || start >= end {
            return None;
        }
        let s = self.text.floor_char_boundary(start);
        let e = self.text.floor_char_boundary(end);
        if s >= e {
            return None;
        }
        let (Ok(s), Ok(e)) = (u32::try_from(s), u32::try_from(e)) else {
            return None;
        };
        Some((s, e))
    }
    pub fn map_range_to_display(&self, start: usize, end: usize) -> Vec<(u32, u32)> {
        self.clamp_display_range(start, end).map_or_else(Vec::new, |r| vec![r])
    }
    pub fn rich_display_specs(
        &self,
        _base_style: TextStyle,
        _style: RichStyle,
    ) -> (Vec<Span>, Vec<(u32, u32, Option<Color>)>, Vec<Link>, Vec<Block>) {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new())
    }
    #[doc(hidden)]
    pub fn for_each_display_range_in(
        &self,
        _map: &DisplayMap,
        start: usize,
        end: usize,
        mut emit: impl FnMut(u32, u32),
    ) {
        if let Some((s, e)) = self.clamp_display_range(start, end) {
            emit(s, e);
        }
    }
    pub fn display_pills(&self) -> Vec<(u32, u32, &str)> { Vec::new() }
    pub fn remap_lines<T: Copy>(&self, items: &[T], _default: T) -> Vec<T> { items.to_vec() }
    pub fn display_soft_breaks(&self) -> Vec<u32> { Vec::new() }
    pub fn is_direct_display(&self) -> bool { !self.secure }
    pub fn display(&self) -> (String, Option<(usize, usize)>) {
        if self.secure { (self.masked_display(), None) } else { (self.text.clone(), None) }
    }
    #[doc(hidden)]
    pub fn certified_preedit_display(&mut self) -> Option<PreeditDisplay> { None }

    pub fn concealed(&self) -> &[Range<usize>] { &[] }
    pub fn has_concealed(&self) -> bool { false }
    pub fn set_concealed(&mut self, _ranges: impl IntoIterator<Item = Range<usize>>) {}
    pub fn with_concealed(self, _ranges: impl IntoIterator<Item = Range<usize>>) -> Self { self }
    pub fn clear_concealed(&mut self) {}
    pub fn replacements(&self) -> &[(Range<usize>, String)] { &[] }
    pub fn has_replacements(&self) -> bool { false }
    pub fn has_display_transforms(&self) -> bool { false }
    pub fn set_replacements<S: Into<String>>(
        &mut self,
        _replacements: impl IntoIterator<Item = (Range<usize>, S)>,
    ) {}
    pub fn with_replacements<S: Into<String>>(
        self,
        _replacements: impl IntoIterator<Item = (Range<usize>, S)>,
    ) -> Self { self }
    pub fn clear_replacements(&mut self) {}
    pub fn is_byte_order(&self) -> bool { false }
    pub fn set_byte_order(&mut self, _byte_order: bool) {}
    pub fn byte_order(self, _byte_order: bool) -> Self { self }
    pub fn display_map(&self) -> DisplayMap { DisplayMap::identity(self.text.len()) }
    pub fn display_map_cow(&self) -> Cow<'_, DisplayMap> { Cow::Owned(self.display_map()) }
    pub fn model_index_start(&self, byte: usize) -> usize { byte }
    pub fn model_index_nearest(&self, byte: usize) -> usize { byte }
    pub fn replacement_at_display(&self, _byte: usize) -> Option<Range<usize>> { None }
    pub fn display_preedit_start(&self) -> usize { 0 }
    pub fn display_plain(&self) -> String {
        if self.secure { self.masked_display() } else { self.text.clone() }
    }

    pub fn extract_drag_slice(&self) -> Option<DraggedSlice> { None }
    pub fn can_insert_full_drag_slice_at(&self, _dst: usize, _slice: &DraggedSlice) -> bool { false }
    pub fn can_insert_full_drag_slice_with(
        &self,
        _dst: usize,
        _slice: &DraggedSlice,
        _single_line: bool,
        _secure: bool,
        _revealed_override: Option<bool>,
        _budget_override: Option<InputBudget>,
    ) -> bool { false }
    pub fn insert_drag_slice_at(&mut self, _dst: usize, _slice: &DraggedSlice) -> Option<(usize, usize)> { None }
    pub fn drag_selection_to(&mut self, _dst: usize, _copy: bool) -> bool { false }
    pub fn delete_drag_source(&mut self, _expected: (usize, usize)) -> bool { false }
    pub fn insert_text_at(&mut self, _dst: usize, _text: &str) -> bool { false }

    pub fn allow_marks(self, _marks: impl IntoIterator<Item = Mark>) -> Self { self }
    pub fn allow_color(self, _on: bool) -> Self { self }
    pub fn allow_blocks(self, _blocks: impl IntoIterator<Item = Block>) -> Self { self }
    pub fn allows_mark(&self, _mark: &Mark) -> bool { false }
    pub fn allows_block(&self, _block: Block) -> bool { false }
    pub fn format_chord(&self, _ev: &KeyEvent) -> Option<Mark> { None }
    pub fn format_chord_on(&self, _ev: &KeyEvent, _platform: KeyPlatform) -> Option<Mark> { None }
    pub fn is_plain(&self) -> bool { true }

    pub fn clear_history(&mut self) {}
    pub fn break_history_group(&mut self) {}
    pub fn undo_group<R>(&mut self, f: impl FnOnce(&mut TextEdit) -> R) -> R { f(self) }
    pub fn undo(&mut self) {}
    pub fn redo(&mut self) {}
    pub const fn history_capacity(&self) -> usize { 0 }
    pub fn history_len(&self) -> (usize, usize) { (0, 0) }
    pub fn history_group_id(&self) -> u64 { 0 }
    #[cfg(feature = "json")]
    pub fn history_json(&self, _max_steps: usize, _max_bytes: usize) -> Option<rune_json::Value> { None }
    #[cfg(feature = "json")]
    pub fn restore_history_json(&mut self, _v: &rune_json::Value) -> bool { false }
    #[cfg(feature = "json")]
    pub fn restore_history_json_str(&mut self, _json: &str) -> bool { false }

    pub fn paragraphs(&self) -> Vec<ParagraphInfo> { Vec::new() }
    pub fn preedit(&self) -> Option<(&str, Option<(usize, usize)>)> { None }
    pub fn text_with_preedit(&self) -> Cow<'_, str> { Cow::Borrowed(&self.text) }
    pub fn is_composing(&self) -> bool { false }
    pub fn preedit_target(&self) -> Option<(usize, usize)> { None }
    pub fn preedit_clauses(&self) -> Vec<Clause> { Vec::new() }
    pub fn ime_text(&self) -> Option<ImeText> { None }
    pub fn cancel_composition(&mut self) {}
    pub fn finish_composition(&mut self) -> bool { false }
    pub fn ime_text_window(&self, _prev_start: Option<usize>, _max_bytes: usize) -> Option<ImeText> { None }

    pub fn return_inserts_newline(&self) -> bool { false }
    pub fn set_return_inserts_newline(&mut self, _on: bool) {}
    pub fn with_return_inserts_newline(self, _on: bool) -> Self { self }
    pub fn key(&mut self, _ev: &KeyEvent, _layout: Option<&dyn EditParagraph>) -> EditOutcome { EditOutcome::default() }
    pub fn key_in(&mut self, _ev: &KeyEvent, _layout: Option<EditFlowRef<'_>>) -> EditOutcome { EditOutcome::default() }
    pub fn key_in_on(&mut self, _ev: &KeyEvent, _layout: Option<EditFlowRef<'_>>, _platform: KeyPlatform) -> EditOutcome { EditOutcome::default() }
    pub fn key_in_read_only(&mut self, _ev: &KeyEvent, _layout: Option<EditFlowRef<'_>>) -> EditOutcome { EditOutcome::default() }
    pub fn key_in_read_only_on(&mut self, _ev: &KeyEvent, _layout: Option<EditFlowRef<'_>>, _platform: KeyPlatform) -> EditOutcome { EditOutcome::default() }
    pub fn ime(&mut self, _ev: &Ime) -> EditOutcome { EditOutcome::default() }
    pub fn paste(&mut self, _s: &str) -> EditOutcome { EditOutcome::default() }
    pub fn paste_html(&mut self, _html_str: &str, _plain: &str) -> EditOutcome { EditOutcome::default() }
    pub fn paste_html_with_pills(&mut self, _html_str: &str, _plain: &str) -> EditOutcome { EditOutcome::default() }
    pub fn paste_html_with_images<F>(&mut self, _html_str: &str, _plain: &str, mut _import_image: F) -> EditOutcome
    where F: FnMut(&str, Option<&str>) -> Option<HtmlPill> { EditOutcome::default() }
    pub fn paste_html_with<I, E>(&mut self, _html_str: &str, _plain: &str, mut _options: HtmlOptions<I, E>) -> EditOutcome
    where I: FnMut(&str, Option<&str>) -> Option<HtmlPill> { EditOutcome::default() }

    pub fn sync_invariants(&mut self) {}
    pub fn active_marks(&self) -> Vec<Mark> { Vec::new() }
    pub fn has_mark(&self, _mark: &Mark) -> bool { false }
    pub fn active_link(&self) -> Option<&str> { None }
    pub fn active_color(&self) -> Option<&str> { None }
    pub fn toggle_mark(&mut self, _mark: Mark) {}
    pub fn set_mark(&mut self, _mark: Mark) {}
    pub fn remove_mark(&mut self, _mark: &Mark) {}
    pub fn set_link(&mut self, _url: Option<&str>) {}
    pub fn set_color(&mut self, _color: Option<&str>) {}
    pub fn active_block(&self) -> Block { Block::Paragraph }
    pub fn current_block(&self) -> Block { Block::Paragraph }
    pub fn selection_in_list(&self) -> bool { false }
    pub fn set_block(&mut self, _block: Block) {}
    pub fn toggle_block(&mut self, _block: Block) {}
    pub fn indent_list(&mut self) -> bool { false }
    pub fn outdent_list(&mut self) -> bool { false }

    pub fn carets(&self) -> Vec<Caret> { vec![Caret::selection(self.anchor, self.focus)] }
    #[doc(hidden)]
    pub fn caret_stamp(&self) -> CaretStamp { CaretStamp::Single(self.anchor, self.focus, self.affinity) }
    pub fn secondary_carets(&self) -> impl Iterator<Item = (usize, usize, Affinity)> + '_ { std::iter::empty() }
    pub fn has_extra_carets(&self) -> bool { false }
    pub fn has_any_selection(&self) -> bool { self.anchor != self.focus }
    pub fn selected_all(&self) -> String { self.selected().to_owned() }
    pub fn add_caret(&mut self, _byte: usize) -> bool { false }
    pub fn add_selection(&mut self, _anchor: usize, _focus: usize) -> bool { false }
    pub fn set_carets(&mut self, primary: Caret, _secondary: impl IntoIterator<Item = Caret>) {
        self.set_selection(primary.anchor, primary.focus);
    }
    pub fn snapshot_carets(&self) -> Vec<SavedCaret> { Vec::new() }
    pub fn restore_carets(&mut self, _saved: &[SavedCaret]) {}
    pub fn remove_collapsed_caret_at(&mut self, _byte: usize) -> bool { false }
    pub fn set_primary_with_saved_carets(
        &mut self,
        anchor: usize,
        focus: usize,
        affinity: Affinity,
        _base: &[SavedCaret],
    ) {
        self.set_selection(anchor, focus);
        self.affinity = affinity;
    }
    pub fn clear_extra_carets(&mut self) -> bool { false }
    pub fn add_caret_above(&mut self, _layout: Option<&dyn EditParagraph>) -> bool { false }
    pub fn add_caret_below(&mut self, _layout: Option<&dyn EditParagraph>) -> bool { false }
    pub fn add_next_occurrence(&mut self) -> bool { false }

    pub fn pills(&self) -> impl Iterator<Item = (Range<usize>, &str)> + '_ { std::iter::empty() }
    pub fn insert_pill(&mut self, _id: impl Into<String>, _label: &str) {}
    pub fn replace_with_pill(&mut self, _range: Range<usize>, _id: impl Into<String>, _label: &str) {}
    pub fn snap_to_pills(&mut self) {}
    pub fn selected_with_pills(&self, mut _pill_text: impl FnMut(&str) -> Option<String>) -> String {
        self.selected().to_owned()
    }
    pub fn insert_rule(&mut self) {}

    pub fn content_revision(&self) -> u64 { 0 }
    #[doc(hidden)]
    pub fn last_edit(&self) -> Option<LastEdit> { None }
    #[doc(hidden)]
    pub fn prev_edit(&self) -> Option<LastEdit> { None }
    pub fn model_id(&self) -> u64 { 0 }
    pub fn text_fingerprint(&self) -> (usize, u64) { (self.text.len(), Self::hash_bytes(self.text.as_bytes())) }
    #[doc(hidden)]
    pub fn hash_bytes(bytes: &[u8]) -> u64 {
        rune_text_types::edit::hints::fx_hash_bytes(bytes)
    }
    #[doc(hidden)]
    pub fn cached_text_hash(&self) -> Option<u64> { None }
    #[doc(hidden)]
    pub fn certify_text_hash(&mut self) -> u64 { Self::hash_bytes(self.text.as_bytes()) }
    #[doc(hidden)]
    pub fn certified_text_hash(&self) -> Option<u64> { None }
    #[doc(hidden)]
    pub fn clear_certified_text_hash(&mut self) {}
    #[doc(hidden)]
    pub fn begin_edit_burst(&mut self) -> Option<std::num::NonZeroU64> { None }
    #[doc(hidden)]
    pub fn finish_edit_burst(&mut self, _token: std::num::NonZeroU64) {}

    #[doc(hidden)]
    pub fn cancel_edit_burst(_token: std::num::NonZeroU64) {}
    #[cfg(any(test, debug_assertions))]
    #[doc(hidden)]
    pub fn take_splice_fingerprint_pairs() -> usize { 0 }
    fn masked_display(&self) -> String {
        match self.masking() {
            Masking::Hidden { multiline: false } => {
                let count = if self.text.is_ascii() { self.text.len() } else { self.text.chars().count() };
                "•".repeat(count)
            }
            Masking::Hidden { multiline: true } if !self.text.is_empty() => MULTILINE_SECURE_MASK.to_owned(),
            Masking::Hidden { multiline: true } => String::new(),
            Masking::Plain | Masking::Shown => self.text.clone(),
        }
    }
    #[doc(hidden)]
    pub fn masking(&self) -> Masking {
        match (self.secure, self.revealed) {
            (false, _) => Masking::Plain,
            (true, true) => Masking::Shown,
            (true, false) => Masking::Hidden { multiline: !self.is_single_line() },
        }
    }
    pub fn is_masked(&self) -> bool { matches!(self.masking(), Masking::Hidden { .. }) }
    pub fn secure(mut self) -> Self { self.set_secure(true); self }
    pub fn is_secure(&self) -> bool { self.secure }
    pub fn set_secure(&mut self, secure: bool) { self.secure = secure; }
    pub fn revealed(mut self, revealed: bool) -> Self { self.set_revealed(revealed); self }
    pub fn is_revealed(&self) -> bool { self.revealed }
    pub fn set_revealed(&mut self, revealed: bool) { self.revealed = revealed; }
    pub fn is_single_line(&self) -> bool { self.line_mode.unwrap_or(self.secure) }
    pub fn set_single_line(&mut self, single_line: bool) { self.line_mode = Some(single_line); }
    #[doc(hidden)]
    pub fn is_hidden_multiline(&self) -> bool { self.masking() == Masking::Hidden { multiline: true } }
    pub fn conceal(&mut self) {
        if !self.secure { return; }
        self.revealed = false;
        let mask = self.masked_display();
        self.replace_text(mask);
    }
    pub fn display_index(&self, byte: usize) -> usize { byte }
    pub fn model_index(&self, byte: usize) -> usize { byte }
    pub fn display_selection_range(&self, a: usize, b: usize) -> (usize, usize) { (a, b) }

    pub fn substitutions(&self) -> TextSubstitutions { TextSubstitutions::NONE }
    pub fn set_substitutions(&mut self, _substitutions: TextSubstitutions) {}
    pub fn with_substitutions(self, _substitutions: TextSubstitutions) -> Self { self }
    #[doc(hidden)]
    pub fn can_arm_double_space_period(&self, _space_start: usize) -> bool { false }
    #[doc(hidden)]
    pub fn try_substitute_double_space_period(&mut self, _insert_start: usize, _insert_end: usize) -> bool { false }
    pub fn text_replacements(&self) -> &[TextReplacement] { &[] }
    pub fn set_text_replacements(&mut self, _replacements: Option<Arc<[TextReplacement]>>) {}
    pub fn with_text_replacements(
        self,
        _replacements: impl IntoIterator<Item = TextReplacement>,
    ) -> Self { self }
    pub fn quote_style(&self) -> Option<&QuoteStyle> { None }
    pub fn set_quote_style(&mut self, _style: Option<Arc<QuoteStyle>>) {}
}
