//! Queue-family ownership transfer, cache barrier planning, and bounded direct-sample import ring
//! for imported Vulkan external memory (Linux dmabufs and Android `AHardwareBuffer`s).
//!
//! Pure data and selection logic shared by `linux`, `android`, and cross-platform unit tests so
//! barrier parameters, fallback behaviour when `VK_EXT_queue_family_foreign` is unavailable,
//! per-batch image deduplication, and bounded lease-tracked direct-sample caching are verified on
//! every host OS.

use std::sync::{Arc, Weak};

/// Matches `VK_QUEUE_FAMILY_EXTERNAL` (`~1u32` = `0xFFFF_FFFE`).
pub(crate) const VK_QUEUE_FAMILY_EXTERNAL: u32 = !1;
/// Matches `VK_QUEUE_FAMILY_FOREIGN_EXT` (`~2u32` = `0xFFFF_FFFD`).
pub(crate) const VK_QUEUE_FAMILY_FOREIGN_EXT: u32 = !2;

/// Which external queue family owns an imported external image while the external producer writes
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExternalQueueFamily {
    /// `VK_EXT_queue_family_foreign` is enabled on the Vulkan device (`VK_QUEUE_FAMILY_FOREIGN_EXT`).
    Foreign,
    /// Fallback when `VK_EXT_queue_family_foreign` is not enabled (`VK_QUEUE_FAMILY_EXTERNAL` +
    /// global memory barrier to force GPU cache invalidation and flushes).
    ExternalFallback,
}

impl ExternalQueueFamily {
    /// Picks `Foreign` when `VK_EXT_queue_family_foreign` is enabled on the device, otherwise
    /// `ExternalFallback`.
    pub(crate) const fn from_extension_support(has_queue_family_foreign: bool) -> Self {
        if has_queue_family_foreign {
            Self::Foreign
        } else {
            Self::ExternalFallback
        }
    }

    /// Raw Vulkan queue-family sentinel (`VK_QUEUE_FAMILY_FOREIGN_EXT` or
    /// `VK_QUEUE_FAMILY_EXTERNAL`).
    pub(crate) const fn raw(self) -> u32 {
        match self {
            Self::Foreign => VK_QUEUE_FAMILY_FOREIGN_EXT,
            Self::ExternalFallback => VK_QUEUE_FAMILY_EXTERNAL,
        }
    }
}

/// Direction of an external image ownership transfer around Rune's GPU read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferPhase {
    /// Before reading: acquire from the external producer into Rune's queue family and transition
    /// out of `GENERAL`.
    Acquire,
    /// After reading: release back to the external producer and transition back to `GENERAL`
    /// before the release callback lets the producer overwrite the buffer.
    Release,
}

/// How Rune reads an imported external image between the acquire and release barriers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadTarget {
    /// `vkCmdCopyImage` source (`VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL`).
    TransferSrc,
    /// `VkSamplerYcbcrConversion` fragment blit source (`VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`).
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    ShaderRead,
    /// Zero-copy direct-sampled texture read by any shader stage (fragment, vertex, or compute)
    /// inside Rune's main render pass or a custom compositor
    /// (`VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`).
    DirectSample,
}

/// Abstract image layout used by external-image acquire/release barriers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ImageLayout {
    General,
    TransferSrcOptimal,
    ShaderReadOnlyOptimal,
}

/// Pipeline stage mask (subset needed for external-image transfer, blit, and direct-sample
/// barriers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PipelineStage {
    TopOfPipe,
    Transfer,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    FragmentShader,
    BottomOfPipe,
    AllCommands,
}

/// Memory access mask (subset needed for external-image transfer, blit, and direct-sample
/// barriers).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AccessMask {
    None,
    TransferRead,
    ShaderRead,
    MemoryWrite,
    MemoryReadWrite,
}

/// Global `VkMemoryBarrier` emitted alongside image barriers in the `ExternalFallback` path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MemoryBarrierSpec {
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
}

/// Complete specification for a single `vkCmdPipelineBarrier` call acquiring or releasing a
/// batch of imported external images.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BarrierSpec {
    pub(crate) src_stage: PipelineStage,
    pub(crate) dst_stage: PipelineStage,
    pub(crate) src_access: AccessMask,
    pub(crate) dst_access: AccessMask,
    pub(crate) old_layout: ImageLayout,
    pub(crate) new_layout: ImageLayout,
    pub(crate) src_queue_family: u32,
    pub(crate) dst_queue_family: u32,
    pub(crate) memory_barrier: Option<MemoryBarrierSpec>,
}

impl BarrierSpec {
    /// Computes the Vulkan barrier parameters for acquiring or releasing imported external images
    /// on `queue_family_index` for `target`.
    pub(crate) const fn plan_for(
        phase: TransferPhase,
        target: ReadTarget,
        external: ExternalQueueFamily,
        queue_family_index: u32,
    ) -> Self {
        let external_raw = external.raw();
        let (read_layout, read_stage, read_access) = match target {
            ReadTarget::TransferSrc => {
                (ImageLayout::TransferSrcOptimal, PipelineStage::Transfer, AccessMask::TransferRead)
            }
            ReadTarget::ShaderRead => (
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::FragmentShader,
                AccessMask::ShaderRead,
            ),
            ReadTarget::DirectSample => (
                ImageLayout::ShaderReadOnlyOptimal,
                PipelineStage::AllCommands,
                AccessMask::ShaderRead,
            ),
        };
        let is_foreign = matches!(external, ExternalQueueFamily::Foreign);
        match phase {
            TransferPhase::Acquire => Self {
                src_stage: if is_foreign {
                    PipelineStage::TopOfPipe
                } else {
                    PipelineStage::AllCommands
                },
                dst_stage: read_stage,
                src_access: AccessMask::None,
                dst_access: read_access,
                old_layout: ImageLayout::General,
                new_layout: read_layout,
                src_queue_family: external_raw,
                dst_queue_family: queue_family_index,
                memory_barrier: if is_foreign {
                    None
                } else {
                    Some(MemoryBarrierSpec {
                        src_access: AccessMask::MemoryWrite,
                        dst_access: read_access,
                    })
                },
            },
            TransferPhase::Release => Self {
                src_stage: read_stage,
                dst_stage: if is_foreign {
                    PipelineStage::BottomOfPipe
                } else {
                    PipelineStage::AllCommands
                },
                src_access: read_access,
                dst_access: AccessMask::None,
                old_layout: read_layout,
                new_layout: ImageLayout::General,
                src_queue_family: queue_family_index,
                dst_queue_family: external_raw,
                memory_barrier: if is_foreign {
                    None
                } else {
                    Some(MemoryBarrierSpec {
                        src_access: read_access,
                        dst_access: AccessMask::MemoryReadWrite,
                    })
                },
            },
        }
    }

    /// Shorthand for `ReadTarget::TransferSrc` copy-path barriers.
    #[cfg(test)]
    pub(crate) const fn plan(
        phase: TransferPhase,
        external: ExternalQueueFamily,
        queue_family_index: u32,
    ) -> Self {
        Self::plan_for(phase, ReadTarget::TransferSrc, external, queue_family_index)
    }
}

/// Deduplicates image handles in a batch into `out` while preserving first-seen order so the same
/// `VkImage` is never transitioned twice in one acquire or release `vkCmdPipelineBarrier`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(crate) fn dedup_handles_into<T: Copy + Eq>(handles: &[T], out: &mut Vec<T>) {
    out.clear();
    out.reserve(handles.len());
    for &handle in handles {
        if !out.contains(&handle) {
            out.push(handle);
        }
    }
}

/// Deduplicates image handles in a batch while preserving first-seen order so the same `VkImage`
/// is never transitioned twice in one acquire or release `vkCmdPipelineBarrier`.
#[cfg(test)]
pub(crate) fn dedup_handles<T: Copy + Eq>(handles: &[T]) -> Vec<T> {
    let mut unique = Vec::with_capacity(handles.len());
    dedup_handles_into(handles, &mut unique);
    unique
}

/// Outcome of probing an [`ExternalSlotRing`] for an existing cached external-memory import.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CacheLookup<T> {
    /// Found an idle cached entry matching key and predicate; promoted to MRU and leased.
    Hit { value: T, lease: Arc<()> },
    /// Found a matching entry that is still leased by an active/in-flight frame.
    /// Caller must perform an uncached one-shot import to avoid concurrent ownership/layout races.
    InUse,
    /// No matching entry exists; caller may import and cache via the ring's insert method.
    Miss,
}

struct SlotEntry<K, V> {
    key: K,
    bytes: u64,
    value: V,
    in_use: Weak<()>,
}

/// Bounded LRU cache of imported Vulkan external-memory handles with entry-count and byte budgets
/// plus active-frame `Weak<()>` lease protection so in-flight slots are never concurrently reused
/// or evicted from under an active GPU submission.
pub(crate) struct ExternalSlotRing<K, V> {
    max_entries: usize,
    max_bytes: u64,
    entries: Vec<SlotEntry<K, V>>,
}

impl<K, V: Clone> ExternalSlotRing<K, V> {
    pub(crate) fn with_budget(max_entries: usize, max_bytes: u64) -> Self {
        Self { max_entries: max_entries.max(1), max_bytes, entries: Vec::new() }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Drops entries whose key fails `keep_key` and that have no active lease. Returns `true` when
    /// at least one entry was removed.
    #[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
    pub(crate) fn retain_live(&mut self, mut keep_key: impl FnMut(&K) -> bool) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| keep_key(&e.key) || e.in_use.strong_count() > 0);
        self.entries.len() < before
    }

    fn total_bytes(&self) -> u64 {
        self.entries.iter().fold(0u64, |acc, e| acc.saturating_add(e.bytes))
    }

    /// Probes the ring for an entry whose key matches `matches_key` and whose value satisfies
    /// `predicate`. Promotes an idle hit to MRU and returns a fresh lease; evicts an idle entry
    /// that fails `predicate` and returns [`CacheLookup::Miss`]; returns [`CacheLookup::InUse`] if
    /// the matching entry is currently leased.
    pub(crate) fn lookup_by(
        &mut self,
        mut matches_key: impl FnMut(&K) -> bool,
        predicate: impl FnOnce(&V) -> bool,
    ) -> CacheLookup<V> {
        let Some(idx) = self.entries.iter().position(|e| matches_key(&e.key)) else {
            return CacheLookup::Miss;
        };
        if self.entries[idx].in_use.strong_count() > 0 {
            return CacheLookup::InUse;
        }
        let mut entry = self.entries.remove(idx);
        if !predicate(&entry.value) {
            return CacheLookup::Miss;
        }
        let lease = Arc::new(());
        entry.in_use = Arc::downgrade(&lease);
        let value = entry.value.clone();
        self.entries.push(entry);
        CacheLookup::Hit { value, lease }
    }

    /// Inserts `(key, bytes, value)` as MRU and returns its lease, evicting oldest idle entries as
    /// needed to stay within `max_entries` and `max_bytes`. Always allows caching a single entry
    /// when the ring is empty; returns `None` without inserting or evicting any in-use entry if
    /// all slots needed for headroom are currently leased.
    pub(crate) fn insert_with_bytes(&mut self, key: K, bytes: u64, value: V) -> Option<Arc<()>> {
        while self.entries.len() >= self.max_entries
            || (!self.entries.is_empty() && self.total_bytes().saturating_add(bytes) > self.max_bytes)
        {
            let idle_idx = self.entries.iter().position(|e| e.in_use.strong_count() == 0)?;
            self.entries.remove(idle_idx);
        }
        let lease = Arc::new(());
        self.entries.push(SlotEntry { key, bytes, value, in_use: Arc::downgrade(&lease) });
        Some(lease)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(crate) fn total_bytes_for_test(&self) -> u64 {
        self.total_bytes()
    }
}

/// Bounded LRU cache of direct-sampled Linux dmabuf imports keyed by weak `Arc<K>` identity with
/// entry-count and byte budgets plus active-frame lease protection.
///
/// Holding only a [`Weak<K>`] avoids reference cycles with producer buffers: once a producer drops
/// its `Arc<K>` and no frame lease remains, [`Self::purge_dead`] drops the cached GPU texture so
/// its Vulkan `DropCallback` frees the imported `VkImage`/`VkDeviceMemory` promptly.
#[cfg(any(target_os = "linux", test))]
pub(crate) type DmabufSlotRing<K, V> = ExternalSlotRing<Weak<K>, V>;

#[cfg(any(target_os = "linux", test))]
impl<K, V: Clone> ExternalSlotRing<Weak<K>, V> {
    pub(crate) fn new(max_entries: usize, max_bytes: u64) -> Self {
        Self::with_budget(max_entries, max_bytes)
    }

    /// Drops entries whose producer `Arc<K>` has been dropped and that have no active lease.
    /// Returns `true` when at least one entry was removed.
    pub(crate) fn purge_dead(&mut self) -> bool {
        self.retain_live(|live| live.strong_count() > 0)
    }

    /// Probes the ring for `key`. Promotes an idle hit to MRU and returns a fresh lease; returns
    /// [`CacheLookup::InUse`] if `key` is already leased by an active frame.
    pub(crate) fn lookup(&mut self, key: &Arc<K>) -> CacheLookup<V> {
        self.purge_dead();
        let ptr = Arc::as_ptr(key);
        self.lookup_by(|live| std::ptr::eq(live.as_ptr(), ptr), |_| true)
    }

    /// Inserts `(key, bytes, value)` as MRU and returns its lease, evicting oldest idle entries as
    /// needed to stay within `max_entries` and `max_bytes`.
    pub(crate) fn insert(&mut self, key: &Arc<K>, bytes: u64, value: V) -> Option<Arc<()>> {
        self.purge_dead();
        self.insert_with_bytes(Arc::downgrade(key), bytes, value)
    }
}
