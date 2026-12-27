//! Read-only `&str` source view built on selectable [`text`] / [`rich`] elements and sharing
//! [`CodeEditor`](super::CodeEditor)'s line-number gutter and cached syntax highlighting.

use std::borrow::Cow;
use std::panic::Location;
use std::rc::Rc;

use rune::{Direction, El, TextStr, WordBreak, col, text};

enum CodeSource<'a> {
    Borrowed(&'a str),
    Shared(TextStr),
}

impl CodeSource<'_> {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Borrowed(s) => s,
            Self::Shared(ts) => ts.as_str(),
        }
    }

    #[inline]
    fn text_probe(&self) -> SnapshotTextProbe<'_> {
        match self {
            Self::Shared(TextStr::Static(s)) => SnapshotTextProbe::Static(s.as_ptr().addr(), s.len()),
            Self::Shared(TextStr::Shared(rc)) => SnapshotTextProbe::Shared(rc),
            Self::Borrowed(_) | Self::Shared(TextStr::Owned(_) | TextStr::Inline(_)) => SnapshotTextProbe::Bytes,
        }
    }

    #[inline]
    fn into_text_el(self) -> El {
        match self {
            Self::Borrowed(s) => text(s),
            Self::Shared(ts) => text(ts),
        }
    }
}

use super::anchor::{CodeLayoutOptions, CodeLayoutSnapshot, SnapshotCacheQuery, SnapshotTextProbe};
use super::fold::{FoldMap, resolve_line_starts};
use super::gutter::{GutterOptions, GutterPlan, active_line_bg, gutter_caches_slot, project_line_fills};
use super::highlight::HighlightSource;
use super::view::{SurfaceBody, attach_layout_observer, build_surface_content};
use super::{CodeSurfaceOpts, impl_code_surface_builders};
use crate::Kit;

/// A lightweight read-only code view borrowing `&'a str` directly without requiring a mutable
/// [`TextEdit`](rune::TextEdit) buffer.
///
/// Built on selectable [`text`] / [`rich`] elements so native text selection, cross-chunk
/// [`El::selection_group`], and system Look Up remain intact while the line-number gutter stays
/// non-selectable and hidden from accessibility.
///
/// Defaults:
/// - Line-number gutter on ([`Self::line_numbers`]), starting at line `1` ([`Self::first_line`]).
/// - Native text selection on ([`Self::selectable`]).
/// - Unwrapped lines with horizontal scrolling ([`Self::wrap`] defaults to `false`).
/// - Natural content height (set [`Self::rows`], [`Self::height`], or [`Self::max_height`] to
///   constrain height).
///
/// For large files chunked across [`El::virtual_rows`], combine [`Self::plain`],
/// [`Self::pad_y`]`(0.0)`, [`Self::first_line`], [`Self::line_starts`], and a shared
/// [`Self::gutter_width`] (computed once with [`super::gutter_width_for_lines`]) or
/// [`Self::gutter_digits`].
///
/// ```
/// # use rune_kit_core::{CodeView, Kit};
/// # let k = Kit::neutral(true);
/// drop(
///     CodeView::new("fn main() {\n    println!(\"hi\");\n}")
///         .language("rust")
///         .first_line(4201)
///         .gutter_digits(5)
///         .wrap_anywhere(true)
///         .build(&k),
/// );
/// ```
pub struct CodeView<'a> {
    source: CodeSource<'a>,
    surface: CodeSurfaceOpts,
    language: Option<String>,
    highlighter: Option<HighlightSource>,
    highlight_key: Option<u64>,
    gutter_width: Option<f32>,
    wrap: bool,
    wrap_anywhere: bool,
    word_break: WordBreak,
    line_starts: Option<&'a [usize]>,
    active_line: Option<usize>,
    selectable: bool,
    by_line: bool,
}

impl CodeView<'static> {
    /// Creates a read-only source view backed by an already-owned or reference-counted
    /// [`TextStr`] (`Rc<str>`, `Box<str>`, `String`, or [`TextStr::from_static`]), avoiding a
    /// per-frame copy of large source buffers when constructing the text element.
    ///
    /// For a `&'static str`, prefer [`CodeView::from_static`] (or pass `TextStr::from_static(s)`),
    /// since `From<&str> for TextStr` copies slices longer than inline capacity.
    #[track_caller]
    pub fn shared(source: impl Into<TextStr>) -> CodeView<'static> {
        CodeView::from_source(CodeSource::Shared(source.into()), Location::caller())
    }

    /// Creates a read-only source view backed by a `'static` string slice via
    /// [`TextStr::from_static`], avoiding a per-frame copy even for large static buffers.
    #[track_caller]
    pub fn from_static(source: &'static str) -> CodeView<'static> {
        CodeView::from_source(CodeSource::Shared(TextStr::from_static(source)), Location::caller())
    }
}

impl<'a> CodeView<'a> {
    /// Creates a read-only source view borrowing `source` without allocating a
    /// [`TextEdit`](rune::TextEdit).
    #[track_caller]
    pub fn new(source: &'a str) -> Self {
        Self::from_source(CodeSource::Borrowed(source), Location::caller())
    }

    fn from_source(source: CodeSource<'a>, caller: &'static Location<'static>) -> Self {
        Self {
            source,
            surface: CodeSurfaceOpts::new(caller, None),
            language: None,
            highlighter: None,
            highlight_key: None,
            gutter_width: None,
            wrap: false,
            wrap_anywhere: false,
            word_break: WordBreak::Normal,
            line_starts: None,
            active_line: None,
            selectable: true,
            by_line: false,
        }
    }

    impl_code_surface_builders!();

    /// Supplies precomputed ascending byte offsets for each logical line in `source` (either
    /// 0-based relative to `source` or a borrowed sub-slice of a parent file's line-start index;
    /// `starts[0]` is subtracted automatically). An empty slice falls back to scanning `'\n'`.
    pub fn line_starts(mut self, starts: &'a [usize]) -> Self {
        self.line_starts = Some(starts);
        self
    }

    /// Highlights the 0-based logical line index within `source` across both gutter and code pane
    /// (`None` by default).
    pub fn active_line(mut self, line: Option<usize>) -> Self {
        self.active_line = line;
        self
    }

    /// Enables or disables native text selection and system Look Up on the code text (`true` by
    /// default).
    pub fn selectable(mut self, on: bool) -> Self {
        self.selectable = on;
        self
    }

    /// Sets the word-breaking mode for wrapped lines (default [`WordBreak::Normal`]), forwarded
    /// to [`El::word_break`] and matched when measuring wrapped gutter rows and layout snapshots.
    pub fn word_break(mut self, mode: WordBreak) -> Self {
        self.word_break = mode;
        self
    }

    /// Opts into [`El::by_line`] per-line cached text layout for both wrapped and unwrapped
    /// source views (`false` by default).
    pub fn by_line(mut self, on: bool) -> Self {
        self.by_line = on;
        self
    }

    /// Builds the read-only code view element tree using tokens from `k`.
    pub fn build(mut self, k: &Kit) -> El {
        let c = &k.c;
        let style = self.surface.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let pad_x = self.surface.pad_x;
        let pad_y = self.surface.pad_y;

        let call_site_key = self.surface.site_key(self.language.as_deref(), self.highlight_key, None);
        let explicit_wrap_width = self.surface.wrap_width;

        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let line_fills = std::mem::take(&mut self.surface.line_fills);
        let project_line_fills_on = self.surface.line_fills_include_gutter && !line_fills.is_empty();
        let has_plan = self.surface.line_numbers || self.active_line.is_some() || project_line_fills_on;
        let consumed_wrap = has_plan || self.surface.layout_handle.is_some();
        let need_meta = !self.surface.folds.is_empty() || self.surface.layout_handle.is_some() || project_line_fills_on;
        let src = self.source.as_str();
        let text_probe = self.source.text_probe();
        let cached_snap = self
            .surface
            .layout_handle
            .as_ref()
            .and_then(|h| h.matching_source_snapshot(src, text_probe, line_starts));
        let line_count = if has_plan || need_meta {
            line_starts
                .or_else(|| cached_snap.as_deref().map(CodeLayoutSnapshot::line_starts))
                .map_or_else(|| src.bytes().filter(|&b| b == b'\n').count() + 1, <[usize]>::len)
        } else {
            0
        };
        let fold_map = if !self.surface.folds.is_empty() {
            FoldMap::new(line_count, &self.surface.folds)
        } else {
            FoldMap::empty(line_count)
        };
        let has_folds = fold_map.has_folds();
        let need_starts = fold_map.has_collapsed() || self.surface.layout_handle.is_some() || project_line_fills_on;
        let owned_starts = (need_starts && cached_snap.is_none()).then(|| resolve_line_starts(src, line_starts));
        let resolved_starts = cached_snap.as_deref().map(CodeLayoutSnapshot::line_starts).or(owned_starts.as_deref());
        let cached_fold_match = cached_snap.as_deref().filter(|s| fold_map.has_collapsed() && *s.folds() == fold_map);
        let mut byte_map = (fold_map.has_collapsed() && cached_fold_match.is_none())
            .then(|| fold_map.byte_map_with_starts(src, resolved_starts.unwrap_or(&[])));
        let active_byte_map = cached_fold_match.map(CodeLayoutSnapshot::byte_map).or(byte_map.as_ref());

        let gutter_slot = (self.wrap && explicit_wrap_width.is_none()).then(|| (gutter_caches_slot(), Rc::new(())));
        let site_key = gutter_slot
            .as_ref()
            .map_or(call_site_key, |(slot, pass)| slot.borrow_mut().claim_site_key(call_site_key, call_site_key, pass));
        let (resolved_wrap_width, wrap_confirmed, expected_gutter_w, pad_x2) = if consumed_wrap {
            let resolved = self.surface.resolve_wrap_width(
                self.wrap,
                gutter_slot.as_ref(),
                site_key,
                call_site_key,
                line_count,
                style,
                self.gutter_width,
                has_folds,
            );
            (resolved.wrap_width, resolved.confirmed, resolved.expected_gutter_w, resolved.pad_x2)
        } else {
            (None, !self.wrap, 0.0, 2.0 * pad_x)
        };
        let wrap_pending = self.wrap && resolved_wrap_width.is_none();

        let plan = if has_plan {
            let display_text = active_byte_map.map_or(Cow::Borrowed(src), |bm| bm.display_text(src));
            GutterPlan::build_with_folds(
                src,
                &display_text,
                line_count,
                style,
                GutterOptions {
                    first_line: self.surface.first_line,
                    min_digits: self.surface.gutter_digits,
                    explicit_width: self.gutter_width,
                    active_line: self.active_line,
                    wrap_width: resolved_wrap_width,
                    wrap_pending,
                    wrap_anywhere: self.wrap_anywhere,
                    word_break: self.word_break,
                    line_starts,
                    format_numbers: self.surface.line_numbers,
                },
                has_folds.then_some(&fold_map),
                active_byte_map,
            )
        } else {
            GutterPlan::default()
        };

        let row_fills = if project_line_fills_on {
            project_line_fills(&line_fills, resolved_starts.unwrap_or(&[]), src.len(), &plan)
        } else {
            Vec::new()
        };

        let spans = self.surface.take_merged_shared_spans(
            k,
            self.highlighter.as_ref(),
            self.highlight_key,
            self.language.as_deref(),
            src,
        );
        let min_inner = self.surface.min_inner(line_px, pad_y);
        let published_snap = self.surface.layout_handle.as_ref().map(|handle| {
            let opts = CodeLayoutOptions {
                style,
                first_line: self.surface.first_line,
                pad_y,
                wrap_width: resolved_wrap_width,
                wrap_anywhere: self.wrap_anywhere,
                line_starts,
            };
            let settled = wrap_confirmed
                || (explicit_wrap_width.is_some()
                    && handle.text_rect().is_some_and(|r| r[2].is_finite() && r[2] > 0.0));
            let query = SnapshotCacheQuery {
                source: src,
                text_probe,
                opts,
                word_break: self.word_break,
                folds: fold_map,
                measure_rows: !wrap_pending,
                secure: false,
            };
            handle.publish_or_reuse(query, settled, cached_snap.as_ref(), |folds| {
                let starts = CodeLayoutSnapshot::clone_line_starts_or(cached_snap.as_ref(), owned_starts, || {
                    resolve_line_starts(src, line_starts)
                });
                let bm = CodeLayoutSnapshot::clone_byte_map_for(cached_snap.as_ref(), byte_map.take(), &folds);
                CodeLayoutSnapshot::build_with_folds_inner(src, starts, folds, bm, opts, self.word_break, !wrap_pending, false)
            })
        });

        let mut code = spans.apply_to_el(self.source.into_text_el());
        code = code.key("code").dir(Direction::Ltr).font(style).color(c.text_base).w_full().min_h(min_inner);

        if self.selectable {
            code = code.selectable(true).selection_color(self.surface.selection_color.unwrap_or_else(|| k.selection()));
            if let Some(sel) = self.surface.selection_style {
                code = code.selection_style(sel);
            }
        }
        code = if !self.wrap {
            code.nowrap()
        } else if self.wrap_anywhere {
            code.wrap_anywhere().wrap_greedy().word_break(self.word_break)
        } else {
            code.wrap().wrap_greedy().word_break(self.word_break)
        };
        if self.by_line {
            code = code.by_line();
        }
        code = attach_layout_observer(
            code,
            self.wrap,
            gutter_slot,
            site_key,
            call_site_key,
            resolved_wrap_width,
            expected_gutter_w,
            pad_x2,
            consumed_wrap,
            self.surface.layout_handle.clone(),
        );
        if !self.surface.line_fills_include_gutter && !line_fills.is_empty() {
            code = code.line_fills(line_fills);
        }
        let text_highlights = std::mem::take(&mut self.surface.text_highlights);
        if !text_highlights.is_empty() {
            code = code.text_highlights(text_highlights);
        }
        let text_decorations = std::mem::take(&mut self.surface.text_decorations);
        if !text_decorations.is_empty() {
            code = code.text_decorations(text_decorations);
        }
        if let Some(bm) = published_snap
            .as_deref()
            .map(CodeLayoutSnapshot::byte_map)
            .or(byte_map.as_ref())
            .filter(|bm| !bm.is_empty())
        {
            code = code.conceal(bm.concealed_ranges());
        }
        if let Some(handler) = self.surface.on_hover_offset.take() {
            code = code.on_hover_offset_handler(handler);
        }

        let gutter_line_fills = std::mem::take(&mut self.surface.gutter_line_fills);
        let content = build_surface_content(
            k,
            &self.surface,
            SurfaceBody {
                code_el: code,
                plan,
                style,
                pad_x,
                pad_y,
                min_inner,
                wrap: self.wrap,
                active_bg: self.active_line.map(|_| active_line_bg(k)),
                row_fills,
                gutter_line_fills,
                explicit_gutter_width: self.gutter_width.is_some_and(|w| w.is_finite() && w > 0.0),
                stretch_body: true,
                editor_select: None,
                gutter_overlays: super::rooms::GutterOverlays::default(),
                line_hover: None,
                disabled: false,
            },
        );

        let mut root = col().role("code").dir(Direction::Ltr).child(content);
        if let Some(k_id) = self.surface.key {
            root = root.key(k_id);
        }
        if let Some(l) = self.surface.label.filter(|s| !s.is_empty()) {
            root = root.label(l);
        }
        if let Some(d) = self.surface.description.filter(|s| !s.is_empty()) {
            root = root.description(d);
        }
        if !self.surface.plain {
            let radius = k.field_metrics().radius;
            root = root.radius(radius).fill(c.bg_base);
            if self.surface.internal_scroll {
                root = root.clip_rounded(radius);
            }
            root =
                if k.forced.is_some() { root.border(1.0, c.text_base) } else { k.elevate(root, k.elevation.input()) };
        }
        match self.surface.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        }
    }
}
