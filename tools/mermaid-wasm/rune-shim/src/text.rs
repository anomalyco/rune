//! Internal zero-import `MeasureCache` backing `rune::text` inside `mermaid.wasm`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::tok::{Family, OpticalSize};
use crate::{Span, TextStyle};

pub const ROLE_PLAIN: u8 = 0;
pub const ROLE_WRAP: u8 = 1;
pub const ROLE_BALANCED: u8 = 2;
pub const ROLE_LINES: u8 = 3;

const MAX_CACHE_ENTRIES: usize = 8_192;
const MAX_MISSING_PER_PASS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MeasureKey {
    pub role: u8,
    pub text: String,
    pub size_bits: u32,
    pub weight_bits: u32,
    pub line_height_bits: u32,
    pub italic: bool,
    pub font_fp: u64,
    pub max_w_bits: Option<u32>,
    pub spans: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Debug)]
pub enum MeasureVal {
    Size { w: f32, h: f32, wrap: bool },
    Lines(Vec<(Range<usize>, f32)>),
}

struct CacheEntry {
    val: MeasureVal,
    used: u64,
}

struct MeasureStore {
    font_epoch: u64,
    base_font_fp: u64,
    clock: u64,
    pass_start_clock: u64,
    cache: HashMap<MeasureKey, CacheEntry>,
    missing: Vec<MeasureKey>,
    missing_set: HashSet<MeasureKey>,
}

impl MeasureStore {
    fn new() -> Self {
        Self {
            font_epoch: u64::MAX,
            base_font_fp: 0,
            clock: 0,
            pass_start_clock: 0,
            cache: HashMap::new(),
            missing: Vec::new(),
            missing_set: HashSet::new(),
        }
    }

    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1).max(1);
        self.clock
    }

    /// Evicts roughly the oldest 25% of cache entries outside the active pass so multi-round
    /// supply batches for large diagrams never evict entries supplied earlier in the same job.
    fn evict_lru_quarter(&mut self) {
        let target_drop = (self.cache.len() / 4).max(1);
        let floor = self.pass_start_clock;
        let mut ages: Vec<u64> = self
            .cache
            .values()
            .filter(|e| e.used < floor)
            .map(|e| e.used)
            .collect();
        if ages.is_empty() {
            ages = self.cache.values().map(|e| e.used).collect();
        }
        if ages.is_empty() {
            return;
        }
        let idx = target_drop.min(ages.len() - 1);
        let (_, &mut cutoff, _) = ages.select_nth_unstable(idx);
        let mut removed = 0usize;
        self.cache.retain(|_, e| {
            if removed < target_drop && e.used <= cutoff {
                removed += 1;
                false
            } else {
                true
            }
        });
    }
}

struct SingleThread<T>(RefCell<T>);

// SAFETY: `wasm32-unknown-unknown` without atomics is strictly single-threaded.
unsafe impl<T> Sync for SingleThread<T> {}

static STORE: SingleThread<Option<MeasureStore>> = SingleThread(RefCell::new(None));

fn with_store<R>(f: impl FnOnce(&mut MeasureStore) -> R) -> R {
    let mut slot = STORE.0.borrow_mut();
    let st = slot.get_or_insert_with(MeasureStore::new);
    f(st)
}

#[inline]
fn norm_nonneg(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 { 0.0 } else { v }
}

fn style_font_fp(base_fp: u64, style: TextStyle) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64 ^ base_fp;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let norm = |v: f32| -> u32 {
        if !v.is_finite() || v == 0.0 {
            0
        } else {
            v.to_bits()
        }
    };
    match style.family {
        Family::Sans => mix(&[0]),
        Family::Mono => mix(&[1]),
        Family::SystemMono => mix(&[2]),
        Family::Named(name) => {
            mix(&[3]);
            mix(&(name.len() as u32).to_le_bytes());
            mix(name.as_bytes());
        }
    }
    mix(&norm(style.tracking).to_le_bytes());
    mix(&(style.variations.len() as u32).to_le_bytes());
    mix(style.variations.as_bytes());
    mix(&(style.features.len() as u32).to_le_bytes());
    mix(style.features.as_bytes());
    match style.optical_size {
        OpticalSize::Auto => mix(&[0]),
        OpticalSize::FontDefault => mix(&[1]),
        OpticalSize::Fixed(sz) => {
            mix(&[2]);
            mix(&norm(sz).to_le_bytes());
        }
    }
    h
}

fn make_key(
    role: u8,
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
    base_fp: u64,
) -> MeasureKey {
    let size = if style.size.is_finite() && style.size > 0.0 {
        style.size
    } else {
        13.0
    };
    let weight = norm_nonneg(style.weight);
    let lh = norm_nonneg(style.line_height);
    let max_w_bits = max_width
        .filter(|w| w.is_finite())
        .map(|w| norm_nonneg(w).to_bits());
    let packed_spans = if role == ROLE_LINES || spans.is_empty() {
        Vec::new()
    } else {
        spans
            .iter()
            .map(|s| {
                let sz = s.size.filter(|v| v.is_finite() && *v > 0.0).unwrap_or(size);
                (s.start as u32, s.end as u32, sz.to_bits())
            })
            .collect()
    };
    MeasureKey {
        role,
        text: text.to_owned(),
        size_bits: size.to_bits(),
        weight_bits: weight.to_bits(),
        line_height_bits: lh.to_bits(),
        italic: style.italic,
        font_fp: style_font_fp(base_fp, style),
        max_w_bits,
        spans: packed_spans,
    }
}

pub fn ensure_font_epoch(font_epoch: u64) {
    with_store(|st| {
        if st.font_epoch != font_epoch {
            st.font_epoch = font_epoch;
            st.cache.clear();
        }
    });
}

pub fn begin_pass(font_epoch: u64, base_font_fp: u64) {
    with_store(|st| {
        if st.font_epoch != font_epoch {
            st.font_epoch = font_epoch;
            st.cache.clear();
        }
        st.base_font_fp = base_font_fp;
        st.pass_start_clock = st.tick();
        st.missing.clear();
        st.missing_set.clear();
    });
}

pub fn supply_measure(key: MeasureKey, val: MeasureVal) {
    with_store(|st| {
        if st.cache.len() >= MAX_CACHE_ENTRIES && !st.cache.contains_key(&key) {
            st.evict_lru_quarter();
        }
        let used = st.tick();
        st.cache.insert(key, CacheEntry { val, used });
    });
}

pub fn has_missing_measures() -> bool {
    STORE
        .0
        .borrow()
        .as_ref()
        .is_some_and(|st| !st.missing.is_empty())
}

pub fn take_missing_measures() -> Vec<MeasureKey> {
    with_store(|st| {
        st.missing_set.clear();
        std::mem::take(&mut st.missing)
    })
}

pub fn clear_cache() {
    if let Some(st) = STORE.0.borrow_mut().as_mut() {
        st.font_epoch = u64::MAX;
        st.base_font_fp = 0;
        st.cache.clear();
        st.missing.clear();
        st.missing_set.clear();
    }
}

fn fallback_size(text: &str, style: TextStyle) -> (f32, f32) {
    let sz = if style.size.is_finite() && style.size > 0.0 {
        style.size
    } else {
        13.0
    };
    let lh = if style.line_height.is_finite() && style.line_height > 0.0 {
        style.line_height
    } else {
        sz * 1.25
    };
    let w = (text.chars().count().max(1) as f32) * sz * 0.55;
    (w, lh)
}

fn lookup_size(
    role: u8,
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
) -> (f32, f32, bool) {
    if text.is_empty() {
        return (0.0, 0.0, false);
    }
    with_store(|st| {
        let key = make_key(role, text, spans, style, max_width, st.base_font_fp);
        let used = st.tick();
        if let Some(entry) = st.cache.get_mut(&key) {
            entry.used = used;
            if let MeasureVal::Size { w, h, wrap } = entry.val {
                return (w, h, wrap);
            }
        }
        if st.missing.len() < MAX_MISSING_PER_PASS && st.missing_set.insert(key.clone()) {
            st.missing.push(key);
        }
        let (w, h) = fallback_size(text, style);
        (w, h, false)
    })
}

pub fn measure(text: &str, spans: &[Span], style: TextStyle, max_width: Option<f32>) -> (f32, f32) {
    let (w, h, _) = lookup_size(ROLE_PLAIN, text, spans, style, max_width);
    (w, h)
}

pub fn measure_wrapped(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: f32,
) -> (f32, f32, bool) {
    lookup_size(ROLE_WRAP, text, spans, style, Some(max_width))
}

pub fn measure_balanced(
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: f32,
) -> (f32, f32, bool) {
    lookup_size(ROLE_BALANCED, text, spans, style, Some(max_width))
}

pub fn measure_lines(
    text: &str,
    style: TextStyle,
    max_width: Option<f32>,
) -> Vec<(Range<usize>, f32)> {
    if text.is_empty() {
        return Vec::new();
    }
    with_store(|st| {
        let key = make_key(ROLE_LINES, text, &[], style, max_width, st.base_font_fp);
        let used = st.tick();
        if let Some(entry) = st.cache.get_mut(&key) {
            entry.used = used;
            if let MeasureVal::Lines(ref lines) = entry.val {
                return lines.clone();
            }
        }
        if st.missing.len() < MAX_MISSING_PER_PASS && st.missing_set.insert(key.clone()) {
            st.missing.push(key);
        }
        vec![(0..text.len(), style.size.max(1.0))]
    })
}
