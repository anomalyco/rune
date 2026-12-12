//! Internal zero-import `MeasureCache` backing `rune::text` inside `mermaid.wasm`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::{Span, TextStyle};

pub const ROLE_PLAIN: u8 = 0;
pub const ROLE_WRAP: u8 = 1;
pub const ROLE_BALANCED: u8 = 2;
pub const ROLE_LINES: u8 = 3;

const MAX_CACHE_ENTRIES: usize = 4_096;
const MAX_MISSING_PER_PASS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MeasureKey {
    pub role: u8,
    pub text: String,
    pub size_bits: u32,
    pub weight_bits: u32,
    pub line_height_bits: u32,
    pub italic: bool,
    pub max_w_bits: Option<u32>,
    pub spans: Vec<(u32, u32, u32)>,
}

#[derive(Clone, Debug)]
pub enum MeasureVal {
    Size { w: f32, h: f32, wrap: bool },
    Lines(Vec<(Range<usize>, f32)>),
}

struct MeasureStore {
    font_epoch: u64,
    cache: HashMap<MeasureKey, MeasureVal>,
    missing: Vec<MeasureKey>,
    missing_set: HashSet<MeasureKey>,
}

impl MeasureStore {
    fn new() -> Self {
        Self {
            font_epoch: u64::MAX,
            cache: HashMap::new(),
            missing: Vec::new(),
            missing_set: HashSet::new(),
        }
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

fn make_key(
    role: u8,
    text: &str,
    spans: &[Span],
    style: TextStyle,
    max_width: Option<f32>,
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
        max_w_bits,
        spans: packed_spans,
    }
}

pub fn begin_pass(font_epoch: u64) {
    with_store(|st| {
        if st.font_epoch != font_epoch {
            st.font_epoch = font_epoch;
            st.cache.clear();
        }
        st.missing.clear();
        st.missing_set.clear();
    });
}

pub fn supply_measure(key: MeasureKey, val: MeasureVal) {
    with_store(|st| {
        if st.cache.len() >= MAX_CACHE_ENTRIES && !st.cache.contains_key(&key) {
            st.cache.clear();
        }
        st.cache.insert(key, val);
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
    let key = make_key(role, text, spans, style, max_width);
    with_store(|st| {
        if let Some(MeasureVal::Size { w, h, wrap }) = st.cache.get(&key) {
            return (*w, *h, *wrap);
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
    let key = make_key(ROLE_LINES, text, &[], style, max_width);
    with_store(|st| {
        if let Some(MeasureVal::Lines(lines)) = st.cache.get(&key) {
            return lines.clone();
        }
        if st.missing.len() < MAX_MISSING_PER_PASS && st.missing_set.insert(key.clone()) {
            st.missing.push(key);
        }
        vec![(0..text.len(), style.size.max(1.0))]
    })
}
