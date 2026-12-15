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
    generation: Rc<Cell<u64>>,
}

impl WrapSiteState {
    fn new(cached: Option<CachedWrapWidth>) -> Self {
        Self {
            cached: Cell::new(cached),
            planned_pending: Cell::new(false),
            layout_site: Cell::new(None),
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
    generation: Rc<Cell<u64>>,
}

impl CallSiteSlot {
    #[inline]
    fn is_single(&self) -> bool {
        self.current_count <= 1 && self.prev_count <= 1
    }

    #[inline]
    fn bump_generation(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }
}

/// Strong-reference pin held by a mounted layout observer closure so [`GutterCaches::rest`] and
/// `MAX_WRAP_WIDTHS` eviction drop only unmounted sites and never strand a mounted editor in
/// `wrap_pending` when its layout rect stays unchanged.
pub(crate) struct WrapWidthPin(#[allow(dead_code)] Rc<WrapSiteState>);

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
    claim_gen: u64,
    claimed_ordinals: HashMap<u64, u32, BuildHasherDefault<rune_motion::Fx>>,
    pub(super) wrap_rows: Budget<u64, WrapRowsBucket>,
    pub(super) active_drag: Option<ActiveGutterDrag>,
}

impl GutterCaches {
    pub(super) fn new() -> Self {
        Self {
            wrap_widths: HashMap::default(),
            call_sites: HashMap::default(),
            next_seq: 0,
            claim_gen: 0,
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
        self.call_sites.retain(|_, slot| slot.last_pin.as_ref().is_some_and(|w| w.strong_count() > 0));
        self.call_sites.shrink_to_fit();
        self.claim_gen = 0;
        self.claimed_ordinals.clear();
        self.claimed_ordinals.shrink_to_fit();
        self.wrap_rows.rest_at(commit_gen);
    }

    pub(super) fn trim_unused(&mut self, commit_gen: u64) {
        self.wrap_rows.trim_unused_at(commit_gen);
    }

    /// Assigns a per-instance site key within the current runtime commit so sibling editors/views
    /// sharing a helper call site never collide.
    pub(crate) fn claim_site_key(&mut self, _call_site: u64, base_site: u64) -> u64 {
        let commit_gen = rune::runtime_commit_generation();
        if commit_gen == 0 {
            return base_site;
        }
        if commit_gen != self.claim_gen {
            self.claim_gen = commit_gen;
            self.claimed_ordinals.clear();
        }
        let next = self.claimed_ordinals.entry(base_site).or_insert(0);
        let ordinal = *next;
        *next = next.saturating_add(1);
        if ordinal == 0 {
            base_site
        } else {
            crate::syntax::hash_of((base_site, ordinal))
        }
    }

    /// Associates `site` with its stable mounted `layout_site` identity and tracks per-commit
    /// occupancy so single-instance swaps (`.label()`, `.cache_key()`, `.language()`, `TextEdit`
    /// replacement) keep their settled width while 2+ siblings remain strictly isolated.
    pub(crate) fn bind_layout_site(&mut self, site: u64, layout_site: u64) {
        let state = self.ensure_site_state(site);
        state.layout_site.set(Some(layout_site));
        let commit_gen = rune::runtime_commit_generation();
        if commit_gen == 0 {
            return;
        }
        if !self.call_sites.contains_key(&layout_site) && self.call_sites.len() >= MAX_WRAP_WIDTHS {
            self.call_sites.retain(|_, s| s.last_pin.as_ref().is_some_and(|w| w.strong_count() > 0));
        }
        let slot = self.call_sites.entry(layout_site).or_insert_with(|| CallSiteSlot {
            commit_gen,
            current_count: 0,
            prev_count: 0,
            cleared_seq: 0,
            last_single: None,
            last_pin: None,
            generation: Rc::new(Cell::new(0)),
        });
        if slot.commit_gen != commit_gen {
            slot.prev_count = slot.current_count;
            slot.commit_gen = commit_gen;
            slot.current_count = 0;
        }
        slot.current_count = slot.current_count.saturating_add(1);
        if slot.current_count > 1 {
            if slot.last_single.take().is_some() {
                slot.bump_generation();
            }
            slot.last_pin = None;
        }
    }

    /// Pins `site` in the wrap-width table for the lifetime of a mounted layout observer, seeding
    /// or freshening from its mounted layout site's newest single-instance observation when at
    /// most one instance is active at that site.
    pub(crate) fn pin_wrap_width_for_call_site(&mut self, site: u64, call_site: u64) -> WrapWidthPin {
        let state = self.ensure_site_state(site);
        let fallback_site = state.layout_site.get().unwrap_or(call_site);
        if let Some(slot) = self.call_sites.get_mut(&fallback_site)
            && slot.is_single()
        {
            let cur = state.cached.get().filter(|e| e.seq >= slot.cleared_seq);
            match (cur, slot.last_single) {
                (_, Some(fallback)) if cur.is_none_or(|e| fallback.seq > e.seq) => {
                    state.cached.set(Some(fallback));
                }
                (None, None) => state.cached.set(None),
                _ => {}
            }
            slot.last_pin = Some(Rc::downgrade(&state));
        }
        WrapWidthPin(state)
    }

    /// Returns the cached text wrap width for `site`, adjusted in Taffy's exact subtraction order
    /// when `gutter_width` or `pad_x2` changed since the last layout observation.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn wrap_width_for_chrome(&self, site: u64, gutter_width: f32, pad_x2: f32) -> Option<f32> {
        let entry = self.wrap_widths.get(&site)?.cached.get()?;
        Some(adjust_for_chrome(entry, gutter_width, pad_x2))
    }

    /// Like [`Self::wrap_width_for_chrome`], comparing `site`'s entry against `layout_site`'s
    /// newest single-instance observation (`max seq`) when `layout_site` had at most one instance
    /// across the prior and current commits, and tracking the active memo/region dependency on
    /// the site's generation cells.
    pub(crate) fn wrap_width_for_chrome_with_fallback(
        &mut self,
        site: u64,
        layout_site: u64,
        gutter_width: f32,
        pad_x2: f32,
    ) -> Option<f32> {
        let state = self.ensure_site_state(site);
        rune::memo::track_generation(&state.generation);
        let single_slot = self.call_sites.get(&layout_site).filter(|s| s.is_single());
        if let Some(slot) = single_slot {
            rune::memo::track_generation(&slot.generation);
        }
        let cleared_seq = single_slot.map_or(0, |s| s.cleared_seq);
        let model_entry = state.cached.get().filter(|e| e.seq >= cleared_seq);
        let single_entry = single_slot.and_then(|s| s.last_single);
        let entry = match (model_entry, single_entry) {
            (Some(a), Some(b)) => if b.seq > a.seq { b } else { a },
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => return None,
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
        let fallback_site = self.wrap_widths.get(&site).and_then(|s| s.layout_site.get()).unwrap_or(call_site);
        if let Some(slot) = self.call_sites.get_mut(&fallback_site)
            && slot.is_single()
        {
            let prev_single = slot.last_single.replace(entry);
            let single_changed = prev_single.is_none_or(|p| !same_cached_geometry(p, entry));
            if single_changed || was_pending {
                slot.bump_generation();
            }
            slot.last_pin = self.wrap_widths.get(&site).map(Rc::downgrade);
        }
        was_pending
    }

    /// Clears any cached wrap width for `site` (and its mounted layout site's single-instance
    /// fallback when single-occupancy) while keeping the site's pin intact.
    pub(crate) fn clear_wrap_width_for_call_site(&mut self, site: u64, call_site: u64) {
        let fallback_site = if let Some(state) = self.wrap_widths.get(&site) {
            if state.cached.replace(None).is_some() {
                state.bump_generation();
            }
            state.layout_site.get().unwrap_or(call_site)
        } else {
            call_site
        };
        let seq = self.bump_seq();
        if let Some(slot) = self.call_sites.get_mut(&fallback_site)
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
        let font_epoch = rune::text::font_epoch();
        let config_key = crate::syntax::hash_of((style, width_bits, wrap_anywhere, font_epoch));
        self.wrap_rows.peek(&config_key).is_some()
    }
}

pub(crate) fn gutter_caches_slot() -> Rc<RefCell<GutterCaches>> {
    rune::runtime_slot_with_trim(
        GutterCaches::new,
        Some(GutterCaches::rest),
        Some(GutterCaches::trim_unused),
    )
}
