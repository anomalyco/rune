//! Per-instance drag tracking for [`SplitPane`](super::SplitPane), kept across rebuilds.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune_headless::split_drag::{
    self, DragDirection, SplitDragConfig, SplitDragEffects, SplitDragEvent, SplitDragState, ratio_bounds,
};

use super::SplitAxis;
use crate::grip::Grip;

const KEPT_SPLITS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveDrag {
    state: SplitDragState,
    available: f32,
}

/// Per-instance drag tracking kept across rebuilds by `(runtime_id, container_path)` so
/// arbitrarily many nested `SplitPane`s recover lost releases with no app-side grip state.
pub(crate) struct SplitDrag {
    grip: Cell<Grip<ActiveDrag>>,
    pub(super) span: Cell<f32>,
    pub(super) axis: Cell<SplitAxis>,
    pub(super) key: OnceCell<String>,
}

impl SplitDrag {
    fn new(axis: SplitAxis) -> SplitDrag {
        SplitDrag {
            grip: Cell::new(Grip::Idle),
            span: Cell::new(0.0),
            axis: Cell::new(axis),
            key: OnceCell::new(),
        }
    }
    pub(crate) fn is_dragging(&self) -> bool { self.grip.get().is_held() }
    fn with_grip<R>(&self, f: impl FnOnce(&mut Grip<ActiveDrag>) -> R) -> R {
        let mut g = self.grip.get();
        let out = f(&mut g);
        self.grip.set(g);
        out
    }
    pub(super) fn press(&self, ratio: f32, available: f32, min_first: f32, min_second: f32, at: [f32; 2]) {
        let (lo, hi) = ratio_bounds(available, min_first, min_second);
        let mut state = SplitDragState::Idle;
        let _ = split_drag::step(&mut state, SplitDragEvent::press(0.0, ratio, lo, hi), &SplitDragConfig::ratio(available));
        self.with_grip(|g| g.press(ActiveDrag { state, available }, Some(at)));
    }
    pub(super) fn moved(&self, at: [f32; 2], position: f32, direction: DragDirection) -> Option<SplitDragEffects> {
        self.with_grip(|g| {
            let active = g.moved(at)?;
            let cfg = SplitDragConfig::ratio(active.available).direction(direction);
            Some(split_drag::step(&mut active.state, SplitDragEvent::Moved { position }, &cfg))
        })
    }
    pub(super) fn release(&self, cancelled: bool) -> Option<SplitDragEffects> {
        self.with_grip(|g| {
            let mut active = g.release()?;
            let event = if cancelled { SplitDragEvent::Cancel } else { SplitDragEvent::Release };
            Some(split_drag::step(&mut active.state, event, &SplitDragConfig::ratio(active.available)))
        })
    }
    pub(super) fn cancel_if_active(&self) -> bool { self.with_grip(|g| g.lose()).is_some() }
    fn pointer(&self, at: [f32; 2]) -> bool { self.with_grip(|g| g.pointer(at)).is_some() }
}

#[derive(Default)]
pub(super) struct SplitMap(HashMap<String, Rc<SplitDrag>>);

pub(super) fn split_map() -> Rc<RefCell<SplitMap>> {
    rune::runtime_slot(SplitMap::default, None)
}

pub(super) fn kept(slot: &RefCell<SplitMap>, path: &str, axis: SplitAxis) -> Rc<SplitDrag> {
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its split up: a hit borrows `path` and never allocates a key.
    let entry = match map.get(path) {
        Some(hit) => Rc::clone(hit),
        None => {
            if map.len() >= KEPT_SPLITS {
                map.retain(|_, v| Rc::strong_count(v) > 1 || v.is_dragging());
                if map.len() >= KEPT_SPLITS {
                    map.retain(|_, v| v.is_dragging());
                }
            }
            let created = Rc::new(SplitDrag::new(axis));
            map.insert(path.to_owned(), Rc::clone(&created));
            created
        }
    };
    if entry.axis.get() != axis {
        entry.axis.set(axis);
        entry.span.set(0.0);
    }
    entry
}

pub(super) fn has_active_drag(slot: &RefCell<SplitMap>) -> bool {
    slot.borrow().0.values().any(|drag| drag.is_dragging())
}

pub(super) fn cancel_unique_drag(slot: &RefCell<SplitMap>, key: Option<&str>, axis: SplitAxis) -> bool {
    let guard = slot.borrow();
    let mut found: Option<&Rc<SplitDrag>> = None;
    for drag in guard.0.values() {
        let matches = match key {
            Some(k) => Rc::strong_count(drag) > 1 && drag.key.get().is_some_and(|dk| dk == k),
            None => Rc::strong_count(drag) > 1 && drag.key.get().is_none(),
        };
        if matches {
            if found.is_some() || drag.axis.get() != axis {
                return false;
            }
            found = Some(drag);
        }
    }
    found.is_some_and(|d| d.cancel_if_active())
}

pub(super) fn cached_span(slot: &RefCell<SplitMap>, key: &str, axis: SplitAxis) -> Option<f32> {
    let mut found = None;
    for drag in slot.borrow().0.values() {
        if Rc::strong_count(drag) > 1 && drag.key.get().is_some_and(|k| k == key) {
            if found.is_some() || drag.axis.get() != axis {
                return None;
            }
            let sp = drag.span.get();
            if sp > 0.0 && sp.is_finite() { found = Some(sp); } else { return None; }
        }
    }
    found
}

pub(super) fn rect_width(r: [f32; 4]) -> f32 { r[2] }
pub(super) fn rect_height(r: [f32; 4]) -> f32 { r[3] }

pub(super) fn active_drag(slot: &RefCell<SplitMap>) -> Option<(String, SplitAxis)> {
    slot.borrow().0.iter()
        .find(|(_, drag)| drag.is_dragging())
        .map(|(path, drag)| (path.clone(), drag.axis.get()))
}

pub(super) fn pointer_all(slot: &RefCell<SplitMap>, at: [f32; 2]) -> bool {
    let held: Vec<Rc<SplitDrag>> = slot.borrow().0.values()
        .filter(|drag| drag.is_dragging())
        .map(Rc::clone)
        .collect();
    let mut released = false;
    for drag in held {
        if drag.pointer(at) { released = true; }
    }
    released
}

pub(super) fn path_contains(ancestor: &str, target: &str) -> bool {
    target == ancestor || target.strip_prefix(ancestor).is_some_and(|rest| rest.starts_with('/'))
}
