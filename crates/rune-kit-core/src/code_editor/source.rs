//! Read-only `&str` source view built on selectable [`text`] / [`rich`] elements and sharing
//! [`CodeEditor`](super::CodeEditor)'s line-number gutter and cached syntax highlighting.

use std::borrow::Cow;
use std::ops::Range;
use std::panic::Location;

use rune::{Direction, El, TextHighlight, col, rich, text};

use super::anchor::{CodeLayoutOptions, CodeLayoutSnapshot};
use super::fold::{FoldMap, resolve_line_starts, strip_byte_ranges};
use super::gutter::{GutterOptions, GutterPlan, active_line_bg, gutter_caches_slot};
use super::highlight::HighlightSource;
use super::view::{SurfaceBody, attach_layout_observer, build_surface_content};
use super::{CodeSurfaceOpts, PAD_X, PAD_Y, impl_code_surface_builders};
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
    source: &'a str,
    surface: CodeSurfaceOpts,
    language: Option<String>,
    highlighter: Option<HighlightSource>,
    highlight_key: Option<u64>,
    gutter_width: Option<f32>,
    wrap: bool,
    wrap_anywhere: bool,
    pad_x: f32,
    pad_y: f32,
    line_starts: Option<&'a [usize]>,
    active_line: Option<usize>,
    wrap_width: Option<f32>,
    selectable: bool,
    by_line: bool,
    text_highlights: Vec<TextHighlight>,
}

impl<'a> CodeView<'a> {
    /// Creates a read-only source view borrowing `source` without allocating a
    /// [`TextEdit`](rune::TextEdit).
    #[track_caller]
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            surface: CodeSurfaceOpts::new(Location::caller(), None),
            language: None,
            highlighter: None,
            highlight_key: None,
            gutter_width: None,
            wrap: false,
            wrap_anywhere: false,
            pad_x: PAD_X,
            pad_y: PAD_Y,
            line_starts: None,
            active_line: None,
            wrap_width: None,
            selectable: true,
            by_line: false,
            text_highlights: Vec::new(),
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

    /// Explicit code-text wrap width in points used to compute wrapped gutter rows without waiting
    /// for a layout measurement pass (useful inside [`El::virtual_rows`]).
    pub fn wrap_width(mut self, width: Option<f32>) -> Self {
        self.wrap_width = width.filter(|&w| w.is_finite() && w > 0.0);
        self
    }

    /// Enables or disables native text selection and system Look Up on the code text (`true` by
    /// default).
    pub fn selectable(mut self, on: bool) -> Self {
        self.selectable = on;
        self
    }

    /// Opts into [`El::by_line`] per-line cached text layout when wrapping (`false` by default).
    pub fn by_line(mut self, on: bool) -> Self {
        self.by_line = on;
        self
    }

    /// Overrides horizontal code-pane padding and shared vertical padding (defaults to
    /// `(10.0, 8.0)`). Pass `pad_y = 0.0` for seamless stacked [`El::virtual_rows`] chunks.
    pub fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
        self.pad_x = if pad_x.is_finite() { pad_x.max(0.0) } else { 0.0 };
        self.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
        self
    }

    /// Overrides shared vertical padding above and below the gutter and code pane (default `8.0`).
    /// Pass `0.0` for seamless stacked [`El::virtual_rows`] chunks.
    pub fn pad_y(mut self, pad_y: f32) -> Self {
        self.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
        self
    }

    /// Adds a paint-only [`TextHighlight`] over a byte range (e.g. search matches).
    pub fn text_highlight(mut self, highlight: TextHighlight) -> Self {
        self.text_highlights.push(highlight);
        self
    }

    /// Adds multiple paint-only [`TextHighlight`]s.
    pub fn text_highlights(mut self, highlights: impl IntoIterator<Item = TextHighlight>) -> Self {
        self.text_highlights.extend(highlights);
        self
    }

    /// Builds the read-only code view element tree using tokens from `k`.
    pub fn build(mut self, k: &Kit) -> El {
        let c = &k.c;
        let style = self.surface.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let pad_x = self.pad_x;
        let pad_y = self.pad_y;

        let site_key = self.surface.site_key(self.language.as_deref());
        let explicit_wrap_width = self.wrap_width;

        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let need_meta = !self.surface.folds.is_empty() || self.surface.layout_handle.is_some();
        let line_count = if self.surface.line_numbers || self.active_line.is_some() || need_meta {
            line_starts.map_or_else(|| self.source.bytes().filter(|&b| b == b'\n').count() + 1, <[usize]>::len)
        } else {
            0
        };
        let fold_map = if !self.surface.folds.is_empty() {
            FoldMap::new(line_count, &self.surface.folds)
        } else {
            FoldMap::empty(line_count)
        };
        let has_folds = fold_map.has_folds();
        let resolved_starts = (fold_map.has_collapsed() || self.surface.layout_handle.is_some())
            .then(|| resolve_line_starts(self.source, line_starts));
        let concealed: Vec<Range<usize>> = if fold_map.has_collapsed() {
            let starts = resolved_starts.as_deref().unwrap_or(&[]);
            fold_map.concealed_byte_ranges_with_starts(self.source, starts)
        } else {
            Vec::new()
        };

        let gutter_slot = (self.wrap && explicit_wrap_width.is_none()).then(gutter_caches_slot);
        let cached_w = gutter_slot.as_ref().and_then(|s| s.borrow().wrap_width(site_key));
        let wrap_width = if self.wrap
            && (self.surface.line_numbers || self.active_line.is_some() || self.surface.layout_handle.is_some())
        {
            explicit_wrap_width
                .or(cached_w)
                .or_else(|| self.surface.estimate_wrap_width(line_count, style, self.gutter_width, has_folds, pad_x))
        } else {
            None
        };

        let plan = if self.surface.line_numbers || self.active_line.is_some() {
            let display_text = if concealed.is_empty() {
                Cow::Borrowed(self.source)
            } else {
                strip_byte_ranges(self.source, &concealed)
            };
            GutterPlan::build_with_folds(
                self.source,
                &display_text,
                line_count,
                style,
                GutterOptions {
                    first_line: self.surface.first_line,
                    min_digits: self.surface.gutter_digits,
                    explicit_width: self.gutter_width,
                    active_line: self.active_line,
                    wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                    format_numbers: self.surface.line_numbers,
                },
                has_folds.then_some(&fold_map),
            )
        } else {
            GutterPlan::default()
        };

        if let Some(handle) = &self.surface.layout_handle {
            let starts = resolved_starts.unwrap_or_else(|| resolve_line_starts(self.source, line_starts));
            let wrap_settled = !self.wrap || explicit_wrap_width.is_some() || cached_w.is_some();
            let snapshot = CodeLayoutSnapshot::build_with_folds(
                self.source,
                starts,
                fold_map,
                CodeLayoutOptions {
                    style,
                    first_line: self.surface.first_line,
                    pad_y,
                    wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                },
            );
            handle.publish_snapshot(snapshot, wrap_settled);
        }

        let spans = self.surface.take_merged_shared_spans(
            k,
            self.highlighter.as_ref(),
            self.highlight_key,
            self.language.as_deref(),
            self.source,
        );
        let min_inner = self.surface.min_inner(line_px, pad_y);

        let mut code = match spans {
            rune::SharedSpans::Empty => text(self.source),
            rune::SharedSpans::Shared(rc) => El::rich_shared(self.source, rc),
            other => rich(self.source, other.into_vec()),
        };
        code = code.key("code").dir(Direction::Ltr).font(style).color(c.text_base).w_full().min_h(min_inner);

        if self.selectable {
            code = code.selectable(true).selection_color(self.surface.selection_color.unwrap_or_else(|| k.selection()));
            if let Some(sel) = self.surface.selection_style {
                code = code.selection_style(sel);
            }
        }
        code = if !self.wrap {
            code.nowrap()
        } else {
            let c_el = if self.wrap_anywhere { code.wrap_anywhere().wrap_greedy() } else { code.wrap().wrap_greedy() };
            if self.by_line { c_el.by_line() } else { c_el }
        };
        code = attach_layout_observer(code, self.wrap, gutter_slot, site_key, self.surface.layout_handle.clone());
        let line_fills = std::mem::take(&mut self.surface.line_fills);
        if !line_fills.is_empty() {
            code = code.line_fills(line_fills);
        }
        if !self.text_highlights.is_empty() {
            code = code.text_highlights(self.text_highlights);
        }
        if !concealed.is_empty() {
            code = code.conceal(concealed);
        }

        let content = build_surface_content(
            k,
            &self.surface,
            SurfaceBody {
                code_el: code,
                plan: &plan,
                style,
                pad_x,
                pad_y,
                min_inner,
                wrap: self.wrap,
                active_bg: self.active_line.map(|_| active_line_bg(k)),
                stretch_body: true,
                disabled: false,
            },
        );

        let mut root = col().role("code").dir(Direction::Ltr).child(content);
        if let Some(l) = self.surface.label.filter(|s| !s.is_empty()) {
            root = root.label(l);
        }
        if let Some(d) = self.surface.description.filter(|s| !s.is_empty()) {
            root = root.description(d);
        }
        if !self.surface.plain {
            let radius = k.field_metrics().radius;
            root = root.radius(radius).clip_rounded(radius).fill(c.bg_base);
            root =
                if k.forced.is_some() { root.border(1.0, c.text_base) } else { k.elevate(root, k.elevation.input()) };
        }
        match self.surface.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        }
    }
}
