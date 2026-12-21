//! A tab's press, drag and release handlers: select early, reorder, drop onto, and tear out.

use std::rc::Rc;

use rune::{Direction, Drag, Tx};

use super::super::auto_scroll;
use super::super::drag::{Lane, Release, TabDragState, cross_axis_contains};
use super::super::TabTearMove;

pub(in super::super) struct DragTarget {
    pub lane: Lane,
    pub vertical: bool,
    pub row_h: f32,
    pub select_early: bool,
    pub active: bool,
    pub scroll: String,
    pub auto: Rc<auto_scroll::View>,
}

pub(in super::super) fn drag_down(drag: &mut TabDragState, t: &DragTarget, d: &Drag, id: &str, has_select: bool, tx: &mut Tx) -> bool {
    let rtl_x = !t.vertical && d.direction() == Direction::Rtl;
    let pad = if t.vertical && d.h > t.row_h + 0.5 { t.lane.lead_pad } else { 0.0 };
    let grab_along = (if t.vertical { d.y } else if rtl_x { d.w - d.x } else { d.x }) - pad;
    drag.press(id, &t.lane, [d.x, d.y], grab_along, auto_scroll::offset(&t.auto, t.vertical), rtl_x);
    // The button going down switches to the tab, in this frame (`tab-nav.tsx`'s
    // `onMouseDown`); a press on the selected tab changes nothing that shows.
    if has_select && t.select_early {
        if !t.active {
            drag.note_selected_on_down();
            return true;
        }
        tx.live_only();
    }
    false
}

pub(in super::super) fn drag_move(
    drag: &mut TabDragState,
    t: &DragTarget,
    d: &Drag,
    id: &str,
    can_reorder: bool,
    want_tear_move: bool,
    tx: &mut Tx,
) -> Option<TabTearMove> {
    drag.note_travel([d.dx, d.dy]);
    let can_drop_onto = auto_scroll::with_drop_onto_snapshot(&t.auto, |snap| snap.allow.iter().any(|&a| a));
    // A strip that neither reorders, drops onto, nor lets a tab tear out (`TabStrip::tear_out`)
    // only selects: its tabs stay put under a drag.
    if !can_reorder && !can_drop_onto && t.lane.tear.is_none() {
        tx.live_only();
        return None;
    }
    // Near an end the strip scrolls under the dragged tab, which keeps to the pointer.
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
    let in_cross_bounds = cross_axis_contains(auto_scroll::rect(&t.auto), d.window_point(), t.vertical);
    let was_torn = drag.torn_out();
    let step = auto_scroll::with_drop_onto_snapshot(&t.auto, |snap| {
        drag.follow(&t.lane, id, along, across, [dx, dy], in_cross_bounds, tx.clock(), snap)
    });
    if let Some(wait) = step.dwell_wait
        && (!auto_scrolling || wait < auto_scroll::FRAME)
    {
        tx.drag_repeat_after(wait);
    }
    let torn = drag.torn_out();
    let emit_tear = want_tear_move && (torn || was_torn);
    if step.changed {
        // The tabs it passes spring aside; it follows the pointer exactly.
        tx.animated();
    } else if !auto_scrolling && !emit_tear {
        tx.live_only();
    }
    emit_tear.then(|| TabTearMove {
        id: id.to_owned(),
        index: t.lane.index,
        torn,
        grab: drag.grab(),
        window_point: d.window_point(),
        screen_point: d.screen_point(),
    })
}

pub(in super::super) fn drag_up(drag: &mut TabDragState, d: &Drag, select_early: bool, tx: &mut Tx) -> Release {
    drag.note_travel([d.dx, d.dy]);
    let on_tab = (0.0..=d.w).contains(&d.x) && (0.0..=d.h).contains(&d.y);
    // A press already selected the tab; its click needn't again.
    let release = drag.release(d.cancelled(), on_tab, select_early && on_tab);
    // A press that never moved a tab leaves the strip as it drew it.
    if matches!(release, Release::Click) {
        tx.live_only();
    } else {
        tx.animated();
    }
    release
}
