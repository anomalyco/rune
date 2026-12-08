//! Borrowed read-only ANSI log view ([`AnsiLogView`]).

use rune::{Color, El, SelectionStyle, TextHighlight, TextStyle, col, row};

use super::palette::{AnsiPalette, DEFAULT_BOLD_WEIGHT};
use super::row::{
    DEFAULT_PAD_X, DEFAULT_PAD_Y, LogScrollBar, RowLook, build_static_gutter, build_styled_text,
    compute_gutter_width, finish_root, resolve_bar_style, wrap_static_scroll,
};
use super::{AnsiLog, find_in_line, format_row_key};
use crate::search::Fold;
use crate::{FindHighlightColors, Kit, ScrollBar, ScrollBarStyle};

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
    style: Option<TextStyle>,
    palette: Option<AnsiPalette>,
    wrap: bool,
    wrap_anywhere: bool,
    by_line: bool,
    selectable: bool,
    selection_color: Option<Color>,
    selection_style: Option<SelectionStyle>,
    line_numbers: bool,
    first_line: Option<u64>,
    gutter_digits: Option<usize>,
    gutter_width: Option<f32>,
    text_highlights: Vec<TextHighlight>,
    search_query: Option<String>,
    search_case_sensitive: bool,
    active_match: Option<usize>,
    highlight_colors: Option<FindHighlightColors>,
    stick_bottom: bool,
    scroll_bar: LogScrollBar,
    plain: bool,
    pad_x: f32,
    pad_y: f32,
    width: Option<f32>,
    height: Option<f32>,
    max_height: Option<f32>,
    rows: Option<usize>,
    label: Option<String>,
    description: Option<String>,
}

impl<'a> AnsiLogView<'a> {
    /// Creates a selectable ANSI log view borrowing `log`.
    pub fn new(log: &'a AnsiLog) -> Self {
        Self {
            log,
            style: None,
            palette: None,
            wrap: false,
            wrap_anywhere: false,
            by_line: true,
            selectable: true,
            selection_color: None,
            selection_style: None,
            line_numbers: false,
            first_line: None,
            gutter_digits: None,
            gutter_width: None,
            text_highlights: Vec::new(),
            search_query: None,
            search_case_sensitive: false,
            active_match: None,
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

    /// Overrides the monospace [`TextStyle`] (defaults to `kit.ty.mono`).
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Overrides the [`AnsiPalette`] (defaults to [`AnsiPalette::from_kit`]).
    pub fn palette(mut self, palette: AnsiPalette) -> Self {
        self.palette = Some(palette);
        self
    }

    /// Enables or disables soft line wrapping (`false` by default; unwrapped logs scroll horizontally).
    pub fn wrap(mut self, on: bool) -> Self {
        self.wrap = on;
        self
    }

    /// Enables soft wrapping that may break inside long unbroken tokens (hashes, URLs, paths).
    pub fn wrap_anywhere(mut self, on: bool) -> Self {
        self.wrap = on || self.wrap;
        self.wrap_anywhere = on;
        self
    }

    /// Enables or disables [`El::by_line`] deferred paragraph shaping (`true` by default).
    pub fn by_line(mut self, on: bool) -> Self {
        self.by_line = on;
        self
    }

    /// Enables or disables native text selection and clipboard copy (`true` by default).
    pub fn selectable(mut self, on: bool) -> Self {
        self.selectable = on;
        self
    }

    /// Overrides the selection highlight colour (defaults to `kit.selection()`).
    pub fn selection_color(mut self, color: Color) -> Self {
        self.selection_color = Some(color);
        self
    }

    /// Sets an active/inactive [`SelectionStyle`].
    pub fn selection_style(mut self, style: SelectionStyle) -> Self {
        self.selection_style = Some(style);
        self
    }

    /// Shows or hides the non-selectable line-number gutter (`false` by default).
    pub fn line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    /// Overrides the displayed 1-based line number of the first retained line.
    ///
    /// When unset, each line displays its stream-absolute [`AnsiLine::line_number`](super::AnsiLine::line_number).
    pub fn first_line(mut self, line: u64) -> Self {
        self.first_line = Some(line.max(1));
        self
    }

    /// Minimum digit width reserved for the line-number gutter (at least 2).
    pub fn gutter_digits(mut self, digits: usize) -> Self {
        self.gutter_digits = Some(digits.max(1));
        self
    }

    /// Explicit line-number gutter width in points.
    pub fn gutter_width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.gutter_width = Some(width);
        }
        self
    }

    /// Appends caller-supplied paint-only [`TextHighlight`]s (byte ranges over `log.plain_text()`).
    pub fn text_highlights(mut self, highlights: impl IntoIterator<Item = TextHighlight>) -> Self {
        self.text_highlights.extend(highlights);
        self
    }

    /// Highlights non-overlapping matches of `query` using [`FindHighlightColors`].
    pub fn search_query(mut self, query: impl Into<String>) -> Self {
        let q = query.into();
        self.search_query = (!q.is_empty()).then_some(q);
        self
    }

    /// Controls case sensitivity for [`Self::search_query`] (`false` = Unicode folded via
    /// [`crate::search::Fold`]).
    pub fn search_case_sensitive(mut self, on: bool) -> Self {
        self.search_case_sensitive = on;
        self
    }

    /// Marks the 0-based match index from [`Self::search_query`] with the active match paint.
    pub fn active_match(mut self, index: Option<usize>) -> Self {
        self.active_match = index;
        self
    }

    /// Overrides the [`FindHighlightColors`] used for [`Self::search_query`].
    pub fn highlight_colors(mut self, colors: FindHighlightColors) -> Self {
        self.highlight_colors = Some(colors);
        self
    }

    /// Pins vertical scroll to the bottom as lines append (`false` by default; creates a vertical
    /// scroll viewport when constrained by height, `max_height`, or `rows`).
    pub fn stick_bottom(mut self, on: bool) -> Self {
        self.stick_bottom = on;
        self
    }

    /// Attaches kit-styled overlay scroll bars.
    pub fn scroll_bar(mut self) -> Self {
        self.scroll_bar = LogScrollBar::Kit;
        self
    }

    /// Attaches custom-styled overlay scroll bars.
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.scroll_bar = LogScrollBar::Styled(style);
        self
    }

    /// Omits the outer framed card border, corner radius, and background fill.
    pub fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Horizontal inner padding in points (default `10.0`).
    pub fn pad_x(mut self, pad: f32) -> Self {
        if pad.is_finite() {
            self.pad_x = pad.max(0.0);
        }
        self
    }

    /// Vertical inner padding in points (default `8.0`).
    pub fn pad_y(mut self, pad: f32) -> Self {
        if pad.is_finite() {
            self.pad_y = pad.max(0.0);
        }
        self
    }

    /// Explicit outer width in points.
    pub fn width(mut self, width: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.width = Some(width);
        }
        self
    }

    /// Explicit outer height in points (enables vertical scrolling).
    pub fn height(mut self, height: f32) -> Self {
        if height.is_finite() && height > 0.0 {
            self.height = Some(height);
        }
        self
    }

    /// Maximum outer height in points before vertical scrolling begins.
    pub fn max_height(mut self, max_height: f32) -> Self {
        if max_height.is_finite() && max_height > 0.0 {
            self.max_height = Some(max_height);
        }
        self
    }

    /// Minimum visible row count used when sizing height.
    pub fn rows(mut self, rows: usize) -> Self {
        self.rows = Some(rows.max(1));
        self
    }

    /// Accessible label for the `log` container.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Accessible description for the `log` container.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Builds the view [`El`] using semantic tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let bold_weight = DEFAULT_BOLD_WEIGHT.max(style.weight);
        let palette = self.palette.unwrap_or_else(|| AnsiPalette::from_kit(k));
        let sel_color = self.selection_color.unwrap_or_else(|| k.selection());
        let hl_colors = self.highlight_colors.unwrap_or_else(|| k.find_highlight_colors());
        let bar_style = resolve_bar_style(self.scroll_bar, k);

        let min_inner = match self.height {
            Some(h) => (h - 2.0 * self.pad_y).max(line_px),
            None => match self.max_height {
                Some(h) => {
                    self.rows.map_or(line_px, |r| (r as f32 * line_px).min((h - 2.0 * self.pad_y).max(line_px)))
                }
                None => self.rows.map_or(line_px, |r| r as f32 * line_px),
            },
        };

        let gutter_w = if self.line_numbers {
            compute_gutter_width(self.log, style, self.first_line, self.gutter_digits, self.gutter_width)
        } else {
            0.0
        };

        let body = if self.line_numbers && self.wrap {
            // Render per-line rows inside one selection_group so wrapped lines align with numbers.
            let active_at = self.search_query.as_deref().and_then(|q| {
                let target = self.active_match?;
                self.log.find_matches(q, self.search_case_sensitive).get(target).map(|m| (m.line, m.range.start))
            });
            let look = RowLook::new(
                k,
                style,
                palette,
                true,
                self.wrap_anywhere,
                self.selectable,
                sel_color,
                self.selection_style,
                true,
                self.first_line,
                gutter_w,
                self.pad_x,
                self.search_query,
                self.search_case_sensitive,
                active_at,
                hl_colors,
            );
            let mut stack = col()
                .key("rows")
                .w_full()
                .min_h(min_inner + 2.0 * self.pad_y)
                .py(self.pad_y)
                .selection_group(self.selectable);
            for (i, line) in self.log.lines().enumerate() {
                stack = stack.child(look.build_row(line, i, Vec::new()).key(format_row_key(line.seq())));
            }
            stack
        } else {
            let (decoded, resolved) = self.log.resolve_with_bold(&palette, bold_weight);
            let mut highlights = self.text_highlights;
            if let Some(query) = self.search_query.as_deref()
                && !query.is_empty()
            {
                let fold = Fold::default();
                for (match_idx, range) in find_in_line(&decoded, query, self.search_case_sensitive, fold)
                    .into_iter()
                    .enumerate()
                {
                    highlights.push(hl_colors.highlight(range, self.active_match == Some(match_idx)));
                }
            }

            let mut log_el = build_styled_text(decoded, resolved)
                .key("content")
                .font(style)
                .color(palette.default_fg)
                .w_full()
                .min_h(min_inner);
            if self.selectable {
                log_el = log_el.selectable(true).selection_color(sel_color);
                if let Some(sel) = self.selection_style {
                    log_el = log_el.selection_style(sel);
                }
            }
            if self.wrap {
                log_el = if self.wrap_anywhere {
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

            let mut pane = col().key("pane").py(self.pad_y).px(self.pad_x);
            if !self.wrap {
                pane = pane.w_full();
            }
            pane = pane.child(log_el);

            let slot = if self.wrap {
                pane.grow(1.0).shrink().min_w(0.0)
            } else {
                let x_vp = col().key("scroll-x").grow(1.0).shrink().min_w(0.0).scroll_x().child(pane);
                match bar_style {
                    Some(s) => ScrollBar::scroll_bar_styled(x_vp, s.horizontal()),
                    None => x_vp,
                }
            };

            if self.line_numbers {
                let gutter = build_static_gutter(k, self.log, self.first_line, gutter_w, style, self.pad_y, min_inner);
                row().key("body").w_full().items_stretch().child(gutter).child(slot)
            } else {
                row().key("body").w_full().items_stretch().child(slot)
            }
        };

        let content = wrap_static_scroll(
            body,
            self.height,
            self.max_height,
            min_inner,
            line_px,
            self.pad_y,
            self.stick_bottom,
            bar_style,
        );

        finish_root(content, k, self.plain, self.width, self.label, self.description, false)
    }
}