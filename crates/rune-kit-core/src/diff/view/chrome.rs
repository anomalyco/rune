//! Structural rows around diff lines: file headers, folded unchanged-range summaries, and
//! empty/binary file notes.

use std::any::Any;
use std::rc::Rc;

use rune::{Color, Cursor, El, Icon, Tx, col, icon, row, text};

use super::{CODE_PAD, DiffLabel, DiffView, View};
use crate::diff::state::{DiffState, EXPAND_STEP, Expand};
use crate::diff::{DiffRowMeta, FileStatus};

static EXPAND_UP: Icon = Icon {
    name: "kit-diff-expand-up",
    view: 16.0,
    body: r#"<path d="M4.5 9.5L8 6L11.5 9.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
static EXPAND_DOWN: Icon = Icon {
    name: "kit-diff-expand-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.5L8 10L11.5 6.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};
static EXPAND_ALL: Icon = Icon {
    name: "kit-diff-expand-all",
    view: 16.0,
    body: r#"<path d="M5 5.5L8 2.5L11 5.5M5 10.5L8 13.5L11 10.5" stroke="currentColor" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round" fill="none"/>"#,
};

impl<S: 'static> DiffView<S> {
    /// Override the file header band height in logical points (default `44.0`, scaled by
    /// `Kit::text_scale`). Used by each file's header row, the sticky overlay, the vertical
    /// scroll bar's default top track offset, and [`DiffState`] scroll/navigation estimates.
    ///
    /// Pass `0.0` to hide file headers and the sticky overlay altogether (useful for single-file
    /// views whose enclosing card already draws the header). Non-finite values (`NaN`, `±inf`)
    /// are ignored; negative values clamp to `0.0`. Explicit heights are used verbatim without
    /// applying `Kit::text_scale` a second time.
    ///
    /// ```
    /// # use rune::{row, text};
    /// # use rune_kit_core::{Kit, diff::{DiffState, DiffView}};
    /// # struct App { diff: DiffState }
    /// # let s = &App { diff: DiffState::default() };
    /// # let k = Kit::neutral(true);
    /// # let _ =
    /// DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
    ///     .header_height(33.0)
    ///     .file_header(|s: &App, file, _| row().w_full().h_full().child(text(s.diff.files()[file].path().to_owned())))
    ///     .build(s, &k)
    /// # ;
    /// ```
    pub fn header_height(mut self, height: f32) -> Self {
        if height.is_finite() {
            self.header_height = Some(if height > 0.0 { height } else { 0.0 });
        }
        self
    }

    /// Replace the built-in file header for each file (called with app state, file index, and collapsed state).
    pub fn file_header(mut self, f: impl Fn(&S, usize, bool) -> El + 'static) -> Self {
        self.handlers.file_header = Some(Rc::new(f));
        self
    }

    /// Extra controls at the end of each file's header, by file.
    pub fn header_actions(mut self, f: impl Fn(&S, usize) -> El + 'static) -> Self {
        self.handlers.header = Some(Rc::new(f));
        self
    }

    /// Called when the user toggles a file header's collapse button (`expanded` = new open state).
    pub fn on_file_toggle(mut self, f: impl Fn(&mut S, usize, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_file_toggle = Some(Rc::new(f));
        self
    }

    /// Show or hide the floating sticky file header overlay (`true` by default).
    pub fn sticky_headers(mut self, on: bool) -> Self {
        self.sticky_headers = on;
        self
    }

    /// Render every row stacked directly without an inner scroll container (`false` by default).
    pub fn whole(mut self, on: bool) -> Self {
        self.whole = on;
        self
    }

    /// Replace the built-in empty/binary/renamed file note row for `file`.
    pub fn file_note(mut self, f: impl Fn(&S, usize) -> El + 'static) -> Self {
        self.handlers.file_note = Some(Rc::new(f));
        self
    }

    /// Wrap or decorate each built virtual row with product-specific chrome or handlers.
    pub fn decorate_row(mut self, f: impl Fn(&S, DiffRowMeta, El) -> El + 'static) -> Self {
        self.handlers.decorate_row = Some(Rc::new(f));
        self
    }

    /// Called when the user expands a context gap whose file has no whole text yet; load the text
    /// asynchronously and pass it to [`DiffState::attach_file_text`] (or [`DiffState::fail_file_text`]).
    pub fn on_fetch_text(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.handlers.on_fetch_text = Some(Rc::new(f));
        self
    }
}

impl View {
    /// The unchanged lines between two hunks, folded: buttons to show more, and the next
    /// hunk's header.
    pub(super) fn gap(&self, st: &DiffState, f: usize, gap: usize) -> El {
        let l = &self.look;
        let file = &st.files()[f];
        let Some(hidden) = st.hidden(f, gap) else {
            return self.unknown_tail_gap(st, f, gap);
        };
        let last = gap == file.hunks.len();
        let expandable = st.can_expand(f) || self.bind.has_fetch_text();
        let mut buttons = Vec::new();
        if expandable {
            let mut add = |how: Expand, glyph: &'static Icon, label: String| {
                let btn = l.apply_hover_motion(
                    row()
                        .key(how.key())
                        .size(l.glyph(24.0), l.glyph(24.0))
                        .center()
                        .radius(6.0)
                        .hover(l.hover)
                        .cursor(Cursor::Pointer)
                        .role("button")
                        .label(label)
                        .child(icon(glyph, l.glyph(16.0)).color(l.muted)),
                );
                buttons.push(self.bind.bind_expand(btn, f, gap, how, false));
            };
            let step = hidden.min(EXPAND_STEP);
            if hidden <= EXPAND_STEP {
                add(Expand::All, &EXPAND_ALL, self.label(DiffLabel::ShowHiddenLines(hidden)));
            } else {
                if gap > 0 {
                    add(Expand::Down, &EXPAND_DOWN, self.label(DiffLabel::ShowMoreLinesBelow(step)));
                }
                if !last {
                    add(Expand::Up, &EXPAND_UP, self.label(DiffLabel::ShowMoreLinesAbove(step)));
                }
            }
        }
        let buttons = row().key("expand").w(self.gutter_w(st, f)).h(l.gap_h()).center().gap(2.0).children(buttons);
        let mut inner = row().key("inner").h(l.gap_h()).items_center().gap(12.0).child(buttons);
        if let Some(w) = self.view_w(st, false) {
            inner = inner.max_w(w).sticky_left(0.0);
        }
        if hidden > 0 {
            let count = text(self.label(DiffLabel::UnchangedLines(hidden))).font(l.small).color(l.muted).key("count");
            let count = if expandable && hidden > EXPAND_STEP {
                let all = l.apply_hover_motion(
                    row()
                        .key("all")
                        .px(6.0)
                        .h(l.glyph(24.0))
                        .items_center()
                        .radius(6.0)
                        .hover(l.hover)
                        .cursor(Cursor::Pointer)
                        .role("button")
                        .label(self.label(DiffLabel::ShowAllLines(hidden))),
                );
                self.bind.bind_expand(all, f, gap, Expand::All, false).child(count)
            } else {
                row().key("all").px(6.0).child(count)
            };
            inner = inner.child(count);
        }
        let header = file.hunks.get(gap).map(|h| h.header());
        if let Some(header) = &header {
            inner = inner.child(text(header.clone()).font(l.small).color(l.faint).single_line().key("header"));
        }
        let label = match header.as_deref() {
            Some(header) => self.label(DiffLabel::UnchangedLinesBefore { count: hidden, header }),
            None => self.label(DiffLabel::UnchangedLines(hidden)),
        };
        row().w_full().h(l.gap_h()).items_center().fill(l.gap_bg).role("group").label(label).child(inner)
    }

    fn unknown_tail_gap(&self, st: &DiffState, f: usize, gap: usize) -> El {
        let l = &self.look;
        let msg = self.label(DiffLabel::MoreContextMayBeAvailable);
        let can_fetch = !st.can_expand(f) && self.bind.has_fetch_text();
        let mut buttons = Vec::new();
        if can_fetch {
            let btn = l.apply_hover_motion(
                row()
                    .key(Expand::Down.key())
                    .size(l.glyph(24.0), l.glyph(24.0))
                    .center()
                    .radius(6.0)
                    .hover(l.hover)
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label(msg.clone())
                    .child(icon(&EXPAND_DOWN, l.glyph(16.0)).color(l.muted)),
            );
            buttons.push(self.bind.bind_expand(btn, f, gap, Expand::Down, true));
        }
        let buttons = row().key("expand").w(self.gutter_w(st, f)).h(l.gap_h()).center().gap(2.0).children(buttons);
        let mut inner = row().key("inner").h(l.gap_h()).items_center().gap(12.0).child(buttons);
        if let Some(w) = self.view_w(st, false) {
            inner = inner.max_w(w).sticky_left(0.0);
        }
        let count = text(msg.clone()).font(l.small).color(l.muted).key("count");
        let count = if can_fetch {
            let btn = l.apply_hover_motion(
                row()
                    .key("all")
                    .px(6.0)
                    .h(l.glyph(24.0))
                    .items_center()
                    .radius(6.0)
                    .hover(l.hover)
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label(msg.clone())
                    .a11y_hidden(),
            );
            self.bind.bind_expand(btn, f, gap, Expand::Down, true).child(count)
        } else {
            row().key("all").px(6.0).child(count)
        };
        inner = inner.child(count);
        row().w_full().h(l.gap_h()).items_center().fill(l.gap_bg).role("group").label(msg).child(inner)
    }

    /// A file with no lines to show.
    pub(super) fn note(&self, st: &DiffState, f: usize) -> El {
        let l = &self.look;
        let file = &st.files()[f];
        let kind = if file.binary {
            DiffLabel::BinaryFile
        } else if file.status == FileStatus::Renamed || file.status == FileStatus::Copied {
            DiffLabel::MovedWithoutChanges
        } else if file.status == FileStatus::Added || file.status == FileStatus::Deleted {
            DiffLabel::EmptyFile
        } else if matches!((&file.old_mode, &file.new_mode), (Some(a), Some(b)) if a != b) {
            DiffLabel::ModeChanged
        } else {
            DiffLabel::NoChanges
        };
        let msg = self.label(kind);
        let mut inner = row()
            .key("inner")
            .h(l.note_h())
            .items_center()
            .pl(self.gutter_w(st, f) + CODE_PAD.0)
            .child(text(msg.clone()).font(l.small).color(l.muted));
        if let Some(w) = self.view_w(st, false) {
            inner = inner.max_w(w).sticky_left(0.0);
        }
        row().w_full().h(l.note_h()).fill(l.bg).role("note").label(msg).child(inner)
    }

    pub(super) fn file_header(&self, s: &dyn Any, st: &DiffState, f: usize, sticky: bool) -> El {
        let header_h = self.header_h();
        if header_h <= 0.0 {
            return col().w_full().h(0.0).a11y_hidden();
        }
        let l = &self.look;
        let file = &st.files()[f];
        let collapsed = st.collapsed(f);
        let (old, new) = (file.old_path.as_deref(), file.new_path.as_deref());
        let (adds, dels) = (file.additions(), file.deletions());
        let renamed_from = (file.status == FileStatus::Renamed).then_some(old).flatten();
        let label =
            self.label(DiffLabel::FileSummary { path: file.path(), renamed_from, additions: adds, deletions: dels });
        // In the list, as wide as the view and held to its left edge while the code scrolls
        // sideways, so the counts and actions stay in sight.
        let pin = |h: El| match (sticky, self.view_w(st, false)) {
            (false, Some(w)) => h.w(w).sticky_left(0.0),
            _ => h,
        };
        if let Some(custom) = self.bind.file_header(s, f, collapsed) {
            let inner = row().key("inner").w_full().grow(1.0).min_w(0.0).min_h(0.0).items_center().child(custom);
            return pin(col().w_full().h(header_h).role("heading").label(label)).child(inner);
        }
        let toggle_label = self.label(if collapsed { DiffLabel::ExpandFile } else { DiffLabel::CollapseFile });
        let toggle = l.apply_hover_motion(
            row()
                .key("toggle")
                .size(l.glyph(24.0), l.glyph(24.0))
                .center()
                .radius(6.0)
                .hover(l.hover)
                .cursor(Cursor::Pointer)
                .role("button")
                .label(toggle_label)
                .expanded(!collapsed)
                .child(icon(if collapsed { l.triangle_right } else { l.triangle_down }, l.glyph(16.0)).color(l.muted)),
        );
        let toggle = self.bind.bind_toggle_file(toggle, f, sticky);
        let path = |p: &str, c: Color| text(p).font(l.label).color(c).truncate_head().min_w(0.0).shrink();
        let mut name = row().key("path").items_center().gap(6.0).min_w(0.0).shrink();
        name = match (file.status, old, new) {
            (FileStatus::Renamed | FileStatus::Copied, Some(a), Some(b)) => name
                .child(path(a, l.muted).key("old"))
                .child(text("→").font(l.label).color(l.faint).key("arrow"))
                .child(path(b, l.text).key("new")),
            _ => name.child(path(file.path(), l.text).key("new")),
        };
        let status_color = match file.status {
            FileStatus::Added => Some(l.add.count),
            FileStatus::Deleted => Some(l.del.count),
            FileStatus::Renamed | FileStatus::Copied => Some(l.muted),
            FileStatus::Modified => None,
        };
        let mut inner =
            row().key("inner").w_full().grow(1.0).px(10.0).gap(8.0).items_center().child(toggle).child(name);
        if let Some(color) = status_color {
            inner = inner
                .child(text(self.label(DiffLabel::FileStatus(file.status))).font(l.small).color(color).key("status"));
        }
        if let (Some(a), Some(b)) = (&file.old_mode, &file.new_mode)
            && a != b
        {
            inner = inner.child(text(format_args!("{a} → {b}")).font(l.small).color(l.faint).key("mode"));
        }
        inner = inner.child(row().key("space").grow(1.0).a11y_hidden());
        if adds > 0 {
            inner = inner.child(text(format_args!("+{adds}")).font(l.small).color(l.add.count).key("adds"));
        }
        if dels > 0 {
            inner = inner.child(text(format_args!("−{dels}")).font(l.small).color(l.del.count).key("dels"));
        }
        if let Some(actions) = self.bind.header_action(s, f) {
            inner = inner.child(actions.key("actions"));
        }
        let line = |key: &'static str, c: Color| col().key(key).w_full().h(1.0).fill(c).a11y_hidden();
        let h = pin(col().w_full().h(header_h).fill(l.header_bg).role("heading").label(label));
        h.child(line("top", if f > 0 && !sticky { l.border } else { l.header_bg }))
            .child(inner)
            .child(line("bottom", l.border))
    }
}

#[cfg(test)]
#[path = "chrome_tests.rs"]
mod tests;
