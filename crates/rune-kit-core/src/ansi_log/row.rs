//! Shared row-look, styling, gutter, scroll-wrapper, and frame helpers for
//! [`AnsiLogView`](super::AnsiLogView) and [`LogView`](super::LogView).

use std::cell::RefCell;
use std::fmt::Write as _;
use std::hash::Hasher as _;
use std::ops::Range;

use rune::{
    Align, Color, El, ScrollSpec, SelectionStyle, TextHighlight, TextStyle, col, rich, row, text,
};

use super::palette::{AnsiPalette, AnsiResolved, f32_hash_bits};
use super::{AnsiLine, AnsiLog};
use crate::search::{Fold, FoldScratch, FoldSearcher};
use crate::syntax::hash_of;
use crate::{FindHighlightColors, GUTTER_PAD_X, Kit, ScrollBar, ScrollBarStyle, gutter_width_for_digits};

/// Default horizontal padding inside the log pane (in points).
pub(super) const DEFAULT_PAD_X: f32 = 10.0;
/// Default vertical padding inside the log pane (in points).
pub(super) const DEFAULT_PAD_Y: f32 = 8.0;

/// Largest folded line length (in UTF-8 bytes) whose `FoldScratch` buffers stay retained on
/// `RowLook` across rows; oversized folded lines drop their scratch allocation immediately after
/// scanning so a single huge line cannot pin multi-megabyte buffers.
const MAX_RETAINED_FOLD_SCRATCH_BYTES: usize = 64 * 1024;

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
pub(super) enum LogScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

/// Resolved visual tokens shared across mounted virtual rows and static line builders.
pub(super) struct RowLook {
    pub(super) style: TextStyle,
    pub(super) line_px: f32,
    pub(super) bold_weight: f32,
    pub(super) span_budget: Option<usize>,
    pub(super) palette: AnsiPalette,
    pub(super) wrap: bool,
    pub(super) wrap_anywhere: bool,
    pub(super) selectable: bool,
    pub(super) selection_color: Color,
    pub(super) selection_style: Option<SelectionStyle>,
    pub(super) line_numbers: bool,
    pub(super) first_line: Option<u64>,
    pub(super) gutter_width: f32,
    pub(super) gutter_bg: Color,
    pub(super) gutter_border: Color,
    pub(super) gutter_fg: Color,
    pub(super) pad_x: f32,
    pub(super) search_query: Option<String>,
    pub(super) search_case_sensitive: bool,
    searcher: Option<FoldSearcher>,
    pub(super) fold_scratch: RefCell<FoldScratch>,
    pub(super) active_match_at: Option<(usize, usize)>,
    pub(super) highlight_colors: FindHighlightColors,
    pub(super) hash: u64,
}

impl Clone for RowLook {
    fn clone(&self) -> Self {
        Self {
            style: self.style,
            line_px: self.line_px,
            bold_weight: self.bold_weight,
            span_budget: self.span_budget,
            palette: self.palette,
            wrap: self.wrap,
            wrap_anywhere: self.wrap_anywhere,
            selectable: self.selectable,
            selection_color: self.selection_color,
            selection_style: self.selection_style,
            line_numbers: self.line_numbers,
            first_line: self.first_line,
            gutter_width: self.gutter_width,
            gutter_bg: self.gutter_bg,
            gutter_border: self.gutter_border,
            gutter_fg: self.gutter_fg,
            pad_x: self.pad_x,
            search_query: self.search_query.clone(),
            search_case_sensitive: self.search_case_sensitive,
            searcher: self.searcher.clone(),
            fold_scratch: RefCell::new(FoldScratch::new()),
            active_match_at: self.active_match_at,
            highlight_colors: self.highlight_colors,
            hash: self.hash,
        }
    }
}

impl RowLook {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        k: &Kit,
        style: TextStyle,
        bold_weight: f32,
        span_budget: Option<usize>,
        palette: AnsiPalette,
        wrap: bool,
        wrap_anywhere: bool,
        selectable: bool,
        selection_color: Color,
        selection_style: Option<SelectionStyle>,
        line_numbers: bool,
        first_line: Option<u64>,
        gutter_width: f32,
        pad_x: f32,
        search_query: Option<String>,
        search_case_sensitive: bool,
        active_match_at: Option<(usize, usize)>,
        highlight_colors: FindHighlightColors,
    ) -> Self {
        let line_px = style.line_px();
        let gutter_bg = k.c.layer_01;
        let gutter_border = k.c.border_muted;
        let gutter_fg = k.c.text_faint;
        let sel_style_hash = selection_style.as_ref().map(hash_debug);
        let hash = hash_of((
            (
                style,
                f32_hash_bits(bold_weight),
                span_budget,
                palette,
                wrap,
                wrap_anywhere,
                selectable,
                selection_color,
                sel_style_hash,
                line_numbers,
            ),
            (
                first_line,
                f32_hash_bits(gutter_width),
                gutter_bg,
                gutter_border,
                gutter_fg,
                f32_hash_bits(pad_x),
                &search_query,
                search_case_sensitive,
                highlight_colors,
            ),
        ));
        let searcher = search_query
            .as_deref()
            .filter(|q| !search_case_sensitive && !q.is_empty())
            .map(|q| FoldSearcher::new(Fold::default(), q));
        Self {
            style,
            line_px,
            bold_weight,
            span_budget,
            palette,
            wrap,
            wrap_anywhere,
            selectable,
            selection_color,
            selection_style,
            line_numbers,
            first_line,
            gutter_width,
            gutter_bg,
            gutter_border,
            gutter_fg,
            pad_x,
            search_query,
            search_case_sensitive,
            searcher,
            fold_scratch: RefCell::new(FoldScratch::new()),
            active_match_at,
            highlight_colors,
            hash,
        }
    }

    pub(super) fn build_row(&self, line: &AnsiLine, index: usize, extra_highlights: Vec<TextHighlight>) -> El {
        let mut remaining = self.span_budget;
        self.build_row_with_budget(line, index, extra_highlights, &mut remaining)
    }

    pub(super) fn build_row_with_budget(
        &self,
        line: &AnsiLine,
        index: usize,
        extra_highlights: Vec<TextHighlight>,
        remaining: &mut Option<usize>,
    ) -> El {
        let resolved = line.resolve_with_options(&self.palette, self.bold_weight, *remaining);
        if let Some(rem) = remaining.as_mut() {
            *rem = rem.saturating_sub(resolved.entry_count());
        }
        let highlights = if let Some(query) = self.search_query.as_deref().filter(|q| !q.is_empty()) {
            let text = line.text();
            let mut out = Vec::new();
            if !text.is_empty() {
                if self.search_case_sensitive {
                    for (at, m) in text.match_indices(query) {
                        let is_active = self.active_match_at == Some((index, at));
                        out.push(self.highlight_colors.highlight(at..at + m.len(), is_active));
                    }
                } else if let Some(searcher) = &self.searcher {
                    let visit = |range: Range<usize>| {
                        let is_active = self.active_match_at == Some((index, range.start));
                        out.push(self.highlight_colors.highlight(range, is_active));
                    };
                    match self.fold_scratch.try_borrow_mut() {
                        Ok(mut guard) => {
                            searcher.for_each_match(text, &mut guard, visit);
                            if text.len() > MAX_RETAINED_FOLD_SCRATCH_BYTES && (!text.is_ascii() || !query.is_ascii()) {
                                *guard = FoldScratch::new();
                            }
                        }
                        Err(_) => {
                            let mut scratch = FoldScratch::new();
                            searcher.for_each_match(text, &mut scratch, visit);
                        }
                    }
                }
            }
            if out.is_empty() {
                extra_highlights
            } else {
                out.extend(extra_highlights);
                out
            }
        } else {
            extra_highlights
        };

        let mut t = build_styled_text(line.text(), resolved)
            .key("text")
            .font(self.style)
            .color(self.palette.default_fg)
            .min_h(self.line_px);
        if self.wrap {
            t = if self.wrap_anywhere {
                t.w_full().wrap_anywhere().wrap_greedy()
            } else {
                t.w_full().wrap().wrap_greedy()
            };
        } else {
            t = t.nowrap();
        }
        if self.selectable {
            t = t.selectable(true).selection_color(self.selection_color);
            if let Some(sel) = self.selection_style {
                t = t.selection_style(sel);
            }
        }
        if !highlights.is_empty() {
            t = t.text_highlights(highlights);
        }

        let code_cell = col().key("cell").grow(1.0).min_w(0.0).px(self.pad_x).child(t);
        if !self.line_numbers {
            return row().w_full().min_h(self.line_px).items_start().child(code_cell);
        }

        let display_num = match self.first_line {
            Some(base) => base.saturating_add(index as u64),
            None => line.line_number(),
        };
        let mut gutter = row()
            .key("gutter")
            .w(self.gutter_width)
            .min_w(self.gutter_width)
            .min_h(self.line_px)
            .self_stretch()
            .px(GUTTER_PAD_X)
            .justify_end()
            .items_start()
            .fill(self.gutter_bg)
            .border_sides([0.0, 1.0, 0.0, 0.0], self.gutter_border)
            .a11y_hidden()
            .child(text(format_args!("{display_num}")).font(self.style).color(self.gutter_fg));
        if !self.wrap {
            gutter = gutter.sticky_left(0.0);
        }
        row().w_full().min_h(self.line_px).items_start().child(gutter).child(code_cell)
    }
}

pub(super) fn build_styled_text(content: impl rune::IntoTextStr, resolved: AnsiResolved) -> El {
    let mut el = if resolved.spans.is_empty() {
        text(content)
    } else {
        rich(content, resolved.spans).span_radius(0.0)
    };
    if !resolved.strikes.is_empty() {
        el = el.strikes(resolved.strikes);
    }
    if !resolved.overlines.is_empty() {
        el = el.overlines(resolved.overlines);
    }
    if !resolved.double_underlines.is_empty() {
        el = el.double_underlines(resolved.double_underlines);
    }
    el
}

pub(super) fn build_static_gutter(
    k: &Kit,
    log: &AnsiLog,
    first_line: Option<u64>,
    gutter_width: f32,
    style: TextStyle,
    pad_y: f32,
    min_inner_h: f32,
) -> El {
    let count = log.line_count();
    let mut numbers = String::with_capacity(count.saturating_mul(6));
    if count == 0 {
        let first = first_line.unwrap_or(1);
        write!(numbers, "{first}").ok();
    } else {
        for (i, line) in log.lines().enumerate() {
            if i > 0 {
                numbers.push('\n');
            }
            let num = match first_line {
                Some(base) => base.saturating_add(i as u64),
                None => line.line_number(),
            };
            write!(numbers, "{num}").ok();
        }
    }
    col()
        .key("gutter")
        .w(gutter_width)
        .min_w(gutter_width)
        .min_h(min_inner_h + 2.0 * pad_y)
        .py(pad_y)
        .px(GUTTER_PAD_X)
        .fill(k.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted)
        .a11y_hidden()
        .child(text(numbers).key("gutter-numbers").font(style).align(Align::End).color(k.c.text_faint).w_full())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn wrap_static_scroll(
    body: El,
    height: Option<f32>,
    max_height: Option<f32>,
    min_inner: f32,
    line_px: f32,
    pad_y: f32,
    stick_bottom: bool,
    bar_style: Option<ScrollBarStyle>,
) -> El {
    if let Some(h) = height {
        let vp_h = h.max(line_px + 2.0 * pad_y);
        let vp = col().key("scroll").w_full().h(vp_h).scroll(ScrollSpec { stick_bottom }).child(body);
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(vp, s),
            None => vp,
        }
    } else if let Some(h) = max_height {
        let max_h = h.max(line_px + 2.0 * pad_y);
        let min_h = (min_inner + 2.0 * pad_y).min(max_h);
        let vp = col()
            .key("scroll")
            .w_full()
            .shrink()
            .min_h(min_h)
            .max_h(max_h)
            .scroll(ScrollSpec { stick_bottom })
            .child(body);
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(vp, s),
            None => vp,
        }
    } else if stick_bottom {
        let vp = col()
            .key("scroll")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(body);
        match bar_style {
            Some(s) => ScrollBar::scroll_bar_styled(vp, s),
            None => vp,
        }
    } else {
        body
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_root(
    content: El,
    k: &Kit,
    plain: bool,
    width: Option<f32>,
    label: Option<String>,
    description: Option<String>,
    flex_grow: bool,
    clip_rounded: bool,
) -> El {
    let mut root = col().role("log").child(content);
    if flex_grow {
        root = root.grow(1.0).shrink().min_h(0.0);
    }
    if let Some(l) = label.filter(|s| !s.is_empty()) {
        root = root.label(l);
    }
    if let Some(d) = description.filter(|s| !s.is_empty()) {
        root = root.description(d);
    }
    if !plain {
        let radius = k.field_metrics().radius;
        root = root.radius(radius).fill(k.c.bg_base);
        if clip_rounded {
            root = root.clip_rounded(radius);
        }
        root = if k.forced.is_some() {
            root.border(1.0, k.c.text_base)
        } else {
            k.elevate(root, k.elevation.input())
        };
    }
    match width {
        Some(w) => root.w(w),
        None => root.w_full(),
    }
}

pub(super) fn resolve_bar_style(mode: LogScrollBar, k: &Kit) -> Option<ScrollBarStyle> {
    match mode {
        LogScrollBar::None => None,
        LogScrollBar::Kit => Some(ScrollBarStyle::from_kit(k)),
        LogScrollBar::Styled(s) => Some(s),
    }
}

pub(super) fn compute_gutter_width(
    log: &AnsiLog,
    style: TextStyle,
    first_line: Option<u64>,
    min_digits: Option<usize>,
    explicit_width: Option<f32>,
) -> f32 {
    if let Some(w) = explicit_width {
        return w;
    }
    let last_num = match first_line {
        Some(base) => base.saturating_add(log.line_count().saturating_sub(1) as u64),
        None => log.lines().next_back().map_or(1, AnsiLine::line_number),
    };
    let digits = decimal_digits(last_num).max(min_digits.unwrap_or(2)).max(2);
    gutter_width_for_digits(digits, style)
}

fn hash_debug<T: std::fmt::Debug>(value: &T) -> u64 {
    struct HashWriter(rune_motion::Fx);
    impl std::fmt::Write for HashWriter {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let mut writer = HashWriter(rune_motion::Fx::default());
    write!(writer, "{value:?}").ok();
    writer.0.finish()
}

#[inline]
fn decimal_digits(mut n: u64) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

#[cfg(test)]
mod tests {
    use rune::TextStr;

    use super::{AnsiLog, AnsiPalette, Color, FindHighlightColors, Kit, RowLook};

    #[test]
    fn row_gutter_line_numbers_match_decimal_across_boundaries() {
        let k = Kit::neutral(true);
        let mut log = AnsiLog::new();
        log.push("hello\n");
        log.finish();
        let line = log.lines().next().expect("parsed line");
        let make_look = |first_line| {
            RowLook::new(
                &k,
                k.ty.mono,
                600.0,
                None,
                AnsiPalette::neutral(true),
                false,
                false,
                false,
                Color::WHITE,
                None,
                true,
                first_line,
                48.0,
                8.0,
                None,
                false,
                None,
                FindHighlightColors::from_kit(&k),
            )
        };

        let default_row = make_look(None).build_row(line, 0, Vec::new());
        assert_eq!(default_row.children[0].key_ref(), Some("gutter"));
        let default_text = &default_row.children[0].children[0].text.as_deref().expect("gutter text").content;
        assert_eq!(default_text.as_str(), "1");
        assert!(matches!(default_text, TextStr::Inline(_)));

        let zero_based = make_look(Some(0));
        for idx in (0..=200usize).chain([1000, usize::MAX]) {
            let built = zero_based.build_row(line, idx, Vec::new());
            let gutter = &built.children[0];
            assert_eq!(gutter.key_ref(), Some("gutter"));
            let content = &gutter.children[0].text.as_deref().expect("gutter line text").content;
            assert_eq!(content.as_str(), idx.to_string());
            assert!(matches!(content, TextStr::Inline(_)), "idx={idx} must stay inline");
        }

        for num in [0u64, 1, 63, 64, 65, 200, 1000, u64::MAX] {
            let built = make_look(Some(num)).build_row(line, 0, Vec::new());
            let content = &built.children[0].children[0].text.as_deref().expect("gutter line text").content;
            assert_eq!(content.as_str(), num.to_string());
            #[cfg(target_pointer_width = "64")]
            assert!(matches!(content, TextStr::Inline(_)), "num={num} must stay inline on 64-bit");
        }
    }
}
