//! Shared `rune.text.caches` heap gauge, lease wrapper, and hashbrown bucket-size estimator.

pub(crate) static CACHES_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.text.caches");

/// Per-cache lease feeding `rune.text.caches`, defaulting to zero bytes so owners can keep
/// `#[derive(Default)]` and sum across multiple `TextSystem` instances without overwriting.
pub(crate) struct CacheLease(procwatch::Lease);

impl Default for CacheLease {
    fn default() -> Self {
        Self(procwatch::Lease::empty(&CACHES_GAUGE))
    }
}

impl CacheLease {
    #[inline]
    pub(crate) fn set(&mut self, bytes: usize) {
        self.0.set(bytes);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        self.0.bytes()
    }
}

/// Hashbrown physical bucket + control-byte + group-padding overhead for a map with `cap`
/// logical capacity and `entry_size` bytes per `(K, V)` slot.
#[inline]
pub(crate) fn hashbrown_map_bytes(cap: usize, entry_size: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let buckets = if cap < 8 {
        (cap + 1).next_power_of_two()
    } else {
        cap.saturating_mul(8).saturating_div(7).next_power_of_two()
    };
    buckets
        .saturating_mul(entry_size.saturating_add(1))
        .saturating_add(16)
}
