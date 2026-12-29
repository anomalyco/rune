//! Width resolution, incoming-drag gap/dwell handling, virtualization-band selection, and
//! scroll-chrome wrapping outlined out of `TabStripCore::assemble_in`.

use std::borrow::Cow;
use std::time::Duration;

use rune::{Anim, El, ScrollFade, ScrollSpec, TextStyle, Transition, col, el, row};

use super::super::band::{
    band, landing_slot, resolve_rtl_x, vertical_content_height, wrap_horizontal_scroll, wrap_vertical_scroll,
};
use super::super::drag::{
    TabDragState, resolve_incoming_band_index, resolve_incoming_drop_onto, step_incoming_dwell,
};
use super::super::widths::{
    FALLBACK_CONTENT_WIDTH, StripNaturalCache, apply_shrink_ratio, clamp_tab_width, intrinsic_shrink_ratio,
    mean_unpinned_width,
};
use super::super::{TabOverflow, TabSlot, auto_scroll, tab};
use super::{Build, ListKeyCtx, Strip, TabBind, TabItemCore};
use crate::Kit;
use crate::containers::ViewportScrollBar;
use crate::tokens::metrics::non_neg;

/// Borrowed view over either eager `TabItemCore`s or caller-supplied `TabSlot`s, avoiding a
/// `Vec<TabSlot>` allocation and `Cow` ID clones on the eager `TabStrip::tabs` path.
#[derive(Clone, Copy)]
pub(in super::super) enum SlotRef<'a, 'b> {
    Items(&'b [TabItemCore<'a>]),
    Slots(&'b [TabSlot<'a>]),
}

impl<'a, 'b> SlotRef<'a, 'b> {
    #[inline]
    pub(in super::super) fn len(self) -> usize {
        match self { Self::Items(items) => items.len(), Self::Slots(slots) => slots.len() }
    }
    #[inline]
    pub(in super::super) fn id(self, i: usize) -> &'b str {
        match self { Self::Items(items) => items[i].id.as_ref(), Self::Slots(slots) => slots[i].id.as_ref() }
    }
    #[inline]
    pub(in super::super) fn pinned(self, i: usize) -> bool {
        match self { Self::Items(items) => items[i].pinned, Self::Slots(slots) => slots[i].pinned }
    }
    #[inline]
    pub(in super::super) fn two_line(self, i: usize) -> bool {
        match self { Self::Items(items) => items[i].subtitle.is_some(), Self::Slots(slots) => slots[i].two_line }
    }
    #[inline]
    pub(in super::super) fn keep(self, i: usize) -> bool {
        match self {
            Self::Items(items) => items[i].marked || items[i].editor.is_some(),
            Self::Slots(slots) => slots[i].keep,
        }
    }
    #[inline]
    pub(in super::super) fn width(self, i: usize) -> Option<f32> {
        match self { Self::Items(items) => items[i].width, Self::Slots(slots) => slots[i].width }
    }
}

pub(super) enum TabSource<'a> {
    Eager(Vec<TabItemCore<'a>>),
    Prebuilt { slots: Vec<TabSlot<'a>>, items: Vec<TabItemCore<'a>> },
    Lazy { slots: Vec<TabSlot<'a>>, build: Build<'a> },
}

impl<'a> TabSource<'a> {
    #[inline]
    pub(super) fn slots(&self) -> SlotRef<'a, '_> {
        match self {
            Self::Eager(items) => SlotRef::Items(items),
            Self::Prebuilt { slots, .. } | Self::Lazy { slots, .. } => SlotRef::Slots(slots),
        }
    }
    #[inline]
    pub(super) fn split_slots_and_build(&mut self) -> (SlotRef<'a, '_>, Option<&mut Build<'a>>) {
        match self {
            Self::Eager(items) => (SlotRef::Items(items), None),
            Self::Prebuilt { slots, .. } => (SlotRef::Slots(slots), None),
            Self::Lazy { slots, build } => (SlotRef::Slots(slots), Some(build)),
        }
    }
    /// Takes item `i` (or a prebuilt incoming-drag hit), keeping `id` and `pinned` on eager slots
    /// so later lookups (`prev`, keyboard reorder, snapshot publishing) need no `TabSlot` clone.
    pub(super) fn take_item(
        &mut self,
        i: usize,
        prebuilt: &mut Option<(usize, TabItemCore<'a>)>,
    ) -> (TabItemCore<'a>, Option<Cow<'a, str>>) {
        if prebuilt.as_ref().is_some_and(|(pi, _)| *pi == i) {
            let mut item = prebuilt.take().expect("prebuilt item matches index").1;
            let id = std::mem::replace(&mut item.id, Cow::Borrowed(""));
            return (item, Some(id));
        }
        let empty = TabItemCore::new(Cow::Borrowed(""), Cow::Borrowed(""));
        match self {
            Self::Eager(items) => {
                let mut item = std::mem::replace(&mut items[i], empty);
                items[i].id = std::mem::replace(&mut item.id, Cow::Borrowed(""));
                items[i].pinned = item.pinned;
                (item, None)
            }
            Self::Prebuilt { items, .. } => {
                let mut item = std::mem::replace(&mut items[i], empty);
                let id = std::mem::replace(&mut item.id, Cow::Borrowed(""));
                (item, Some(id))
            }
            Self::Lazy { build, .. } => {
                let mut item = build(i);
                let id = std::mem::replace(&mut item.id, Cow::Borrowed(""));
                (item, Some(id))
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct MeasureSpec {
    pub bound_min_w: f32,
    pub bound_max_w: f32,
    pub bound_pinned_w: f32,
    pub font: TextStyle,
    pub has_close: bool,
    pub hover_none: bool,
}

impl MeasureSpec {
    pub(super) fn raw(self, item: &TabItemCore<'_>, slot_width: Option<f32>, k: &Kit) -> f32 {
        if let Some(w) = item.width.or(slot_width) {
            return non_neg(w);
        }
        let closable_slot = item.closable && self.has_close;
        let has_slot = closable_slot || item.status.is_some();
        let touch_status = self.hover_none && closable_slot && item.status.is_some();
        let font = if item.italic { self.font.italic() } else { self.font };
        tab::intrinsic_width(&item.title, has_slot, touch_status, font, k)
    }

    pub(super) fn measure(self, item: &TabItemCore<'_>, slot_width: Option<f32>, k: &Kit) -> f32 {
        if item.pinned {
            self.bound_pinned_w
        } else {
            clamp_tab_width(self.raw(item, slot_width, k), self.bound_min_w, self.bound_max_w)
        }
    }
}

/// Populates unshrunk natural widths for a lazy banded strip in content-width mode, reusing
/// `key_buf` for `"t-{id}"` layout-memo lookups on cache misses instead of allocating per tab.
#[inline(never)]
pub(super) fn fill_lazy_content_widths(
    slots: &[TabSlot<'_>],
    cache: &StripNaturalCache,
    scroll_content: bool,
    bounds: (f32, f32, f32),
    key_buf: &mut String,
    out: &mut Vec<f32>,
) {
    let (bound_min_w, bound_max_w, bound_pinned_w) = bounds;
    out.clear();
    out.reserve(slots.len());
    for t in slots {
        let w = if t.pinned {
            bound_pinned_w
        } else {
            let raw = t.width.map(non_neg).unwrap_or_else(|| {
                cache
                    .get(&t.id)
                    .or_else(|| {
                        if !scroll_content {
                            return None;
                        }
                        key_buf.clear();
                        key_buf.push_str("t-");
                        key_buf.push_str(t.id.as_ref());
                        rune::memo::layout_with(key_buf.as_str(), |r| r[2]).filter(|w| w.is_finite() && *w > 0.0)
                    })
                    .unwrap_or(FALLBACK_CONTENT_WIDTH)
            });
            clamp_tab_width(raw, bound_min_w, bound_max_w)
        };
        out.push(w);
    }
}

#[derive(Clone, Copy)]
pub(super) enum MeasuredWidths {
    None,
    Natural,
    Shrunk,
}

impl MeasuredWidths {
    #[inline]
    pub(super) fn slice<'a>(self, natural: Option<&'a [f32]>, shrunk: &'a [f32]) -> Option<&'a [f32]> {
        match self {
            Self::None => None,
            Self::Natural => natural,
            Self::Shrunk => Some(shrunk),
        }
    }
}

pub(super) struct ResolvedWidths {
    pub tab_w: f32,
    pub pinned_w: f32,
    pub measured: MeasuredWidths,
    pub shrink_ratio: Option<f32>,
    pub incoming_gap_w: Option<f32>,
    pub manual_cap: Option<f32>,
}

pub(super) struct WidthCtx<'a, 'b> {
    pub overflow: TabOverflow,
    pub vertical: bool,
    pub scroll_content: bool,
    pub viewport: Option<f32>,
    pub visible_unpinned: usize,
    pub pinned: usize,
    pub gap: f32,
    pub taken: f32,
    pub row_height: f32,
    pub two_line_height: f32,
    pub bound_min_w: f32,
    pub bound_max_w: f32,
    pub bound_pinned_w: f32,
    pub slots: SlotRef<'a, 'b>,
    pub hidden: &'b [bool],
    pub natural_widths: Option<&'b [f32]>,
}

#[inline(never)]
pub(super) fn compute_widths(
    ctx: &WidthCtx<'_, '_>,
    extra_incoming: bool,
    drag_ref: &TabDragState,
    out: &mut Vec<f32>,
) -> ResolvedWidths {
    match (ctx.overflow, ctx.natural_widths) {
        (TabOverflow::ShrinkThenScroll { .. }, Some(nats)) => {
            let mean_nat = mean_unpinned_width(nats, ctx.slots, ctx.hidden, ctx.bound_min_w, ctx.bound_max_w);
            let compute_ratio = |extra: Option<f32>| -> f32 {
                let Some(v) = ctx.viewport else { return 1.0 };
                let n_unpinned = ctx.visible_unpinned + usize::from(extra.is_some());
                let gaps = (n_unpinned + ctx.pinned).saturating_sub(1) as f32 * ctx.gap;
                let budget = (v - ctx.taken) - ctx.pinned as f32 * ctx.bound_pinned_w - gaps;
                let visible_nats = nats
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| !ctx.slots.pinned(i) && !ctx.hidden[i])
                    .map(|(_, &w)| w)
                    .chain(extra);
                intrinsic_shrink_ratio(visible_nats, budget, ctx.bound_min_w)
            };
            let incoming_nat = extra_incoming.then_some(mean_nat);
            let natural_ratio = compute_ratio(incoming_nat);
            let ratio = drag_ref.ratio_lock().filter(|r| r.is_finite()).map_or(natural_ratio, |r| r.clamp(0.0, 1.0));
            let manual_cap = drag_ref.width_lock.filter(|_| drag_ref.ratio_lock().is_none()).map(|l| l.max(ctx.bound_min_w));
            let apply = |nat: f32, pin: bool, r: f32| -> f32 {
                if pin {
                    ctx.bound_pinned_w
                } else {
                    let w = apply_shrink_ratio(nat, ctx.bound_min_w, r);
                    manual_cap.map_or(w, |cap| w.min(cap).max(ctx.bound_min_w))
                }
            };
            out.clear();
            out.extend(nats.iter().enumerate().map(|(i, &nat)| apply(nat, ctx.slots.pinned(i), ratio)));
            let incoming_gap_w = incoming_nat.map(|inc_nat| apply(inc_nat, false, ratio));
            ResolvedWidths {
                tab_w: f32::INFINITY,
                pinned_w: ctx.bound_pinned_w,
                measured: MeasuredWidths::Shrunk,
                shrink_ratio: Some(ratio),
                incoming_gap_w,
                manual_cap,
            }
        }
        (TabOverflow::ShrinkThenScroll { max_width, pinned_width, min_width, .. }, None) => {
            let n_unpinned = ctx.visible_unpinned + usize::from(extra_incoming);
            let w = ctx
                .viewport
                .map_or(max_width.max(min_width), |v| ctx.overflow.tab_width(v - ctx.taken, n_unpinned, ctx.pinned, ctx.gap));
            ResolvedWidths {
                tab_w: drag_ref.width_lock.map_or(w, |l| l.max(min_width)),
                pinned_w: pinned_width,
                measured: MeasuredWidths::None,
                shrink_ratio: None,
                incoming_gap_w: None,
                manual_cap: None,
            }
        }
        (TabOverflow::Scroll { .. }, ws) => ResolvedWidths {
            tab_w: f32::INFINITY,
            pinned_w: ctx.bound_pinned_w,
            measured: if ws.is_some() { MeasuredWidths::Natural } else { MeasuredWidths::None },
            shrink_ratio: None,
            incoming_gap_w: None,
            manual_cap: None,
        },
    }
}

#[inline(never)]
pub(super) fn fill_pitches(ctx: &WidthCtx<'_, '_>, rw: &ResolvedWidths, shrunk_widths: &[f32], out: &mut Vec<f32>) {
    let measured = rw.measured.slice(ctx.natural_widths, shrunk_widths);
    out.clear();
    out.extend((0..ctx.slots.len()).map(|i| {
        if ctx.hidden[i] {
            0.0
        } else if let Some(ws) = measured {
            ws[i] + ctx.gap
        } else {
            match (ctx.vertical, ctx.slots.pinned(i)) {
                (false, true) => rw.pinned_w + ctx.gap,
                (false, false) => rw.tab_w + ctx.gap,
                (true, _) => (if ctx.slots.two_line(i) { ctx.two_line_height } else { ctx.row_height }) + ctx.gap,
            }
        }
    }));
}

pub(super) struct IncomingCtx<'a> {
    pub list_key: &'a str,
    pub scroll_key: &'a str,
    pub room: &'a [f32],
    pub auto: &'a auto_scroll::View,
    pub drop_onto_dwell: Duration,
    pub lazy_banded: bool,
    pub any_drop_onto: bool,
    pub strip_drop_onto: bool,
}

pub(super) struct IncomingScratch<'a> {
    pub widths: &'a mut Vec<f32>,
    pub pitches: &'a mut Vec<f32>,
    pub snap_allow: &'a mut [bool],
}

pub(super) struct IncomingOut<'a> {
    pub resolved: ResolvedWidths,
    pub landing: Option<usize>,
    pub prebuilt: Option<(usize, TabItemCore<'a>)>,
    pub dwell_anim: Anim,
}

#[cold]
#[inline(never)]
pub(super) fn resolve_incoming<'a>(
    point: [f32; 2],
    ctx: &WidthCtx<'_, '_>,
    inc: &IncomingCtx<'_>,
    drag: &mut TabDragState,
    scratch: IncomingScratch<'_>,
    lazy_build: Option<&mut Build<'a>>,
) -> IncomingOut<'a> {
    // Evaluate drop-onto middle bands and drop midpoints against resting (N-tab) pitches
    // so shrinking N tabs to N+1 slots never shifts hit boundaries under the pointer.
    let rtl_x = resolve_rtl_x(inc.list_key, inc.scroll_key, ctx.vertical, inc.auto);
    let resting = compute_widths(ctx, false, drag, scratch.widths);
    fill_pitches(ctx, &resting, scratch.widths, scratch.pitches);
    let mut prebuilt: Option<(usize, TabItemCore<'a>)> = None;
    let candidate = if inc.lazy_banded {
        resolve_incoming_band_index(scratch.pitches, inc.room, ctx.gap, point, inc.auto, ctx.vertical, rtl_x).and_then(|ci| {
            let build = lazy_build.expect("lazy_banded implies lazy builder");
            let item = build(ci);
            let ok = item.allow_drop_onto.unwrap_or(inc.strip_drop_onto);
            scratch.snap_allow[ci] = ok;
            prebuilt = Some((ci, item));
            ok.then_some(ci)
        })
    } else {
        inc.any_drop_onto
            .then(|| resolve_incoming_drop_onto(scratch.pitches, inc.room, ctx.gap, scratch.snap_allow, point, inc.auto, ctx.vertical, rtl_x))
            .flatten()
    };
    let step = step_incoming_dwell(drag, candidate, inc.drop_onto_dwell, inc.auto);
    if step.latched {
        return IncomingOut { resolved: resting, landing: None, prebuilt, dwell_anim: step.dwell_anim };
    }
    let slot = landing_slot(scratch.pitches, inc.room, ctx.pinned, point, inc.auto, ctx.vertical, rtl_x);
    let opened = compute_widths(ctx, true, drag, scratch.widths);
    fill_pitches(ctx, &opened, scratch.widths, scratch.pitches);
    let gap_pitch = if let Some(w) = opened.incoming_gap_w {
        w + ctx.gap
    } else if ctx.scroll_content {
        let rep = opened
            .measured
            .slice(ctx.natural_widths, scratch.widths)
            .map_or(opened.tab_w, |ws| mean_unpinned_width(ws, ctx.slots, ctx.hidden, ctx.bound_min_w, ctx.bound_max_w));
        rep + ctx.gap
    } else if ctx.vertical {
        ctx.row_height + ctx.gap
    } else {
        opened.tab_w + ctx.gap
    };
    drag.open_gap(slot, gap_pitch);
    IncomingOut { resolved: opened, landing: Some(slot), prebuilt, dwell_anim: step.dwell_anim }
}

pub(super) struct BandCtx<'a, 'b> {
    pub list_key: &'b str,
    pub scroll_key: &'b str,
    pub vertical: bool,
    pub row_height: f32,
    pub representative_w: f32,
    pub gap: f32,
    pub viewport: Option<f32>,
    pub auto: &'b auto_scroll::View,
    pub active: Option<&'b str>,
    pub landing: Option<usize>,
    pub slots: SlotRef<'a, 'b>,
}

#[cold]
#[inline(never)]
pub(super) fn fill_shown_band(
    ctx: &BandCtx<'_, '_>,
    pitches: &[f32],
    room: &[f32],
    drag: &TabDragState,
    built: &mut Vec<bool>,
) {
    let count = ctx.slots.len();
    let along = if ctx.vertical { (ctx.row_height + ctx.gap) * 6.0 } else { (ctx.representative_w + ctx.gap) * 4.0 };
    let fallback = if ctx.vertical { 1200.0 } else { ctx.viewport.unwrap_or(2000.0) };
    let (lo, hi) = band(ctx.list_key, ctx.scroll_key, ctx.vertical, ctx.auto, along.max(64.0), fallback);
    let mut start = 0.0;
    built.clear();
    built.extend(pitches.iter().zip(room.iter()).map(|(p, before)| {
        start += before;
        let near = start < hi && start + p > lo;
        start += p;
        near
    }));
    let keep = [
        Some(0),
        Some(count - 1),
        (0..count).position(|i| ctx.active == Some(ctx.slots.id(i))),
        drag.dragging(),
        drag.drop_onto_target(),
        drag.incoming_target(),
    ];
    let near_landing = ctx.landing.map(|s| [s.checked_sub(1), Some(s)]).unwrap_or_default();
    let dragged_group = drag.dragging_group_range().into_iter().flatten();
    for i in keep
        .into_iter()
        .chain(near_landing)
        .flatten()
        .chain(dragged_group)
        .chain((0..count).filter(|&i| ctx.slots.keep(i) || ctx.slots.pinned(i)))
    {
        if let Some(b) = built.get_mut(i) {
            *b = true;
        }
    }
}

#[cold]
#[inline(never)]
pub(super) fn push_unbuilt_space(
    tabs: &mut Vec<El>,
    run: (usize, f32),
    end: usize,
    count: usize,
    geom: (bool, f32, f32),
    list_key: &str,
) {
    let (from, len) = run;
    let (vertical, gap, row_height) = geom;
    let spacer = el().key(format!("{list_key}-unbuilt-{from}")).transition(Transition::none()).a11y_hidden();
    tabs.push(if vertical {
        // A row reaches half the gap past each neighbour, but the first and last don't.
        let ends = (if from == 0 { gap / 2.0 } else { 0.0 }) + (if end == count { gap / 2.0 } else { 0.0 });
        spacer.w_full().h(len - ends)
    } else {
        // The row's own gap stands after it, as after a tab.
        spacer.w((len - gap).max(0.0)).h(row_height)
    });
}

pub(super) struct ScrollChrome<'a> {
    pub key: String,
    pub label: String,
    pub vertical: bool,
    pub gap: f32,
    pub fade: f32,
    pub scroll_x_wheel: bool,
    pub chevrons: bool,
    pub scroll_bar: ViewportScrollBar,
    pub trailing: Option<El>,
    pub dwell_anim: Anim,
    pub stale_drag: bool,
    pub kbd_ctx: Option<ListKeyCtx>,
    pub pitches: &'a [f32],
    pub room: &'a [f32],
}

#[inline(never)]
pub(super) fn wrap_scroll_chrome(
    chrome: ScrollChrome<'_>,
    tabs: Vec<El>,
    st: &Strip,
    bind: &dyn TabBind,
    k: &Kit,
) -> El {
    let dwell_sentinel = bind
        .has_access()
        .then(|| bind.bind_incoming_dwell(auto_scroll::watch_dwell(&st.list_key, &st.auto, chrome.dwell_anim)));
    let reconcile_sentinel = (chrome.stale_drag && bind.has_access())
        .then(|| bind.bind_reconcile_drag(auto_scroll::reconcile_sentinel(&st.list_key), &st.auto));
    let bar_style = chrome.scroll_bar.resolve(k);
    let root = if chrome.vertical {
        let list = rune_headless::tab_strip::aria_tab_list(col().key(st.list_key.as_str()), chrome.label, None)
            .w_full()
            .pb(chrome.fade)
            .children(tabs);
        let list = match chrome.kbd_ctx { Some(ctx) => bind.bind_list_key(list, ctx), None => list };
        let basis = vertical_content_height(chrome.pitches, chrome.room, chrome.gap, st.drag.gap().map_or(0.0, |(_, p)| p), chrome.fade);
        let scroll = col()
            .key(st.scroll_key.as_str())
            .w_full()
            .grow(1.0)
            .flex_basis(basis)
            .min_h(0.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_margin(chrome.fade)
            .child(list);
        let scroll = wrap_vertical_scroll(auto_scroll::watch(scroll, &st.auto), &st.scroll_key, chrome.fade, st.base, bar_style);
        col()
            .key(chrome.key)
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .child(scroll)
            .children(chrome.trailing)
            .children(dwell_sentinel)
            .children(reconcile_sentinel)
    } else {
        let list = rune_headless::tab_strip::aria_tab_list(row().key(st.list_key.as_str()), chrome.label, None)
            .gap(chrome.gap)
            .center_y()
            .children(tabs);
        let list = match chrome.kbd_ctx { Some(ctx) => bind.bind_list_key(list, ctx), None => list };
        let scroll = row()
            .key(st.scroll_key.as_str())
            .h(st.row_height)
            .shrink()
            .min_w(0.0)
            .scroll_x()
            .scroll_x_wheel(chrome.scroll_x_wheel)
            .scroll_fade(ScrollFade::strength(chrome.fade).linear().full_at(0.1))
            .scroll_margin(chrome.fade)
            .child(list);
        let scroll = wrap_horizontal_scroll(auto_scroll::watch(scroll, &st.auto), &st.scroll_key, st.row_height, st.base, chrome.chevrons, bar_style, k);
        // It grows into the space it's given, so its width is what the tabs may share.
        row()
            .key(chrome.key)
            .h(st.row_height)
            .max_h(st.row_height)
            .grow(1.0)
            .shrink()
            .min_w(0.0)
            .gap(chrome.gap)
            .center_y()
            .child(scroll)
            .children(chrome.trailing)
            .children(dwell_sentinel)
            .children(reconcile_sentinel)
    };
    bind.bind_root_hover(root)
}
