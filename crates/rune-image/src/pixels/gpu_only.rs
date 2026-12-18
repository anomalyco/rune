//! Resident CPU buffer storage and `rune.image.caches` lease deduplication for GPU-only [`super::Pixels`].

use std::sync::{Arc, Mutex, OnceLock, Weak};

use rune_core::FxHashMap;

use super::FrameInner;

struct SharedLeaseEntry {
    refs: usize,
    _lease: procwatch::Lease,
}

/// Process-wide refcounted lease dedup table keyed by `Arc<[u8]>` data pointer address so sharing
/// one `Arc<[u8]>` across multiple GPU-only `Pixels` handles charges `IMAGE_CACHES_GAUGE` once per
/// backing allocation and releases the lease when the last handle drops or uploads it.
///
/// Always dropped *before* its paired `Arc<[u8]>` so the address key cannot be reused by the
/// allocator before removal.
struct SharedRgbaLease {
    key: usize,
}

impl SharedRgbaLease {
    fn table() -> &'static Mutex<FxHashMap<usize, SharedLeaseEntry>> {
        static TABLE: OnceLock<Mutex<FxHashMap<usize, SharedLeaseEntry>>> = OnceLock::new();
        TABLE.get_or_init(|| Mutex::new(FxHashMap::default()))
    }

    fn acquire(rgba: &Arc<[u8]>) -> Self {
        if !procwatch::gauges_enabled() {
            return Self { key: 0 };
        }
        let key = rgba.as_ptr() as usize;
        let mut map = Self::table().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&key) {
            entry.refs += 1;
        } else {
            map.insert(
                key,
                SharedLeaseEntry {
                    refs: 1,
                    _lease: crate::IMAGE_CACHES_GAUGE.track(rgba.len()),
                },
            );
        }
        Self { key }
    }

    #[cfg(test)]
    fn leased_bytes(&self) -> usize {
        if self.key == 0 {
            return 0;
        }
        let map = Self::table().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&self.key).map_or(0, |e| e._lease.bytes())
    }

    #[cfg(test)]
    pub(super) fn entry_for(rgba: &Arc<[u8]>) -> (usize, usize) {
        if !procwatch::gauges_enabled() {
            return (0, 0);
        }
        let key = rgba.as_ptr() as usize;
        let map = Self::table().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).map_or((0, 0), |e| (e.refs, e._lease.bytes()))
    }
}

impl Drop for SharedRgbaLease {
    fn drop(&mut self) {
        if !procwatch::gauges_enabled() || self.key == 0 {
            return;
        }
        let mut map = Self::table().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = map.get_mut(&self.key) {
            entry.refs -= 1;
            if entry.refs == 0 {
                map.remove(&self.key);
                if map.is_empty() && map.capacity() > 16 {
                    map.shrink_to(0);
                }
            }
        }
    }
}

enum GpuOnlyRgbaStorage {
    /// Owned `Vec<u8>` charged by full heap `capacity()`.
    Owned { data: Vec<u8>, _lease: procwatch::Lease },
    /// Shared `Arc<[u8]>`: lease field is listed first so it drops before the `Arc` frees memory.
    Shared { _lease: SharedRgbaLease, data: Arc<[u8]> },
}

/// Resident CPU straight-alpha RGBA8 buffer for a GPU-only [`super::Pixels`] frame. Tracks its
/// retained CPU bytes against [`crate::IMAGE_CACHES_GAUGE`] until dropped after GPU upload, and
/// holds a weak back-reference to its owning [`FrameInner`] so upload completion releases only the
/// exact uploaded allocation.
pub(crate) struct GpuOnlyRgbaBytes {
    buf: GpuOnlyRgbaStorage,
    owner: Weak<FrameInner>,
}

impl GpuOnlyRgbaBytes {
    pub(crate) fn from_vec(rgba: Vec<u8>, owner: Weak<FrameInner>) -> Arc<Self> {
        let lease = crate::IMAGE_CACHES_GAUGE.track(rgba.capacity());
        Arc::new(Self {
            buf: GpuOnlyRgbaStorage::Owned { data: rgba, _lease: lease },
            owner,
        })
    }

    pub(crate) fn from_shared(rgba: Arc<[u8]>, owner: Weak<FrameInner>) -> Arc<Self> {
        let lease = SharedRgbaLease::acquire(&rgba);
        Arc::new(Self {
            buf: GpuOnlyRgbaStorage::Shared { _lease: lease, data: rgba },
            owner,
        })
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        match &self.buf {
            GpuOnlyRgbaStorage::Owned { data, .. } => data.as_slice(),
            GpuOnlyRgbaStorage::Shared { data, .. } => data.as_ref(),
        }
    }

    /// Drops this uploaded buffer from its owning [`super::Pixels`] handle if that handle still
    /// points to this exact allocation, freeing the CPU bytes and gauge lease outside locks.
    pub(crate) fn release(self: &Arc<Self>) -> Option<Arc<FrameInner>> {
        let inner = self.owner.upgrade()?;
        inner.release_gpu_only_rgba(self);
        Some(inner)
    }

    #[cfg(test)]
    pub(super) fn leased_bytes(&self) -> usize {
        match &self.buf {
            GpuOnlyRgbaStorage::Owned { _lease, .. } => _lease.bytes(),
            GpuOnlyRgbaStorage::Shared { _lease, .. } => _lease.leased_bytes(),
        }
    }
}

/// Owned straight-alpha RGBA buffer tracked against [`crate::IMAGE_CACHES_GAUGE`] by heap
/// `capacity()`. Stored inside `Arc<LeasedRgba>` so cloning `FrameData` never double-counts and
/// `Arc::get_mut` keeps steady-state `Pixels::replace` / `update_rects` zero-allocation.
pub(crate) struct LeasedRgba {
    pub(super) data: Vec<u8>,
    lease: procwatch::Lease,
}

impl LeasedRgba {
    pub(super) fn new(data: Vec<u8>) -> Self {
        let lease = crate::IMAGE_CACHES_GAUGE.track(data.capacity());
        Self { data, lease }
    }

    pub(super) fn replace_vec(&mut self, next: Vec<u8>) -> Vec<u8> {
        let next_cap = next.capacity();
        let old = std::mem::replace(&mut self.data, next);
        self.lease.set(next_cap);
        old
    }

    pub(super) fn into_vec(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        self.data.as_slice()
    }

    #[cfg(test)]
    pub(super) fn leased_bytes(&self) -> usize {
        self.lease.bytes()
    }
}

impl std::ops::Deref for LeasedRgba {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.data.as_slice()
    }
}

/// Shared straight-alpha `Arc<[u8]>` paired with a deduplicated [`SharedRgbaLease`] on
/// [`crate::IMAGE_CACHES_GAUGE`]. `_lease` is listed before `data` so the address key is released
/// before the underlying `Arc<[u8]>` can be freed and reused.
pub(crate) struct LeasedSharedRgba {
    _lease: SharedRgbaLease,
    pub(super) data: Arc<[u8]>,
}

impl LeasedSharedRgba {
    pub(super) fn new(data: Arc<[u8]>) -> Self {
        let lease = SharedRgbaLease::acquire(&data);
        Self { _lease: lease, data }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[u8] {
        self.data.as_ref()
    }

    #[cfg(test)]
    pub(super) fn leased_bytes(&self) -> usize {
        self._lease.leased_bytes()
    }
}

impl std::ops::Deref for LeasedSharedRgba {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        self.data.as_ref()
    }
}

impl AsRef<[u8]> for LeasedSharedRgba {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.data.as_ref()
    }
}

#[cfg(test)]
pub(super) fn shared_lease_entry(rgba: &Arc<[u8]>) -> (usize, usize) {
    SharedRgbaLease::entry_for(rgba)
}