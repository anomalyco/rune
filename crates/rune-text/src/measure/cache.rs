//! Bounded thread-local scalar measurement cache for plain [`super::measure`],
//! [`super::content_widths`], and [`super::advance`] queries.
//!
//! Entries are keyed by a collision-verified hash of `(kind, text, style, max_width, options)`
//! and scoped to either a shared non-isolated `TextSystem`'s collection + mutation epoch +
//! shaping configuration (so sibling runtimes sharing default fonts reuse warm scalar results)
//! or an isolated / custom-measurer / fallback `TextSystem`'s `(instance_id, text_epoch)`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use rune_core::fx::{FxHashMap, FxHasher};
use rune_core::tok::{Family, OpticalSize, TextStyle};

use crate::layout::cache::{CacheLease, hashbrown_map_bytes};
use crate::layout::hash::KeyHasher;
use crate::{RichLayoutOptions, TextSystem};

const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 128 << 10;
const MAX_MAP_BYTES: usize = (MAX_BYTES * 5) / 8;
const SLOT_BYTES: usize = size_of::<(u64, MeasureEntry)>();

/// Largest logical `hashbrown` capacity whose bucket and control-byte overhead fits within
/// `MAX_MAP_BYTES`, leaving the remaining budget for `Box<str>` text payloads and `order`.
#[inline]
fn max_map_cap() -> usize {
    let mut cap = 0usize;
    let mut buckets = 16usize;
    while buckets <= MAX_ENTRIES.saturating_mul(2) {
        let usable = (buckets / 8) * 7;
        if hashbrown_map_bytes(usable, SLOT_BYTES) > MAX_MAP_BYTES {
            break;
        }
        cap = usable;
        buckets = buckets.saturating_mul(2);
    }
    cap
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MeasureKind {
    Measure,
    ContentWidths,
    Advance,
}

#[inline]
pub(crate) fn canon_f32_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum OpticalSizeKey {
    Auto,
    FontDefault,
    Fixed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct StyleKey {
    size_bits: u32,
    weight_bits: u32,
    family: Family,
    line_height_bits: u32,
    tracking_bits: u32,
    variations: &'static str,
    features: &'static str,
    optical_size: OpticalSizeKey,
    italic: bool,
}

impl From<TextStyle> for StyleKey {
    #[inline]
    fn from(style: TextStyle) -> Self {
        let TextStyle {
            size,
            weight,
            family,
            line_height,
            tracking,
            variations,
            features,
            optical_size,
            italic,
        } = style;
        Self {
            size_bits: canon_f32_bits(size),
            weight_bits: canon_f32_bits(weight),
            family,
            line_height_bits: canon_f32_bits(line_height),
            tracking_bits: canon_f32_bits(tracking),
            variations,
            features,
            optical_size: match optical_size {
                OpticalSize::Auto => OpticalSizeKey::Auto,
                OpticalSize::FontDefault => OpticalSizeKey::FontDefault,
                OpticalSize::Fixed(pt) => OpticalSizeKey::Fixed(canon_f32_bits(pt)),
            },
            italic,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MeasureKey {
    kind: MeasureKind,
    max_width_bits: Option<u32>,
    options_bits: u32,
    language: Option<crate::Language>,
    style: StyleKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MeasureScope {
    Shared {
        shared_ptr: usize,
        mutation_epoch: u64,
        collection_epoch: u64,
        aliases_len: usize,
        files_len: usize,
        lazy_pua_materialized: u64,
        config_hash: u64,
        pretty_wrap: bool,
    },
    Local {
        instance_id: u64,
        text_epoch: u64,
        pretty_wrap: bool,
    },
}

impl MeasureScope {
    /// Packs this scope into two 64-bit lanes using full 64-bit `KeyHasher` mixing on every
    /// target (including 32-bit `wasm32`), with bit 63 of the first lane separating `Shared` (`0`)
    /// from `Local` (`1`).
    #[inline]
    pub(super) fn stamp(self) -> (u64, u64) {
        const SHARED_LO: u64 = 0x243f_6a88_85a3_08d3;
        const SHARED_HI: u64 = 0x1319_8a2e_0370_7344;
        const LOCAL_LO: u64 = 0xa409_3822_299f_31d0;
        const LOCAL_HI: u64 = 0x082e_fa98_ec4e_6c89;
        #[inline]
        fn mix(seed: u64, words: &[u64]) -> u64 {
            let mut h = KeyHasher::from_state(seed);
            for &word in words {
                h.write_u64(word);
            }
            h.finish()
        }
        match self {
            Self::Shared {
                shared_ptr,
                mutation_epoch,
                collection_epoch,
                aliases_len,
                files_len,
                lazy_pua_materialized,
                config_hash,
                pretty_wrap,
            } => {
                let ptr = shared_ptr as u64;
                let aliases = aliases_len as u64;
                let files = files_len as u64;
                let flags = u64::from(pretty_wrap);
                let lo = mix(
                    SHARED_LO,
                    &[
                        ptr,
                        mutation_epoch,
                        collection_epoch,
                        aliases,
                        files,
                        lazy_pua_materialized,
                        config_hash,
                        flags,
                    ],
                ) & !(1u64 << 63);
                let hi = mix(
                    SHARED_HI,
                    &[
                        flags,
                        config_hash,
                        lazy_pua_materialized,
                        files,
                        aliases,
                        collection_epoch,
                        mutation_epoch,
                        ptr,
                    ],
                );
                (lo, hi)
            }
            Self::Local {
                instance_id,
                text_epoch,
                pretty_wrap,
            } => {
                let flags = u64::from(pretty_wrap);
                let lo = mix(LOCAL_LO, &[instance_id, text_epoch, flags]) | (1u64 << 63);
                let hi = mix(LOCAL_HI, &[flags, text_epoch, instance_id]);
                (lo, hi)
            }
        }
    }
}

/// Cached `TextSystem::measure_config_hash` tagged with `invalidation_epoch` plus the three
/// hashed inputs that can change without bumping it (`lazy_pua_reg_epoch` when no fallback is
/// unresolved, process-wide `allows_system_fonts`, and `has_embedded_inter` in `swap_faces`).
#[derive(Clone, Copy)]
pub(crate) struct CachedMeasureConfig {
    invalidation_epoch: u64,
    lazy_pua_reg_epoch: u64,
    allows_system_fonts: bool,
    has_embedded_inter: bool,
    unicode_line_breaks: bool,
    hash: u64,
}

impl TextSystem {
    /// Fingerprint of per-instance shaping configuration fields that can differ between sibling
    /// `TextSystem`s sharing the same `SharedCollectionState` (families, emoji family, script
    /// fallbacks, family features, language, runtime face count, embedded Inter state, system-font
    /// policy, and deferred PUA / on-demand epochs).
    #[inline]
    pub(crate) fn measure_config_hash(&self) -> u64 {
        let invalidation_epoch = self.font_state.invalidation_epoch;
        let lazy_pua_reg_epoch = self.font_state.lazy_pua_reg_epoch;
        let allows_system_fonts = self.allows_system_fonts();
        let has_embedded_inter = self.font_state.has_embedded_inter;
        let unicode_line_breaks = crate::engine::break_table::unicode_line_breaks();
        if let Some(cached) = self.measure_config.get()
            && cached.invalidation_epoch == invalidation_epoch
            && cached.lazy_pua_reg_epoch == lazy_pua_reg_epoch
            && cached.allows_system_fonts == allows_system_fonts
            && cached.has_embedded_inter == has_embedded_inter
            && cached.unicode_line_breaks == unicode_line_breaks
        {
            return cached.hash;
        }
        self.compute_measure_config_hash(
            invalidation_epoch,
            lazy_pua_reg_epoch,
            allows_system_fonts,
            has_embedded_inter,
            unicode_line_breaks,
        )
    }

    #[cold]
    #[inline(never)]
    fn compute_measure_config_hash(
        &self,
        invalidation_epoch: u64,
        lazy_pua_reg_epoch: u64,
        allows_system_fonts: bool,
        has_embedded_inter: bool,
        unicode_line_breaks: bool,
    ) -> u64 {
        let mut h = KeyHasher::default();
        self.font_state.families.0.hash(&mut h);
        self.font_state.families.1.hash(&mut h);
        self.font_state.preferred_emoji.hash(&mut h);
        self.font_state.text_emoji_fallback.hash(&mut h);
        self.font_state.script_fallbacks.hash(&mut h);
        self.font_state.family_features_hash.hash(&mut h);
        self.font_state.language.hash(&mut h);
        self.font_state.faces_taken.hash(&mut h);
        has_embedded_inter.hash(&mut h);
        self.per_glyph_letter_spacing().hash(&mut h);
        allows_system_fonts.hash(&mut h);
        unicode_line_breaks.hash(&mut h);
        lazy_pua_reg_epoch.hash(&mut h);
        self.font_state.on_demand_reg_epoch.hash(&mut h);
        self.font_state.on_demand_fallback_epoch.hash(&mut h);
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        (self.font_state.platform_font_gen, self.platform_zoom.to_bits()).hash(&mut h);
        let hash = h.finish();
        self.measure_config.set(Some(CachedMeasureConfig {
            invalidation_epoch,
            lazy_pua_reg_epoch,
            allows_system_fonts,
            has_embedded_inter,
            unicode_line_breaks,
            hash,
        }));
        hash
    }
}

#[inline]
pub(crate) fn scope_of(t: &TextSystem) -> MeasureScope {
    let pretty_wrap = crate::pretty_wrap();
    if !t.is_isolated()
        && !t.has_measurer()
        && !t.font_state.has_unresolved_or_pending_fallback()
        && let Some(shared) = t.font_state.shared_fonts.as_ref()
    {
        return MeasureScope::Shared {
            shared_ptr: Arc::as_ptr(shared).addr(),
            mutation_epoch: shared.mutation_epoch(),
            collection_epoch: t.font_state.fonts.mutation_epoch(),
            aliases_len: t.font_state.family_aliases.len(),
            files_len: t.font_state.font_files.len(),
            lazy_pua_materialized: crate::fonts::lazy_pua::materialized_epoch(),
            config_hash: t.measure_config_hash(),
            pretty_wrap,
        };
    }
    MeasureScope::Local {
        instance_id: t.instance_id,
        text_epoch: t.text_epoch(),
        pretty_wrap,
    }
}

#[inline]
fn encode_options(options: RichLayoutOptions) -> u32 {
    let align_bits: u32 = match options.alignment() {
        crate::Alignment::Start => 0,
        crate::Alignment::End => 1,
        crate::Alignment::Left => 2,
        crate::Alignment::Center => 3,
        crate::Alignment::Right => 4,
        crate::Alignment::Justify => 5,
    };
    let dir_bits: u32 = match options.text_dir_value() {
        crate::TextDir::Auto => 0,
        crate::TextDir::Fixed(crate::Flow::Ltr) => 1,
        crate::TextDir::Fixed(crate::Flow::Rtl) => 2,
        crate::TextDir::Plaintext(None) => 3,
        crate::TextDir::Plaintext(Some(crate::Flow::Ltr)) => 4,
        crate::TextDir::Plaintext(Some(crate::Flow::Rtl)) => 5,
        crate::TextDir::ByteOrder => 6,
    };
    let wrap_bit = u32::from(options.is_wrap_anywhere());
    let wts_bit = u32::from(options.is_wrap_trailing_spaces());
    let tab_bits = u32::from(options.mono_tab_columns_value().get());
    let lh_bits = u32::from(options.line_height_mode_value() as u8);
    let wb_bits = u32::from(options.word_break_value() as u8);
    let (trim, edge) = (options.text_box_trim_value(), options.text_box_edge_value()); let trim_bits = if trim == crate::TextBoxTrim::None { 0 } else { u32::from(trim as u8) | (u32::from(edge.over as u8) << 2) | (u32::from(edge.under as u8) << 4) };
    align_bits | (wrap_bit << 3) | (dir_bits << 4) | (wts_bit << 7) | (tab_bits << 8) | (lh_bits << 16) | (wb_bits << 20) | (trim_bits << 24)
}

#[inline]
fn normalize_max_width(max_width: Option<f32>) -> Option<u32> {
    max_width.map(canon_f32_bits)
}

struct MeasureEntry {
    text: Box<str>,
    meta: MeasureKey,
    out: (f32, f32),
}

struct LastMeasure {
    hash: u64,
    text: String,
    meta: MeasureKey,
    out: (f32, f32),
}

const MAX_PADDED_CODE: usize = 32;
const MAX_PADDED_CODE_BYTES: usize = 8 << 10;
const PADDED_SLOT_BYTES: usize = size_of::<(PaddedCodeKey, Option<PaddedCodeMetrics>)>();

#[derive(Clone, Copy, PartialEq, Eq)]
struct PaddedCodeMeta {
    style: StyleKey,
    pad_size_bits: Option<u32>,
    pad_ls_bits: Option<u32>,
    code_weight_bits: Option<u32>,
    code_size_bits: Option<u32>,
    options_bits: u32,
    language: Option<crate::Language>,
}

/// Borrowed lookup key for sentinel-verified padded inline-code width metrics.
pub(crate) struct PaddedCodeKeyRef<'a> { meta: PaddedCodeMeta, code_features: &'a [([u8; 4], u16)] }

impl<'a> PaddedCodeKeyRef<'a> {
    #[inline]
    pub(crate) fn new(
        style: TextStyle, pad_size_bits: Option<u32>, pad_ls_bits: Option<u32>,
        code_weight_bits: Option<u32>, code_size_bits: Option<u32>,
        code_features: &'a [([u8; 4], u16)], options: RichLayoutOptions,
    ) -> Self {
        Self {
            meta: PaddedCodeMeta {
                style: StyleKey::from(style), pad_size_bits, pad_ls_bits, code_weight_bits,
                code_size_bits, options_bits: encode_options(options), language: options.language_value(),
            },
            code_features,
        }
    }

    #[inline]
    pub(crate) fn to_owned(&self) -> PaddedCodeKey {
        PaddedCodeKey { meta: self.meta, code_features: Box::from(self.code_features) }
    }
}

/// Owned cache key for sentinel-verified padded inline-code width metrics.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct PaddedCodeKey { meta: PaddedCodeMeta, code_features: Box<[([u8; 4], u16)]> }

impl PaddedCodeKey {
    #[inline]
    pub(crate) fn matches(&self, other: &PaddedCodeKeyRef<'_>) -> bool {
        self.meta == other.meta && self.code_features.as_ref() == other.code_features
    }
}
/// Sentinel-verified 0-ULP advances for a single `OPEN + ascii + CLOSE` inline-code span.
#[derive(Clone)]
pub(crate) struct PaddedCodeMetrics {
    pub(crate) open_advs: [f32; 3],
    pub(crate) close_advs: [f32; 3],
    pub(crate) close_hang: f32,
    pub(crate) table: Arc<crate::engine::ascii_table::AsciiShapeTable>,
    pub(crate) px_scale: f32,
    pub(crate) letter_spacing: f32,
    pub(crate) has_kern: bool,
}

#[derive(Default)]
struct MeasureCache {
    scope: Option<MeasureScope>,
    last: Option<LastMeasure>,
    entries: FxHashMap<u64, MeasureEntry>,
    order: VecDeque<u64>,
    padded_code: Vec<(PaddedCodeKey, Option<PaddedCodeMetrics>)>,
    /// Heap bytes of `Box<str>` payloads stored in `entries` (inline `MeasureEntry` storage is
    /// already accounted in `entries.capacity() * SLOT_BYTES`).
    text_bytes: usize,
    lease: CacheLease,
}

impl MeasureCache {
    #[inline]
    fn hash_key(text: &str, meta: MeasureKey) -> u64 {
        let mut h = FxHasher::default();
        (meta.kind, text, meta.style, meta.max_width_bits, meta.options_bits, meta.language).hash(&mut h);
        h.finish()
    }

    #[inline]
    fn padded_code_bytes(&self) -> usize {
        let feats: usize = self.padded_code.iter().map(|(k, _)| k.code_features.len() * size_of::<([u8; 4], u16)>()).sum();
        self.padded_code.capacity().saturating_mul(PADDED_SLOT_BYTES).saturating_add(feats)
    }

    fn trim_padded_code(&mut self, max_bytes: usize) {
        if self.padded_code.capacity() > self.padded_code.len() && self.padded_code_bytes() > max_bytes {
            self.padded_code.shrink_to_fit();
        }
        while self.padded_code.len() > MAX_PADDED_CODE || self.padded_code_bytes() > max_bytes {
            if self.padded_code.is_empty() { break; }
            self.padded_code.remove(0);
            self.padded_code.shrink_to_fit();
        }
        if self.padded_code.is_empty() && self.padded_code.capacity() > 0 { self.padded_code = Vec::new(); }
    }
    #[inline]
    fn heap_bytes(&self) -> usize {
        let front = self.last.as_ref().map_or(0, |l| l.text.capacity());
        let map_bytes = hashbrown_map_bytes(self.entries.capacity(), SLOT_BYTES);
        let order_bytes = self.order.capacity().saturating_mul(size_of::<u64>());
        self.text_bytes
            .saturating_add(front)
            .saturating_add(map_bytes)
            .saturating_add(order_bytes)
            .saturating_add(self.padded_code_bytes())
    }
    #[inline]
    fn sync_gauge(&mut self) {
        self.lease.set(self.heap_bytes());
    }

    fn reset(&mut self, scope: Option<MeasureScope>) {
        self.scope = scope;
        self.last = None;
        self.entries = FxHashMap::default();
        self.order = VecDeque::new();
        self.padded_code = Vec::new();
        self.text_bytes = 0;
        self.lease.set(0);
    }

    fn evict_oldest(&mut self, keep_hash: u64) -> Option<bool> {
        while let Some(oldest) = self.order.pop_front() {
            if let Some(old) = self.entries.remove(&oldest) {
                self.text_bytes -= old.text.len();
                if oldest == keep_hash {
                    return Some(true);
                }
                if self.last.as_ref().is_some_and(|l| l.hash == oldest) {
                    self.last = None;
                }
                return Some(false);
            }
        }
        None
    }

    fn set_last(&mut self, hash: u64, text: &str, meta: MeasureKey, out: (f32, f32)) {
        match &mut self.last {
            Some(last) => {
                last.hash = hash;
                last.text.clear();
                last.text.push_str(text);
                if last.text.capacity() > 256 && last.text.len() < 64 {
                    last.text.shrink_to(256);
                }
                last.meta = meta;
                last.out = out;
            }
            None => {
                self.last = Some(LastMeasure { hash, text: text.to_owned(), meta, out });
            }
        }
    }

    fn rehash_entries(&mut self, target_cap: usize) {
        if target_cap == 0 || self.entries.is_empty() {
            self.entries = FxHashMap::default();
            return;
        }
        let mut fresh = FxHashMap::with_capacity_and_hasher(target_cap, *self.entries.hasher());
        fresh.extend(self.entries.drain());
        self.entries = fresh;
    }

    /// Evicts oldest entries down to `3/4` of `max_cap` and rebuilds the table at `max_cap` to
    /// clear `hashbrown` tombstones and leave headroom before the next compaction.
    fn compact_to_map_budget(&mut self, keep_hash: u64, max_cap: usize) -> bool {
        let mut evicted_self = false;
        let retain = (max_cap * 3) / 4;
        while self.entries.len() > retain {
            let Some(was_self) = self.evict_oldest(keep_hash) else {
                break;
            };
            evicted_self |= was_self;
        }
        self.rehash_entries(max_cap);
        evicted_self
    }

    fn enforce_budget(&mut self, keep_hash: u64) -> bool {
        let mut evicted_self = false;
        if self.padded_code.len() > MAX_PADDED_CODE || self.padded_code_bytes() > MAX_PADDED_CODE_BYTES {
            self.trim_padded_code(MAX_PADDED_CODE_BYTES);
        }
        let max_cap = max_map_cap();
        // Prior removals leave `hashbrown` tombstones that can exhaust `growth_left` and double
        // the table even while `len < capacity`. Compact back inside `MAX_MAP_BYTES` before
        // checking `heap_bytes() > MAX_BYTES` so bucket overhead cannot drain `entries` to zero.
        if hashbrown_map_bytes(self.entries.capacity(), SLOT_BYTES) > MAX_MAP_BYTES {
            evicted_self |= self.compact_to_map_budget(keep_hash, max_cap);
        }
        let mut compacted_final = false;
        while self.entries.len() > MAX_ENTRIES || self.heap_bytes() > MAX_BYTES {
            let over_bytes = self.heap_bytes() > MAX_BYTES;
            if over_bytes && self.entries.len() < self.entries.capacity() / 2 {
                let prev_cap = self.entries.capacity();
                let target = self.entries.len();
                if prev_cap > crate::hash_usable_cap(target) {
                    self.entries.shrink_to(target);
                    if self.entries.capacity() < prev_cap {
                        continue;
                    }
                }
            }
            if over_bytes && self.order.capacity() > self.order.len().saturating_mul(2).max(16) {
                let prev_cap = self.order.capacity();
                self.order.shrink_to(self.order.len().max(16));
                if self.order.capacity() < prev_cap {
                    continue;
                }
            }
            // Before evicting the sole surviving entry, release any remaining slack in `entries`,
            // `order`, and (only if still over budget) the duplicate `last` buffer so an
            // admissible large entry after a burst of short keys is not drained away.
            if over_bytes && self.entries.len() == 1 && !compacted_final {
                compacted_final = true;
                let before = self.heap_bytes();
                self.entries.shrink_to_fit();
                self.order.shrink_to_fit();
                if self.heap_bytes() > MAX_BYTES {
                    self.last = None;
                }
                if self.heap_bytes() > MAX_BYTES {
                    self.padded_code = Vec::new();
                }
                if self.heap_bytes() < before {
                    continue;
                }
            }
            let Some(was_self) = self.evict_oldest(keep_hash) else {
                break;
            };
            evicted_self |= was_self;
        }
        if self.entries.is_empty() && self.entries.capacity() > 0 {
            self.entries = FxHashMap::default();
        }
        if self.order.is_empty() && self.order.capacity() > 0 {
            self.order = VecDeque::new();
        }
        if self.heap_bytes() > MAX_BYTES {
            self.last = None;
        }
        if self.heap_bytes() > MAX_BYTES && self.padded_code.capacity() > 0 {
            self.padded_code = Vec::new();
        }
        if evicted_self && self.last.as_ref().is_some_and(|l| l.hash == keep_hash) {
            self.last = None;
        }
        evicted_self
    }

    fn get(&mut self, hash: u64, text: &str, meta: MeasureKey) -> Option<(f32, f32)> {
        if let Some(last) = &self.last
            && last.hash == hash
            && last.meta == meta
            && last.text == text
        {
            return Some(last.out);
        }
        let out = self.entries.get(&hash).filter(|e| e.meta == meta && &*e.text == text)?.out;
        let prev_cap = self.last.as_ref().map_or(0, |l| l.text.capacity());
        self.set_last(hash, text, meta, out);
        let next_cap = self.last.as_ref().map_or(0, |l| l.text.capacity());
        if next_cap > prev_cap {
            self.enforce_budget(hash);
        }
        if next_cap != prev_cap {
            self.sync_gauge();
        }
        Some(out)
    }

    fn insert(&mut self, hash: u64, text: &str, meta: MeasureKey, out: (f32, f32)) {
        if text.len().saturating_add(SLOT_BYTES).saturating_add(size_of::<u64>()) > MAX_BYTES / 2 {
            return;
        }
        // Keep `entries` bucket + control-byte overhead bounded inside `5/8 * MAX_BYTES`. Evicting
        // one entry leaves a `hashbrown` tombstone without restoring `growth_left`, so once the
        // table reaches `max_cap` compact back to `3/4` instead of letting `insert` double it.
        let max_cap = max_map_cap();
        if !self.entries.contains_key(&hash)
            && max_cap > 0
            && self.entries.capacity() >= max_cap
            && self.entries.len() >= max_cap
        {
            self.compact_to_map_budget(hash, max_cap);
        }
        let entry = MeasureEntry { text: text.into(), meta, out };
        self.text_bytes += entry.text.len();
        match self.entries.insert(hash, entry) {
            Some(old) => self.text_bytes -= old.text.len(),
            None => self.order.push_back(hash),
        }
        self.set_last(hash, text, meta, out);
        self.enforce_budget(hash);
        self.sync_gauge();
    }
}

rune_core::tls::thread_local! {
    static CACHE: RefCell<MeasureCache> = RefCell::new(MeasureCache::default());
}

/// Drops this thread's cached scalar measurement entries on idle rest.
pub(crate) fn clear_cache() {
    CACHE
        .try_with(|cell| {
            if let Ok(mut c) = cell.try_borrow_mut() {
                c.reset(None);
            }
        })
        .ok();
}

#[cfg(test)]
pub(crate) fn cache_len_for_test() -> usize {
    CACHE.with_borrow(|c| c.entries.len() + usize::from(c.last.is_some()))
}

#[cfg(test)]
pub(crate) fn cache_gauge_bytes_for_test() -> usize {
    CACHE.with_borrow(|c| c.lease.bytes())
}

pub(crate) fn padded_code_get(
    scope: MeasureScope,
    key: &PaddedCodeKeyRef<'_>,
) -> Option<Option<PaddedCodeMetrics>> {
    CACHE.with_borrow(|c| {
        (c.scope == Some(scope))
            .then(|| c.padded_code.iter().find(|(k, _)| k.matches(key)).map(|(_, v)| v.clone()))
            .flatten()
    })
}

pub(crate) fn padded_code_insert(
    scope: MeasureScope,
    key: PaddedCodeKey,
    val: Option<PaddedCodeMetrics>,
) {
    let entry_bytes =
        PADDED_SLOT_BYTES.saturating_add(key.code_features.len().saturating_mul(size_of::<([u8; 4], u16)>()));
    CACHE.with_borrow_mut(|c| {
        if c.scope != Some(scope) {
            c.reset(Some(scope));
        }
        if entry_bytes > MAX_PADDED_CODE_BYTES {
            return;
        }
        if let Some(slot) = c.padded_code.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = val;
        } else {
            if c.padded_code.len() >= MAX_PADDED_CODE {
                c.padded_code.remove(0);
            }
            if c.padded_code.len() == c.padded_code.capacity() {
                c.padded_code.reserve_exact(1);
            }
            c.padded_code.push((key, val));
        }
        c.trim_padded_code(MAX_PADDED_CODE_BYTES);
        if c.heap_bytes() > MAX_BYTES {
            let keep = c.last.as_ref().map_or(0, |l| l.hash);
            c.enforce_budget(keep);
        }
        c.sync_gauge();
    });
}
/// Callers must pass a `TextSystem` already synced via `with_text` (`follow_full_faces` and
/// `follow_global_epochs`), matching `with_content_widths` and `ink::ink`.
pub(super) fn get_or_measure(
    t: &mut TextSystem,
    kind: MeasureKind,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    compute: impl FnOnce(&mut TextSystem) -> (f32, f32),
) -> (f32, f32) {
    let mut scope = scope_of(t);
    get_or_measure_with_scope(t, &mut scope, kind, text, style, max_width, options, |t| (compute(t), true))
}

/// Like [`get_or_measure`], reusing an already-synced `scope` across a batch and skipping the
/// post-compute `scope_of` check when `compute` returns `may_have_mutated_scope == false`.
pub(super) fn get_or_measure_with_scope(
    t: &mut TextSystem,
    scope: &mut MeasureScope,
    kind: MeasureKind,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    compute: impl FnOnce(&mut TextSystem) -> ((f32, f32), bool),
) -> (f32, f32) {
    if !options.has_default_font_extras() { let (out, mutated) = compute(t); if mutated { *scope = scope_of(t); } return out; }
    let max_width_bits = normalize_max_width(max_width);
    let meta = MeasureKey {
        kind,
        max_width_bits,
        options_bits: encode_options(options),
        language: options.language_value(),
        style: StyleKey::from(style),
    };
    let hash = MeasureCache::hash_key(text, meta);
    let scope_before = *scope;
    let hit = CACHE.with_borrow_mut(|c| {
        if c.scope != Some(scope_before) {
            c.reset(Some(scope_before));
            return None;
        }
        c.get(hash, text, meta)
    });
    if let Some(out) = hit {
        return out;
    }
    let unresolved_before = t.font_state.has_unresolved_or_pending_fallback();
    let (out, may_mutate) = compute(t);
    if may_mutate {
        let scope_after = scope_of(t);
        *scope = scope_after;
        if t.font_state.has_unresolved_or_pending_fallback() != unresolved_before
            || scope_after != scope_before
        {
            CACHE.with_borrow_mut(|c| c.reset(Some(scope_after)));
            return out;
        }
    }
    let scope_after = *scope;
    CACHE.with_borrow_mut(|c| {
        if c.scope != Some(scope_after) {
            c.reset(Some(scope_after));
        }
        c.insert(hash, text, meta, out);
    });
    out
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
