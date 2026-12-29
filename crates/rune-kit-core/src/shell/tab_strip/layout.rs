//! Non-generic layout, virtualization band and assembly for [`TabStrip`](super::TabStrip).

use std::borrow::Cow;
use std::rc::Rc;
use std::time::Duration;

use rune::{Anim, Color, El, Icon, Spring, TextStyle};

mod cold;
mod resolve;

pub(super) use resolve::SlotRef;
use resolve::{IncomingCtx, IncomingScratch, MeasureSpec, ResolvedWidths, ScrollChrome, TabSource, WidthCtx};
use super::drag::{DEFAULT_DROP_ONTO_DWELL, Lane, TabDragState, TearOutSpec};
use super::group::{GroupBindCtx, GroupLayout, PreparedGroups, TabGroupCore, TabStripScratch, with_tab_strip_scratch};
use super::widths::{StripNaturalCache, scroll_bounds, shrink_intrinsic_bounds};
use super::{BAND_PAST, TabDensity, TabItemStatus, TabOrientation, TabOverflow, TabSlot, TabWords, auto_scroll, tab};
use crate::containers::ViewportScrollBar;
use crate::{IconButton, Kit, Spinner};

pub(super) type Wrap<'a> = Box<dyn FnOnce(El, TabDensity) -> El + 'a>;
pub(super) type Build<'a> = Box<dyn FnMut(usize) -> TabItemCore<'a> + 'a>;

pub(super) struct TabBindCtx<'a> {
    pub id: &'a str,
    pub lane: Lane,
    pub vertical: bool,
    pub row_h: f32,
    pub lock: f32,
    pub ratio_lock: Option<f32>,
    pub click_slop: Option<f32>,
    pub closable: bool,
    pub select_early: bool,
    pub active: bool,
    pub window_drag: bool,
    pub drag_out: bool,
    pub press_on_down: bool,
    pub decorated: bool,
    pub scroll_key: &'a str,
    pub auto: &'a Rc<auto_scroll::View>,
}

pub(super) struct ListKeyCtx {
    pub ids: Vec<String>,
    pub partitions: Vec<(usize, usize)>,
    pub vertical: bool,
    pub list_key: String,
    pub scroll_key: String,
}

pub(super) trait TabBind {
    fn has_close(&self) -> bool;
    fn has_access(&self) -> bool;
    fn state_type_id(&self) -> std::any::TypeId;
    fn tab_handler_mask(&self) -> u16;
    fn bind_root_hover(&self, root: El) -> El;
    fn bind_incoming_dwell(&self, sentinel: El) -> El;
    fn bind_reconcile_drag(&self, sentinel: El, auto: &Rc<auto_scroll::View>) -> El;
    fn bind_torn_anchor(&self, place: El) -> El;
    fn bind_close_button(&self, button: IconButton, id: String, lock: f32, ratio_lock: Option<f32>) -> IconButton;
    fn bind_tab(&self, pill: El, slot: El, ctx: TabBindCtx<'_>) -> (El, El);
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
    pub italic: bool,
    pub pulse_seq: u32,
    pub editor: Option<El>,
    pub window_drag: bool,
    pub drag_out: bool,
    pub press_on_down: bool,
    pub on_secondary_press: Option<rune::PointerHandler>,
    pub controls: Option<String>,
    pub description: Option<String>,
    pub allow_drop_onto: Option<bool>,
    pub width: Option<f32>,
    pub wrap: Option<Wrap<'a>>,
    pub memo_version: Option<u64>,
}

impl<'a> TabItemCore<'a> {
    pub(super) fn new(id: Cow<'a, str>, title: Cow<'a, str>) -> Self {
        TabItemCore {
            id, title, subtitle: None, help: None, help_detail: None, avatar: None, icon: None,
            status: None, pinned: false, closable: true, close_label: None, marked: false, italic: false,
            pulse_seq: 0, editor: None, window_drag: false, drag_out: false, press_on_down: false,
            on_secondary_press: None, controls: None, description: None, allow_drop_onto: None, width: None, wrap: None,
            memo_version: None,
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
    pub title_font: TextStyle,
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
    pub custom_busy: bool,
    pub words: TabWords,
    pub scroll_key: String,
    pub list_key: String,
    /// A torn-out tab floats in the caller's layer ([`TabStrip::build_layered`](super::TabStrip::build_layered)).
    pub layered: bool,
    /// Where the scroll viewport is, for scrolling it while a tab is dragged near an end.
    pub auto: Rc<auto_scroll::View>,
    /// Precomputed 128-bit memo digests shared across all tabs of this strip build.
    pub memo: tab::StripMemo,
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

#[cold]
#[inline(never)]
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
    pub tab_radius: Option<f32>,
    pub title_font: Option<TextStyle>,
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
            title_font: None,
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
        let title_font = self.title_font.unwrap_or_else(|| tab::title_font(k));
        let measure = MeasureSpec { bound_min_w, bound_max_w, bound_pinned_w, font: title_font, has_close: bind.has_close(), hover_none: self.hover_none };
        let mut nat_cache: Option<StripNaturalCache> = None;
        let strip_drop_onto = self.allow_drop_onto;
        s.init_entry();
        let (mut source, has_natural, lazy_banded, lazy_banded_content) = match self.lazy.take() {
            Some((slots, build_fn)) => {
                let init = cold::LazyInit { list_key: &list_key, scroll_content, content_width, strip_drop_onto, measure };
                cold::init_lazy_source(slots, build_fn, init, &mut nat_cache, s, k)
            }
            None => {
                let items = std::mem::take(&mut self.items);
                if content_width {
                    cold::measure_eager_widths(&items, &measure, k, &mut s.natural_widths);
                }
                s.snap_allow.extend(items.iter().map(|t| t.allow_drop_onto.unwrap_or(strip_drop_onto)));
                (TabSource::Eager(items), content_width, false, false)
            }
        };
        let slots = source.slots();
        let count = slots.len();
        let pinned = (0..count).filter(|&i| slots.pinned(i)).count();
        let had_drag = self.drag.is_some();
        let mut drag = self.drag.take().unwrap_or_default();
        let mut breaks = std::mem::take(&mut self.breaks);
        s.init_layout(count);
        if !breaks.is_empty() {
            cold::prepare_breaks(&mut breaks, count, vertical, gap, s);
        }
        let TabStripScratch {
            broken, room, barriers, at_child, group_starts, has_after, ranges, barrier, group_unit, group_prefix,
            snap_allow, snap_partitions, pads, natural_widths, widths, pitches, built, group_colors, key_buf,
        } = s;
        let any_drop_onto = lazy_banded || snap_allow.iter().any(|&f| f);
        let prepared = if self.groups.is_empty() {
            PreparedGroups { groups: Vec::new(), pads: Vec::new(), tab_ids: Vec::new(), tab_group: vec![None; count], hidden: vec![false; count], header_room: vec![0.0; count + 1], boundaries: vec![false; count + 1] }
        } else {
            cold::prepare_groups(std::mem::take(&mut self.groups), slots, pinned, gap, vertical, broken, ranges)
        };
        barriers.extend((0..=count).map(|j| broken[j] || prepared.boundaries[j]));
        snap_partitions.extend((0..count).map(|i| {
            let r = rune_headless::tab_strip::partition_bounds(i, count, pinned, slots.pinned(i), barriers.as_slice());
            (r.start, r.end)
        }));
        let stale_drag = had_drag && cold::reconcile_drag_slots(&mut drag, slots, &prepared, snap_partitions, broken, pinned);
        if !prepared.groups.is_empty() {
            for (r, hr) in room.iter_mut().zip(&prepared.header_room) { *r += *hr; }
        }
        let visible_unpinned = (pinned..count).filter(|&i| !prepared.hidden[i]).count();
        let trailing = if self.trailing.is_some() { self.trailing_width.unwrap_or_else(|| k.icon_slot(crate::ControlSize::Large, 28.0)) + gap } else { 0.0 };
        // What a horizontal strip's tabs don't share: the trailing action, breaks, and group headers.
        let taken = trailing + room.iter().sum::<f32>();
        let two_line_height = k.text_size(45.0);
        let scroll_key = [self.key.as_str(), "-scroll"].concat();
        let auto = auto_scroll::view(&scroll_key);
        let natural_slice = has_natural.then_some(natural_widths.as_slice());
        let (slots, lazy_build) = source.split_slots_and_build();
        let wctx = WidthCtx {
            overflow, vertical, scroll_content, viewport: self.viewport, visible_unpinned, pinned, gap, taken,
            row_height, two_line_height, bound_min_w, bound_max_w, bound_pinned_w, slots,
            hidden: &prepared.hidden, natural_widths: natural_slice,
        };
        let (resolved, landing, mut prebuilt, dwell_anim) = if let Some(point) = drag.incoming() {
            let inc = IncomingCtx {
                list_key: &list_key, scroll_key: &scroll_key, room, auto: &auto,
                drop_onto_dwell: self.drop_onto_dwell, lazy_banded, any_drop_onto, strip_drop_onto,
            };
            let out = resolve::resolve_incoming(point, &wctx, &inc, &mut drag, IncomingScratch { widths, pitches, snap_allow }, lazy_build);
            (out.resolved, out.landing, out.prebuilt, out.dwell_anim)
        } else {
            auto_scroll::cancel_dwell(&auto);
            let resting = resolve::compute_widths(&wctx, false, &drag, widths);
            resolve::fill_pitches(&wctx, &resting, widths, pitches);
            (resting, None, None, Anim::INSTANT)
        };
        let pitches: Rc<[f32]> = Rc::from(pitches.as_slice());
        let ResolvedWidths { tab_w, pinned_w, measured, shrink_ratio, manual_cap, .. } = resolved;
        let measured_widths = measured.slice(natural_slice, widths.as_slice());
        let group_layout = if prepared.groups.is_empty() {
            GroupLayout { tab_unit: (0..count).map(|i| i.checked_sub(pinned)).collect(), lanes: Vec::new() }
        } else {
            cold::layout_groups(&prepared, &pitches, pinned, broken, (gap, self.tear, drag_slop), (group_unit, barrier))
        };
        let mut st = Strip {
            base: self.fill.unwrap_or(k.c.bg_deep),
            separator: if k.dark { k.c.layer_02 } else { k.c.layer_03 },
            gap, row_height,
            tab_radius: self.tab_radius.unwrap_or_else(|| k.tab_strip_metrics().radius),
            title_font,
            two_line_height, link_inset: 8.0, count, spring: self.spring,
            select_on_drag_start: self.select_on_drag_start.unwrap_or(true),
            allow_drop_onto: strip_drop_onto,
            horizontal_lock: !vertical && !scroll_content,
            shrink_ratio, drag_threshold: self.drag_threshold,
            matched: self.matched.map(str::to_owned),
            close_icon: self.close_icon, close_tab_stop: self.close_tab_stop,
            hover_none: self.hover_none, help_when_truncated: self.help_when_truncated,
            busy: self.busy.unwrap_or_else(|| default_busy(self.busy_essential)),
            custom_busy: self.busy.is_some(),
            words: self.words, auto, scroll_key, list_key, layered: layer.is_some(), drag,
            memo: tab::StripMemo::default(),
        };
        if count > 0 {
            st.memo = tab::StripMemo::new(&st, &pitches, self.busy_essential, bind, k);
        }
        let st = st;
        let active = self.active;
        let tear = self.tear.filter(|t| count > 1 || t.lone);
        // Which tabs are built: past `BAND_PAST`, those near what the strip shows, and the ones a
        // gesture, a key or a menu is on wherever they are.
        let has_shown = count > BAND_PAST;
        if has_shown {
            let args = cold::BandArgs {
                vertical, viewport: self.viewport, active, landing, tab_w, bounds: (bound_min_w, bound_max_w),
                measured_widths, hidden: &prepared.hidden, slots: source.slots(),
            };
            cold::fill_shown_band(args, &st, &pitches, room, built);
        }
        let mut tabs: Vec<El> = Vec::with_capacity(count.min(BAND_PAST * 2));
        // A run of tabs not built: where it starts, and its length along the strip.
        let mut run: Option<(usize, f32)> = None;
        let space = |tabs: &mut Vec<El>, run: &mut Option<(usize, f32)>, end: usize| {
            if let Some(span) = run.take() {
                resolve::push_unbuilt_space(tabs, span, end, count, (vertical, gap, st.row_height), &st.list_key);
            }
        };
        let snap_groups = if prepared.groups.is_empty() {
            Vec::new()
        } else {
            cold::collect_group_meta(&prepared.groups, &group_layout, group_colors, group_starts, group_prefix)
        };
        let mut seen_after = broken[count] || group_starts[count];
        for i in (0..count).rev() {
            has_after[i] = seen_after;
            if !prepared.hidden[i] || broken[i] || group_starts[i] { seen_after = true; }
        }
        let mut dec = cold::Decorations::new(breaks, pads, prepared.groups, prepared.pads, group_layout.lanes, vertical, key_buf);
        let lazy_wctx = cold::LazyWidthCtx { measure, nat_cache: nat_cache.as_ref(), shrink_ratio, manual_cap };
        let mut prev_visible_tab: Option<usize> = None;
        let mut prev_was_tab = false;
        for i in 0..count {
            if broken[i] || group_starts[i] {
                space(&mut tabs, &mut run, i);
                dec.place_upto(i, &st, bind, k, &mut tabs, &mut prev_was_tab);
            }
            if prepared.hidden[i] { continue; }
            if has_shown && !built[i] {
                let (from, len) = run.unwrap_or((i, 0.0));
                run = Some((from, len + pitches[i]));
                prev_visible_tab = Some(i);
                prev_was_tab = true;
                continue;
            }
            space(&mut tabs, &mut run, i);
            let (item, owned_id) = source.take_item(i, &mut prebuilt);
            let slots = source.slots();
            let item_id = owned_id.as_deref().unwrap_or_else(|| slots.id(i));
            snap_allow[i] = item.allow_drop_onto.unwrap_or(strip_drop_onto);
            let pin = slots.pinned(i);
            let width = if vertical {
                None
            } else if let Some(ws) = measured_widths {
                Some(if lazy_banded_content { cold::lazy_tab_width(item_id, &item, slots.width(i), pin, &lazy_wctx, k) } else { ws[i] })
            } else {
                Some(if pin { pinned_w } else { tab_w })
            };
            let tab_pitch = width.map_or(pitches[i], |w| w + gap);
            let reach = [!tabs.is_empty() || run.is_some(), has_after[i]];
            let lead_pad = if vertical && reach[0] { gap / 2.0 } else { 0.0 };
            let (lo, hi) = snap_partitions[i];
            let owning_group = prepared.tab_group[i];
            let is_active = active == Some(slots.id(i));
            let at = tab::Place {
                index: i,
                lane: Lane {
                    index: i, lo, hi, pitch: tab_pitch, gap, lead_pad, pitches: Rc::clone(&pitches),
                    drop_onto_dwell: self.drop_onto_dwell, pinned: pin, tear, slop: drag_slop,
                },
                unit: group_layout.tab_unit[i],
                in_group: owning_group.is_some(),
                group_accent: owning_group.and_then(|gi| group_colors[gi]),
                width, content_width,
                density: if pin { TabDensity::IconOnly } else { width.map_or(TabDensity::Full, |w| TabOverflow::density_for(w / k.text_scale())) },
                active: is_active,
                separator: !vertical && prev_was_tab && !is_active && prev_visible_tab.is_some_and(|p| active != Some(slots.id(p))),
                reach, virtual_band: has_shown,
            };
            let (tab_el, ghost) = tab::build(item_id, item, at, prev_visible_tab.map(|p| slots.id(p)), &st, bind, k);
            if let Some(ghost) = ghost { dec.push_ghost(ghost, &st.drag, layer.as_deref_mut()); }
            at_child[i] = Some(tabs.len());
            tabs.push(tab_el);
            prev_visible_tab = Some(i);
            prev_was_tab = true;
        }
        let kbd_ctx = cold::publish_and_kbd(self.keyboard_reorder, vertical, &st, auto_scroll::StripSnapshot {
            slots: source.slots(), allow: snap_allow.as_slice(), partitions: snap_partitions.as_slice(),
            hidden: prepared.hidden, groups: snap_groups, pinned_count: pinned, tear_lone: self.tear.is_some_and(|t| t.lone),
        });
        space(&mut tabs, &mut run, count);
        if broken[count] || group_starts[count] { dec.place_upto(count, &st, bind, k, &mut tabs, &mut prev_was_tab); }
        if let (Some(layer), Some(offset)) = (layer, st.drag.torn_group_offset()) { dec.flush_ghost(layer, offset, &st, k); }
        if let Some((slot, pitch)) = st.drag.gap() { dec.insert_incoming_gap(slot, pitch, &st, at_child, &mut tabs); }
        resolve::wrap_scroll_chrome(ScrollChrome {
            key: self.key, label: self.label, vertical, gap, fade: overflow.fade(),
            scroll_x_wheel: self.scroll_x_wheel, chevrons: self.chevrons, scroll_bar: self.scroll_bar,
            trailing: self.trailing, dwell_anim, stale_drag, kbd_ctx, pitches: &pitches, room,
        }, tabs, &st, bind, k)
    }
}
