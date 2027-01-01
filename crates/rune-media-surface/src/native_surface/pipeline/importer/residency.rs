//! Logical GPU residency snapshot and test-only cache introspection for [`SurfaceImporter`].

use super::*;

impl SurfaceImporter {
    #[cfg(all(test, any(target_os = "macos", target_os = "ios")))]
    pub(crate) fn live_planes(&self) -> usize {
        self.macos.as_ref().map_or(0, |i| i.live_planes.load(Ordering::SeqCst))
    }

    #[cfg(all(test, target_os = "windows"))]
    pub(crate) fn windows_importer(&self) -> Option<&windows::Importer> {
        self.windows.as_ref()
    }

    /// Zero-allocation logical GPU residency snapshot for imported native-surface textures and
    /// unleased platform copy pools, deduplicating frames shared between `cache` and `pending_submit`.
    pub fn residency(&self) -> ImportResidency {
        let (mut out, mut seen, mut seen_len) = (ImportResidency::default(), [0usize; 64], 0usize);
        let mut seen_overflow = false;
        let pending = self.pending_submit.try_lock().ok();
        if let Some(pending) = pending.as_deref() {
            for (idx, imp) in pending.iter().enumerate() {
                let ptr = Arc::as_ptr(imp).addr();
                let dup = seen[..seen_len].contains(&ptr)
                    || (seen_overflow
                        && pending.iter().take(idx).any(|p| Arc::as_ptr(p).addr() == ptr));
                if dup { continue; }
                if seen_len < seen.len() {
                    seen[seen_len] = ptr;
                    seen_len += 1;
                } else {
                    seen_overflow = true;
                }
                let (bytes, planes) = imp.logical_plane_bytes();
                out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
                out.used_bytes = out.used_bytes.saturating_add(bytes);
                out.in_flight_bytes = out.in_flight_bytes.saturating_add(bytes);
                out.allocations = out.allocations.saturating_add(planes);
            }
        }
        let frame_gen = self.frame_gen.load(Ordering::Acquire);
        for entry in self.cache.values() {
            let ptr = Arc::as_ptr(&entry.imported).addr();
            let in_pending = seen[..seen_len].contains(&ptr)
                || (seen_overflow
                    && pending
                        .as_deref()
                        .is_some_and(|p| p.iter().any(|imp| Arc::as_ptr(imp).addr() == ptr)));
            if !in_pending {
                let (bytes, planes) = entry.imported.logical_plane_bytes();
                out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
                out.used_bytes = out.used_bytes.saturating_add(bytes);
                if entry.direct && entry.last_direct_gen < frame_gen {
                    out.evictable_bytes = out.evictable_bytes.saturating_add(bytes);
                } else {
                    out.pinned_bytes = out.pinned_bytes.saturating_add(bytes);
                }
                out.allocations = out.allocations.saturating_add(planes);
            }
        }
        drop(pending);
        #[cfg(target_os = "windows")]
        if let Some(win) = &self.windows {
            let (bytes, slots) = win.idle_pool_residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(bytes);
            out.allocations = out.allocations.saturating_add(slots);
        }
        #[cfg(target_os = "linux")]
        if let Some(linux) = &self.linux {
            let (bytes, slots) = linux.idle_pool_residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(bytes);
            out.allocations = out.allocations.saturating_add(slots);
        }
        #[cfg(target_os = "android")]
        if let Some(ahb) = &self.android {
            let (bytes, slots) = ahb.idle_pool_residency();
            out.allocated_bytes = out.allocated_bytes.saturating_add(bytes);
            out.evictable_bytes = out.evictable_bytes.saturating_add(bytes);
            out.allocations = out.allocations.saturating_add(slots);
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.len()
    }
}
