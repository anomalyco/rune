//! Tab groups for [`TabStrip`](super::TabStrip): normalizing group ranges, partitioning the
//! strip into draggable units (groups + ungrouped tabs), building draggable group headers and
//! layered tear-out ghosts, and driving group drag gestures.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use rune::{Anim, Color, Direction, Drag, El, MotionIntent, Spring, Tx, col, el, row};

use super::auto_scroll::{self, GroupSnapshot};
use super::drag::{Release, TabDragState, TearOutSpec};
use super::layout::{SlotRef, Strip, TabBind};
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
    pub slop: f32,
}

impl GroupLane {
    fn spans(&self) -> Vec<f32> {
        self.units.iter().map(|u| u.span).collect()
    }

    /// Whether `along` is still over the group's strip lane (within one header pitch of either
    /// end), used to decide when a torn-out group reattaches.
    pub(super) fn over(&self, along: f32) -> bool {
        let spans = self.spans();
        let (min_d, max_d) = rune_headless::tab_strip::lane_delta_bounds(&spans, self.unit_index, self.lo_unit, self.hi_unit);
        rune_headless::tab_strip::is_over_lane(along, min_d, max_d, self.header_pitch)
    }

    /// Resolves a pointer travel `along` into `(to_unit, clamped_delta, to_tab, to_group)`.
    ///
    /// Crossing a neighbour unit happens when `delta` reaches half that unit's visual span past
    /// all previously crossed units — monotonic and hysteresis-free across variable-width groups
    /// and ungrouped tabs, never splitting another group.
    pub(super) fn resolve(&self, along: f32) -> (usize, f32, usize, usize) {
        let spans = self.spans();
        let (to_unit, delta) = rune_headless::tab_strip::resolve_reorder_slot(&spans, self.unit_index, self.lo_unit, self.hi_unit, along);
        let (to_tab, to_group) = self.destination(to_unit);
        (to_unit, delta, to_tab, to_group)
    }

    /// Maps a destination unit index `to_unit` to `(to_tab, to_group)`:
    /// - `to_tab`: start index in the tab list after draining `self.range`
    /// - `to_group`: index among the strip's groups after removing `self.group_index`
    fn destination(&self, to_unit: usize) -> (usize, usize) {
        let ranges: Vec<Range<usize>> = self.units.iter().map(|u| u.tab_range.clone()).collect();
        let is_group: Vec<bool> = self.units.iter().map(|u| u.group_index.is_some()).collect();
        rune_headless::tab_strip::group_reorder_destination(
            self.unit_index,
            to_unit,
            self.group_index,
            &self.range,
            &ranges,
            &is_group,
        )
    }
}

/// Maximum capacity (in entries) retained by each pooled [`TabStripScratch`] buffer between
/// builds so a single oversized strip cannot pin idle heap slack.
pub(super) const TAB_STRIP_SCRATCH_MAX_CAP: usize = 256;

/// Reusable per-build scratch buffers for [`super::layout::TabStripCore::assemble`] and
/// [`PreparedGroups`].
pub(super) struct TabStripScratch {
    pub(super) broken: Vec<bool>,
    pub(super) room: Vec<f32>,
    pub(super) barriers: Vec<bool>,
    /// Where each built tab's element is in `tabs`.
    pub(super) at_child: Vec<Option<usize>>,
    pub(super) group_starts: Vec<bool>,
    pub(super) has_after: Vec<bool>,
    pub(super) ranges: Vec<Range<usize>>,
    pub(super) barrier: Vec<bool>,
    pub(super) group_unit: Vec<usize>,
    pub(super) group_prefix: Vec<usize>,
    pub(super) snap_allow: Vec<bool>,
    pub(super) snap_partitions: Vec<(usize, usize)>,
    pub(super) pads: Vec<[f32; 2]>,
    pub(super) natural_widths: Vec<f32>,
    pub(super) widths: Vec<f32>,
    pub(super) pitches: Vec<f32>,
    pub(super) built: Vec<bool>,
    pub(super) group_colors: Vec<Option<Color>>,
    pub(super) key_buf: String,
}

rune_core::tls::thread_local! {
    static TAB_STRIP_SCRATCH: RefCell<TabStripScratch> = {
        rune::register_thread_rest_hook(clear_tab_strip_scratch);
        rune::register_thread_trim_hook(clear_tab_strip_scratch);
        RefCell::new(TabStripScratch::new())
    };
}

#[inline]
fn reset_scratch_vec<T>(buf: &mut Vec<T>) {
    buf.clear();
    if buf.capacity() > TAB_STRIP_SCRATCH_MAX_CAP {
        buf.shrink_to(TAB_STRIP_SCRATCH_MAX_CAP);
    }
}

#[inline]
fn reset_scratch_str(buf: &mut String) {
    buf.clear();
    if buf.capacity() > TAB_STRIP_SCRATCH_MAX_CAP {
        buf.shrink_to(TAB_STRIP_SCRATCH_MAX_CAP);
    }
}

#[inline]
fn release_scratch_vec<T>(buf: &mut Vec<T>) {
    *buf = Vec::new();
}

#[inline]
fn reset_fill<T: Copy>(buf: &mut Vec<T>, len: usize, val: T) {
    buf.clear();
    buf.resize(len, val);
}

impl TabStripScratch {
    const fn new() -> Self {
        Self {
            broken: Vec::new(),
            room: Vec::new(),
            barriers: Vec::new(),
            at_child: Vec::new(),
            group_starts: Vec::new(),
            has_after: Vec::new(),
            ranges: Vec::new(),
            barrier: Vec::new(),
            group_unit: Vec::new(),
            group_prefix: Vec::new(),
            snap_allow: Vec::new(),
            snap_partitions: Vec::new(),
            pads: Vec::new(),
            natural_widths: Vec::new(),
            widths: Vec::new(),
            pitches: Vec::new(),
            built: Vec::new(),
            group_colors: Vec::new(),
            key_buf: String::new(),
        }
    }

    /// Clears scratch buffers populated before the strip slot count is resolved.
    pub(super) fn init_entry(&mut self) {
        self.snap_allow.clear();
        self.natural_widths.clear();
        self.key_buf.clear();
    }

    pub(super) fn init_layout(&mut self, count: usize) {
        reset_fill(&mut self.broken, count + 1, false);
        reset_fill(&mut self.room, count + 1, 0.0);
        self.barriers.clear();
        self.barriers.reserve(count + 1);
        reset_fill(&mut self.at_child, count, None);
        reset_fill(&mut self.group_starts, count + 1, false);
        reset_fill(&mut self.has_after, count, false);
        self.snap_partitions.clear();
        self.pads.clear();
        self.widths.clear();
        self.pitches.clear();
        self.built.clear();
        self.group_colors.clear();
    }

    fn finish(&mut self) {
        reset_scratch_vec(&mut self.broken);
        reset_scratch_vec(&mut self.room);
        reset_scratch_vec(&mut self.barriers);
        reset_scratch_vec(&mut self.at_child);
        reset_scratch_vec(&mut self.group_starts);
        reset_scratch_vec(&mut self.has_after);
        reset_scratch_vec(&mut self.ranges);
        reset_scratch_vec(&mut self.barrier);
        reset_scratch_vec(&mut self.group_unit);
        reset_scratch_vec(&mut self.group_prefix);
        reset_scratch_vec(&mut self.snap_allow);
        reset_scratch_vec(&mut self.snap_partitions);
        reset_scratch_vec(&mut self.pads);
        reset_scratch_vec(&mut self.natural_widths);
        reset_scratch_vec(&mut self.widths);
        reset_scratch_vec(&mut self.pitches);
        reset_scratch_vec(&mut self.built);
        reset_scratch_vec(&mut self.group_colors);
        reset_scratch_str(&mut self.key_buf);
    }

    fn release(&mut self) {
        release_scratch_vec(&mut self.broken);
        release_scratch_vec(&mut self.room);
        release_scratch_vec(&mut self.barriers);
        release_scratch_vec(&mut self.at_child);
        release_scratch_vec(&mut self.group_starts);
        release_scratch_vec(&mut self.has_after);
        release_scratch_vec(&mut self.ranges);
        release_scratch_vec(&mut self.barrier);
        release_scratch_vec(&mut self.group_unit);
        release_scratch_vec(&mut self.group_prefix);
        release_scratch_vec(&mut self.snap_allow);
        release_scratch_vec(&mut self.snap_partitions);
        release_scratch_vec(&mut self.pads);
        release_scratch_vec(&mut self.natural_widths);
        release_scratch_vec(&mut self.widths);
        release_scratch_vec(&mut self.pitches);
        release_scratch_vec(&mut self.built);
        release_scratch_vec(&mut self.group_colors);
        self.key_buf = String::new();
    }
}

struct TabStripScratchGuard<'a>(&'a mut TabStripScratch);

impl TabStripScratchGuard<'_> {
    #[inline]
    fn get_mut(&mut self) -> &mut TabStripScratch {
        self.0
    }
}

impl Drop for TabStripScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

pub(super) fn clear_tab_strip_scratch() {
    TAB_STRIP_SCRATCH
        .try_with(|c| {
            if let Ok(mut buf) = c.try_borrow_mut() {
                buf.release();
            }
        })
        .ok();
}

/// Runs `f` with the thread-local [`TabStripScratch`], falling back to a fresh local instance
/// when re-entered (for example from a lazy tab builder or group-header wrapper) or during
/// thread teardown. Always clears and shrinks each buffer back to
/// [`TAB_STRIP_SCRATCH_MAX_CAP`] on exit, including on unwind.
pub(super) fn with_tab_strip_scratch<R>(f: impl FnOnce(&mut TabStripScratch) -> R) -> R {
    let mut slot = Some(f);
    let result = TAB_STRIP_SCRATCH.try_with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let f = slot.take().expect("closure runs once");
        let mut scratch = TabStripScratchGuard(&mut guard);
        Some(f(scratch.get_mut()))
    });
    match result {
        Ok(Some(out)) => out,
        _ => {
            let mut local = TabStripScratch::new();
            let f = slot.expect("closure runs once");
            f(&mut local)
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
        slots: SlotRef<'_, '_>,
        pinned: usize,
        gap: f32,
        vertical: bool,
        has_breaks_before: &[bool],
        ranges: &mut Vec<Range<usize>>,
    ) -> Self {
        let count = slots.len();
        for g in &mut groups {
            let start = g.range.start.clamp(pinned, count);
            let end = g.range.end.clamp(start, count);
            g.range = start..end;
            g.header_length = g.header_length.max(0.0);
        }
        stable_sort_by_key(&mut groups, |g| (g.range.start, g.range.end));
        ranges.clear();
        ranges.extend(groups.iter().map(|g| g.range.clone()));
        rune_headless::tab_strip::normalize_group_ranges(ranges, pinned, count);
        for (g, r) in groups.iter_mut().zip(ranges.drain(..)) {
            g.range = r;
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
                None => g.range.clone().map(|i| slots.id(i).to_owned()).collect(),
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
        slop: f32,
        group_unit: &mut Vec<usize>,
        barrier: &mut Vec<bool>,
    ) -> GroupLayout {
        let count = pitches.len();
        let mut units: Vec<StripUnit> = Vec::new();
        let mut tab_unit: Vec<Option<usize>> = vec![None; count];
        reset_fill(group_unit, self.groups.len(), 0);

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
        reset_fill(barrier, units_rc.len(), false);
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
                let lo_unit = (0..=u_idx).rfind(|&u| barrier[u]).unwrap_or(0);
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
                    slop,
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

impl GroupLayout {
    /// Builds per-group snapshot metadata carrying live resolved member IDs and half-open slot and
    /// group reorder partitions bounded by pinned tabs and live [`TabBreak`](super::TabBreak)s.
    pub(super) fn snapshots(&self, group_prefix: &mut Vec<usize>) -> Vec<GroupSnapshot> {
        let Some(first) = self.lanes.first() else { return Vec::new() };
        let units = &first.units;
        group_prefix.clear();
        group_prefix.reserve(units.len() + 1);
        group_prefix.push(0usize);
        for u in units.iter() {
            let next = group_prefix[group_prefix.len() - 1] + usize::from(u.group_index.is_some());
            group_prefix.push(next);
        }
        self.lanes
            .iter()
            .map(|l| GroupSnapshot {
                id: l.id.clone(),
                range: l.range.clone(),
                tab_ids: l.tab_ids.clone(),
                slot_partition: (units[l.lo_unit].tab_range.start, units[l.hi_unit - 1].tab_range.end),
                group_partition: (group_prefix[l.lo_unit], group_prefix[l.hi_unit]),
            })
            .collect()
    }
}

/// Bind context passed from `layout` to `TabBind::bind_group_header`.
pub(super) struct GroupBindCtx<'a> {
    pub lane: GroupLane,
    pub vertical: bool,
    pub click_slop: Option<f32>,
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
    let rtl_x = !t.vertical && d.direction() == Direction::Rtl;
    drag.press_group(&t.lane, [d.x, d.y], auto_scroll::offset(&t.auto, t.vertical), rtl_x);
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
    let auto_scrolling = drag.reordering() && auto_scroll::step(&t.auto, &t.scroll, t.vertical, d, tx);
    let scrolled = drag.scrolled_since(auto_scroll::offset(&t.auto, t.vertical));
    let (dx, dy) = (d.dx, d.dy);
    let (along, across) = if t.vertical {
        (dy + scrolled, dx)
    } else if drag.is_rtl_x() {
        (-dx + scrolled, dy)
    } else {
        (dx + scrolled, dy)
    };
    let was_torn = drag.torn_out();
    let changed = drag.follow_group(&t.lane, along, across, [dx, dy]);
    let torn = drag.torn_out();
    let emit_tear = want_tear_move && (torn || was_torn);
    if changed {
        tx.animated();
    } else if !auto_scrolling && !emit_tear {
        tx.live_only();
    }
    emit_tear.then(|| TabGroupTearMove {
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
        el().key(["g-", g.id.as_str()].concat()).w_full().pt(pad[0]).pb(pad[1])
    } else {
        row().key(["g-", g.id.as_str()].concat()).h(st.row_height).center_y()
    };
    wrap = wrap
        .motion(if reordering { st.spring } else { rune_motion::motion::REFLOW })
        .offset(shift[0], shift[1])
        .child(g.header);

    if torn && bind.has_access() {
        let place = el()
            .key([st.list_key.as_str(), "-anchor"].concat())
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
        GroupBindCtx { lane, vertical, click_slop: st.drag_threshold, scroll_key: &st.scroll_key, auto: &st.auto },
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
    let rtl_x = !vertical && st.drag.is_rtl_x();
    let body = if vertical {
        col().gap(st.gap).child(header).children(members)
    } else {
        let row = row().gap(st.gap).center_y().child(header).children(members);
        if rtl_x { row.dir(Direction::Rtl) } else { row }
    };
    let anchor_h = if vertical { st.drag.lifted_rect().map_or(st.row_height, |r| r[3]) } else { st.row_height };
    let align = if rtl_x { rune::Align::End } else { rune::Align::Start };
    let float = el()
        .key([st.list_key.as_str(), "-ghost"].concat())
        .dir(Direction::Ltr)
        .child(body)
        .a11y_hidden()
        .anchored([st.list_key.as_str(), "-anchor"].concat(), rune::Side::Bottom, align, -anchor_h)
        .offset(offset[0], offset[1])
        .offset_motion(Anim::INSTANT);
    k.elevate(
        float.scale(1.03).scale_motion(rune_motion::motion::MORPH).motion_intent(MotionIntent::OVERSHOOT),
        &k.elevation.floating,
    )
}

/// Sorts `slice` stably by `key` without instantiating `driftsort` or `ipnsort`: already-sorted
/// slices exit with zero allocation; unsorted slices sort original indices via
/// [`rune_core::sort::small_sort_unstable_by`] with an index tie-breaker and apply the resulting
/// permutation in place.
pub(super) fn stable_sort_by_key<T, K: Ord>(slice: &mut [T], mut key: impl FnMut(&T) -> K) {
    if slice.is_sorted_by_key(&mut key) {
        return;
    }
    let mut order: Vec<usize> = (0..slice.len()).collect();
    rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| key(&slice[a]).cmp(&key(&slice[b])).then_with(|| a.cmp(&b)).is_lt());
    for start in 0..order.len() {
        let mut cur = start;
        while order[cur] != start {
            let next = order[cur];
            order[cur] = cur;
            slice.swap(cur, next);
            cur = next;
        }
        order[cur] = cur;
    }
}
