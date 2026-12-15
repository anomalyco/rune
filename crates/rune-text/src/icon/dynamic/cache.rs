#![forbid(unsafe_code)]
//! Strictly bounded, generation-fenced LRU cache for runtime [`super::OwnedIcon`]s with
//! `shrink_to` hysteresis and `procwatch::Gauge::heap` residency accounting.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::HashMap as FxHashMap;
use rune_image::{SvgDiagnostic, SvgLimits};

use super::OwnedIcon;

pub(super) static DYNAMIC_ICONS_GAUGE: procwatch::Gauge =
    procwatch::Gauge::heap("rune.text.dynamic_icons");
/// Process-wide strictly monotonic generation counter so IDs minted by one `DynamicIconCache`
/// can never alias a slot in another cache (for example, across windows).
static NEXT_CACHE_GEN: AtomicU64 = AtomicU64::new(1);

/// Generation-fenced handle identifying an entry inside a [`DynamicIconCache`].
///
/// Any removal, LRU eviction, or cache clear advances the cache's strictly monotonic generation
/// counter so stale handles always resolve to `None`, even after slot reuse or table shrinking.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DynamicIconId {
    slot: u32,
    generation: NonZeroU64,
}

impl DynamicIconId {
    /// Zero-based slot index within the owning cache.
    #[inline]
    pub const fn slot(self) -> u32 {
        self.slot
    }

    /// Strictly monotonic non-zero generation assigned when the entry was inserted.
    #[inline]
    pub const fn generation(self) -> u64 {
        self.generation.get()
    }
}

/// Entry-count, byte-budget, and shrink hysteresis caps for [`DynamicIconCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DynamicIconLimits {
    /// Maximum live entries retained before LRU eviction.
    pub max_entries: usize,
    /// Maximum total [`OwnedIcon::approx_bytes`] retained before LRU eviction.
    pub max_bytes: usize,
    /// Minimum backing table capacity preserved during hysteresis shrinking (`trim`).
    pub shrink_min_capacity: usize,
}

impl DynamicIconLimits {
    pub const DEFAULT_MAX_ENTRIES: usize = 512;
    pub const DEFAULT_MAX_BYTES: usize = 4 * 1024 * 1024;
    pub const DEFAULT_SHRINK_MIN_CAPACITY: usize = 32;

    pub const DEFAULT: Self = Self {
        max_entries: Self::DEFAULT_MAX_ENTRIES,
        max_bytes: Self::DEFAULT_MAX_BYTES,
        shrink_min_capacity: Self::DEFAULT_SHRINK_MIN_CAPACITY,
    };
}

impl Default for DynamicIconLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Failure returned when registering an icon in [`DynamicIconCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DynamicIconError {
    /// Raw SVG failed fail-closed restricted-icon admission.
    InvalidSvg(SvgDiagnostic),
    /// The single icon alone exceeds `DynamicIconLimits::max_bytes`.
    ExceedsByteBudget { bytes: usize, max_bytes: usize },
    /// `DynamicIconLimits::max_entries` is zero.
    ZeroCapacity,
}

impl From<SvgDiagnostic> for DynamicIconError {
    fn from(err: SvgDiagnostic) -> Self {
        Self::InvalidSvg(err)
    }
}

impl fmt::Display for DynamicIconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSvg(diag) => write!(f, "invalid icon SVG: {diag}"),
            Self::ExceedsByteBudget { bytes, max_bytes } => {
                write!(
                    f,
                    "dynamic icon size {bytes} bytes exceeds cache budget {max_bytes} bytes"
                )
            }
            Self::ZeroCapacity => f.write_str("dynamic icon cache capacity is zero"),
        }
    }
}

impl std::error::Error for DynamicIconError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSvg(diag) => Some(diag),
            Self::ExceedsByteBudget { .. } | Self::ZeroCapacity => None,
        }
    }
}

struct CacheEntry {
    generation: NonZeroU64,
    icon: OwnedIcon,
    bytes: usize,
    prev: Option<u32>,
    next: Option<u32>,
}

/// Explicit per-slot residency state inside [`DynamicIconCache`].
enum SlotState {
    Vacant { next_free: Option<u32> },
    Occupied(CacheEntry),
}

/// Strictly bounded, generation-fenced, content-deduplicated LRU cache for runtime [`OwnedIcon`]s.
///
/// Tracks total live heap residency via the `rune.text.dynamic_icons` `procwatch::Gauge::heap`
/// lease (released automatically on drop), evicts least-recently-used entries in O(1) when entry
/// or byte ceilings are reached, and applies `shrink_to` hysteresis in [`Self::trim`].
pub struct DynamicIconCache {
    limits: DynamicIconLimits,
    slots: Vec<SlotState>,
    free_head: Option<u32>,
    lru_head: Option<u32>,
    lru_tail: Option<u32>,
    by_content: FxHashMap<u64, Vec<u32>>,
    live: usize,
    bytes: usize,
    evictions: u64,
    lease: procwatch::Lease,
}

impl Default for DynamicIconCache {
    fn default() -> Self {
        Self::new(DynamicIconLimits::DEFAULT)
    }
}

impl DynamicIconCache {
    /// Creates an empty cache governed by `limits`.
    pub fn new(limits: DynamicIconLimits) -> Self {
        Self {
            limits,
            slots: Vec::new(),
            free_head: None,
            lru_head: None,
            lru_tail: None,
            by_content: FxHashMap::default(),
            live: 0,
            bytes: 0,
            evictions: 0,
            lease: procwatch::Lease::empty(&DYNAMIC_ICONS_GAUGE),
        }
    }

    /// Configured entry, byte, and hysteresis limits.
    #[inline]
    pub const fn limits(&self) -> DynamicIconLimits {
        self.limits
    }

    /// Number of currently resident dynamic icons.
    #[inline]
    pub const fn len(&self) -> usize {
        self.live
    }

    /// Whether the cache currently holds no resident icons.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Total [`OwnedIcon::approx_bytes`] currently resident in the cache.
    #[inline]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    /// Cumulative number of LRU evictions performed by this cache.
    #[inline]
    pub const fn evictions(&self) -> u64 {
        self.evictions
    }

    /// Current backing capacity of the slot table (for observing `trim` hysteresis).
    #[inline]
    pub fn slot_capacity(&self) -> usize {
        self.slots.capacity()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    /// Validates `raw_svg` through [`rune_image::admit_icon_svg`] and inserts (or deduplicates) the icon.
    pub fn register_svg(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.register_svg_with_limits(name, raw_svg, &SvgLimits::DEFAULT_ICON)
    }

    /// Validates `raw_svg` through [`rune_image::sanitize_svg`] against `svg_limits` and inserts (or
    /// deduplicates) the icon.
    pub fn register_svg_with_limits(
        &mut self,
        name: impl Into<Arc<str>>,
        raw_svg: &str,
        svg_limits: &SvgLimits,
    ) -> Result<DynamicIconId, DynamicIconError> {
        let icon = OwnedIcon::from_restricted_svg_with_limits(name, raw_svg, svg_limits)?;
        self.register_owned(icon)
    }

    /// Inserts (or deduplicates) an icon built from trusted host-generated parts.
    pub fn register_parts(
        &mut self,
        name: impl Into<Arc<str>>,
        view: f32,
        body: impl Into<Arc<str>>,
    ) -> Result<DynamicIconId, DynamicIconError> {
        self.register_owned(OwnedIcon::from_parts(name, view, body))
    }

    /// Inserts (or deduplicates) an [`OwnedIcon`], evicting least-recently-used entries in O(1) to
    /// satisfy both `max_entries` and `max_bytes`.
    pub fn register_owned(&mut self, icon: OwnedIcon) -> Result<DynamicIconId, DynamicIconError> {
        self.register_owned_with_evict(icon, &mut |_| {})
    }

    pub(crate) fn register_owned_with_evict(
        &mut self,
        icon: OwnedIcon,
        on_evict: &mut impl FnMut(u64),
    ) -> Result<DynamicIconId, DynamicIconError> {
        if self.limits.max_entries == 0 {
            return Err(DynamicIconError::ZeroCapacity);
        }
        let bytes = icon.approx_bytes();
        if bytes > self.limits.max_bytes {
            return Err(DynamicIconError::ExceedsByteBudget {
                bytes,
                max_bytes: self.limits.max_bytes,
            });
        }
        let hash = icon.content_hash();
        if let Some(bucket) = self.by_content.get(&hash) {
            for &slot_idx in bucket {
                if let Some(SlotState::Occupied(entry)) = self.slots.get(slot_idx as usize)
                    && entry.icon.same_content(&icon)
                {
                    let generation = entry.generation;
                    self.lru_touch(slot_idx);
                    return Ok(DynamicIconId {
                        slot: slot_idx,
                        generation,
                    });
                }
            }
        }
        while self.live >= self.limits.max_entries
            || self.bytes.saturating_add(bytes) > self.limits.max_bytes
        {
            let Some(victim) = self.lru_tail else {
                break;
            };
            if let Some(removed) = self.remove_slot_inner(victim) {
                self.evictions = self.evictions.saturating_add(1);
                on_evict(removed.id());
            }
        }
        let generation = Self::alloc_generation();
        let entry = CacheEntry {
            generation,
            icon,
            bytes,
            prev: None,
            next: None,
        };
        let slot_idx = if let Some(free) = self.free_head {
            let next_free = match self.slots.get(free as usize) {
                Some(SlotState::Vacant { next_free }) => *next_free,
                _ => None,
            };
            self.free_head = next_free;
            self.slots[free as usize] = SlotState::Occupied(entry);
            free
        } else {
            let Ok(idx) = u32::try_from(self.slots.len()) else {
                return Err(DynamicIconError::ZeroCapacity);
            };
            self.slots.push(SlotState::Occupied(entry));
            idx
        };
        self.lru_push_front(slot_idx);
        self.by_content.entry(hash).or_default().push(slot_idx);
        self.live += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        self.sync_gauge();
        Ok(DynamicIconId {
            slot: slot_idx,
            generation,
        })
    }

    /// Resolves `id`, promoting the entry to most-recently-used and returning a cloned
    /// [`OwnedIcon`] that remains valid even if the cache later evicts the slot.
    pub fn get(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        let icon = match self.slots.get(id.slot as usize) {
            Some(SlotState::Occupied(entry)) if entry.generation == id.generation => {
                entry.icon.clone()
            }
            _ => return None,
        };
        self.lru_touch(id.slot);
        Some(icon)
    }

    /// Resolves `id` without modifying LRU order or cloning the underlying `Arc`.
    #[inline]
    pub fn peek(&self, id: DynamicIconId) -> Option<&OwnedIcon> {
        match self.slots.get(id.slot as usize) {
            Some(SlotState::Occupied(entry)) if entry.generation == id.generation => {
                Some(&entry.icon)
            }
            _ => None,
        }
    }

    /// Returns `true` when `id` matches a live entry and generation.
    #[inline]
    pub fn contains(&self, id: DynamicIconId) -> bool {
        self.peek(id).is_some()
    }

    /// Removes `id` when its generation matches, invalidating future lookups while returning the
    /// [`OwnedIcon`] so existing mounted views continue rendering cleanly.
    pub fn remove(&mut self, id: DynamicIconId) -> Option<OwnedIcon> {
        if !self.contains(id) {
            return None;
        }
        let removed = self.remove_slot_inner(id.slot);
        self.sync_gauge();
        removed
    }

    /// Keeps only entries for which `keep(id, icon)` returns `true`, removing all others and
    /// updating byte accounting and the `procwatch` gauge.
    pub fn retain(&mut self, keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool) {
        self.retain_with_evict(keep, &mut |_| {});
    }

    pub(crate) fn retain_with_evict(
        &mut self,
        mut keep: impl FnMut(DynamicIconId, &OwnedIcon) -> bool,
        on_evict: &mut impl FnMut(u64),
    ) {
        let mut removed_any = false;
        for idx in 0..self.slots.len() {
            let drop_it = match &self.slots[idx] {
                SlotState::Occupied(entry) => {
                    let id = DynamicIconId {
                        slot: idx as u32,
                        generation: entry.generation,
                    };
                    !keep(id, &entry.icon)
                }
                SlotState::Vacant { .. } => false,
            };
            if drop_it && let Some(removed) = self.remove_slot_inner(idx as u32) {
                on_evict(removed.id());
                removed_any = true;
            }
        }
        if removed_any {
            self.sync_gauge();
        }
    }

    /// Updates cache limits, immediately evicting least-recently-used entries until resident counts
    /// and bytes fit within `limits`, then trims excess capacity with hysteresis.
    pub fn set_limits(&mut self, limits: DynamicIconLimits) {
        self.set_limits_with_evict(limits, &mut |_| {});
    }

    pub(crate) fn set_limits_with_evict(
        &mut self,
        limits: DynamicIconLimits,
        on_evict: &mut impl FnMut(u64),
    ) {
        self.limits = limits;
        while self.live > self.limits.max_entries || self.bytes > self.limits.max_bytes {
            let Some(victim) = self.lru_tail else {
                break;
            };
            if let Some(removed) = self.remove_slot_inner(victim) {
                self.evictions = self.evictions.saturating_add(1);
                on_evict(removed.id());
            }
        }
        self.trim();
    }

    /// Removes every entry while keeping the monotonic generation counter advancing so all
    /// previously issued [`DynamicIconId`]s remain permanently invalid.
    pub fn clear(&mut self) {
        self.clear_with_evict(&mut |_| {});
    }

    pub(crate) fn clear_with_evict(&mut self, on_evict: &mut impl FnMut(u64)) {
        for slot in self.slots.drain(..) {
            if let SlotState::Occupied(entry) = slot {
                on_evict(entry.icon.id());
            }
        }
        self.free_head = None;
        self.lru_head = None;
        self.lru_tail = None;
        self.by_content.clear();
        self.live = 0;
        self.bytes = 0;
        self.trim();
    }

    /// Truncates trailing vacant slots (rebuilding the freelist cleanly) and applies `shrink_to`
    /// hysteresis to backing buffers, keeping the monotonic generation counter intact.
    pub fn trim(&mut self) {
        let before = self.slots.len();
        while matches!(self.slots.last(), Some(SlotState::Vacant { .. })) {
            self.slots.pop();
        }
        if self.slots.len() != before {
            let mut head = None;
            for idx in (0..self.slots.len()).rev() {
                if let SlotState::Vacant { next_free } = &mut self.slots[idx] {
                    *next_free = head;
                    head = Some(idx as u32);
                }
            }
            self.free_head = head;
        }
        let min_cap = self.limits.shrink_min_capacity;
        let slot_target = self.slots.len().saturating_mul(2).max(min_cap);
        if self.slots.capacity() > slot_target {
            self.slots.shrink_to(slot_target);
        }
        let map_target = self.by_content.len().saturating_mul(2).max(min_cap);
        if self.by_content.capacity() > crate::hash_usable_cap(map_target) {
            self.by_content.shrink_to(map_target);
        }
        self.sync_gauge();
    }

    fn alloc_generation() -> NonZeroU64 {
        loop {
            let g = NEXT_CACHE_GEN.fetch_add(1, Ordering::Relaxed);
            if let Some(nz) = NonZeroU64::new(g) {
                return nz;
            }
        }
    }

    fn remove_slot_inner(&mut self, idx: u32) -> Option<OwnedIcon> {
        if !matches!(self.slots.get(idx as usize), Some(SlotState::Occupied(_))) {
            return None;
        }
        self.lru_unlink(idx);
        let prev = std::mem::replace(
            &mut self.slots[idx as usize],
            SlotState::Vacant {
                next_free: self.free_head,
            },
        );
        self.free_head = Some(idx);
        let SlotState::Occupied(entry) = prev else {
            return None;
        };
        let hash = entry.icon.content_hash();
        let mut remove_bucket = false;
        if let Some(bucket) = self.by_content.get_mut(&hash) {
            if let Some(pos) = bucket.iter().position(|&s| s == idx) {
                bucket.swap_remove(pos);
            }
            remove_bucket = bucket.is_empty();
        }
        if remove_bucket {
            self.by_content.remove(&hash);
        }
        self.live = self.live.saturating_sub(1);
        self.bytes = self.bytes.saturating_sub(entry.bytes);
        Some(entry.icon)
    }

    fn lru_push_front(&mut self, idx: u32) {
        let old_head = self.lru_head;
        if let Some(SlotState::Occupied(entry)) = self.slots.get_mut(idx as usize) {
            entry.prev = None;
            entry.next = old_head;
        }
        if let Some(h) = old_head {
            if let Some(SlotState::Occupied(head_entry)) = self.slots.get_mut(h as usize) {
                head_entry.prev = Some(idx);
            }
        } else {
            self.lru_tail = Some(idx);
        }
        self.lru_head = Some(idx);
    }

    fn lru_unlink(&mut self, idx: u32) {
        let (prev, next) = match self.slots.get_mut(idx as usize) {
            Some(SlotState::Occupied(entry)) => (entry.prev.take(), entry.next.take()),
            _ => return,
        };
        if let Some(p) = prev {
            if let Some(SlotState::Occupied(prev_entry)) = self.slots.get_mut(p as usize) {
                prev_entry.next = next;
            }
        } else {
            self.lru_head = next;
        }
        if let Some(n) = next {
            if let Some(SlotState::Occupied(next_entry)) = self.slots.get_mut(n as usize) {
                next_entry.prev = prev;
            }
        } else {
            self.lru_tail = prev;
        }
    }

    fn lru_touch(&mut self, idx: u32) {
        if self.lru_head == Some(idx) {
            return;
        }
        self.lru_unlink(idx);
        self.lru_push_front(idx);
    }

    fn sync_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let slots_heap = self
            .slots
            .capacity()
            .saturating_mul(std::mem::size_of::<SlotState>());
        let buckets_heap: usize = self
            .by_content
            .values()
            .map(|v| v.capacity().saturating_mul(std::mem::size_of::<u32>()))
            .sum();
        let map_heap = self
            .by_content
            .capacity()
            .saturating_mul(std::mem::size_of::<(u64, Vec<u32>)>());
        self.lease.set(
            self.bytes
                .saturating_add(slots_heap)
                .saturating_add(buckets_heap)
                .saturating_add(map_heap),
        );
    }
}
