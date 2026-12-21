//! Cached active non-emoji `FamilyId` slices for fallback coverage checks, owned directly by
//! [`super::FontState`].

use std::rc::Rc;

use rune_core::HashMap as FxHashMap;

use super::collection::FamilyId;

const MAX_NAMED_IDS: usize = 32;
const MAX_NNBSP_COV: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NnbspCovKey {
    pub stack_kind: u8,
    pub weight_bits: u32,
    pub italic: bool,
}

const EMPTY_NNBSP_KEY: NnbspCovKey = NnbspCovKey {
    stack_kind: 0,
    weight_bits: 0,
    italic: false,
};

#[inline]
fn hashbrown_map_bytes(cap: usize, entry_size: usize) -> usize {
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

#[inline]
fn id_slice_bytes(slice: Option<&[FamilyId]>) -> usize {
    slice.map_or(0, |s| {
        (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of_val(s))
    })
}

struct ActiveFamilyIdCacheInner {
    valid: bool,
    sans_key: String,
    mono_key: String,
    system_mono_key: Vec<String>,
    symbol_key: Vec<&'static str>,
    math_key: Vec<&'static str>,
    mono_scripts_key: Vec<&'static str>,
    alias_len: usize,
    invalidation_epoch: u64,
    shared_epoch: u64,
    font_files_len: usize,
    collection_identity: (u64, u64),
    collection_families: usize,
    full_faces_count: usize,
    emoji_key: Option<&'static str>,
    lazy_pua_key: (usize, u64),
    sans_ids: Option<Rc<[FamilyId]>>,
    mono_ids: Option<Rc<[FamilyId]>>,
    system_mono_ids: Option<Rc<[FamilyId]>>,
    named_ids: FxHashMap<Box<str>, Rc<[FamilyId]>>,
    nnbsp_cov_identity: (u64, u64),
    nnbsp_cov_len: u8,
    nnbsp_cov: [(NnbspCovKey, bool); MAX_NNBSP_COV],
    lease: procwatch::Lease,
}

impl Default for ActiveFamilyIdCacheInner {
    fn default() -> Self {
        Self {
            valid: false,
            sans_key: String::new(),
            mono_key: String::new(),
            system_mono_key: Vec::new(),
            symbol_key: Vec::new(),
            math_key: Vec::new(),
            mono_scripts_key: Vec::new(),
            alias_len: 0,
            invalidation_epoch: 0,
            shared_epoch: 0,
            font_files_len: 0,
            collection_identity: (0, 0),
            collection_families: 0,
            full_faces_count: 0,
            emoji_key: None,
            lazy_pua_key: (0, 0),
            sans_ids: None,
            mono_ids: None,
            system_mono_ids: None,
            named_ids: FxHashMap::default(),
            nnbsp_cov_identity: (0, 0),
            nnbsp_cov_len: 0,
            nnbsp_cov: [(EMPTY_NNBSP_KEY, false); MAX_NNBSP_COV],
            lease: procwatch::Lease::empty(&super::FONTS_GAUGE),
        }
    }
}

#[cold]
#[inline(never)]
fn alloc_inner() -> Box<ActiveFamilyIdCacheInner> {
    Box::default()
}

impl ActiveFamilyIdCacheInner {
    fn heap_bytes(&self) -> usize {
        let sys_mono_bytes = self
            .system_mono_key
            .capacity()
            .saturating_mul(std::mem::size_of::<String>())
            .saturating_add(
                self.system_mono_key
                    .iter()
                    .map(String::capacity)
                    .sum::<usize>(),
            );
        let static_keys = self
            .symbol_key
            .capacity()
            .saturating_add(self.math_key.capacity())
            .saturating_add(self.mono_scripts_key.capacity())
            .saturating_mul(std::mem::size_of::<&'static str>());
        let table = hashbrown_map_bytes(
            self.named_ids.capacity(),
            std::mem::size_of::<(Box<str>, Rc<[FamilyId]>)>(),
        );
        let entries: usize = self
            .named_ids
            .iter()
            .map(|(k, v)| k.len().saturating_add(id_slice_bytes(Some(v))))
            .sum();
        std::mem::size_of::<Self>()
            .saturating_add(self.sans_key.capacity())
            .saturating_add(self.mono_key.capacity())
            .saturating_add(sys_mono_bytes)
            .saturating_add(static_keys)
            .saturating_add(id_slice_bytes(self.sans_ids.as_deref()))
            .saturating_add(id_slice_bytes(self.mono_ids.as_deref()))
            .saturating_add(id_slice_bytes(self.system_mono_ids.as_deref()))
            .saturating_add(table)
            .saturating_add(entries)
    }

    #[inline]
    fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }
}

/// Cached active non-emoji `FamilyId` slices for `Family::Sans`, `Family::Mono`,
/// `Family::SystemMono`, and bounded `Family::Named` lists (`MAX_NAMED_IDS`).
///
/// Owned directly by [`FontState`] so `fonts::system_fonts::coverage` stays decoupled from
/// `layout::shape_styles`'s shaping-only `PlainAsciiPlanCache` and `ShapeScratch`.
/// Cold state is boxed lazily behind `Option<Box<_>>` so unpopulated instances pay `0 B` heap.
#[derive(Default)]
pub struct ActiveFamilyIdCache {
    inner: Option<Box<ActiveFamilyIdCacheInner>>,
    #[cfg(any(test, feature = "test-hooks"))]
    nnbsp_cov_hits: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    nnbsp_cov_misses: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    load_fallbacks_calls: u32,
}

impl ActiveFamilyIdCache {
    pub fn heap_bytes(&self) -> usize {
        self.inner
            .as_deref()
            .map_or(0, ActiveFamilyIdCacheInner::heap_bytes)
    }

    /// Drops cached slices and releases backing allocations (for idle teardown and `rest()`).
    pub fn clear(&mut self) {
        self.inner = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sync(
        &mut self,
        sans: &str,
        mono: &str,
        system_mono: &[String],
        symbols: &[&'static str],
        math: &[&'static str],
        mono_scripts: &[&'static str],
        alias_len: usize,
        invalidation_epoch: u64,
        shared_epoch: u64,
        font_files_len: usize,
        collection_identity: (u64, u64),
        collection_families: usize,
        full_faces_count: usize,
        emoji: Option<&'static str>,
        lazy_pua_key: (usize, u64),
    ) {
        if let Some(inner) = self.inner.as_deref()
            && inner.valid
            && inner.alias_len == alias_len
            && inner.invalidation_epoch == invalidation_epoch
            && inner.shared_epoch == shared_epoch
            && inner.font_files_len == font_files_len
            && inner.collection_identity == collection_identity
            && inner.collection_families == collection_families
            && inner.full_faces_count == full_faces_count
            && inner.emoji_key == emoji
            && inner.lazy_pua_key == lazy_pua_key
            && inner.sans_key == sans
            && inner.mono_key == mono
            && inner.symbol_key.as_slice() == symbols
            && inner.math_key.as_slice() == math
            && inner.mono_scripts_key.as_slice() == mono_scripts
            && inner.system_mono_key.as_slice() == system_mono
        {
            return;
        }
        let inner = self.inner.get_or_insert_with(alloc_inner);
        inner.valid = true;
        inner.sans_key.clear();
        inner.sans_key.push_str(sans);
        inner.mono_key.clear();
        inner.mono_key.push_str(mono);
        inner.system_mono_key.clear();
        inner.system_mono_key.extend_from_slice(system_mono);
        inner.symbol_key.clear();
        inner.symbol_key.extend_from_slice(symbols);
        inner.math_key.clear();
        inner.math_key.extend_from_slice(math);
        inner.mono_scripts_key.clear();
        inner.mono_scripts_key.extend_from_slice(mono_scripts);
        inner.alias_len = alias_len;
        inner.invalidation_epoch = invalidation_epoch;
        inner.shared_epoch = shared_epoch;
        inner.font_files_len = font_files_len;
        inner.collection_identity = collection_identity;
        inner.collection_families = collection_families;
        inner.full_faces_count = full_faces_count;
        inner.emoji_key = emoji;
        inner.lazy_pua_key = lazy_pua_key;
        inner.sans_ids = None;
        inner.mono_ids = None;
        inner.system_mono_ids = None;
        inner.named_ids.clear();
        inner.nnbsp_cov_identity = (0, 0);
        inner.nnbsp_cov_len = 0;
        inner.sync_gauge();
    }

    #[inline]
    pub fn sans_ids(&self) -> Option<Rc<[FamilyId]>> {
        self.inner
            .as_deref()
            .and_then(|inner| inner.sans_ids.as_ref().map(Rc::clone))
    }
    #[inline]
    pub fn set_sans_ids(&mut self, ids: Rc<[FamilyId]>) {
        let inner = self.inner.get_or_insert_with(alloc_inner);
        inner.sans_ids = Some(ids);
        inner.sync_gauge();
    }
    #[inline]
    pub fn mono_ids(&self) -> Option<Rc<[FamilyId]>> {
        self.inner
            .as_deref()
            .and_then(|inner| inner.mono_ids.as_ref().map(Rc::clone))
    }
    #[inline]
    pub fn set_mono_ids(&mut self, ids: Rc<[FamilyId]>) {
        let inner = self.inner.get_or_insert_with(alloc_inner);
        inner.mono_ids = Some(ids);
        inner.sync_gauge();
    }
    #[inline]
    pub fn system_mono_ids(&self) -> Option<Rc<[FamilyId]>> {
        self.inner
            .as_deref()
            .and_then(|inner| inner.system_mono_ids.as_ref().map(Rc::clone))
    }
    #[inline]
    pub fn set_system_mono_ids(&mut self, ids: Rc<[FamilyId]>) {
        let inner = self.inner.get_or_insert_with(alloc_inner);
        inner.system_mono_ids = Some(ids);
        inner.sync_gauge();
    }
    #[inline]
    pub fn named_ids(&self, list: &str) -> Option<Rc<[FamilyId]>> {
        self.inner
            .as_deref()
            .and_then(|inner| inner.named_ids.get(list).map(Rc::clone))
    }
    #[inline]
    pub fn set_named_ids(&mut self, list: &str, ids: Rc<[FamilyId]>) {
        let inner = self.inner.get_or_insert_with(alloc_inner);
        if inner.named_ids.len() >= MAX_NAMED_IDS {
            inner.named_ids.clear();
        }
        inner.named_ids.insert(Box::from(list), ids);
        inner.sync_gauge();
    }
    #[inline]
    pub(crate) fn nnbsp_covered(&mut self, identity: (u64, u64), key: NnbspCovKey) -> Option<bool> {
        let inner = self.inner.as_deref_mut()?;
        if inner.nnbsp_cov_identity != identity {
            inner.nnbsp_cov_identity = identity;
            inner.nnbsp_cov_len = 0;
            return None;
        }
        for &(k, covered) in &inner.nnbsp_cov[..usize::from(inner.nnbsp_cov_len)] {
            if k == key {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.nnbsp_cov_hits = self.nnbsp_cov_hits.saturating_add(1);
                }
                return Some(covered);
            }
        }
        None
    }
    #[inline]
    pub(crate) fn set_nnbsp_covered(&mut self, identity: (u64, u64), key: NnbspCovKey, covered: bool) {
        #[cfg(any(test, feature = "test-hooks"))]
        {
            self.nnbsp_cov_misses = self.nnbsp_cov_misses.saturating_add(1);
        }
        let created = self.inner.is_none();
        let inner = self.inner.get_or_insert_with(alloc_inner);
        if inner.nnbsp_cov_identity != identity {
            inner.nnbsp_cov_identity = identity;
            inner.nnbsp_cov_len = 0;
        }
        let len = usize::from(inner.nnbsp_cov_len);
        if len >= MAX_NNBSP_COV {
            inner.nnbsp_cov[0] = (key, covered);
            inner.nnbsp_cov_len = 1;
        } else {
            inner.nnbsp_cov[len] = (key, covered);
            inner.nnbsp_cov_len = (len + 1) as u8;
        }
        if created {
            inner.sync_gauge();
        }
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub(crate) fn record_load_fallbacks_call(&mut self) {
        self.load_fallbacks_calls = self.load_fallbacks_calls.saturating_add(1);
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn nnbsp_cov_hits(&self) -> u32 {
        self.nnbsp_cov_hits
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn nnbsp_cov_misses(&self) -> u32 {
        self.nnbsp_cov_misses
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn load_fallbacks_calls(&self) -> u32 {
        self.load_fallbacks_calls
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn named_ids_len(&self) -> usize {
        self.inner.as_deref().map_or(0, |inner| inner.named_ids.len())
    }
    #[cfg(any(test, feature = "test-hooks"))]
    #[inline]
    pub fn gauge_bytes(&self) -> usize {
        self.inner.as_deref().map_or(0, |inner| inner.lease.bytes())
    }
}
