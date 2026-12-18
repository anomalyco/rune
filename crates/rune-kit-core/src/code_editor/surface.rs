use std::cell::RefCell;
use std::panic::Location;
use std::rc::Rc;

use rune::{Color, HoverOffsetHandler, LineFill, SelectionStyle, Span, TextDecoration, TextHighlight, TextStyle};

use super::fold::{FoldLabelsFn, FoldToggleFn};
use super::gutter::{GutterCaches, GutterLineFill, GutterMarker, GutterPressFn, MARKER_LANE_WIDTH, MarkerPressFn, resolve_gutter_width_with_folds, resolve_marker_lanes};
use super::highlight::{HighlightSource, resolve_editor_shared_spans, resolve_shared_spans};
use super::{CodeLayoutHandle, FoldRange, PAD_X, PAD_Y};
use crate::syntax::{SyntaxTheme, hash_of};
use crate::{Kit, ScrollBarStyle};

/// Wrap-width resolution result shared by [`CodeEditor`](super::CodeEditor) and [`CodeView`](super::CodeView).
#[derive(Clone, Copy)]
pub(crate) struct ResolvedWrapWidth {
    pub(crate) wrap_width: Option<f32>,
    /// True only when `wrap_width` is already settled (unwrapped, explicit `.wrap_width(...)`, or
    /// backed by a prior layout observation); false for unconfirmed fixed-width estimates and
    /// pending flex opens.
    pub(crate) confirmed: bool,
    pub(crate) expected_gutter_w: f32,
    pub(crate) pad_x2: f32,
}

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
pub(crate) enum EditorScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// Shared presentation, gutter, fold, and scroll configuration for [`CodeEditor`](super::CodeEditor) and [`CodeView`](super::CodeView).
pub(crate) struct CodeSurfaceOpts {
    pub(crate) site: &'static Location<'static>,
    pub(crate) key: Option<String>,
    pub(crate) cache_key: Option<u64>,
    pub(crate) model_id: Option<u64>,
    pub(crate) label: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) syntax_theme: Option<SyntaxTheme>,
    pub(crate) style: Option<TextStyle>,
    pub(crate) width: Option<f32>,
    pub(crate) rows: Option<usize>,
    pub(crate) height: Option<f32>,
    pub(crate) max_height: Option<f32>,
    pub(crate) plain: bool,
    pub(crate) internal_scroll: bool,
    pub(crate) scroll_bar: EditorScrollBar,
    pub(crate) line_numbers: bool,
    pub(crate) first_line: usize,
    pub(crate) gutter_digits: Option<usize>,
    pub(crate) pad_x: f32,
    pub(crate) pad_y: f32,
    pub(crate) wrap_width: Option<f32>,
    pub(crate) extra_spans: Vec<Span>,
    pub(crate) line_fills: Vec<LineFill>,
    pub(crate) gutter_line_fills: Vec<GutterLineFill>,
    pub(crate) line_fills_include_gutter: bool,
    pub(crate) text_highlights: Vec<TextHighlight>,
    pub(crate) text_decorations: Vec<TextDecoration>,
    pub(crate) selection_color: Option<Color>,
    pub(crate) selection_style: Option<SelectionStyle>,
    pub(crate) folds: Vec<FoldRange>,
    pub(crate) on_fold_toggle: Option<FoldToggleFn>,
    pub(crate) fold_labels: Option<FoldLabelsFn>,
    pub(crate) markers: Vec<GutterMarker>,
    pub(crate) gutter_marker_lanes: usize,
    pub(crate) on_marker_press: Option<MarkerPressFn>,
    pub(crate) on_gutter_press: Option<GutterPressFn>,
    pub(crate) on_hover_offset: Option<HoverOffsetHandler>,
    pub(crate) layout_handle: Option<CodeLayoutHandle>,
}

impl CodeSurfaceOpts {
    pub(crate) fn new(site: &'static Location<'static>, rows: Option<usize>) -> Self {
        Self {
            site,
            key: None,
            cache_key: None,
            model_id: None,
            label: None,
            description: None,
            syntax_theme: None,
            style: None,
            width: None,
            rows,
            height: None,
            max_height: None,
            plain: false,
            internal_scroll: true,
            scroll_bar: EditorScrollBar::None,
            line_numbers: true,
            first_line: 1,
            gutter_digits: None,
            pad_x: PAD_X,
            pad_y: PAD_Y,
            wrap_width: None,
            extra_spans: Vec::new(),
            line_fills: Vec::new(),
            gutter_line_fills: Vec::new(),
            line_fills_include_gutter: false,
            text_highlights: Vec::new(),
            text_decorations: Vec::new(),
            selection_color: None,
            selection_style: None,
            folds: Vec::new(),
            on_fold_toggle: None,
            fold_labels: None,
            markers: Vec::new(),
            gutter_marker_lanes: 0,
            on_marker_press: None,
            on_gutter_press: None,
            on_hover_offset: None,
            layout_handle: None,
        }
    }

    /// Stable mounted layout-site identity independent of accessibility labels, cache keys,
    /// syntax configuration, and buffer `model_id`, so swapping those properties at unchanged
    /// element geometry preserves the last observed wrap width on single-instance sites.
    pub(crate) fn layout_site_key(&self) -> u64 {
        hash_of((
            self.site.file(),
            self.site.line(),
            self.site.column(),
            rune::memo::current_memo_site_id(),
            self.key.as_deref(),
            self.width.map(f32::to_bits),
        ))
    }

    pub(crate) fn site_key(&self, _language: Option<&str>, _highlight_key: Option<u64>, model_id: Option<u64>) -> u64 {
        hash_of((
            self.site.file(),
            self.site.line(),
            self.site.column(),
            rune::memo::current_memo_site_id(),
            self.key.as_deref(),
            self.cache_key,
            model_id,
            self.width.map(f32::to_bits),
        ))
    }

    pub(crate) fn min_inner(&self, line_px: f32, pad_y: f32) -> f32 {
        match self.height {
            Some(h) => (h - 2.0 * pad_y).max(line_px),
            None => match self.max_height {
                Some(h) => self.rows.map_or(line_px, |r| (r as f32 * line_px).min((h - 2.0 * pad_y).max(line_px))),
                None => self.rows.map_or(line_px, |r| r as f32 * line_px),
            },
        }
    }

    fn estimate_wrap_width(&self, expected_gutter_w: f32, pad_x2: f32) -> Option<f32> {
        self.width
            .filter(|&w| w.is_finite() && w > 0.0)
            .map(|w| (w - expected_gutter_w - pad_x2).max(1.0))
    }

    pub(crate) fn resolve_wrap_width(
        &self,
        wrap: bool,
        gutter_slot: Option<&(Rc<RefCell<GutterCaches>>, Rc<()>)>,
        site_key: u64,
        call_site_key: u64,
        line_count: usize,
        style: TextStyle,
        gutter_width: Option<f32>,
        has_folds: bool,
    ) -> ResolvedWrapWidth {
        let expected_gutter_w = if self.line_numbers {
            let mut w = resolve_gutter_width_with_folds(
                self.first_line,
                line_count,
                style,
                self.gutter_digits,
                gutter_width,
                has_folds,
            );
            if !gutter_width.is_some_and(|ew| ew.is_finite() && ew > 0.0) {
                w += (resolve_marker_lanes(&self.markers, self.gutter_marker_lanes) as f32) * MARKER_LANE_WIDTH;
            }
            w
        } else {
            0.0
        };
        let pad_x2 = 2.0 * self.pad_x;
        if !wrap {
            return ResolvedWrapWidth { wrap_width: None, confirmed: true, expected_gutter_w, pad_x2 };
        }
        if let Some(w) = self.wrap_width {
            return ResolvedWrapWidth { wrap_width: Some(w), confirmed: false, expected_gutter_w, pad_x2 };
        }
        if let Some((slot, pass)) = gutter_slot {
            let layout_site = self.layout_site_key();
            let model_site = self.model_id.map(|id| hash_of((layout_site, id)));
            let _ = call_site_key;
            let mut caches = slot.borrow_mut();
            caches.bind_layout_site(site_key, layout_site, model_site, pass);
            if let Some(w) = caches.wrap_width_for_chrome_with_fallback(
                site_key,
                layout_site,
                model_site,
                expected_gutter_w,
                pad_x2,
            ) {
                caches.set_planned_pending(site_key, false);
                return ResolvedWrapWidth { wrap_width: Some(w), confirmed: true, expected_gutter_w, pad_x2 };
            }
            caches.set_planned_pending(site_key, true);
        }
        let estimated = self.estimate_wrap_width(expected_gutter_w, pad_x2);
        ResolvedWrapWidth { wrap_width: estimated, confirmed: false, expected_gutter_w, pad_x2 }
    }

    pub(crate) fn resolve_bar_style(&self, k: &Kit) -> Option<ScrollBarStyle> {
        match self.scroll_bar {
            EditorScrollBar::None => None,
            EditorScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
            EditorScrollBar::Styled(s) => Some(s),
        }
    }

    pub(super) fn take_merged_shared_spans(
        &mut self,
        k: &Kit,
        highlighter: Option<&HighlightSource>,
        highlight_key: Option<u64>,
        language: Option<&str>,
        text: &str,
    ) -> rune::SharedSpans {
        let extra = std::mem::take(&mut self.extra_spans);
        if highlighter.is_some() || language.is_some() {
            let theme = self.syntax_theme.take().unwrap_or_else(|| SyntaxTheme::from_kit(k));
            let syntax_spans = resolve_shared_spans(highlighter, highlight_key, language, &theme, text);
            if extra.is_empty() {
                return syntax_spans;
            }
            let mut combined = syntax_spans.into_vec();
            combined.extend(extra);
            rune::SharedSpans::from_vec(combined)
        } else {
            rune::SharedSpans::from_vec(extra)
        }
    }

    pub(super) fn take_merged_editor_spans(
        &mut self,
        k: &Kit,
        highlighter: Option<&HighlightSource>,
        highlight_key: Option<u64>,
        language: Option<&str>,
        edit: &rune::TextEdit,
        active_line: usize,
    ) -> (rune::SharedSpans, Option<(u64, u64)>) {
        let extra = std::mem::take(&mut self.extra_spans);
        if highlighter.is_some() || language.is_some() {
            let theme = self.syntax_theme.take().unwrap_or_else(|| SyntaxTheme::from_kit(k));
            let (syntax_spans, pending) =
                resolve_editor_shared_spans(highlighter, highlight_key, language, &theme, edit, active_line);
            if extra.is_empty() {
                return (syntax_spans, pending);
            }
            let mut combined = syntax_spans.into_vec();
            combined.extend(extra);
            (rune::SharedSpans::from_vec(combined), pending)
        } else {
            (rune::SharedSpans::from_vec(extra), None)
        }
    }
}

/// Generates the shared surface builder methods on [`CodeEditor`](super::CodeEditor) and [`CodeView`](super::CodeView).
macro_rules! impl_code_surface_builders {
    () => {
        /// Sets the language name or alias for syntax highlighting (e.g. `"rust"`, `"sql"`, `"ts"`).
        /// Uses the built-in `rune-highlights` lexers when the `syntax` feature is enabled, or
        /// forwards the language name to a custom [`Self::highlighter`].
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

        /// Uses `highlighter` (cached per highlighter, language, theme, and buffer text) instead of
        /// the built-in lexers.
        pub fn highlighter(mut self, highlighter: crate::syntax::Highlighter) -> Self {
            self.highlighter = Some(crate::code_editor::highlight::HighlightSource::Syntax(highlighter));
            self
        }

        /// Shorthand for [`Self::highlighter`] with a custom `(Option<&str>, &str) -> Vec<Highlight>`
        /// callback.
        pub fn highlight_with<F: Fn(Option<&str>, &str) -> Vec<crate::syntax::Highlight> + 'static>(
            self,
            f: F,
        ) -> Self {
            self.highlighter(crate::syntax::Highlighter::new(f))
        }

        /// Supplies a custom span highlighter returning [`rune::Span`] ranges directly for the
        /// buffer. Works even when the optional `syntax` feature is disabled, and caches output per
        /// buffer revision so caret moves and scrolling skip re-highlighting.
        pub fn highlight_spans<F: Fn(&str) -> Vec<rune::Span> + 'static>(mut self, f: F) -> Self {
            self.highlighter = Some(crate::code_editor::highlight::HighlightSource::custom_spans(f));
            self
        }

        /// Disambiguates cached highlight output when a custom highlighter closure captures external
        /// state (such as a theme toggle or search query), regardless of builder call order.
        pub fn highlight_key(mut self, key: impl std::hash::Hash) -> Self {
            let k = crate::syntax::hash_of(key);
            self.highlight_key = Some(match self.highlight_key {
                Some(prev) => crate::syntax::hash_of((prev, k)),
                None => k,
            });
            self
        }

        /// Overrides the [`SyntaxTheme`](crate::syntax::SyntaxTheme) used to colour syntax tokens
        /// (defaults to [`SyntaxTheme::from_kit`](crate::syntax::SyntaxTheme::from_kit)).
        pub fn syntax_theme(mut self, theme: crate::syntax::SyntaxTheme) -> Self {
            self.surface.syntax_theme = Some(theme);
            self
        }

        /// Overrides the monospace text style (defaults to `k.ty.mono`).
        pub fn style(mut self, style: rune::TextStyle) -> Self {
            self.surface.style = Some(style);
            self
        }

        /// Shows or hides the line-number gutter (`true` by default).
        pub fn line_numbers(mut self, on: bool) -> Self {
            self.surface.line_numbers = on;
            self
        }

        /// Sets the 1-based line number shown for the first logical line (clamped to `>= 1`;
        /// defaults to `1`).
        pub fn first_line(mut self, line: usize) -> Self {
            self.surface.first_line = line.max(1);
            self
        }

        /// Sets a minimum digit-lane width in characters (clamped to `>= 1`) so multiple editors or
        /// chunked views align their gutters consistently.
        pub fn gutter_digits(mut self, digits: usize) -> Self {
            self.surface.gutter_digits = Some(digits.max(1));
            self
        }

        /// Sets an explicit outer gutter width in points (finite values `> 0.0` skip digit
        /// measurement; other values revert to automatic sizing).
        pub fn gutter_width(mut self, width: f32) -> Self {
            self.gutter_width = (width.is_finite() && width > 0.0).then_some(width);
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

        /// Wraps long lines using [`El::wrap_anywhere`](rune::El::wrap_anywhere) so unbroken tokens
        /// break inside the viewport without horizontal overflow (`false` by default). Enabling
        /// `wrap_anywhere(true)` also enables [`Self::wrap`].
        pub fn wrap_anywhere(mut self, on: bool) -> Self {
            self.wrap_anywhere = on;
            if on {
                self.wrap = true;
            }
            self
        }

        /// Sets the element key on the built root [`El`](rune::El) and disambiguates per-instance
        /// wrap-width caching when multiple instances share a call site.
        pub fn key(mut self, key: impl Into<String>) -> Self {
            let key = key.into();
            self.surface.key = (!key.is_empty()).then_some(key);
            self
        }

        /// Disambiguates per-instance wrap-width caching without changing the root element key
        /// when multiple wrapped instances share a helper call site (for example inside
        /// `rune::memo` splits).
        pub fn cache_key(mut self, key: impl std::hash::Hash) -> Self {
            let k = crate::syntax::hash_of(key);
            self.surface.cache_key = Some(match self.surface.cache_key {
                Some(prev) => crate::syntax::hash_of((prev, k)),
                None => k,
            });
            self
        }

        /// Accessible name for the code region (accessibility-only; wrap in [`crate::Field`] for a
        /// visible label).
        pub fn label(mut self, l: impl Into<String>) -> Self {
            self.surface.label = Some(l.into());
            self
        }

        /// Accessible help or validation description for the code region (accessibility-only).
        pub fn description(mut self, d: impl Into<String>) -> Self {
            self.surface.description = Some(d.into());
            self
        }

        /// Explicit width in points, or `None` (default) to fill the parent width.
        pub fn width(mut self, w: Option<f32>) -> Self {
            self.surface.width = w;
            self
        }

        /// Minimum visible line count when no fixed [`Self::height`] is set.
        pub fn rows(mut self, r: usize) -> Self {
            self.surface.rows = Some(r.max(1));
            self
        }

        /// Fixed height in points with internal vertical scrolling.
        pub fn height(mut self, h: f32) -> Self {
            self.surface.height = Some(h);
            self
        }

        /// Maximum height in points before internal vertical scrolling begins.
        pub fn max_height(mut self, h: f32) -> Self {
            self.surface.max_height = Some(h);
            self
        }

        /// Borderless mode for embedding inside a custom surface (no fill, shadow, border, or focus
        /// ring).
        pub fn plain(mut self) -> Self {
            self.surface.plain = true;
            self
        }

        /// Controls whether internal scroll viewport(s) are created (`true` by default).
        ///
        /// When `false`, omits the internal horizontal `scroll-x` wrapper (for unwrapped lines) and
        /// internal vertical `scroll` wrapper (when `height` or `max_height` is set) so an
        /// enclosing app-owned scroll viewport (such as `El::scroll_xy`) owns scrolling on both
        /// axes.
        pub fn internal_scroll(mut self, on: bool) -> Self {
            self.surface.internal_scroll = on;
            self
        }

        /// Explicit code-text wrap width in points used to compute wrapped gutter rows and
        /// [`CodeLayoutSnapshot`](crate::code_editor::CodeLayoutSnapshot) metrics on the first
        /// frame without waiting for a layout measurement pass (useful inside
        /// [`El::virtual_rows`](rune::El::virtual_rows) or whenever pane width is known ahead of
        /// time).
        pub fn wrap_width(mut self, width: Option<f32>) -> Self {
            self.surface.wrap_width = width.filter(|&w| w.is_finite() && w > 0.0);
            self
        }

        /// Overrides horizontal code-pane padding and shared vertical padding (defaults to
        /// `(10.0, 8.0)`). Pass `pad_y = 0.0` for seamless stacked
        /// [`El::virtual_rows`](rune::El::virtual_rows) chunks.
        pub fn padding(mut self, pad_x: f32, pad_y: f32) -> Self {
            self.surface.pad_x = if pad_x.is_finite() { pad_x.max(0.0) } else { 0.0 };
            self.surface.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
            self
        }

        /// Overrides shared vertical padding above and below the gutter and code pane (default
        /// `8.0`). Pass `0.0` for seamless stacked [`El::virtual_rows`](rune::El::virtual_rows)
        /// chunks.
        pub fn pad_y(mut self, pad_y: f32) -> Self {
            self.surface.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
            self
        }

        /// Adds a paint-only [`TextHighlight`](rune::TextHighlight) over a byte range (for example
        /// search matches).
        pub fn text_highlight(mut self, highlight: rune::TextHighlight) -> Self {
            self.surface.text_highlights.push(highlight);
            self
        }

        /// Adds multiple paint-only [`TextHighlight`](rune::TextHighlight)s.
        pub fn text_highlights(
            mut self,
            highlights: impl IntoIterator<Item = rune::TextHighlight>,
        ) -> Self {
            self.surface.text_highlights.extend(highlights);
            self
        }

        /// Adds a paint-only [`TextDecoration`](rune::TextDecoration) over a byte range (for
        /// example wavy diagnostic underlines).
        pub fn text_decoration(mut self, decoration: rune::TextDecoration) -> Self {
            self.surface.text_decorations.push(decoration);
            self
        }

        /// Adds multiple paint-only [`TextDecoration`](rune::TextDecoration)s.
        pub fn text_decorations(
            mut self,
            decorations: impl IntoIterator<Item = rune::TextDecoration>,
        ) -> Self {
            self.surface.text_decorations.extend(decorations);
            self
        }

        /// Attaches kit scroll bars to the internal scroll viewport(s) (`false` by default).
        pub fn scroll_bar(mut self, on: bool) -> Self {
            self.surface.scroll_bar =
                if on { crate::code_editor::EditorScrollBar::Kit } else { crate::code_editor::EditorScrollBar::None };
            self
        }

        /// Attaches styled scroll bars to the internal scroll viewport(s).
        pub fn scroll_bar_styled(mut self, style: crate::ScrollBarStyle) -> Self {
            self.surface.scroll_bar = crate::code_editor::EditorScrollBar::Styled(style);
            self
        }

        /// Additional spans merged on top of syntax highlighting spans.
        pub fn spans(mut self, spans: impl Into<Vec<rune::Span>>) -> Self {
            self.surface.extra_spans.extend(spans.into());
            self
        }

        /// Adds a full-width [`LineFill`](rune::LineFill) under the specified byte range.
        pub fn line_fill(mut self, fill: rune::LineFill) -> Self {
            self.surface.line_fills.push(fill);
            self
        }

        /// Adds multiple full-width [`LineFill`](rune::LineFill)s.
        pub fn line_fills(mut self, fills: impl IntoIterator<Item = rune::LineFill>) -> Self {
            self.surface.line_fills.extend(fills);
            self
        }

        /// Adds a gutter-only [`GutterLineFill`](crate::code_editor::GutterLineFill) decoration over
        /// an inclusive 0-based logical line range.
        pub fn gutter_line_fill(mut self, fill: crate::code_editor::GutterLineFill) -> Self {
            self.surface.gutter_line_fills.push(fill);
            self
        }

        /// Adds multiple gutter-only [`GutterLineFill`](crate::code_editor::GutterLineFill)s.
        pub fn gutter_line_fills(
            mut self,
            fills: impl IntoIterator<Item = crate::code_editor::GutterLineFill>,
        ) -> Self {
            self.surface.gutter_line_fills.extend(fills);
            self
        }

        /// Extends [`Self::line_fill`] / [`Self::line_fills`] full-bleed across both the line-number
        /// gutter and code pane (`false` by default).
        ///
        /// When `false`, `line_fills` pass directly to the inner code text element unchanged. When
        /// `true`, visible `LineFill`s are projected onto visible logical lines as aligned full-bleed
        /// bands across both panes, with any `left_bar` drawn once along the outer left edge.
        pub fn line_fills_include_gutter(mut self, on: bool) -> Self {
            self.surface.line_fills_include_gutter = on;
            self
        }

        /// Overrides the selection highlight colour.
        pub fn selection_color(mut self, color: rune::Color) -> Self {
            self.surface.selection_color = Some(color);
            self
        }

        /// Overrides active/inactive selection styling.
        pub fn selection_style(mut self, style: rune::SelectionStyle) -> Self {
            self.surface.selection_style = Some(style);
            self
        }

        /// Sets collapsible 0-based logical line ranges concealed via
        /// [`El::conceal`](rune::El::conceal) without mutating the underlying text.
        pub fn folds(mut self, folds: &[crate::code_editor::FoldRange]) -> Self {
            self.surface.folds = folds.to_vec();
            self
        }

        /// Appends a single collapsible 0-based [`FoldRange`](crate::code_editor::FoldRange).
        pub fn fold(mut self, fold: crate::code_editor::FoldRange) -> Self {
            self.surface.folds.push(fold);
            self
        }

        /// Invoked with the 0-based source `start_line` when a gutter fold disclosure button is
        /// pressed.
        pub fn on_fold_toggle<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut rune::Tx) + 'static) -> Self {
            self.surface.on_fold_toggle = Some(crate::code_editor::fold::erase_fold_toggle(f));
            self
        }

        /// Customizes accessible labels for gutter fold disclosure buttons.
        ///
        /// Returning `None` or a blank string falls back to [`rune::labels::label`]
        /// ([`rune::Label::ExpandFold`] / [`rune::Label::CollapseFold`]) and then English
        /// (`"Expand fold at line {line}"` / `"Collapse fold at line {line}"`).
        pub fn fold_labels(
            mut self,
            f: impl Fn(crate::code_editor::FoldLabel) -> Option<String> + 'static,
        ) -> Self {
            self.surface.fold_labels = Some(std::rc::Rc::new(f));
            self
        }

        /// Sets domain-neutral [`GutterMarker`](crate::code_editor::GutterMarker)s rendered in
        /// leading gutter lanes (`[marker lanes][line numbers][fold lane]`).
        pub fn markers(
            mut self,
            markers: impl IntoIterator<Item = crate::code_editor::GutterMarker>,
        ) -> Self {
            self.surface.markers = markers.into_iter().collect();
            self
        }

        /// Reserves at least `lanes` marker slots (`MARKER_LANE_WIDTH` each) when no explicit
        /// `gutter_width` is set, keeping width stable across virtualized chunks.
        pub fn gutter_marker_lanes(mut self, lanes: usize) -> Self {
            self.surface.gutter_marker_lanes = lanes;
            self
        }

        /// Invoked when an interactive [`GutterMarker`](crate::code_editor::GutterMarker) is
        /// activated; without it, markers render as non-focusable labeled images.
        pub fn on_marker_press<S: 'static>(
            mut self,
            f: impl Fn(&mut S, crate::code_editor::MarkerEvent, &mut rune::Tx) + 'static,
        ) -> Self {
            self.surface.on_marker_press = Some(crate::code_editor::gutter::erase_marker_press(f));
            self
        }

        /// Intercepts primary pointer gestures on the gutter (`Down`, deduplicated `Move`, `Up`,
        /// and `Cancel`).
        ///
        /// Return `true` on [`GutterPhase::Down`](crate::code_editor::GutterPhase::Down) to claim
        /// the gesture and suppress [`CodeEditor`](crate::code_editor::CodeEditor)'s built-in
        /// gutter line selection and focus changes for the entire gesture; return `false` to fall
        /// through.
        pub fn on_gutter_press<S: 'static>(
            mut self,
            f: impl Fn(&mut S, crate::code_editor::GutterEvent, &mut rune::Tx) -> bool + 'static,
        ) -> Self {
            self.surface.on_gutter_press = Some(crate::code_editor::gutter::erase_gutter_press(f));
            self
        }

        /// Called when the pointer moves onto a different authored UTF-8 source byte offset in the
        /// code text (`Some(byte)`), or with `None` when over blank space, the gutter, fold
        /// buttons, padding, or outside the text.
        pub fn on_hover_offset<S: 'static>(
            mut self,
            f: impl Fn(&mut S, Option<usize>, &mut rune::Tx) + 'static,
        ) -> Self {
            self.surface.on_hover_offset = Some(rune::HoverOffsetHandler::new(f));
            self
        }

        /// Attaches a [`CodeLayoutHandle`](crate::code_editor::CodeLayoutHandle) that receives the
        /// latest settled [`CodeLayoutSnapshot`](crate::code_editor::CodeLayoutSnapshot) and
        /// internal scroll viewport offset for source-position anchor reads and restoration.
        pub fn layout_handle(mut self, handle: &crate::code_editor::CodeLayoutHandle) -> Self {
            self.surface.layout_handle = Some(handle.clone());
            self
        }
    };
}
pub(crate) use impl_code_surface_builders;
