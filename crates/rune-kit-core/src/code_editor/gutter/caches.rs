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
}

/// Per-call-site occupancy and single-instance fallback so replacing a bound `TextEdit` in place
/// (`s.code = TextEdit::new(...)`) preserves the settled wrap width on a single-editor screen
/// without leaking widths across 2+ sibling editors at the same call site.
struct CallSiteSlot {
    commit_gen: u64,
    current_count: u32,
    prev_count: u32,
    last_single: Option<CachedWrapWidth>,
    last_pin: Option<Weak<Cell<Option<CachedWrapWidth>>>>,
}

impl CallSiteSlot {
    #[inline]
    fn is_single(&self) -> bool {
        self.current_count <= 1 && self.prev_count <= 1
    }
}

/// Strong-reference pin held by a mounted layout observer closure so [`GutterCaches::rest`] and
/// `MAX_WRAP_WIDTHS` eviction drop only unmounted sites and never strand a mounted editor in
/// `wrap_pending` when its layout rect stays unchanged.
pub(crate) struct WrapWidthPin(#[allow(dead_code)] Rc<Cell<Option<CachedWrapWidth>>>);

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
    wrap_widths: HashMap<u64, Rc<Cell<Option<CachedWrapWidth>>>, BuildHasherDefault<rune_motion::Fx>>,
    call_sites: HashMap<u64, CallSiteSlot, BuildHasherDefault<rune_motion::Fx>>,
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
            claim_gen: 0,
            claimed_ordinals: HashMap::default(),
            wrap_rows: Budget::per_runtime_with_gauge(WRAP_ROWS_BUDGET, &crate::syntax::SYNTAX_GAUGE),
            active_drag: None,
        }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.wrap_widths.retain(|_, cell| Rc::strong_count(cell) > 1);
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

    /// Assigns a per-instance site key within the current runtime commit and tracks per-call-site
    /// occupancy so sibling editors/views never collide while single-editor `TextEdit` replacements
    /// keep their settled width.
    pub(crate) fn claim_site_key(&mut self, call_site: u64, base_site: u64) -> u64 {
        let commit_gen = rune::runtime_commit_generation();
        if commit_gen == 0 {
            return base_site;
        }
        if !self.call_sites.contains_key(&call_site) && self.call_sites.len() >= MAX_WRAP_WIDTHS {
            self.call_sites.retain(|_, s| s.last_pin.as_ref().is_some_and(|w| w.strong_count() > 0));
        }
        let slot = self.call_sites.entry(call_site).or_insert(CallSiteSlot {
            commit_gen,
            current_count: 0,
            prev_count: 0,
            last_single: None,
            last_pin: None,
        });
        if slot.commit_gen != commit_gen {
            slot.prev_count = slot.current_count;
            slot.commit_gen = commit_gen;
            slot.current_count = 0;
        }
        slot.current_count = slot.current_count.saturating_add(1);
        if slot.current_count > 1 {
            slot.last_single = None;
            slot.last_pin = None;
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

    /// Pins `site` in the wrap-width table for the lifetime of a mounted layout observer, seeding
    /// from the call site's single-instance fallback when a bound `TextEdit` was replaced in place.
    pub(crate) fn pin_wrap_width_for_call_site(&mut self, site: u64, call_site: u64) -> WrapWidthPin {
        let cell = if let Some(existing) = self.wrap_widths.get(&site) {
            Rc::clone(existing)
        } else {
            if self.wrap_widths.len() >= MAX_WRAP_WIDTHS {
                self.wrap_widths.retain(|_, cell| Rc::strong_count(cell) > 1);
            }
            let c = Rc::new(Cell::new(None));
            self.wrap_widths.insert(site, Rc::clone(&c));
            c
        };
        if let Some(slot) = self.call_sites.get_mut(&call_site)
            && slot.is_single()
        {
            if site != call_site
                && cell.get().is_none()
                && let Some(fallback) = slot.last_single
            {
                cell.set(Some(fallback));
            }
            slot.last_pin = Some(Rc::downgrade(&cell));
        }
        WrapWidthPin(cell)
    }

    /// Returns the cached text wrap width for `site`, adjusted in Taffy's exact subtraction order
    /// when `gutter_width` or `pad_x2` changed since the last layout observation.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn wrap_width_for_chrome(&self, site: u64, gutter_width: f32, pad_x2: f32) -> Option<f32> {
        let entry = self.wrap_widths.get(&site)?.get()?;
        Some(adjust_for_chrome(entry, gutter_width, pad_x2))
    }

    /// Like [`Self::wrap_width_for_chrome`], falling back to `call_site`'s last single-instance
    /// width only when `site` missed (e.g. bound `TextEdit` replaced in place) and `call_site` had
    /// at most one instance across the prior and current commits.
    pub(crate) fn wrap_width_for_chrome_with_fallback(
        &self,
        site: u64,
        call_site: u64,
        gutter_width: f32,
        pad_x2: f32,
    ) -> Option<f32> {
        let entry = self.wrap_widths.get(&site).and_then(|c| c.get()).or_else(|| {
            (site != call_site)
                .then(|| self.call_sites.get(&call_site).filter(|s| s.is_single()).and_then(|s| s.last_single))
                .flatten()
        })?;
        Some(adjust_for_chrome(entry, gutter_width, pad_x2))
    }

    /// Records the observed `text_width` together with the `(gutter_width, pad_x2)` chrome active
    /// during that build, ignoring non-finite or non-positive text widths.
    pub(crate) fn record_wrap_width(&mut self, site: u64, text_width: f32, gutter_width: f32, pad_x2: f32) {
        if !text_width.is_finite() || text_width <= 0.0 {
            return;
        }
        let entry = CachedWrapWidth {
            text_width,
            gutter_width: sanitize_chrome(gutter_width),
            pad_x2: sanitize_chrome(pad_x2),
        };
        if let Some(cell) = self.wrap_widths.get(&site) {
            cell.set(Some(entry));
            return;
        }
        if self.wrap_widths.len() >= MAX_WRAP_WIDTHS {
            self.wrap_widths.retain(|_, cell| Rc::strong_count(cell) > 1);
        }
        self.wrap_widths.insert(site, Rc::new(Cell::new(Some(entry))));
    }

    /// Records an observed width for `site` and updates `call_site`'s single-instance fallback when
    /// `call_site` has at most one active instance.
    pub(crate) fn record_wrap_width_for_call_site(
        &mut self,
        site: u64,
        call_site: u64,
        text_width: f32,
        gutter_width: f32,
        pad_x2: f32,
    ) {
        if !text_width.is_finite() || text_width <= 0.0 {
            return;
        }
        self.record_wrap_width(site, text_width, gutter_width, pad_x2);
        if let Some(slot) = self.call_sites.get_mut(&call_site)
            && slot.is_single()
        {
            slot.last_single = Some(CachedWrapWidth {
                text_width,
                gutter_width: sanitize_chrome(gutter_width),
                pad_x2: sanitize_chrome(pad_x2),
            });
            slot.last_pin = self.wrap_widths.get(&site).map(Rc::downgrade);
        }
    }

    /// Clears any cached wrap width for `site` (and `call_site`'s single-instance fallback when
    /// single-occupancy) while keeping the site's pin intact.
    pub(crate) fn clear_wrap_width_for_call_site(&mut self, site: u64, call_site: u64) {
        if let Some(cell) = self.wrap_widths.get(&site) {
            cell.set(None);
        }
        if let Some(slot) = self.call_sites.get_mut(&call_site)
            && slot.is_single()
        {
            slot.last_single = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn wrap_width(&self, site: u64) -> Option<f32> {
        self.wrap_widths.get(&site)?.get().map(|e| e.text_width)
    }

    #[cfg(test)]
    pub(crate) fn update_wrap_width(&mut self, site: u64, width: f32) -> bool {
        if !width.is_finite() || width <= 0.0 {
            return false;
        }
        let prev = self.wrap_widths.get(&site).and_then(|c| c.get()).map(|e| e.text_width.to_bits());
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
