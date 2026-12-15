//! Byte gauges for memory the Rust allocator never sees: pixel buffers, IOSurfaces, GPU
//! textures, model weights mapped by a C library, or a queue you want named in a warning.
//!
//! ```
//! # struct Cache;
//! # impl Cache { fn bytes(&self) -> usize { 0 } }
//! # let (width, height, cache) = (64usize, 64usize, Cache);
//! static FRAMES: procwatch::Gauge = procwatch::Gauge::new("video.frames");
//!
//! let lease = FRAMES.track(width * height * 4); // subtracted again when `lease` drops
//! FRAMES.set(cache.bytes());                    // or report a total you measure yourself
//! # drop(lease);
//! ```
//!
//! A snapshot subtracts the counted heap and every gauge from the footprint; what's left
//! ([`crate::Snapshot::unaccounted`]) is memory nothing claims, which is where a leaked native
//! handle shows up.
//!
//! Gauges count in builds with debug assertions, or with the `release-gauges` feature;
//! otherwise every call compiles to nothing and [`gauges`] is empty.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, Ordering::Relaxed};

/// Gauges there's room for; more still count but aren't listed.
pub const GAUGES: usize = 256;

const ON: bool = cfg!(any(debug_assertions, feature = "release-gauges"));

static REGISTRY: [AtomicPtr<Gauge>; GAUGES] = [const { AtomicPtr::new(std::ptr::null_mut()) }; GAUGES];

/// Whether a [`Gauge`] tracks memory outside the Rust allocator or a breakdown of bytes already
/// counted inside `heap.live`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GaugeKind {
    /// Off-allocator native memory (pixel buffers, IOSurfaces, GPU textures, C allocations).
    /// Subtracted alongside `heap.live` by [`crate::Snapshot::unaccounted`].
    External,
    /// Rust-allocator cache/subsystem bytes already counted inside `heap.live`. Reported in
    /// [`gauges`] for breakdowns, and **not** subtracted by [`crate::Snapshot::unaccounted`].
    Heap,
}

pub struct Gauge {
    name: &'static str,
    kind: GaugeKind,
    bytes: AtomicI64,
    registered: AtomicBool,
}

impl Gauge {
    /// Creates an external (off-allocator) byte gauge subtracted by
    /// [`crate::Snapshot::unaccounted`].
    pub const fn new(name: &'static str) -> Gauge {
        Gauge { name, kind: GaugeKind::External, bytes: AtomicI64::new(0), registered: AtomicBool::new(false) }
    }

    /// Creates a Rust-heap breakdown gauge included in [`gauges`] without being subtracted again
    /// by [`crate::Snapshot::unaccounted`].
    pub const fn heap(name: &'static str) -> Gauge {
        Gauge { name, kind: GaugeKind::Heap, bytes: AtomicI64::new(0), registered: AtomicBool::new(false) }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub const fn kind(&self) -> GaugeKind {
        self.kind
    }

    /// Current bytes (0 when gauges are compiled out).
    pub fn get(&self) -> i64 {
        self.bytes.load(Relaxed)
    }

    #[inline]
    pub fn add(&'static self, bytes: usize) {
        if ON {
            self.register();
            self.bytes.fetch_add(bytes as i64, Relaxed);
        }
    }

    #[inline]
    pub fn sub(&'static self, bytes: usize) {
        if ON {
            self.bytes.fetch_sub(bytes as i64, Relaxed);
        }
    }

    /// Replaces the total, for a size you measure rather than count.
    #[inline]
    pub fn set(&'static self, bytes: usize) {
        if ON {
            self.register();
            self.bytes.store(bytes as i64, Relaxed);
        }
    }

    /// Adds `bytes` now and subtracts them when the lease drops.
    #[inline]
    #[must_use = "the bytes are subtracted again when the lease drops"]
    pub fn track(&'static self, bytes: usize) -> Lease {
        self.add(bytes);
        Lease { gauge: self, bytes }
    }

    fn register(&'static self) {
        if self.registered.load(Relaxed) || self.registered.swap(true, Relaxed) {
            return;
        }
        let me = std::ptr::from_ref(self).cast_mut();
        for slot in &REGISTRY {
            if slot.compare_exchange(std::ptr::null_mut(), me, Relaxed, Relaxed).is_ok() {
                return;
            }
        }
    }
}

/// Bytes counted against a [`Gauge`] until dropped.
pub struct Lease {
    gauge: &'static Gauge,
    bytes: usize,
}

impl Lease {
    /// Creates a zero-byte lease against `gauge` without registering it until a non-zero count is
    /// stored via [`Self::set`].
    pub const fn empty(gauge: &'static Gauge) -> Lease {
        Lease { gauge, bytes: 0 }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Updates the leased byte count to `bytes`, emitting a relaxed atomic delta only when the
    /// value changes.
    #[inline]
    pub fn set(&mut self, bytes: usize) {
        if bytes > self.bytes {
            self.gauge.add(bytes - self.bytes);
        } else if bytes < self.bytes {
            self.gauge.sub(self.bytes - bytes);
        }
        self.bytes = bytes;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.gauge.sub(self.bytes);
        }
    }
}

/// Whether [`Gauge`] recording is compiled in for this build (`debug_assertions` or the
/// `release-gauges` feature).
pub const fn gauges_enabled() -> bool {
    ON
}

/// Every registered gauge, in registration order: the one place that turns a registry slot
/// back into a reference, rather than one `unsafe` block per reader.
#[allow(unsafe_code)]
fn registered() -> impl Iterator<Item = &'static Gauge> {
    REGISTRY
        .iter()
        .map(|slot| slot.load(Relaxed))
        .take_while(|p| !p.is_null())
        // SAFETY: only `&'static Gauge`s are ever stored.
        .map(|p| unsafe { &*p })
}

/// `gauges`' readings, biggest first (ties by name, so the order is deterministic).
fn biggest_first(mut out: Vec<(&'static str, i64)>) -> Vec<(&'static str, i64)> {
    out.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    out
}

/// Every gauge used so far (both external and heap breakdown), biggest first.
pub fn gauges() -> Vec<(&'static str, i64)> {
    biggest_first(registered().map(|g| (g.name, g.get())).collect())
}

/// Every external ([`Gauge::new`]) gauge used so far, biggest first.
pub fn external_gauges() -> Vec<(&'static str, i64)> {
    biggest_first(
        registered().filter(|g| g.kind == GaugeKind::External).map(|g| (g.name, g.get())).collect(),
    )
}

pub(crate) fn is_heap(name: &str) -> bool {
    registered().any(|g| g.name == name && g.kind == GaugeKind::Heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    static A: Gauge = Gauge::new("test.a");
    static B: Gauge = Gauge::new("test.b");

    #[test]
    fn leases_add_and_give_back() {
        if !ON {
            A.add(1000);
            assert_eq!((A.get(), gauges().len()), (0, 0), "compiled out");
            return;
        }
        let lease = A.track(1000);
        A.add(24);
        B.set(5);
        let listed = gauges();
        assert_eq!(listed.iter().find(|(n, _)| *n == "test.a").map(|g| g.1), Some(1024));
        assert_eq!(listed.iter().find(|(n, _)| *n == "test.b").map(|g| g.1), Some(5));
        drop(lease);
        A.sub(24);
        assert_eq!(A.get(), 0);
        // Registered once, however often it's used.
        A.add(1);
        A.sub(1);
        assert_eq!(gauges().iter().filter(|(n, _)| *n == "test.a").count(), 1);
    }

    #[test]
    fn empty_lease_tracks_deltas_and_clears_on_drop() {
        static C: Gauge = Gauge::new("test.c");
        if !ON {
            let mut l = Lease::empty(&C);
            l.set(512);
            assert_eq!(C.get(), 0);
            return;
        }
        let mut l1 = Lease::empty(&C);
        let mut l2 = Lease::empty(&C);
        assert_eq!(C.get(), 0);
        l1.set(0);
        assert_eq!(C.get(), 0);
        l1.set(400);
        l2.set(600);
        assert_eq!(C.get(), 1000);
        l1.set(400);
        assert_eq!(C.get(), 1000);
        l1.set(150);
        assert_eq!(C.get(), 750);
        drop(l2);
        assert_eq!(C.get(), 150);
        drop(l1);
        assert_eq!(C.get(), 0);
    }

    #[test]
    fn registry_holds_more_than_64_gauges_up_to_256() {
        assert_eq!(GAUGES, 256);
        assert_eq!(REGISTRY.len(), 256);
        if !ON {
            return;
        }
        static BULK: [Gauge; 70] = [const { Gauge::heap("test.bulk_256") }; 70];
        let mut leases = Vec::with_capacity(BULK.len());
        for (i, g) in BULK.iter().enumerate() {
            leases.push(g.track(i + 1));
        }
        let count = gauges().iter().filter(|(n, _)| *n == "test.bulk_256").count();
        assert_eq!(count, 70, "all 70 gauges must register past the old 64-slot cap");
        drop(leases);
    }
}
