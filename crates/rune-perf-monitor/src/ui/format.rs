//! Numeric, memory, cache, activity, and stage label formatters for [`super::PerfPanel`].
//!
//! Guards against IEEE 754 negative zero (`-0.0`) and never rounds sub-budget percentile values
//! in `[budget - 0.05, budget)` up to the budget threshold.

use std::collections::hash_map::DefaultHasher;
use std::fmt::{self, Write};
use std::hash::{Hash, Hasher};

use rune::FrameStage;
use rune_perf::live::CacheCounts;

use crate::ui::ring::DEFAULT_BUDGET_MS;
use crate::ui::snapshot::BinMetrics;
use crate::{Activity, Capture, StageGroup};

/// `(negative, positive)` zero renderings indexed by decimal places.
const ZEROS: [(&str, &str); 3] = [("-0", "0"), ("-0.0", "0.0"), ("-0.00", "0.00")];

/// Memo keys that hash formatted output verbatim (no negative-zero folding).
const RAW: (&str, &str) = ("", "");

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

    /// Hashes the formatted bytes, folding `neg_zero` into `pos_zero`.
    fn finish(self, (neg_zero, pos_zero): (&str, &str)) -> u64 {
        let slice = &self.buf[..self.len];
        match self.overflow {
            Some(h) => h.finish(),
            None if slice == neg_zero.as_bytes() => hash_bytes(pos_zero.as_bytes()),
            None => hash_bytes(slice),
        }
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

/// Hashes what `write` renders without heap allocation, folding `zeros.0` into `zeros.1`.
fn key(zeros: (&str, &str), write: impl FnOnce(&mut dyn Write) -> fmt::Result) -> u64 {
    let mut f = StackFmt::<48>::new();
    write(&mut f).ok();
    f.finish(zeros)
}

/// Collects what `write` appends into a fresh `String` (writing to a `String` cannot fail).
fn string<R>(write: impl FnOnce(&mut String) -> R) -> String {
    let mut out = String::with_capacity(16);
    write(&mut out);
    out
}

/// Writes `v` to `prec` decimal places, or `—` when absent or non-finite.
fn write_fixed(out: &mut dyn Write, v: Option<f64>, prec: usize) -> fmt::Result {
    match v.filter(|x| x.is_finite()) {
        Some(v) => write!(out, "{v:.prec$}"),
        None => out.write_str("—"),
    }
}

/// Formats `v` to `prec` decimal places, eliminating IEEE 754 negative zero.
fn format_fixed(v: Option<f64>, prec: usize) -> String {
    let s = string(|out| write_fixed(out, v, prec));
    let (neg, pos) = ZEROS[prec];
    if s == neg { pos.to_owned() } else { s }
}

/// Zero-allocation memo key matching [`format_1`] for every `f64` (including binary64 tie edges).
pub(crate) fn format_1_key(v: Option<f64>) -> u64 {
    key(ZEROS[1], |f| write_fixed(f, v, 1))
}

/// Zero-allocation memo key matching [`format_2`] for every `f64` (including binary64 tie edges).
#[cfg(test)]
pub(crate) fn format_2_key(v: Option<f64>) -> u64 {
    key(ZEROS[2], |f| write_fixed(f, v, 2))
}

/// Writes mean UI-thread allocation bytes per frame (`"12 KB/f"` / `"1.4 MB/f"`).
fn write_alloc_mean(out: &mut dyn Write, mean_bytes: Option<f64>) -> fmt::Result {
    match mean_bytes
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|b| b / 1024.0)
    {
        None => out.write_str("—"),
        Some(kb) if kb >= 1024.0 => write!(out, "{:.1} MB/f", kb / 1024.0),
        Some(kb) => write!(out, "{} KB/f", kb.round() as u64),
    }
}

/// Zero-allocation memo key matching [`format_alloc_mean`].
pub(crate) fn format_alloc_mean_key(mean_bytes: Option<f64>) -> u64 {
    key(RAW, |f| write_alloc_mean(f, mean_bytes))
}

/// Clamped hit-rate percentage and coldness of `counts`, or `None` without a finite rate.
fn cache_pct(counts: CacheCounts) -> Option<(f64, bool)> {
    let pct = (counts.hit_rate().filter(|r| r.is_finite())? * 100.0).clamp(0.0, 100.0);
    Some((pct, counts.total() >= 50 && pct < 85.0))
}

/// Zero-allocation memo key matching [`format_cache_pct`].
pub(crate) fn format_cache_pct_key(counts: CacheCounts) -> (u64, bool) {
    match cache_pct(counts) {
        Some((pct, cold)) => (key(RAW, |f| write!(f, "{pct:.1}%")), cold),
        None => (hash_bytes("—".as_bytes()), false),
    }
}

/// Zero-allocation memo key matching [`format_bytes_mb`] with `compact = false`.
pub(crate) fn format_bytes_mb_key(bytes: Option<u64>) -> u64 {
    key(RAW, |f| bytes_mb(f, bytes, false))
}

/// Formats `v` to one decimal place, eliminating IEEE 754 `"-0.0"`.
pub fn format_1(v: Option<f64>) -> String {
    format_fixed(v, 1)
}

/// Formats `v` to two decimal places, eliminating IEEE 754 `"-0.00"`.
pub fn format_2(v: Option<f64>) -> String {
    format_fixed(v, 2)
}

/// Appends a signed MiB/s slope without negative zero directly into `out`.
pub(crate) fn write_signed_rate(out: &mut String, mb_per_sec: Option<f64>, two_decimals: bool) {
    let Some(v) = mb_per_sec.filter(|x| x.is_finite()) else {
        out.push('—');
        return;
    };
    let (start, prec) = (out.len(), if two_decimals { 2 } else { 1 });
    if v > 0.0 {
        out.push('+');
    }
    let num_start = out.len();
    write!(out, "{v:.prec$}").ok();
    if out[num_start..].trim_start_matches('-') == ZEROS[prec].1 {
        out.truncate(start);
        out.push_str(ZEROS[prec].1);
    }
    out.push_str(" MB/s");
}

/// Formats a signed MiB/s slope without negative zero.
pub fn format_signed_rate(mb_per_sec: Option<f64>, two_decimals: bool) -> String {
    string(|out| write_signed_rate(out, mb_per_sec, two_decimals))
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
    let s = if v < budget && (v * 10.0).round() / 10.0 >= budget {
        if (v * 100.0).round() / 100.0 >= budget {
            format!("{:.2}", (v * 100.0).floor() / 100.0)
        } else {
            format!("{v:.2}")
        }
    } else {
        format!("{v:.1}")
    };
    match ZEROS.iter().find(|(neg, _)| *neg == s) {
        Some((_, pos)) => (*pos).to_owned(),
        None => s,
    }
}

/// Appends a signed rest-reclaim delta in MiB directly into `out`.
pub(crate) fn write_rest_drop_mb(out: &mut String, drop_mb: i64) {
    let sign = match drop_mb.signum() {
        1 => "-",
        -1 => "+",
        _ => "",
    };
    write!(out, "{sign}{} MB", drop_mb.unsigned_abs()).ok();
}

/// Formats a signed rest-reclaim delta in MiB (`drop_mb > 0` means RSS dropped -> `"-N MB"`,
/// `drop_mb < 0` means RSS grew -> `"+N MB"`, `0` -> `"0 MB"`).
pub fn format_rest_drop_mb(drop_mb: i64) -> String {
    string(|out| write_rest_drop_mb(out, drop_mb))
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

/// Writes a byte count in MiB/GiB (`compact = true` emits `"142M"` / `"1.2G"`).
fn bytes_mb(out: &mut dyn Write, bytes: Option<u64>, compact: bool) -> fmt::Result {
    let Some(bytes) = bytes else {
        return out.write_str("—");
    };
    let mb = (bytes as f64) / (1024.0 * 1024.0);
    match (mb >= 1024.0, compact) {
        (true, true) => write!(out, "{:.1}G", mb / 1024.0),
        (true, false) => write!(out, "{:.2} GB", mb / 1024.0),
        (false, true) => write!(out, "{}M", mb.round() as u64),
        (false, false) => write!(out, "{} MB", mb.round() as u64),
    }
}

/// Appends a byte count in MiB/GiB directly into `out`.
pub(crate) fn write_bytes_mb(out: &mut String, bytes: Option<u64>, compact: bool) {
    bytes_mb(out, bytes, compact).ok();
}

/// Formats a byte count in MiB/GiB (`compact = true` emits `"142M"` / `"1.2G"`).
pub fn format_bytes_mb(bytes: Option<u64>, compact: bool) -> String {
    string(|out| write_bytes_mb(out, bytes, compact))
}

/// Writes an application memory gauge byte count with KiB/B precision for small caches.
fn bytes_gauge(out: &mut dyn Write, bytes: u64) -> fmt::Result {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        write!(out, "{:.2} GB", b / GIB)
    } else if b >= MIB {
        write!(out, "{:.1} MB", b / MIB)
    } else if b >= KIB {
        write!(out, "{} KB", (b / KIB).round() as u64)
    } else {
        write!(out, "{bytes} B")
    }
}

/// Zero-allocation memo key matching [`format_bytes_gauge`] for every `u64` (including binary64
/// tie edges) while keeping `0` strictly distinct from positive byte counts.
pub(crate) fn format_bytes_gauge_key(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        key(RAW, |f| bytes_gauge(f, bytes)).max(1)
    }
}

/// Appends an application memory gauge byte count directly into `out`.
pub(crate) fn write_bytes_gauge(out: &mut String, bytes: u64) {
    bytes_gauge(out, bytes).ok();
}

/// Formats an application memory gauge byte count with KiB/B precision for small caches.
pub fn format_bytes_gauge(bytes: u64) -> String {
    string(|out| write_bytes_gauge(out, bytes))
}

/// Formats mean UI-thread allocation bytes per frame (`"12 KB/f"` / `"1.4 MB/f"`).
pub fn format_alloc_mean(mean_bytes: Option<f64>) -> String {
    string(|out| write_alloc_mean(out, mean_bytes))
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

/// Rounds a non-negative finite rate to whole hertz (`0` otherwise).
fn whole_hz(hz: f64) -> u64 {
    if hz.is_finite() && hz >= 0.0 {
        hz.round() as u64
    } else {
        0
    }
}

/// Formats window [`Activity`] for header and tape readouts.
pub fn format_activity(activity: Activity, compact: bool) -> String {
    match activity {
        Activity::Rest => "Rest".to_owned(),
        Activity::Idle => "Idle".to_owned(),
        Activity::Active { drawn_hz } if compact => format!("{}Hz", whole_hz(drawn_hz)),
        Activity::Active { drawn_hz } => format!("{} Hz", whole_hz(drawn_hz)),
        Activity::PhantomWake { unchanged_hz: hz } if compact => format!("!{}Hz", whole_hz(hz)),
        Activity::PhantomWake { unchanged_hz: hz } => format!("Wake {} Hz", whole_hz(hz)),
        Activity::Unknown if compact => "…".to_owned(),
        Activity::Unknown => "Warming".to_owned(),
    }
}

/// Formats a [`CacheCounts`] hit rate, returning `(label, is_cold)`.
pub fn format_cache_pct(counts: CacheCounts) -> (String, bool) {
    match cache_pct(counts) {
        Some((pct, cold)) => (format!("{pct:.1}%"), cold),
        None => ("—".to_owned(), false),
    }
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
        FrameStage::Occlude => "Occlude",
        FrameStage::Layers => "Layers",
        FrameStage::View => "View",
        FrameStage::Commit => "Commit",
        FrameStage::Encode => "Encode",
        FrameStage::Submit => "Submit",
        FrameStage::Upload => "Upload",
        FrameStage::Damage => "Damage",
        FrameStage::Runtime => "Runtime",
        FrameStage::Input => "Input",
        FrameStage::Motion => "Motion",
        FrameStage::A11y => "A11y",
        FrameStage::Poll => "Poll",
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
