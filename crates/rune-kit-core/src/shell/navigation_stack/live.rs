use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::machine::{Attempt, Effects};
use rune::{Anim, Drag, El, Live, SwipeEdge, Tx, el};
use rune_headless::navigation_stack::{
    NavigationEffect, NavigationOffsets, NavigationSwipeConfig, page_offsets,
};

use crate::Kit;

const KEPT_STACKS: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct FocusSync {
    pub(super) generation: u64,
    pub(super) step: usize,
    pub(super) ring: bool,
}

pub(super) struct LiveSlide {
    pub(super) pages: RefCell<HashMap<String, Live<[f32; 2]>>>,
    pub(super) active_slot: RefCell<Option<String>>,
    pub(super) underlay_slot: RefCell<Option<String>>,
    pub(super) covered_slots: RefCell<Vec<String>>,
    pub(super) scrim_opacity: Live<f32>,
    pub(super) width: Cell<f32>,
    pub(super) drag_active: Cell<bool>,
    pub(super) last_attempt: Cell<Option<Attempt>>,
    pub(super) last_focus_gen: Cell<Option<u64>>,
    pub(super) pending_focus_ring: Cell<Option<bool>>,
    pub(super) focus_returns: RefCell<Vec<Option<String>>>,
    pub(super) pending_focus_return: RefCell<Option<(u64, String)>>,
    pub(super) focus_sync: Cell<Option<FocusSync>>,
    pub(super) unmanaged_swipe: RefCell<Option<UnmanagedSwipe>>,
}

#[derive(Clone, Copy)]
pub(super) struct UnmanagedSwipe {
    pub(super) offset: f32,
    pub(super) width: f32,
    pub(super) velocity: f32,
    pub(super) last_move_time: f64,
    pub(super) last_time: f64,
    pub(super) has_velocity: bool,
}

impl LiveSlide {
    fn new() -> Self {
        Self {
            pages: RefCell::new(HashMap::new()),
            active_slot: RefCell::new(None),
            underlay_slot: RefCell::new(None),
            covered_slots: RefCell::new(Vec::new()),
            scrim_opacity: Live::new(0.0),
            width: Cell::new(0.0),
            drag_active: Cell::new(false),
            last_attempt: Cell::new(None),
            last_focus_gen: Cell::new(None),
            pending_focus_ring: Cell::new(None),
            focus_returns: RefCell::new(Vec::new()),
            pending_focus_return: RefCell::new(None),
            focus_sync: Cell::new(None),
            unmanaged_swipe: RefCell::new(None),
        }
    }

    pub(super) fn prepare_pages(
        &self,
        mounted_keys: &[String],
        active_key: &str,
        underlay_key: Option<&str>,
        covered_keys: &[String],
    ) {
        {
            let mut pages = self.pages.borrow_mut();
            pages.retain(|k, _| mounted_keys.iter().any(|mk| mk == k));
            for key in mounted_keys {
                pages.entry(key.clone()).or_insert_with(|| Live::new([0.0, 0.0]));
            }
        }
        *self.active_slot.borrow_mut() = Some(active_key.to_owned());
        *self.underlay_slot.borrow_mut() = underlay_key.map(str::to_owned);
        let mut covered = self.covered_slots.borrow_mut();
        covered.clear();
        covered.extend(covered_keys.iter().cloned());
    }

    pub(super) fn page_live(&self, slot_key: &str) -> Live<[f32; 2]> {
        if let Some(live) = self.pages.borrow().get(slot_key) {
            return live.clone();
        }
        let created = Live::new([0.0, 0.0]);
        self.pages.borrow_mut().insert(slot_key.to_owned(), created.clone());
        created
    }

    pub(super) fn snap_page(&self, slot_key: &str, x: f32) {
        if let Some(live) = self.pages.borrow().get(slot_key) {
            live.snap([x, 0.0]);
        }
    }

    pub(super) fn set_page(&self, slot_key: &str, x: f32) {
        if let Some(live) = self.pages.borrow().get(slot_key) {
            live.set([x, 0.0]);
        }
    }

    pub(super) fn set_page_with_velocity(&self, slot_key: &str, target_x: f32, vel_x: f32) {
        if let Some(live) = self.pages.borrow().get(slot_key) {
            set_x_offset(live, target_x, vel_x);
        }
    }

    pub(super) fn snap_covered_pages(&self, x: f32) {
        let covered = self.covered_slots.borrow();
        let pages = self.pages.borrow();
        for key in covered.iter() {
            if let Some(live) = pages.get(key) {
                live.snap([x, 0.0]);
            }
        }
    }

    pub(super) fn snap_active_to_rest(&self) {
        let pages = self.pages.borrow();
        if let Some(k) = self.active_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.snap([0.0, 0.0]);
        }
        if let Some(k) = self.underlay_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.snap([0.0, 0.0]);
        }
        self.scrim_opacity.snap(0.0);
    }

    pub(super) fn snap_active_pair(&self, o: NavigationOffsets) {
        let pages = self.pages.borrow();
        if let Some(k) = self.active_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.snap([o.top_x, 0.0]);
        }
        if let Some(k) = self.underlay_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.snap([o.underlay_x, 0.0]);
        }
        self.scrim_opacity.snap(o.scrim_opacity);
    }

    pub(super) fn set_active_with_velocity(&self, target_x: f32, vel_x: f32) {
        let pages = self.pages.borrow();
        if let Some(k) = self.active_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.set_with_velocity([target_x, 0.0], [vel_x, 0.0]);
        }
    }

    pub(super) fn set_underlay(&self, target_x: f32) {
        let pages = self.pages.borrow();
        if let Some(k) = self.underlay_slot.borrow().as_deref()
            && let Some(live) = pages.get(k)
        {
            live.set([target_x, 0.0]);
        }
    }
}

#[derive(Default)]
struct StackMap(HashMap<String, Rc<LiveSlide>>);

pub(super) fn live_slot(key: &str) -> Rc<LiveSlide> {
    let slot = rune::runtime_slot(StackMap::default, None);
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its stack up: a hit borrows `key` and never allocates one.
    if let Some(hit) = map.get(key) {
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_STACKS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_STACKS {
            map.retain(|_, v| v.drag_active.get());
        }
    }
    let created = Rc::new(LiveSlide::new());
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

pub(super) fn build_scrim(key: &str, k: &Kit, slot: &LiveSlide, anim: Anim) -> El {
    el().key([key, "-scrim"].concat())
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .fill(k.c.black)
        .live_opacity(slot.scrim_opacity.smooth_with(anim))
        .inert()
        .a11y_hidden()
}

fn set_x_offset(live: &Live<[f32; 2]>, target_x: f32, vel_x: f32) {
    if vel_x.abs() > 1e-2 {
        live.set_with_velocity([target_x, 0.0], [vel_x, 0.0]);
    } else {
        live.set([target_x, 0.0]);
    }
}

pub(super) fn resolve_drag_width(slot: &LiveSlide, drag_w: f32) -> f32 {
    if drag_w.is_finite() && drag_w > 0.0 {
        slot.width.set(drag_w);
        drag_w
    } else {
        slot.width.get().max(1.0)
    }
}

pub(super) fn drag_travel(d: &Drag, rtl: bool) -> f32 {
    let raw = match d.edge() {
        Some(SwipeEdge::Right) => -d.dx,
        Some(SwipeEdge::Left) => d.dx,
        _ => {
            if rtl {
                -d.dx
            } else {
                d.dx
            }
        }
    };
    if raw.is_finite() { raw.max(0.0) } else { 0.0 }
}

pub(super) fn update_unmanaged(sw: &mut UnmanagedSwipe, travel: f32, width: f32, now: f64) {
    let w = if width.is_finite() && width > 0.0 { width } else { sw.width };
    let clamped = travel.clamp(0.0, w);
    let delta = clamped - sw.offset;
    if delta.abs() >= 1e-4 {
        let dt = now - sw.last_time;
        if dt >= 1e-4 {
            let instant = delta / (dt as f32);
            sw.velocity = if sw.has_velocity {
                sw.velocity * 0.35 + instant * 0.65
            } else {
                instant
            };
            sw.has_velocity = true;
        }
        sw.last_move_time = now;
    } else if now - sw.last_move_time > 0.12 {
        sw.velocity = 0.0;
        sw.has_velocity = false;
    }
    sw.offset = clamped;
    sw.width = w;
    sw.last_time = now;
}

pub(super) fn consume_nav_effects<Id>(
    effects: Effects<NavigationEffect<Id>>,
    slot: Option<&LiveSlide>,
    tx: &mut Tx,
) -> Option<Id> {
    let mut popped = None;
    for eff in effects {
        match eff {
            NavigationEffect::Popped(id) => popped = Some(id),
            NavigationEffect::WakeAt { due, .. } => tx.wake_at(due),
            NavigationEffect::FocusTop => {
                if let Some(s) = slot {
                    s.pending_focus_ring.set(Some(tx.by_keys() || tx.focus_visible()));
                }
            }
            NavigationEffect::Pushed(_)
            | NavigationEffect::Replaced { .. }
            | NavigationEffect::SwipeLiveChanged { .. }
            | NavigationEffect::SwipeCommitted { .. }
            | NavigationEffect::SwipeCancelled { .. } => {}
        }
    }
    popped
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_swipe_end_effects<Id>(
    effects: Effects<NavigationEffect<Id>>,
    slot: &LiveSlide,
    width: f32,
    cfg: NavigationSwipeConfig,
    rtl: bool,
    dir_sign: f32,
    snap_immediately: bool,
    tx: &mut Tx,
) -> Option<Id> {
    let mut popped = None;
    for eff in effects {
        match eff {
            NavigationEffect::SwipeCommitted { velocity, .. } => {
                if snap_immediately {
                    slot.snap_active_to_rest();
                } else {
                    slot.set_active_with_velocity(dir_sign * width, dir_sign * velocity);
                    slot.set_underlay(0.0);
                    slot.scrim_opacity.set(0.0);
                }
            }
            NavigationEffect::SwipeCancelled { velocity, .. } => {
                if snap_immediately {
                    slot.snap_active_to_rest();
                } else {
                    let rest = page_offsets(0.0, width, cfg, rtl);
                    slot.set_active_with_velocity(0.0, dir_sign * velocity);
                    slot.set_underlay(rest.underlay_x);
                    slot.scrim_opacity.set(rest.scrim_opacity);
                }
            }
            NavigationEffect::Popped(id) => popped = Some(id),
            NavigationEffect::WakeAt { due, .. } => tx.wake_at(due),
            NavigationEffect::FocusTop => {
                slot.pending_focus_ring.set(Some(tx.by_keys() || tx.focus_visible()));
            }
            NavigationEffect::Pushed(_)
            | NavigationEffect::Replaced { .. }
            | NavigationEffect::SwipeLiveChanged { .. } => {}
        }
    }
    popped
}
