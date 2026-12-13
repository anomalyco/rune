//! Non-generic layout, virtualization band and assembly for [`TabStrip`](super::TabStrip).

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use rune::{Color, El, Icon, ScrollFade, ScrollSpec, Spring, col, el, row};

use super::drag::{Lane, TabDragState, TearOutSpec};
use super::group::{GroupBindCtx, PreparedGroups, TabGroupCore};
use super::{BAND_PAST, TabDensity, TabItemStatus, TabOrientation, TabOverflow, TabSlot, TabWords, auto_scroll, group, tab};
use crate::{IconButton, Kit, ScrollOverflow, Spinner};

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

pub(super) trait TabBind {
    fn has_close(&self) -> bool;
    fn has_access(&self) -> bool;
    fn bind_root_hover(&self, root: El) -> El;
    fn bind_torn_anchor(&self, place: El) -> El;
    fn bind_close_button(&self, button: IconButton, id: String, lock: f32, ratio_lock: Option<f32>) -> IconButton;
    fn bind_tab(&self, slot: El, ctx: TabBindCtx<'_>) -> El;
    fn bind_group_header(&self, header: El, ctx: GroupBindCtx<'_>) -> El;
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
    pub marked: bool,
    pub pulse_seq: u32,
    pub editor: Option<El>,
    pub window_drag: bool,
    pub drag_out: bool,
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
            marked: false,
            pulse_seq: 0,
            editor: None,
            window_drag: false,
            drag_out: false,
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
    pub two_line_height: f32,
    pub link_inset: f32,
    pub count: usize,
    pub spring: Spring,
    pub select_on_drag_start: bool,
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
    pub select_on_drag_start: Option<bool>,
    pub tear: Option<TearOutSpec>,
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
            select_on_drag_start: None,
            tear: None,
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

    pub(super) fn assemble(mut self, k: &Kit, mut layer: Option<&mut Vec<El>>, bind: &dyn TabBind) -> El {
        let vertical = self.orientation == TabOrientation::Vertical;
        let overflow = self.overflow.unwrap_or_else(|| scaled_overflow(if vertical { TabOverflow::VERTICAL_DEFAULT } else { TabOverflow::HORIZONTAL_DEFAULT }, k));
        let overflow = if vertical { overflow } else { self.title_floor.map_or(overflow, |floor| overflow.with_title_floor(floor, k.text_scale())) };
        let row_height = self.row_height.unwrap_or_else(|| k.text_size(28.0));
        let gap = self.gap.unwrap_or(if vertical { 3.0 } else { 6.0 });
        let drag_slop = self.drag_threshold.unwrap_or(super::drag::SLOP);
        let scroll_content = !vertical && matches!(overflow, TabOverflow::Scroll { .. });
        let shrink_intrinsic = !vertical && self.intrinsic_widths && matches!(overflow, TabOverflow::ShrinkThenScroll { .. });
        let content_width = scroll_content || shrink_intrinsic;
        let (bound_min_w, bound_max_w, bound_pinned_w) = match overflow {
            TabOverflow::ShrinkThenScroll { min_width, max_width, pinned_width, .. } => (min_width, max_width, pinned_width),
            TabOverflow::Scroll { .. } => scroll_bounds(self.tab_min_width, self.tab_max_width, self.pinned_tab_width),
        };
        let fallback_w = clamp_tab_width(FALLBACK_CONTENT_WIDTH, bound_min_w, bound_max_w);
        let font = tab::title_font(k);
        let has_close = bind.has_close();
        let hover_none = self.hover_none;
        let measure_item = |item: &TabItemCore<'_>| -> f32 {
            if item.pinned {
                bound_pinned_w
            } else {
                let closable_slot = item.closable && has_close;
                let has_slot = closable_slot || item.status.is_some();
                let touch_status = hover_none && closable_slot && item.status.is_some();
                clamp_tab_width(tab::intrinsic_width(&item.title, has_slot, touch_status, font, k), bound_min_w, bound_max_w)
            }
        };
        // Tabs given whole take the lazy path too: each is built once, in order.
        let (slots, mut build, natural_widths, lazy_banded_content): (Vec<TabSlot<'a>>, Build<'a>, Option<Vec<f32>>, bool) = match self.lazy.take() {
            Some((slots, mut build_fn)) if content_width && slots.len() <= BAND_PAST => {
                let mut items: Vec<Option<TabItemCore<'a>>> = (0..slots.len()).map(|i| Some(build_fn(i))).collect();
                let widths = items.iter().map(|it| it.as_ref().map_or(fallback_w, &measure_item)).collect();
                let take = Box::new(move |i: usize| {
                    items.get_mut(i).and_then(Option::take).unwrap_or_else(|| TabItemCore::new(Cow::Borrowed(""), Cow::Borrowed("")))
                });
                (slots, take, Some(widths), false)
            }
            Some((slots, build_fn)) if content_width => {
                let widths = slots
                    .iter()
                    .map(|t| {
                        if t.pinned {
                            bound_pinned_w
                        } else {
                            let prev = rune::memo::layout_with(&format!("t-{}", t.id), |r| r[2]).filter(|w| w.is_finite() && *w > 0.0);
                            clamp_tab_width(prev.unwrap_or(FALLBACK_CONTENT_WIDTH), bound_min_w, bound_max_w)
                        }
                    })
                    .collect();
                (slots, build_fn, Some(widths), true)
            }
            Some((slots, build_fn)) => (slots, build_fn, None, false),
            None => {
                let slots = self.items.iter().map(|t| TabSlot { id: t.id.clone(), pinned: t.pinned, two_line: t.subtitle.is_some(), keep: t.marked || t.editor.is_some() }).collect();
                let widths = content_width.then(|| self.items.iter().map(&measure_item).collect());
                let mut items: Vec<Option<TabItemCore<'a>>> = std::mem::take(&mut self.items).into_iter().map(Some).collect();
                (slots, Box::new(move |i| items[i].take().expect("a tab builds once")), widths, false)
            }
        };
        let count = slots.len();
        let pinned = slots.iter().filter(|t| t.pinned).count();
        let mut drag = self.drag.take().unwrap_or_default();
        // The breaks in the strip's order, each before a tab that exists or after the last.
        let mut breaks = std::mem::take(&mut self.breaks);
        for b in &mut breaks {
            b.before = b.before.min(count);
        }
        breaks.sort_by_key(|b| b.before);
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
        let mut broken = vec![false; count + 1];
        let mut room = vec![0.0f32; count + 1];
        for (b, pad) in breaks.iter().zip(&pads) {
            broken[b.before] = true;
            room[b.before] += pad[0] + b.length + pad[1];
        }
        let prepared = PreparedGroups::prepare(std::mem::take(&mut self.groups), &slots, pinned, gap, vertical, &broken);
        for (r, hr) in room.iter_mut().zip(&prepared.header_room) {
            *r += *hr;
        }
        let visible_unpinned = (pinned..count).filter(|&i| !prepared.hidden[i]).count();
        let trailing = if self.trailing.is_some() { self.trailing_width.unwrap_or_else(|| k.icon_slot(crate::ControlSize::Large, 28.0)) + gap } else { 0.0 };
        // What a horizontal strip's tabs don't share: the trailing action, breaks, and group headers.
        let taken = trailing + room.iter().sum::<f32>();
        // A tab coming in from another strip takes its share already, so it lands in its gap as is.
        let incoming = usize::from(drag.incoming().is_some());
        let mut shrink_ratio: Option<f32> = None;
        let mut incoming_gap_w: Option<f32> = None;
        let mut resting_intrinsic: Option<Vec<f32>> = None;
        let mut manual_cap: Option<f32> = None;
        let (tab_w, pinned_w, measured_widths) = match (overflow, natural_widths) {
            (TabOverflow::ShrinkThenScroll { max_width, pinned_width, min_width, .. }, Some(nats)) => {
                let floor = if min_width.is_finite() { min_width.max(0.0) } else { 0.0 };
                let mean_nat = mean_unpinned_width(&nats, &slots, &prepared.hidden, min_width, max_width);
                let compute_ratio = |extra: Option<f32>| -> f32 {
                    let Some(v) = self.viewport else { return 1.0 };
                    let n_unpinned = visible_unpinned + usize::from(extra.is_some());
                    let gaps = (n_unpinned + pinned).saturating_sub(1) as f32 * gap;
                    let budget = (v - taken) - pinned as f32 * pinned_width - gaps;
                    let visible_nats = nats
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| !slots[i].pinned && !prepared.hidden[i])
                        .map(|(_, &w)| w)
                        .chain(extra);
                    intrinsic_shrink_ratio(visible_nats, budget, min_width)
                };
                let incoming_nat = (incoming > 0).then_some(mean_nat);
                let natural_ratio = compute_ratio(incoming_nat);
                let ratio = drag.ratio_lock().filter(|r| r.is_finite()).map_or(natural_ratio, |r| r.clamp(0.0, 1.0));
                manual_cap = drag.width_lock.filter(|_| drag.ratio_lock().is_none()).map(|l| l.max(floor));
                let apply = |nat: f32, pin: bool, r: f32| -> f32 {
                    if pin {
                        pinned_width
                    } else {
                        let w = apply_shrink_ratio(nat, min_width, r);
                        manual_cap.map_or(w, |cap| w.min(cap).max(floor))
                    }
                };
                let ws: Vec<f32> = nats.iter().enumerate().map(|(i, &nat)| apply(nat, slots[i].pinned, ratio)).collect();
                if incoming > 0 && drag.width_lock.is_none() {
                    let resting_ratio = compute_ratio(None);
                    if (resting_ratio - ratio).abs() > f32::EPSILON {
                        resting_intrinsic = Some(
                            nats.iter()
                                .enumerate()
                                .map(|(i, &nat)| if prepared.hidden[i] { 0.0 } else { apply(nat, slots[i].pinned, resting_ratio) + gap })
                                .collect(),
                        );
                    }
                }
                if let Some(inc_nat) = incoming_nat {
                    incoming_gap_w = Some(apply(inc_nat, false, ratio));
                }
                shrink_ratio = Some(ratio);
                (f32::INFINITY, pinned_width, Some(ws))
            }
            (TabOverflow::ShrinkThenScroll { max_width, pinned_width, min_width, .. }, None) => {
                let w = self.viewport.map_or(max_width.max(min_width), |v| overflow.tab_width(v - taken, visible_unpinned + incoming, pinned, gap));
                (drag.width_lock.map_or(w, |l| l.max(min_width)), pinned_width, None)
            }
            (TabOverflow::Scroll { .. }, ws) => (f32::INFINITY, bound_pinned_w, ws),
        };
        // Each tab's length along the strip with the gap after it: its width across, its row down.
        let two_line_height = k.text_size(45.0);
        let pitch = |pin: bool, two_line: bool| match (vertical, pin) {
            (false, true) => pinned_w + gap,
            (false, false) => tab_w + gap,
            (true, _) => (if two_line { two_line_height } else { row_height }) + gap,
        };
        let pitches: Rc<[f32]> = slots
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if prepared.hidden[i] {
                    0.0
                } else if let Some(ws) = &measured_widths {
                    ws[i] + gap
                } else {
                    pitch(t.pinned, t.two_line)
                }
            })
            .collect();
        let representative_w = if let Some(ws) = &measured_widths {
            mean_unpinned_width(ws, &slots, &prepared.hidden, bound_min_w, bound_max_w)
        } else {
            tab_w
        };
        let group_layout = prepared.layout(&pitches, pinned, &broken, gap, self.tear, drag_slop);
        let scroll_key = [self.key.as_str(), "-scroll"].concat();
        let auto = auto_scroll::view(&scroll_key);
        let mut landing = None;
        if let Some(point) = drag.incoming() {
            // In ShrinkThenScroll, evaluate drop midpoints against the resting (pre-incoming)
            // tab widths so shrinking N tabs to N+1 slots does not shift every midpoint left and
            // drop past a tab when hovering its leading edge.
            let resting_pitches: Option<Vec<f32>> = resting_intrinsic.or_else(|| {
                let resting_w = match overflow {
                    TabOverflow::ShrinkThenScroll { max_width, min_width, .. }
                        if !vertical && measured_widths.is_none() && drag.width_lock.is_none() =>
                    {
                        self.viewport.map_or(max_width.max(min_width), |v| {
                            overflow.tab_width(v - taken, visible_unpinned, pinned, gap)
                        })
                    }
                    _ => tab_w,
                };
                (resting_w.is_finite() && (resting_w - tab_w).abs() > f32::EPSILON).then(|| {
                    slots
                        .iter()
                        .enumerate()
                        .map(|(i, t)| {
                            if prepared.hidden[i] {
                                0.0
                            } else if t.pinned {
                                pinned_w + gap
                            } else {
                                resting_w + gap
                            }
                        })
                        .collect()
                })
            });
            let hit_pitches = resting_pitches.as_deref().unwrap_or(&pitches);
            let slot = landing_slot(hit_pitches, &room, pinned, point, &auto, vertical);
            landing = Some(slot);
            let gap_pitch = if let Some(w) = incoming_gap_w {
                w + gap
            } else if scroll_content {
                representative_w + gap
            } else {
                pitch(false, false)
            };
            drag.open_gap(slot, gap_pitch);
        }
        let st = Strip {
            base: self.fill.unwrap_or(k.c.bg_deep),
            separator: if k.dark { k.c.layer_02 } else { k.c.layer_03 },
            gap,
            row_height,
            two_line_height,
            link_inset: 8.0,
            count,
            spring: self.spring,
            select_on_drag_start: self.select_on_drag_start.unwrap_or(true),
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
            list_key: [self.key.as_str(), "-list"].concat(),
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
            let (lo, hi) = band(&st.list_key, &st.scroll_key, vertical, along.max(64.0), fallback);
            let mut start = 0.0;
            let mut built: Vec<bool> = pitches
                .iter()
                .zip(&room)
                .map(|(p, before)| {
                    start += before;
                    let near = start < hi && start + p > lo;
                    start += p;
                    near
                })
                .collect();
            let keep = [Some(0), Some(count - 1), slots.iter().position(|t| active == Some(t.id.as_ref())), st.drag.dragging()];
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
        // Where each built tab's element is in `tabs`.
        let mut at_child: Vec<Option<usize>> = vec![None; count];
        // A run of tabs not built: where it starts, and its length along the strip.
        let mut run: Option<(usize, f32)> = None;
        let space = |tabs: &mut Vec<El>, run: &mut Option<(usize, f32)>, end: usize| {
            let Some((from, len)) = run.take() else { return };
            let el = el().key(format!("{}-unbuilt-{from}", st.list_key)).a11y_hidden();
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
        let mut group_starts = vec![false; count + 1];
        for g in &prepared.groups {
            group_starts[g.range.start] = true;
        }
        let mut has_after = vec![false; count];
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
        let barriers: Vec<bool> = (0..=count).map(|j| broken[j] || prepared.boundaries[j]).collect();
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
            let item = build(i);
            let pin = slots[i].pinned;
            let width = if vertical {
                None
            } else if let Some(ws) = &measured_widths {
                Some(if lazy_banded_content {
                    let raw = measure_item(&item);
                    match (pin, shrink_ratio) {
                        (false, Some(r)) => {
                            let floor = if bound_min_w.is_finite() { bound_min_w.max(0.0) } else { 0.0 };
                            let w = apply_shrink_ratio(raw, bound_min_w, r);
                            manual_cap.map_or(w, |cap| w.min(cap).max(floor))
                        }
                        _ => raw,
                    }
                } else {
                    ws[i]
                })
            } else {
                Some(if pin { pinned_w } else { tab_w })
            };
            let tab_pitch = width.map_or(pitches[i], |w| w + gap);
            // A single-tab drag stops at breaks and group boundaries: tabs inside a group stay
            // inside their group, and ungrouped tabs stay outside groups.
            let Range { start: lo, end: hi } = rune_headless::tab_strip::partition_bounds(i, count, pinned, pin, &barriers);
            let owning_group = prepared.tab_group[i];
            let at = tab::Place {
                index: i,
                lane: Lane { index: i, lo, hi, pitch: tab_pitch, pitches: pitches.clone(), pinned: pin, tear, slop: drag_slop },
                unit: group_layout.tab_unit[i],
                in_group: owning_group.is_some(),
                group_accent: owning_group.and_then(|gi| group_colors[gi]),
                width,
                content_width,
                density: if pin { TabDensity::IconOnly } else { width.map_or(TabDensity::Full, |w| TabOverflow::density_for(w / k.text_scale())) },
                active: quiet(i),
                separator: !vertical && prev_was_tab && !quiet(i) && prev_visible_tab.is_some_and(|p| !quiet(p)),
                reach: [!tabs.is_empty() || run.is_some(), has_after[i]],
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
        space(&mut tabs, &mut run, count);
        place_breaks(&mut tabs, count, &mut prev_was_tab);
        place_groups(&mut tabs, count, &mut prev_was_tab, &mut group_ghost_header);
        if let (Some(layer), Some(header), Some(offset)) = (layer, group_ghost_header, st.drag.torn_group_offset()) {
            layer.push(group::build_ghost(header, group_ghost_members, offset, vertical, &st, k));
        }
        // The incoming tab's place: an empty slot its own length, which the tabs after it make
        // room for on the reorder spring and the tab takes when it's let go.
        if let Some((slot, pitch)) = st.drag.gap() {
            let place = el().key([st.list_key.as_str(), "-incoming"].concat()).a11y_hidden();
            let place = if vertical { place.w_full().h(pitch) } else { place.w((pitch - gap).max(0.0)).h(st.row_height) };
            let child = at_child.get(slot).copied().flatten().unwrap_or(tabs.len());
            tabs.insert(child, place);
        }
        let fade = overflow.fade();
        let root = if vertical {
            let list = rune_headless::tab_strip::aria_tab_list(col().key(st.list_key.clone()), self.label, None).w_full().pb(fade).children(tabs);
            let scroll = col()
                .key(st.scroll_key.clone())
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::feather(fade))
                .scroll_margin(fade)
                .child(list);
            let scroll = auto_scroll::watch(scroll, &st.auto);
            col().key(self.key).w_full().grow(1.0).min_h(0.0).child(scroll).children(self.trailing)
        } else {
            let list = rune_headless::tab_strip::aria_tab_list(row().key(st.list_key.clone()), self.label, None).gap(gap).center_y().children(tabs);
            let scroll = row().key(st.scroll_key.clone()).h(st.row_height).shrink().min_w(0.0).scroll_x().scroll_x_wheel(self.scroll_x_wheel).scroll_fade(ScrollFade::strength(fade).linear().full_at(0.1)).scroll_margin(fade).child(list);
            let scroll = auto_scroll::watch(scroll, &st.auto);
            let scroll = if self.chevrons { ScrollOverflow::new(st.scroll_key.clone(), scroll).fill(st.base).build(k).h(st.row_height).shrink().min_w(0.0) } else { scroll };
            // It grows into the space it's given, so its width is what the tabs may share.
            row().key(self.key).grow(1.0).shrink().min_w(0.0).gap(gap).center_y().child(scroll).children(self.trailing)
        };
        bind.bind_root_hover(root)
    }
}

/// The stretch of the strip whose tabs are built, in points along it from its first tab: what
/// the scroll viewport shows, rounded out to whole steps of `step` and a step more each side. The
/// view reads where the list is scrolled to in those steps, so a scroll runs it once a step, not
/// every frame; before the first layout it's the strip's start and `fallback` long.
fn band(list_key: &str, scroll_key: &str, vertical: bool, step: f32, fallback: f32) -> (f32, f32) {
    let a = usize::from(vertical);
    let start = rune::memo::layout_with(list_key, move |r| r[a]);
    let at = start.and_then(|start| rune::memo::window_layout_with(list_key, move |w| ((start - w[a]) / step).floor() as i32)).unwrap_or(0);
    let shows = rune::memo::layout_with(scroll_key, move |r| (r[2 + a] / step).ceil() as i32).unwrap_or((fallback / step).ceil() as i32);
    ((at - 1) as f32 * step, (at + 2 + shows) as f32 * step)
}

/// Fallback width (points) used before layout for unbuilt horizontal `Scroll` lazy tabs and for
/// the incoming drop gap when a horizontal `Scroll` strip has no visible unpinned tabs.
const FALLBACK_CONTENT_WIDTH: f32 = 120.0;

/// Resolves `(min_width, max_width, pinned_width)` for horizontal `TabOverflow::Scroll` strips,
/// defaulting to [`TabOverflow::HORIZONTAL_DEFAULT`]'s bounds and guarding against negative or
/// non-finite values (`max_width` may be `f32::INFINITY` for uncapped content width; `NaN` bounds
/// behave like [`TabOverflow::tab_width`]).
fn scroll_bounds(min_opt: Option<f32>, max_opt: Option<f32>, pinned_opt: Option<f32>) -> (f32, f32, f32) {
    let (def_min, def_max, def_pinned) = match TabOverflow::HORIZONTAL_DEFAULT {
        TabOverflow::ShrinkThenScroll { min_width, max_width, pinned_width, .. } => (min_width, max_width, pinned_width),
        TabOverflow::Scroll { .. } => (28.0, 224.0, 36.0),
    };
    let min_w = match min_opt {
        Some(v) if v.is_nan() => v,
        Some(v) if v.is_finite() => v.max(0.0),
        _ => def_min,
    };
    let max_w = match max_opt {
        Some(v) if v.is_nan() => v,
        Some(v) => v.max(0.0),
        None => def_max,
    };
    let pinned_w = match pinned_opt {
        Some(v) if v.is_finite() => v.max(0.0),
        _ => def_pinned,
    };
    (min_w, max_w, pinned_w)
}

/// Clamps a raw intrinsic tab width against `(min_w, max_w)` without panicking on inverted or
/// `NaN` bounds (`min_w` wins when `min_w > max_w` or `max_w` is `NaN`).
fn clamp_tab_width(raw: f32, min_w: f32, max_w: f32) -> f32 {
    rune_headless::tab_strip::clamp_tab_width(raw, min_w, max_w)
}

/// Mean width of visible unpinned tabs clamped to `(min_w, max_w)`, falling back to
/// `FALLBACK_CONTENT_WIDTH` when none are visible.
fn mean_unpinned_width(ws: &[f32], slots: &[TabSlot<'_>], hidden: &[bool], min_w: f32, max_w: f32) -> f32 {
    let (sum, n) = ws.iter().enumerate().fold((0.0f32, 0usize), |(s, n), (i, &w)| {
        if !slots[i].pinned && !hidden[i] && w.is_finite() { (s + w, n + 1) } else { (s, n) }
    });
    clamp_tab_width(if n > 0 { sum / n as f32 } else { FALLBACK_CONTENT_WIDTH }, min_w, max_w)
}

/// Proportional shrink ratio in `0.0..=1.0` for unpinned tabs sharing `budget` points above
/// `min_width`, so all unpinned tabs reach `min_width` together before scrolling.
fn intrinsic_shrink_ratio(naturals: impl Iterator<Item = f32>, budget: f32, min_width: f32) -> f32 {
    let floor = if min_width.is_finite() { min_width.max(0.0) } else { 0.0 };
    let (mut total_floor, mut total_excess) = (0.0f32, 0.0f32);
    for nat in naturals {
        total_floor += nat.min(floor);
        total_excess += (nat - floor).max(0.0);
    }
    if total_excess <= 0.0 || !budget.is_finite() {
        return if budget.is_nan() || budget.is_sign_positive() { 1.0 } else { 0.0 };
    }
    ((budget - total_floor) / total_excess).clamp(0.0, 1.0)
}

/// Applies `ratio` to natural width `nat` above `min_width`: `min + (nat - min) * ratio`.
fn apply_shrink_ratio(nat: f32, min_width: f32, ratio: f32) -> f32 {
    let floor = if min_width.is_finite() { min_width.max(0.0) } else { 0.0 };
    if nat <= floor { nat } else { floor + (nat - floor) * ratio }
}

/// The slot a tab dragged in from another strip lands in at `point` (view points): after each
/// unpinned tab whose middle the point has passed, measured with each tab's own length (`pitches`)
/// from where the strip's viewport drew and how far it has scrolled.
fn landing_slot(pitches: &[f32], room: &[f32], pinned: usize, point: [f32; 2], auto: &auto_scroll::View, vertical: bool) -> usize {
    let a = usize::from(vertical);
    let along = point[a] - auto_scroll::rect(auto)[a] + auto_scroll::offset(auto, vertical);
    rune_headless::tab_strip::landing_slot_along(pitches, room, pinned, along)
}
