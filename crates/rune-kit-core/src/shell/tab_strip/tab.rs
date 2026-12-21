//! One tab of a [`TabStrip`](super::TabStrip): its pill, avatar, title, status mark and close
//! button, with the press, drag, hover and middle-click handlers on its slot.

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Anim, Beat, Color, Easing, El, MotionIntent, Sequence, SpringPair, Transition, col, el, icon, row, text};

use super::drag::{DROP_ONTO_DRAGGED_OPACITY, DROP_ONTO_DRAGGED_SCALE, DROP_TARGET_BORDER_WIDTH, DROP_TARGET_FILL_ALPHA, Lane};
use super::layout::{Strip, TabBind, TabBindCtx, TabItemCore};
use super::{TabDensity, TabItemStatus};
use crate::{ControlSize, FocusRingMetrics, Kit};

mod heading;
mod press;
mod slot;

pub(super) use heading::{intrinsic_width, title_font};
use heading::{title, title_hides_on_hover};
pub(super) use press::{DragTarget, drag_down, drag_move, drag_up};
use slot::{dot_color, status_slot, status_words};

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
        title(&item.title, item.editor, &at, TitleLook { vertical, slot_at_rest: status.is_some() || touch, has_slot, room }, k)
    });
    pill = match (item.subtitle, title_el) {
        (Some(sub), Some(t)) if vertical => attach_two_line(pill, lead_el, t, sub, auto_label_help, k),
        (_, Some(t)) => pill.child(lead_el).child(t),
        (_, None) => pill.child(lead_el),
    };
    if has_slot {
        // What the pointer lays over the slot's ground where the tab has no overlay of its own.
        let hover_overlay = (overlay == Color::TRANSPARENT).then_some(c.hover);
        let look = SlotLook { status, active: at.active, icon_only, hover_overlay, closable, composite, h, width: at.width, touch };
        pill = attach_status_slot(pill, look, item.close_label, st, bind, id, k);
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
        keyed_joined("t-", id, ""),
        item.help,
        item.help_detail,
        item.title.as_ref(),
        (slot_auto_title, auto_label_help, two_line),
    );
    slot = slot.label(item.title.into_owned());
    slot = match status {
        Some(s) => slot.description(status_words(st.words, s)),
        None => slot.description_static(""),
    };
    slot = slot
        // `:is(:hover, :has(:focus-visible))`: Tab reaching it shows its close button and wash.
        .hover_group_focus()
        // The separator after it hides with it.
        .hover_group_shared(hover_key(&st.list_key, id))
        .hover_motion(Anim::INSTANT, Anim::INSTANT)
        // Tabs step aside for a drag on the reorder spring; everything else (a drop, a tab opening,
        // closing or moving because another view reordered them) reflows.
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
    // While its copy flies, the tab keeps only its place.
    slot = slot.child(if has_ghost { empty_pill(h) } else { pill });
    if vertical {
        slot = attach_vertical_pill_anchor(slot, id, before, h);
    }
    if tab_lifted && torn && bind.has_access() {
        slot = attach_torn_anchor(slot, &st.list_key, before, h, bind);
    }
    if let Some(prefix) = &st.matched {
        slot = apply_matched(slot, prefix, id);
    }
    if lifted {
        slot = apply_lifted_state(slot, tab_lifted, torn, has_ghost, st, k);
    }
    if !editing {
        let lock = at.width.filter(|_| st.horizontal_lock).unwrap_or(0.0);
        let ratio_lock = st.shrink_ratio.filter(|_| st.horizontal_lock);
        slot = bind.bind_tab(slot, TabBindCtx {
            id, lane: at.lane, vertical, lock, ratio_lock, click_slop: st.drag_threshold, closable,
            select_early: st.select_on_drag_start, active: at.active, window_drag: item.window_drag,
            drag_out: item.drag_out, scroll_key: &st.scroll_key, auto: &st.auto,
        });
    }
    if let Some(f) = item.wrap {
        slot = f(slot, at.density);
    }
    // After the handlers, which would make it a button.
    (rune_headless::tab_strip::aria_tab(slot, at.index, st.count, at.active, !editing), ghost)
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

#[inline(never)]
fn attach_status_slot(pill: El, look: SlotLook, close_label: Option<String>, st: &Strip, bind: &dyn TabBind, id: &str, k: &Kit) -> El {
    match status_slot(look, close_label, st, bind, id, k) {
        Some(slot) => pill.child(slot),
        None => pill,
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
    e.fill(ground[0]).child(el().key("ground").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).radius(radius).fill(ground[1]))
}
