//! Quantized memory memo keys and passive `El::shape_with_rev` state for Column 3's
//! `MemorySpark` and domain-pure `Heap | Native` composition bar.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use rune::{Color, El, Shape, Side, el};

use crate::ui::charts::PerfChartKind;
use crate::ui::format::{format_bytes_gauge_key, format_bytes_mb_key};
use crate::ui::snapshot::{
    PanelSnapshot, PrimaryMemory, PrimaryMemoryKind, is_heap_exceeding_primary, memory_breakdown,
};
use crate::ui::sparkline::build_memory_spark;
use crate::ui::stage_section::quantize_half_px;
use crate::ui::theme::PerfTheme;
use crate::ui::waterfall::push_hatch_rect;
use crate::ui::{PerfByteGauge, hash_gauges};

/// Quantized displayed-bucket projection of [`PrimaryMemory`] so sub-MB byte jitter never busts
/// `MemoryColKey`, `vitals_ver`, or `foot_ver`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct QuantizedPrimaryMemory {
    pub kind: PrimaryMemoryKind,
    pub bytes_key: u64,
    pub peak_key: u64,
    pub rss_key: u64,
    pub shared_key: u64,
    pub commit_key: u64,
    pub anon_key: u64,
    pub heap_key: u64,
    pub heap_present: bool,
    pub heap_trimmed: bool,
    pub breakdown: Option<(u32, u32, u64)>,
}

impl QuantizedPrimaryMemory {
    pub(crate) fn from_primary(pm: &PrimaryMemory) -> Self {
        let heap_u64 = pm.heap_bytes.and_then(|b| u64::try_from(b).ok());
        let bd = memory_breakdown(pm);
        Self {
            kind: pm.kind,
            bytes_key: format_bytes_mb_key(pm.bytes),
            peak_key: format_bytes_mb_key(pm.peak_bytes),
            rss_key: format_bytes_mb_key(pm.rss_bytes),
            shared_key: format_bytes_mb_key(pm.shared_bytes),
            commit_key: format_bytes_mb_key(pm.commit_bytes),
            anon_key: format_bytes_mb_key(pm.anon_bytes),
            heap_key: format_bytes_mb_key(heap_u64),
            heap_present: pm.heap_bytes.is_some(),
            heap_trimmed: is_heap_exceeding_primary(pm),
            breakdown: bd.map(|b| {
                (
                    b.heap_pct,
                    b.overhead_pct,
                    format_bytes_mb_key(Some(b.non_heap_bytes)),
                )
            }),
        }
    }
}

#[inline]
fn quantized_gauge_key(bytes: u64) -> u64 {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        (3u64 << 56) | ((b / GIB * 100.0).round_ties_even() as u64)
    } else if b >= MIB {
        (2u64 << 56) | ((b / MIB * 10.0).round_ties_even() as u64)
    } else if b >= KIB {
        (1u64 << 56) | ((b / KIB).round() as u64)
    } else {
        bytes
    }
}

/// Hashes host byte gauges by displayed string bucket (zero heap allocation for `<= 8` gauges).
pub(crate) fn hash_displayed_gauges(gauges: &[PerfByteGauge<'_>]) -> u64 {
    if gauges.len() <= 8 {
        let mut buf = [PerfByteGauge::new("", 0); 8];
        for (dst, g) in buf.iter_mut().zip(gauges) {
            *dst = PerfByteGauge {
                name: g.name,
                bytes: quantized_gauge_key(g.bytes),
                detail: g.detail,
            };
        }
        hash_gauges(&buf[..gauges.len()])
    } else {
        let q: Vec<PerfByteGauge<'_>> = gauges
            .iter()
            .map(|g| PerfByteGauge {
                name: g.name,
                bytes: quantized_gauge_key(g.bytes),
                detail: g.detail,
            })
            .collect();
        hash_gauges(&q)
    }
}

/// Zero-allocation half-pixel polyline hasher with horizontal collinear-run collapsing so flat
/// memory history produces an identical digest across monotonic 1 Hz timestamps.
struct CollinearPolyHasher<'a> {
    hasher: &'a mut DefaultHasher,
    prev2: Option<(i32, i32)>,
    prev1: Option<(i32, i32)>,
    count: usize,
}

impl<'a> CollinearPolyHasher<'a> {
    fn new(hasher: &'a mut DefaultHasher) -> Self {
        Self {
            hasher,
            prev2: None,
            prev1: None,
            count: 0,
        }
    }

    #[inline]
    fn push(&mut self, x: f32, y: f32) {
        let pt = ((x * 2.0).round() as i32, (y * 2.0).round() as i32);
        if self.prev1 == Some(pt) {
            return;
        }
        if let (Some((_, y2)), Some((_, y1))) = (self.prev2, self.prev1)
            && y2 == pt.1
            && y1 == pt.1
        {
            self.prev1 = Some(pt);
            return;
        }
        if let Some(p2) = self.prev2 {
            p2.hash(self.hasher);
            self.count += 1;
        }
        self.prev2 = self.prev1;
        self.prev1 = Some(pt);
    }

    fn finish(mut self) {
        if let Some(p2) = self.prev2 {
            p2.hash(self.hasher);
            self.count += 1;
        }
        if let Some(p1) = self.prev1 {
            p1.hash(self.hasher);
            self.count += 1;
        }
        self.count.hash(self.hasher);
    }
}

/// Computes a half-pixel quantized geometry digest matching [`build_memory_spark`], returning `0`
/// when fewer than two finite primary samples are present.
fn hash_quantized_memory_spark(
    snap: &PanelSnapshot,
    w: f32,
    h: f32,
    theme: &PerfTheme,
    is_windows: bool,
) -> u64 {
    if !(w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0) {
        return 0;
    }
    let samples = &snap.process.samples;
    let Some(latest) = samples.last() else {
        return 0;
    };
    let use_fp = latest.footprint_bytes.is_some();
    let use_pws = !use_fp && is_windows && latest.anonymous_resident_bytes.is_some();

    let mut primary_count = 0usize;
    let mut heap_count = 0usize;
    let mut peak_val: Option<f64> = None;
    let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut t_min, mut t_max) = (f64::INFINITY, f64::NEG_INFINITY);
    for (i, s) in samples.iter().enumerate() {
        let at = if s.at_ms.is_finite() {
            s.at_ms
        } else {
            (i as f64) * 1_000.0
        };
        t_min = t_min.min(at);
        t_max = t_max.max(at);
        let (raw_v, raw_pk) = match (use_fp, use_pws) {
            (true, _) => (s.footprint_bytes, s.footprint_peak_bytes),
            (false, true) => (s.anonymous_resident_bytes, None),
            (false, false) => (s.resident_bytes, s.resident_peak_bytes),
        };
        if let Some(v) = raw_v.map(|b| b as f64) {
            primary_count += 1;
            (lo, hi) = (lo.min(v), hi.max(v));
        }
        if let Some(pk) = raw_pk.map(|b| b as f64) {
            peak_val = Some(peak_val.map_or(pk, |cur| cur.max(pk)));
        }
        if let Some(hb) = s.heap_live_bytes.filter(|&b| b >= 0).map(|b| b as f64) {
            heap_count += 1;
            (lo, hi) = (lo.min(hb), hi.max(hb));
        }
    }
    if let Some(pk) = peak_val {
        hi = hi.max(pk);
    }
    if primary_count < 2 || !lo.is_finite() || !hi.is_finite() {
        return 0;
    }

    let pad_x = ((w - 1.0) * 0.5).clamp(0.0, 4.0);
    let pad_top = ((h - 1.0) * 0.5).clamp(0.0, 5.0);
    let pad_bot = (h - 1.0 - pad_top).clamp(0.0, 3.0);
    let (plot_w, plot_h) = ((w - pad_x * 2.0).max(1.0), (h - pad_top - pad_bot).max(1.0));
    let (x_max, y_bot) = ((pad_x + plot_w).min(w), (pad_top + plot_h).min(h));
    let span = (hi - lo).max(hi * 0.08).max(1.0);
    let (min_v, max_v) = ((lo - span * 0.08).max(0.0), hi + span * 0.08);
    let range = max_v - min_v;
    if !range.is_finite() || range <= 0.0 {
        return 0;
    }
    let inv_v = f64::from(plot_h) / range.max(1.0);
    let t_span = if t_max > t_min { t_max - t_min } else { 0.0 };
    let inv_count = 1.0 / (samples.len().saturating_sub(1).max(1) as f64);
    let x_of = |i: usize, at: f64| {
        let f = if t_span > 0.0 {
            (at - t_min) / t_span
        } else {
            (i as f64) * inv_count
        };
        (pad_x + (f as f32) * plot_w).clamp(pad_x, x_max)
    };
    let y_of = |v: f64| (pad_top + plot_h - ((v - min_v) * inv_v) as f32).clamp(0.0, y_bot);

    let mut hasher = DefaultHasher::new();
    theme.hash(&mut hasher);
    snap.process
        .slope_mb_per_sec()
        .is_some_and(|s| s >= 0.25)
        .hash(&mut hasher);
    quantize_half_px(w).hash(&mut hasher);
    quantize_half_px(h).hash(&mut hasher);
    peak_val
        .map(|pk| (y_of(pk).clamp(0.0, h) * 2.0).round() as i32)
        .hash(&mut hasher);
    snap.process
        .last_rest_reclaim_at_ms
        .filter(|v| v.is_finite() && t_span > 0.0 && (t_min..=t_max).contains(v))
        .map(|rest_at| {
            let rx = (pad_x + (((rest_at - t_min) / t_span) as f32) * plot_w).clamp(0.0, w);
            (rx * 2.0).round() as i32
        })
        .hash(&mut hasher);

    let mut primary_poly = CollinearPolyHasher::new(&mut hasher);
    for (i, s) in samples.iter().enumerate() {
        let raw_v = match (use_fp, use_pws) {
            (true, _) => s.footprint_bytes,
            (false, true) => s.anonymous_resident_bytes,
            (false, false) => s.resident_bytes,
        };
        if let Some(v) = raw_v.map(|b| b as f64) {
            let at = if s.at_ms.is_finite() {
                s.at_ms
            } else {
                (i as f64) * 1_000.0
            };
            primary_poly.push(x_of(i, at), y_of(v));
        }
    }
    primary_poly.finish();

    (heap_count >= 2).hash(&mut hasher);
    if heap_count >= 2 {
        let mut heap_poly = CollinearPolyHasher::new(&mut hasher);
        for (i, s) in samples.iter().enumerate() {
            if let Some(hb) = s.heap_live_bytes.filter(|&b| b >= 0).map(|b| b as f64) {
                let at = if s.at_ms.is_finite() {
                    s.at_ms
                } else {
                    (i as f64) * 1_000.0
                };
                heap_poly.push(x_of(i, at), y_of(hb));
            }
        }
        heap_poly.finish();
    }
    hasher.finish()
}

/// Draws the domain-pure `6 pt` OS memory composition bar (`[■ Heap | ▨ Native 45° hatch]`)
/// into Rune's recycled [`Shape`] buffer.
fn build_composition_bar_shape(
    shape: Shape,
    size: [f32; 2],
    heap_frac: Option<f32>,
    trimmed_heap: bool,
    theme: &PerfTheme,
) -> Shape {
    let [w, h] = size;
    if !(w.is_finite() && h.is_finite() && w >= 2.0 && h >= 1.0) {
        return shape;
    }
    let gap = 1.5f32;
    let peak = theme.stage_peak();
    let surf2 = theme.surface_2();
    let hatch = theme.hatch_stroke();
    match heap_frac.filter(|f| f.is_finite()) {
        Some(frac) => {
            let f = frac.clamp(0.0, 1.0);
            if f <= 0.01 {
                return push_hatch_rect(shape, [0.0, 0.0, w, h], 1.5, surf2, hatch, 4.2);
            }
            if f >= 0.99 {
                return shape.rounded_rect([0.0, 0.0, w, h], 1.5, peak);
            }
            let avail = (w - gap).max(2.0);
            let heap_w = (avail * f).clamp(3.0, (avail - 3.0).max(3.0));
            let native_x = (heap_w + gap).min(w);
            let native_w = (w - native_x).max(0.0);
            let s = shape.rounded_rect([0.0, 0.0, heap_w, h], 1.5, peak);
            if native_w > 0.5 {
                push_hatch_rect(s, [native_x, 0.0, native_w, h], 1.5, surf2, hatch, 4.2)
            } else {
                s
            }
        }
        None if trimmed_heap => shape.rounded_rect([0.0, 0.0, w, h], 1.5, peak),
        _ => push_hatch_rect(shape, [0.0, 0.0, w, h], 1.5, surf2, hatch, 4.2),
    }
}

#[derive(Clone, Copy)]
struct MemoryCompBarSpec {
    heap_frac: Option<f32>,
    trimmed_heap: bool,
    theme: PerfTheme,
    /// Includes `bar_w_half_px` alongside `heap_bucket` so resizing to a different bar width with
    /// the same pixel heap width still refreshes the stored normalized `heap_frac`.
    quant_key: (u32, Option<u32>, bool, PerfTheme),
}

struct MemorySparkState {
    snapshot: Rc<PanelSnapshot>,
    theme: PerfTheme,
    digest: u64,
}

/// Observer-owned passive `El::shape_with_rev` state backing Column 3's `MemorySpark` and
/// `Heap | Native` composition bar leaves.
pub(crate) struct MemoryShapes {
    spark_rev: Rc<Cell<u64>>,
    spark_state: Rc<RefCell<Option<MemorySparkState>>>,
    comp_rev: Rc<Cell<u64>>,
    comp_spec: Rc<Cell<Option<MemoryCompBarSpec>>>,
}

impl MemoryShapes {
    pub(crate) fn new() -> Self {
        Self {
            spark_rev: Rc::new(Cell::new(0)),
            spark_state: Rc::new(RefCell::new(None)),
            comp_rev: Rc::new(Cell::new(0)),
            comp_spec: Rc::new(Cell::new(None)),
        }
    }

    pub(crate) fn sync_spark(
        &self,
        snapshot: &Rc<PanelSnapshot>,
        spark_w_half_px: u32,
        spark_h_half_px: u32,
        theme: PerfTheme,
    ) {
        let w = ((spark_w_half_px as f32) * 0.5).max(1.0);
        let h = ((spark_h_half_px as f32) * 0.5).max(1.0);
        let digest =
            hash_quantized_memory_spark(snapshot, w, h, &theme, cfg!(target_os = "windows"));
        let Ok(mut slot) = self.spark_state.try_borrow_mut() else {
            return;
        };
        if slot.as_ref().is_none_or(|prev| prev.digest != digest) {
            *slot = Some(MemorySparkState {
                snapshot: Rc::clone(snapshot),
                theme,
                digest,
            });
            self.spark_rev.set(self.spark_rev.get().wrapping_add(1));
        }
    }

    pub(crate) fn sync_comp_bar(
        &self,
        heap_frac: Option<f32>,
        trimmed_heap: bool,
        bar_w_half_px: u32,
        theme: PerfTheme,
    ) {
        let bar_w = ((bar_w_half_px as f32) * 0.5).max(2.0);
        let avail = (bar_w - 1.5).max(2.0);
        let heap_bucket = heap_frac.filter(|f| f.is_finite()).map(|f| {
            let c = f.clamp(0.0, 1.0);
            if c <= 0.01 {
                0
            } else if c >= 0.99 {
                u32::MAX
            } else {
                quantize_half_px((avail * c).clamp(3.0, (avail - 3.0).max(3.0)))
                    .clamp(1, u32::MAX - 1)
            }
        });
        let spec = MemoryCompBarSpec {
            heap_frac,
            trimmed_heap,
            theme,
            quant_key: (bar_w_half_px, heap_bucket, trimmed_heap, theme),
        };
        let dirty = self
            .comp_spec
            .get()
            .is_none_or(|prev| prev.quant_key != spec.quant_key);
        if dirty {
            self.comp_spec.set(Some(spec));
            self.comp_rev.set(self.comp_rev.get().wrapping_add(1));
        }
    }

    pub(super) fn spark_el(&self, key: String) -> El {
        let state = Rc::clone(&self.spark_state);
        let rev = Rc::clone(&self.spark_rev);
        el().key(key)
            .role("img")
            .label_static(PerfChartKind::MemorySpark.accessible_label())
            .w_full()
            .h_full()
            .paint_contained_self()
            .shape_with_rev(rev, move |size, scale, shape| {
                let Ok(guard) = state.try_borrow() else {
                    return shape;
                };
                match guard.as_ref() {
                    Some(st) => build_memory_spark(
                        &st.snapshot,
                        &st.theme,
                        size[0],
                        size[1],
                        scale,
                        false,
                        cfg!(target_os = "windows"),
                    ),
                    None => shape,
                }
            })
    }

    pub(super) fn comp_bar_el(&self, key: String, bg: Color, tip: String) -> El {
        let spec_cell = Rc::clone(&self.comp_spec);
        let rev = Rc::clone(&self.comp_rev);
        el().key(key)
            .w_full()
            .h(6.0)
            .radius(3.0)
            .clip_rounded(3.0)
            .fill(bg)
            .shrink_by(0.0)
            .help(tip)
            .help_delay(0.0)
            .help_side(Side::Top)
            .shape_with_rev(rev, move |size, _, shape| match spec_cell.get() {
                Some(spec) => build_composition_bar_shape(
                    shape,
                    size,
                    spec.heap_frac,
                    spec.trimmed_heap,
                    &spec.theme,
                ),
                None => shape,
            })
    }

    #[cfg(test)]
    pub(crate) fn revs(&self) -> (u64, u64) {
        (self.spark_rev.get(), self.comp_rev.get())
    }

    #[cfg(test)]
    pub(crate) fn comp_heap_frac(&self) -> Option<f32> {
        self.comp_spec.get().and_then(|s| s.heap_frac)
    }
}
