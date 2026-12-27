//! [`FoldRow::LineInfo`]: folded unchanged lines as Pierre's `line-info-basic` separator draws
//! them in OpenCode Desktop's review.

use rune::{Anim, Cursor, El, Icon, Span, col, icon, rich, row, text};

use super::{DiffLabel, View};
use crate::diff::state::{DiffState, EXPAND_STEP, Expand};

// Pierre's separator glyphs (`diffs-icon-expand`, `diffs-icon-expand-all`). Its "up" button
// shows the chevron as drawn, pointing down into the lines it opens; its "down" button flips it.
static LINE_INFO_UP: Icon = Icon {
    name: "kit-diff-line-info-up",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M3.47 5.47a.75.75 0 0 1 1.06 0L8 8.94l3.47-3.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 0 1 0-1.06"/>"#,
};
static LINE_INFO_DOWN: Icon = Icon {
    name: "kit-diff-line-info-down",
    view: 16.0,
    body: r#"<g transform="matrix(1 0 0 -1 0 16)"><path fill="currentColor" d="M3.47 5.47a.75.75 0 0 1 1.06 0L8 8.94l3.47-3.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 0 1 0-1.06"/></g>"#,
};
static LINE_INFO_ALL: Icon = Icon {
    name: "kit-diff-line-info-all",
    view: 16.0,
    body: r#"<path fill="currentColor" d="M11.47 9.47a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06L8 12.94zM7.526 1.418a.75.75 0 0 1 1.004.052l4 4a.75.75 0 1 1-1.06 1.06L8 3.06 4.53 6.53a.75.75 0 1 1-1.06-1.06l4-4z"/>"#,
};

/// The diff's background between the buttons and right of them
/// (Pierre's `border-right: 2px solid var(--diffs-bg)`, and 1 px under and over two stacked ones).
const LINE_INFO_GAP: f32 = 2.0;

/// How a folded range of unchanged lines draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FoldRow {
    /// Round buttons centred in the gutter, then "N unchanged lines" (pressing it opens them
    /// all past [`EXPAND_STEP`]) and the next hunk's header.
    #[default]
    Summary,
    /// Pierre's `line-info-basic` separator, as OpenCode Desktop's review draws it: buttons
    /// that fill the gutter, then "N unmodified lines" in the interface face, underlined under
    /// the pointer, opening [`EXPAND_STEP`] lines at each end when pressed. A range of more
    /// than [`EXPAND_STEP`] lines between hunks gets two half-height buttons, one opening lines
    /// down from the hunk above and one up from the hunk below; a shorter one gets one that
    /// opens it all; the first and last ranges get one toward their hunk. Shift on a button
    /// opens the whole range. The chevrons are faint until the pointer is on them.
    LineInfo,
}

impl View {
    /// The unchanged lines between two hunks as [`FoldRow::LineInfo`] draws them.
    pub(super) fn line_info(&self, st: &DiffState, f: usize, gap: usize) -> El {
        let l = &self.look;
        let file = &st.files()[f];
        let hidden = st.hidden(f, gap);
        let (first, last) = (gap == 0, gap == file.hunks.len());
        // Pierre's words, which OpenCode Desktop shows untranslated by default.
        let count = match hidden {
            Some(n) => self.label(DiffLabel::UnmodifiedLines(n)),
            None => self.label(DiffLabel::MoreContextMayBeAvailable),
        };
        let mut inner = row().key("inner").h(l.gap_h()).min_w(0.0);
        let content = || row().key("content").h(l.gap_h()).px(l.adv).items_center();
        let faint = |e: El| e.font(l.separator_text).color(l.faint);
        let count_text = faint(text(count.clone()).key("count"));
        let mut single_expand = false;
        let can_open = match hidden {
            Some(n) => n > 0 && (st.can_expand(f) || self.bind.has_fetch_text()),
            None => !st.can_expand(f) && self.bind.has_fetch_text(),
        };
        if can_open {
            let step = |how: Expand, glyph: &'static Icon, label| (how, glyph, self.label(label));
            let steps = match (hidden, first, last) {
                (None, _, _) => vec![step(Expand::Down, &LINE_INFO_UP, DiffLabel::MoreContextMayBeAvailable)],
                (Some(h), true, _) => {
                    vec![step(Expand::Up, &LINE_INFO_DOWN, DiffLabel::ShowMoreLinesAbove(h.min(EXPAND_STEP)))]
                }
                (Some(h), _, true) => {
                    vec![step(Expand::Down, &LINE_INFO_UP, DiffLabel::ShowMoreLinesBelow(h.min(EXPAND_STEP)))]
                }
                (Some(h), _, _) if h <= EXPAND_STEP => {
                    vec![step(Expand::All, &LINE_INFO_ALL, DiffLabel::ShowHiddenLines(h))]
                }
                (Some(h), _, _) => {
                    let n = h.min(EXPAND_STEP);
                    vec![
                        step(Expand::Down, &LINE_INFO_UP, DiffLabel::ShowMoreLinesBelow(n)),
                        step(Expand::Up, &LINE_INFO_DOWN, DiffLabel::ShowMoreLinesAbove(n)),
                    ]
                }
            };
            single_expand = steps.len() == 1;
            let w = self.gutter_w(st, f) - LINE_INFO_GAP;
            let h = if steps.len() == 2 { (l.gap_h() - LINE_INFO_GAP) / 2.0 } else { l.gap_h() };
            let buttons = steps.into_iter().map(|(how, glyph, label)| {
                let (g, hover) = (l.glyph(16.0), Anim::INSTANT);
                let chevron = icon(glyph, g).color(l.faint).group_color(l.text).absolute((w - g) / 2.0, (h - g) / 2.0);
                let btn = row().key(how.key()).w(w).h(h).fill(l.separator).hover_group().hover_motion(hover, hover);
                let btn = btn.cursor(Cursor::Pointer).role("button").label(label).child(chevron);
                self.bind.bind_expand(btn, f, gap, how, true)
            });
            inner = inner.child(
                col().key("expand").w(w + LINE_INFO_GAP).h(l.gap_h()).gap(LINE_INFO_GAP).fill(l.bg).children(buttons),
            );
            // The words open the range from both ends; the pointer anywhere on the row underlines them.
            let words = col().key("words").role("button").label(count.clone()).cursor(Cursor::Pointer);
            let underlined = rich(count.clone(), vec![Span::new(0, count.len()).underline(l.faint)]);
            let words = self
                .bind
                .bind_expand_both(words, f, gap)
                .child(count_text.group_opacity(1.0, 0.0))
                .child(faint(underlined.key("underlined")).group_opacity(0.0, 1.0).absolute(0.0, 0.0));
            let hover = Anim::INSTANT;
            let words = if single_expand { words.a11y_hidden() } else { words };
            let words = content().hover_group().hover_motion(hover, hover).cursor(Cursor::Pointer).child(words);
            inner = inner.child(words);
        } else {
            // With nothing to open, the count starts 1ch into the gutter.
            inner = inner.child(content().child(count_text));
        }
        if let Some(w) = self.view_w(st, false) {
            inner = inner.max_w(w).sticky_left(0.0);
        }
        let outer = row().w_full().h(l.gap_h()).fill(l.separator).child(inner);
        if single_expand { outer } else { outer.role("group").label(count) }
    }
}
