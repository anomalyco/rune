use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune::machine::{Attempt, Effects};
use rune::{Anim, Drag, El, Live, SwipeEdge, Tx, el};
use rune_headless::navigation_stack::{
    NavigationEffect, NavigationOffsets, NavigationStackState, NavigationSwipeConfig, page_offsets,
};

use crate::Kit;

const KEPT_STACKS: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct FocusSync {
    pub(super) generation: u64,
    pub(super) step: usize,
    pub(super) ring: bool,
}

#[derive(Clone)]
struct TrackedSlot {
    page_key: String,
    slot_key: String,
}

pub(super) struct LiveSlide {
    pub(super) pages: RefCell<HashMap<String, Live<[f32; 2]>>>,
    slot_stack: RefCell<Vec<TrackedSlot>>,
    departing_slot: RefCell<Option<TrackedSlot>>,
    next_dup_seq: Cell<u64>,
    pending_push: RefCell<Option<(String, Attempt)>>,
    pub(super) active_slot: RefCell<Option<String>>,
    pub(super) underlay_slot: RefCell<Option<String>>,
    pub(super) covered_slots: RefCell<Vec<String>>,
    pub(super) scrim_opacity: Live<f32>,
    pub(super) width: Cell<f32>,
    pub(super) drag_active: Cell<bool>,
    pub(super) last_attempt: Cell<Option<Attempt>>,
    pub(super) last_focus_gen: Cell<Option<u64>>,
    pub(super) pending_focus_ring: Cell<Option<bool>>,
    pub(super) tx_nav_handled: Cell<bool>,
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
            slot_stack: RefCell::new(Vec::new()),
            departing_slot: RefCell::new(None),
            next_dup_seq: Cell::new(0),
            pending_push: RefCell::new(None),
            active_slot: RefCell::new(None),
            underlay_slot: RefCell::new(None),
            covered_slots: RefCell::new(Vec::new()),
            scrim_opacity: Live::new(0.0),
            width: Cell::new(0.0),
            drag_active: Cell::new(false),
            last_attempt: Cell::new(None),
            last_focus_gen: Cell::new(None),
            pending_focus_ring: Cell::new(None),
            tx_nav_handled: Cell::new(false),
            focus_returns: RefCell::new(Vec::new()),
            pending_focus_return: RefCell::new(None),
            focus_sync: Cell::new(None),
            unmanaged_swipe: RefCell::new(None),
        }
    }

    fn alloc_unique_slot_key(&self, stack_key: &str, page_key: &str, used: &[String]) -> String {
        let primary = format!("{stack_key}-page-{page_key}");
        if !used.iter().any(|k| k == &primary) {
            return primary;
        }
        loop {
            let seq = self.next_dup_seq.get().wrapping_add(1);
            self.next_dup_seq.set(seq);
            let candidate = format!("{stack_key}-page-dup#{seq}-{page_key}");
            if !used.iter().any(|k| k == &candidate) {
                return candidate;
            }
        }
    }

    pub(super) fn resolve_slots(
        &self,
        stack_key: &str,
        entry_page_keys: &[&str],
        removed_page_key: Option<&str>,
    ) -> (Vec<String>, Option<String>) {
        let prev = self.slot_stack.borrow().clone();
        let prev_dep = self.departing_slot.borrow().clone();

        let prefix = prev
            .iter()
            .zip(entry_page_keys.iter())
            .take_while(|(t, k)| t.page_key == **k)
            .count();

        let mut next_stack: Vec<TrackedSlot> = Vec::with_capacity(entry_page_keys.len());
        let mut used: Vec<String> = Vec::with_capacity(entry_page_keys.len() + usize::from(removed_page_key.is_some()));
        for t in prev.iter().take(prefix) {
            used.push(t.slot_key.clone());
            next_stack.push(t.clone());
        }
        let mut reused_dep = false;
        for &page_key in &entry_page_keys[prefix..] {
            let slot_key = if !reused_dep
                && let Some(dep) = &prev_dep
                && dep.page_key == page_key
                && !used.iter().any(|k| k == &dep.slot_key)
            {
                reused_dep = true;
                dep.slot_key.clone()
            } else {
                self.alloc_unique_slot_key(stack_key, page_key, &used)
            };
            used.push(slot_key.clone());
            next_stack.push(TrackedSlot { page_key: page_key.to_owned(), slot_key });
        }

        let next_dep = removed_page_key.map(|rk| {
            let reused = prev[prefix..]
                .iter()
                .rposition(|t| t.page_key == rk && !used.iter().any(|k| k == &t.slot_key))
                .map(|idx| prev[prefix + idx].slot_key.clone())
                .or_else(|| {
                    prev_dep
                        .as_ref()
                        .filter(|d| !reused_dep && d.page_key == rk && !used.iter().any(|k| k == &d.slot_key))
                        .map(|d| d.slot_key.clone())
                });
            let slot_key = reused.unwrap_or_else(|| self.alloc_unique_slot_key(stack_key, rk, &used));
            TrackedSlot { page_key: rk.to_owned(), slot_key }
        });

        let entry_keys: Vec<String> = next_stack.iter().map(|t| t.slot_key.clone()).collect();
        let dep_key = next_dep.as_ref().map(|t| t.slot_key.clone());
        *self.slot_stack.borrow_mut() = next_stack;
        *self.departing_slot.borrow_mut() = next_dep;
        (entry_keys, dep_key)
    }

    pub(super) fn prepare_pages(
        &self,
        mounted_keys: &[String],
        active_key: &str,
        underlay_key: Option<&str>,
        covered_keys: &[String],
    ) -> bool {
        let active_is_new = {
            let mut pages = self.pages.borrow_mut();
            let is_new = !pages.contains_key(active_key);
            pages.retain(|k, _| mounted_keys.iter().any(|mk| mk == k));
            for key in mounted_keys {
                pages.entry(key.clone()).or_insert_with(|| Live::new([0.0, 0.0]));
            }
            is_new
        };
        *self.active_slot.borrow_mut() = Some(active_key.to_owned());
        *self.underlay_slot.borrow_mut() = underlay_key.map(str::to_owned);
        let mut covered = self.covered_slots.borrow_mut();
        covered.clear();
        covered.extend(covered_keys.iter().cloned());
        active_is_new
    }

    pub(super) fn arm_pending_push(&self, slot_key: &str, attempt: Attempt) {
        *self.pending_push.borrow_mut() = Some((slot_key.to_owned(), attempt));
    }

    pub(super) fn clear_pending_push(&self) {
        *self.pending_push.borrow_mut() = None;
    }

    pub(super) fn has_pending_push(&self, slot_key: &str, attempt: Attempt) -> bool {
        self.pending_push
            .borrow()
            .as_ref()
            .is_some_and(|(k, a)| k == slot_key && *a == attempt)
    }

    pub(super) fn release_pending_push(&self, slot_key: &str, attempt: Attempt) {
        let matched = {
            let mut pending = self.pending_push.borrow_mut();
            if pending.as_ref().is_some_and(|(k, a)| k == slot_key && *a == attempt) {
                *pending = None;
                true
            } else {
                false
            }
        };
        if matched {
            self.set_page(slot_key, 0.0);
        }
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

pub(super) fn resolve_drag_width(slot: &LiveSlide, d: &Drag) -> f32 {
    let measured = slot.width.get();
    if measured.is_finite() && measured > 0.0 {
        return measured;
    }
    // Only full-stack edge drags (`d.edge().is_some()`) report the stack container's width;
    // pointer edge-strip drags (`d.edge().is_none()`) report the narrow strip width and must
    // never overwrite `slot.width`.
    if d.w.is_finite() && d.w > 0.0 {
        if d.edge().is_some() {
            slot.width.set(d.w);
        }
        return d.w;
    }
    1.0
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

thread_local! {
    static PENDING_TX_NAV: RefCell<Vec<(usize, u64, bool)>> = const { RefCell::new(Vec::new()) };
}

pub(super) enum NavSlot<'a> {
    Live(&'a LiveSlide),
    State { addr: usize, focus_gen: u64 },
}

pub(super) fn state_addr<Id>(state: &NavigationStackState<Id>) -> usize {
    state as *const NavigationStackState<Id> as usize
}

pub(super) fn take_tx_nav_focus(addr: usize, focus_gen: u64) -> Option<bool> {
    PENDING_TX_NAV.with(|cell| {
        let mut list = cell.borrow_mut();
        let mut matched = None;
        list.retain(|&(a, g, ring)| {
            if a == addr {
                if g == focus_gen {
                    matched = Some(ring);
                }
                false
            } else {
                true
            }
        });
        matched
    })
}

fn record_tx_nav_focus(addr: usize, focus_gen: u64, ring: bool) {
    PENDING_TX_NAV.with(|cell| {
        let mut list = cell.borrow_mut();
        list.retain(|&(a, _, _)| a != addr);
        if list.len() >= KEPT_STACKS {
            list.remove(0);
        }
        list.push((addr, focus_gen, ring));
    });
}

pub(super) fn consume_nav_effects<Id>(
    effects: Effects<NavigationEffect<Id>>,
    slot: NavSlot<'_>,
    tx: &mut Tx,
) -> Option<Id> {
    let mut popped = None;
    for eff in effects {
        match eff {
            NavigationEffect::Popped(id) => popped = Some(id),
            NavigationEffect::WakeAt { due, .. } => tx.wake_at(due),
            NavigationEffect::FocusTop => {
                let ring = tx.by_keys() || tx.focus_visible();
                match slot {
                    NavSlot::Live(s) => {
                        s.pending_focus_ring.set(Some(ring));
                        s.tx_nav_handled.set(true);
                    }
                    NavSlot::State { addr, focus_gen } => {
                        record_tx_nav_focus(addr, focus_gen, ring);
                    }
                }
                tx.blur();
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
    slot.clear_pending_push();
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
                let ring = tx.by_keys() || tx.focus_visible();
                slot.pending_focus_ring.set(Some(ring));
                slot.tx_nav_handled.set(true);
                tx.blur();
            }
            NavigationEffect::Pushed(_)
            | NavigationEffect::Replaced { .. }
            | NavigationEffect::SwipeLiveChanged { .. } => {}
        }
    }
    popped
}
