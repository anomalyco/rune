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
use rune_core::tok::TextStyle;

use crate::layout::cache::CacheLease;
use crate::{RichLayoutOptions, TextSystem};

const MAX_ENTRIES: usize = 1024;
const MAX_BYTES: usize = 128 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum MeasureKind {
    Measure,
    ContentWidths,
    Advance,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MeasureKey {
    kind: MeasureKind,
    max_width_bits: Option<u32>,
    options_bits: u32,
    style: TextStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeasureScope {
    Shared {
        shared_ptr: usize,
        mutation_epoch: u64,
        config_hash: u64,
        pretty_wrap: bool,
    },
    Local {
        instance_id: u64,
        text_epoch: u64,
        pretty_wrap: bool,
    },
}

impl TextSystem {
    /// Fingerprint of per-instance shaping configuration fields that can differ between sibling
    /// `TextSystem`s sharing the same `SharedCollectionState` (families, emoji family, script
    /// fallbacks, family features, language, runtime face count, embedded Inter state, system-font
    /// policy, and deferred PUA / on-demand epochs).
    #[inline]
    pub(crate) fn measure_config_hash(&self) -> u64 {
        let mut h = FxHasher::default();
        self.families.0.hash(&mut h);
        self.families.1.hash(&mut h);
        self.preferred_emoji.hash(&mut h);
        self.script_fallbacks.hash(&mut h);
        self.family_features_hash.hash(&mut h);
        self.language.map(crate::fonts::locale::Language::from).hash(&mut h);
        self.faces_taken.hash(&mut h);
        self.has_embedded_inter.hash(&mut h);
        self.allows_system_fonts().hash(&mut h);
        self.lazy_pua_reg_epoch.hash(&mut h);
        self.on_demand_reg_epoch.hash(&mut h);
        self.on_demand_fallback_epoch.hash(&mut h);
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        self.platform_font_gen.hash(&mut h);
        h.finish()
    }
}

#[inline]
fn scope_of(t: &TextSystem) -> MeasureScope {
    let pretty_wrap = crate::pretty_wrap();
    if !t.is_isolated()
        && !t.has_measurer()
        && !t.has_unresolved_fallback
        && let Some(shared) = t.shared_fonts.as_ref()
    {
        return MeasureScope::Shared {
            shared_ptr: Arc::as_ptr(shared).addr(),
            mutation_epoch: shared.mutation_epoch(),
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
        parley::Alignment::Start => 0,
        parley::Alignment::End => 1,
        parley::Alignment::Left => 2,
        parley::Alignment::Center => 3,
        parley::Alignment::Right => 4,
        parley::Alignment::Justify => 5,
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
    let tab_bits = u32::from(options.mono_tab_columns_value().get());
    let lh_bits = u32::from(options.line_height_mode_value() as u8);
    align_bits | (wrap_bit << 3) | (dir_bits << 4) | (tab_bits << 8) | (lh_bits << 16)
}

#[inline]
fn normalize_max_width(max_width: Option<f32>) -> Option<Option<u32>> {
    match max_width {
        None => Some(None),
        Some(w) if w.is_nan() => None,
        Some(w) => Some(Some(if w == 0.0 { 0.0f32.to_bits() } else { w.to_bits() })),
    }
}

struct MeasureEntry {
    text: Box<str>,
    meta: MeasureKey,
    out: (f32, f32),
}

impl MeasureEntry {
    #[inline]
    fn bytes(&self) -> usize {
        size_of::<Self>() + self.text.len()
    }
}

struct LastMeasure {
    hash: u64,
    text: String,
    meta: MeasureKey,
    out: (f32, f32),
}

#[derive(Default)]
struct MeasureCache {
    scope: Option<MeasureScope>,
    last: Option<LastMeasure>,
    entries: FxHashMap<u64, MeasureEntry>,
    order: VecDeque<u64>,
    bytes: usize,
    lease: CacheLease,
}

impl MeasureCache {
    #[inline]
    fn hash_key(text: &str, meta: MeasureKey) -> u64 {
        let mut h = FxHasher::default();
        (meta.kind, text, meta.style, meta.max_width_bits, meta.options_bits).hash(&mut h);
        h.finish()
    }

    #[inline]
    fn sync_gauge(&mut self) {
        let front = self.last.as_ref().map_or(0, |l| l.text.capacity());
        let map_bytes = self.entries.capacity().saturating_mul(size_of::<(u64, MeasureEntry)>());
        let order_bytes = self.order.capacity().saturating_mul(size_of::<u64>());
        self.lease.set(
            self.bytes
                .saturating_add(front)
                .saturating_add(map_bytes)
                .saturating_add(order_bytes),
        );
    }

    fn reset(&mut self, scope: Option<MeasureScope>) {
        self.scope = scope;
        self.last = None;
        self.entries = FxHashMap::default();
        self.order = VecDeque::new();
        self.bytes = 0;
        self.lease.set(0);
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

    fn get(&mut self, hash: u64, text: &str, meta: MeasureKey) -> Option<(f32, f32)> {
        if let Some(last) = &self.last
            && last.hash == hash
            && last.meta == meta
            && last.text == text
        {
            return Some(last.out);
        }
        let out = self.entries.get(&hash).filter(|e| e.meta == meta && &*e.text == text)?.out;
        self.set_last(hash, text, meta, out);
        self.sync_gauge();
        Some(out)
    }

    fn insert(&mut self, hash: u64, text: &str, meta: MeasureKey, out: (f32, f32)) {
        let entry = MeasureEntry { text: text.into(), meta, out };
        if entry.bytes() > MAX_BYTES {
            return;
        }
        self.bytes += entry.bytes();
        match self.entries.insert(hash, entry) {
            Some(old) => self.bytes -= old.bytes(),
            None => self.order.push_back(hash),
        }
        let mut evicted_key = false;
        while self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(old) = self.entries.remove(&oldest) {
                self.bytes -= old.bytes();
                if oldest == hash {
                    evicted_key = true;
                } else if self.last.as_ref().is_some_and(|l| l.hash == oldest) {
                    self.last = None;
                }
            }
        }
        if evicted_key {
            if self.last.as_ref().is_some_and(|l| l.hash == hash) {
                self.last = None;
            }
        } else {
            self.set_last(hash, text, meta, out);
        }
        self.sync_gauge();
    }
}

thread_local! {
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

pub(super) fn get_or_measure(
    t: &mut TextSystem,
    kind: MeasureKind,
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
    options: RichLayoutOptions,
    compute: impl FnOnce(&mut TextSystem) -> (f32, f32),
) -> (f32, f32) {
    t.follow_full_faces();
    t.follow_global_epochs();
    let Some(max_width_bits) = normalize_max_width(max_width) else {
        return compute(t);
    };
    let meta = MeasureKey { kind, max_width_bits, options_bits: encode_options(options), style };
    let hash = MeasureCache::hash_key(text, meta);
    let scope = scope_of(t);
    let hit = CACHE.with_borrow_mut(|c| {
        if c.scope != Some(scope) {
            c.reset(Some(scope));
            return None;
        }
        c.get(hash, text, meta)
    });
    if let Some(out) = hit {
        return out;
    }
    let unresolved_before = t.has_unresolved_fallback;
    let out = compute(t);
    if t.has_unresolved_fallback != unresolved_before {
        return out;
    }
    let scope_after = scope_of(t);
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
