//! Read-only `&str` source view built on selectable [`text`] / [`rich`] elements and sharing
//! [`CodeEditor`](super::CodeEditor)'s line-number gutter and cached syntax highlighting.

use std::hash::Hash;
use std::panic::Location;

use std::borrow::Cow;
use std::ops::Range;

use rune::{
    Color, El, LineFill, MotionIntent, SelectionStyle, Span, Spring, TextHighlight, TextStyle, Tx,
    col, el, rich, row, text,
};

use super::anchor::{CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot};
use super::fold::{
    FoldMap, FoldRange, FoldToggleFn, erase_fold_toggle, resolve_line_starts, strip_byte_ranges,
};
use super::gutter::{
    GutterOptions, GutterPlan, active_line_bg, build_gutter, cached_wrap_width,
    resolve_gutter_width_with_folds, update_wrap_width,
};
use super::highlight::{HighlightSource, resolve_spans};
use super::view::wrap_scroll_content;
use super::{EditorScrollBar, PAD_X, PAD_Y};
use crate::syntax::{Highlight, Highlighter, SyntaxTheme, hash_of};
use crate::{Kit, ScrollBar, ScrollBarStyle};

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
/// # use rune_kit::{CodeView, Kit};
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
    site: &'static Location<'static>,
    label: Option<String>,
    description: Option<String>,
    language: Option<String>,
    highlighter: Option<HighlightSource>,
    highlight_key: Option<u64>,
    syntax_theme: Option<SyntaxTheme>,
    style: Option<TextStyle>,
    width: Option<f32>,
    rows: Option<usize>,
    height: Option<f32>,
    max_height: Option<f32>,
    pad_x: f32,
    pad_y: f32,
    plain: bool,
    scroll_bar: EditorScrollBar,
    line_numbers: bool,
    first_line: usize,
    gutter_digits: Option<usize>,
    gutter_width: Option<f32>,
    line_starts: Option<&'a [usize]>,
    active_line: Option<usize>,
    wrap: bool,
    wrap_anywhere: bool,
    wrap_width: Option<f32>,
    selectable: bool,
    by_line: bool,
    extra_spans: Vec<Span>,
    line_fills: Vec<LineFill>,
    text_highlights: Vec<TextHighlight>,
    selection_color: Option<Color>,
    selection_style: Option<SelectionStyle>,
    folds: Vec<FoldRange>,
    on_fold_toggle: Option<FoldToggleFn>,
    layout_handle: Option<CodeLayoutHandle>,
}

impl<'a> CodeView<'a> {
    /// Creates a read-only source view borrowing `source` without allocating a
    /// [`TextEdit`](rune::TextEdit).
    #[track_caller]
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            site: Location::caller(),
            label: None,
            description: None,
            language: None,
            highlighter: None,
            highlight_key: None,
            syntax_theme: None,
            style: None,
            width: None,
            rows: None,
            height: None,
            max_height: None,
            pad_x: PAD_X,
            pad_y: PAD_Y,
            plain: false,
            scroll_bar: EditorScrollBar::None,
            line_numbers: true,
            first_line: 1,
            gutter_digits: None,
            gutter_width: None,
            line_starts: None,
            active_line: None,
            wrap: false,
            wrap_anywhere: false,
            wrap_width: None,
            selectable: true,
            by_line: false,
            extra_spans: Vec::new(),
            line_fills: Vec::new(),
            text_highlights: Vec::new(),
            selection_color: None,
            selection_style: None,
            folds: Vec::new(),
            on_fold_toggle: None,
            layout_handle: None,
        }
    }

    /// Sets the language name or alias for syntax highlighting (e.g. `"rust"`, `"sql"`, `"ts"`).
    pub fn language(mut self, lang: impl Into<String>) -> Self {
        let lang = lang.into();
        self.language = (!lang.trim().is_empty()).then_some(lang);
        self
    }

    /// Sets an optional language name for syntax highlighting (`None` disables language lexing).
    pub fn language_opt(mut self, lang: Option<String>) -> Self {
        self.language = lang.filter(|s| !s.trim().is_empty());
        self
    }

    /// Uses `highlighter` (cached per highlighter, language, theme, and slice text) instead of
    /// the built-in lexers.
    pub fn highlighter(mut self, highlighter: Highlighter) -> Self {
        self.highlighter = Some(HighlightSource::Syntax(highlighter));
        self
    }

    /// Shorthand for [`Self::highlighter`] with a custom `(Option<&str>, &str) -> Vec<Highlight>`
    /// callback.
    pub fn highlight_with<F: Fn(Option<&str>, &str) -> Vec<Highlight> + 'static>(self, f: F) -> Self {
        self.highlighter(Highlighter::new(f))
    }

    /// Supplies a custom span highlighter returning [`rune::Span`] ranges directly for the slice.
    pub fn highlight_spans<F: Fn(&str) -> Vec<Span> + 'static>(mut self, f: F) -> Self {
        self.highlighter = Some(HighlightSource::custom_spans(f));
        self
    }

    /// Disambiguates cached highlight output when a custom highlighter closure captures external
    /// state, regardless of builder call order.
    pub fn highlight_key(mut self, key: impl Hash) -> Self {
        let k = hash_of(key);
        self.highlight_key = Some(match self.highlight_key {
            Some(prev) => hash_of((prev, k)),
            None => k,
        });
        self
    }

    /// Overrides the [`SyntaxTheme`] used to colour syntax tokens (defaults to
    /// [`SyntaxTheme::from_kit`]).
    pub fn syntax_theme(mut self, theme: SyntaxTheme) -> Self {
        self.syntax_theme = Some(theme);
        self
    }

    /// Overrides the monospace text style (defaults to `k.ty.mono`).
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Shows or hides the line-number gutter (`true` by default).
    pub fn line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    /// Sets the 1-based line number for the first logical line in `source` (clamped to `>= 1`;
    /// defaults to `1`).
    pub fn first_line(mut self, line: usize) -> Self {
        self.first_line = line.max(1);
        self
    }

    /// Sets a minimum digit-lane width in characters (clamped to `>= 1`) so chunked
    /// [`El::virtual_rows`] blocks align their gutters consistently.
    pub fn gutter_digits(mut self, digits: usize) -> Self {
        self.gutter_digits = Some(digits.max(1));
        self
    }

    /// Sets an explicit outer gutter width in points (finite values `> 0.0` skip digit
    /// measurement; other values revert to automatic sizing).
    pub fn gutter_width(mut self, width: f32) -> Self {
        self.gutter_width = (width.is_finite() && width > 0.0).then_some(width);
        self
    }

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

    /// Wraps long lines to the view width when `true`; keeps lines unwrapped with horizontal
    /// scrolling when `false` (the default). Setting `false` also clears [`Self::wrap_anywhere`].
    pub fn wrap(mut self, on: bool) -> Self {
        self.wrap = on;
        if !on {
            self.wrap_anywhere = false;
        }
        self
    }

    /// Wraps long lines using [`El::wrap_anywhere`] so unbroken tokens (such as minified code or
    /// long log lines) break cleanly inside the viewport without horizontal overflow (`false` by
    /// default). Enabling `wrap_anywhere(true)` also enables [`Self::wrap`].
    pub fn wrap_anywhere(mut self, on: bool) -> Self {
        self.wrap_anywhere = on;
        if on {
            self.wrap = true;
        }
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

    /// Accessible name for the code region.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }

    /// Accessible description for the code region.
    pub fn description(mut self, d: impl Into<String>) -> Self {
        self.description = Some(d.into());
        self
    }

    /// Explicit outer width in points, or `None` (default) to fill the parent width.
    pub fn width(mut self, w: Option<f32>) -> Self {
        self.width = w;
        self
    }

    /// Minimum visible line count when no fixed [`Self::height`] is set (unset by default so the
    /// view sizes naturally to its lines).
    pub fn rows(mut self, r: usize) -> Self {
        self.rows = Some(r.max(1));
        self
    }

    /// Fixed view height in points with internal vertical scrolling.
    pub fn height(mut self, h: f32) -> Self {
        self.height = Some(h);
        self
    }

    /// Maximum view height in points before internal vertical scrolling begins.
    pub fn max_height(mut self, h: f32) -> Self {
        self.max_height = Some(h);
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

    /// Borderless mode for embedding inside a custom surface or [`El::virtual_rows`] (no fill,
    /// shadow, border, or rounded clip).
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Attaches kit scroll bars to the internal scroll viewport(s) (`false` by default).
    pub fn scroll_bar(mut self, on: bool) -> Self {
        self.scroll_bar = if on { EditorScrollBar::Kit } else { EditorScrollBar::None };
        self
    }

    /// Attaches styled scroll bars to the internal scroll viewport(s).
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.scroll_bar = EditorScrollBar::Styled(style);
        self
    }

    /// Additional spans merged on top of syntax highlighting spans.
    pub fn spans(mut self, spans: impl Into<Vec<Span>>) -> Self {
        self.extra_spans.extend(spans.into());
        self
    }

    /// Adds a full-width [`LineFill`] under the specified byte range.
    pub fn line_fill(mut self, fill: LineFill) -> Self {
        self.line_fills.push(fill);
        self
    }

    /// Adds multiple full-width [`LineFill`]s.
    pub fn line_fills(mut self, fills: impl IntoIterator<Item = LineFill>) -> Self {
        self.line_fills.extend(fills);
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

    /// Overrides the selection highlight colour (defaults to `k.selection()` when selectable).
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Overrides active/inactive selection styling.
    pub fn selection_style(mut self, style: SelectionStyle) -> Self {
        self.selection_style = Some(style);
        self
    }

    /// Sets collapsible 0-based logical line ranges concealed via [`El::conceal`](rune::El::conceal)
    /// without mutating the borrowed `source` slice.
    pub fn folds(mut self, folds: &[FoldRange]) -> Self {
        self.folds = folds.to_vec();
        self
    }

    /// Appends a single collapsible 0-based [`FoldRange`].
    pub fn fold(mut self, fold: FoldRange) -> Self {
        self.folds.push(fold);
        self
    }

    /// Invoked with the 0-based source `start_line` when a gutter fold disclosure button is
    /// pressed.
    pub fn on_fold_toggle<S: 'static>(
        mut self,
        f: impl Fn(&mut S, usize, &mut Tx) + 'static,
    ) -> Self {
        self.on_fold_toggle = Some(erase_fold_toggle(f));
        self
    }

    /// Attaches a [`CodeLayoutHandle`] that receives the latest settled [`CodeLayoutSnapshot`]
    /// and internal scroll viewport offset for source-position anchor reads and restoration.
    pub fn layout_handle(mut self, handle: &CodeLayoutHandle) -> Self {
        self.layout_handle = Some(handle.clone());
        self
    }

    /// Builds the read-only code view element tree using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let pad_x = self.pad_x;
        let pad_y = self.pad_y;

        let site_key = hash_of((
            self.site.file(),
            self.site.line(),
            self.site.column(),
            self.label.as_deref(),
            self.language.as_deref(),
            self.width.map(f32::to_bits),
        ));
        let runtime_id = rune::current_runtime_id();
        let explicit_wrap_width = self.wrap_width;

        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let need_meta = !self.folds.is_empty() || self.layout_handle.is_some();
        let line_count = if self.line_numbers || self.active_line.is_some() || need_meta {
            line_starts.map_or_else(
                || self.source.bytes().filter(|&b| b == b'\n').count() + 1,
                <[usize]>::len,
            )
        } else {
            0
        };
        let fold_map = if !self.folds.is_empty() {
            FoldMap::new(line_count, &self.folds)
        } else {
            FoldMap::empty(line_count)
        };
        let has_folds = fold_map.has_folds();
        let resolved_starts = (fold_map.has_collapsed() || self.layout_handle.is_some())
            .then(|| resolve_line_starts(self.source, line_starts));
        let concealed: Vec<Range<usize>> = if fold_map.has_collapsed() {
            let starts = resolved_starts.as_deref().unwrap_or(&[]);
            fold_map.concealed_byte_ranges_with_starts(self.source, starts)
        } else {
            Vec::new()
        };

        let cached_w = if self.wrap && explicit_wrap_width.is_none() {
            cached_wrap_width(runtime_id, site_key)
        } else {
            None
        };
        let wrap_width = if self.wrap && (self.line_numbers || self.active_line.is_some() || self.layout_handle.is_some()) {
            explicit_wrap_width.or(cached_w).or_else(|| {
                let estimated_gutter = if self.line_numbers {
                    resolve_gutter_width_with_folds(
                        self.first_line,
                        line_count,
                        style,
                        self.gutter_digits,
                        self.gutter_width,
                        has_folds,
                    )
                } else {
                    0.0
                };
                self.width.map(|w| (w - estimated_gutter - 2.0 * pad_x).max(1.0))
            })
        } else {
            None
        };

        let plan = if self.line_numbers || self.active_line.is_some() {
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
                    first_line: self.first_line,
                    min_digits: self.gutter_digits,
                    explicit_width: self.gutter_width,
                    active_line: self.active_line,
                    wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                    format_numbers: self.line_numbers,
                },
                has_folds.then_some(&fold_map),
            )
        } else {
            GutterPlan::default()
        };

        if let Some(handle) = &self.layout_handle {
            let starts = resolved_starts
                .unwrap_or_else(|| resolve_line_starts(self.source, line_starts));
            let wrap_settled = !self.wrap || explicit_wrap_width.is_some() || cached_w.is_some();
            let snapshot = CodeLayoutSnapshot::build_with_folds(
                self.source,
                starts,
                fold_map,
                CodeLayoutOptions {
                    style,
                    first_line: self.first_line,
                    pad_y,
                    wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                },
            );
            handle.publish_snapshot(snapshot, wrap_settled);
        }

        let spans = if self.highlighter.is_some() || self.language.is_some() {
            let theme = self.syntax_theme.unwrap_or_else(|| SyntaxTheme::from_kit(k));
            let syntax_spans = resolve_spans(
                self.highlighter.as_ref(),
                self.highlight_key,
                self.language.as_deref(),
                &theme,
                self.source,
            );
            let mut combined = Vec::with_capacity(syntax_spans.len() + self.extra_spans.len());
            combined.extend(syntax_spans.iter().cloned());
            combined.extend(self.extra_spans);
            combined
        } else {
            self.extra_spans
        };

        let min_inner = match self.height {
            Some(h) => (h - 2.0 * pad_y).max(line_px),
            None => match self.max_height {
                Some(h) => self
                    .rows
                    .map_or(line_px, |r| (r as f32 * line_px).min((h - 2.0 * pad_y).max(line_px))),
                None => self.rows.map_or(line_px, |r| r as f32 * line_px),
            },
        };

        let mut code = if spans.is_empty() {
            text(self.source)
        } else {
            rich(self.source, spans)
        };
        code = code.key("code").font(style).color(c.text_base).w_full().min_h(min_inner);

        if self.selectable {
            code = code
                .selectable(true)
                .selection_color(self.selection_color.unwrap_or_else(|| k.selection()));
            if let Some(sel) = self.selection_style {
                code = code.selection_style(sel);
            }
        }
        if !self.wrap {
            code = code.nowrap();
            if let Some(h) = self.layout_handle.clone() {
                code = code.on_layout_any(move |rect, tx| {
                    h.record_text_rect(rect, true);
                    tx.live_only();
                });
            }
        } else {
            code = if self.wrap_anywhere {
                code.wrap_anywhere().wrap_greedy()
            } else {
                code.wrap().wrap_greedy()
            };
            if self.by_line {
                code = code.by_line();
            }
            if explicit_wrap_width.is_none() {
                let h = self.layout_handle.clone();
                code = code.on_layout_any(move |rect, tx| {
                    let changed = update_wrap_width(runtime_id, site_key, rect[2]);
                    if let Some(handle) = &h {
                        handle.record_text_rect(rect, !changed);
                    }
                    if !changed {
                        tx.live_only();
                    }
                });
            } else if let Some(h) = self.layout_handle.clone() {
                code = code.on_layout_any(move |rect, tx| {
                    h.record_text_rect(rect, true);
                    tx.live_only();
                });
            }
        }
        if !self.line_fills.is_empty() {
            code = code.line_fills(self.line_fills);
        }
        if !self.text_highlights.is_empty() {
            code = code.text_highlights(self.text_highlights);
        }
        if !concealed.is_empty() {
            code = code.conceal(concealed);
        }

        let active_bg = self.active_line.map(|_| active_line_bg(k));
        let mut code_pane = col().key("code-pane").py(pad_y).px(pad_x);
        if !self.wrap {
            code_pane = code_pane.w_full();
        }
        if let Some(bg) = active_bg {
            code_pane = code_pane.child(
                el().key("active-line")
                    .pin(Some(0.0), Some(pad_y + plan.active_y), Some(0.0), None)
                    .h(plan.active_h)
                    .fill(bg)
                    .motion(Spring::NONE)
                    .motion_intent(MotionIntent::STEP),
            );
        }
        code_pane = code_pane.child(code);

        let bar_style = match self.scroll_bar {
            EditorScrollBar::None => None,
            EditorScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            EditorScrollBar::Styled(s) => Some(s),
        };

        let code_slot = if self.wrap {
            code_pane.grow(1.0).shrink().min_w(0.0)
        } else {
            let x_vp = col()
                .key("scroll-x")
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .scroll_x()
                .child(code_pane);
            match bar_style {
                Some(s) => ScrollBar::scroll_bar_styled(x_vp, s.horizontal()),
                None => x_vp,
            }
        };

        let mut body = row().key("body").w_full().items_stretch();
        if self.line_numbers {
            body = body.child(build_gutter(
                k,
                &plan,
                style,
                pad_y,
                min_inner,
                active_bg,
                self.on_fold_toggle.as_ref(),
                false,
            ));
        }
        body = body.child(code_slot);

        let content = wrap_scroll_content(
            body,
            self.height,
            self.max_height,
            min_inner,
            line_px,
            pad_y,
            bar_style,
            self.layout_handle.as_ref(),
        );

        let mut root = col().role("code").child(content);
        if let Some(l) = self.label.filter(|s| !s.is_empty()) {
            root = root.label(l);
        }
        if let Some(d) = self.description.filter(|s| !s.is_empty()) {
            root = root.description(d);
        }
        if !self.plain {
            let radius = k.field_metrics().radius;
            root = root.radius(radius).clip_rounded(radius).fill(c.bg_base);
            root = if k.forced.is_some() {
                root.border(1.0, c.text_base)
            } else {
                k.elevate(root, k.elevation.input())
            };
        }
        match self.width {
            Some(w) => root.w(w),
            None => root.w_full(),
        }
    }
}
