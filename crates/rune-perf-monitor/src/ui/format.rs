//! Numeric, memory, cache, activity, and stage label formatters for [`super::PerfPanel`].
//!
//! Guards against IEEE 754 negative zero (`-0.0`) and never rounds sub-budget percentile values
//! in `[budget - 0.05, budget)` up to the budget threshold.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use rune::FrameStage;
use rune_perf::live::CacheCounts;

/// Fixed-capacity stack formatter that hashes formatted output without heap allocation, spilling
/// into `DefaultHasher` if an unusually wide value exceeds `N` bytes.
struct StackFmt<const N: usize> {
    buf: [u8; N],
    len: usize,
    overflow: Option<DefaultHasher>,
}

impl<const N: usize> StackFmt<N> {
    #[inline]
    fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
            overflow: None,
        }
    }

    fn finish_normalized(self, neg_zero: &str, pos_zero: &str) -> u64 {
        if let Some(h) = self.overflow {
            return h.finish();
        }
        let mut h = DefaultHasher::new();
        let slice = &self.buf[..self.len];
        if slice == neg_zero.as_bytes() {
            pos_zero.as_bytes().hash(&mut h);
        } else {
            slice.hash(&mut h);
        }
        h.finish()
    }

    fn finish(self) -> u64 {
        if let Some(h) = self.overflow {
            return h.finish();
        }
        let mut h = DefaultHasher::new();
        self.buf[..self.len].hash(&mut h);
        h.finish()
    }
}

impl<const N: usize> std::fmt::Write for StackFmt<N> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        if let Some(h) = self.overflow.as_mut() {
            h.write(bytes);
            return Ok(());
        }
        if self.len + bytes.len() <= N {
            self.buf[self.len..self.len + bytes.len()].copy_from_slice(bytes);
            self.len += bytes.len();
        } else {
            let mut h = DefaultHasher::new();
            h.write(&self.buf[..self.len]);
            h.write(bytes);
            self.overflow = Some(h);
        }
        Ok(())
    }
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

/// Zero-allocation memo key matching [`format_1`] for every `f64` (including binary64 tie edges).
pub(crate) fn format_1_key(v: Option<f64>) -> u64 {
    let Some(v) = v.filter(|x| x.is_finite()) else {
        return hash_bytes("—".as_bytes());
    };
    let mut f = StackFmt::<48>::new();
    write!(&mut f, "{v:.1}").ok();
    f.finish_normalized("-0.0", "0.0")
}

/// Zero-allocation memo key matching [`format_2`] for every `f64` (including binary64 tie edges).
pub(crate) fn format_2_key(v: Option<f64>) -> u64 {
    let Some(v) = v.filter(|x| x.is_finite()) else {
        return hash_bytes("—".as_bytes());
    };
    let mut f = StackFmt::<48>::new();
    write!(&mut f, "{v:.2}").ok();
    f.finish_normalized("-0.00", "0.00")
}

/// Zero-allocation memo key matching [`format_alloc_mean`].
pub(crate) fn format_alloc_mean_key(mean_bytes: Option<f64>) -> u64 {
    let Some(bytes) = mean_bytes.filter(|v| v.is_finite() && *v >= 0.0) else {
        return hash_bytes("—".as_bytes());
    };
    let kb = bytes / 1024.0;
    let mut f = StackFmt::<48>::new();
    if kb >= 1024.0 {
        write!(&mut f, "{:.1} MB/f", kb / 1024.0).ok();
    } else {
        write!(&mut f, "{} KB/f", kb.round() as u64).ok();
    }
    f.finish()
}

/// Zero-allocation memo key matching [`format_cache_pct`].
pub(crate) fn format_cache_pct_key(counts: CacheCounts) -> (u64, bool) {
    let total = counts.total();
    let Some(rate) = counts.hit_rate().filter(|r| r.is_finite()) else {
        return (hash_bytes("—".as_bytes()), false);
    };
    let pct = (rate * 100.0).clamp(0.0, 100.0);
    let cold = total >= 50 && pct < 85.0;
    let mut f = StackFmt::<32>::new();
    write!(&mut f, "{pct:.1}%").ok();
    (f.finish(), cold)
}

/// Zero-allocation memo key matching [`format_bytes_mb`] with `compact = false`.
pub(crate) fn format_bytes_mb_key(bytes: Option<u64>) -> u64 {
    let Some(bytes) = bytes else {
        return hash_bytes("—".as_bytes());
    };
    let mb = (bytes as f64) / (1024.0 * 1024.0);
    let mut f = StackFmt::<48>::new();
    if mb >= 1024.0 {
        let gb = mb / 1024.0;
        write!(&mut f, "{gb:.2} GB").ok();
    } else {
        write!(&mut f, "{} MB", mb.round() as u64).ok();
    }
    f.finish()
}

use crate::ui::ring::DEFAULT_BUDGET_MS;
use crate::ui::snapshot::BinMetrics;
use crate::{Activity, Capture, StageGroup};

/// Formats `v` to one decimal place, eliminating IEEE 754 `"-0.0"`.
pub fn format_1(v: Option<f64>) -> String {
    let Some(v) = v.filter(|x| x.is_finite()) else {
        return "—".to_owned();
    };
    let s = format!("{v:.1}");
    if s == "-0.0" { "0.0".to_owned() } else { s }
}

/// Formats `v` to two decimal places, eliminating IEEE 754 `"-0.00"`.
pub fn format_2(v: Option<f64>) -> String {
    let Some(v) = v.filter(|x| x.is_finite()) else {
        return "—".to_owned();
    };
    let s = format!("{v:.2}");
    if s == "-0.00" { "0.00".to_owned() } else { s }
}

/// Appends a signed MiB/s slope without negative zero directly into `out`.
pub(crate) fn write_signed_rate(out: &mut String, mb_per_sec: Option<f64>, two_decimals: bool) {
    let Some(v) = mb_per_sec.filter(|x| x.is_finite()) else {
        out.push('—');
        return;
    };
    let start = out.len();
    let (zero, neg_zero) = if two_decimals {
        ("0.00", "-0.00")
    } else {
        ("0.0", "-0.0")
    };
    if v > 0.0 {
        out.push('+');
    }
    let num_start = out.len();
    if two_decimals {
        write!(out, "{v:.2}").ok();
    } else {
        write!(out, "{v:.1}").ok();
    }
    if &out[num_start..] == zero || &out[num_start..] == neg_zero {
        out.truncate(start);
        out.push_str(zero);
    }
    out.push_str(" MB/s");
}

/// Formats a signed MiB/s slope without negative zero.
pub fn format_signed_rate(mb_per_sec: Option<f64>, two_decimals: bool) -> String {
    let mut out = String::with_capacity(16);
    write_signed_rate(&mut out, mb_per_sec, two_decimals);
    out
}

/// Formats a quantile bin concisely without rounding sub-budget values up to `budget` or
/// emitting negative zero (`"-0.0"`).
pub fn format_bin_short(bin: Option<BinMetrics>, budget_ms: f64) -> String {
    let Some(bin) = bin.filter(|b| b.lower_ms.is_finite()) else {
        return "—".to_owned();
    };
    let v = if bin.lower_ms <= 0.0 && bin.lower_ms > -0.005 {
        0.0
    } else {
        bin.lower_ms
    };
    if bin.upper_exclusive_ms.is_none() {
        return format!("≥{}", v.round() as i64);
    }
    let budget = if budget_ms.is_finite() && budget_ms > 0.0 {
        budget_ms
    } else {
        f64::from(DEFAULT_BUDGET_MS)
    };
    let rounded_1 = (v * 10.0).round() / 10.0;
    let s = if v < budget && rounded_1 >= budget {
        let rounded_2 = (v * 100.0).round() / 100.0;
        if rounded_2 >= budget {
            let floored = (v * 100.0).floor() / 100.0;
            format!("{floored:.2}")
        } else {
            format!("{v:.2}")
        }
    } else {
        format!("{v:.1}")
    };
    if s == "-0.0" {
        "0.0".to_owned()
    } else if s == "-0.00" {
        "0.00".to_owned()
    } else {
        s
    }
}

/// Appends a signed rest-reclaim delta in MiB directly into `out`.
pub(crate) fn write_rest_drop_mb(out: &mut String, drop_mb: i64) {
    if drop_mb > 0 {
        write!(out, "-{} MB", drop_mb.unsigned_abs()).ok();
    } else if drop_mb < 0 {
        write!(out, "+{} MB", drop_mb.unsigned_abs()).ok();
    } else {
        out.push_str("0 MB");
    }
}

/// Formats a signed rest-reclaim delta in MiB (`drop_mb > 0` means RSS dropped -> `"-N MB"`,
/// `drop_mb < 0` means RSS grew -> `"+N MB"`, `0` -> `"0 MB"`).
pub fn format_rest_drop_mb(drop_mb: i64) -> String {
    let mut out = String::with_capacity(12);
    write_rest_drop_mb(&mut out, drop_mb);
    out
}

/// Formats a quantile bin interval for plain-text summary reports.
pub fn format_bin_range(bin: Option<BinMetrics>) -> String {
    let Some(bin) = bin.filter(|b| b.lower_ms.is_finite()) else {
        return "none".to_owned();
    };
    match bin.upper_exclusive_ms.filter(|u| u.is_finite()) {
        Some(upper) => format!("[{:.2}, {:.2}) ms", bin.lower_ms, upper),
        None => format!(">={:.2} ms", bin.lower_ms),
    }
}

/// Appends a byte count in MiB/GiB directly into `out`.
pub(crate) fn write_bytes_mb(out: &mut String, bytes: Option<u64>, compact: bool) {
    let Some(bytes) = bytes else {
        out.push('—');
        return;
    };
    let mb = (bytes as f64) / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        let gb = mb / 1024.0;
        if compact {
            write!(out, "{gb:.1}G").ok();
        } else {
            write!(out, "{gb:.2} GB").ok();
        }
    } else if compact {
        write!(out, "{}M", mb.round() as u64).ok();
    } else {
        write!(out, "{} MB", mb.round() as u64).ok();
    }
}

/// Formats a byte count in MiB/GiB (`compact = true` emits `"142M"` / `"1.2G"`).
pub fn format_bytes_mb(bytes: Option<u64>, compact: bool) -> String {
    let mut out = String::with_capacity(12);
    write_bytes_mb(&mut out, bytes, compact);
    out
}

/// Appends an application memory gauge byte count directly into `out`.
pub(crate) fn write_bytes_gauge(out: &mut String, bytes: u64) {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        write!(out, "{:.2} GB", b / GIB).ok();
    } else if b >= MIB {
        write!(out, "{:.1} MB", b / MIB).ok();
    } else if b >= KIB {
        write!(out, "{} KB", (b / KIB).round() as u64).ok();
    } else {
        write!(out, "{bytes} B").ok();
    }
}

/// Formats an application memory gauge byte count with KiB/B precision for small caches.
pub fn format_bytes_gauge(bytes: u64) -> String {
    let mut out = String::with_capacity(12);
    write_bytes_gauge(&mut out, bytes);
    out
}

/// Formats mean UI-thread allocation bytes per frame (`"12 KB/f"` / `"1.4 MB/f"`).
pub fn format_alloc_mean(mean_bytes: Option<f64>) -> String {
    let Some(bytes) = mean_bytes.filter(|v| v.is_finite() && *v >= 0.0) else {
        return "—".to_owned();
    };
    let kb = bytes / 1024.0;
    if kb >= 1024.0 {
        format!("{:.1} MB/f", kb / 1024.0)
    } else {
        format!("{} KB/f", kb.round() as u64)
    }
}

/// Formats a [`Capture`] mode as a stable lowercase identifier.
#[inline]
pub const fn capture_label(capture: Capture) -> &'static str {
    match capture {
        Capture::Live => "live",
        Capture::ArmedTrigger => "armed",
        Capture::Frozen => "frozen",
    }
}

/// Formats window [`Activity`] for header and tape readouts.
pub fn format_activity(activity: Activity, compact: bool) -> String {
    match activity {
        Activity::Rest => "Rest".to_owned(),
        Activity::Idle => "Idle".to_owned(),
        Activity::Active { drawn_hz } => {
            let hz = if drawn_hz.is_finite() && drawn_hz >= 0.0 {
                drawn_hz.round() as u64
            } else {
                0
            };
            if compact {
                format!("{hz}Hz")
            } else {
                format!("{hz} Hz")
            }
        }
        Activity::PhantomWake { unchanged_hz } => {
            let hz = if unchanged_hz.is_finite() && unchanged_hz >= 0.0 {
                unchanged_hz.round() as u64
            } else {
                0
            };
            if compact {
                format!("!{hz}Hz")
            } else {
                format!("Wake {hz} Hz")
            }
        }
        Activity::Unknown => {
            if compact {
                "…".to_owned()
            } else {
                "Warming".to_owned()
            }
        }
    }
}

/// Formats a [`CacheCounts`] hit rate, returning `(label, is_cold)`.
pub fn format_cache_pct(counts: CacheCounts) -> (String, bool) {
    let total = counts.total();
    let Some(rate) = counts.hit_rate().filter(|r| r.is_finite()) else {
        return ("—".to_owned(), false);
    };
    let pct = (rate * 100.0).clamp(0.0, 100.0);
    let cold = total >= 50 && pct < 85.0;
    (format!("{pct:.1}%"), cold)
}

/// Human-readable label for a [`FrameStage`].
pub fn stage_pretty_label(stage: FrameStage) -> &'static str {
    match stage {
        FrameStage::SystemFontFallback => "Font fallback",
        FrameStage::GlyphAtlas => "Glyph atlas",
        FrameStage::TextWarm => "Text warm",
        FrameStage::Text => "Text",
        FrameStage::Layout => "Layout",
        FrameStage::Apply => "Apply",
        FrameStage::Paint => "Paint",
        FrameStage::View => "View",
        FrameStage::Commit => "Commit",
        FrameStage::Encode => "Encode",
        FrameStage::Submit => "Submit",
        FrameStage::Upload => "Upload",
        FrameStage::Runtime => "Runtime",
        FrameStage::Redraw => "Redraw",
        FrameStage::DisplayLink => "Display link",
        FrameStage::Acquire => "Acquire",
        FrameStage::Present => "Present",
        _ => "Other",
    }
}

/// Canonical stage-group key for a [`FrameStage`].
pub fn stage_to_group_key(stage: FrameStage) -> &'static str {
    match crate::default_stage_group(stage) {
        StageGroup::Host => "host",
        StageGroup::View => "view",
        StageGroup::Layout => "layout",
        StageGroup::Text => "text",
        StageGroup::Paint => "paint",
        StageGroup::EncodeSubmit => "encodeSubmit",
        StageGroup::Pacing => "pacing",
        StageGroup::Other => "other",
    }
}

/// Human-readable label for a canonical stage-group key.
pub fn group_label(key: &str) -> &'static str {
    match key {
        "host" => "Runtime",
        "text" => "Text",
        "layout" => "Layout",
        "paint" => "Paint",
        "view" => "View",
        "encodeSubmit" => "Encode",
        "pacing" => "Pacing",
        "other" => "Other",
        "unattributed" => "Unattributed",
        _ => "Other",
    }
}

/// Appends a host-supplied span duration in microseconds as concise milliseconds into `out`.
pub(crate) fn write_span_us(out: &mut String, us: u64) {
    let ms = (us as f64) / 1_000.0;
    if ms >= 10.0 {
        write!(out, "{ms:.1} ms").ok();
    } else {
        write!(out, "{ms:.2} ms").ok();
    }
}

/// Formats a host-supplied span duration in microseconds as concise milliseconds.
pub fn format_span_us(us: u64) -> String {
    let mut out = String::with_capacity(12);
    write_span_us(&mut out, us);
    out
}
