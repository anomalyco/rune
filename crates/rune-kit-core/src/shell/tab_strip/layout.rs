//! Non-generic layout, virtualization band and assembly for [`TabStrip`](super::TabStrip).

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use rune::{Anim, Color, El, Icon, ScrollFade, ScrollSpec, Spring, Transition, col, el, row};

use super::drag::{
    DEFAULT_DROP_ONTO_DWELL, Lane, TabDragState, TearOutSpec, resolve_incoming_band_index, resolve_incoming_drop_onto,
    step_incoming_dwell,
};
use super::group::{GroupBindCtx, PreparedGroups, TabGroupCore, TabStripScratch, with_tab_strip_scratch};
use super::widths::{
    CacheEpoch, FALLBACK_CONTENT_WIDTH, StripNaturalCache, apply_shrink_ratio, clamp_tab_width, intrinsic_shrink_ratio,
    mean_unpinned_width, scroll_bounds, shrink_intrinsic_bounds,
};
use super::band::{band, landing_slot, resolve_rtl_x, vertical_content_height, wrap_horizontal_scroll, wrap_vertical_scroll};
use super::{BAND_PAST, TabDensity, TabItemStatus, TabOrientation, TabOverflow, TabSlot, TabWords, auto_scroll, group, tab};
use crate::containers::ViewportScrollBar;
use crate::tokens::metrics::non_neg;
use crate::{IconButton, Kit, Spinner};

pub(super) type Wrap<'a> = Box<dyn FnOnce(El, TabDensity) -> El + 'a>;
pub(super) type Build<'a> = Box<dyn FnMut(usize) -> TabItemCore<'a> + 'a>;

pub(super) struct TabBindCtx<'a> {
    pub id: &'a str,
    pub lane: Lane,
    pub vertical: bool,
    pub lock: f32,
    pub ratio_lock: Option<f32>,
    pub click_slop: Option<f32>,
    pub closable: bool,
    pub select_early: bool,
    pub active: bool,
    pub window_drag: bool,
    pub drag_out: bool,
    pub scroll_key: &'a str,
    pub auto: &'a Rc<auto_scroll::View>,
}

pub(super) struct ListKeyCtx {
    pub ids: Vec<String>,
    pub partitions: Vec<(usize, usize)>,
    pub vertical: bool,
    pub scroll_key: String,
}

pub(super) trait TabBind {
    fn has_close(&self) -> bool;
    fn has_access(&self) -> bool;
    fn bind_root_hover(&self, root: El) -> El;
    fn bind_incoming_dwell(&self, sentinel: El) -> El;
    fn bind_reconcile_drag(&self, sentinel: El, auto: &Rc<auto_scroll::View>) -> El;
    fn bind_torn_anchor(&self, place: El) -> El;
    fn bind_close_button(&self, button: IconButton, id: String, lock: f32, ratio_lock: Option<f32>) -> IconButton;
    fn bind_tab(&self, slot: El, ctx: TabBindCtx<'_>) -> El;
    fn bind_group_header(&self, header: El, ctx: GroupBindCtx<'_>) -> El;
    fn bind_list_key(&self, list: El, ctx: ListKeyCtx) -> El;
}

pub(super) struct TabItemCore<'a> {
    pub id: Cow<'a, str>,
    pub title: Cow<'a, str>,
    pub subtitle: Option<Cow<'a, str>>,
    pub help: Option<String>,
    pub help_detail: Option<String>,
    pub avatar: Option<El>,
    pub icon: Option<&'static Icon>,
    pub status: Option<TabItemStatus>,
    pub pinned: bool,
    pub closable: bool,
    pub close_label: Option<String>,
    pub marked: bool,
    pub pulse_seq: u32,
    pub editor: Option<El>,
    pub window_drag: bool,
    pub drag_out: bool,
    pub allow_drop_onto: Option<bool>,
    pub width: Option<f32>,
    pub wrap: Option<Wrap<'a>>,
}

impl<'a> TabItemCore<'a> {
    pub(super) fn new(id: Cow<'a, str>, title: Cow<'a, str>) -> Self {
        TabItemCore {
            id,
            title,
            subtitle: None,
            help: None,
            help_detail: None,
            avatar: None,
            icon: None,
            status: None,
            pinned: false,
            closable: true,
            close_label: None,
            marked: false,
            pulse_seq: 0,
            editor: None,
            window_drag: false,
            drag_out: false,
            allow_drop_onto: None,
            width: None,
            wrap: None,
        }
    }
}

/// A [`TabBreak`](super::TabBreak): what stands before tab `before` and is not a tab.
pub(super) struct TabBreakCore {
    pub key: String,
    pub before: usize,
    pub el: El,
    pub length: f32,
}

/// What every tab of one strip shares while it builds.
pub(super) struct Strip {
    pub drag: TabDragState,
    pub base: Color,
    pub separator: Color,
    pub gap: f32,
    pub row_height: f32,
    pub tab_radius: f32,
    pub two_line_height: f32,
    pub link_inset: f32,
    pub count: usize,
    pub spring: Spring,
    pub select_on_drag_start: bool,
    /// Strip-level `TabStrip::allow_drop_onto` default.
    pub allow_drop_onto: bool,
    /// A pointer close locks the remaining tabs' width (horizontal strips).
    pub horizontal_lock: bool,
    /// Active proportional shrink ratio when `intrinsic_widths` is enabled under `ShrinkThenScroll`.
    pub shrink_ratio: Option<f32>,
    /// Optional `El::click_slop` override matching `TabStrip::drag_threshold`.
    pub drag_threshold: Option<f32>,
    pub matched: Option<String>,
    pub close_icon: Option<&'static Icon>,
    /// `TabStrip::close_tab_stop`.
    pub close_tab_stop: bool,
    /// `TabStrip::hover_none`.
    pub hover_none: bool,
    /// `TabStrip::help_when_truncated`.
    pub help_when_truncated: bool,
    pub busy: fn(&Kit) -> El,
    pub words: TabWords,
    pub scroll_key: String,
    pub list_key: String,
    /// A torn-out tab floats in the caller's layer ([`TabStrip::build_layered`](super::TabStrip::build_layered)).
    pub layered: bool,
    /// Where the scroll viewport is, for scrolling it while a tab is dragged near an end.
    pub auto: Rc<auto_scroll::View>,
}

/// OpenCode's activity ring: the kit's spinner at 14 points in the muted icon colour, the
/// base one in dark mode, where the dim cells vanish.
fn scaled_overflow(o: TabOverflow, k: &Kit) -> TabOverflow {
    match o {
        TabOverflow::ShrinkThenScroll { min_width, max_width, pinned_width, fade_width } => TabOverflow::ShrinkThenScroll {
            min_width: k.text_size(min_width),
            max_width: k.text_size(max_width),
            pinned_width: k.text_size(pinned_width),
            fade_width: k.text_size(fade_width),
        },
        TabOverflow::Scroll { fade_width } => TabOverflow::Scroll { fade_width: k.text_size(fade_width) },
    }
}

fn busy_spinner(k: &Kit, essential: bool) -> El {
    Spinner::new().size(k.text_size(14.0)).color(if k.dark { k.c.icon_base } else { k.c.icon_muted }).essential(essential).build(k)
}

fn busy_ring(k: &Kit) -> El { busy_spinner(k, false) }

fn busy_ring_essential(k: &Kit) -> El { busy_spinner(k, true) }

/// The default busy indicator, sweeping under reduced motion too when `essential`.
fn default_busy(essential: bool) -> fn(&Kit) -> El {
    if essential { busy_ring_essential } else { busy_ring }
}

struct ResolvedWidths {
    tab_w: f32,
    pinned_w: f32,
    measured_widths: Option<Vec<f32>>,
    shrink_ratio: Option<f32>,
    incoming_gap_w: Option<f32>,
    manual_cap: Option<f32>,
}

pub(super) struct TabStripCore<'a> {
    pub key: String,
    pub orientation: TabOrientation,
    pub items: Vec<TabItemCore<'a>>,
    pub lazy: Option<(Vec<TabSlot<'a>>, Build<'a>)>,
    pub breaks: Vec<TabBreakCore>,
    pub groups: Vec<TabGroupCore>,
    pub active: Option<&'a str>,
    pub viewport: Option<f32>,
    pub overflow: Option<TabOverflow>,
    pub title_floor: Option<f32>,
    pub chevrons: bool,
    pub intrinsic_widths: bool,
    pub drag_threshold: Option<f32>,
    pub tab_min_width: Option<f32>,
    pub tab_max_width: Option<f32>,
    pub pinned_tab_width: Option<f32>,
    pub gap: Option<f32>,
    pub row_height: Option<f32>,
    pub tab_radius: Option<f32>,
    pub scroll_bar: ViewportScrollBar,
    pub keyboard_reorder: bool,
    pub select_on_drag_start: Option<bool>,
    pub tear: Option<TearOutSpec>,
    pub allow_drop_onto: bool,
    pub drop_onto_dwell: Duration,
    pub matched: Option<&'a str>,
    pub spring: Spring,
    pub trailing: Option<El>,
    pub trailing_width: Option<f32>,
    pub drag: Option<TabDragState>,
    pub fill: Option<Color>,
    pub close_icon: Option<&'static Icon>,
    pub close_tab_stop: bool,
    pub hover_none: bool,
    pub help_when_truncated: bool,
    pub scroll_x_wheel: bool,
    /// A custom busy indicator ([`super::TabStrip::busy_indicator`]); `None` draws the kit's.
    pub busy: Option<fn(&Kit) -> El>,
    /// Whether the kit's busy indicator keeps sweeping under reduced motion.
    pub busy_essential: bool,
    pub label: String,
    pub words: TabWords,
}

impl<'a> TabStripCore<'a> {
    pub(super) fn new(key: String, orientation: TabOrientation) -> Self {
        TabStripCore {
            key,
            orientation,
            items: Vec::new(),
            lazy: None,
            breaks: Vec::new(),
            groups: Vec::new(),
            active: None,
            viewport: None,
            overflow: None,
            title_floor: Some(TabOverflow::TITLE_FLOOR),
            chevrons: true,
            intrinsic_widths: false,
            drag_threshold: None,
            tab_min_width: None,
            tab_max_width: None,
            pinned_tab_width: None,
            gap: None,
            row_height: None,
            tab_radius: None,
            scroll_bar: ViewportScrollBar::None,
            keyboard_reorder: true,
            select_on_drag_start: None,
            tear: None,
            allow_drop_onto: false,
            drop_onto_dwell: DEFAULT_DROP_ONTO_DWELL,
            matched: None,
            spring: rune_motion::motion::SNAP,
            trailing: None,
            trailing_width: None,
            drag: None,
            fill: None,
            close_icon: None,
            close_tab_stop: false,
            hover_none: false,
            help_when_truncated: true,
            scroll_x_wheel: true,
            busy: None,
            busy_essential: false,
            label: "Tabs".into(),
            words: TabWords::default(),
        }
    }

    pub(super) fn assemble(self, k: &Kit, layer: Option<&mut Vec<El>>, bind: &dyn TabBind) -> El {
        with_tab_strip_scratch(|s| self.assemble_in(k, layer, bind, s))
    }
    fn assemble_in(mut self, k: &Kit, mut layer: Option<&mut Vec<El>>, bind: &dyn TabBind, s: &mut TabStripScratch) -> El {
        let vertical = self.orientation == TabOrientation::Vertical;
        let overflow = self.overflow.unwrap_or_else(|| scaled_overflow(if vertical { TabOverflow::VERTICAL_DEFAULT } else { TabOverflow::HORIZONTAL_DEFAULT }, k));
        let overflow = if vertical { overflow } else { self.title_floor.map_or(overflow, |floor| overflow.with_title_floor(floor, k.text_scale())) };
        let row_height = self.row_height.unwrap_or_else(|| k.text_size(28.0));
        let gap = self.gap.unwrap_or(if vertical { 3.0 } else { 6.0 });
        let drag_slop = self.drag_threshold.unwrap_or(super::drag::SLOP);
        let scroll_content = !vertical && matches!(overflow, TabOverflow::Scroll { .. });
        let shrink_intrinsic = !vertical && self.intrinsic_widths && matches!(overflow, TabOverflow::ShrinkThenScroll { .. });
        let content_width = scroll_content || shrink_intrinsic;
        let list_key = [self.key.as_str(), "-list"].concat();
        let (bound_min_w, bound_max_w, bound_pinned_w) = match overflow {
            TabOverflow::ShrinkThenScroll { min_width, max_width, pinned_width, .. } => shrink_intrinsic_bounds(min_width, max_width, pinned_width),
            TabOverflow::Scroll { .. } => scroll_bounds(self.tab_min_width, self.tab_max_width, self.pinned_tab_width),
        };
        let fallback_w = clamp_tab_width(FALLBACK_CONTENT_WIDTH, bound_min_w, bound_max_w);
        let font = tab::title_font(k);
        let has_close = bind.has_close();
        let hover_none = self.hover_none;
        let raw_measure_item = |item: &TabItemCore<'_>, slot_width: Option<f32>| -> f32 {
            if let Some(w) = item.width.or(slot_width) { return non_neg(w); }
            let closable_slot = item.closable && has_close;
            let has_slot = closable_slot || item.status.is_some();
            let touch_status = hover_none && closable_slot && item.status.is_some();
            tab::intrinsic_width(&item.title, has_slot, touch_status, font, k)
        };
        let measure_item = |item: &TabItemCore<'_>, slot_width: Option<f32>| -> f32 {
            if item.pinned { bound_pinned_w } else { clamp_tab_width(raw_measure_item(item, slot_width), bound_min_w, bound_max_w) }
        };
        let mut nat_cache: Option<StripNaturalCache> = None;
        let strip_drop_onto = self.allow_drop_onto;
        // Tabs given whole take the lazy path too: each is built once, in order.
        let (slots, mut build, natural_widths, lazy_banded, lazy_banded_content, mut snap_allow): (Vec<TabSlot<'a>>, Build<'a>, Option<Vec<f32>>, bool, bool, Vec<bool>) = match self.lazy.take() {
            Some((slots, mut build_fn)) if slots.len() <= BAND_PAST => {
                let mut items: Vec<Option<TabItemCore<'a>>> = (0..slots.len()).map(|i| Some(build_fn(i))).collect();
                let widths = content_width.then(|| items.iter().zip(&slots).map(|(it, s)| it.as_ref().map_or(fallback_w, |t| measure_item(t, s.width))).collect());
                let flags = items.iter().map(|it| it.as_ref().and_then(|t| t.allow_drop_onto).unwrap_or(strip_drop_onto)).collect();
                let take = Box::new(move |i: usize| {
                    items.get_mut(i).and_then(Option::take).unwrap_or_else(|| TabItemCore::new(Cow::Borrowed(""), Cow::Borrowed("")))
                });
                (slots, take, widths, false, false, flags)
            }
            Some((slots, build_fn)) if content_width => {
                let cache = StripNaturalCache::open(&list_key, CacheEpoch::new(k.text_scale(), hover_none, has_close), &slots);
                let widths = slots
                    .iter()
                    .map(|t| {
                        if t.pinned {
                            bound_pinned_w
                        } else {
                            let raw = t.width.map(non_neg).unwrap_or_else(|| {
                                cache.get(&t.id).or_else(|| {
                                    scroll_content
                                        .then(|| rune::memo::layout_with(&format!("t-{}", t.id), |r| r[2]).filter(|w| w.is_finite() && *w > 0.0))
                                        .flatten()
                                }).unwrap_or(FALLBACK_CONTENT_WIDTH)
                            });
                            clamp_tab_width(raw, bound_min_w, bound_max_w)
                        }
                    })
                    .collect();
                let flags = vec![strip_drop_onto; slots.len()];
                nat_cache = Some(cache);
                (slots, build_fn, Some(widths), true, true, flags)
            }
            Some((slots, build_fn)) => {
                let flags = vec![strip_drop_onto; slots.len()];
                (slots, build_fn, None, true, false, flags)
            }
            None => {
                let slots = self.items.iter().map(|t| TabSlot { id: t.id.clone(), pinned: t.pinned, two_line: t.subtitle.is_some(), keep: t.marked || t.editor.is_some(), width: t.width }).collect();
                let widths = content_width.then(|| self.items.iter().map(|t| measure_item(t, None)).collect());
                let flags = self.items.iter().map(|t| t.allow_drop_onto.unwrap_or(strip_drop_onto)).collect();
                let mut items: Vec<Option<TabItemCore<'a>>> = std::mem::take(&mut self.items).into_iter().map(Some).collect();
                (slots, Box::new(move |i| items[i].take().expect("a tab builds once")), widths, false, false, flags)
            }
        };
        let count = slots.len();
        let pinned = slots.iter().filter(|t| t.pinned).count();
        let any_drop_onto = lazy_banded || snap_allow.iter().any(|&f| f);
        let mut drag = self.drag.take().unwrap_or_default();
        // The breaks in the strip's order, each before a tab that exists or after the last.
        let mut breaks = std::mem::take(&mut self.breaks);
        for b in &mut breaks {
            b.before = b.before.min(count);
        }
        group::stable_sort_by_key(&mut breaks, |b| b.before);
        // A break's length along the strip with the gaps it brings: one more gap in a horizontal
        // row; down a sidebar the tabs reach half the gap toward it and it pads the other half,
        // on each side something stands on.
        let last_break = breaks.len().saturating_sub(1);
        let pads: Vec<[f32; 2]> = breaks
            .iter()
            .enumerate()
            .map(|(n, b)| if vertical { [if n > 0 || b.before > 0 { gap / 2.0 } else { 0.0 }, if n < last_break || b.before < count { gap / 2.0 } else { 0.0 }] } else { [0.0, gap] })
            .collect();
        // Which tabs a break stands before (at `count`: after the last tab), and the room they take.
        s.init_layout(count);
        let TabStripScratch { broken, room, barriers, at_child, group_starts, has_after, ranges, barrier, group_unit, group_prefix } = s;
        for (b, pad) in breaks.iter().zip(&pads) {
            broken[b.before] = true;
            room[b.before] += pad[0] + b.length + pad[1];
        }
        let prepared = PreparedGroups::prepare(std::mem::take(&mut self.groups), &slots, pinned, gap, vertical, broken, ranges);
        barriers.extend((0..=count).map(|j| broken[j] || prepared.boundaries[j]));
        let snap_partitions: Vec<(usize, usize)> = (0..count).map(|i| { let r = rune_headless::tab_strip::partition_bounds(i, count, pinned, slots[i].pinned, barriers.as_slice()); (r.start, r.end) }).collect();
        let stale_drag = drag.reconcile_slots(&slots, &prepared, &snap_partitions, broken, pinned);
        for (r, hr) in room.iter_mut().zip(&prepared.header_room) {
            *r += *hr;
        }
        let visible_unpinned = (pinned..count).filter(|&i| !prepared.hidden[i]).count();
        let trailing = if self.trailing.is_some() { self.trailing_width.unwrap_or_else(|| k.icon_slot(crate::ControlSize::Large, 28.0)) + gap } else { 0.0 };
        // What a horizontal strip's tabs don't share: the trailing action, breaks, and group headers.
        let taken = trailing + room.iter().sum::<f32>();
        let two_line_height = k.text_size(45.0);
        let scroll_key = [self.key.as_str(), "-scroll"].concat();
        let auto = auto_scroll::view(&scroll_key);
        let compute_widths = |extra_incoming: bool, drag_ref: &TabDragState| -> ResolvedWidths {
            match (overflow, natural_widths.as_deref()) {
                (TabOverflow::ShrinkThenScroll { .. }, Some(nats)) => {
                    let mean_nat = mean_unpinned_width(nats, &slots, &prepared.hidden, bound_min_w, bound_max_w);
                    let compute_ratio = |extra: Option<f32>| -> f32 {
                        let Some(v) = self.viewport else { return 1.0 };
                        let n_unpinned = visible_unpinned + usize::from(extra.is_some());
                        let gaps = (n_unpinned + pinned).saturating_sub(1) as f32 * gap;
                        let budget = (v - taken) - pinned as f32 * bound_pinned_w - gaps;
                        let visible_nats = nats
                            .iter()
                            .enumerate()
                            .filter(|&(i, _)| !slots[i].pinned && !prepared.hidden[i])
                            .map(|(_, &w)| w)
                            .chain(extra);
                        intrinsic_shrink_ratio(visible_nats, budget, bound_min_w)
                    };
                    let incoming_nat = extra_incoming.then_some(mean_nat);
                    let natural_ratio = compute_ratio(incoming_nat);
                    let ratio = drag_ref.ratio_lock().filter(|r| r.is_finite()).map_or(natural_ratio, |r| r.clamp(0.0, 1.0));
                    let manual_cap = drag_ref.width_lock.filter(|_| drag_ref.ratio_lock().is_none()).map(|l| l.max(bound_min_w));
                    let apply = |nat: f32, pin: bool, r: f32| -> f32 {
                        if pin {
                            bound_pinned_w
                        } else {
                            let w = apply_shrink_ratio(nat, bound_min_w, r);
                            manual_cap.map_or(w, |cap| w.min(cap).max(bound_min_w))
                        }
                    };
                    let ws = nats.iter().enumerate().map(|(i, &nat)| apply(nat, slots[i].pinned, ratio)).collect();
                    let incoming_gap_w = incoming_nat.map(|inc_nat| apply(inc_nat, false, ratio));
                    ResolvedWidths { tab_w: f32::INFINITY, pinned_w: bound_pinned_w, measured_widths: Some(ws), shrink_ratio: Some(ratio), incoming_gap_w, manual_cap }
                }
                (TabOverflow::ShrinkThenScroll { max_width, pinned_width, min_width, .. }, None) => {
                    let n_unpinned = visible_unpinned + usize::from(extra_incoming);
                    let w = self.viewport.map_or(max_width.max(min_width), |v| overflow.tab_width(v - taken, n_unpinned, pinned, gap));
                    ResolvedWidths { tab_w: drag_ref.width_lock.map_or(w, |l| l.max(min_width)), pinned_w: pinned_width, measured_widths: None, shrink_ratio: None, incoming_gap_w: None, manual_cap: None }
                }
                (TabOverflow::Scroll { .. }, ws) => ResolvedWidths { tab_w: f32::INFINITY, pinned_w: bound_pinned_w, measured_widths: ws.map(<[f32]>::to_vec), shrink_ratio: None, incoming_gap_w: None, manual_cap: None },
            }
        };
        let pitches_for = |rw: &ResolvedWidths| -> Rc<[f32]> {
            slots
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    if prepared.hidden[i] {
                        0.0
                    } else if let Some(ws) = &rw.measured_widths {
                        ws[i] + gap
                    } else {
                        match (vertical, t.pinned) {
                            (false, true) => rw.pinned_w + gap,
                            (false, false) => rw.tab_w + gap,
                            (true, _) => (if t.two_line { two_line_height } else { row_height }) + gap,
                        }
                    }
                })
                .collect()
        };
        let mut landing = None;
        let mut prebuilt: Option<(usize, TabItemCore<'a>)> = None;
        let (resolved, pitches, dwell_anim) = if let Some(point) = drag.incoming() {
            // Evaluate drop-onto middle bands and drop midpoints against resting (N-tab) pitches
            // so shrinking N tabs to N+1 slots never shifts hit boundaries under the pointer.
            let rtl_x = resolve_rtl_x(&list_key, &scroll_key, vertical, &auto);
            let resting = compute_widths(false, &drag);
            let resting_pitches = pitches_for(&resting);
            let candidate = if lazy_banded {
                resolve_incoming_band_index(&resting_pitches, room, gap, point, &auto, vertical, rtl_x).and_then(|ci| {
                    let item = build(ci);
                    let ok = item.allow_drop_onto.unwrap_or(strip_drop_onto);
                    snap_allow[ci] = ok;
                    prebuilt = Some((ci, item));
                    ok.then_some(ci)
                })
            } else {
                any_drop_onto
                    .then(|| resolve_incoming_drop_onto(&resting_pitches, room.as_slice(), gap, &snap_allow, point, &auto, vertical, rtl_x))
                    .flatten()
            };
            let step = step_incoming_dwell(&mut drag, candidate, self.drop_onto_dwell, &auto);
            if step.latched {
                (resting, resting_pitches, step.dwell_anim)
            } else {
                let slot = landing_slot(&resting_pitches, room, pinned, point, &auto, vertical, rtl_x);
                landing = Some(slot);
                let opened = compute_widths(true, &drag);
                let opened_pitches = pitches_for(&opened);
                let gap_pitch = if let Some(w) = opened.incoming_gap_w {
                    w + gap
                } else if scroll_content {
                    let rep = opened.measured_widths.as_deref().map_or(opened.tab_w, |ws| mean_unpinned_width(ws, &slots, &prepared.hidden, bound_min_w, bound_max_w));
                    rep + gap
                } else if vertical {
                    row_height + gap
                } else {
                    opened.tab_w + gap
                };
                drag.open_gap(slot, gap_pitch);
                (opened, opened_pitches, step.dwell_anim)
            }
        } else {
            auto_scroll::cancel_dwell(&auto);
            let resting = compute_widths(false, &drag);
            let resting_pitches = pitches_for(&resting);
            (resting, resting_pitches, Anim::INSTANT)
        };
        let ResolvedWidths { tab_w, pinned_w, measured_widths, shrink_ratio, manual_cap, .. } = resolved;
        let representative_w = if let Some(ws) = &measured_widths {
            mean_unpinned_width(ws, &slots, &prepared.hidden, bound_min_w, bound_max_w)
        } else {
            tab_w
        };
        let group_layout = prepared.layout(&pitches, pinned, broken, gap, self.tear, drag_slop, group_unit, barrier);
        let st = Strip {
            base: self.fill.unwrap_or(k.c.bg_deep),
            separator: if k.dark { k.c.layer_02 } else { k.c.layer_03 },
            gap,
            row_height,
            tab_radius: self.tab_radius.unwrap_or_else(|| k.tab_strip_metrics().radius),
            two_line_height,
            link_inset: 8.0,
            count,
            spring: self.spring,
            select_on_drag_start: self.select_on_drag_start.unwrap_or(true),
            allow_drop_onto: strip_drop_onto,
            horizontal_lock: !vertical && !scroll_content,
            shrink_ratio,
            drag_threshold: self.drag_threshold,
            matched: self.matched.map(str::to_owned),
            close_icon: self.close_icon,
            close_tab_stop: self.close_tab_stop,
            hover_none: self.hover_none,
            help_when_truncated: self.help_when_truncated,
            busy: self.busy.unwrap_or_else(|| default_busy(self.busy_essential)),
            words: self.words,
            auto,
            scroll_key,
            list_key,
            layered: layer.is_some(),
            drag,
        };
        let active = self.active;
        // A hover hides its tab's separators by hover groups (`tab::build`); the active tab has none.
        let quiet = |i: usize| active == Some(slots[i].id.as_ref());
        let tear = self.tear.filter(|t| count > 1 || t.lone);
        // Which tabs are built: past `BAND_PAST`, those near what the strip shows, and the ones a
        // gesture, a key or a menu is on wherever they are.
        let shown = (count > BAND_PAST).then(|| {
            let along = if vertical { (row_height + gap) * 6.0 } else { (representative_w + gap) * 4.0 };
            let fallback = if vertical { 1200.0 } else { self.viewport.unwrap_or(2000.0) };
            let (lo, hi) = band(&st.list_key, &st.scroll_key, vertical, &st.auto, along.max(64.0), fallback);
            let mut start = 0.0;
            let mut built: Vec<bool> = pitches
                .iter()
                .zip(room.iter())
                .map(|(p, before)| {
                    start += before;
                    let near = start < hi && start + p > lo;
                    start += p;
                    near
                })
                .collect();
            let keep = [
                Some(0),
                Some(count - 1),
                slots.iter().position(|t| active == Some(t.id.as_ref())),
                st.drag.dragging(),
                st.drag.drop_onto_target(),
                st.drag.incoming_target(),
            ];
            let near_landing = landing.map(|s| [s.checked_sub(1), Some(s)]).unwrap_or_default();
            let dragged_group = st.drag.dragging_group_range().into_iter().flatten();
            for i in keep
                .into_iter()
                .chain(near_landing)
                .flatten()
                .chain(dragged_group)
                .chain(slots.iter().enumerate().filter(|(_, t)| t.keep || t.pinned).map(|(i, _)| i))
            {
                if let Some(b) = built.get_mut(i) {
                    *b = true;
                }
            }
            built
        });
        let mut tabs: Vec<El> = Vec::with_capacity(count.min(BAND_PAST * 2));
        // A run of tabs not built: where it starts, and its length along the strip.
        let mut run: Option<(usize, f32)> = None;
        let space = |tabs: &mut Vec<El>, run: &mut Option<(usize, f32)>, end: usize| {
            let Some((from, len)) = run.take() else { return };
            let el = el().key(format!("{}-unbuilt-{from}", st.list_key)).transition(Transition::none()).a11y_hidden();
            tabs.push(if vertical {
                // A row reaches half the gap past each neighbour, but the first and last don't.
                let ends = (if from == 0 { gap / 2.0 } else { 0.0 }) + (if end == count { gap / 2.0 } else { 0.0 });
                el.w_full().h(len - ends)
            } else {
                // The row's own gap stands after it, as after a tab.
                el.w((len - gap).max(0.0)).h(st.row_height)
            });
        };
        let group_colors: Vec<Option<Color>> = prepared.groups.iter().map(|g| g.color).collect();
        let snap_groups = group_layout.snapshots(group_prefix);
        for g in &prepared.groups {
            group_starts[g.range.start] = true;
        }
        let mut seen_after = broken[count] || group_starts[count];
        for i in (0..count).rev() {
            has_after[i] = seen_after;
            if !prepared.hidden[i] || broken[i] || group_starts[i] {
                seen_after = true;
            }
        }
        // The breaks, each wrapped to carry its gaps and to follow the tabs after a torn-out one.
        let mut pending = breaks.into_iter().zip(pads).peekable();
        let mut pending_groups = prepared
            .groups
            .into_iter()
            .zip(prepared.pads)
            .zip(group_layout.lanes)
            .peekable();
        let mut prev_visible_tab: Option<usize> = None;
        let mut prev_was_tab = false;
        let mut group_ghost_header: Option<El> = None;
        let mut group_ghost_members: Vec<El> = Vec::new();
        let mut place_breaks = |tabs: &mut Vec<El>, upto: usize, prev_was_tab: &mut bool| {
            while let Some((b, pad)) = pending.next_if(|(b, _)| b.before <= upto) {
                let shift = st.drag.break_shift(b.before, vertical);
                let wrap = el().key([st.list_key.as_str(), "-break-", b.key.as_str()].concat()).motion(rune_motion::motion::REFLOW).offset(shift[0], shift[1]).child(b.el);
                tabs.push(if vertical { wrap.w_full().pt(pad[0]).pb(pad[1]) } else { wrap });
                *prev_was_tab = false;
            }
        };
        let mut place_groups = |tabs: &mut Vec<El>, upto: usize, prev_was_tab: &mut bool, ghost_header: &mut Option<El>| {
            while let Some(((g, pad), lane)) = pending_groups.next_if(|((g, _), _)| g.range.start <= upto) {
                let (header, gh) = group::build_header(g, pad, lane, vertical, &st, bind, k);
                if gh.is_some() {
                    *ghost_header = gh;
                }
                tabs.push(header);
                *prev_was_tab = false;
            }
        };
        for i in 0..count {
            if broken[i] || group_starts[i] {
                space(&mut tabs, &mut run, i);
                place_breaks(&mut tabs, i, &mut prev_was_tab);
                place_groups(&mut tabs, i, &mut prev_was_tab, &mut group_ghost_header);
            }
            if prepared.hidden[i] {
                continue;
            }
            if shown.as_ref().is_some_and(|b| !b[i]) {
                let (from, len) = run.unwrap_or((i, 0.0));
                run = Some((from, len + pitches[i]));
                prev_visible_tab = Some(i);
                prev_was_tab = true;
                continue;
            }
            space(&mut tabs, &mut run, i);
            let item = if prebuilt.as_ref().is_some_and(|(pi, _)| *pi == i) {
                prebuilt.take().expect("prebuilt item matches index").1
            } else {
                build(i)
            };
            snap_allow[i] = item.allow_drop_onto.unwrap_or(strip_drop_onto);
            let pin = slots[i].pinned;
            let width = if vertical {
                None
            } else if let Some(ws) = &measured_widths {
                Some(if lazy_banded_content {
                    let nat = if pin {
                        bound_pinned_w
                    } else {
                        let raw = raw_measure_item(&item, slots[i].width);
                        if let Some(cache) = &nat_cache {
                            cache.record(&item.id, raw);
                        }
                        clamp_tab_width(raw, bound_min_w, bound_max_w)
                    };
                    match (pin, shrink_ratio) {
                        (false, Some(r)) => {
                            let w = apply_shrink_ratio(nat, bound_min_w, r);
                            manual_cap.map_or(w, |cap| w.min(cap).max(bound_min_w))
                        }
                        _ => nat,
                    }
                } else {
                    ws[i]
                })
            } else {
                Some(if pin { pinned_w } else { tab_w })
            };
            let tab_pitch = width.map_or(pitches[i], |w| w + gap);
            let reach = [!tabs.is_empty() || run.is_some(), has_after[i]];
            let lead_pad = if vertical && reach[0] { gap / 2.0 } else { 0.0 };
            let (lo, hi) = snap_partitions[i];
            let owning_group = prepared.tab_group[i];
            let at = tab::Place {
                index: i,
                lane: Lane {
                    index: i,
                    lo,
                    hi,
                    pitch: tab_pitch,
                    gap,
                    lead_pad,
                    pitches: pitches.clone(),
                    drop_onto_dwell: self.drop_onto_dwell,
                    pinned: pin,
                    tear,
                    slop: drag_slop,
                },
                unit: group_layout.tab_unit[i],
                in_group: owning_group.is_some(),
                group_accent: owning_group.and_then(|gi| group_colors[gi]),
                width,
                content_width,
                density: if pin { TabDensity::IconOnly } else { width.map_or(TabDensity::Full, |w| TabOverflow::density_for(w / k.text_scale())) },
                active: quiet(i),
                separator: !vertical && prev_was_tab && !quiet(i) && prev_visible_tab.is_some_and(|p| !quiet(p)),
                reach,
                virtual_band: shown.is_some(),
            };
            let (tab, ghost) = tab::build(item, at, prev_visible_tab.map(|p| slots[p].id.as_ref()), &st, bind, k);
            if let Some(ghost) = ghost {
                if st.drag.torn_group_offset().is_some() {
                    group_ghost_members.push(ghost);
                } else if let Some(layer) = layer.as_deref_mut() {
                    layer.push(ghost);
                }
            }
            at_child[i] = Some(tabs.len());
            tabs.push(tab);
            prev_visible_tab = Some(i);
            prev_was_tab = true;
        }
        let kbd_ctx = self.keyboard_reorder.then(|| ListKeyCtx {
            ids: slots.iter().map(|s| s.id.as_ref().to_owned()).collect(),
            partitions: snap_partitions.clone(),
            vertical,
            scroll_key: st.scroll_key.clone(),
        });
        auto_scroll::publish_strip_snapshot(&st.auto, &slots, snap_allow, snap_partitions, prepared.hidden, snap_groups, pinned, self.tear.is_some_and(|t| t.lone));
        space(&mut tabs, &mut run, count);
        place_breaks(&mut tabs, count, &mut prev_was_tab);
        place_groups(&mut tabs, count, &mut prev_was_tab, &mut group_ghost_header);
        if let (Some(layer), Some(header), Some(offset)) = (layer, group_ghost_header, st.drag.torn_group_offset()) {
            layer.push(group::build_ghost(header, group_ghost_members, offset, vertical, &st, k));
        }
        // The incoming tab's place: an empty slot its own length, which the tabs after it make
        // room for on the reorder spring and the tab takes when it's let go.
        if let Some((slot, pitch)) = st.drag.gap() {
            let place = el().key([st.list_key.as_str(), "-incoming"].concat()).transition(Transition::none()).a11y_hidden();
            let place = if vertical { place.w_full().h(pitch) } else { place.w((pitch - gap).max(0.0)).h(st.row_height) };
            let child = at_child.get(slot).copied().flatten().unwrap_or(tabs.len());
            tabs.insert(child, place);
        }
        let dwell_sentinel = bind.has_access().then(|| bind.bind_incoming_dwell(auto_scroll::watch_dwell(&st.list_key, &st.auto, dwell_anim)));
        let reconcile_sentinel = (stale_drag && bind.has_access()).then(|| bind.bind_reconcile_drag(auto_scroll::reconcile_sentinel(&st.list_key), &st.auto));
        let fade = overflow.fade();
        let bar_style = self.scroll_bar.resolve(k);
        let root = if vertical {
            let list = rune_headless::tab_strip::aria_tab_list(col().key(st.list_key.clone()), self.label, None).w_full().pb(fade).children(tabs);
            let list = match kbd_ctx { Some(ctx) => bind.bind_list_key(list, ctx), None => list };
            let basis = vertical_content_height(&pitches, room, gap, st.drag.gap().map_or(0.0, |(_, p)| p), fade);
            let scroll = col().key(st.scroll_key.clone()).w_full().grow(1.0).flex_basis(basis).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).scroll_margin(fade).child(list);
            let scroll = wrap_vertical_scroll(auto_scroll::watch(scroll, &st.auto), &st.scroll_key, fade, st.base, bar_style);
            col().key(self.key).w_full().grow(1.0).min_h(0.0).child(scroll).children(self.trailing).children(dwell_sentinel).children(reconcile_sentinel)
        } else {
            let list = rune_headless::tab_strip::aria_tab_list(row().key(st.list_key.clone()), self.label, None).gap(gap).center_y().children(tabs);
            let list = match kbd_ctx { Some(ctx) => bind.bind_list_key(list, ctx), None => list };
            let scroll = row().key(st.scroll_key.clone()).h(st.row_height).shrink().min_w(0.0).scroll_x().scroll_x_wheel(self.scroll_x_wheel).scroll_fade(ScrollFade::strength(fade).linear().full_at(0.1)).scroll_margin(fade).child(list);
            let scroll = wrap_horizontal_scroll(auto_scroll::watch(scroll, &st.auto), &st.scroll_key, st.row_height, st.base, self.chevrons, bar_style, k);
            // It grows into the space it's given, so its width is what the tabs may share.
            row().key(self.key).h(st.row_height).max_h(st.row_height).grow(1.0).shrink().min_w(0.0).gap(gap).center_y().child(scroll).children(self.trailing).children(dwell_sentinel).children(reconcile_sentinel)
        };
        bind.bind_root_hover(root)
    }
}
