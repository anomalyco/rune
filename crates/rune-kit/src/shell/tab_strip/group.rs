//! Tab groups for [`TabStrip`](super::TabStrip): normalizing group ranges, partitioning the
//! strip into draggable units (groups + ungrouped tabs), building draggable group headers and
//! layered tear-out ghosts, and driving group drag gestures.

use std::ops::Range;
use std::rc::Rc;

use rune::{Anim, Color, Drag, El, MotionIntent, Spring, Tx, col, el, row};

use super::auto_scroll;
use super::drag::{Release, TabDragState, TearOutSpec};
use super::layout::{Strip, TabBind};
use super::TabGroupTearMove;
use crate::Kit;

/// A wrapper around a built group header (context menu, hover card anchor).
pub(super) type GroupWrap = Box<dyn FnOnce(El) -> El + 'static>;

/// Internal payload of [`TabGroup`](super::TabGroup).
pub(super) struct TabGroupCore {
    pub id: String,
    pub range: Range<usize>,
    pub header: El,
    pub header_length: f32,
    pub collapsed: bool,
    pub color: Option<Color>,
    pub tab_ids: Option<Vec<String>>,
    pub wrap: Option<GroupWrap>,
}

/// One top-level draggable unit in the unpinned strip: either an ungrouped tab or a whole group
/// (header + all member tabs, whether expanded or collapsed).
#[derive(Clone, Debug, PartialEq)]
pub(super) struct StripUnit {
    pub tab_range: Range<usize>,
    pub group_index: Option<usize>,
    /// Visual length of the whole unit along the strip axis, including its trailing gap.
    pub span: f32,
}

/// A group's drag geometry and lane bounds (all unpinned units it may reorder across).
#[derive(Clone, Debug)]
pub(super) struct GroupLane {
    pub id: String,
    pub group_index: usize,
    pub unit_index: usize,
    /// Unit range this group may reorder within: `lo_unit..hi_unit`.
    pub lo_unit: usize,
    pub hi_unit: usize,
    pub range: Range<usize>,
    pub tab_ids: Vec<String>,
    pub header_pitch: f32,
    pub drag_span: f32,
    pub units: Rc<[StripUnit]>,
    pub tear: Option<TearOutSpec>,
}

impl GroupLane {
    /// Minimum clamped travel along the strip (dragging to `lo_unit`).
    pub(super) fn min_delta(&self) -> f32 {
        -self.units[self.lo_unit..self.unit_index].iter().map(|u| u.span).sum::<f32>()
    }

    /// Maximum clamped travel along the strip (dragging to `hi_unit - 1`).
    pub(super) fn max_delta(&self) -> f32 {
        self.units[(self.unit_index + 1)..self.hi_unit].iter().map(|u| u.span).sum::<f32>()
    }

    /// Whether `along` is still over the group's strip lane (within one header pitch of either
    /// end), used to decide when a torn-out group reattaches.
    pub(super) fn over(&self, along: f32) -> bool {
        let margin = self.header_pitch.max(1.0);
        (self.min_delta() - margin..=self.max_delta() + margin).contains(&along)
    }

    /// Resolves a pointer travel `along` into `(to_unit, clamped_delta, to_tab, to_group)`.
    ///
    /// Crossing a neighbour unit happens when `delta` reaches half that unit's visual span past
    /// all previously crossed units — monotonic and hysteresis-free across variable-width groups
    /// and ungrouped tabs, never splitting another group.
    pub(super) fn resolve(&self, along: f32) -> (usize, f32, usize, usize) {
        let delta = along.clamp(self.min_delta().min(0.0), self.max_delta().max(0.0));
        let mut to_unit = self.unit_index;
        if delta > 0.0 {
            let mut acc = 0.0;
            for u in (self.unit_index + 1)..self.hi_unit {
                let span = self.units[u].span;
                if delta >= acc + span * 0.5 {
                    acc += span;
                    to_unit = u;
                } else {
                    break;
                }
            }
        } else if delta < 0.0 {
            let mut acc = 0.0;
            for u in (self.lo_unit..self.unit_index).rev() {
                let span = self.units[u].span;
                if delta <= -(acc + span * 0.5) {
                    acc += span;
                    to_unit = u;
                } else {
                    break;
                }
            }
        }
        let (to_tab, to_group) = self.destination(to_unit);
        (to_unit, delta, to_tab, to_group)
    }

    /// Maps a destination unit index `to_unit` to `(to_tab, to_group)`:
    /// - `to_tab`: start index in the tab list after draining `self.range`
    /// - `to_group`: index among the strip's groups after removing `self.group_index`
    fn destination(&self, to_unit: usize) -> (usize, usize) {
        if to_unit == self.unit_index {
            (self.range.start, self.group_index)
        } else if to_unit > self.unit_index {
            let passed_groups = self.units[(self.unit_index + 1)..=to_unit]
                .iter()
                .filter(|u| u.group_index.is_some())
                .count();
            let to_tab = self.units[to_unit].tab_range.end.saturating_sub(self.range.len());
            (to_tab, self.group_index + passed_groups)
        } else {
            let passed_groups = self.units[to_unit..self.unit_index]
                .iter()
                .filter(|u| u.group_index.is_some())
                .count();
            let to_tab = self.units[to_unit].tab_range.start;
            (to_tab, self.group_index.saturating_sub(passed_groups))
        }
    }
}

/// Groups normalized against the strip's tab slots, before horizontal tab width is computed.
pub(super) struct PreparedGroups {
    pub groups: Vec<TabGroupCore>,
    pub pads: Vec<[f32; 2]>,
    pub tab_ids: Vec<Vec<String>>,
    /// Which group (index into `groups`) each tab belongs to, if any.
    pub tab_group: Vec<Option<usize>>,
    /// Tabs hidden because their owning group is collapsed.
    pub hidden: Vec<bool>,
    /// Extra strip room taken by group headers at each tab index (`0..=count`).
    pub header_room: Vec<f32>,
    /// Group start/end boundaries (`0..=count`) that confine single-tab reorders.
    pub boundaries: Vec<bool>,
}

impl PreparedGroups {
    pub(super) fn prepare(
        mut groups: Vec<TabGroupCore>,
        slots: &[super::TabSlot<'_>],
        pinned: usize,
        gap: f32,
        vertical: bool,
        has_breaks_before: &[bool],
    ) -> Self {
        let count = slots.len();
        for g in &mut groups {
            let start = g.range.start.clamp(pinned, count);
            let end = g.range.end.clamp(start, count);
            g.range = start..end;
            g.header_length = g.header_length.max(0.0);
        }
        groups.sort_by_key(|g| (g.range.start, g.range.end));
        // Enforce strictly non-overlapping group ranges defensively.
        let mut cursor = pinned;
        for g in &mut groups {
            let start = g.range.start.max(cursor);
            let end = g.range.end.max(start);
            g.range = start..end;
            cursor = end;
        }

        let mut tab_group = vec![None; count];
        let mut hidden = vec![false; count];
        let mut boundaries = vec![false; count + 1];
        let mut tab_ids = Vec::with_capacity(groups.len());

        for (gi, g) in groups.iter().enumerate() {
            boundaries[g.range.start] = true;
            boundaries[g.range.end] = true;
            for i in g.range.clone() {
                tab_group[i] = Some(gi);
                if g.collapsed {
                    hidden[i] = true;
                }
            }
            let ids = match &g.tab_ids {
                Some(explicit) => explicit.clone(),
                None => slots[g.range.clone()].iter().map(|s| s.id.to_string()).collect(),
            };
            tab_ids.push(ids);
        }

        let last_group = groups.len().saturating_sub(1);
        let pads: Vec<[f32; 2]> = groups
            .iter()
            .enumerate()
            .map(|(n, g)| {
                if vertical {
                    let before_any = n > 0 || g.range.start > 0 || has_breaks_before[..=g.range.start].iter().any(|&b| b);
                    let after_any = n < last_group
                        || (g.range.start..count).any(|i| !hidden[i])
                        || has_breaks_before[g.range.start + 1..].iter().any(|&b| b);
                    [if before_any { gap / 2.0 } else { 0.0 }, if after_any { gap / 2.0 } else { 0.0 }]
                } else {
                    [0.0, gap]
                }
            })
            .collect();

        let mut header_room = vec![0.0f32; count + 1];
        for (g, pad) in groups.iter().zip(&pads) {
            header_room[g.range.start] += pad[0] + g.header_length + pad[1];
        }

        PreparedGroups { groups, pads, tab_ids, tab_group, hidden, header_room, boundaries }
    }

    /// Partitions the unpinned strip into draggable units and builds each group's drag lane.
    pub(super) fn layout(
        &self,
        pitches: &[f32],
        pinned: usize,
        broken: &[bool],
        gap: f32,
        tear: Option<TearOutSpec>,
    ) -> GroupLayout {
        let count = pitches.len();
        let mut units: Vec<StripUnit> = Vec::new();
        let mut tab_unit: Vec<Option<usize>> = vec![None; count];
        let mut group_unit: Vec<usize> = vec![0; self.groups.len()];

        let mut next_group = 0usize;
        let mut i = pinned;
        while i <= count {
            while next_group < self.groups.len() && self.groups[next_group].range.start == i {
                let g = &self.groups[next_group];
                let u_idx = units.len();
                group_unit[next_group] = u_idx;
                let members_span: f32 = g.range.clone().map(|j| pitches[j]).sum();
                let header_pitch = g.header_length + gap;
                units.push(StripUnit {
                    tab_range: g.range.clone(),
                    group_index: Some(next_group),
                    span: header_pitch + members_span,
                });
                for j in g.range.clone() {
                    tab_unit[j] = Some(u_idx);
                }
                i = g.range.end;
                next_group += 1;
                // Continue checking for additional groups starting at the updated `i`.
            }
            if i >= count {
                break;
            }
            // Tab `i` is ungrouped.
            let u_idx = units.len();
            units.push(StripUnit { tab_range: i..(i + 1), group_index: None, span: pitches[i] });
            tab_unit[i] = Some(u_idx);
            i += 1;
        }

        let units_rc: Rc<[StripUnit]> = Rc::from(units);
        let total_units = pinned + units_rc.len();
        let group_tear = tear.filter(|t| total_units > 1 || t.lone);

        // An explicit TabBreak at index `b` acts as a barrier between unit `u - 1` and `u`
        // when `units[u - 1]` started strictly before `b` and `units[u]` starts at `b`.
        let mut barrier = vec![false; units_rc.len()];
        for u in 1..units_rc.len() {
            let b = units_rc[u].tab_range.start;
            if units_rc[u - 1].tab_range.start < b && broken[b] {
                barrier[u] = true;
            }
        }

        let lanes: Vec<GroupLane> = self
            .groups
            .iter()
            .enumerate()
            .map(|(gi, g)| {
                let u_idx = group_unit[gi];
                let lo_unit = (0..=u_idx).rev().find(|&u| barrier[u]).unwrap_or(0);
                let hi_unit = ((u_idx + 1)..units_rc.len()).find(|&u| barrier[u]).unwrap_or(units_rc.len());
                GroupLane {
                    id: g.id.clone(),
                    group_index: gi,
                    unit_index: u_idx,
                    lo_unit,
                    hi_unit,
                    range: g.range.clone(),
                    tab_ids: self.tab_ids[gi].clone(),
                    header_pitch: g.header_length + gap,
                    drag_span: units_rc[u_idx].span,
                    units: units_rc.clone(),
                    tear: group_tear,
                }
            })
            .collect();

        GroupLayout { tab_unit, lanes }
    }
}

pub(super) struct GroupLayout {
    pub tab_unit: Vec<Option<usize>>,
    pub lanes: Vec<GroupLane>,
}

/// Bind context passed from `layout` to `TabBind::bind_group_header`.
pub(super) struct GroupBindCtx<'a> {
    pub lane: GroupLane,
    pub vertical: bool,
    pub scroll_key: &'a str,
    pub auto: &'a Rc<auto_scroll::View>,
}

pub(super) struct GroupDragTarget {
    pub lane: GroupLane,
    pub vertical: bool,
    pub scroll: String,
    pub auto: Rc<auto_scroll::View>,
}

pub(super) fn drag_down(drag: &mut TabDragState, t: &GroupDragTarget, d: &Drag, tx: &mut Tx) {
    drag.press_group(&t.lane, [d.x, d.y], auto_scroll::offset(&t.auto, t.vertical));
    tx.live_only();
}

pub(super) fn drag_move(
    drag: &mut TabDragState,
    t: &GroupDragTarget,
    d: &Drag,
    can_reorder: bool,
    want_tear_move: bool,
    tx: &mut Tx,
) -> Option<TabGroupTearMove> {
    drag.note_travel([d.dx, d.dy]);
    if !can_reorder && t.lane.tear.is_none() {
        tx.live_only();
        return None;
    }
    if drag.reordering() {
        auto_scroll::step(&t.auto, &t.scroll, t.vertical, d, tx);
    }
    let scrolled = drag.scrolled_since(auto_scroll::offset(&t.auto, t.vertical));
    let (dx, dy) = (d.dx, d.dy);
    let (along, across) = if t.vertical { (dy + scrolled, dx) } else { (dx + scrolled, dy) };
    let was_torn = drag.torn_out();
    if drag.follow_group(&t.lane, along, across, [dx, dy]) {
        tx.animated();
    }
    let torn = drag.torn_out();
    (want_tear_move && (torn || was_torn)).then(|| TabGroupTearMove {
        id: t.lane.id.clone(),
        range: t.lane.range.clone(),
        tab_ids: t.lane.tab_ids.clone(),
        torn,
        grab: drag.grab(),
        window_point: d.window_point(),
        screen_point: d.screen_point(),
    })
}

pub(super) fn drag_up(drag: &mut TabDragState, d: &Drag, tx: &mut Tx) -> Release {
    drag.note_travel([d.dx, d.dy]);
    let on_header = (0.0..=d.w).contains(&d.x) && (0.0..=d.h).contains(&d.y);
    let release = drag.release(d.cancelled(), on_header, false);
    if matches!(release, Release::Click) {
        tx.live_only();
    } else {
        tx.animated();
    }
    release
}

/// Builds a group header wrapper and optionally returns a header clone for a layered tear-out
/// ghost.
pub(super) fn build_header(
    g: TabGroupCore,
    pad: [f32; 2],
    lane: GroupLane,
    vertical: bool,
    st: &Strip,
    bind: &dyn TabBind,
    k: &Kit,
) -> (El, Option<El>) {
    let unit = lane.unit_index;
    let lifted = st.drag.dragging_group_unit() == Some(unit);
    let torn = lifted && st.drag.torn_out();
    let shift = st.drag.header_shift(unit, g.range.start, vertical);
    let reordering = st.drag.gap_open() || st.drag.reordering_or_pressed();

    let ghost_header = (torn && st.layered && !st.drag.handed_off()).then(|| g.header.clone());

    let mut wrap = if vertical {
        el().key(format!("g-{}", g.id)).w_full().pt(pad[0]).pb(pad[1])
    } else {
        row().key(format!("g-{}", g.id)).h(st.row_height).center_y()
    };
    wrap = wrap
        .motion(if reordering { st.spring } else { rune_motion::motion::REFLOW })
        .offset(shift[0], shift[1])
        .child(g.header);

    if torn && bind.has_access() {
        let place = el()
            .key(format!("{}-anchor", st.list_key))
            .pin(Some(0.0), Some(pad[0]), Some(0.0), None)
            .h(if vertical { g.header_length } else { st.row_height })
            .a11y_hidden();
        wrap = wrap.child(bind.bind_torn_anchor(place));
    }
    if lifted {
        wrap = wrap.raise().offset_motion(Anim::INSTANT);
    }
    if torn && st.drag.handed_off() {
        wrap = wrap.opacity(0.0).opacity_motion(Spring::NONE).motion_intent(MotionIntent::CUT);
    } else if ghost_header.is_some() {
        wrap = wrap.opacity(0.0).opacity_motion(Spring::NONE).offset(0.0, 0.0).motion_intent(MotionIntent::CUT);
    } else if torn {
        wrap = k.elevate(
            wrap.scale(1.03).scale_motion(rune_motion::motion::MORPH).motion_intent(MotionIntent::OVERSHOOT),
            &k.elevation.floating,
        );
    }

    wrap = bind.bind_group_header(
        wrap,
        GroupBindCtx { lane, vertical, scroll_key: &st.scroll_key, auto: &st.auto },
    );
    if let Some(f) = g.wrap {
        wrap = f(wrap);
    }
    (wrap, ghost_header)
}

/// Builds the single floating ghost for a torn-out group in a layered strip: its header chip plus
/// any visible member tab pills, anchored over the header's place and following the pointer.
pub(super) fn build_ghost(
    header: El,
    members: Vec<El>,
    offset: [f32; 2],
    vertical: bool,
    st: &Strip,
    k: &Kit,
) -> El {
    let body = if vertical {
        col().gap(st.gap).child(header).children(members)
    } else {
        row().gap(st.gap).center_y().child(header).children(members)
    };
    let anchor_h = if vertical { st.drag.lifted_rect().map_or(st.row_height, |r| r[3]) } else { st.row_height };
    let float = el()
        .key(format!("{}-ghost", st.list_key))
        .child(body)
        .a11y_hidden()
        .anchored(format!("{}-anchor", st.list_key), rune::Side::Bottom, rune::Align::Start, -anchor_h)
        .offset(offset[0], offset[1])
        .offset_motion(Anim::INSTANT);
    k.elevate(
        float.scale(1.03).scale_motion(rune_motion::motion::MORPH).motion_intent(MotionIntent::OVERSHOOT),
        &k.elevation.floating,
    )
}
