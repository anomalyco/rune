//! Public configuration and event types for [`TabStrip`](super::TabStrip).

use std::borrow::Cow;
use std::ops::Range;

/// Which way a [`TabStrip`](super::TabStrip) runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TabOrientation {
    /// Across a titlebar, browser style.
    #[default]
    Horizontal,
    /// Down a sidebar, one tab per row.
    Vertical,
}

/// How much a horizontal tab shows, from its width ([`TabOverflow::density_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabDensity {
    /// Over 64 points: avatar, title fading at its end, and the status or close slot.
    Full,
    /// 44 to 64 points: the title hides while the tab is active, hovered or shows a status, so
    /// the slot never covers the avatar.
    Compact,
    /// 44 points or less: the avatar alone, centred, with a status dot on its corner; the close
    /// button centres over the tab under the pointer, and a busy tab spins in the avatar's place.
    IconOnly,
}

/// What a strip does when its tabs don't fit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TabOverflow {
    /// Horizontal tabs share the strip equally, from `max_width` down to `min_width`, then the
    /// strip scrolls sideways with a `fade_width` linear fade at each edge while anything is
    /// past it (Desktop's `titlebar-tabs-fade-*`). Pinned tabs keep `pinned_width`. When
    /// `min_width` exceeds `max_width` (or `max_width` is NaN), `min_width` wins; a NaN
    /// `min_width` leaves the lower bound open while still capping at `max_width`.
    ShrinkThenScroll { min_width: f32, max_width: f32, pinned_width: f32, fade_width: f32 },
    /// Vertically, full-width rows that scroll with top and bottom edges feathering up to
    /// `fade_width` (Desktop's `--vertical-tabs-fade-*`). Horizontally, unpinned tabs size to
    /// their intrinsic label width (reserving the close/status slot at rest on closable or
    /// status-bearing tabs) clamped to [`TabStrip::tab_min_width`](super::TabStrip::tab_min_width)
    /// and [`TabStrip::tab_max_width`](super::TabStrip::tab_max_width) (defaulting to
    /// [`Self::HORIZONTAL_DEFAULT`]'s bounds), with pinned tabs at
    /// [`TabStrip::pinned_tab_width`](super::TabStrip::pinned_tab_width), scrolling sideways with
    /// `fade_width` linear fades when full.
    Scroll { fade_width: f32 },
}

impl TabOverflow {
    /// OpenCode's titlebar tabs: 28 to 224 points, pinned 36, 24 point fades.
    pub const HORIZONTAL_DEFAULT: Self = Self::ShrinkThenScroll { min_width: 28.0, max_width: 224.0, pinned_width: 36.0, fade_width: 24.0 };
    /// OpenCode's side tabs: 16 point fades.
    pub const VERTICAL_DEFAULT: Self = Self::Scroll { fade_width: 16.0 };
    /// Minimum horizontal tab width at large text (points at text scale 1); see [`TabStrip::title_floor`](super::TabStrip::title_floor).
    pub const TITLE_FLOOR: f32 = 96.0;

    /// Raises `ShrinkThenScroll::min_width` toward `floor * scale` between text scale `1.0` and `1.3`.
    pub fn with_title_floor(self, floor: f32, scale: f32) -> Self {
        let Self::ShrinkThenScroll { min_width, max_width, pinned_width, fade_width } = self else { return self };
        if !scale.is_finite() || !floor.is_finite() || min_width.is_nan() {
            return self;
        }
        let ramp = ((scale - 1.0) / 0.3).clamp(0.0, 1.0);
        if ramp <= 0.0 {
            return self;
        }
        let raised = min_width + (floor.max(0.0) * scale - min_width) * ramp;
        Self::ShrinkThenScroll { min_width: min_width.max(raised), max_width, pinned_width, fade_width }
    }

    pub fn density_for(width: f32) -> TabDensity {
        if width <= 44.0 {
            TabDensity::IconOnly
        } else if width <= 64.0 {
            TabDensity::Compact
        } else {
            TabDensity::Full
        }
    }

    /// The width of each unpinned tab when `unpinned` of them and `pinned` pinned ones share
    /// `available` points with `gap` between each: equal shares between the policy's bounds.
    /// Past the minimum the tabs overflow and the strip scrolls. When `min_width` exceeds
    /// `max_width` (or `max_width` is NaN), `min_width` wins; a NaN `min_width` leaves the lower
    /// bound open. `f32::INFINITY` for `Scroll`.
    pub fn tab_width(&self, available: f32, unpinned: usize, pinned: usize, gap: f32) -> f32 {
        let Self::ShrinkThenScroll { min_width, max_width, pinned_width, .. } = *self else { return f32::INFINITY };
        rune_headless::tab_strip::shrink_tab_width(available, unpinned, pinned, pinned_width, min_width, max_width, gap)
    }

    pub(super) fn fade(&self) -> f32 {
        match *self {
            Self::ShrinkThenScroll { fade_width, .. } | Self::Scroll { fade_width } => fade_width,
        }
    }
}

/// A tab's status mark, in the slot its close button takes under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TabItemStatus {
    /// Working: the busy indicator ([`TabStrip::busy_indicator`](super::TabStrip::busy_indicator)), shown on the active tab too.
    Busy,
    /// Waiting on the user: a warning dot.
    Attention,
    /// Something new: an accent dot.
    Unread,
    /// Something new that failed: a danger dot.
    Failed,
    /// Recently saved: a success check in the close slot.
    Saved,
}

/// A drop that moved tab `id` from index `from` to `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabReorder {
    pub id: String,
    pub from: usize,
    pub to: usize,
}

/// A drop that landed tab `id` onto another tab `target_id`
/// ([`TabStrip::on_drop_onto`](super::TabStrip::on_drop_onto)).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TabDropOnto {
    pub id: String,
    pub index: usize,
    pub target_id: String,
    pub target_index: usize,
}

/// A tab dragged off the strip and released: the app opens it in a window of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct TabTearOut {
    pub id: String,
    pub index: usize,
    /// Pointer travel since the press, in points.
    pub offset: [f32; 2],
    /// Where it was released, in window points.
    pub window_point: Option<[f32; 2]>,
    /// The same point on the desktop in physical pixels (`Drag::screen_point`), for placing the
    /// new window under the pointer. `None` headless.
    pub screen_point: Option<(i32, i32)>,
}

/// The pointer moving a torn-out tab, or bringing it back to the strip (`torn` false), while
/// the button is still down: the app can open the tab's window now and move it with the
/// pointer, so the drag carries on in the new window ([`TabDragState::hand_off`](super::TabDragState::hand_off)).
#[derive(Clone, Debug, PartialEq)]
pub struct TabTearMove {
    pub id: String,
    pub index: usize,
    /// Off the strip; false once the tab came back within the reattach distance.
    pub torn: bool,
    /// Where the press landed in the tab, in points from its top-left: where the pointer sits
    /// in the tab the new window shows.
    pub grab: [f32; 2],
    /// The pointer in window points.
    pub window_point: [f32; 2],
    /// The pointer on the desktop in physical pixels. `None` headless.
    pub screen_point: Option<(i32, i32)>,
}

/// What a strip knows of a tab it may not build ([`TabStrip::lazy_tabs`](super::TabStrip::lazy_tabs)):
/// its id, and what sets its length along the strip and keeps it built. Construct via
/// [`TabSlot::new`] and chainable builder methods; fields remain `pub` for reads and mutation.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct TabSlot<'a> {
    pub id: Cow<'a, str>,
    pub pinned: bool,
    /// It has a subtitle ([`TabItem::subtitle`](super::TabItem::subtitle)): a vertical row of 45 points.
    pub two_line: bool,
    /// Built wherever the strip has scrolled: its menu is open, or it's being renamed.
    pub keep: bool,
    /// Explicit unshrunk horizontal width in points in place of measuring the tab's title in
    /// content-width modes ([`TabOverflow::Scroll`] and [`TabOverflow::ShrinkThenScroll`] with
    /// [`TabStrip::intrinsic_widths`](super::TabStrip::intrinsic_widths)), clamped to the strip's
    /// min and max bounds. Negative and non-finite values clamp to `0.0` before bound clamping.
    /// Ignored on pinned tabs, vertical strips, and equal-width `ShrinkThenScroll`. When `Some`,
    /// overrides any cached natural width for unbuilt tabs past [`BAND_PAST`](super::BAND_PAST).
    pub width: Option<f32>,
}

impl<'a> TabSlot<'a> {
    /// Creates a slot descriptor for `id` (`pinned`, `two_line`, and `keep` default to `false`;
    /// `width` defaults to `None`).
    pub fn new(id: impl Into<Cow<'a, str>>) -> Self {
        Self { id: id.into(), pinned: false, two_line: false, keep: false, width: None }
    }
    /// Marks the tab as pinned at the start of the strip.
    pub fn pinned(mut self, pinned: bool) -> Self { self.pinned = pinned; self }
    /// Marks the tab as having a subtitle (45-point vertical row).
    pub fn two_line(mut self, two_line: bool) -> Self { self.two_line = two_line; self }
    /// Keeps the tab built regardless of scroll position (e.g. open menu or inline rename).
    pub fn keep(mut self, keep: bool) -> Self { self.keep = keep; self }
    /// Sets the tab's explicit unshrunk horizontal width in points so unbuilt tabs in lazy strips
    /// reserve matching space. Negative and non-finite values clamp to `0.0` before clamping to
    /// the strip's min and max bounds.
    pub fn width(mut self, points: f32) -> Self {
        self.width = Some(crate::tokens::metrics::non_neg(points));
        self
    }
}

/// A tab strip's words for assistive technology ([`TabStrip::words`](super::TabStrip::words)):
/// the close button's name and each status a tab's mark shows, said after the tab's title.
#[derive(Clone, Copy, Debug)]
pub struct TabWords {
    pub close: &'static str,
    pub busy: &'static str,
    pub attention: &'static str,
    pub unread: &'static str,
    pub failed: &'static str,
    pub saved: &'static str,
}

impl Default for TabWords {
    fn default() -> Self {
        TabWords { close: "Close tab", busy: "Working", attention: "Needs attention", unread: "Unread", failed: "Failed", saved: "Saved" }
    }
}

/// A drop that moved tab group `id` across the strip ([`TabStrip::on_group_reorder`](super::TabStrip::on_group_reorder)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroupReorder {
    /// The dragged group's id.
    pub id: String,
    /// Original contiguous tab range (`start..end`) owned by the group.
    pub from: Range<usize>,
    /// Destination start index in the tab list after draining `from`:
    /// `let moved: Vec<_> = tabs.drain(r.from.clone()).collect(); tabs.splice(r.to..r.to, moved);`
    pub to: usize,
    /// Original 0-based index among the strip's groups (in strip order).
    pub from_group: usize,
    /// Destination 0-based index among the strip's groups after removing `from_group`.
    pub to_group: usize,
    /// Ordered member tab IDs belonging to the group.
    pub tab_ids: Vec<String>,
}

/// A tab group dragged off the strip and released ([`TabStrip::on_group_tear_out`](super::TabStrip::on_group_tear_out)):
/// the app opens the group in a window of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct TabGroupTearOut {
    pub id: String,
    pub range: Range<usize>,
    /// Ordered member tab IDs belonging to the group.
    pub tab_ids: Vec<String>,
    /// Pointer travel since the press, in points.
    pub offset: [f32; 2],
    /// Where it was released, in window points.
    pub window_point: Option<[f32; 2]>,
    /// The same point on the desktop in physical pixels (`Drag::screen_point`), for placing the
    /// new window under the pointer. `None` headless.
    pub screen_point: Option<(i32, i32)>,
}

/// The pointer moving a torn-out tab group, or bringing it back to the strip (`torn` false),
/// while the button is still down ([`TabStrip::on_group_tear_move`](super::TabStrip::on_group_tear_move)):
/// the app can open the group's window now and move it with the pointer, handing off with
/// [`TabDragState::hand_off`](super::TabDragState::hand_off).
#[derive(Clone, Debug, PartialEq)]
pub struct TabGroupTearMove {
    pub id: String,
    pub range: Range<usize>,
    /// Ordered member tab IDs belonging to the group.
    pub tab_ids: Vec<String>,
    /// Off the strip; false once the group came back within the reattach distance.
    pub torn: bool,
    /// Where the press landed in the group header, in points from its top-left.
    pub grab: [f32; 2],
    /// The pointer in window points.
    pub window_point: [f32; 2],
    /// The pointer on the desktop in physical pixels. `None` headless.
    pub screen_point: Option<(i32, i32)>,
}
