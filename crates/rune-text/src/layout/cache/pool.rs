//! Bounded single-owner `parley::Layout<Ink>` recycle pool accounted to `LAYOUTS_GAUGE`.

use std::rc::Rc;

use super::LAYOUTS_GAUGE;
use crate::{Ink, Layout};

/// Maximum single-owner `parley::Layout<Ink>` buffers held in the hot streaming recycle pool.
const RECYCLE_POOL_CAP: usize = 2;
/// Upper bound on a single recycled layout's estimated bytes so one-off huge blocks do not linger.
const RECYCLE_MAX_BYTES: usize = 512 << 10;
/// Floor used when rejecting disproportionate recycled buffers (`cap > 4 * est.max(4096)`).
const RECYCLE_MIN_EST_BYTES: usize = 4096;

/// Bounded scratch pool of single-owner `parley::Layout<Ink>` backing buffers recycled from
/// superseded/evicted layouts, accounted to `LAYOUTS_GAUGE` and cleared on `trim_unused`/`rest`.
pub(super) struct LayoutPool {
    slots: Vec<(Layout<Ink>, usize)>,
    bytes: usize,
    gauge: procwatch::Lease,
}

impl LayoutPool {
    fn new() -> Self {
        Self {
            slots: Vec::with_capacity(RECYCLE_POOL_CAP),
            bytes: 0,
            gauge: procwatch::Lease::empty(&LAYOUTS_GAUGE),
        }
    }

    /// Unwraps a single-owner `Rc<Layout<Ink>>`, clears its font references via `Layout::clear()`
    /// while preserving backing `Vec` capacities, and admits it into the pool without bumping
    /// `gauge` yet so the caller can release active-cache gauge bytes first (zero double-counting).
    pub(super) fn push_rc_deferred(pool: &mut Option<Box<Self>>, rc: Rc<Layout<Ink>>, cost: usize) {
        if cost > RECYCLE_MAX_BYTES {
            return;
        }
        let Ok(mut layout) = Rc::try_unwrap(rc) else {
            return;
        };
        layout.clear();
        pool.get_or_insert_with(|| Box::new(Self::new()))
            .push_deferred(layout, cost);
    }

    fn push_deferred(&mut self, layout: Layout<Ink>, cost: usize) {
        if self.slots.len() < RECYCLE_POOL_CAP {
            self.slots.push((layout, cost));
            self.bytes = self.bytes.saturating_add(cost);
            return;
        }
        if let Some((idx, &(_, min_cost))) =
            self.slots.iter().enumerate().min_by_key(|&(_, (_, c))| *c)
            && cost > min_cost
        {
            self.bytes = self.bytes.saturating_sub(min_cost).saturating_add(cost);
            self.slots[idx] = (layout, cost);
        }
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        self.gauge.set(self.bytes);
    }

    /// Takes a pooled layout whose retained capacity estimate fits within
    /// `4 * want.max(RECYCLE_MIN_EST_BYTES)` so tiny labels never hijack oversized buffers,
    /// returning `(layout, retained_capacity_bytes)`.
    pub(super) fn take(&mut self, want: usize) -> Option<(Layout<Ink>, usize)> {
        if self.slots.is_empty() {
            return None;
        }
        let max_cap = want.max(RECYCLE_MIN_EST_BYTES).saturating_mul(4);
        let idx = self
            .slots
            .iter()
            .enumerate()
            .filter(|&(_, (_, c))| *c <= max_cap && *c >= want)
            .min_by_key(|&(_, (_, c))| *c)
            .or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .filter(|&(_, (_, c))| *c <= max_cap)
                    .max_by_key(|&(_, (_, c))| *c)
            })
            .map(|(i, _)| i)?;
        let (layout, cap) = self.slots.swap_remove(idx);
        self.bytes = self.bytes.saturating_sub(cap);
        self.gauge.set(self.bytes);
        Some((layout, cap))
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(super) fn gauge_bytes(&self) -> usize {
        self.gauge.bytes()
    }
}