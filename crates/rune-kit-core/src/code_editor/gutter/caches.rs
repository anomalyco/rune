//! Per-runtime chrome-aware wrap-width cache, soft-wrap visual-row budget, and active drag state
//! for [`super::GutterPlan`] and [`super::LineNumberGutter`].

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::rc::Rc;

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

/// Strong-reference pin held by a mounted layout observer closure so [`GutterCaches::rest`] and
/// `MAX_WRAP_WIDTHS` eviction drop only unmounted sites and never strand a mounted editor in
/// `wrap_pending` when its layout rect stays unchanged.
pub(crate) struct WrapWidthPin(#[allow(dead_code)] Rc<Cell<Option<CachedWrapWidth>>>);

#[inline]
fn sanitize_chrome(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

pub(crate) struct GutterCaches {
    wrap_widths: HashMap<u64, Rc<Cell<Option<CachedWrapWidth>>>, BuildHasherDefault<rune_motion::Fx>>,
    claim_gen: u64,
    claimed_ordinals: HashMap<u64, u32, BuildHasherDefault<rune_motion::Fx>>,
    pub(super) wrap_rows: Budget<u64, WrapRowsBucket>,
    pub(super) active_drag: Option<ActiveGutterDrag>,
}

impl GutterCaches {
    pub(super) fn new() -> Self {
        Self {
            wrap_widths: HashMap::default(),
            claim_gen: 0,
            claimed_ordinals: HashMap::default(),
            wrap_rows: Budget::per_runtime_with_gauge(WRAP_ROWS_BUDGET, &crate::syntax::SYNTAX_GAUGE),
            active_drag: None,
        }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.wrap_widths.retain(|_, cell| Rc::strong_count(cell) > 1);
        self.wrap_widths.shrink_to_fit();
        self.claim_gen = 0;
        self.claimed_ordinals.clear();
        self.claimed_ordinals.shrink_to_fit();
        self.wrap_rows.rest_at(commit_gen);
    }

    pub(super) fn trim_unused(&mut self, commit_gen: u64) {
        self.wrap_rows.trim_unused_at(commit_gen);
    }

    /// Assigns a per-instance site key within the current runtime commit so sibling editors or
    /// code views sharing one helper call site never collide in `wrap_widths`.
    pub(crate) fn claim_site_key(&mut self, base_site: u64) -> u64 {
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

    /// Pins `site` in the wrap-width table for the lifetime of a mounted layout observer.
    pub(crate) fn pin_wrap_width(&mut self, site: u64) -> WrapWidthPin {
        if let Some(existing) = self.wrap_widths.get(&site) {
            return WrapWidthPin(Rc::clone(existing));
        }
        if self.wrap_widths.len() >= MAX_WRAP_WIDTHS {
            self.wrap_widths.retain(|_, cell| Rc::strong_count(cell) > 1);
        }
        let cell = Rc::new(Cell::new(None));
        self.wrap_widths.insert(site, Rc::clone(&cell));
        WrapWidthPin(cell)
    }

    /// Returns the cached text wrap width for `site`, adjusted in Taffy's exact subtraction order
    /// when `gutter_width` or `pad_x2` changed since the last layout observation.
    pub(crate) fn wrap_width_for_chrome(&self, site: u64, gutter_width: f32, pad_x2: f32) -> Option<f32> {
        let entry = self.wrap_widths.get(&site)?.get()?;
        let gutter_width = sanitize_chrome(gutter_width);
        let pad_x2 = sanitize_chrome(pad_x2);
        if entry.gutter_width.to_bits() == gutter_width.to_bits() && entry.pad_x2.to_bits() == pad_x2.to_bits() {
            return Some(entry.text_width);
        }
        Some((((entry.text_width + entry.pad_x2) + entry.gutter_width - gutter_width) - pad_x2).max(1.0))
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

    /// Clears any cached wrap width for `site` (for example when a mounted container collapses to
    /// zero width) while keeping its pin intact.
    pub(crate) fn clear_wrap_width(&mut self, site: u64) {
        if let Some(cell) = self.wrap_widths.get(&site) {
            cell.set(None);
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
