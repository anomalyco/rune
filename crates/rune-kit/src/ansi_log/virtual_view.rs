//! Virtualized streaming ANSI log view ([`LogView`]) backed by [`El::virtual_rows`].

use std::borrow::Cow;
use std::hash::Hash;
use std::rc::Rc;

use rune::{Color, El, GrowthSpec, ScrollSpec, SelectionStyle, TextHighlight, TextStyle, col, memo, row};

use super::palette::AnsiPalette;
use super::row::{
    DEFAULT_PAD_X, DEFAULT_PAD_Y, LogScrollBar, RowLook, compute_gutter_width, finish_root,
    resolve_bar_style,
};
use super::{AnsiLine, AnsiLog, format_row_key};
use crate::syntax::hash_of;
use crate::{FindHighlightColors, Kit, ScrollBar, ScrollBarStyle};

type LogGetter<S> = Rc<dyn Fn(&S) -> &AnsiLog>;
type LineHighlightsFn<S> = Rc<dyn Fn(&S, usize) -> Vec<TextHighlight>>;
type AtBottomFn<S> = Rc<dyn Fn(&mut S, bool)>;

/// Virtualized, selectable streaming ANSI log view backed by [`El::virtual_rows`].
///
/// Only rows in the visible viewport plus overscan are built and resolved, and each row is cached
/// via [`rune::memo`] keyed by its monotonic [`AnsiLine::seq`] and [`AnsiLine::revision`]. Pure
/// line appends ride Rune's `O(new_rows)` [`El::virtual_rows_append_only`] fast path while
/// ring-buffer evictions and [`AnsiLog::clear`] bump [`AnsiLog::structure_version`] for clean
/// rekeying without stale rows.
///
/// Multi-line selection across rows is enabled via [`El::selection_group`]; copying yields clean
/// decoded plain text without ANSI escape codes or line numbers.
///
/// ```
/// # use rune::{Cx, El};
/// # use rune_kit::{AnsiLog, Kit, LogView};
/// struct App { log: AnsiLog }
/// fn view(s: &App, _: &mut Cx<App>) -> El {
///     let k = Kit::neutral(true);
///     LogView::new(|s: &App| &s.log)
///         .stick_bottom(true)
///         .line_numbers(true)
///         .height(300.0)
///         .build(s, &k)
/// }
/// ```
pub struct LogView<S> {
    get: LogGetter<S>,
    style: Option<TextStyle>,
    palette: Option<AnsiPalette>,
    wrap: bool,
    wrap_anywhere: bool,
    selectable: bool,
    selection_color: Option<Color>,
    selection_style: Option<SelectionStyle>,
    line_numbers: bool,
    first_line: Option<u64>,
    gutter_digits: Option<usize>,
    gutter_width: Option<f32>,
    search_query: Option<String>,
    search_case_sensitive: bool,
    active_match_at: Option<(usize, usize)>,
    highlight_colors: Option<FindHighlightColors>,
    line_highlights: Option<LineHighlightsFn<S>>,
    highlights_version: Option<u64>,
    stick_bottom: bool,
    on_at_bottom: Option<AtBottomFn<S>>,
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

impl<S: 'static> LogView<S> {
    /// Creates a virtualized ANSI log view reading `&AnsiLog` from application state `S`.
    pub fn new(get: impl Fn(&S) -> &AnsiLog + 'static) -> Self {
        Self {
            get: Rc::new(get),
            style: None,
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
            active_match_at: None,
            highlight_colors: None,
            line_highlights: None,
            highlights_version: None,
            stick_bottom: false,
            on_at_bottom: None,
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

    /// Enables or disables soft line wrapping (`false` by default; unwrapped logs scroll both X and Y).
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

    /// Enables or disables cross-row native text selection and copy (`true` by default).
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
    /// When unset, each row displays its stream-absolute [`AnsiLine::line_number`], which stays
    /// accurate even as older lines evict from a bounded ring buffer.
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

    /// Highlights non-overlapping matches of `query` on each mounted row (`O(mounted_rows)`).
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

    /// Marks the active search match at `(retained_line_index, match_byte_start)` (matching
    /// [`AnsiMatch`](super::AnsiMatch)).
    pub fn active_match_at(mut self, target: Option<(usize, usize)>) -> Self {
        self.active_match_at = target;
        self
    }

    /// Overrides the [`FindHighlightColors`] used for [`Self::search_query`].
    pub fn highlight_colors(mut self, colors: FindHighlightColors) -> Self {
        self.highlight_colors = Some(colors);
        self
    }

    /// Supplies custom paint-only [`TextHighlight`]s for retained line index `i` (called only for
    /// mounted rows). Pair with [`Self::highlights_version`] to retain per-row [`rune::memo`] caching.
    pub fn line_highlights(mut self, f: impl Fn(&S, usize) -> Vec<TextHighlight> + 'static) -> Self {
        self.line_highlights = Some(Rc::new(f));
        self
    }

    /// Cache-busting version hash for [`Self::line_highlights`]; change whenever highlights change.
    pub fn highlights_version(mut self, version: impl Hash) -> Self {
        self.highlights_version = Some(hash_of(version));
        self
    }

    /// Enables or disables follow-tail (`ScrollSpec { stick_bottom }`, `false` by default).
    pub fn stick_bottom(mut self, on: bool) -> Self {
        self.stick_bottom = on;
        self
    }

    /// Notifies `f(state, at_bottom)` when the viewport enters or leaves the bottom edge.
    pub fn on_at_bottom(mut self, f: impl Fn(&mut S, bool) + 'static) -> Self {
        self.on_at_bottom = Some(Rc::new(f));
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

    /// Explicit outer height in points.
    pub fn height(mut self, height: f32) -> Self {
        if height.is_finite() && height > 0.0 {
            self.height = Some(height);
        }
        self
    }

    /// Maximum outer height in points.
    pub fn max_height(mut self, max_height: f32) -> Self {
        if max_height.is_finite() && max_height > 0.0 {
            self.max_height = Some(max_height);
        }
        self
    }

    /// Explicit visible height computed as `rows * line_height + 2 * pad_y` when `height` is unset.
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

    /// Builds the virtualized log view [`El`] reading metadata from `s` and tokens from `k`.
    pub fn build(self, s: &S, k: &Kit) -> El {
        let log = (self.get)(s);
        let count = log.line_count();
        let structure_version = log.structure_version();
        let style = self.style.unwrap_or(k.ty.mono);
        let line_px = style.line_px();
        let palette = self.palette.unwrap_or_else(|| AnsiPalette::from_kit(k));
        let sel_color = self.selection_color.unwrap_or_else(|| k.selection());
        let hl_colors = self.highlight_colors.unwrap_or_else(|| k.find_highlight_colors());
        let bar_style = resolve_bar_style(self.scroll_bar, k);
        let gutter_w = if self.line_numbers {
            compute_gutter_width(log, style, self.first_line, self.gutter_digits, self.gutter_width)
        } else {
            0.0
        };

        let look = Rc::new(RowLook::new(
            k,
            style,
            palette,
            self.wrap,
            self.wrap_anywhere,
            self.selectable,
            sel_color,
            self.selection_style,
            self.line_numbers,
            self.first_line,
            gutter_w,
            self.pad_x,
            self.search_query,
            self.search_case_sensitive,
            self.active_match_at,
            hl_colors,
        ));

        let key_get = self.get.clone();
        let row_get = self.get;
        let line_hl = self.line_highlights;
        let hl_ver = self.highlights_version;
        let row_look = look.clone();

        let list = col()
            .key("rows")
            .w_full()
            .py(self.pad_y)
            .selection_group(self.selectable)
            .growth(GrowthSpec::default())
            .virtual_rows(
                count,
                line_px,
                move |st: &S, i| {
                    let seq = key_get(st).line(i).map_or(i as u64, AnsiLine::seq);
                    Cow::Owned(format_row_key(seq))
                },
                move |st: &S, i| {
                    let Some(line) = row_get(st).line(i) else {
                        return row().w_full().min_h(row_look.line_px);
                    };
                    let active_col = row_look
                        .active_match_at
                        .and_then(|(row_idx, col_byte)| (row_idx == i).then_some(col_byte));
                    let display_idx = row_look.first_line.map(|_| i);
                    if let Some(hl_fn) = &line_hl {
                        if let Some(ver) = hl_ver {
                            let row_key = format_row_key(line.seq());
                            let memo_ver = (line.revision(), row_look.hash, active_col, display_idx, ver);
                            memo(row_key, memo_ver, || row_look.build_row(line, i, hl_fn(st, i)))
                        } else {
                            row_look.build_row(line, i, hl_fn(st, i))
                        }
                    } else {
                        let row_key = format_row_key(line.seq());
                        let memo_ver = (line.revision(), row_look.hash, active_col, display_idx);
                        memo(row_key, memo_ver, || row_look.build_row(line, i, Vec::new()))
                    }
                },
            )
            .virtual_rows_version(structure_version)
            .virtual_rows_append_only();

        let mut vp = col().key("scroll").w_full();
        let flex_root_grow = match (self.height, self.max_height, self.rows) {
            (Some(h), _, _) => {
                vp = vp.h(h.max(line_px + 2.0 * self.pad_y));
                false
            }
            (None, Some(max_h), rows) => {
                let max_h = max_h.max(line_px + 2.0 * self.pad_y);
                let min_h = rows
                    .map_or(line_px + 2.0 * self.pad_y, |r| (r as f32 * line_px + 2.0 * self.pad_y).min(max_h));
                vp = vp.shrink().min_h(min_h).max_h(max_h);
                false
            }
            (None, None, Some(r)) => {
                vp = vp.h(r as f32 * line_px + 2.0 * self.pad_y);
                false
            }
            (None, None, None) => {
                vp = vp.grow(1.0).shrink().min_h(0.0);
                true
            }
        };

        vp = vp.scroll(ScrollSpec { stick_bottom: self.stick_bottom });
        if !self.wrap {
            vp = vp.scroll_xy();
        }
        if let Some(cb) = self.on_at_bottom {
            vp = vp.on_at_bottom(move |st: &mut S, at| cb(st, at));
        }
        vp = vp.child(list);

        let wrapped = match (bar_style, self.wrap) {
            (Some(s), true) => ScrollBar::scroll_bar_styled(vp, s),
            (Some(s), false) => ScrollBar::scroll_bars_xy_styled(vp, s, s.horizontal()),
            (None, _) => vp,
        };

        finish_root(wrapped, k, self.plain, self.width, self.label, self.description, flex_root_grow)
    }
}