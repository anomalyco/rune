//! Borrowed read-only ANSI log view ([`AnsiLogView`]) and shared view configuration
//! ([`AnsiViewOpts`]).

use rune::{Color, El, SelectionStyle, TextHighlight, TextStyle, col, row};

use super::palette::{AnsiPalette, resolve_bold_weight};
use super::row::{
    DEFAULT_PAD_X, DEFAULT_PAD_Y, LogScrollBar, RowLook, build_static_gutter, build_styled_text, compute_gutter_width,
    finish_root, resolve_bar_style, wrap_static_scroll,
};
use super::virtual_view::format_row_key_stack;
use super::{AnsiLog, find_in_line};
use crate::search::Fold;
use crate::{FindHighlightColors, Kit, ScrollBar, ScrollBarStyle};

/// Shared presentation, wrapping, search, gutter, and scroll configuration for [`AnsiLogView`] and
/// [`LogView`](super::LogView).
pub(super) struct AnsiViewOpts {
    pub(super) style: Option<TextStyle>,
    pub(super) bold_weight: Option<f32>,
    pub(super) span_budget: Option<usize>,
    pub(super) palette: Option<AnsiPalette>,
    pub(super) wrap: bool,
    pub(super) wrap_anywhere: bool,
    pub(super) selectable: bool,
    pub(super) selection_color: Option<Color>,
    pub(super) selection_style: Option<SelectionStyle>,
    pub(super) line_numbers: bool,
    pub(super) first_line: Option<u64>,
    pub(super) gutter_digits: Option<usize>,
    pub(super) gutter_width: Option<f32>,
    pub(super) search_query: Option<String>,
    pub(super) search_case_sensitive: bool,
    pub(super) highlight_colors: Option<FindHighlightColors>,
    pub(super) stick_bottom: bool,
    pub(super) scroll_bar: LogScrollBar,
    pub(super) plain: bool,
    pub(super) pad_x: f32,
    pub(super) pad_y: f32,
    pub(super) width: Option<f32>,
    pub(super) height: Option<f32>,
    pub(super) max_height: Option<f32>,
    pub(super) rows: Option<usize>,
    pub(super) label: Option<String>,
    pub(super) description: Option<String>,
}

impl Default for AnsiViewOpts {
    fn default() -> Self {
        Self {
            style: None,
            bold_weight: None,
            span_budget: None,
            palette: None,
            wrap: false,
            wrap_anywhere: false,
            selectable: true,
            selection_color: None,
            selection_style: None,
            line_numbers: false,
            first_line: None,
            gutter_digits: None,
            gutter_width: None,
            search_query: None,
            search_case_sensitive: false,
            highlight_colors: None,
            stick_bottom: false,
            scroll_bar: LogScrollBar::None,
            plain: false,
            pad_x: DEFAULT_PAD_X,
            pad_y: DEFAULT_PAD_Y,
            width: None,
            height: None,
            max_height: None,
            rows: None,
            label: None,
            description: None,
        }
    }
}

/// Resolved visual tokens derived from [`AnsiViewOpts`], [`AnsiLog`], and [`Kit`].
pub(super) struct ResolvedAnsiView {
    pub(super) style: TextStyle,
    pub(super) line_px: f32,
    pub(super) bold_weight: f32,
    pub(super) palette: AnsiPalette,
    pub(super) sel_color: Color,
    pub(super) hl_colors: FindHighlightColors,
    pub(super) bar_style: Option<ScrollBarStyle>,
    pub(super) gutter_w: f32,
}

impl AnsiViewOpts {
    pub(super) fn resolve(&self, log: &AnsiLog, k: &Kit) -> ResolvedAnsiView {
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let bold_weight = resolve_bold_weight(self.bold_weight, style.weight);
        let palette = self.palette.unwrap_or_else(|| AnsiPalette::from_kit(k));
        let sel_color = self.selection_color.unwrap_or_else(|| k.selection());
        let hl_colors = self.highlight_colors.unwrap_or_else(|| k.find_highlight_colors());
        let bar_style = resolve_bar_style(self.scroll_bar, k);
        let gutter_w = if self.line_numbers {
            compute_gutter_width(log, style, self.first_line, self.gutter_digits, self.gutter_width)
        } else {
            0.0
        };
        ResolvedAnsiView { style, line_px, bold_weight, palette, sel_color, hl_colors, bar_style, gutter_w }
    }

    pub(super) fn into_row_look(
        &mut self,
        k: &Kit,
        r: &ResolvedAnsiView,
        active_match_at: Option<(usize, usize)>,
    ) -> RowLook {
        RowLook::new(
            k,
            r.style,
            r.bold_weight,
            self.span_budget,
            r.palette,
            self.wrap,
            self.wrap_anywhere,
            self.selectable,
            r.sel_color,
            self.selection_style,
            self.line_numbers,
            self.first_line,
            r.gutter_w,
            self.pad_x,
            self.search_query.take(),
            self.search_case_sensitive,
            active_match_at,
            r.hl_colors,
        )
    }

    pub(super) fn finish_root(self, content: El, k: &Kit, flex_grow: bool) -> El {
        self.finish_root_clipped(content, k, flex_grow, true)
    }

    pub(super) fn finish_root_clipped(self, content: El, k: &Kit, flex_grow: bool, clip_rounded: bool) -> El {
        finish_root(content, k, self.plain, self.width, self.label, self.description, flex_grow, clip_rounded)
    }
}

/// Generates the 26 shared builder methods on [`AnsiLogView`] and [`LogView`](super::LogView).
macro_rules! impl_ansi_view_builders {
    () => {
        /// Overrides the monospace [`TextStyle`](rune::TextStyle) (defaults to `kit.ty.mono`).
        pub fn style(mut self, style: rune::TextStyle) -> Self {
            self.opts.style = Some(style);
            self
        }

        /// Overrides the font weight used for `SGR 1` bold runs (`100.0..=900.0`, honored directly
        /// even below `600.0`; non-finite values are ignored). Defaults to `600.0.max(style.weight)`.
        pub fn bold_weight(mut self, weight: f32) -> Self {
            if weight.is_finite() {
                self.opts.bold_weight = Some(weight.clamp(100.0, 900.0));
            }
            self
        }

        /// Overrides the [`AnsiPalette`](super::AnsiPalette) (defaults to
        /// [`AnsiPalette::from_kit`](super::AnsiPalette::from_kit)).
        pub fn palette(mut self, palette: super::palette::AnsiPalette) -> Self {
            self.opts.palette = Some(palette);
            self
        }

        /// Enables or disables soft line wrapping (`false` by default; unwrapped logs scroll
        /// horizontally).
        pub fn wrap(mut self, on: bool) -> Self {
            self.opts.wrap = on;
            self
        }

        /// Enables soft wrapping that may break inside long unbroken tokens (hashes, URLs, paths).
        pub fn wrap_anywhere(mut self, on: bool) -> Self {
            self.opts.wrap = on || self.opts.wrap;
            self.opts.wrap_anywhere = on;
            self
        }

        /// Enables or disables native text selection and clipboard copy (`true` by default).
        pub fn selectable(mut self, on: bool) -> Self {
            self.opts.selectable = on;
            self
        }

        /// Overrides the selection highlight colour (defaults to `kit.selection()`).
        pub fn selection_color(mut self, color: rune::Color) -> Self {
            self.opts.selection_color = Some(color);
            self
        }

        /// Sets an active/inactive [`SelectionStyle`](rune::SelectionStyle).
        pub fn selection_style(mut self, style: rune::SelectionStyle) -> Self {
            self.opts.selection_style = Some(style);
            self
        }

        /// Shows or hides the non-selectable line-number gutter (`false` by default).
        pub fn line_numbers(mut self, on: bool) -> Self {
            self.opts.line_numbers = on;
            self
        }

        /// Overrides the displayed 1-based line number of the first retained line.
        ///
        /// When unset, each line displays its stream-absolute
        /// [`AnsiLine::line_number`](super::AnsiLine::line_number).
        pub fn first_line(mut self, line: u64) -> Self {
            self.opts.first_line = Some(line.max(1));
            self
        }

        /// Minimum digit width reserved for the line-number gutter (at least 2).
        pub fn gutter_digits(mut self, digits: usize) -> Self {
            self.opts.gutter_digits = Some(digits.max(1));
            self
        }

        /// Explicit line-number gutter width in points.
        pub fn gutter_width(mut self, width: f32) -> Self {
            if width.is_finite() && width > 0.0 {
                self.opts.gutter_width = Some(width);
            }
            self
        }

        /// Highlights non-overlapping matches of `query` using
        /// [`FindHighlightColors`](crate::FindHighlightColors).
        pub fn search_query(mut self, query: impl Into<String>) -> Self {
            let q = query.into();
            self.opts.search_query = (!q.is_empty()).then_some(q);
            self
        }

        /// Controls case sensitivity for [`Self::search_query`] (`false` = Unicode folded via
        /// [`crate::search::Fold`]).
        pub fn search_case_sensitive(mut self, on: bool) -> Self {
            self.opts.search_case_sensitive = on;
            self
        }

        /// Overrides the [`FindHighlightColors`](crate::FindHighlightColors) used for
        /// [`Self::search_query`].
        pub fn highlight_colors(mut self, colors: crate::FindHighlightColors) -> Self {
            self.opts.highlight_colors = Some(colors);
            self
        }

        /// Pins vertical scroll to the bottom as lines append (`false` by default).
        pub fn stick_bottom(mut self, on: bool) -> Self {
            self.opts.stick_bottom = on;
            self
        }

        /// Attaches kit-styled overlay scroll bars.
        pub fn scroll_bar(mut self) -> Self {
            self.opts.scroll_bar = super::row::LogScrollBar::Kit;
            self
        }

        /// Attaches custom-styled overlay scroll bars.
        pub fn scroll_bar_styled(mut self, style: crate::ScrollBarStyle) -> Self {
            self.opts.scroll_bar = super::row::LogScrollBar::Styled(style);
            self
        }

        /// Omits the outer framed card border, corner radius, and background fill.
        pub fn plain(mut self) -> Self {
            self.opts.plain = true;
            self
        }

        /// Horizontal inner padding in points (default `10.0`).
        pub fn pad_x(mut self, pad: f32) -> Self {
            if pad.is_finite() {
                self.opts.pad_x = pad.max(0.0);
            }
            self
        }

        /// Vertical inner padding in points (default `8.0`).
        pub fn pad_y(mut self, pad: f32) -> Self {
            if pad.is_finite() {
                self.opts.pad_y = pad.max(0.0);
            }
            self
        }

        /// Explicit outer width in points.
        pub fn width(mut self, width: f32) -> Self {
            if width.is_finite() && width > 0.0 {
                self.opts.width = Some(width);
            }
            self
        }

        /// Explicit outer height in points (enables vertical scrolling).
        pub fn height(mut self, height: f32) -> Self {
            if height.is_finite() && height > 0.0 {
                self.opts.height = Some(height);
            }
            self
        }

        /// Maximum outer height in points before vertical scrolling begins.
        pub fn max_height(mut self, max_height: f32) -> Self {
            if max_height.is_finite() && max_height > 0.0 {
                self.opts.max_height = Some(max_height);
            }
            self
        }

        /// Minimum visible row count used when sizing height.
        pub fn rows(mut self, rows: usize) -> Self {
            self.opts.rows = Some(rows.max(1));
            self
        }

        /// Accessible label for the `log` container.
        pub fn label(mut self, label: impl Into<String>) -> Self {
            self.opts.label = Some(label.into());
            self
        }

        /// Accessible description for the `log` container.
        pub fn description(mut self, description: impl Into<String>) -> Self {
            self.opts.description = Some(description.into());
            self
        }
    };
}
pub(super) use impl_ansi_view_builders;

/// Read-only, selectable ANSI log view borrowing an [`AnsiLog`].
///
/// Renders via `rune::rich(...).selectable(true).by_line()` (or plain `rune::text(...)` when no
/// spans are present), preserving Rune's deferred shaping on plain lines. Copying selected text
/// yields clean decoded text without raw ANSI escape sequences or line numbers.
///
/// For very large or continuously streaming logs (thousands of lines), prefer
/// [`LogView`](super::LogView), which mounts only visible rows via [`El::virtual_rows`].
///
/// Defaults:
/// - Native text selection enabled ([`Self::selectable`]).
/// - Deferred per-line layout enabled ([`Self::by_line`]).
/// - Line-number gutter off ([`Self::line_numbers`]).
/// - Unwrapped lines with horizontal scrolling ([`Self::wrap`] defaults to `false`).
pub struct AnsiLogView<'a> {
    log: &'a AnsiLog,
    opts: AnsiViewOpts,
    by_line: bool,
    internal_scroll: bool,
    text_highlights: Vec<TextHighlight>,
    active_match: Option<usize>,
}

impl<'a> AnsiLogView<'a> {
    /// Creates a selectable ANSI log view borrowing `log`.
    pub fn new(log: &'a AnsiLog) -> Self {
        Self {
            log,
            opts: AnsiViewOpts::default(),
            by_line: true,
            internal_scroll: true,
            text_highlights: Vec::new(),
            active_match: None,
        }
    }

    impl_ansi_view_builders!();

    /// Enables or disables [`El::by_line`] deferred paragraph shaping (`true` by default).
    pub fn by_line(mut self, on: bool) -> Self {
        self.by_line = on;
        self
    }

    /// Caps the total resolved style and decoration entries (`spans + strikes + overlines +
    /// double_underlines`) emitted across the entire view (both single-block and wrapped
    /// line-numbered paths), preserving 100% of decoded plain text once the budget is exhausted
    /// (`None` = unlimited).
    pub fn span_budget(mut self, budget: usize) -> Self {
        self.opts.span_budget = Some(budget);
        self
    }

    /// Controls whether the view wraps content in internal vertical/horizontal scroll containers
    /// and outer rounded clipping (`true` by default, matching [`crate::CodeView`]).
    ///
    /// Pass `false` when embedding inside an outer scroll container or virtual list so scrolling
    /// is not nested.
    pub fn internal_scroll(mut self, on: bool) -> Self {
        self.internal_scroll = on;
        self
    }

    /// Appends caller-supplied paint-only [`TextHighlight`]s (byte ranges over `log.plain_text()`).
    pub fn text_highlights(mut self, highlights: impl IntoIterator<Item = TextHighlight>) -> Self {
        self.text_highlights.extend(highlights);
        self
    }

    /// Marks the 0-based match index from [`Self::search_query`] with the active match paint.
    pub fn active_match(mut self, index: Option<usize>) -> Self {
        self.active_match = index;
        self
    }

    /// Builds the view [`El`] using semantic tokens from `k`.
    pub fn build(mut self, k: &Kit) -> El {
        let r = self.opts.resolve(self.log, k);

        let min_inner = match self.opts.height {
            Some(h) => (h - 2.0 * self.opts.pad_y).max(r.line_px),
            None => match self.opts.max_height {
                Some(h) => self.opts.rows.map_or(r.line_px, |rows| {
                    (rows as f32 * r.line_px).min((h - 2.0 * self.opts.pad_y).max(r.line_px))
                }),
                None => self.opts.rows.map_or(r.line_px, |rows| rows as f32 * r.line_px),
            },
        };

        let body = if self.opts.line_numbers && self.opts.wrap {
            // Render per-line rows inside one selection_group so wrapped lines align with numbers.
            let active_at = self.opts.search_query.as_deref().and_then(|q| {
                let target = self.active_match?;
                self.log.find_matches(q, self.opts.search_case_sensitive).get(target).map(|m| (m.line, m.range.start))
            });
            let look = self.opts.into_row_look(k, &r, active_at);
            let mut stack = col()
                .key("rows")
                .w_full()
                .min_h(min_inner + 2.0 * self.opts.pad_y)
                .py(self.opts.pad_y)
                .selection_group(self.opts.selectable);
            let mut remaining = self.opts.span_budget;
            let mut key_buf = [0u8; 22];
            for (i, line) in self.log.lines().enumerate() {
                let row_key = format_row_key_stack(line.seq(), &mut key_buf);
                stack = stack.child(look.build_row_with_budget(line, i, Vec::new(), &mut remaining).key(row_key));
            }
            stack
        } else {
            let (decoded, resolved) = self.log.resolve_with_options(&r.palette, r.bold_weight, self.opts.span_budget);
            let mut highlights = self.text_highlights;
            if let Some(query) = self.opts.search_query.as_deref()
                && !query.is_empty()
            {
                let fold = Fold::default();
                for (match_idx, range) in
                    find_in_line(&decoded, query, self.opts.search_case_sensitive, fold).into_iter().enumerate()
                {
                    highlights.push(r.hl_colors.highlight(range, self.active_match == Some(match_idx)));
                }
            }

            let mut log_el = build_styled_text(decoded, resolved)
                .key("content")
                .font(r.style)
                .color(r.palette.default_fg)
                .w_full()
                .min_h(min_inner);
            if self.opts.selectable {
                log_el = log_el.selectable(true).selection_color(r.sel_color);
                if let Some(sel) = self.opts.selection_style {
                    log_el = log_el.selection_style(sel);
                }
            }
            if self.opts.wrap {
                log_el = if self.opts.wrap_anywhere {
                    log_el.wrap_anywhere().wrap_greedy()
                } else {
                    log_el.wrap().wrap_greedy()
                };
            } else {
                log_el = log_el.nowrap();
            }
            if self.by_line {
                log_el = log_el.by_line();
            }
            if !highlights.is_empty() {
                log_el = log_el.text_highlights(highlights);
            }

            let mut pane = col().key("pane").py(self.opts.pad_y).px(self.opts.pad_x);
            if !self.opts.wrap && self.internal_scroll {
                pane = pane.w_full();
            }
            pane = pane.child(log_el);

            let slot = if self.opts.wrap {
                pane.grow(1.0).shrink().min_w(0.0)
            } else if !self.internal_scroll {
                pane.grow(1.0).shrink_by(0.0)
            } else {
                let x_vp = col().key("scroll-x").grow(1.0).shrink().min_w(0.0).scroll_x().child(pane);
                match r.bar_style {
                    Some(s) => ScrollBar::scroll_bar_styled(x_vp, s.horizontal()),
                    None => x_vp,
                }
            };

            if self.opts.line_numbers {
                let gutter = build_static_gutter(
                    k,
                    self.log,
                    self.opts.first_line,
                    r.gutter_w,
                    r.style,
                    self.opts.pad_y,
                    min_inner,
                );
                row().key("body").w_full().items_stretch().child(gutter).child(slot)
            } else {
                row().key("body").w_full().items_stretch().child(slot)
            }
        };

        let content = if self.internal_scroll {
            wrap_static_scroll(
                body,
                self.opts.height,
                self.opts.max_height,
                min_inner,
                r.line_px,
                self.opts.pad_y,
                self.opts.stick_bottom,
                r.bar_style,
            )
        } else {
            body.min_h(min_inner + 2.0 * self.opts.pad_y)
        };

        self.opts.finish_root_clipped(content, k, false, self.internal_scroll)
    }
}
