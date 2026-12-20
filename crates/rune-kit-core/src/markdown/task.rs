//! GFM task list items: their three states, the checkbox look and gaps, and in-progress
//! `- [~] text` items, which pulldown-cmark reads as plain bullets.

use rune::{Anim, Icon, Spring};

use super::*;

/// A task item's box: `[ ]`, `[~]` or `[x]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum TaskState {
    Open,
    Active,
    Done,
}

impl TaskState {
    pub(super) fn from_checked(checked: bool) -> Self {
        if checked { TaskState::Done } else { TaskState::Open }
    }

    /// The box as Markdown writes it.
    pub(super) fn marker(self) -> &'static str {
        match self {
            TaskState::Open => "[ ]",
            TaskState::Active => "[~]",
            TaskState::Done => "[x]",
        }
    }
}

/// The mark inside an in-progress (`- [~]`) task's box (see [`MarkdownStyle::task_active`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TaskActiveMark {
    /// A dot in the middle (SF Symbols' `dot.square`).
    #[default]
    Dot,
    /// A bar across the middle (an indeterminate checkbox).
    Dash,
    /// A ring in the middle.
    Ring,
}

/// An in-progress box's mark, its colour, and the box's fill and outline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TaskActive {
    pub(super) mark: TaskActiveMark,
    pub(super) ink: Color,
    pub(super) fill: Color,
    pub(super) border: Color,
}

/// Colours, icon and motion of a GFM task list checkbox (matching [`crate::Checkbox`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct TaskPaint {
    pub(super) fill_on: Color,
    pub(super) border_on: Color,
    pub(super) border_off: Color,
    pub(super) fill_off: Color,
    pub(super) hover: Color,
    pub(super) focus_ring: Color,
    pub(super) mark: Color,
    pub(super) check: &'static Icon,
    pub(super) radius: f32,
    pub(super) motion: Spring,
    pub(super) hover_motion: Option<(Anim, Anim)>,
    /// The box's side, its left edge in the top-level marker column (`None`: right-aligned a
    /// default 8 pt before the text), and its top below the item's (`None`: centred on the first
    /// line).
    pub(super) size: f32,
    pub(super) left: Option<f32>,
    pub(super) top: Option<f32>,
    /// `- [~]` boxes (`None`: an accent dot in an accent-tinted outline on `fill_off`).
    pub(super) active: Option<TaskActive>,
}

/// Default horizontal gap between a task checkbox and its item content when
/// [`MarkdownStyle::task_checkbox`] has not pinned `left`.
const DEFAULT_TASK_GAP: f32 = 8.0;

impl MarkdownStyle {
    /// Task list checkboxes: `size` points square with corner `radius`, their left edge `left`
    /// points into the marker column and their top `top` below the item's (`None`: centred on
    /// its first line). Checked, they fill `fill_on` with a `mark` in it; unchecked, they fill
    /// `fill_off` inside a `border_off` outline. 16 points, 8 in and centred by default.
    #[allow(clippy::too_many_arguments)]
    pub fn task_checkbox(mut self, size: f32, radius: f32, left: f32, top: Option<f32>, fill_on: Color, mark: Color, fill_off: Color, border_off: Color) -> Self {
        let t = &mut self.task;
        (t.size, t.radius, t.left, t.top) = (size.max(0.0), radius.max(0.0), Some(left.max(0.0)), top);
        (t.fill_on, t.border_on, t.mark, t.fill_off, t.border_off) = (fill_on, fill_on, mark, fill_off, border_off);
        self.invalidate_digest();
        self
    }

    /// In-progress task boxes (`- [~] text`): `mark` drawn in `ink` on `fill` inside a `border`
    /// outline. By default a dot in the accent colour, in an accent-tinted outline on the
    /// unchecked fill.
    pub fn task_active(mut self, mark: TaskActiveMark, ink: Color, fill: Color, border: Color) -> Self {
        self.task.active = Some(TaskActive { mark, ink, fill, border });
        self.invalidate_digest();
        self
    }

    pub(super) fn task_active_look(&self) -> TaskActive {
        self.task.active.unwrap_or(TaskActive {
            mark: TaskActiveMark::Dot,
            ink: self.accent,
            fill: self.task.fill_off,
            border: self.accent.alpha(self.accent.a * 0.55),
        })
    }

    /// Leading and trailing horizontal margins `(ml, mr)` of a task checkbox in a list whose
    /// marker column is `indent` points wide. Preserves the top-level checkbox-to-text gap at
    /// every nesting depth so narrower `list_nested_indent` columns trim the leading margin down
    /// to `0` instead of collapsing the gap between the checkbox and the item content.
    pub(super) fn task_margins(&self, indent: f32) -> (f32, f32) {
        let t = &self.task;
        let gap = match t.left {
            Some(left) => (self.list_indent - left - t.size).max(0.0),
            None => DEFAULT_TASK_GAP,
        };
        let ml = match t.left {
            Some(left) if self.list_indent < left + t.size => left,
            _ => (indent - t.size - gap).max(0.0),
        };
        (ml, gap)
    }

    /// Total horizontal space reserved before a task item's content inside a list with `indent`.
    pub(super) fn task_inset(&self, indent: f32) -> f32 {
        let (ml, mr) = self.task_margins(indent);
        ml + self.task.size + mr
    }
}

/// The in-progress mark for a `size`-point box: whole points, and the same parity as `size` so
/// it sits on whole pixels in the middle at 1x and 2x.
pub(super) fn active_mark(look: TaskActive, size: f32) -> El {
    let side = |want: f32| {
        let w = want.round().max(1.0);
        if (size.round() - w).rem_euclid(2.0) == 0.0 { w } else if want > w { w + 1.0 } else { (w - 1.0).max(1.0) }
    };
    match look.mark {
        TaskActiveMark::Dot => {
            let d = side(size * 0.4);
            el().size(d, d).radius(d * 0.5).fill(look.ink)
        }
        TaskActiveMark::Dash => {
            let h = side(2.0);
            el().size(side(size * 0.55), h).radius(h * 0.5).fill(look.ink)
        }
        TaskActiveMark::Ring => {
            let d = side(size * 0.55);
            el().size(d, d).radius(d * 0.5).border(1.5, look.ink)
        }
    }
}

/// Where a bullet item's in-progress box sits, if its source (from `at`, its marker) opens
/// `- [~] text` (or `*`/`+`): the box's start and where its text starts past the blanks after
/// it. Needs a blank after `[~]` and something after that on its line.
pub(super) fn active_box(src: &str, at: usize) -> Option<(usize, usize)> {
    let blanks = |s: &str| s.len() - s.trim_start_matches([' ', '\t']).len();
    let rest = src.get(at..)?;
    let line = &rest[..rest.find('\n').unwrap_or(rest.len())];
    let lead = blanks(line);
    let after = line[lead..].strip_prefix(['-', '*', '+'])?;
    let gap = blanks(after);
    // Five or more blanks after the bullet start an indented code block.
    if gap == 0 || gap > 4 {
        return None;
    }
    let tail = after[gap..].strip_prefix("[~]")?;
    let space = blanks(tail);
    if space == 0 || tail[space..].trim_end().is_empty() {
        return None;
    }
    let start = at + lead + 1 + gap;
    Some((start, start + 3 + space))
}
