//! Cold-path and decoration-assembly helpers outlined out of [`super::TabStripCore::assemble_in`].

use std::iter::{Copied, Peekable, Zip};
use std::ops::Range;
use std::{slice, vec};

use rune::{Color, El, Transition, el};

use super::resolve::{self, BandCtx, MeasureSpec, SlotRef, TabSource};
use super::super::drag::{TabDragState, TearOutSpec};
use super::super::group::{GroupLane, GroupLayout, PreparedGroups, TabGroupCore, TabStripScratch};
use super::super::widths::{
    CacheEpoch, StripNaturalCache, apply_shrink_ratio, clamp_tab_width, mean_unpinned_width,
};
use super::super::{BAND_PAST, TabSlot, auto_scroll, group};
use super::{Build, ListKeyCtx, Strip, TabBind, TabBreakCore, TabItemCore};
use crate::Kit;

type PendingBreaks<'a> = Peekable<Zip<vec::IntoIter<TabBreakCore>, Copied<slice::Iter<'a, [f32; 2]>>>>;
type PendingGroups = Peekable<Zip<Zip<vec::IntoIter<TabGroupCore>, vec::IntoIter<[f32; 2]>>, vec::IntoIter<GroupLane>>>;

pub(super) struct LazyInit<'a> {
    pub list_key: &'a str, pub scroll_content: bool, pub content_width: bool, pub strip_drop_onto: bool, pub measure: MeasureSpec,
}

#[cold] #[inline(never)]
pub(super) fn init_lazy_source<'a>(
    slots: Vec<TabSlot<'a>>, mut build_fn: Build<'a>, init: LazyInit<'_>,
    nat_cache: &mut Option<StripNaturalCache>, s: &mut TabStripScratch, k: &Kit,
) -> (TabSource<'a>, bool, bool, bool) {
    if slots.len() <= BAND_PAST {
        let mut items = Vec::with_capacity(slots.len());
        for i in 0..slots.len() { items.push(build_fn(i)); }
        if init.content_width {
            s.natural_widths.extend(items.iter().zip(&slots).map(|(t, slot)| init.measure.measure(t, slot.width, k)));
        }
        s.snap_allow.extend(items.iter().map(|t| t.allow_drop_onto.unwrap_or(init.strip_drop_onto)));
        return (TabSource::Prebuilt { slots, items }, init.content_width, false, false);
    }
    if init.content_width {
        let epoch = CacheEpoch::new(k.text_scale(), init.measure.hover_none, init.measure.has_close, init.measure.font);
        let cache = StripNaturalCache::open(init.list_key, epoch, &slots);
        let bounds = (init.measure.bound_min_w, init.measure.bound_max_w, init.measure.bound_pinned_w);
        resolve::fill_lazy_content_widths(&slots, &cache, init.scroll_content, bounds, &mut s.key_buf, &mut s.natural_widths);
        s.snap_allow.resize(slots.len(), init.strip_drop_onto);
        *nat_cache = Some(cache);
        return (TabSource::Lazy { slots, build: build_fn }, true, true, true);
    }
    s.snap_allow.resize(slots.len(), init.strip_drop_onto);
    (TabSource::Lazy { slots, build: build_fn }, false, true, false)
}

#[inline(never)]
pub(super) fn measure_eager_widths(items: &[TabItemCore<'_>], measure: &MeasureSpec, k: &Kit, out: &mut Vec<f32>) {
    out.extend(items.iter().map(|t| measure.measure(t, None, k)));
}

/// Clamps, stably sorts, and computes per-break padding and reserved strip room.
#[cold] #[inline(never)]
pub(super) fn prepare_breaks(breaks: &mut [TabBreakCore], count: usize, vertical: bool, gap: f32, s: &mut TabStripScratch) {
    for b in breaks.iter_mut() { b.before = b.before.min(count); }
    if breaks.len() > 1 { group::stable_sort_by_key(breaks, |b| b.before); }
    let last_break = breaks.len().saturating_sub(1);
    s.pads.extend(breaks.iter().enumerate().map(|(n, b)| {
        if vertical {
            [if n > 0 || b.before > 0 { gap / 2.0 } else { 0.0 }, if n < last_break || b.before < count { gap / 2.0 } else { 0.0 }]
        } else {
            [0.0, gap]
        }
    }));
    for (b, pad) in breaks.iter().zip(s.pads.iter()) {
        s.broken[b.before] = true;
        s.room[b.before] += pad[0] + b.length + pad[1];
    }
}

#[cold] #[inline(never)]
pub(super) fn prepare_groups(
    groups: Vec<TabGroupCore>, slots: SlotRef<'_, '_>, pinned: usize, gap: f32, vertical: bool,
    broken: &[bool], ranges: &mut Vec<Range<usize>>,
) -> PreparedGroups {
    PreparedGroups::prepare(groups, slots, pinned, gap, vertical, broken, ranges)
}

#[inline(never)]
pub(super) fn reconcile_drag_slots(
    drag: &mut TabDragState, slots: SlotRef<'_, '_>, prepared: &PreparedGroups,
    partitions: &[(usize, usize)], broken: &[bool], pinned: usize,
) -> bool {
    drag.reconcile_slots(slots, prepared, partitions, broken, pinned)
}

#[cold] #[inline(never)]
pub(super) fn layout_groups(
    prepared: &PreparedGroups, pitches: &[f32], pinned: usize, broken: &[bool],
    drag_cfg: (f32, Option<TearOutSpec>, f32), scratch: (&mut Vec<usize>, &mut Vec<bool>),
) -> GroupLayout {
    prepared.layout(pitches, pinned, broken, drag_cfg.0, drag_cfg.1, drag_cfg.2, scratch.0, scratch.1)
}

#[cold] #[inline(never)]
pub(super) fn collect_group_meta(
    groups: &[TabGroupCore], layout: &GroupLayout, group_colors: &mut Vec<Option<Color>>,
    group_starts: &mut [bool], group_prefix: &mut Vec<usize>,
) -> Vec<auto_scroll::GroupSnapshot> {
    group_colors.extend(groups.iter().map(|g| g.color));
    let snaps = layout.snapshots(group_prefix);
    for g in groups { group_starts[g.range.start] = true; }
    snaps
}

pub(super) struct BandArgs<'a, 'b> {
    pub vertical: bool, pub viewport: Option<f32>, pub active: Option<&'b str>, pub landing: Option<usize>,
    pub tab_w: f32, pub bounds: (f32, f32), pub measured_widths: Option<&'b [f32]>, pub hidden: &'b [bool], pub slots: SlotRef<'a, 'b>,
}

#[cold] #[inline(never)]
pub(super) fn fill_shown_band(args: BandArgs<'_, '_>, st: &Strip, pitches: &[f32], room: &[f32], built: &mut Vec<bool>) {
    let representative_w = args.measured_widths.map_or(args.tab_w, |ws| {
        mean_unpinned_width(ws, args.slots, args.hidden, args.bounds.0, args.bounds.1)
    });
    let bctx = BandCtx {
        list_key: &st.list_key, scroll_key: &st.scroll_key, vertical: args.vertical,
        row_height: st.row_height, representative_w, gap: st.gap, viewport: args.viewport,
        auto: &st.auto, active: args.active, landing: args.landing, slots: args.slots,
    };
    resolve::fill_shown_band(&bctx, pitches, room, &st.drag, built);
}

pub(super) struct LazyWidthCtx<'a> {
    pub measure: MeasureSpec,
    pub nat_cache: Option<&'a StripNaturalCache>,
    pub shrink_ratio: Option<f32>,
    pub manual_cap: Option<f32>,
}

#[cold] #[inline(never)]
pub(super) fn lazy_tab_width(
    item_id: &str, item: &TabItemCore<'_>, slot_width: Option<f32>, pin: bool, ctx: &LazyWidthCtx<'_>, k: &Kit,
) -> f32 {
    let nat = if pin {
        ctx.measure.bound_pinned_w
    } else {
        let raw = ctx.measure.raw(item, slot_width, k);
        if let Some(cache) = ctx.nat_cache { cache.record(item_id, raw); }
        clamp_tab_width(raw, ctx.measure.bound_min_w, ctx.measure.bound_max_w)
    };
    match (pin, ctx.shrink_ratio) {
        (false, Some(r)) => {
            let w = apply_shrink_ratio(nat, ctx.measure.bound_min_w, r);
            ctx.manual_cap.map_or(w, |cap| w.min(cap).max(ctx.measure.bound_min_w))
        }
        _ => nat,
    }
}

/// Pending breaks, group headers, torn-group ghost state, and reusable key buffer.
pub(super) struct Decorations<'a> {
    breaks: PendingBreaks<'a>,
    groups: PendingGroups,
    vertical: bool,
    ghost_header: Option<El>,
    ghost_members: Vec<El>,
    key_buf: &'a mut String,
}

impl<'a> Decorations<'a> {
    pub(super) fn new(
        breaks: Vec<TabBreakCore>, break_pads: &'a [[f32; 2]], groups: Vec<TabGroupCore>,
        group_pads: Vec<[f32; 2]>, group_lanes: Vec<GroupLane>, vertical: bool, key_buf: &'a mut String,
    ) -> Self {
        Self {
            breaks: breaks.into_iter().zip(break_pads.iter().copied()).peekable(),
            groups: groups.into_iter().zip(group_pads).zip(group_lanes).peekable(),
            vertical, ghost_header: None, ghost_members: Vec::new(), key_buf,
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn place_upto(&mut self, upto: usize, st: &Strip, bind: &dyn TabBind, k: &Kit, tabs: &mut Vec<El>, prev_was_tab: &mut bool) {
        while let Some((b, pad)) = self.breaks.next_if(|(b, _)| b.before <= upto) {
            let shift = st.drag.break_shift(b.before, self.vertical);
            self.key_buf.clear();
            self.key_buf.push_str(&st.list_key);
            self.key_buf.push_str("-break-");
            self.key_buf.push_str(&b.key);
            let wrap = el().key(self.key_buf.as_str()).motion(rune_motion::motion::REFLOW).offset(shift[0], shift[1]).child(b.el);
            tabs.push(if self.vertical { wrap.w_full().pt(pad[0]).pb(pad[1]) } else { wrap });
            *prev_was_tab = false;
        }
        while let Some(((g, pad), lane)) = self.groups.next_if(|((g, _), _)| g.range.start <= upto) {
            let (header, gh) = group::build_header(g, pad, lane, self.vertical, st, bind, k);
            if gh.is_some() { self.ghost_header = gh; }
            tabs.push(header);
            *prev_was_tab = false;
        }
    }

    #[cold] #[inline(never)]
    pub(super) fn push_ghost(&mut self, ghost: El, drag: &TabDragState, layer: Option<&mut Vec<El>>) {
        if drag.torn_group_offset().is_some() { self.ghost_members.push(ghost); }
        else if let Some(layer) = layer { layer.push(ghost); }
    }

    #[cold] #[inline(never)]
    pub(super) fn flush_ghost(&mut self, layer: &mut Vec<El>, offset: [f32; 2], st: &Strip, k: &Kit) {
        if let Some(header) = self.ghost_header.take() {
            layer.push(group::build_ghost(header, std::mem::take(&mut self.ghost_members), offset, self.vertical, st, k));
        }
    }

    /// Inserts the incoming tab's empty slot on the reorder spring.
    #[cold] #[inline(never)]
    pub(super) fn insert_incoming_gap(&mut self, slot: usize, pitch: f32, st: &Strip, at_child: &[Option<usize>], tabs: &mut Vec<El>) {
        self.key_buf.clear();
        self.key_buf.push_str(&st.list_key);
        self.key_buf.push_str("-incoming");
        let place = el().key(self.key_buf.as_str()).transition(Transition::none()).a11y_hidden();
        let place = if self.vertical { place.w_full().h(pitch) } else { place.w((pitch - st.gap).max(0.0)).h(st.row_height) };
        let child = at_child.get(slot).copied().flatten().unwrap_or(tabs.len());
        tabs.insert(child, place);
    }
}

#[inline(never)]
pub(super) fn publish_and_kbd(keyboard_reorder: bool, vertical: bool, st: &Strip, snap: auto_scroll::StripSnapshot<'_, '_>) -> Option<ListKeyCtx> {
    let count = snap.slots.len();
    let kbd_ctx = keyboard_reorder.then(|| ListKeyCtx {
        ids: (0..count).map(|i| snap.slots.id(i).to_owned()).collect(),
        partitions: snap.partitions.to_vec(), vertical, list_key: st.list_key.clone(), scroll_key: st.scroll_key.clone(),
    });
    auto_scroll::publish_strip_snapshot(&st.auto, snap);
    kbd_ctx
}
