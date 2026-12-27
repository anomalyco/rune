//! Thin compile-time stub for `runtime::commit::parked_virtuals` when `virtual-list` is disabled
//! outside unit-test builds. Keeps [`CommitGauges`] active for layout and scene heap gauges while
//! dropping the parked `VirtualList` LRU and dropped-row tracking.

#![forbid(unsafe_code)]
#![allow(dead_code)]

use crate::el::virtual_list::VirtualList;
use crate::runtime::{HashMap, HashSet};

#[derive(Clone, Default)]
#[doc(hidden)]
pub struct RecentVirtuals;

impl RecentVirtuals {
    #[inline(always)] #[doc(hidden)] pub fn park(&mut self, _path: String, _list: VirtualList) {}
    #[inline(always)] #[doc(hidden)] pub fn stamp_pending(&mut self, _now_s: f64) {}
    #[inline(always)] #[doc(hidden)] pub fn trim_unused(&mut self, _now_s: f64) {}
    #[inline(always)] #[doc(hidden)] pub fn snapshot_if_any_under(&self, _matches: impl FnMut(&str) -> bool) -> Option<Self> { None }
    #[inline(always)] #[doc(hidden)] pub fn rollback_probes(&mut self, _virtuals: &mut HashMap<String, VirtualList>) {}
    #[inline(always)] #[doc(hidden)] pub fn drop_matching(&mut self, _drop_if: impl FnMut(&str) -> bool) {}
    #[inline(always)] #[doc(hidden)] pub fn rollback_dropped_under(&mut self, _matches: impl FnMut(&str) -> bool) {}
    #[inline(always)] #[doc(hidden)] pub fn clear_staged_drops(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn confirm_applied_drops(&mut self, _live_virtuals: &HashMap<String, VirtualList>) {}
    #[inline(always)] #[doc(hidden)] pub fn flush_dropped_rows(&mut self, _live_virtuals: &HashMap<String, VirtualList>, _memo: &mut crate::memo::MemoCache) {}
    #[inline(always)] #[doc(hidden)] pub fn clear(&mut self) {}
    #[inline(always)] #[doc(hidden)] pub fn estimated_bytes(&self) -> usize { 0 }
}

/// Per-`CommitState` `procwatch::Gauge::heap` leases for layout, virtual lists, and motion scene.
#[doc(hidden)]
pub struct CommitGauges {
    layout: procwatch::Lease,
    #[doc(hidden)] pub virtuals: procwatch::Lease,
    #[doc(hidden)] pub scene: procwatch::Lease,
}

impl CommitGauges {
    #[inline]
    #[doc(hidden)]
    pub fn new() -> Self {
        static LAYOUT_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.layout");
        static VIRTUALS_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.virtuals");
        static SCENE_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.runtime.scene");
        Self {
            layout: procwatch::Lease::empty(&LAYOUT_GAUGE),
            virtuals: procwatch::Lease::empty(&VIRTUALS_GAUGE),
            scene: procwatch::Lease::empty(&SCENE_GAUGE),
        }
    }

    #[inline] #[doc(hidden)] pub fn set_layout(&mut self, bytes: usize) { self.layout.set(bytes); }
    #[inline] #[doc(hidden)] pub fn set_virtuals(&mut self, bytes: usize) { self.virtuals.set(bytes); }
    #[inline] #[doc(hidden)] pub fn set_scene(&mut self, bytes: usize) { self.scene.set(bytes); }
}

#[inline(always)]
#[doc(hidden)]
pub fn virtuals_estimated_bytes(
    _virtuals: &HashMap<String, VirtualList>,
    _recent_virtuals: &RecentVirtuals,
    _virtual_culled: &HashSet<String>,
    _virtual_inputs: &HashMap<String, Box<crate::el::InputSpec>>,
) -> usize {
    0
}
