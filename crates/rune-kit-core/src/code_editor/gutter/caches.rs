//! Per-runtime chrome-aware wrap-width cache, soft-wrap visual-row budget, and active drag state
//! for [`super::GutterPlan`] and [`super::LineNumberGutter`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::rc::{Rc, Weak};

use super::ActiveGutterDrag;
use super::wrap_rows::{WRAP_ROWS_BUDGET, WrapRowsBucket};
use crate::budget::Budget;

/// Maximum cached wrap-width entries retained for unmounted sites per runtime.
const MAX_WRAP_WIDTHS: usize = 64;

/// Minimum entry count before [`GutterCaches::trim_unused`] sweeps dead entries from side maps.
const TRIM_MAP_THRESHOLD: usize = 16;

/// Last observed text width paired with the gutter and horizontal-padding chrome active when it
/// was laid out, allowing same-frame adjustment when digit counts, fold lanes, or `pad_x` change.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CachedWrapWidth {
    text_width: f32,
    gutter_width: f32,
    pad_x2: f32,
    seq: u64,
}

/// Per-site wrap-width state shared between [`GutterCaches::wrap_widths`] and a mounted
/// [`WrapWidthPin`].
struct WrapSiteState {
    cached: Cell<Option<CachedWrapWidth>>,
    planned_pending: Cell<bool>,
    layout_site: Cell<Option<u64>>,
    model_site: Cell<Option<u64>>,
    layout_ordinal: Cell<u32>,
    generation: Rc<Cell<u64>>,
}

impl WrapSiteState {
    fn new(cached: Option<CachedWrapWidth>) -> Self {
        Self {
            cached: Cell::new(cached),
            planned_pending: Cell::new(false),
            layout_site: Cell::new(None),
            model_site: Cell::new(None),
            layout_ordinal: Cell::new(0),
            generation: Rc::new(Cell::new(0)),
        }
    }

    #[inline]
    fn bump_generation(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

#[inline]
fn same_cached_geometry(a: CachedWrapWidth, b: CachedWrapWidth) -> bool {
    a.text_width.to_bits() == b.text_width.to_bits()
        && a.gutter_width.to_bits() == b.gutter_width.to_bits()
        && a.pad_x2.to_bits() == b.pad_x2.to_bits()
}

/// Allocates the lowest reusable slot in `pins` whose prior pass token has been dropped
/// (returning `(ordinal, live_count)`), so discarded same-commit measure retries never inflate
/// sibling occupancy or shift ordinals.
fn alloc_live_slot(pins: &mut Vec<Weak<()>>, pass: &Rc<()>) -> (u32, u32) {
    let weak = Rc::downgrade(pass);
    let ordinal = if let Some(pos) = pins.iter().position(|w| w.strong_count() == 0) {
        pins[pos] = weak;
        pos
    } else {
        let pos = pins.len();
        pins.push(weak);
        pos
    };
    while pins.last().is_some_and(|w| w.strong_count() == 0) {
        pins.pop();
    }
    let live = pins.iter().filter(|w| w.strong_count() > 0).count() as u32;
    (ordinal as u32, live)
}

/// Per-base-site pass claims for the latest runtime commit, storing ordinal `0` inline so
/// single-instance sites never allocate a heap `Vec` while preserving `extra` capacity across
/// commits for multi-editor siblings.
#[derive(Default)]
struct ClaimedSite {
    commit_gen: u64,
    first: Option<Weak<()>>,
    extra: Vec<Weak<()>>,
}

impl ClaimedSite {
    fn claim(&mut self, commit_gen: u64, pass: &Rc<()>) -> u32 {
        if self.commit_gen != commit_gen {
            self.commit_gen = commit_gen;
            self.first = Some(Rc::downgrade(pass));
            self.extra.clear();
            return 0;
        }
        if self.first.as_ref().is_none_or(|w| w.strong_count() == 0) {
            self.first = Some(Rc::downgrade(pass));
            while self.extra.last().is_some_and(|w| w.strong_count() == 0) {
                self.extra.pop();
            }
            return 0;
        }
        alloc_live_slot(&mut self.extra, pass).0 + 1
    }

    fn prune_dead(&mut self) -> bool {
        if self.first.as_ref().is_some_and(|w| w.strong_count() == 0) {
            self.first = None;
        }
        while self.extra.last().is_some_and(|w| w.strong_count() == 0) {
            self.extra.pop();
        }
        if self.extra.is_empty() && self.extra.capacity() > 0 {
            self.extra.shrink_to_fit();
        }
        self.first.is_some() || self.extra.iter().any(|w| w.strong_count() > 0)
    }
}

fn shrink_sparse_map<V>(map: &mut HashMap<u64, V, BuildHasherDefault<rune_motion::Fx>>) {
    if map.is_empty() && map.capacity() > 0 {
        map.shrink_to_fit();
    } else if map.capacity() > map.len().saturating_mul(2).max(TRIM_MAP_THRESHOLD) {
        map.shrink_to(TRIM_MAP_THRESHOLD);
    }
}

/// Per-call-site occupancy and single-instance fallback so replacing a bound `TextEdit` in place
/// (`s.code = TextEdit::new(...)`) or switching `A -> B -> resize B -> restore A` preserves the
/// newest settled wrap width on a single-editor screen without leaking widths across 2+ siblings.
struct CallSiteSlot {
    commit_gen: u64,
    current_count: u32,
    prev_count: u32,
    cleared_seq: u64,
    last_single: Option<CachedWrapWidth>,
    last_pin: Option<Weak<WrapSiteState>>,
    active_pins: Vec<Weak<()>>,
    ordinal_entries: Vec<Option<(CachedWrapWidth, Weak<WrapSiteState>)>>,
    generation: Rc<Cell<u64>>,
}

impl CallSiteSlot {
    #[inline]
    fn is_single(&self) -> bool {
        self.current_count <= 1 && self.prev_count <= 1
    }

    #[inline]
    fn has_live_pin(&self) -> bool {
        self.last_pin.as_ref().is_some_and(|w| w.strong_count() > 0)
            || self.ordinal_entries.iter().any(|e| e.as_ref().is_some_and(|(_, w)| w.strong_count() > 0))
    }

    fn prune_dead(&mut self) -> bool {
        if self.last_pin.as_ref().is_some_and(|w| w.strong_count() == 0) {
            self.last_pin = None;
        }
        for entry in &mut self.ordinal_entries {
            if entry.as_ref().is_some_and(|(_, w)| w.strong_count() == 0) {
                *entry = None;
            }
        }
        while matches!(self.ordinal_entries.last(), Some(None)) {
            self.ordinal_entries.pop();
        }
        if self.ordinal_entries.is_empty() && self.ordinal_entries.capacity() > 0 {
            self.ordinal_entries.shrink_to_fit();
        }
        while self.active_pins.last().is_some_and(|w| w.strong_count() == 0) {
            self.active_pins.pop();
        }
        if self.active_pins.is_empty() && self.active_pins.capacity() > 0 {
            self.active_pins.shrink_to_fit();
        }
        self.has_live_pin() || self.active_pins.iter().any(|w| w.strong_count() > 0)
    }

    #[inline]
    fn bump_generation(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

/// Strong-reference pin held by a mounted layout observer closure so [`GutterCaches::rest`] and
/// `MAX_WRAP_WIDTHS` eviction drop only unmounted sites and never strand a mounted editor in
/// `wrap_pending` when its layout rect stays unchanged.
#[allow(dead_code)]
pub(crate) struct WrapWidthPin(Rc<WrapSiteState>, Rc<()>);

#[inline]
fn sanitize_chrome(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn adjust_for_chrome(entry: CachedWrapWidth, gutter_width: f32, pad_x2: f32) -> f32 {
    let gutter_width = sanitize_chrome(gutter_width);
    let pad_x2 = sanitize_chrome(pad_x2);
    if entry.gutter_width.to_bits() == gutter_width.to_bits() && entry.pad_x2.to_bits() == pad_x2.to_bits() {
        return entry.text_width;
    }
    (((entry.text_width + entry.pad_x2) + entry.gutter_width - gutter_width) - pad_x2).max(1.0)
}

pub(crate) struct GutterCaches {
    wrap_widths: HashMap<u64, Rc<WrapSiteState>, BuildHasherDefault<rune_motion::Fx>>,
    call_sites: HashMap<u64, CallSiteSlot, BuildHasherDefault<rune_motion::Fx>>,
    next_seq: u64,
    claimed_ordinals: HashMap<u64, ClaimedSite, BuildHasherDefault<rune_motion::Fx>>,
    pub(super) wrap_rows: Budget<u64, WrapRowsBucket>,
    pub(super) active_drag: Option<ActiveGutterDrag>,
}

impl GutterCaches {
    pub(super) fn new() -> Self {
        Self {
            wrap_widths: HashMap::default(),
            call_sites: HashMap::default(),
            next_seq: 0,
            claimed_ordinals: HashMap::default(),
            wrap_rows: Budget::per_runtime_with_gauge(WRAP_ROWS_BUDGET, &crate::syntax::SYNTAX_GAUGE),
            active_drag: None,
        }
    }

    #[inline]
    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn ensure_site_state(&mut self, site: u64) -> Rc<WrapSiteState> {
        if let Some(existing) = self.wrap_widths.get(&site) {
            return Rc::clone(existing);
        }
        if self.wrap_widths.len() >= MAX_WRAP_WIDTHS {
            self.wrap_widths.retain(|_, state| Rc::strong_count(state) > 1);
        }
        let state = Rc::new(WrapSiteState::new(None));
        self.wrap_widths.insert(site, Rc::clone(&state));
        state
    }

    fn rest(&mut self, commit_gen: u64) {
        self.wrap_widths.retain(|_, state| Rc::strong_count(state) > 1);
        self.wrap_widths.shrink_to_fit();
        for slot in self.call_sites.values_mut() {
            for entry in &mut slot.ordinal_entries {
                if entry.as_ref().is_some_and(|(_, w)| w.strong_count() == 0) {
                    *entry = None;
                }
            }
            while matches!(slot.ordinal_entries.last(), Some(None)) {
                slot.ordinal_entries.pop();
            }
            slot.ordinal_entries.shrink_to_fit();
            slot.active_pins.clear();
            slot.active_pins.shrink_to_fit();
        }
        self.call_sites.retain(|_, slot| slot.has_live_pin());
        self.call_sites.shrink_to_fit();
        self.claimed_ordinals.clear();
        self.claimed_ordinals.shrink_to_fit();
        self.wrap_rows.rest_at(commit_gen);
    }

    pub(super) fn trim_unused(&mut self, commit_gen: u64) {
        if self.wrap_widths.len() > TRIM_MAP_THRESHOLD {
            self.wrap_widths.retain(|_, state| Rc::strong_count(state) > 1);
            shrink_sparse_map(&mut self.wrap_widths);
        }
        if self.call_sites.len() > TRIM_MAP_THRESHOLD {
            self.call_sites.retain(|_, slot| slot.prune_dead());
            shrink_sparse_map(&mut self.call_sites);
        }
        if self.claimed_ordinals.len() > TRIM_MAP_THRESHOLD {
            self.claimed_ordinals.retain(|_, site| site.prune_dead());
            shrink_sparse_map(&mut self.claimed_ordinals);
        }
        self.wrap_rows.trim_unused_at(commit_gen);
    }

    /// Assigns a per-instance site key within the current runtime commit so sibling editors/views
    /// sharing a helper call site never collide.
    pub(crate) fn claim_site_key(&mut self, _call_site: u64, base_site: u64, pass: &Rc<()>) -> u64 {
        self.claim_site_key_at(base_site, pass, rune::runtime_commit_generation())
    }

    pub(super) fn claim_site_key_at(&mut self, base_site: u64, pass: &Rc<()>, commit_gen: u64) -> u64 {
        if commit_gen == 0 {
            return base_site;
        }
        if self.claimed_ordinals.len() >= MAX_WRAP_WIDTHS && !self.claimed_ordinals.contains_key(&base_site) {
            self.claimed_ordinals.retain(|_, site| site.prune_dead());
        }
        let ordinal = self.claimed_ordinals.entry(base_site).or_default().claim(commit_gen, pass);
        if ordinal == 0 {
            base_site
        } else {
            crate::syntax::hash_of((base_site, ordinal))
        }
    }

    fn touch_slot(&mut self, slot_key: u64, commit_gen: u64, pass: &Rc<()>) -> u32 {
        if !self.call_sites.contains_key(&slot_key) && self.call_sites.len() >= MAX_WRAP_WIDTHS {
            self.call_sites.retain(|_, s| s.has_live_pin());
        }
        let slot = self.call_sites.entry(slot_key).or_insert_with(|| CallSiteSlot {
            commit_gen,
            current_count: 0,
            prev_count: 0,
            cleared_seq: 0,
            last_single: None,
            last_pin: None,
            active_pins: Vec::new(),
            ordinal_entries: Vec::new(),
            generation: Rc::new(Cell::new(0)),
        });
        if slot.commit_gen != commit_gen {
            slot.prev_count = slot.current_count;
            slot.commit_gen = commit_gen;
            slot.current_count = 0;
            slot.active_pins.clear();
        }
        let (ordinal, live_count) = alloc_live_slot(&mut slot.active_pins, pass);
        slot.current_count = live_count;
        if slot.current_count > 1 {
            if slot.last_single.take().is_some() {
                slot.bump_generation();
            }
            slot.last_pin = None;
        }
        ordinal
    }

    fn seed_from_single_slot(state: &Rc<WrapSiteState>, slot: &mut CallSiteSlot) {
        let cur = state.cached.get().filter(|e| e.seq >= slot.cleared_seq);
        match (cur, slot.last_single) {
            (_, Some(fallback)) if cur.is_none_or(|e| fallback.seq > e.seq) => {
                state.cached.set(Some(fallback));
            }
            (None, None) => state.cached.set(None),
            _ => {}
        }
        slot.last_pin = Some(Rc::downgrade(state));
    }

    fn record_into_slot(
        slot: &mut CallSiteSlot,
        entry: CachedWrapWidth,
        was_pending: bool,
        pin: Option<Weak<WrapSiteState>>,
        ordinal: Option<usize>,
    ) {
        if slot.is_single() {
            let prev_single = slot.last_single.replace(entry);
            let single_changed = prev_single.is_none_or(|p| !same_cached_geometry(p, entry));
            if single_changed || was_pending {
                slot.bump_generation();
            }
            slot.last_pin = pin.clone();
        }
        if let Some(ord) = ordinal {
            if slot.ordinal_entries.len() <= ord {
                slot.ordinal_entries.resize_with(ord + 1, || None);
            }
            let prev_ord = slot.ordinal_entries[ord].as_ref().map(|(e, _)| *e);
            let ord_changed = prev_ord.is_none_or(|p| !same_cached_geometry(p, entry));
            if let Some(w) = pin {
                slot.ordinal_entries[ord] = Some((entry, w));
            }
            if !slot.is_single() && (ord_changed || was_pending) {
                slot.bump_generation();
            }
        }
    }

    /// Associates `site` with its stable mounted `layout_site` (and optional `model_site`)
    /// identity and tracks per-commit occupancy and ordinal so single-instance and sibling
    /// `.cache_key()` swaps resolve their own observed widths without cross-contaminating peers.
    pub(crate) fn bind_layout_site(&mut self, site: u64, layout_site: u64, model_site: Option<u64>, pass: &Rc<()>) {
        let state = self.ensure_site_state(site);
        state.layout_site.set(Some(layout_site));
        state.model_site.set(model_site);
        let commit_gen = rune::runtime_commit_generation();
        if commit_gen == 0 {
            return;
        }
        let ordinal = self.touch_slot(layout_site, commit_gen, pass);
        state.layout_ordinal.set(ordinal);
        if let Some(ms) = model_site {
            let _ = self.touch_slot(ms, commit_gen, pass);
        }
    }

    /// Pins `site` in the wrap-width table for the lifetime of a mounted layout observer, seeding
    /// or freshening from its mounted layout/model site's newest observation.
    pub(crate) fn pin_wrap_width_for_call_site(&mut self, site: u64, call_site: u64, pass: Rc<()>) -> WrapWidthPin {
        let state = self.ensure_site_state(site);
        let fallback_site = state.layout_site.get().unwrap_or(call_site);
        let model_site = state.model_site.get();
        let ordinal = state.layout_ordinal.get() as usize;

        let mut seeded_from_single = false;
        if let Some(slot) = self.call_sites.get_mut(&fallback_site)
            && slot.is_single()
        {
            Self::seed_from_single_slot(&state, slot);
            seeded_from_single = true;
        }
        if let Some(ms) = model_site
            && let Some(slot) = self.call_sites.get_mut(&ms)
            && slot.is_single()
        {
            Self::seed_from_single_slot(&state, slot);
            seeded_from_single = true;
        }
        if !seeded_from_single
            && let Some(slot) = self.call_sites.get_mut(&fallback_site)
            && let Some(Some((entry, pin))) = slot.ordinal_entries.get_mut(ordinal)
        {
            state.cached.set(Some(*entry));
            *pin = Rc::downgrade(&state);
        }
        WrapWidthPin(state, pass)
    }

    /// Returns the cached text wrap width for `site`, adjusted in Taffy's exact subtraction order
    /// when `gutter_width` or `pad_x2` changed since the last layout observation.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn wrap_width_for_chrome(&self, site: u64, gutter_width: f32, pad_x2: f32) -> Option<f32> {
        let entry = self.wrap_widths.get(&site)?.cached.get()?;
        Some(adjust_for_chrome(entry, gutter_width, pad_x2))
    }

    /// Like [`Self::wrap_width_for_chrome`], consulting `site`'s own entry, single-instance
    /// `layout_site` / `model_site` fallbacks (`max seq`), and on a multi-instance cache miss the
    /// same ordinal's last observed width, while tracking memo/region generation dependencies.
    pub(crate) fn wrap_width_for_chrome_with_fallback(
        &mut self,
        site: u64,
        layout_site: u64,
        model_site: Option<u64>,
        gutter_width: f32,
        pad_x2: f32,
    ) -> Option<f32> {
        let state = self.ensure_site_state(site);
        rune::memo::track_generation(&state.generation);

        let layout_slot = self.call_sites.get(&layout_site);
        let single_layout = layout_slot.filter(|s| s.is_single());
        if let Some(slot) = single_layout {
            rune::memo::track_generation(&slot.generation);
        }
        let single_model = model_site
            .and_then(|ms| self.call_sites.get(&ms))
            .filter(|s| s.is_single());
        if let Some(slot) = single_model {
            rune::memo::track_generation(&slot.generation);
        }

        let cleared_seq = single_layout
            .map_or(0, |s| s.cleared_seq)
            .max(single_model.map_or(0, |s| s.cleared_seq));
        let site_entry = state.cached.get().filter(|e| e.seq >= cleared_seq);
        let single_fallback = match (
            single_layout.and_then(|s| s.last_single),
            single_model.and_then(|s| s.last_single),
        ) {
            (Some(a), Some(b)) => Some(if b.seq > a.seq { b } else { a }),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let entry = if single_layout.is_none() && single_model.is_none() {
            // Physical column width belongs to the mounted layout site/ordinal rather than the
            // document cache_key: consult the mounted ordinal slot first (tracking its generation)
            // and fall back to `site_entry` only when the ordinal has no observed width yet.
            let ordinal = state.layout_ordinal.get() as usize;
            if let Some(slot) = layout_slot {
                rune::memo::track_generation(&slot.generation);
                if let Some((e, _)) = slot.ordinal_entries.get(ordinal).and_then(|opt| opt.as_ref()) {
                    *e
                } else {
                    site_entry?
                }
            } else {
                site_entry?
            }
        } else {
            match (site_entry, single_fallback) {
                (Some(a), Some(b)) => if b.seq > a.seq { b } else { a },
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => return None,
            }
        };
        Some(adjust_for_chrome(entry, gutter_width, pad_x2))
    }

    /// Latches or clears whether `site` was planned with an unsettled wrap width during the
    /// current build so the layout observer forces a settling rebuild when a positive width lands.
    pub(crate) fn set_planned_pending(&mut self, site: u64, pending: bool) {
        let state = self.ensure_site_state(site);
        state.planned_pending.set(pending);
    }

    /// Records the observed `text_width` together with the `(gutter_width, pad_x2)` chrome active
    /// during that build, ignoring non-finite or non-positive text widths.
    #[cfg(test)]
    pub(crate) fn record_wrap_width(&mut self, site: u64, text_width: f32, gutter_width: f32, pad_x2: f32) {
        let _ = self.record_wrap_width_entry(site, text_width, gutter_width, pad_x2);
    }

    fn record_wrap_width_entry(
        &mut self,
        site: u64,
        text_width: f32,
        gutter_width: f32,
        pad_x2: f32,
    ) -> Option<(CachedWrapWidth, bool)> {
        if !text_width.is_finite() || text_width <= 0.0 {
            return None;
        }
        let seq = self.bump_seq();
        let entry = CachedWrapWidth {
            text_width,
            gutter_width: sanitize_chrome(gutter_width),
            pad_x2: sanitize_chrome(pad_x2),
            seq,
        };
        let state = self.ensure_site_state(site);
        let prev = state.cached.replace(Some(entry));
        let was_pending = state.planned_pending.replace(false);
        let changed = prev.is_none_or(|p| !same_cached_geometry(p, entry));
        if changed || was_pending {
            state.bump_generation();
        }
        Some((entry, was_pending))
    }

    /// Records an observed width for `site` and updates `call_site`'s single-instance fallback when
    /// `call_site` has at most one active instance. Returns whether `site` had a pending wrap plan
    /// awaiting layout confirmation.
    pub(crate) fn record_wrap_width_for_call_site(
        &mut self,
        site: u64,
        call_site: u64,
        text_width: f32,
        gutter_width: f32,
        pad_x2: f32,
    ) -> bool {
        let Some((entry, was_pending)) = self.record_wrap_width_entry(site, text_width, gutter_width, pad_x2) else {
            return false;
        };
        let (fallback_site, model_site, ordinal, pin) = match self.wrap_widths.get(&site) {
            Some(s) => (
                s.layout_site.get().unwrap_or(call_site),
                s.model_site.get(),
                s.layout_ordinal.get() as usize,
                Some(Rc::downgrade(s)),
            ),
            None => (call_site, None, 0, None),
        };
        if let Some(slot) = self.call_sites.get_mut(&fallback_site) {
            Self::record_into_slot(slot, entry, was_pending, pin.clone(), Some(ordinal));
        }
        if let Some(ms) = model_site
            && let Some(slot) = self.call_sites.get_mut(&ms)
        {
            Self::record_into_slot(slot, entry, was_pending, pin, None);
        }
        was_pending
    }

    /// Clears any cached wrap width for `site` (and its mounted layout/model site fallback entry)
    /// while keeping the site's pin intact.
    pub(crate) fn clear_wrap_width_for_call_site(&mut self, site: u64, call_site: u64) {
        let (fallback_site, model_site, ordinal) = if let Some(state) = self.wrap_widths.get(&site) {
            if state.cached.replace(None).is_some() {
                state.bump_generation();
            }
            (
                state.layout_site.get().unwrap_or(call_site),
                state.model_site.get(),
                state.layout_ordinal.get() as usize,
            )
        } else {
            (call_site, None, 0)
        };
        let seq = self.bump_seq();
        if let Some(slot) = self.call_sites.get_mut(&fallback_site) {
            if slot.is_single() {
                if slot.last_single.take().is_some() {
                    slot.bump_generation();
                }
                slot.cleared_seq = seq;
            }
            if let Some(entry) = slot.ordinal_entries.get_mut(ordinal)
                && entry.take().is_some()
                && !slot.is_single()
            {
                slot.bump_generation();
            }
        }
        if let Some(ms) = model_site
            && let Some(slot) = self.call_sites.get_mut(&ms)
            && slot.is_single()
        {
            if slot.last_single.take().is_some() {
                slot.bump_generation();
            }
            slot.cleared_seq = seq;
        }
    }

    #[cfg(test)]
    pub(crate) fn wrap_width(&self, site: u64) -> Option<f32> {
        self.wrap_widths.get(&site)?.cached.get().map(|e| e.text_width)
    }

    #[cfg(test)]
    pub(crate) fn update_wrap_width(&mut self, site: u64, width: f32) -> bool {
        if !width.is_finite() || width <= 0.0 {
            return false;
        }
        let prev = self.wrap_widths.get(&site).and_then(|s| s.cached.get()).map(|e| e.text_width.to_bits());
        self.record_wrap_width(site, width, 0.0, 0.0);
        prev != Some(width.to_bits())
    }

    #[cfg(test)]
    pub(crate) fn wrap_rows_bytes(&self) -> usize {
        self.wrap_rows.bytes()
    }

    #[cfg(test)]
    pub(super) fn wrap_widths_len(&self) -> usize {
        self.wrap_widths.len()
    }

    #[cfg(test)]
    pub(super) fn call_sites_len(&self) -> usize {
        self.call_sites.len()
    }

    #[cfg(test)]
    pub(super) fn claimed_ordinals_len(&self) -> usize {
        self.claimed_ordinals.len()
    }

    #[cfg(test)]
    pub(super) fn claimed_extra_info(&self, base_site: u64) -> Option<(usize, usize)> {
        self.claimed_ordinals.get(&base_site).map(|s| (s.extra.as_ptr().addr(), s.extra.capacity()))
    }

    #[cfg(test)]
    pub(super) fn wrap_rows_bucket_count(&self) -> usize {
        self.wrap_rows.keys().count()
    }

    #[cfg(test)]
    pub(super) fn has_wrap_rows_bucket(
        &self,
        style: rune::TextStyle,
        wrap_width: Option<f32>,
        wrap_anywhere: bool,
    ) -> bool {
        let width_bits = wrap_width.map(|w| if w == 0.0 { 0u32 } else { w.to_bits() });
        let wrap_anywhere = wrap_width.is_some() && wrap_anywhere;
        let Some((metrics, _)) = super::wrap_rows::wrap_metrics_key() else { return false };
        let config_key = crate::syntax::hash_of((style, wrap_anywhere, rune::WordBreak::Normal, metrics));
        self.wrap_rows.peek(&config_key).is_some_and(|b| b.has_width(style, wrap_anywhere, metrics, width_bits))
    }
}

pub(crate) fn gutter_caches_slot() -> Rc<RefCell<GutterCaches>> {
    rune::runtime_slot_with_trim(
        GutterCaches::new,
        Some(GutterCaches::rest),
        Some(GutterCaches::trim_unused),
    )
}
