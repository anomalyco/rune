//! RGBA/PNG pixel diff metrics, configurable tolerances, per-op coverage tables, and GM runners.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};

use rune_image::{ImageError, encode_png_rgba8, png_rgba_bytes_srgb};
use rune_paint::premul_to_straight_rgba;

use crate::lower::{PlaybackOptions, lower};
use crate::record::{ALL_OP_KINDS, Picture};

/// Tightly packed premultiplied sRGB RGBA8 pixel buffer (`width * height * 4` bytes, top-down).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaBuffer {
    /// Creates a zeroed (transparent black) buffer.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize).saturating_mul(height as usize).saturating_mul(4);
        Self { width, height, pixels: vec![0u8; len] }
    }

    /// Converts a tightly packed premultiplied BGRA8 buffer (such as `rune-cpu-boot` output)
    /// into premultiplied RGBA8 in place.
    pub fn from_bgra(width: u32, height: u32, mut bgra: Vec<u8>) -> Self {
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Self { width, height, pixels: bgra }
    }

    /// Converts a straight-alpha sRGB RGBA8 buffer into premultiplied RGBA8.
    pub fn from_straight_rgba(width: u32, height: u32, straight: &[u8]) -> Result<Self, DiffError> {
        let need = expected_len(width, height)?;
        if straight.len() != need {
            return Err(DiffError::InvalidLength { expected: need, actual: straight.len() });
        }
        let mut out = vec![0u8; need];
        for (s, d) in straight.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            let a = u16::from(s[3]);
            d[0] = ((u16::from(s[0]) * a + 127) / 255) as u8;
            d[1] = ((u16::from(s[1]) * a + 127) / 255) as u8;
            d[2] = ((u16::from(s[2]) * a + 127) / 255) as u8;
            d[3] = s[3];
        }
        Ok(Self { width, height, pixels: out })
    }

    /// Returns the `[r, g, b, a]` pixel at `(x, y)`, or `None` when out of bounds.
    #[inline]
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        let s = self.pixels.get(at..at + 4)?;
        Some([s[0], s[1], s[2], s[3]])
    }

    /// Returns a straight-alpha sRGB RGBA8 copy suitable for PNG encoding.
    pub fn to_straight_rgba(&self) -> Vec<u8> {
        let mut out = self.pixels.clone();
        premul_to_straight_rgba(&mut out, false, false);
        out
    }

    /// Encodes this buffer as a straight-alpha sRGB RGBA8 PNG using `rune-image`.
    pub fn encode_png(&self) -> Result<Vec<u8>, ImageError> {
        let straight = self.to_straight_rgba();
        encode_png_rgba8(self.width, self.height, &straight)
    }

    /// Decodes a straight-alpha sRGB PNG into a premultiplied RGBA8 [`RgbaBuffer`].
    pub fn decode_png(bytes: &[u8]) -> Result<Self, DiffError> {
        let (w, h, straight) = png_rgba_bytes_srgb(bytes).ok_or(DiffError::InvalidPng)?;
        Self::from_straight_rgba(w, h, &straight)
    }

    /// Counts pixels with at least one non-zero channel.
    pub fn non_zero_pixels(&self) -> usize {
        self.pixels
            .chunks_exact(4)
            .filter(|p| p[0] != 0 || p[1] != 0 || p[2] != 0 || p[3] != 0)
            .count()
    }
}

/// Pass/fail thresholds for [`compare_rgba`] and [`compare_png`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    /// Maximum allowed absolute difference per RGBA channel (`0..=255`) before a pixel is counted
    /// as an outlier.
    pub max_channel_delta: u8,
    /// Maximum allowed fraction (`0.0..=1.0`) of pixels exceeding `max_channel_delta`.
    pub max_outlier_fraction: f64,
    /// Maximum allowed mean absolute error across all RGBA channels (`0.0..=255.0`).
    pub max_mean_error: f64,
}

impl Default for Tolerance {
    #[inline]
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Tolerance {
    /// Bit-exact comparison (zero delta on every channel).
    pub const EXACT: Self =
        Self { max_channel_delta: 0, max_outlier_fraction: 0.0, max_mean_error: 0.0 };

    /// Default CPU-vs-GPU tolerance allowing ±2 LSB rounding and up to 0.5% AA-edge outliers.
    pub const DEFAULT: Self =
        Self { max_channel_delta: 2, max_outlier_fraction: 0.005, max_mean_error: 0.5 };

    /// Creates a tolerance with `max_channel_delta` and `max_outlier_fraction` (and a generous
    /// default `max_mean_error` of `255.0`).
    #[inline]
    pub const fn new(max_channel_delta: u8, max_outlier_fraction: f64) -> Self {
        Self { max_channel_delta, max_outlier_fraction, max_mean_error: 255.0 }
    }

    #[inline]
    pub const fn with_max_mean_error(mut self, max_mean_error: f64) -> Self {
        self.max_mean_error = max_mean_error;
        self
    }
}

/// Error returned when two buffers or a reference PNG cannot be compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffError {
    DimensionMismatch { expected: (u32, u32), actual: (u32, u32) },
    InvalidLength { expected: usize, actual: usize },
    InvalidPng,
    Overflow,
}

impl fmt::Display for DiffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DimensionMismatch { expected, actual } => {
                write!(f, "dimension mismatch: expected {expected:?}, got {actual:?}")
            }
            Self::InvalidLength { expected, actual } => {
                write!(f, "buffer length mismatch: expected {expected} bytes, got {actual}")
            }
            Self::InvalidPng => f.write_str("failed to decode reference PNG"),
            Self::Overflow => f.write_str("image dimensions overflow usize"),
        }
    }
}

impl std::error::Error for DiffError {}

/// Summary of a pixel-by-pixel RGBA8 comparison.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DiffMetrics {
    pub width: u32,
    pub height: u32,
    pub total_pixels: usize,
    pub differing_pixels: usize,
    pub outlier_pixels: usize,
    pub outlier_fraction: f64,
    pub max_channel_delta: u8,
    pub max_delta_per_channel: [u8; 4],
    pub mean_channel_error: f64,
    pub mean_pixel_max_error: f64,
    pub worst_pixel: Option<(u32, u32)>,
    pub passed: bool,
}

fn expected_len(w: u32, h: u32) -> Result<usize, DiffError> {
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or(DiffError::Overflow)
}

fn validate_pair(expected: &RgbaBuffer, actual: &RgbaBuffer) -> Result<usize, DiffError> {
    if (expected.width, expected.height) != (actual.width, actual.height) {
        return Err(DiffError::DimensionMismatch {
            expected: (expected.width, expected.height),
            actual: (actual.width, actual.height),
        });
    }
    let need = expected_len(expected.width, expected.height)?;
    if expected.pixels.len() != need {
        return Err(DiffError::InvalidLength { expected: need, actual: expected.pixels.len() });
    }
    if actual.pixels.len() != need {
        return Err(DiffError::InvalidLength { expected: need, actual: actual.pixels.len() });
    }
    Ok(need)
}

/// Compares two RGBA8 buffers against `tolerance`.
pub fn compare_rgba(
    expected: &RgbaBuffer,
    actual: &RgbaBuffer,
    tolerance: Tolerance,
) -> Result<DiffMetrics, DiffError> {
    validate_pair(expected, actual)?;
    let total = (expected.width as usize) * (expected.height as usize);
    let mut differing = 0usize;
    let mut outliers = 0usize;
    let mut max_delta = 0u8;
    let mut max_ch = [0u8; 4];
    let mut sum_ch = 0u64;
    let mut sum_px_max = 0u64;
    let mut worst = None;
    let w = expected.width.max(1) as usize;

    for (idx, (e, a)) in expected
        .pixels
        .chunks_exact(4)
        .zip(actual.pixels.chunks_exact(4))
        .enumerate()
    {
        let mut px_max = 0u8;
        for c in 0..4 {
            let d = e[c].abs_diff(a[c]);
            sum_ch += u64::from(d);
            if d > max_ch[c] {
                max_ch[c] = d;
            }
            if d > px_max {
                px_max = d;
            }
        }
        sum_px_max += u64::from(px_max);
        if px_max > 0 {
            differing += 1;
        }
        if px_max > tolerance.max_channel_delta {
            outliers += 1;
        }
        if px_max > max_delta {
            max_delta = px_max;
            worst = Some(((idx % w) as u32, (idx / w) as u32));
        }
    }

    let (outlier_fraction, mean_channel_error, mean_pixel_max_error) = if total == 0 {
        (0.0, 0.0, 0.0)
    } else {
        (
            outliers as f64 / total as f64,
            sum_ch as f64 / (total as f64 * 4.0),
            sum_px_max as f64 / total as f64,
        )
    };
    let passed = outlier_fraction <= tolerance.max_outlier_fraction
        && mean_channel_error <= tolerance.max_mean_error;
    Ok(DiffMetrics {
        width: expected.width,
        height: expected.height,
        total_pixels: total,
        differing_pixels: differing,
        outlier_pixels: outliers,
        outlier_fraction,
        max_channel_delta: max_delta,
        max_delta_per_channel: max_ch,
        mean_channel_error,
        mean_pixel_max_error,
        worst_pixel: worst,
        passed,
    })
}

/// Decodes a reference straight-alpha sRGB PNG, premultiplies it, and compares against `actual`.
pub fn compare_png(
    reference_png: &[u8],
    actual: &RgbaBuffer,
    tolerance: Tolerance,
) -> Result<DiffMetrics, DiffError> {
    let expected = RgbaBuffer::decode_png(reference_png)?;
    compare_rgba(&expected, actual, tolerance)
}

/// Decodes a reference straight-alpha sRGB PNG and compares directly in straight-alpha RGBA8.
pub fn compare_png_straight(
    reference_png: &[u8],
    actual: &RgbaBuffer,
    tolerance: Tolerance,
) -> Result<DiffMetrics, DiffError> {
    let (w, h, pixels) = png_rgba_bytes_srgb(reference_png).ok_or(DiffError::InvalidPng)?;
    let expected = RgbaBuffer { width: w, height: h, pixels };
    let actual_straight = RgbaBuffer {
        width: actual.width,
        height: actual.height,
        pixels: actual.to_straight_rgba(),
    };
    compare_rgba(&expected, &actual_straight, tolerance)
}

/// Produces an opaque RGBA8 visualization highlighting pixels exceeding `max_channel_delta` in
/// bright magenta/red and within-tolerance differences in dim amber.
pub fn diff_heatmap(
    expected: &RgbaBuffer,
    actual: &RgbaBuffer,
    max_channel_delta: u8,
) -> Result<RgbaBuffer, DiffError> {
    let need = validate_pair(expected, actual)?;
    let mut out = vec![0u8; need];
    for ((e, a), d) in expected
        .pixels
        .chunks_exact(4)
        .zip(actual.pixels.chunks_exact(4))
        .zip(out.chunks_exact_mut(4))
    {
        let m = e[0]
            .abs_diff(a[0])
            .max(e[1].abs_diff(a[1]))
            .max(e[2].abs_diff(a[2]))
            .max(e[3].abs_diff(a[3]));
        if m == 0 {
            let lum = ((u16::from(e[0]) + u16::from(e[1]) + u16::from(e[2])) / 12) as u8;
            d.copy_from_slice(&[lum, lum, lum, 255]);
        } else if m <= max_channel_delta {
            d.copy_from_slice(&[180, 140, 40, 255]);
        } else {
            let boost = m.saturating_mul(4).max(128);
            d.copy_from_slice(&[255, 255u8.saturating_sub(boost), boost, 255]);
        }
    }
    Ok(RgbaBuffer { width: expected.width, height: expected.height, pixels: out })
}

/// A named golden-master (GM) conformance scene.
#[derive(Clone, Copy)]
pub struct GmScene {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub tolerance: Tolerance,
    pub build: fn() -> Picture,
}

impl fmt::Debug for GmScene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GmScene")
            .field("name", &self.name)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("tolerance", &self.tolerance)
            .finish()
    }
}

/// Per-scene conformance result.
#[derive(Clone, Debug)]
pub struct GmResult {
    pub name: &'static str,
    pub metrics: DiffMetrics,
    pub op_counts: BTreeMap<&'static str, usize>,
    pub cpu_record_ms: Option<f64>,
    pub gpu_ms: Option<f64>,
}

/// Aggregated per-op coverage and error row across a [`ConformanceReport`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpCoverageRow {
    pub op: &'static str,
    pub total_calls: usize,
    pub scenes: usize,
    pub max_channel_delta: u8,
    pub mean_channel_error: f64,
}

/// Full conformance report with per-scene metrics and per-op coverage.
#[derive(Clone, Debug)]
pub struct ConformanceReport {
    pub results: Vec<GmResult>,
    pub coverage: Vec<OpCoverageRow>,
}

impl ConformanceReport {
    /// Builds a report and computes per-op coverage across [`ALL_OP_KINDS`].
    pub fn from_results(results: Vec<GmResult>) -> Self {
        let mut coverage = Vec::with_capacity(ALL_OP_KINDS.len());
        for &op in ALL_OP_KINDS {
            let mut total_calls = 0usize;
            let mut scenes = 0usize;
            let mut max_delta = 0u8;
            let mut mean_sum = 0.0_f64;
            for r in &results {
                if let Some(&n) = r.op_counts.get(op)
                    && n > 0
                {
                    total_calls += n;
                    scenes += 1;
                    max_delta = max_delta.max(r.metrics.max_channel_delta);
                    mean_sum += r.metrics.mean_channel_error;
                }
            }
            coverage.push(OpCoverageRow {
                op,
                total_calls,
                scenes,
                max_channel_delta: max_delta,
                mean_channel_error: if scenes > 0 { mean_sum / scenes as f64 } else { 0.0 },
            });
        }
        Self { results, coverage }
    }

    /// Returns `true` when every scene in the report passed its tolerance.
    pub fn all_passed(&self) -> bool {
        self.results.iter().all(|r| r.metrics.passed)
    }

    /// Returns all [`ALL_OP_KINDS`] entries with zero recorded calls across the suite.
    pub fn uncovered_ops(&self) -> Vec<&'static str> {
        self.coverage.iter().filter(|r| r.total_calls == 0).map(|r| r.op).collect()
    }

    /// Formats the per-scene results and per-op coverage as GitHub-flavored Markdown tables.
    pub fn to_markdown_table(&self) -> String {
        let mut s = String::new();
        s.push_str("| Scene | Size | Pass | Max Δ | Mean Δ | Outliers | GPU ms |\n");
        s.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: |\n");
        for r in &self.results {
            let m = r.metrics;
            let gpu = r.gpu_ms.map_or_else(|| "—".to_string(), |v| format!("{v:.3}"));
            writeln!(
                s,
                "| `{}` | {}×{} | {} | {} | {:.4} | {}/{} ({:.2}%) | {} |",
                r.name,
                m.width,
                m.height,
                if m.passed { "PASS" } else { "FAIL" },
                m.max_channel_delta,
                m.mean_channel_error,
                m.outlier_pixels,
                m.total_pixels,
                m.outlier_fraction * 100.0,
                gpu,
            )
            .ok();
        }
        s.push_str("\n| Op | Calls | Scenes | Max Δ | Mean Δ |\n");
        s.push_str("| --- | ---: | ---: | ---: | ---: |\n");
        for c in &self.coverage {
            writeln!(
                s,
                "| `{}` | {} | {} | {} | {:.4} |",
                c.op, c.total_calls, c.scenes, c.max_channel_delta, c.mean_channel_error
            )
            .ok();
        }
        s
    }
}

/// Renders each scene on the CPU and compares it against caller-supplied reference PNG bytes.
pub fn run_cpu_against_pngs(
    scenes: &[GmScene],
    mut load_png: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<ConformanceReport, String> {
    let mut results = Vec::with_capacity(scenes.len());
    for scene in scenes {
        let pic = (scene.build)();
        let mut frame = lower(&pic, &PlaybackOptions::new(scene.width, scene.height));
        let actual = frame
            .render_cpu()
            .map_err(|e| format!("{}: CPU render failed: {e:?}", scene.name))?;
        let png = load_png(scene.name)?;
        let metrics = compare_png(&png, &actual, scene.tolerance)
            .map_err(|e| format!("{}: PNG compare failed: {e}", scene.name))?;
        results.push(GmResult {
            name: scene.name,
            metrics,
            op_counts: frame.op_counts,
            cpu_record_ms: None,
            gpu_ms: None,
        });
    }
    Ok(ConformanceReport::from_results(results))
}

/// Renders each scene on both CPU (`rune-cpu-boot` with `software_effects(true)`) and GPU
/// (`GpuPlayer`) and returns a [`ConformanceReport`] comparing GPU against CPU.
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub fn run_cpu_vs_gpu(
    scenes: &[GmScene],
    gpu: &mut crate::gpu::GpuPlayer,
) -> Result<ConformanceReport, String> {
    let mut results = Vec::with_capacity(scenes.len());
    for scene in scenes {
        let pic = (scene.build)();
        let mut frame = lower(&pic, &PlaybackOptions::new(scene.width, scene.height));
        let cpu_img = frame
            .render_cpu()
            .map_err(|e| format!("{}: CPU render failed: {e:?}", scene.name))?;
        let gpu_frame = gpu.render(&mut frame);
        let metrics = compare_rgba(&cpu_img, &gpu_frame.image, scene.tolerance)
            .map_err(|e| format!("{}: compare failed: {e}", scene.name))?;
        results.push(GmResult {
            name: scene.name,
            metrics,
            op_counts: frame.op_counts,
            cpu_record_ms: Some(gpu_frame.report.cpu_record_ms),
            gpu_ms: gpu_frame.report.gpu_ms,
        });
    }
    Ok(ConformanceReport::from_results(results))
}
