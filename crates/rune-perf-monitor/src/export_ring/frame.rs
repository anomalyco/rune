use std::time::Duration;

use rune::FrameOutcome;
use rune_present::{FrameExecPath, FramePacingCode};

use crate::spans::{EXPORT_TOP_SPANS, HostSpanEntry, MAX_HOST_SPANS, nanos_to_us_round_u64};
use crate::stages::EXPORT_STAGE_COUNT;

/// Export frame flag: exclusive Rune [`rune::FrameStage`] timings are valid.
pub const EXPORT_FLAG_STAGE_VALID: u16 = 1 << 0;
/// Export frame flag: host sub-span attribution is valid.
pub const EXPORT_FLAG_HOST_VALID: u16 = 1 << 1;
/// Export frame flag: frame work met or exceeded the configured work budget.
pub const EXPORT_FLAG_BREACH: u16 = 1 << 2;
/// Export frame flag: frame triggered an armed capture freeze.
pub const EXPORT_FLAG_TRIGGER_HIT: u16 = 1 << 3;
/// Export frame flag: UI-thread allocation counters (`ui_alloc_bytes`, `ui_alloc_count`) were recorded.
pub const EXPORT_FLAG_HAS_ALLOC: u16 = 1 << 4;
/// Export frame flag: at least one packed duration, allocation, or system-table field saturated.
pub const EXPORT_FLAG_SATURATED: u16 = 1 << 5;
/// Export frame flag: per-frame GPU workload counters (`draw_calls`, `render_passes`) were recorded.
pub const EXPORT_FLAG_HAS_GPU_STATS: u16 = 1 << 6;

/// Sentinel for absent `Option<u32>` microsecond fields on [`ExportFrame`].
const NONE_US: u32 = u32::MAX;
/// Sentinel for absent 24-bit `Option<u32>` microsecond fields (`gpu_us`, `present_wait_us`, `present_dt_us`).
const NONE_U24: u32 = 0x00FF_FFFF;
/// Maximum representable 24-bit optional microsecond value (`16,777,214 us` ≈ `16.777 s`).
const MAX_OPT_U24_US: u32 = 0x00FF_FFFE;
/// Sentinel for absent `damage_pct` (`0..=100` are valid).
const NONE_DAMAGE_PCT: u8 = u8::MAX;
/// Sentinel for absent `target_lag_ten_us` (`i16::MIN` = `None`; valid range ±327.67 ms in 10 us units).
const NONE_LAG_TEN_US: i16 = i16::MIN;
/// Maximum 23-bit microsecond value per packed host span (`8,388,607 us` ≈ `8.389 s`).
const MAX_HOST_SPAN_US: u32 = (1 << 23) - 1;
/// Maximum 24-bit microsecond value for packed stage and scalar fields (`16,777,215 us` ≈ `16.777 s`).
const MAX_U24_US: u32 = 0x00FF_FFFF;
/// Maximum representable 4-bit paint-pass count.
const MAX_PAINT_PASSES: u8 = 0x0F;

const _: () = assert!(EXPORT_STAGE_COUNT == 25);
const _: () = assert!(EXPORT_STAGE_COUNT <= 32);
const _: () = assert!(MAX_HOST_SPANS <= 16);

#[inline]
fn encode_opt_us(v: Option<u32>, saturated: &mut bool) -> u32 {
    match v {
        Some(us) => {
            if us == NONE_US {
                *saturated = true;
                NONE_US - 1
            } else {
                us
            }
        }
        None => NONE_US,
    }
}

#[inline]
pub(crate) fn opt_dur_to_us(d: Option<Duration>, saturated: &mut bool) -> Option<u32> {
    d.map(|dur| {
        let us = nanos_to_us_round_u64(dur.as_nanos());
        if us >= u64::from(NONE_US) {
            *saturated = true;
            NONE_US - 1
        } else {
            us as u32
        }
    })
}

#[inline]
fn pack_u24(v: u32, saturated: &mut bool) -> [u8; 3] {
    let c = if v > MAX_U24_US {
        *saturated = true;
        MAX_U24_US
    } else {
        v
    };
    [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}

#[inline]
fn unpack_u24(b: [u8; 3]) -> u32 {
    u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16)
}

#[inline]
fn encode_opt_u24(v: Option<u32>, saturated: &mut bool) -> [u8; 3] {
    let raw = match v {
        Some(us) => {
            if us > MAX_OPT_U24_US {
                *saturated = true;
                MAX_OPT_U24_US
            } else {
                us
            }
        }
        None => NONE_U24,
    };
    [raw as u8, (raw >> 8) as u8, (raw >> 16) as u8]
}

#[inline]
fn decode_opt_u24(b: [u8; 3]) -> Option<u32> {
    let raw = unpack_u24(b);
    (raw != NONE_U24).then_some(raw)
}

#[inline]
fn encode_opt_lag_ten_us(v: Option<i32>, saturated: &mut bool) -> i16 {
    let Some(us) = v else {
        return NONE_LAG_TEN_US;
    };
    let rounded = if us >= 0 {
        (i64::from(us) + 5) / 10
    } else {
        (i64::from(us) - 5) / 10
    };
    if rounded < i64::from(i16::MIN + 1) {
        *saturated = true;
        i16::MIN + 1
    } else if rounded > i64::from(i16::MAX) {
        *saturated = true;
        i16::MAX
    } else {
        rounded as i16
    }
}

#[inline]
fn pack_paint_pacing(paint_passes: u8, pacing_code: FramePacingCode, saturated: &mut bool) -> u8 {
    let passes = if paint_passes > MAX_PAINT_PASSES {
        *saturated = true;
        MAX_PAINT_PASSES
    } else {
        paint_passes
    };
    (passes << 4) | (pacing_code.as_u8() & 0x0F)
}

#[inline]
fn pack_host_span(e: HostSpanEntry, saturated: &mut bool) -> u32 {
    let us = if e.us > MAX_HOST_SPAN_US {
        *saturated = true;
        MAX_HOST_SPAN_US
    } else {
        e.us
    };
    (u32::from(e.stage_idx & 0x1F) << 27) | (u32::from(e.span_id & 0x0F) << 23) | us
}

#[inline]
fn unpack_host_span(raw: u32) -> HostSpanEntry {
    HostSpanEntry {
        stage_idx: ((raw >> 27) & 0x1F) as u8,
        span_id: ((raw >> 23) & 0x0F) as u8,
        us: raw & MAX_HOST_SPAN_US,
    }
}

/// Interns an optional static string into `table`, returning `0` for `None` or a 1-based
/// index (`1..=255`). Sets `*saturated` and returns `0` if `table` already holds 255 names.
pub(crate) fn intern_top_system_into(
    table: &mut Vec<&'static str>,
    name: Option<&'static str>,
    saturated: &mut bool,
) -> u8 {
    let Some(name) = name else { return 0 };
    if let Some(pos) = table.iter().position(|&s| s == name) {
        return (pos + 1) as u8;
    }
    if table.len() >= usize::from(u8::MAX) {
        *saturated = true;
        return 0;
    }
    table.push(name);
    table.len() as u8
}

/// Unpacked inputs for constructing a compact [`ExportFrame`].
pub(crate) struct ExportFrameParts {
    pub(crate) seq: u64,
    pub(crate) at_us: u64,
    pub(crate) outcome: FrameOutcome,
    pub(crate) work_us: Option<u32>,
    pub(crate) pacing_us: u32,
    pub(crate) input_to_frame_us: Option<u32>,
    pub(crate) poll_count: u16,
    pub(crate) flags: u16,
    pub(crate) ui_alloc_bytes: u64,
    pub(crate) ui_alloc_count: u32,
    pub(crate) ui_net_alloc_bytes: i64,
    pub(crate) stages_us: [u32; EXPORT_STAGE_COUNT],
    pub(crate) host_spans: [HostSpanEntry; EXPORT_TOP_SPANS],
    pub(crate) host_span_len: u8,
    pub(crate) omitted_host_us: u32,
    pub(crate) runtime_uninstrumented_us: u32,
    pub(crate) top_system_idx: u8,
    pub(crate) top_system_us: u32,
    pub(crate) gpu_us: Option<u32>,
    pub(crate) draw_calls: u16,
    pub(crate) render_passes: u8,
    pub(crate) damage_pct: Option<u8>,
    pub(crate) exec_path: FrameExecPath,
    pub(crate) whole_why_idx: u8,
    pub(crate) paint_passes: u8,
    pub(crate) pacing_code: FramePacingCode,
    pub(crate) present_wait_us: Option<u32>,
    pub(crate) present_dt_us: Option<u32>,
    pub(crate) target_lag_us: Option<i32>,
}

/// Compact microsecond record retained inside the lazy rolling export ring (`== 184 B`, 0 padding).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExportFrame {
    pub seq: u64,
    /// Elapsed microseconds since the monitor's monotonic epoch timestamp.
    pub at_us: u64,
    /// Signed UI-thread net retained bytes (`alloc - dealloc`), valid when [`Self::has_alloc`].
    ui_net_alloc_bytes_raw: i64,
    /// Measured CPU frame work (`update + encode`) in microseconds (`NONE_US` = `None`).
    work_us_raw: u32,
    /// Input-to-frame latency in microseconds (`NONE_US` = `None`).
    input_to_frame_us_raw: u32,
    /// Valid only when [`Self::has_alloc`] is true (saturated at `u32::MAX` ≈ 4 GiB/frame).
    ui_alloc_bytes_raw: u32,
    /// Valid only when [`Self::has_alloc`] is true.
    pub ui_alloc_count: u32,
    /// Top non-zero exclusive host sub-span entries packed as `(stage_idx:5 | span_id:4 | us:23)`.
    host_spans_packed: [u32; EXPORT_TOP_SPANS],
    pub poll_count: u16,
    /// Bitmask of `EXPORT_FLAG_*` constants.
    pub flags: u16,
    /// GPU draw calls encoded during this frame (valid when [`Self::has_gpu_stats`] is true).
    draw_calls_raw: u16,
    /// Signed scanout target lag in 10-microsecond units (`i16::MIN` = `None`).
    target_lag_ten_us: i16,
    pub outcome: FrameOutcome,
    /// Number of populated entries in [`Self::host_spans_iter`] (`0..=EXPORT_TOP_SPANS`).
    pub host_span_len: u8,
    /// 1-based index into the ring/export `top_systems` table (`0` = `None`).
    top_system_idx: u8,
    /// GPU render passes encoded during this frame (valid when [`Self::has_gpu_stats`] is true).
    render_passes_raw: u8,
    /// Surface damage percentage `0..=100` (`NONE_DAMAGE_PCT` = `None`).
    damage_pct_raw: u8,
    /// Canonical [`FrameExecPath`] discriminant.
    exec_path_raw: u8,
    /// 1-based index into the ring/export `whole_reasons` table (`0` = `None`).
    whole_why_idx: u8,
    /// Packed `(paint_passes:4 << 4) | (pacing_code:4)`.
    paint_pacing_packed: u8,
    /// Async hardware GPU render time in 24-bit microseconds (`NONE_U24` = `None`).
    gpu_us_raw: [u8; 3],
    /// Total pacing call time (`DisplayLink + Acquire + Present`) in 24-bit microseconds.
    pacing_us_raw: [u8; 3],
    /// Sum of non-zero measured host sub-span entries beyond [`EXPORT_TOP_SPANS`], in 24-bit us.
    omitted_host_us_raw: [u8; 3],
    /// Rounded residual `(runtime_stage_ns - runtime_attributed_ns)` in 24-bit microseconds.
    runtime_uninstrumented_us_raw: [u8; 3],
    /// Rounded duration of the resolved top system in 24-bit microseconds.
    top_system_us_raw: [u8; 3],
    /// Elapsed CPU wait from submit (`at`) to `present_returned` in 24-bit us (`NONE_U24` = `None`).
    present_wait_us_raw: [u8; 3],
    /// Async scanout-to-scanout delta in 24-bit microseconds (`NONE_U24` = `None`).
    present_dt_us_raw: [u8; 3],
    /// Exclusive Rune [`rune::FrameStage`] durations packed as 25 × 24-bit microsecond slots (`<= 16.78 s`).
    stages_us_raw: [[u8; 3]; EXPORT_STAGE_COUNT],
}
const _: () = assert!(std::mem::size_of::<ExportFrame>() <= 184);

impl ExportFrame {
    pub(crate) fn from_parts(p: ExportFrameParts) -> Self {
        let mut saturated = (p.flags & EXPORT_FLAG_SATURATED) != 0;
        let span_len = usize::from(p.host_span_len).min(EXPORT_TOP_SPANS);
        let mut host_spans_packed = [0u32; EXPORT_TOP_SPANS];
        for (dst, &src) in host_spans_packed[..span_len]
            .iter_mut()
            .zip(&p.host_spans[..span_len])
        {
            *dst = pack_host_span(src, &mut saturated);
        }
        let mut stages_us_raw = [[0u8; 3]; EXPORT_STAGE_COUNT];
        for (dst, &us) in stages_us_raw.iter_mut().zip(p.stages_us.iter()) {
            *dst = pack_u24(us, &mut saturated);
        }
        let ui_alloc_bytes_raw = if p.ui_alloc_bytes > u64::from(u32::MAX) {
            saturated = true;
            u32::MAX
        } else {
            p.ui_alloc_bytes as u32
        };
        let work_us_raw = encode_opt_us(p.work_us, &mut saturated);
        let input_to_frame_us_raw = encode_opt_us(p.input_to_frame_us, &mut saturated);
        let pacing_us_raw = pack_u24(p.pacing_us, &mut saturated);
        let omitted_host_us_raw = pack_u24(p.omitted_host_us, &mut saturated);
        let runtime_uninstrumented_us_raw = pack_u24(p.runtime_uninstrumented_us, &mut saturated);
        let top_system_us_raw = pack_u24(p.top_system_us, &mut saturated);
        let gpu_us_raw = encode_opt_u24(p.gpu_us, &mut saturated);
        let present_wait_us_raw = encode_opt_u24(p.present_wait_us, &mut saturated);
        let present_dt_us_raw = encode_opt_u24(p.present_dt_us, &mut saturated);
        let target_lag_ten_us = encode_opt_lag_ten_us(p.target_lag_us, &mut saturated);
        let damage_pct_raw = p.damage_pct.map_or(NONE_DAMAGE_PCT, |pct| pct.min(100));
        let paint_pacing_packed = pack_paint_pacing(p.paint_passes, p.pacing_code, &mut saturated);
        let mut flags = p.flags;
        if saturated {
            flags |= EXPORT_FLAG_SATURATED;
        }
        Self {
            seq: p.seq,
            at_us: p.at_us,
            ui_net_alloc_bytes_raw: p.ui_net_alloc_bytes,
            work_us_raw,
            input_to_frame_us_raw,
            ui_alloc_bytes_raw,
            ui_alloc_count: p.ui_alloc_count,
            host_spans_packed,
            poll_count: p.poll_count,
            flags,
            draw_calls_raw: p.draw_calls,
            target_lag_ten_us,
            outcome: p.outcome,
            host_span_len: span_len as u8,
            top_system_idx: p.top_system_idx,
            render_passes_raw: p.render_passes,
            damage_pct_raw,
            exec_path_raw: p.exec_path.as_u8(),
            whole_why_idx: p.whole_why_idx,
            paint_pacing_packed,
            gpu_us_raw,
            pacing_us_raw,
            omitted_host_us_raw,
            runtime_uninstrumented_us_raw,
            top_system_us_raw,
            present_wait_us_raw,
            present_dt_us_raw,
            stages_us_raw,
        }
    }

    #[inline]
    pub fn stage_valid(&self) -> bool { (self.flags & EXPORT_FLAG_STAGE_VALID) != 0 }
    #[inline]
    pub fn host_valid(&self) -> bool { (self.flags & EXPORT_FLAG_HOST_VALID) != 0 }
    #[inline]
    pub fn is_breach(&self) -> bool { (self.flags & EXPORT_FLAG_BREACH) != 0 }
    #[inline]
    pub fn has_alloc(&self) -> bool { (self.flags & EXPORT_FLAG_HAS_ALLOC) != 0 }
    #[inline]
    pub fn is_saturated(&self) -> bool { (self.flags & EXPORT_FLAG_SATURATED) != 0 }
    #[inline]
    pub fn has_gpu_stats(&self) -> bool { (self.flags & EXPORT_FLAG_HAS_GPU_STATS) != 0 }
    #[inline]
    pub fn gpu_us(&self) -> Option<u32> { decode_opt_u24(self.gpu_us_raw) }
    #[inline]
    pub fn draw_calls(&self) -> Option<u16> {
        self.has_gpu_stats().then_some(self.draw_calls_raw)
    }
    #[inline]
    pub fn render_passes(&self) -> Option<u8> {
        self.has_gpu_stats().then_some(self.render_passes_raw)
    }
    #[inline]
    pub fn damage_pct(&self) -> Option<u8> {
        (self.damage_pct_raw <= 100).then_some(self.damage_pct_raw)
    }
    #[inline]
    pub fn exec_path(&self) -> FrameExecPath {
        FrameExecPath::from_u8(self.exec_path_raw)
    }
    #[inline]
    pub fn whole_why_idx(&self) -> u8 {
        self.whole_why_idx
    }
    #[inline]
    pub fn whole_why_from(&self, table: &[&'static str]) -> Option<&'static str> {
        self.whole_why_idx
            .checked_sub(1)
            .and_then(|i| table.get(usize::from(i)).copied())
    }
    #[inline]
    pub(crate) fn set_whole_why_idx(&mut self, idx: u8, saturated: bool) {
        self.whole_why_idx = idx;
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub fn paint_passes(&self) -> u8 {
        self.paint_pacing_packed >> 4
    }
    #[inline]
    pub fn pacing_code(&self) -> FramePacingCode {
        FramePacingCode::from_u8(self.paint_pacing_packed & 0x0F)
    }
    #[inline]
    pub fn present_wait_us(&self) -> Option<u32> {
        decode_opt_u24(self.present_wait_us_raw)
    }
    #[inline]
    pub fn present_dt_us(&self) -> Option<u32> {
        decode_opt_u24(self.present_dt_us_raw)
    }
    #[inline]
    pub fn target_lag_us(&self) -> Option<i32> {
        (self.target_lag_ten_us != NONE_LAG_TEN_US)
            .then_some(i32::from(self.target_lag_ten_us) * 10)
    }
    /// Returns `true` when this frame carries any non-default diagnostic tail column value.
    #[inline]
    pub fn has_diag_cols(&self) -> bool {
        self.exec_path_raw != 0
            || self.whole_why_idx != 0
            || self.paint_passes() != 1
            || (self.paint_pacing_packed & 0x0F) != 0
            || self.present_wait_us().is_some()
            || self.present_dt_us().is_some()
            || self.target_lag_ten_us != NONE_LAG_TEN_US
    }
    #[inline]
    pub(crate) fn set_gpu_us(&mut self, gpu_us: u32) {
        let mut saturated = false;
        self.gpu_us_raw = encode_opt_u24(Some(gpu_us), &mut saturated);
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub(crate) fn set_presented_time(
        &mut self,
        present_dt_us: Option<u32>,
        target_lag_us: Option<i32>,
    ) {
        let mut saturated = false;
        if let Some(dt) = present_dt_us {
            self.present_dt_us_raw = encode_opt_u24(Some(dt), &mut saturated);
        }
        if let Some(lag) = target_lag_us {
            self.target_lag_ten_us = encode_opt_lag_ten_us(Some(lag), &mut saturated);
        }
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub fn work_us(&self) -> Option<u32> {
        (self.work_us_raw != NONE_US).then_some(self.work_us_raw)
    }
    #[inline]
    pub fn pacing_us(&self) -> u32 {
        unpack_u24(self.pacing_us_raw)
    }
    #[inline]
    pub fn input_to_frame_us(&self) -> Option<u32> {
        (self.input_to_frame_us_raw != NONE_US).then_some(self.input_to_frame_us_raw)
    }
    #[inline]
    pub fn ui_alloc_bytes(&self) -> u64 {
        u64::from(self.ui_alloc_bytes_raw)
    }
    #[inline]
    pub fn ui_net_alloc_bytes(&self) -> i64 {
        self.ui_net_alloc_bytes_raw
    }
    #[inline]
    pub fn omitted_host_us(&self) -> u32 {
        unpack_u24(self.omitted_host_us_raw)
    }
    #[inline]
    pub fn runtime_uninstrumented_us(&self) -> u32 {
        unpack_u24(self.runtime_uninstrumented_us_raw)
    }
    #[inline]
    pub fn top_system_us(&self) -> u32 {
        unpack_u24(self.top_system_us_raw)
    }
    #[inline]
    pub fn top_system_idx(&self) -> u8 {
        self.top_system_idx
    }
    #[inline]
    pub fn top_system_from(&self, table: &[&'static str]) -> Option<&'static str> {
        self.top_system_idx
            .checked_sub(1)
            .and_then(|i| table.get(usize::from(i)).copied())
    }
    #[inline]
    pub(crate) fn set_top_system_idx(&mut self, idx: u8, saturated: bool) {
        self.top_system_idx = idx;
        if idx == 0 {
            self.top_system_us_raw = [0; 3];
        }
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub fn stage_us(&self, idx: usize) -> u32 {
        self.stages_us_raw.get(idx).copied().map_or(0, unpack_u24)
    }
    #[inline]
    pub(crate) fn add_stage_us(&mut self, idx: usize, add_us: u32) {
        let Some(slot) = self.stages_us_raw.get_mut(idx) else {
            return;
        };
        let next = unpack_u24(*slot).saturating_add(add_us);
        let mut saturated = false;
        *slot = pack_u24(next, &mut saturated);
        self.flags |= EXPORT_FLAG_STAGE_VALID;
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub(crate) fn add_ui_alloc(&mut self, delta: procwatch::alloc::ThreadTraffic) {
        if !self.has_alloc()
            && delta.bytes == 0
            && delta.dealloc_bytes == 0
            && delta.requests == 0
        {
            return;
        }
        let mut saturated = false;
        let next_bytes = u64::from(self.ui_alloc_bytes_raw).saturating_add(delta.bytes);
        self.ui_alloc_bytes_raw = if next_bytes > u64::from(u32::MAX) {
            saturated = true;
            u32::MAX
        } else {
            next_bytes as u32
        };
        let next_count = u64::from(self.ui_alloc_count).saturating_add(delta.requests);
        self.ui_alloc_count = if next_count > u64::from(u32::MAX) {
            saturated = true;
            u32::MAX
        } else {
            next_count as u32
        };
        self.ui_net_alloc_bytes_raw = self
            .ui_net_alloc_bytes_raw
            .saturating_add(delta.net_bytes());
        self.flags |= EXPORT_FLAG_HAS_ALLOC;
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub(crate) fn set_work_and_breach(
        &mut self,
        work: Duration,
        breached: bool,
        trigger_hit: bool,
    ) {
        let mut saturated = false;
        let work_us = opt_dur_to_us(Some(work), &mut saturated);
        self.work_us_raw = encode_opt_us(work_us, &mut saturated);
        if breached {
            self.flags |= EXPORT_FLAG_BREACH;
        }
        if trigger_hit {
            self.flags |= EXPORT_FLAG_TRIGGER_HIT;
        }
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
    #[inline]
    pub fn stages_us(&self) -> [u32; EXPORT_STAGE_COUNT] {
        let mut out = [0u32; EXPORT_STAGE_COUNT];
        for (dst, &raw) in out.iter_mut().zip(self.stages_us_raw.iter()) {
            *dst = unpack_u24(raw);
        }
        out
    }
    #[inline]
    pub fn host_spans_iter(&self) -> impl ExactSizeIterator<Item = HostSpanEntry> + '_ {
        let len = usize::from(self.host_span_len).min(EXPORT_TOP_SPANS);
        self.host_spans_packed[..len]
            .iter()
            .copied()
            .map(unpack_host_span)
    }

    /// Merges a post-encoded [`crate::spans::HostSpanSummary`] (such as post-frame
    /// `FrameStage::A11y` host spans) into this frame's packed top-8 host spans, poll count,
    /// and top system.
    pub(crate) fn merge_host_spans(
        &mut self,
        extra: crate::spans::HostSpanSummary,
        top_systems: &mut Vec<&'static str>,
    ) {
        let mut base = crate::spans::HostSpanSummary {
            entries: [HostSpanEntry::default(); EXPORT_TOP_SPANS],
            len: self.host_span_len.min(EXPORT_TOP_SPANS as u8),
            omitted_us: if self.host_valid() {
                self.omitted_host_us()
            } else {
                0
            },
            poll_count: self.poll_count,
            top_system: self.top_system_from(top_systems),
            top_system_us: self.top_system_us(),
            ..Default::default()
        };
        if self.host_valid() {
            for (dst, src) in base.entries.iter_mut().zip(self.host_spans_iter()) {
                *dst = src;
            }
        } else {
            base.len = 0;
        }
        let merged = crate::spans::merge_summaries(base, extra);
        let mut saturated = (self.flags & EXPORT_FLAG_SATURATED) != 0;
        let span_len = usize::from(merged.len).min(EXPORT_TOP_SPANS);
        self.host_spans_packed = [0u32; EXPORT_TOP_SPANS];
        for (dst, &src) in self.host_spans_packed[..span_len]
            .iter_mut()
            .zip(&merged.entries[..span_len])
        {
            *dst = pack_host_span(src, &mut saturated);
        }
        self.host_span_len = span_len as u8;
        self.omitted_host_us_raw = pack_u24(merged.omitted_us, &mut saturated);
        self.poll_count = merged.poll_count;
        if merged.top_system.is_some()
            && (self.top_system_idx == 0 || merged.top_system_us > self.top_system_us())
        {
            let idx = intern_top_system_into(top_systems, merged.top_system, &mut saturated);
            self.top_system_idx = idx;
            self.top_system_us_raw = if idx == 0 {
                [0; 3]
            } else {
                pack_u24(merged.top_system_us, &mut saturated)
            };
        }
        self.flags |= EXPORT_FLAG_HOST_VALID;
        if saturated {
            self.flags |= EXPORT_FLAG_SATURATED;
        }
    }
}