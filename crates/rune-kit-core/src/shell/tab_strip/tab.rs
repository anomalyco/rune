//! One tab of a [`TabStrip`](super::TabStrip): its pill, avatar, title, status mark and close
//! button, with the press, drag, hover and middle-click handlers on its slot.

use std::borrow::Cow;
use std::hash::Hash;
use std::rc::Rc;

use rune::memo::{PairHasher, cached};
use rune::{Anim, Beat, Color, Easing, El, MotionIntent, Sequence, SpringPair, TextStyle, Transition, col, el, icon, row, text};

use super::drag::{
    DROP_ONTO_DRAGGED_OPACITY, DROP_ONTO_DRAGGED_SCALE, DROP_TARGET_BORDER_WIDTH, DROP_TARGET_FILL_ALPHA, Lane,
    TearOutSpec,
};
use super::layout::{Strip, TabBind, TabBindCtx, TabItemCore};
use super::{TabDensity, TabItemStatus, TabWords};
use crate::{ControlSize, FocusRingMetrics, Kit};

mod heading;
mod press;
mod slot;

pub(super) use heading::{intrinsic_width, title_font};
use heading::{title, title_hides_on_hover};
pub(super) use press::{DragTarget, drag_down, drag_move, drag_up};
use slot::{close_slot, dot_color, status_slot, status_words};

/// 4 points in from the tab's end.
const SLOT_END: f32 = 4.0;

/// The status and close slot (`tab-close`): 20 points, growing with the small close button.
fn slot_side(k: &Kit) -> f32 {
    k.icon_slot(ControlSize::Small, 20.0)
}

/// Horizontal pill padding (`px(6.0)`), leading scaled 16 pt mark, and 6 pt gap before the title.
fn lead_chrome(k: &Kit) -> f32 {
    6.0 + k.text_size(16.0) + 6.0 + 6.0
}
/// Status dots: 7 points in the slot, 6 on an icon-only tab's avatar corner.
const DOT: f32 = 7.0;
const BADGE: f32 = 6.0;
/// The title fades out over its last 16 points (`tab-nav.css`'s mask).
const FADE: f32 = 16.0;

/// A prompt arriving in a background tab rings it once: in over 180 ms, out by 900 ms.
static PULSE: [Beat; 3] = [
    Beat::new(0.0).opacity(0.0),
    Beat::new(0.18).opacity(1.0).easing(Easing::EASE_OUT),
    Beat::new(0.9).opacity(0.0).easing(Easing::EASE_OUT),
];

/// Where tab `index` sits and how it reads, worked out by the strip.
pub(super) struct Place {
    pub index: usize,
    pub lane: Lane,
    /// Its unpinned strip unit index (shared by a group header and its member tabs).
    pub unit: Option<usize>,
    /// Whether this tab belongs to a [`TabGroup`](super::TabGroup).
    pub in_group: bool,
    /// Optional accent colour from the owning [`TabGroup`](super::TabGroup).
    pub group_accent: Option<Color>,
    /// Its width across a horizontal strip; `None` fills a vertical one.
    pub width: Option<f32>,
    /// Sized to its intrinsic label width (`TabOverflow::Scroll` or `TabStrip::intrinsic_widths` horizontally).
    pub content_width: bool,
    pub density: TabDensity,
    pub active: bool,
    /// A separator stands before it: neither it nor the tab before it is active. Either one's
    /// hover hides it, by Rune's hover groups, so a hover commits nothing.
    pub separator: bool,
    /// Whether something stands before it and after it in the list, a tab or a break: a
    /// vertical row reaches half the gap toward each.
    pub reach: [bool; 2],
    /// Built inside a scroll-virtualized band (`count > BAND_PAST`): mounts its subtree whole
    /// and retires immediately without a presence transition so scrolling avoids offscreen layers.
    pub virtual_band: bool,
}

#[inline(never)]
fn stack_join<'a>(buf: &'a mut [u8; 128], a: &str, b: &str, c: &str) -> Option<&'a str> {
    let ab = a.len().checked_add(b.len())?;
    let len = ab.checked_add(c.len())?;
    if len > buf.len() {
        return None;
    }
    buf[..a.len()].copy_from_slice(a.as_bytes());
    buf[a.len()..ab].copy_from_slice(b.as_bytes());
    buf[ab..len].copy_from_slice(c.as_bytes());
    std::str::from_utf8(&buf[..len]).ok()
}

#[cold]
#[inline(never)]
fn hover_key_heap(list_key: &str, id: &str) -> Rc<str> {
    Rc::from([list_key, "-hover-", id].concat())
}

/// The hover group a tab shares with the separator after it (`Place::separator` of the next),
/// formatted on a 128-byte stack buffer so `Rc<str>` allocates directly without a temporary
/// `String`.
#[inline(never)]
fn hover_key(list_key: &str, id: &str) -> Rc<str> {
    let mut buf = [0u8; 128];
    match stack_join(&mut buf, list_key, "-hover-", id) {
        Some(key) => Rc::from(key),
        None => hover_key_heap(list_key, id),
    }
}

#[cold]
#[inline(never)]
fn keyed_joined_heap(a: &str, b: &str, c: &str) -> El {
    el().key([a, b, c].concat().as_str())
}

/// Builds an element keyed `{a}{b}{c}` on the stack when it fits, avoiding a temporary heap
/// `String` when `El::key` stores short keys inline.
#[inline(never)]
fn keyed_joined(a: &str, b: &str, c: &str) -> El {
    let mut buf = [0u8; 128];
    match stack_join(&mut buf, a, b, c) {
        Some(key) => el().key(key),
        None => keyed_joined_heap(a, b, c),
    }
}

/// The tab, and while it's torn out of a layered strip, its copy floating over the window: a tab
/// inside the strip stays inside the strip's clip. `id` is this tab's id; `prev` is the id of
/// the tab before it.
///
/// What its hover changes (the wash, the title's fade, the close button, the slot's ground and
/// the separators either side) is drawn by Rune's hover groups, not from state, so a hover runs
/// no view.
pub(super) fn build(id: &str, item: TabItemCore<'_>, at: Place, prev: Option<&str>, st: &Strip, bind: &dyn TabBind, k: &Kit) -> (El, Option<El>) {
    let lifted = st.drag.dragging() == Some(at.index)
        || (at.in_group && at.unit.is_some() && st.drag.dragging_group_unit() == at.unit);
    let opaque_unversioned = item.memo_version.is_none()
        && (st.memo.has_handlers
            || item.wrap.is_some()
            || item.on_secondary_press.is_some()
            || item.avatar.is_some()
            || (item.status == Some(TabItemStatus::Busy) && st.custom_busy));
    if lifted || item.editor.is_some() || opaque_unversioned {
        return build_inner(id, item, at, prev, st, bind, k);
    }
    let digest = tab_memo_digest(id, &item, &at, prev, st);
    // `ghost` is only produced when `torn` (which requires `lifted`), so it is always `None` here.
    (cached(digest, move || build_inner(id, item, at, prev, st, bind, k).0), None)
}

fn build_inner(id: &str, item: TabItemCore<'_>, at: Place, prev: Option<&str>, st: &Strip, bind: &dyn TabBind, k: &Kit) -> (El, Option<El>) {
    note_tab_build();
    let c = &k.c;
    let vertical = at.width.is_none();
    let tab_lifted = st.drag.dragging() == Some(at.index);
    let group_lifted = at.in_group && at.unit.is_some() && st.drag.dragging_group_unit() == at.unit;
    let lifted = tab_lifted || group_lifted;
    let torn = lifted && st.drag.torn_out();
    let group_torn = group_lifted && st.drag.torn_out();
    let editing = item.editor.is_some();
    let status = item.status;
    let icon_only = at.density == TabDensity::IconOnly;
    let dotted = matches!(status, Some(TabItemStatus::Attention | TabItemStatus::Unread | TabItemStatus::Failed));
    let busy = status == Some(TabItemStatus::Busy);
    let saved = status == Some(TabItemStatus::Saved);
    let closable = item.closable && !item.pinned && bind.has_close() && !editing;
    let two_line = vertical && item.subtitle.is_some();

    let item_allows_drop_onto = item.allow_drop_onto.unwrap_or(st.allow_drop_onto);
    let drop_onto_target = !lifted && item_allows_drop_onto && (st.drag.drop_onto_target() == Some(at.index) || st.drag.incoming_target() == Some(at.index));
    // The tab paints the window's deep background under an overlay: accent tint when targeted for
    // drop-onto, pressed while it's the active or dragged one, the hover wash under the pointer.
    let overlay = if drop_onto_target {
        c.bg_accent.alpha(DROP_TARGET_FILL_ALPHA)
    } else if at.active || lifted || editing {
        c.pressed
    } else if item.marked {
        c.hover
    } else {
        Color::TRANSPARENT
    };
    // The tab's own colour, opaque: the strip's ground under the overlay, layered as the GPU paints the pill.
    let composite = [st.base, overlay];
    let h = if two_line { st.two_line_height } else { st.row_height };

    // The keyboard ring goes on the pill, inside it: the strip scrolls and would clip a ring
    // drawn outside, and a vertical slot reaches into the gaps (`tabs.css`, opencode#64909).
    let fr = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
    let mut pill = row().key("pill").w_full().h(h).radius(st.tab_radius).center_y().focus_ring(fr.width, fr.offset, c.border_focus);
    pill = if lifted {
        grounded(pill, composite, st.tab_radius)
    } else if drop_onto_target {
        style_drop_target(pill, overlay, c.border_focus)
    } else {
        pill.fill(if at.active || editing || item.marked { overlay } else { Color::TRANSPARENT })
    };
    // The hover wash, instant as the web's `:hover` is: the slot's own on a horizontal tab; a
    // vertical slot reaches into the gaps, so its pill carries the wash as a layer.
    let washes = !at.active && !lifted && !editing && !item.marked && !drop_onto_target;
    if vertical {
        pill = attach_vertical_hover(pill, st.tab_radius, c.hover, washes);
    }
    pill = match (vertical, icon_only) {
        (true, _) => pill.px(st.link_inset).gap(if two_line { 6.0 } else { 8.0 }),
        (false, true) => pill.justify_center(),
        (false, false) => pill.px(6.0).gap(6.0),
    };

    // A busy or saved icon-only tab draws its mark in the centered slot over the avatar.
    let lead_el = match icon_only && (busy || saved) {
        true => row().key("avatar").size(k.text_size(16.0), k.text_size(16.0)),
        false => lead(item.avatar, item.icon, at.active, icon_only && dotted, status, k),
    };
    // Without hover every closable tab shows its slot: the title fades 24 before the tab's end, 44 with a status mark beside the close button.
    let touch = st.hover_none && closable && !icon_only;
    let has_slot = closable || status.is_some();
    let room = SLOT_END + slot_side(k) * if touch && status.is_some() { 2.0 } else { 1.0 };
    let auto_help = st.help_when_truncated && item.help.is_none() && !editing;
    let slot_auto_title = auto_help && (item.pinned || title_hides_on_hover(&at, has_slot, room, k));
    let auto_label_help = auto_help && !slot_auto_title;
    let title_el = (!icon_only).then(|| {
        title(&item.title, item.editor, &at, TitleLook { vertical, slot_at_rest: status.is_some() || touch, has_slot, room, font: st.title_font, italic: item.italic }, k)
    });
    pill = match (item.subtitle, title_el) {
        (Some(sub), Some(t)) if vertical => attach_two_line(pill, lead_el, t, sub, auto_label_help, k),
        (_, Some(t)) => pill.child(lead_el).child(t),
        (_, None) => pill.child(lead_el),
    };
    // What the pointer lays over the slot's ground where the tab has no overlay of its own.
    let look = SlotLook {
        status, active: at.active, icon_only, hover_overlay: (overlay == Color::TRANSPARENT).then_some(c.hover),
        closable, composite, h, width: at.width, touch,
    };
    if has_slot && let Some(s) = status_slot(&look, st, id, k) {
        pill = pill.child(s);
    }
    if let Some(accent) = at.group_accent {
        pill = attach_group_accent(pill, accent, vertical);
    }
    if item.pulse_seq > 0 && !at.active {
        pill = attach_pulse(pill, item.pulse_seq, st.tab_radius, c.border_strong);
    }

    // Vertical rows reach half the gap above and below, so no press between them misses.
    let (before, after) = match vertical {
        true => (if at.reach[0] { st.gap / 2.0 } else { 0.0 }, if at.reach[1] { st.gap / 2.0 } else { 0.0 }),
        false => (0.0, 0.0),
    };
    let shift = st.drag.tab_shift(at.index, at.unit, vertical);
    let reordering = st.drag.gap_open() || st.drag.reordering_or_pressed();
    let mut slot = apply_help(
        keyed_joined("t-", id, ""), item.help, item.help_detail, item.title.as_ref(),
        (slot_auto_title, auto_label_help, two_line),
    );
    slot = slot
        // `:is(:hover, :has(:focus-visible))`: Tab reaching it shows its close button and wash.
        .hover_group_focus()
        // The separator after it hides with it.
        .hover_group_shared(hover_key(&st.list_key, id))
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        // Tabs step aside for a drag on the reorder spring; everything else reflows.
        .motion(if reordering { st.spring } else { rune_motion::motion::REFLOW })
        .offset(shift[0], shift[1]);
    slot = apply_slot_transition(slot, at.virtual_band);
    slot = match at.width {
        Some(w) if washes => slot.w(w).h(h).radius(st.tab_radius).hover(c.hover),
        Some(w) => slot.w(w).h(h),
        None => slot.w_full().h(before + h + after).pt(before).pb(after),
    };
    if at.separator {
        slot = attach_separator(slot, prev, h, st, k);
    }
    let ghost = (torn && st.layered && !st.drag.handed_off()).then(|| {
        build_torn_ghost(id, &pill, at.width, group_torn, (h, shift), st, k)
    });
    let has_ghost = ghost.is_some();
    let mut pill = if has_ghost { empty_pill(h) } else { pill };
    if !has_ghost {
        pill = pill.label(item.title.into_owned());
        pill = match item.description {
            Some(d) => pill.description(d),
            None => match status {
                Some(s) => pill.description(status_words(st.words, s)),
                None => pill.description_static(""),
            },
        };
        if let Some(ctrl) = item.controls { pill = pill.controls(ctrl); }
    }
    if let Some(sec) = item.on_secondary_press {
        if !has_ghost { pill = pill.on_secondary_press_local_handler(sec.clone()); }
        slot = slot.on_secondary_press_local_handler(sec);
    }
    if !editing {
        let lock = at.width.filter(|_| st.horizontal_lock).unwrap_or(0.0);
        let ratio_lock = st.shrink_ratio.filter(|_| st.horizontal_lock);
        (pill, slot) = bind.bind_tab(pill, slot, TabBindCtx {
            id, lane: at.lane, vertical, row_h: h, lock, ratio_lock, click_slop: st.drag_threshold, closable,
            select_early: st.select_on_drag_start, active: at.active, window_drag: item.window_drag,
            drag_out: item.drag_out, press_on_down: item.press_on_down, decorated: item.wrap.is_some(), scroll_key: &st.scroll_key, auto: &st.auto,
        });
    }
    // After the handlers, which would make `pill` a button.
    pill = if has_ghost {
        pill.role("none").focusable(false)
    } else {
        rune_headless::tab_strip::aria_tab(pill, at.index, st.count, at.active, !editing)
    };
    slot = slot.child(pill);
    if !has_ghost && let Some(close) = close_slot(&look, before, item.close_label, st, bind, id, k) {
        slot = slot.child(close);
    }
    if vertical { slot = attach_vertical_pill_anchor(slot, id, before, h); }
    if tab_lifted && torn && bind.has_access() { slot = attach_torn_anchor(slot, &st.list_key, before, h, bind); }
    if let Some(prefix) = &st.matched { slot = apply_matched(slot, prefix, id); }
    if lifted { slot = apply_lifted_state(slot, tab_lifted, torn, has_ghost, st, k); }
    slot = slot.role("none").focusable(false);
    if let Some(f) = item.wrap {
        let (had_down, base_thresh) = (slot.handlers.press_on_down, slot.handlers.drag_threshold);
        slot = f(slot, at.density);
        if !has_ghost { forward_decorated_props(&mut slot, had_down, base_thresh); }
    }
    (slot, ghost)
}

#[cold]
#[inline(never)]
fn style_drop_target(pill: El, overlay: Color, border: Color) -> El {
    pill.fill(overlay).border(DROP_TARGET_BORDER_WIDTH, border)
}

#[inline(never)]
fn attach_vertical_hover(pill: El, radius: f32, hover: Color, washes: bool) -> El {
    // Mounted whatever the state, so a press that lifts the tab doesn't cut it away.
    pill.child(hidden(el().key("hover").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(radius).fill(hover).group_opacity(0.0, if washes { 1.0 } else { 0.0 })))
}

#[inline(never)]
fn attach_two_line(pill: El, lead_el: El, title_el: El, sub: Cow<'_, str>, auto_label_help: bool, k: &Kit) -> El {
    let sub_str: &str = &sub;
    let mut sub_el = text(sub_str)
        .key("subtitle")
        .font(k.ty.ui_compact)
        .color(k.c.text_muted)
        .truncate_fade_width(k.text_size(FADE) / k.ty.ui_compact.size)
        .a11y_hidden();
    if auto_label_help && !sub.is_empty() {
        sub_el = sub_el.help_when_truncated(sub.into_owned());
    }
    let first = row().key("line1").w_full().gap(6.0).center_y().child(lead_el).child(title_el);
    pill.child(col().key("lines").grow(1.0).shrink().min_w(0.0).child(first).child(row().key("line2").w_full().pl(k.text_size(16.0) + 6.0).pr(SLOT_END + slot_side(k)).child(sub_el)))
}

/// Whether `slot` carries any handler that Windows `win32_bare_drag_region` keeps in `HTCLIENT`.
pub(super) fn needs_client_messages(slot: &El) -> bool {
    slot.handlers.get().is_some_and(|h| {
        h.on_secondary_press.is_some() || h.on_hover.is_some() || h.on_hover_change.is_some()
            || h.on_middle_press.is_some() || h.on_pointer_move.is_some() || h.gestures.is_some()
    })
}

/// Forwards non-memo `decorate` overrides attached on `t-{id}` onto its `pill` child so clicks,
/// OS `drag_out`, touch long-press secondary menus, labels, and ARIA relations stay on the
/// `role="tab"` node. Skips memoized roots so `same_root_el` stays intact.
#[inline(never)]
fn forward_decorated_props(slot: &mut El, had_down: bool, base_thresh: Option<f32>) {
    if slot.cold.memo_ref().is_some() { return; }
    let Some(pi) = slot.children.iter().position(|c| c.key_ref() == Some("pill")) else { return };
    let pill_sec = slot.children[pi].handlers.get().and_then(|h| h.on_secondary_press.as_ref());
    let (sec, drag_out, start, end, thresh, down) = match slot.handlers.get() {
        Some(h) => {
            let r = h.mid.get().and_then(|m| m.rare.get());
            let dt = r.and_then(|r| r.drag_threshold).filter(|&t| base_thresh.is_none_or(|b| b.to_bits() != t.to_bits()));
            let sp = h.on_secondary_press.as_ref().filter(|f| pill_sec.is_none_or(|p| !Rc::ptr_eq(f, p))).cloned();
            (sp, r.and_then(|r| r.drag_out.clone()), r.and_then(|r| r.on_drag_start.clone()), r.and_then(|r| r.on_drag_end.clone()), dt, h.press_on_down && !had_down)
        }
        None => (None, None, None, None, None, false),
    };
    let label = if slot.cold.get().is_some_and(|c| c.label.is_some()) {
        slot.cold.get_mut().label.take()
    } else {
        None
    };
    let (controls, desc, labelled_by) = match slot.cold.get().and_then(|c| c.a11y.more.as_deref()) {
        Some(m) if m.controls.is_some() || m.description.is_some() || m.labelled_by.is_some() => {
            let mm = slot.cold.get_mut().a11y.more();
            (mm.controls.take(), mm.description.take(), mm.labelled_by.take())
        }
        _ => (None, None, None),
    };
    if sec.is_none() && drag_out.is_none() && start.is_none() && end.is_none() && thresh.is_none() && !down && label.is_none() && controls.is_none() && desc.is_none() && labelled_by.is_none() { return; }
    let pill = &mut slot.children[pi];
    if let Some(f) = sec { pill.handlers.on_secondary_press = Some(f); }
    if let Some(f) = drag_out { pill.handlers.drag_out = Some(f); }
    if let Some(f) = start { pill.handlers.on_drag_start = Some(f); }
    if let Some(f) = end { pill.handlers.on_drag_end = Some(f); }
    if let Some(t) = thresh { pill.handlers.drag_threshold = Some(t); }
    if down { pill.handlers.press_on_down = true; }
    if let Some(l) = label { pill.cold.get_mut().label = Some(l); } else if labelled_by.is_some() { pill.cold.get_mut().label = None; }
    if controls.is_some() || desc.is_some() || labelled_by.is_some() {
        let pm = pill.cold.get_mut().a11y.more();
        if let Some(c) = controls { pm.controls = Some(c); }
        if let Some(d) = desc { pm.description = Some(d); }
        if let Some(lb) = labelled_by { pm.labelled_by = Some(lb); }
    }
}

#[cold]
#[inline(never)]
fn attach_group_accent(pill: El, accent: Color, vertical: bool) -> El {
    let bar = if vertical {
        el().key("group-accent").pin(Some(0.0), Some(4.0), None, Some(4.0)).w(2.0).radius(1.0).fill(accent).a11y_hidden()
    } else {
        el().key("group-accent").pin(Some(4.0), None, Some(4.0), Some(0.0)).h(2.0).radius(1.0).fill(accent).a11y_hidden()
    };
    pill.child(bar)
}

#[cold]
#[inline(never)]
fn attach_pulse(pill: El, seq: u32, radius: f32, border: Color) -> El {
    const PREFIX: &[u8] = b"pulse-";
    let mut buf = [0u8; 24];
    let mut n = seq;
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    pos -= PREFIX.len();
    buf[pos..pos + PREFIX.len()].copy_from_slice(PREFIX);
    let key = std::str::from_utf8(&buf[pos..]).unwrap_or("pulse");
    pill.child(
        el().key(key)
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .radius(radius)
            .border(1.0, border)
            .sequence(Sequence::new(&PULSE))
            .motion_intent(MotionIntent::PULSE)
            .a11y_hidden(),
    )
}

#[inline(never)]
fn apply_help(mut slot: El, help: Option<String>, detail: Option<String>, title: &str, flags: (bool, bool, bool)) -> El {
    let (slot_auto_title, auto_label_help, two_line) = flags;
    let detail = detail.as_deref().filter(|d| !d.is_empty());
    match help {
        Some(h) if !h.is_empty() => slot = slot.help(h),
        Some(_) => {}
        None if slot_auto_title && !title.is_empty() => {
            slot = slot.help(title);
            if let Some(d) = detail {
                slot = slot.help_row(d);
            }
        }
        None if auto_label_help && !title.is_empty() => {
            let target = if two_line { "pill/lines/line1/title" } else { "pill/title" };
            slot = slot.help_when_descendant_truncated(target, title, detail);
        }
        None => {
            if let Some(d) = detail {
                slot = slot.help(d);
            }
        }
    }
    slot
}

#[inline(never)]
fn apply_slot_transition(slot: El, virtual_band: bool) -> El {
    if virtual_band {
        slot.mount_whole().transition(Transition::none())
    } else {
        slot.transition(Transition::scale(0.95).springs(SpringPair::new(rune_motion::motion::SNAP, rune_motion::motion::SNAP_EXIT)).hold_layout())
    }
}

#[inline(never)]
fn attach_separator(slot: El, prev: Option<&str>, h: f32, st: &Strip, k: &Kit) -> El {
    // It comes and goes at once, as `display: none` does, while the pointer crosses tabs: this
    // tab's hover hides the empty element around it, and the tab before it hides the line,
    // through the hover group that element shares with it.
    let line = hidden(el().key("line").absolute(0.0, 0.0).size(1.5, k.text_size(12.0)).radius(0.75).fill(st.separator).group_opacity(1.0, 0.0));
    let mut around = el().key("separator").absolute(-st.gap / 2.0 - 0.75, (h - k.text_size(12.0)) / 2.0).size(0.0, 0.0).a11y_hidden()
        .hover_motion(Anim::INSTANT, Anim::INSTANT).group_opacity(1.0, 0.0);
    if let Some(prev) = prev {
        around = around.hover_group_shared(hover_key(&st.list_key, prev));
    }
    slot.child(hidden(around.child(line)))
}

/// Lifted off the strip: a touch larger, floating. The one bounce in the strip.
#[cold]
#[inline(never)]
fn lift_el(e: El, radius: f32, k: &Kit) -> El {
    k.elevate(e.radius(radius).scale(1.03).scale_motion(rune_motion::motion::MORPH).motion_intent(MotionIntent::OVERSHOOT), &k.elevation.floating)
}

#[cold]
#[inline(never)]
fn build_torn_ghost(id: &str, pill: &El, at_width: Option<f32>, group_torn: bool, geom: (f32, [f32; 2]), st: &Strip, k: &Kit) -> El {
    let (h, shift) = geom;
    let w = at_width.or(st.drag.lifted_rect().map(|r| r[2])).unwrap_or_else(|| k.text_size(224.0));
    if group_torn {
        return keyed_joined("gm-", id, "").size(w, h).child(pill.clone()).a11y_hidden();
    }
    let float = keyed_joined(&st.list_key, "-ghost", "").size(w, h).child(pill.clone()).a11y_hidden();
    // Over the tab's own place, then wherever the pointer takes it.
    let float = float.anchored([st.list_key.as_str(), "-anchor"].concat(), rune::Side::Bottom, rune::Align::Start, -h);
    lift_el(float.offset(shift[0], shift[1]).offset_motion(Anim::INSTANT), st.tab_radius, k)
}

#[cold]
#[inline(never)]
fn empty_pill(h: f32) -> El {
    el().key("pill").w_full().h(h).motion(rune::Spring::NONE)
}

#[inline(never)]
fn attach_vertical_pill_anchor(slot: El, id: &str, before: f32, h: f32) -> El {
    // The row as drawn, without the half gaps the slot reaches into: what a card beside the tab
    // lines up with, as a web hover card's `right-start` does with its trigger.
    slot.child(keyed_joined("t-", id, "-pill").pin(Some(0.0), Some(before), Some(0.0), None).h(h).a11y_hidden())
}

#[cold]
#[inline(never)]
fn attach_torn_anchor(slot: El, list_key: &str, before: f32, h: f32, bind: &dyn TabBind) -> El {
    // The pill's place, under a key no other strip uses: the floating copy's anchor, and,
    // mounted as the tab tears out, where it reports its width for the copy.
    let place = keyed_joined(list_key, "-anchor", "").pin(Some(0.0), Some(before), Some(0.0), None).h(h).a11y_hidden();
    slot.child(bind.bind_torn_anchor(place))
}

#[cold]
#[inline(never)]
fn apply_matched(slot: El, prefix: &str, id: &str) -> El {
    slot.matched([prefix, "-", id].concat()).matched_crop()
}

#[cold]
#[inline(never)]
fn apply_lifted_state(mut slot: El, tab_lifted: bool, torn: bool, has_ghost: bool, st: &Strip, k: &Kit) -> El {
    // It follows the pointer exactly, over its neighbours.
    slot = slot.raise().offset_motion(Anim::INSTANT);
    let dropping_onto = tab_lifted && !torn && st.drag.drop_onto_target().is_some();
    if torn && st.drag.handed_off() {
        // Its own window shows it now, under the pointer: the strip only keeps the gesture.
        slot.opacity(0.0).opacity_motion(rune::Spring::NONE).motion_intent(MotionIntent::CUT)
    } else if has_ghost {
        // The copy flies; the tab itself waits unseen in its place.
        slot.opacity(0.0).opacity_motion(rune::Spring::NONE).offset(0.0, 0.0).motion_intent(MotionIntent::CUT)
    } else if torn {
        lift_el(slot, st.tab_radius, k)
    } else if dropping_onto {
        // Dim and subtly tuck the raised dragged tab while latched onto a drop-onto target so the
        // target tab's accent tint and `border_focus` ring remain clearly visible underneath.
        slot.opacity(DROP_ONTO_DRAGGED_OPACITY).scale(DROP_ONTO_DRAGGED_SCALE).scale_motion(rune_motion::motion::SNAP)
    } else {
        slot
    }
}

/// The 16 point avatar, icon or empty mark, with an icon-only tab's status badge on its corner.
#[inline(never)]
fn lead(avatar: Option<El>, glyph: Option<&'static rune::Icon>, active: bool, badge: bool, status: Option<TabItemStatus>, k: &Kit) -> El {
    let c = &k.c;
    let a = k.text_size(16.0);
    let mark = match (avatar, glyph) {
        (Some(avatar), _) => avatar,
        (None, Some(i)) => icon(i, a).key("icon").color(if active { c.icon_base } else { c.icon_muted }),
        (None, None) => el().size(a, a).radius(3.0).border(1.0, c.border_muted),
    };
    if badge {
        return lead_with_badge(mark, a, status, k);
    }
    row().key("avatar").size(a, a).center().child(mark).a11y_hidden()
}

#[cold]
#[inline(never)]
fn lead_with_badge(mark: El, a: f32, status: Option<TabItemStatus>, k: &Kit) -> El {
    // The dot sits on the avatar's corner, which is cut clear 4.5 around it (`tab-nav.css`:
    // `radial-gradient(circle 4.5px at 100% 0, transparent 4px, black 5px)`).
    let b = k.text_size(BADGE);
    let mark = row().key("mark").size(a, a).center().cutout_circle([a, 0.0], k.text_size(4.0), k.text_size(5.0)).child(mark);
    row().key("avatar").size(a, a).center().child(mark).a11y_hidden().child(
        el().key("badge").absolute(a - b / 2.0, -b / 2.0).size(b, b).radius(b / 2.0).fill(dot_color(status, k)),
    )
}

struct TitleLook {
    vertical: bool,
    /// The slot shows something without the pointer (a status mark, or a touch screen's close
    /// button), so the title fades clear of it at rest. Otherwise the slot is empty until a
    /// hover, and only the hovered title makes room for it, active tab or not.
    slot_at_rest: bool,
    has_slot: bool,
    room: f32,
    font: TextStyle,
    italic: bool,
}

/// What the status slot needs to know about its tab.
struct SlotLook {
    status: Option<TabItemStatus>,
    active: bool,
    icon_only: bool,
    /// The overlay the slot's ground takes under the pointer, when the tab has none at rest.
    hover_overlay: Option<Color>,
    closable: bool,
    /// The tab's own colour: the strip's ground and the overlay on it.
    composite: [Color; 2],
    h: f32,
    width: Option<f32>,
    /// `TabStrip::hover_none`: the close button and its ground show at rest.
    touch: bool,
}

/// An element the tab's hover shows or hides at once (the web's `transition: none`): no fade in
/// or out with the tab, which would run unseen while it's hidden.
#[inline(never)]
fn hidden(e: El) -> El {
    e.transition(Transition::none()).motion_intent(MotionIntent::CUT)
}

/// Paints `e` opaque in the tab's colour: `ground[0]` with the overlay `ground[1]` as a layer
/// under its children, so it matches a translucent pill over the same ground exactly.
#[inline(never)]
fn grounded(e: El, ground: [Color; 2], radius: f32) -> El {
    e.fill(ground[0]).child(el().key("ground").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(radius).fill(ground[1]).a11y_hidden())
}

const TAB_MEMO_DOMAIN: &[u8] = b"rune-kit-core::tab_strip::tab::v1";

#[inline]
fn f32_bits(x: f32) -> u32 {
    if x == 0.0 {
        0
    } else if x.is_nan() {
        f32::NAN.to_bits()
    } else {
        x.to_bits()
    }
}

#[cfg(test)]
thread_local! {
    static TAB_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[inline]
fn note_tab_build() {
    #[cfg(test)]
    TAB_BUILDS.set(TAB_BUILDS.get() + 1);
}

#[cfg(test)]
fn take_tab_builds() -> usize {
    TAB_BUILDS.replace(0)
}

/// Precomputed 128-bit SipHash-1-3 digests shared across all tabs of one [`Strip`] build.
///
/// Uses [`PairHasher`] (two independently keyed `DefaultHasher` lanes) so untrusted tab titles
/// and IDs never pass through `FxHash`. Note that `rune::labels::set_locale()` and
/// `rune::labels::set_direction()` do not bump `rune::labels::epoch()`, and versioned custom
/// decorators that measure text should mix `metrics_stamp()` into `TabItem::memo_version`.
#[derive(Clone, Copy, Default)]
pub(super) struct StripMemo {
    strip: (u64, u64),
    pitches: (u64, u64),
    has_access: bool,
    has_handlers: bool,
}

impl StripMemo {
    pub(super) fn new(st: &Strip, pitches: &[f32], busy_essential: bool, bind: &dyn TabBind, k: &Kit) -> Self {
        let Strip {
            drag, base, separator, gap, row_height, tab_radius, title_font, two_line_height, link_inset, count, spring,
            select_on_drag_start, allow_drop_onto, horizontal_lock, shrink_ratio, drag_threshold, matched,
            close_icon, close_tab_stop, hover_none, help_when_truncated, busy, custom_busy, words,
            scroll_key, list_key, layered: _, auto, memo: _,
        } = st;
        let mut h = PairHasher::new();
        TAB_MEMO_DOMAIN.hash(&mut h);
        let reordering = drag.gap_open() || drag.reordering_or_pressed();
        let handler_mask = bind.tab_handler_mask();
        let has_access = bind.has_access();
        let has_handlers = handler_mask != 0 || has_access;
        (reordering, handler_mask, bind.state_type_id(), rune::labels::epoch(), rune::text::font_epoch()).hash(&mut h);
        (*base, *separator, f32_bits(*gap), f32_bits(*row_height), f32_bits(*tab_radius), *title_font).hash(&mut h);
        (f32_bits(*two_line_height), f32_bits(*link_inset), *count, f32_bits(spring.duration), f32_bits(spring.bounce)).hash(&mut h);
        (*select_on_drag_start, *allow_drop_onto, *horizontal_lock, shrink_ratio.map(f32_bits), drag_threshold.map(f32_bits)).hash(&mut h);
        (matched.as_deref(), close_icon.map(std::ptr::from_ref::<rune::Icon>), *close_tab_stop, *hover_none, *help_when_truncated).hash(&mut h);
        let custom = *custom_busy;
        (custom, !custom && busy_essential).hash(&mut h);
        if custom {
            (*busy as *const ()).hash(&mut h);
        }
        let TabWords { close, busy: w_busy, attention, unread, failed, saved } = *words;
        (close, w_busy, attention, unread, failed, saved).hash(&mut h);
        (scroll_key.as_str(), list_key.as_str()).hash(&mut h);
        hash_kit(k, &mut h);
        let pitches_digest = if has_access {
            let mut ph = PairHasher::new();
            // Mixed only when `binds_lane` is true: each cached `on_drag` closure retains an
            // `Rc<auto_scroll::View>`, pinning its address while live/cold so pointer hashing
            // cannot suffer ABA against a fresh `View` created after `auto_scroll`'s map clears.
            Rc::as_ptr(auto).hash(&mut ph);
            pitches.len().hash(&mut ph);
            for &p in pitches {
                f32_bits(p).hash(&mut ph);
            }
            ph.finish128()
        } else {
            (0, 0)
        };
        Self { strip: h.finish128(), pitches: pitches_digest, has_access, has_handlers }
    }
}

fn hash_kit(k: &Kit, h: &mut PairHasher) {
    let Kit {
        dark, c, elevation: _, glyph, ty, radius, motion, blend_over, ring, invalid_text: _,
        segments_fit_labels: _, popover_escape: _, forced, metrics: _, roles, extensions: _,
    } = k;
    (*dark, c, ty, radius, motion, *blend_over, *forced, roles).hash(h);
    (std::ptr::from_ref::<rune::Icon>(glyph.check), std::ptr::from_ref::<rune::Icon>(glyph.close)).hash(h);
    ring.map(|f| f as *const ()).hash(h);
    let ibm = k.icon_button_metrics(ControlSize::Small);
    let fr_tab = k.focus_ring_metrics_or(FocusRingMetrics::inset(2.0));
    let fr_btn = k.focus_ring_metrics();
    (
        f32_bits(k.text_scale()), k.touch_controls(), f32_bits(ibm.size), f32_bits(ibm.radius), f32_bits(ibm.icon),
        f32_bits(fr_tab.width), f32_bits(fr_tab.offset), f32_bits(fr_btn.width), f32_bits(fr_btn.offset),
    ).hash(h);
}

fn hash_lane(lane: &Lane, pitches_digest: (u64, u64), h: &mut PairHasher) {
    let Lane { index, lo, hi, pitch, gap, lead_pad, pitches: _, drop_onto_dwell, pinned, tear, slop } = lane;
    (*index, *lo, *hi, f32_bits(*pitch), f32_bits(*gap), f32_bits(*lead_pad)).hash(h);
    (pitches_digest, *drop_onto_dwell, *pinned, f32_bits(*slop)).hash(h);
    match *tear {
        Some(TearOutSpec { detach_distance, reattach_distance, lone }) => {
            (1u8, f32_bits(detach_distance), f32_bits(reattach_distance), lone).hash(h);
        }
        None => 0u8.hash(h),
    }
}

fn tab_memo_digest(id: &str, item: &TabItemCore<'_>, at: &Place, prev: Option<&str>, st: &Strip) -> (u64, u64) {
    let mut h = PairHasher::new();
    (st.memo.strip, id).hash(&mut h);
    let TabItemCore {
        id: _, title, subtitle, help, help_detail, avatar, icon, status, pinned, closable, close_label,
        marked, italic, pulse_seq, editor: _, window_drag, drag_out, press_on_down, on_secondary_press, controls, description,
        allow_drop_onto, width: item_width, wrap, memo_version,
    } = item;
    (*memo_version, title, subtitle.as_deref(), help.as_deref(), help_detail.as_deref(), avatar.is_some()).hash(&mut h);
    (icon.map(std::ptr::from_ref::<rune::Icon>), *status, *pinned, *closable, close_label.as_deref(), *marked, *italic).hash(&mut h);
    (*pulse_seq, *window_drag, *drag_out, *press_on_down, on_secondary_press.is_some(), controls.as_deref(), description.as_deref()).hash(&mut h);
    (*allow_drop_onto, item_width.map(f32_bits), wrap.is_some()).hash(&mut h);
    let Place {
        index, lane, unit, in_group, group_accent, width, content_width, density, active, separator, reach, virtual_band,
    } = at;
    let vertical = width.is_none();
    let drop_onto_target = allow_drop_onto.unwrap_or(st.allow_drop_onto)
        && (st.drag.drop_onto_target() == Some(*index) || st.drag.incoming_target() == Some(*index));
    let shift = st.drag.tab_shift(*index, *unit, vertical);
    let prev_sep = if *separator { prev } else { None };
    (*index, *unit, *in_group, *group_accent, width.map(f32_bits), *content_width, *density).hash(&mut h);
    (*active, *separator, prev_sep, *reach, *virtual_band, drop_onto_target, [f32_bits(shift[0]), f32_bits(shift[1])]).hash(&mut h);
    let binds_lane = st.memo.has_access && !*window_drag && !*drag_out;
    binds_lane.hash(&mut h);
    if binds_lane {
        hash_lane(lane, st.memo.pitches, &mut h);
    }
    h.finish128()
}

#[cfg(test)]
mod memo_tests {
    use std::borrow::Cow;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use rune::{Color, Cx, El, Env, Runtime, TextEdit, col, el, text_input};

    use super::super::auto_scroll;
    use super::super::group::GroupBindCtx;
    use super::super::layout::{ListKeyCtx, TabBind, TabBindCtx, TabItemCore, TabStripCore};
    use super::super::{TabDragState, TabItem, TabOrientation, TabStrip};
    use super::{StripMemo, take_tab_builds};
    use crate::{IconButton, Kit};

    const DT: f64 = 1.0 / 60.0;

    struct CaptureBind {
        pitches: RefCell<Vec<Rc<[f32]>>>,
        state_type: std::any::TypeId,
    }

    impl TabBind for CaptureBind {
        fn has_close(&self) -> bool { false }
        fn has_access(&self) -> bool { true }
        fn state_type_id(&self) -> std::any::TypeId { self.state_type }
        fn tab_handler_mask(&self) -> u16 { 1 }
        fn bind_root_hover(&self, root: El) -> El { root }
        fn bind_incoming_dwell(&self, sentinel: El) -> El { sentinel }
        fn bind_reconcile_drag(&self, sentinel: El, _: &Rc<auto_scroll::View>) -> El { sentinel }
        fn bind_torn_anchor(&self, place: El) -> El { place }
        fn bind_close_button(&self, button: IconButton, _: String, _: f32, _: Option<f32>) -> IconButton { button }
        fn bind_tab(&self, pill: El, slot: El, ctx: TabBindCtx<'_>) -> (El, El) {
            self.pitches.borrow_mut().push(ctx.lane.pitches);
            (pill, slot)
        }
        fn bind_group_header(&self, header: El, _: GroupBindCtx<'_>) -> El { header }
        fn bind_list_key(&self, list: El, _: ListKeyCtx) -> El { list }
    }

    #[test]
    fn lane_pitches_share_single_rc_allocation() {
        let mut core = TabStripCore::new("strip".into(), TabOrientation::Horizontal);
        core.viewport = Some(600.0);
        core.items = ["a", "b", "c"]
            .into_iter()
            .map(|id| TabItemCore::new(Cow::Borrowed(id), Cow::Borrowed(id)))
            .collect();
        let bind = CaptureBind { pitches: RefCell::new(Vec::new()), state_type: std::any::TypeId::of::<()>() };
        drop(core.assemble(&Kit::neutral(true), None, &bind));
        let captured = bind.pitches.borrow();
        assert_eq!(captured.len(), 3);
        assert!(Rc::ptr_eq(&captured[0], &captured[1]));
        assert!(Rc::ptr_eq(&captured[1], &captured[2]));
    }

    #[test]
    fn memo_version_hits_and_invalidates_on_version_place_and_theme() {
        struct App {
            ver_a: u64,
            active: &'static str,
            width: f32,
            dark: bool,
            tint: bool,
            tick: u64,
            views: Rc<Cell<usize>>,
            decorates: Rc<Cell<usize>>,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            s.views.set(s.views.get() + 1);
            let mut k = Kit::neutral(s.dark);
            if s.tint {
                k.c.text_base = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
            }
            let items = [("a", "Alpha", s.ver_a), ("b", "Beta", 1), ("c", "Gamma", 1), ("d", "Delta", 1)]
                .into_iter()
                .map(|(id, title, ver)| {
                    let dec = Rc::clone(&s.decorates);
                    TabItem::new(id, title).memo_version(Some(ver)).decorate(move |slot, _| {
                        dec.set(dec.get() + 1);
                        slot
                    })
                });
            let strip = TabStrip::<App>::new("strip", TabOrientation::Horizontal)
                .tabs(items)
                .active(Some(s.active))
                .viewport_width(Some(s.width))
                .overflow_chevrons(false)
                .build(&k);
            col().size(s.width, 80.0).child(strip)
        }

        let views = Rc::new(Cell::new(0));
        let decorates = Rc::new(Cell::new(0));
        let app = App {
            ver_a: 1, active: "a", width: 600.0, dark: true, tint: false, tick: 0,
            views: Rc::clone(&views), decorates: Rc::clone(&decorates),
        };
        let mut t = 0.0;
        let mut rt = Runtime::new(app, view, (600.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 4);
        assert!(decorates.replace(0) >= 4);
        views.set(0);

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(views.replace(0), 1);
        assert_eq!(take_tab_builds(), 0);
        assert_eq!(decorates.replace(0), 0);

        t += DT;
        rt.update(|s, _| s.ver_a += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 1);
        assert_eq!(decorates.replace(0), 1);

        t += DT;
        rt.update(|s, _| s.width = 420.0);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 4);
        assert_eq!(decorates.replace(0), 4);

        t += DT;
        rt.update(|s, _| s.active = "b");
        rt.frame(t);
        assert_eq!(take_tab_builds(), 3);
        assert_eq!(decorates.replace(0), 3);

        t += DT;
        rt.update(|s, _| s.dark = false);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 4);
        assert_eq!(decorates.replace(0), 4);

        t += DT;
        rt.update(|s, _| s.tint = true);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 4);
        assert_eq!(decorates.replace(0), 4);
    }

    #[test]
    fn memo_bypasses_lifted_editing_and_unversioned_opaque() {
        struct App {
            drag: TabDragState,
            edit: TextEdit,
            tick: u64,
            cached_dec: Rc<Cell<usize>>,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            let cached_dec = Rc::clone(&s.cached_dec);
            let items = [
                TabItem::new("drag", "Drag").closable(false).memo_version(Some(1)),
                TabItem::new("edit", "Edit")
                    .memo_version(Some(1))
                    .editor(text_input(&s.edit, k.ty.ui_compact).key("ed")),
                TabItem::new("dec", "Decorated").decorate(|slot, _| slot),
                TabItem::new("av", "Avatar").avatar(el().size(16.0, 16.0)),
                TabItem::new("cached", "Cached").memo_version(Some(1)).decorate(move |slot, _| {
                    cached_dec.set(cached_dec.get() + 1);
                    slot
                }),
            ];
            let strip = TabStrip::new("strip", TabOrientation::Horizontal)
                .tabs(items)
                .viewport_width(Some(600.0))
                .overflow_chevrons(false)
                .drag_state(&s.drag, |s: &mut App| &mut s.drag)
                .on_reorder(|_: &mut App, _, _| {})
                .build(&k);
            col().size(600.0, 80.0).child(strip)
        }

        let cached_dec = Rc::new(Cell::new(0));
        let app = App {
            drag: TabDragState::default(),
            edit: TextEdit::new("Edit"),
            tick: 0,
            cached_dec: Rc::clone(&cached_dec),
        };
        let mut t = 0.0;
        let mut rt = Runtime::new(app, view, (600.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 5);
        cached_dec.set(0);

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 3);
        assert_eq!(cached_dec.get(), 0);

        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-drag")).expect("t-drag").rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        t += DT;
        rt.frame(t);
        rt.pointer_move(x + 20.0, y);
        t += DT;
        rt.frame(t);
        assert_eq!(rt.state.drag.dragging(), Some(0));
        assert!(take_tab_builds() >= 1);
        cached_dec.set(0);

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 4);
        assert_eq!(cached_dec.get(), 0);
    }

    #[test]
    fn auto_memo_invalidates_on_title_active_and_isolates_strips() {
        struct App {
            left_title: &'static str,
            active: &'static str,
            tick: u64,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            let left = TabStrip::<App>::new("left", TabOrientation::Horizontal)
                .tabs([
                    TabItem::new("a", s.left_title),
                    TabItem::new("b", "Beta"),
                    TabItem::new("c", "Gamma"),
                    TabItem::new("d", "Delta"),
                ])
                .active(Some(s.active))
                .viewport_width(Some(600.0))
                .overflow_chevrons(false)
                .build(&k);
            let right = TabStrip::<App>::new("right", TabOrientation::Horizontal)
                .tabs([TabItem::new("a", "Right A"), TabItem::new("", "E1"), TabItem::new("", "E2")])
                .viewport_width(Some(600.0))
                .overflow_chevrons(false)
                .build(&k);
            col().size(600.0, 160.0).child(left).child(right)
        }

        let mut t = 0.0;
        let mut rt = Runtime::new(
            App { left_title: "Left A", active: "a", tick: 0 },
            view,
            (600.0, 160.0),
            Env::new(true, 1.0),
        )
        .strict_keys(false);
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 7);

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 0);

        t += DT;
        rt.update(|s, _| s.left_title = "Left A2");
        rt.frame(t);
        assert_eq!(take_tab_builds(), 1);
        let labels: Vec<String> = rt.elements().into_iter().filter_map(|e| if e.role == "tab" { e.label } else { None }).collect();
        assert!(labels.iter().any(|l| l == "Left A2"));
        assert!(labels.iter().any(|l| l == "Right A"));
        assert!(labels.iter().any(|l| l == "E1"));
        assert!(labels.iter().any(|l| l == "E2"));
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("t-b")));

        t += DT;
        rt.update(|s, _| s.active = "b");
        rt.frame(t);
        assert_eq!(take_tab_builds(), 3);
    }

    #[test]
    fn auto_memo_bypasses_opaque_handlers_and_runs_fresh_capture() {
        struct App {
            pane_id: u32,
            selected: Vec<(u32, String)>,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let pane_id = s.pane_id;
            let strip = TabStrip::new("strip", TabOrientation::Horizontal)
                .tabs([TabItem::new("a", "Alpha")])
                .viewport_width(Some(300.0))
                .overflow_chevrons(false)
                .on_select(move |s: &mut App, id, _| s.selected.push((pane_id, id.to_owned())))
                .build(&Kit::neutral(true));
            col().size(300.0, 80.0).child(strip)
        }

        let mut t = 0.0;
        let mut rt = Runtime::new(App { pane_id: 1, selected: Vec::new() }, view, (300.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 1);

        t += DT;
        rt.update(|s, _| s.pane_id = 2);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 1);

        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t-a")).expect("t-a").rect;
        let (x, y) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        t += DT;
        rt.frame(t);
        assert_eq!(rt.state.selected, [(2, "a".to_owned())]);
    }

    #[test]
    fn auto_memo_bypasses_unversioned_decorate_and_avatar_without_handlers() {
        struct App {
            tick: u64,
        }

        fn view(_: &App, _: &mut Cx<App>) -> El {
            let strip = TabStrip::<App>::new("strip", TabOrientation::Horizontal)
                .tabs([
                    TabItem::new("plain", "Plain"),
                    TabItem::new("dec", "Decorated").decorate(|slot, _| slot),
                    TabItem::new("av", "Avatar").avatar(el().size(16.0, 16.0)),
                ])
                .viewport_width(Some(400.0))
                .overflow_chevrons(false)
                .build(&Kit::neutral(true));
            col().size(400.0, 80.0).child(strip)
        }

        let mut t = 0.0;
        let mut rt = Runtime::new(App { tick: 0 }, view, (400.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 3);

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 2);
    }

    #[test]
    fn strip_memo_distinguishes_state_types() {
        use super::super::layout::Strip;
        use super::super::TabWords;
        let k = Kit::neutral(true);
        let st = Strip {
            drag: TabDragState::default(),
            base: k.c.bg_deep,
            separator: k.c.layer_02,
            gap: 6.0,
            row_height: 28.0,
            tab_radius: 4.0,
            title_font: super::title_font(&k),
            two_line_height: 45.0,
            link_inset: 8.0,
            count: 1,
            spring: rune_motion::motion::SNAP,
            select_on_drag_start: true,
            allow_drop_onto: false,
            horizontal_lock: true,
            shrink_ratio: None,
            drag_threshold: None,
            matched: None,
            close_icon: None,
            close_tab_stop: false,
            hover_none: false,
            help_when_truncated: true,
            busy: |_| el(),
            custom_busy: false,
            words: TabWords::default(),
            scroll_key: "s-scroll".into(),
            list_key: "s-list".into(),
            layered: false,
            auto: auto_scroll::view("s-scroll"),
            memo: StripMemo::default(),
        };
        let a = CaptureBind { pitches: RefCell::new(Vec::new()), state_type: std::any::TypeId::of::<u8>() };
        let b = CaptureBind { pitches: RefCell::new(Vec::new()), state_type: std::any::TypeId::of::<u16>() };
        assert_ne!(StripMemo::new(&st, &[100.0], false, &a, &k).strip, StripMemo::new(&st, &[100.0], false, &b, &k).strip);
    }

    #[test]
    fn memo_invalidates_when_italic_toggles() {
        struct App {
            auto_italic: bool,
            ver_italic: bool,
            tick: u64,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            let strip = TabStrip::<App>::new("italic-memo", TabOrientation::Horizontal)
                .tabs([
                    TabItem::new("auto", "Preview.rs").italic(s.auto_italic),
                    TabItem::new("ver", "Pinned.rs").italic(s.ver_italic).memo_version(Some(1)),
                    TabItem::new("stay", "Other.rs"),
                ])
                .viewport_width(Some(600.0))
                .overflow_chevrons(false)
                .build(&k);
            col().size(600.0, 80.0).child(strip)
        }

        fn label_italic(rt: &Runtime<App>, tab_key: &str) -> bool {
            let needle = format!("/{tab_key}/");
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("label") && e.path.contains(&needle))
                .and_then(|e| e.text_style)
                .expect("tab title label text_style")
                .italic
        }

        let mut t = 0.0;
        let mut rt = Runtime::new(App { auto_italic: false, ver_italic: false, tick: 0 }, view, (600.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 3);
        assert!(!label_italic(&rt, "t-auto"));
        assert!(!label_italic(&rt, "t-ver"));

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 0);

        t += DT;
        rt.update(|s, _| s.auto_italic = true);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 1);
        assert!(label_italic(&rt, "t-auto"));
        assert!(!label_italic(&rt, "t-ver"));

        t += DT;
        rt.update(|s, _| s.ver_italic = true);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 1);
        assert!(label_italic(&rt, "t-ver"));

        // Toggling back may hit the previously cached upright digest, so only assert the output.
        t += DT;
        rt.update(|s, _| s.auto_italic = false);
        rt.frame(t);
        assert!(take_tab_builds() <= 1);
        assert!(!label_italic(&rt, "t-auto"));
    }

    #[test]
    fn memo_invalidates_when_title_font_changes() {
        struct App {
            font: Option<rune::TextStyle>,
            tick: u64,
        }

        fn view(s: &App, _: &mut Cx<App>) -> El {
            let k = Kit::neutral(true);
            let mut strip = TabStrip::<App>::new("font-memo", TabOrientation::Horizontal)
                .tabs([
                    TabItem::new("auto", "One.rs"),
                    TabItem::new("ver", "Two.rs").italic(true).memo_version(Some(1)),
                ])
                .viewport_width(Some(600.0))
                .overflow_chevrons(false);
            if let Some(font) = s.font {
                strip = strip.title_font(font);
            }
            col().size(600.0, 80.0).child(strip.build(&k))
        }

        fn label_style(rt: &Runtime<App>, tab_key: &str) -> (f32, f32, f32, bool) {
            let needle = format!("/{tab_key}/");
            let s = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("label") && e.path.contains(&needle))
                .and_then(|e| e.text_style)
                .expect("tab title label text_style");
            (s.size, s.weight, s.tracking, s.italic)
        }
        let key = |s: rune::TextStyle| (s.size, s.weight, s.tracking, s.italic);

        let k = Kit::neutral(true);
        let default_font = super::title_font(&k);
        let regular_12 = rune::TextStyle { size: 12.0, weight: 400.0, ..default_font };
        let bold_12 = rune::TextStyle { weight: 600.0, ..regular_12 };

        let mut t = 0.0;
        let mut rt = Runtime::new(App { font: None, tick: 0 }, view, (600.0, 80.0), Env::new(true, 1.0));
        rt.frame(t);
        t += DT;
        rt.frame(t);
        assert!(take_tab_builds() >= 2);
        assert_eq!(label_style(&rt, "t-auto"), key(default_font));
        assert_eq!(label_style(&rt, "t-ver"), key(default_font.italic()));

        t += DT;
        rt.update(|s, _| s.tick += 1);
        rt.frame(t);
        assert_eq!(take_tab_builds(), 0);

        t += DT;
        rt.update(|s, _| s.font = Some(regular_12));
        rt.frame(t);
        assert_eq!(take_tab_builds(), 2);
        assert_eq!(label_style(&rt, "t-auto"), key(regular_12));
        assert_eq!(label_style(&rt, "t-ver"), key(regular_12.italic()));

        t += DT;
        rt.update(|s, _| s.font = Some(bold_12));
        rt.frame(t);
        assert_eq!(take_tab_builds(), 2);
        assert_eq!(label_style(&rt, "t-auto"), key(bold_12));
        assert_eq!(label_style(&rt, "t-ver"), key(bold_12.italic()));

        t += DT;
        rt.update(|s, _| s.font = None);
        rt.frame(t);
        assert!(take_tab_builds() <= 2);
        assert_eq!(label_style(&rt, "t-auto"), key(default_font));
        assert_eq!(label_style(&rt, "t-ver"), key(default_font.italic()));
    }
}
