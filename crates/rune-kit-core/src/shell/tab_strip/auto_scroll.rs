//! Scrolling a [`TabStrip`](super::TabStrip) while a tab is dragged near its ends, as dnd-kit's
//! `AutoScroller` does for Desktop's tab strips (`tab-strip.tsx`: `acceleration: 8`, a threshold
//! of 5% of the strip along its axis): within that band of an end that has more to show, the
//! strip scrolls every frame by up to 8 points, faster the nearer the pointer is to the end.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use rune::{Drag, El, Live, ScrollPos, Tx};

/// Points a frame at the very end (dnd-kit's `acceleration`).
const ACCELERATION: f32 = 8.0;
/// The band at each end that scrolls, as a share of the strip's length (`threshold`).
const THRESHOLD: f32 = 0.05;
/// How far past the strip's sides the pointer may be (dnd-kit's default `tolerance`).
const TOLERANCE: f32 = 10.0;
/// One frame at 60 Hz, as a browser's animation frame schedules each step.
const FRAME: Duration = Duration::from_micros(16_667);
/// The most strips kept between views; past it unreferenced entries are dropped first, clearing
/// the map only if `KEPT` live strips are still held.
const KEPT: usize = 64;

/// Where one strip's scroll viewport is and how far it has scrolled. Found while the view builds,
/// where the runtime that draws it is known, and kept by the strip's handlers.
pub(super) struct View {
    pos: Cell<ScrollPos>,
    rect: Live<[f32; 4]>,
}

#[derive(Default)]
struct ViewMap(HashMap<String, Rc<View>>);

fn view_map() -> Rc<RefCell<ViewMap>> {
    rune::runtime_slot(ViewMap::default, None)
}

pub(super) fn view(key: &str) -> Rc<View> {
    let slot = view_map();
    let mut guard = slot.borrow_mut();
    let views = &mut guard.0;
    // Every build looks its strip up: a hit borrows `key` and never allocates one.
    if let Some(hit) = views.get(key) {
        return Rc::clone(hit);
    }
    if views.len() >= KEPT {
        views.retain(|_, view| Rc::strong_count(view) > 1);
        if views.len() >= KEPT {
            views.clear();
        }
    }
    let created = Rc::new(View { pos: Cell::new(ScrollPos::default()), rect: Live::new([0.0; 4]) });
    views.insert(key.to_owned(), Rc::clone(&created));
    created
}

/// Has the strip's scroll viewport report where it is and how far it scrolled into `v`.
pub(super) fn watch(scroll: El, v: &Rc<View>) -> El {
    let (rect, v) = (v.rect.clone(), v.clone());
    scroll.drawn_rect_into(&rect).chain_scroll_offset(move |at| v.pos.set(at))
}

/// Where the strip's scroll viewport drew, `[x, y, w, h]` in window points.
pub(super) fn rect(v: &View) -> [f32; 4] {
    v.rect.get()
}

/// How far the strip has scrolled along its axis, in points.
pub(super) fn offset(v: &View, vertical: bool) -> f32 {
    v.pos.get().offset[usize::from(vertical)]
}

/// During a drag: scrolls the strip keyed `key` a frame's step when the pointer is near an end
/// that has more to show, and asks for the next frame's step while it stays there.
pub(super) fn step(v: &View, key: &str, vertical: bool, d: &Drag, tx: &mut Tx) {
    let (at, [x, y, w, h]) = (v.pos.get(), v.rect.get());
    let p = d.window_point();
    let a = usize::from(vertical);
    let (start, len, across, side) = if vertical { (y, h, p[0], (x, w)) } else { (x, w, p[1], (y, h)) };
    let within = (side.0 - TOLERANCE..=side.0 + side.1 + TOLERANCE).contains(&across);
    let band = len * THRESHOLD;
    let pos = p[a] - start;
    let speed = match () {
        _ if !within || band <= 0.0 => 0.0,
        _ if pos <= band && at.offset[a] > 0.0 => -ACCELERATION * ((band - pos) / band),
        _ if pos >= len - band && at.offset[a] < at.max[a] => ACCELERATION * ((pos - (len - band)) / band),
        _ => 0.0,
    };
    if speed == 0.0 {
        return;
    }
    let to = (at.offset[a] + speed).clamp(0.0, at.max[a]);
    let mut moved = at;
    moved.offset[a] = to;
    v.pos.set(moved);
    if vertical { tx.scroll_to_instant(key, 0.0, to) } else { tx.scroll_to_instant(key, to, 0.0) }
    tx.drag_repeat_after(FRAME);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_retains_live_handles_before_falling_back_to_clear() {
        let map = view_map();
        map.borrow_mut().0.clear();
        let live = view("live-strip");
        for i in 0..KEPT {
            let stale = view(&format!("stale-{i}"));
            drop(stale);
        }
        assert!(
            Rc::ptr_eq(&view("live-strip"), &live),
            "live watched View handle must survive stale eviction"
        );
        assert!(
            map.borrow().0.len() < KEPT,
            "stale unreferenced entries should be pruned"
        );

        // When KEPT live handles are held simultaneously, fall back to clear() to stay bounded.
        map.borrow_mut().0.clear();
        let held: Vec<Rc<View>> = (0..KEPT).map(|i| view(&format!("held-{i}"))).collect();
        let overflow = view("overflow-strip");
        assert_eq!(map.borrow().0.len(), 1);
        assert!(Rc::ptr_eq(&view("overflow-strip"), &overflow));
        assert!(!Rc::ptr_eq(&view("held-0"), &held[0]));
        drop(held);
    }
}
