//! Per-runtime live offset/scrim slots and pointer/touch drag wiring for [`Sheet`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Drag, DragHandler, Haptic, ImpactStrength, Live, Phase, StateAccess, Tx};
use rune_core::FxHashMap;

use super::{
    Sheet, SheetConfig, SheetEffect, SheetEvent, SheetLens, SheetMetrics, sheet_key,
};

const KEPT_SHEETS: usize = 64;
const CATCH_EPSILON: f32 = 1e-3;

pub(super) struct LiveSheet {
    pub(super) offset: Live<[f32; 2]>,
    pub(super) scrim_opacity: Live<f32>,
    pub(super) drag_active: Cell<bool>,
    drag_gen: Cell<u64>,
    last_commit: Cell<u64>,
}

impl LiveSheet {
    fn new(commit: u64) -> Self {
        Self {
            offset: Live::new([0.0, 0.0]),
            scrim_opacity: Live::new(1.0),
            drag_active: Cell::new(false),
            drag_gen: Cell::new(0),
            last_commit: Cell::new(commit),
        }
    }
    pub(super) fn snap_rest(&self) {
        self.offset.snap([0.0, 0.0]);
        self.scrim_opacity.snap(1.0);
    }
    pub(super) fn set_rest_with_velocity(&self, reduced: bool, vy: f32) {
        if reduced { self.snap_rest(); return; }
        if vy.is_finite() && vy.abs() > 1e-2 {
            self.offset.set_with_velocity([0.0, 0.0], [0.0, vy]);
        } else {
            self.offset.set([0.0, 0.0]);
        }
        self.scrim_opacity.set(1.0);
    }
    pub(super) fn set_rest(&self, reduced: bool) { self.set_rest_with_velocity(reduced, 0.0); }
}

#[derive(Default)]
pub(super) struct SheetMap(pub(super) FxHashMap<String, Rc<LiveSheet>>);

fn rest_sheet_map(map: &mut SheetMap, commit_gen: u64) {
    map.0.retain(|_, v| (commit_gen > 0 && v.last_commit.get() == commit_gen) || v.drag_active.get());
    if map.0.is_empty() {
        map.0.shrink_to_fit();
    } else {
        let cap = map.0.len().saturating_mul(2).max(8);
        if map.0.capacity() > crate::budget::hash_usable_cap(cap) { map.0.shrink_to(cap); }
    }
}

pub(super) fn sheet_map() -> Rc<RefCell<SheetMap>> {
    rune::runtime_slot(SheetMap::default, Some(rest_sheet_map))
}

pub(super) fn live_slot(key: &str) -> Rc<LiveSheet> {
    let commit = rune::runtime_commit_generation();
    let slot = sheet_map();
    let mut guard = slot.borrow_mut();
    let map = &mut guard.0;
    // Every build looks its sheet up: a hit borrows `key` and never allocates one.
    if let Some(hit) = map.get(key) {
        hit.last_commit.set(commit);
        return Rc::clone(hit);
    }
    if map.len() >= KEPT_SHEETS {
        map.retain(|_, v| Rc::strong_count(v) > 1 || v.drag_active.get());
        if map.len() >= KEPT_SHEETS { map.retain(|_, v| v.drag_active.get()); }
    }
    let created = Rc::new(LiveSheet::new(commit));
    map.insert(key.to_owned(), Rc::clone(&created));
    created
}

/// Freezes an in-flight settle spring at the sheet's last presented vertical offset before the
/// next queued drag phase or live latch runs.
fn queue_catch_seed(
    panel_key: &str,
    lens: &SheetLens,
    slot: &Rc<LiveSheet>,
    drag_gen: u64,
    metrics: SheetMetrics,
    fallback_bottom: f32,
    tx: &mut Tx,
) {
    // Compare bottom edges (pinned to `bottom_offset`) so a concurrent detent height animation is
    // not double-counted as a `live_offset` translation.
    let rest_bottom = Rc::new(Cell::new(None::<f32>));
    let rb = Rc::clone(&rest_bottom);
    tx.read_layout_erased(panel_key.to_owned(), move |_, rect, tx| {
        rb.set(rect.map(|r| r[1] + r[3]));
        tx.live_only();
    });
    let (lens, slot) = (Rc::clone(lens), Rc::clone(slot));
    tx.read_presented_erased(panel_key.to_owned(), move |state, drawn, tx| {
        tx.live_only();
        if !slot.drag_active.get() || slot.drag_gen.get() != drag_gen { return; }
        let Some(sheet) = lens(state) else { return };
        if !sheet.is_dragging() { return; }
        let base_bottom = rest_bottom.get().unwrap_or(fallback_bottom);
        let raw_dy = drawn.map_or(0.0, |(r, _)| (r[1] + r[3]) - base_bottom);
        let visual_dy = if raw_dy.is_finite() && raw_dy.abs() > CATCH_EPSILON { raw_dy } else { 0.0 };
        sheet.seed_drag_offset(visual_dy);
        slot.offset.snap([0.0, sheet.visual_drag_dy(metrics)]);
        slot.scrim_opacity.snap(sheet.scrim_opacity(metrics));
    });
}

impl Sheet<'_> {
    pub(super) fn make_drag_handler(
        &self,
        metrics: SheetMetrics,
        cfg: SheetConfig,
        reduced: bool,
        slot: &Rc<LiveSheet>,
    ) -> Option<DragHandler> {
        let (lens, on_close, on_detent, slot) =
            (self.lens.clone()?, self.on_close.clone(), self.on_detent.clone(), Rc::clone(slot));
        let panel_key = sheet_key(&self.key);
        Some(DragHandler::from_erased(move |mut state: StateAccess<'_>, d: &mut Drag, tx: &mut Tx| {
            let now = tx.clock();
            match d.phase {
                Phase::Down => {
                    let Some(sheet) = lens(state) else { return };
                    sheet.set_config(cfg);
                    drop(sheet.step(SheetEvent::DragStart { metrics, now }));
                    if !sheet.is_dragging() { tx.live_only(); return; }
                    let drag_gen = slot.drag_gen.get().wrapping_add(1);
                    slot.drag_gen.set(drag_gen);
                    slot.drag_active.set(true);
                    if reduced {
                        slot.snap_rest();
                    } else {
                        let fallback_bottom =
                            metrics.viewport_height - metrics.layout(sheet.detent(), &cfg).bottom_offset;
                        queue_catch_seed(&panel_key, &lens, &slot, drag_gen, metrics, fallback_bottom, tx);
                    }
                    tx.live_only();
                }
                Phase::Move => {
                    let Some(sheet) = lens(state) else { return };
                    if !sheet.is_dragging() { tx.live_only(); return; }
                    drop(sheet.step(SheetEvent::DragMove { dy: d.dy, metrics, now }));
                    slot.offset.snap([0.0, sheet.visual_drag_dy(metrics)]);
                    slot.scrim_opacity.snap(sheet.scrim_opacity(metrics));
                    tx.live_only();
                }
                Phase::Up if d.cancelled() => {
                    let Some(sheet) = lens(state) else { return };
                    drop(sheet.step(SheetEvent::DragCancel));
                    slot.drag_active.set(false);
                    slot.set_rest(reduced);
                }
                Phase::Up => {
                    let (mut dismissed, mut detent_changed) = (false, None);
                    let release_vy = {
                        let Some(sheet) = lens(state.reborrow()) else { return };
                        for eff in sheet.step(SheetEvent::DragEnd { dy: d.dy, metrics, now }) {
                            match eff {
                                SheetEffect::Dismissed => dismissed = true,
                                SheetEffect::DetentChanged(det) => detent_changed = Some(det),
                                SheetEffect::Snapped(_) | SheetEffect::Opened(_) => {}
                            }
                        }
                        sheet.last_release_velocity()
                    };
                    slot.drag_active.set(false);
                    if dismissed {
                        slot.snap_rest();
                        if let Some(cb) = &on_close { cb.call(state, tx); }
                    } else if let Some(det) = detent_changed {
                        slot.snap_rest();
                        tx.haptic(Haptic::Impact(ImpactStrength::Light));
                        if let Some(cb) = &on_detent { cb(state, det, tx); }
                    } else {
                        slot.set_rest_with_velocity(reduced, release_vy);
                    }
                }
            }
        }))
    }
}
