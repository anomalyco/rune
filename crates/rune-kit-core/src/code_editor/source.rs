//! Read-only `&str` source view built on selectable [`text`] / [`rich`] elements and sharing
//! [`CodeEditor`](super::CodeEditor)'s line-number gutter and cached syntax highlighting.

use std::borrow::Cow;
use std::panic::Location;

use rune::{Direction, El, col, rich, text};

use super::anchor::{CodeLayoutOptions, CodeLayoutSnapshot};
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
    source: &'a str,
    surface: CodeSurfaceOpts,
    language: Option<String>,
    highlighter: Option<HighlightSource>,
    highlight_key: Option<u64>,
    gutter_width: Option<f32>,
    wrap: bool,
    wrap_anywhere: bool,
    line_starts: Option<&'a [usize]>,
    active_line: Option<usize>,
    selectable: bool,
    by_line: bool,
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
        let line_count = if has_plan || need_meta {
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
        let resolved_starts = (fold_map.has_collapsed() || self.surface.layout_handle.is_some() || project_line_fills_on)
            .then(|| resolve_line_starts(self.source, line_starts));
        let byte_map = fold_map
            .has_collapsed()
            .then(|| fold_map.byte_map_with_starts(self.source, resolved_starts.as_deref().unwrap_or(&[])));

        let gutter_slot = (self.wrap && explicit_wrap_width.is_none()).then(gutter_caches_slot);
        let site_key = gutter_slot
            .as_ref()
            .map_or(call_site_key, |slot| slot.borrow_mut().claim_site_key(call_site_key, call_site_key));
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
            let display_text =
                byte_map.as_ref().map_or(Cow::Borrowed(self.source), |bm| bm.display_text(self.source));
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
                    wrap_width: resolved_wrap_width,
                    wrap_pending,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                    format_numbers: self.surface.line_numbers,
                },
                has_folds.then_some(&fold_map),
                byte_map.as_ref(),
            )
        } else {
            GutterPlan::default()
        };

        let row_fills = if project_line_fills_on {
            project_line_fills(&line_fills, resolved_starts.as_deref().unwrap_or(&[]), self.source.len(), &plan)
        } else {
            Vec::new()
        };

        let spans = self.surface.take_merged_shared_spans(
            k,
            self.highlighter.as_ref(),
            self.highlight_key,
            self.language.as_deref(),
            self.source,
        );
        let min_inner = self.surface.min_inner(line_px, pad_y);

        let mut code = spans.apply_to_el(text(self.source));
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
            code.wrap_anywhere().wrap_greedy()
        } else {
            code.wrap().wrap_greedy()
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
        if let Some(bm) = &byte_map
            && !bm.is_empty()
        {
            code = code.conceal(bm.concealed_ranges());
        }
        if let Some(handler) = self.surface.on_hover_offset.take() {
            code = code.on_hover_offset_handler(handler);
        }

        if let Some(handle) = &self.surface.layout_handle {
            let starts = resolved_starts.unwrap_or_else(|| resolve_line_starts(self.source, line_starts));
            let snapshot = CodeLayoutSnapshot::build_with_folds_inner(
                self.source,
                starts,
                fold_map,
                byte_map,
                CodeLayoutOptions {
                    style,
                    first_line: self.surface.first_line,
                    pad_y,
                    wrap_width: resolved_wrap_width,
                    wrap_anywhere: self.wrap_anywhere,
                    line_starts,
                },
                !wrap_pending,
            );
            let settled = wrap_confirmed
                || (explicit_wrap_width.is_some()
                    && handle.text_rect().is_some_and(|r| r[2].is_finite() && r[2] > 0.0));
            handle.publish_snapshot(snapshot, settled);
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
                stretch_body: true,
                editor_select: None,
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
