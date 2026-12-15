//! Occlusion and timestamp query sets, hardware counter-sampling capability probes, pass/encoder
//! query encoding helpers, and `mach_absolute_time` presentation timestamps for Rune's native
//! Metal backend.
//!
//! - **Occlusion queries** (`wgpu::QueryType::Occlusion`, WebGPU core) allocate a zero-initialized
//!   `MTLStorageModeShared` `MTLBuffer` sized `count * 8` bytes, attach it via
//!   `MTLRenderPassDescriptor::setVisibilityResultBuffer`, toggle `MTLVisibilityResultMode::Boolean`
//!   and `Disabled` at `query_index * 8` (matching `wgpu-hal` and WebGPU's boolean `0`/`1` contract),
//!   and resolve little-endian `u64` results via blit `copyFromBuffer`.
//! - **Timestamp queries** (`wgpu::QueryType::Timestamp`) allocate an `MTLCounterSampleBuffer` on
//!   the `"timestamp"` counter set. Pass boundaries use sample buffer attachments; between-pass
//!   `CommandEncoder::write_timestamp` uses `sampleCountersInBuffer:atSampleIndex:withBarrier:` on
//!   devices supporting `AtBlitBoundary` (AMD/Intel Macs) and a stage-boundary
//!   `MTLBlitPassDescriptor` pass with a 4-byte `fillBuffer` into a dedicated scratch buffer on
//!   `AtStageBoundary`-only devices (Apple Silicon); in-pass `write_timestamp` uses
//!   `sampleCountersInBuffer:atSampleIndex:withBarrier:` when both `AtDrawBoundary` and
//!   `AtDispatchBoundary` are supported.
//! - **Pipeline-statistics queries** (`wgpu::QueryType::PipelineStatistics`) probe Metal's
//!   `"statistic"` counter set honestly for diagnostics but stay unadvertised (matching `wgpu-hal`
//!   30.0.1), because Metal lacks native in-pass delta-packed queries for
//!   `wgpu::PipelineStatisticsTypes`. Never fakes zeros.
//! - **Presentation timestamps** read `mach_absolute_time()` scaled by cached `mach_timebase_info`
//!   in 128-bit nanosecond math, matching `wgpu-hal`'s Metal presentation timer clock.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock};

use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_foundation::{NSRange, NSString};
#[cfg(debug_assertions)]
use objc2_metal::MTLResource;
use objc2_metal::{
    MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLBuffer, MTLCommandEncoder,
    MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLCounterDontSample,
    MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor, MTLCounterSampleBufferError,
    MTLCounterSamplingPoint, MTLCounterSet, MTLDevice, MTLRenderCommandEncoder,
    MTLRenderPassDescriptor, MTLResourceOptions, MTLStorageMode, MTLVisibilityResultMode,
};
use rune_core::sync::Mutex;
use wgpu::custom::*;

use crate::query_check::{
    OcclusionTracker, QueryKind, occlusion_copy_span, scale_mach_ticks_to_ns,
    validate_pass_timestamp_writes, validate_query_index, validate_query_set_count,
};

use super::encode::{MetalEncoder, Rec};
use super::submit::Keep;
use super::{Obj, Shared, send_sync};

/// Size in bytes of the dedicated scratch buffer written by stage-boundary blit timestamp passes.
const TIMESTAMP_SCRATCH_BYTES: usize = 16;

/// Hardware counter-sampling capabilities probed from an `MTLDevice`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct CounterCaps {
    /// Device supports `AtStageBoundary` and exposes a `"timestamp"` counter set.
    pub(super) timestamp_stage: bool,
    /// Device supports `AtBlitBoundary` (`sampleCountersInBuffer:` on blit encoders).
    pub(super) blit_boundary: bool,
    /// Device supports `AtDrawBoundary` (`sampleCountersInBuffer:` on render encoders).
    pub(super) draw_boundary: bool,
    /// Device supports `AtDispatchBoundary` (`sampleCountersInBuffer:` on compute encoders).
    pub(super) dispatch_boundary: bool,
    /// Device exposes the `"statistic"` counter set (`MTLCommonCounterSetStatistic`).
    pub(super) statistic_set: bool,
}

/// Tiny shared buffer written with a 4-byte `fillBuffer` inside stage-boundary blit timestamp
/// passes so Apple Silicon drivers do not elide an empty blit encoder. Kept outside
/// `Shared::buffers`, matching `Zeros`.
#[derive(Debug)]
pub(super) struct TimestampScratch(pub(super) Obj<dyn MTLBuffer>);
send_sync!(TimestampScratch);

impl TimestampScratch {
    pub(super) fn new(shared: &Shared) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::TIMESTAMP_SCRATCH) {
            return None;
        }
        let raw = shared
            .device
            .newBufferWithLength_options(TIMESTAMP_SCRATCH_BYTES, MTLResourceOptions::StorageModeShared)?;
        #[cfg(debug_assertions)]
        raw.setLabel(Some(&NSString::from_str("rune metal timestamp scratch")));
        Some(Self(raw))
    }
}

/// Underlying Metal storage backing a [`QuerySet`].
#[derive(Debug)]
pub(crate) enum QueryStorage {
    Invalid,
    Occlusion(Obj<dyn MTLBuffer>),
    Timestamp(Obj<dyn MTLCounterSampleBuffer>),
}

#[derive(Debug)]
pub(crate) struct QueryRaw(pub(super) QueryStorage);
send_sync!(QueryRaw);

impl QueryRaw {
    pub(super) fn is_valid(&self) -> bool {
        !matches!(self.0, QueryStorage::Invalid)
    }

    pub(super) fn occlusion(&self) -> Option<&ProtocolObject<dyn MTLBuffer>> {
        match &self.0 {
            QueryStorage::Occlusion(buf) => Some(&**buf),
            QueryStorage::Timestamp(_) | QueryStorage::Invalid => None,
        }
    }

    pub(super) fn timestamp(&self) -> Option<&ProtocolObject<dyn MTLCounterSampleBuffer>> {
        match &self.0 {
            QueryStorage::Timestamp(buf) => Some(&**buf),
            QueryStorage::Occlusion(_) | QueryStorage::Invalid => None,
        }
    }
}

pub(crate) struct QuerySet {
    pub(super) raw: Arc<QueryRaw>,
    /// Declared kind for supported query types (`None` for unsupported `PipelineStatistics`).
    pub(super) kind: Option<QueryKind>,
    /// The queries the set was made with, which a resolve's range must fit.
    pub(super) count: u32,
}
super::shader::debug_stub!(QuerySet);

pub(super) fn counter_error_filter(code: isize) -> wgpu::ErrorFilter {
    match MTLCounterSampleBufferError(code) {
        MTLCounterSampleBufferError::OutOfMemory => wgpu::ErrorFilter::OutOfMemory,
        MTLCounterSampleBufferError::Invalid => wgpu::ErrorFilter::Validation,
        _ => wgpu::ErrorFilter::Internal,
    }
}

/// Probes Metal counter sets and sampling points on `device`, guarding against pre-macOS 11 /
/// pre-iOS 14 runtimes and proxy classes that omit counter-sampling selectors.
pub(super) fn probe_counter_caps(device: &ProtocolObject<dyn MTLDevice>) -> CounterCaps {
    let available = objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0);
    let cls = AnyObject::class(device.as_ref());
    if !available
        || !cls.responds_to(objc2::sel!(supportsCounterSampling:))
        || !cls.responds_to(objc2::sel!(counterSets))
    {
        return CounterCaps::default();
    }
    let (mut has_timestamp, mut statistic_set) = (false, false);
    if let Some(sets) = device.counterSets() {
        for set in sets.iter() {
            match set.name().to_string().as_str() {
                "timestamp" => has_timestamp = true,
                "statistic" => statistic_set = true,
                _ => {}
            }
        }
    }
    let at_stage = device.supportsCounterSampling(MTLCounterSamplingPoint::AtStageBoundary);
    let timestamp_stage = has_timestamp && at_stage;
    if !timestamp_stage {
        return CounterCaps { statistic_set, ..CounterCaps::default() };
    }
    CounterCaps {
        timestamp_stage: true,
        blit_boundary: device.supportsCounterSampling(MTLCounterSamplingPoint::AtBlitBoundary),
        draw_boundary: device.supportsCounterSampling(MTLCounterSamplingPoint::AtDrawBoundary),
        dispatch_boundary: device.supportsCounterSampling(MTLCounterSamplingPoint::AtDispatchBoundary),
        statistic_set,
    }
}

/// Whether passes can sample timestamps at their boundaries: stage-boundary sampling and a
/// `"timestamp"` counter set.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn supported(device: &Obj<dyn MTLDevice>) -> bool {
    probe_counter_caps(device).timestamp_stage
}

fn alloc_counter_buffer(
    shared: &Shared,
    desc: &MTLCounterSampleBufferDescriptor,
) -> Result<Obj<dyn MTLCounterSampleBuffer>, (wgpu::ErrorFilter, String)> {
    #[cfg(test)]
    {
        if shared.take_fault(super::device::fault::COUNTER_BUFFER_OOM) {
            return Err((wgpu::ErrorFilter::OutOfMemory, "injected counter sample buffer OOM".to_owned()));
        }
        if shared.take_fault(super::device::fault::COUNTER_BUFFER_INVALID) {
            return Err((wgpu::ErrorFilter::Validation, "injected invalid counter sample buffer".to_owned()));
        }
    }
    shared
        .device
        .newCounterSampleBufferWithDescriptor_error(desc)
        .map_err(|e| (counter_error_filter(e.code()), e.localizedDescription().to_string()))
}

impl QuerySet {
    fn invalid(kind: Option<QueryKind>, count: u32) -> Self {
        Self { raw: Arc::new(QueryRaw(QueryStorage::Invalid)), kind, count }
    }

    pub(super) fn new(shared: &Shared, desc: &wgpu::QuerySetDescriptor<'_>) -> Self {
        let label = desc.label.unwrap_or("query set");
        match desc.ty {
            wgpu::QueryType::Occlusion => Self::new_occlusion(shared, desc, label),
            wgpu::QueryType::Timestamp => Self::new_timestamp(shared, desc, label),
            wgpu::QueryType::PipelineStatistics(_) => {
                shared.report(
                    wgpu::ErrorFilter::Validation,
                    super::unsupported_message(format_args!("PipelineStatistics queries")),
                );
                Self::invalid(None, desc.count)
            }
        }
    }

    fn new_occlusion(shared: &Shared, desc: &wgpu::QuerySetDescriptor<'_>, label: &str) -> Self {
        let byte_size = match validate_query_set_count(desc.count, label) {
            Ok(size) => size,
            Err(msg) => {
                shared.report(wgpu::ErrorFilter::Validation, msg);
                return Self::invalid(Some(QueryKind::Occlusion), desc.count);
            }
        };
        let Ok(len) = usize::try_from(byte_size) else {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("{label}: occlusion query buffer size {byte_size} exceeds address space"),
            );
            return Self::invalid(Some(QueryKind::Occlusion), desc.count);
        };
        #[cfg(test)]
        if shared.take_fault(super::device::fault::OCCLUSION_BUFFER) {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not allocate {len}-byte occlusion query buffer"),
            );
            return Self::invalid(Some(QueryKind::Occlusion), desc.count);
        }
        let Some(raw) = shared
            .device
            .newBufferWithLength_options(len, MTLResourceOptions::StorageModeShared)
        else {
            shared.report(
                wgpu::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not allocate {len}-byte occlusion query buffer"),
            );
            return Self::invalid(Some(QueryKind::Occlusion), desc.count);
        };
        #[cfg(debug_assertions)]
        if let Some(lbl) = desc.label {
            raw.setLabel(Some(&NSString::from_str(lbl)));
        }
        Self {
            raw: Arc::new(QueryRaw(QueryStorage::Occlusion(raw))),
            kind: Some(QueryKind::Occlusion),
            count: desc.count,
        }
    }

    fn new_timestamp(shared: &Shared, desc: &wgpu::QuerySetDescriptor<'_>, label: &str) -> Self {
        if let Err(msg) = validate_query_set_count(desc.count, label) {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return Self::invalid(Some(QueryKind::Timestamp), desc.count);
        }
        let d = MTLCounterSampleBufferDescriptor::new();
        d.setStorageMode(MTLStorageMode::Shared);
        // SAFETY: `validate_query_set_count` bounded `desc.count` to `1..=4096`, within Metal's
        // sample buffer limit.
        unsafe { d.setSampleCount(desc.count as usize) };
        if let Some(lbl) = desc.label {
            d.setLabel(&NSString::from_str(lbl));
        }
        #[cfg(test)]
        let hide_sets = shared.take_fault(super::device::fault::COUNTER_SETS);
        #[cfg(not(test))]
        let hide_sets = false;
        let has_selector = objc2::available!(macos = 11.0, ios = 14.0, tvos = 14.0, visionos = 1.0)
            && AnyObject::class(shared.device.as_ref()).responds_to(objc2::sel!(counterSets));
        let timestamp = (!hide_sets && has_selector)
            .then(|| shared.device.counterSets())
            .flatten()
            .and_then(|sets| sets.iter().find(|s| s.name().to_string() == "timestamp"));
        let Some(timestamp) = timestamp else {
            shared.report(
                wgpu::ErrorFilter::Validation,
                format!("{label}: Metal device has no timestamp counter set"),
            );
            return Self::invalid(Some(QueryKind::Timestamp), desc.count);
        };
        d.setCounterSet(Some(&timestamp));
        let storage = match alloc_counter_buffer(shared, &d) {
            Ok(raw) => QueryStorage::Timestamp(raw),
            Err((filter, message)) => {
                shared.report(filter, format!("{label}: a Metal counter sample buffer: {message}"));
                QueryStorage::Invalid
            }
        };
        Self { raw: Arc::new(QueryRaw(storage)), kind: Some(QueryKind::Timestamp), count: desc.count }
    }
}

impl QuerySetInterface for QuerySet {
    fn destroy(&self) {}
}

/// A pass's timestamp index as Metal takes it (`MTLCounterDontSample` when omitted).
fn sample_index(at: Option<u32>) -> usize {
    at.map_or(MTLCounterDontSample, |i| i as usize)
}

/// Validates pass-boundary timestamp writes and delegates sample-buffer attachment to `attach`.
/// Returns `false` if the pass should be invalidated.
fn attach_pass_timestamps(
    shared: &Shared,
    keep: &mut Keep,
    query_set: &wgpu::QuerySet,
    indices: (Option<u32>, Option<u32>),
    caller: &str,
    attach: impl FnOnce(&ProtocolObject<dyn MTLCounterSampleBuffer>, usize, usize),
) -> bool {
    let Some(set) = query_set.as_custom::<QuerySet>() else { return false };
    attach_pass_timestamps_set(shared, keep, set, indices, caller, attach)
}

fn attach_pass_timestamps_set(
    shared: &Shared,
    keep: &mut Keep,
    set: &QuerySet,
    (beginning, end): (Option<u32>, Option<u32>),
    caller: &str,
    attach: impl FnOnce(&ProtocolObject<dyn MTLCounterSampleBuffer>, usize, usize),
) -> bool {
    if !set.raw.is_valid() { return false }
    let Some(kind) = set.kind else { return false };
    match validate_pass_timestamp_writes(kind, set.count, beginning, end, caller) {
        Ok(false) => return true,
        Ok(true) => {}
        Err(msg) => {
            shared.report(wgpu::ErrorFilter::Validation, msg);
            return false;
        }
    }
    if !shared.counter_caps.timestamp_stage {
        shared.report(
            wgpu::ErrorFilter::Validation,
            super::unsupported_message(format_args!("pass timestamp writes")),
        );
        return false;
    }
    let Some(sample_buf) = set.raw.timestamp() else { return false };
    attach(sample_buf, sample_index(beginning), sample_index(end));
    keep.push(set.raw.clone());
    true
}

/// Validates and attaches `timestamp_writes` onto `MTLRenderPassDescriptor`. Returns `false` if
/// the pass should be invalidated (reporting `Validation` when a valid query set is misused).
pub(super) fn attach_render_timestamps(
    shared: &Shared,
    d: &MTLRenderPassDescriptor,
    keep: &mut Keep,
    ts: Option<&wgpu::RenderPassTimestampWrites<'_>>,
) -> bool {
    let Some(ts) = ts else { return true };
    let indices = (ts.beginning_of_pass_write_index, ts.end_of_pass_write_index);
    attach_pass_timestamps(shared, keep, ts.query_set, indices, "CommandEncoder::begin_render_pass", |sample_buf, start, end| {
        // SAFETY: attachment 0 exists on every `MTLRenderPassDescriptor`, and
        // `validate_pass_timestamp_writes` verified each present index is `< set.count`.
        unsafe {
            let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            attachment.setSampleBuffer(Some(sample_buf));
            attachment.setStartOfVertexSampleIndex(start);
            attachment.setEndOfVertexSampleIndex(MTLCounterDontSample);
            attachment.setStartOfFragmentSampleIndex(MTLCounterDontSample);
            attachment.setEndOfFragmentSampleIndex(end);
        }
    })
}

/// Validates and attaches `timestamp_writes` onto `MTLComputePassDescriptor`. Returns `false` if
/// the pass should be invalidated.
pub(super) fn attach_compute_timestamps(
    shared: &Shared,
    d: &MTLComputePassDescriptor,
    keep: &mut Keep,
    ts: Option<&wgpu::ComputePassTimestampWrites<'_>>,
) -> bool {
    let Some(ts) = ts else { return true };
    let indices = (ts.beginning_of_pass_write_index, ts.end_of_pass_write_index);
    attach_pass_timestamps(shared, keep, ts.query_set, indices, "CommandEncoder::begin_compute_pass", |sample_buf, start, end| {
        // SAFETY: attachment 0 exists on every `MTLComputePassDescriptor`, and
        // `validate_pass_timestamp_writes` verified each present index is `< set.count`.
        unsafe {
            let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            attachment.setSampleBuffer(Some(sample_buf));
            attachment.setStartOfEncoderSampleIndex(start);
            attachment.setEndOfEncoderSampleIndex(end);
        }
    })
}

/// Direct zero-vtable variant of `attach_render_timestamps` for `metal::exports`.
pub(super) fn attach_render_timestamps_direct(
    shared: &Shared,
    d: &MTLRenderPassDescriptor,
    keep: &mut Keep,
    ts: Option<(&QuerySet, Option<u32>, Option<u32>)>,
) -> bool {
    let Some((set, beginning, end)) = ts else { return true };
    attach_pass_timestamps_set(
        shared,
        keep,
        set,
        (beginning, end),
        "CommandEncoder::begin_render_pass",
        |sample_buf, start, end| {
            // SAFETY: attachment 0 exists on every `MTLRenderPassDescriptor`, and indices are validated.
            unsafe {
                let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
                attachment.setSampleBuffer(Some(sample_buf));
                attachment.setStartOfVertexSampleIndex(start);
                attachment.setEndOfVertexSampleIndex(MTLCounterDontSample);
                attachment.setStartOfFragmentSampleIndex(MTLCounterDontSample);
                attachment.setEndOfFragmentSampleIndex(end);
            }
        },
    )
}

/// Direct zero-vtable variant of `attach_compute_timestamps` for `metal::exports`.
pub(super) fn attach_compute_timestamps_direct(
    shared: &Shared,
    d: &MTLComputePassDescriptor,
    keep: &mut Keep,
    ts: Option<(&QuerySet, Option<u32>, Option<u32>)>,
) -> bool {
    let Some((set, beginning, end)) = ts else { return true };
    attach_pass_timestamps_set(
        shared,
        keep,
        set,
        (beginning, end),
        "CommandEncoder::begin_compute_pass",
        |sample_buf, start, end| {
            // SAFETY: attachment 0 exists on every `MTLComputePassDescriptor`, and indices are validated.
            unsafe {
                let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
                attachment.setSampleBuffer(Some(sample_buf));
                attachment.setStartOfEncoderSampleIndex(start);
                attachment.setEndOfEncoderSampleIndex(end);
            }
        },
    )
}

/// Validates and attaches `occlusion_query_set` as `visibilityResultBuffer` on
/// `MTLRenderPassDescriptor`. Returns `Err(())` when the pass should be invalidated.
pub(super) fn attach_render_occlusion(
    shared: &Shared,
    d: &MTLRenderPassDescriptor,
    keep: &mut Keep,
    query_set: Option<&wgpu::QuerySet>,
) -> Result<Option<Box<OcclusionTracker>>, ()> {
    let Some(query_set) = query_set else { return Ok(None) };
    let Some(set) = query_set.as_custom::<QuerySet>() else { return Err(()) };
    attach_render_occlusion_direct(shared, d, keep, Some(set))
}

/// Direct zero-vtable variant of `attach_render_occlusion` for `metal::exports`.
pub(super) fn attach_render_occlusion_direct(
    shared: &Shared,
    d: &MTLRenderPassDescriptor,
    keep: &mut Keep,
    query_set: Option<&QuerySet>,
) -> Result<Option<Box<OcclusionTracker>>, ()> {
    let Some(set) = query_set else { return Ok(None) };
    if !set.raw.is_valid() {
        return Err(());
    }
    let Some(occ_buf) = set.raw.occlusion() else {
        shared.report(
            wgpu::ErrorFilter::Validation,
            "CommandEncoder::begin_render_pass: occlusion_query_set requires a QueryType::Occlusion query set".to_owned(),
        );
        return Err(());
    };
    d.setVisibilityResultBuffer(Some(occ_buf));
    keep.push(set.raw.clone());
    Ok(Some(Box::new(OcclusionTracker::new(set.count))))
}

fn step_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&ProtocolObject<dyn MTLRenderCommandEncoder>>,
    tracker: Option<&mut OcclusionTracker>,
    mode: MTLVisibilityResultMode,
    caller: &str,
    step: impl FnOnce(&mut OcclusionTracker) -> Result<usize, String>,
) {
    let Some(enc) = enc else { return };
    let result = match tracker {
        Some(tracker) => step(tracker),
        None => Err(format!("{caller}: render pass has no occlusion_query_set")),
    };
    match result {
        Ok(offset) => enc.setVisibilityResultMode_offset(mode, offset),
        Err(msg) => {
            let shared = rec.lock().shared_arc();
            shared.report(wgpu::ErrorFilter::Validation, msg);
        }
    }
}

/// Starts occlusion query `query_index` on `enc` using `MTLVisibilityResultMode::Boolean`
/// (matching `wgpu-hal` and WebGPU's `0`/`1` boolean visibility contract).
pub(super) fn begin_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&ProtocolObject<dyn MTLRenderCommandEncoder>>,
    tracker: Option<&mut OcclusionTracker>,
    query_index: u32,
) {
    step_occlusion(rec, enc, tracker, MTLVisibilityResultMode::Boolean, "RenderPass::begin_occlusion_query", |t| t.begin(query_index));
}

/// Ends the active occlusion query on `enc`.
pub(super) fn end_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&ProtocolObject<dyn MTLRenderCommandEncoder>>,
    tracker: Option<&mut OcclusionTracker>,
) {
    step_occlusion(rec, enc, tracker, MTLVisibilityResultMode::Disabled, "RenderPass::end_occlusion_query", OcclusionTracker::end);
}

/// Disables any unclosed occlusion query before `endEncoding`, returning its query index so
/// `Drop` can report a validation error once the encoder is safely closed.
pub(super) fn disable_active_occlusion(
    enc: &ProtocolObject<dyn MTLRenderCommandEncoder>,
    tracker: Option<&mut OcclusionTracker>,
) -> Option<u32> {
    let (index, offset) = tracker.and_then(OcclusionTracker::finish)?;
    enc.setVisibilityResultMode_offset(MTLVisibilityResultMode::Disabled, offset);
    Some(index)
}

struct TimestampWriteSpec {
    supported: fn(CounterCaps) -> bool,
    unsupported: &'static str,
    feature: wgpu::Features,
    feature_name: &'static str,
    caller: &'static str,
}

const ENCODER_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.timestamp_stage,
    unsupported: "timestamps between passes",
    feature: wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
    feature_name: "TIMESTAMP_QUERY_INSIDE_ENCODERS",
    caller: "CommandEncoder::write_timestamp",
};
const RENDER_PASS_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.draw_boundary,
    unsupported: "timestamps inside passes",
    feature: wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
    feature_name: "TIMESTAMP_QUERY_INSIDE_PASSES",
    caller: "RenderPass::write_timestamp",
};
const COMPUTE_PASS_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.dispatch_boundary,
    unsupported: "timestamps inside passes",
    feature: wgpu::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
    feature_name: "TIMESTAMP_QUERY_INSIDE_PASSES",
    caller: "ComputePass::write_timestamp",
};

/// Validates a `write_timestamp` call (between passes or inside a pass) against hardware counter
/// caps, enabled `wgpu::Features`, and query-set bounds.
fn validate_timestamp_write<'a>(
    set: &'a DispatchQuerySet,
    query_index: u32,
    spec: &TimestampWriteSpec,
    get_shared: impl FnOnce() -> Arc<Shared>,
) -> Option<(Arc<Shared>, &'a Arc<QueryRaw>)> {
    let set = set.as_custom::<QuerySet>()?;
    validate_timestamp_write_direct(set, query_index, spec, get_shared)
}

fn validate_timestamp_write_direct<'a>(
    set: &'a QuerySet,
    query_index: u32,
    spec: &TimestampWriteSpec,
    get_shared: impl FnOnce() -> Arc<Shared>,
) -> Option<(Arc<Shared>, &'a Arc<QueryRaw>)> {
    if !set.raw.is_valid() { return None }
    let shared = get_shared();
    if !(spec.supported)(shared.counter_caps) {
        super::unsupported_call!(shared, "{}", spec.unsupported);
        return None;
    }
    if !shared.device_features.contains(spec.feature) {
        shared.report(wgpu::ErrorFilter::Validation, format!("{} requires Features::{}", spec.caller, spec.feature_name));
        return None;
    }
    let kind = set.kind?;
    if let Err(msg) = validate_query_index(kind, QueryKind::Timestamp, set.count, query_index, spec.caller) {
        shared.report(wgpu::ErrorFilter::Validation, msg);
        return None;
    }
    Some((shared, &set.raw))
}

/// Encodes `CommandEncoder::write_timestamp` between passes.
///
/// Uses `sampleCountersInBuffer:atSampleIndex:withBarrier:` on an open blit encoder when the
/// device supports `AtBlitBoundary` (AMD/Intel Macs), or a stage-boundary `MTLBlitPassDescriptor`
/// pass with a 4-byte `fillBuffer` into `Shared::timestamp_scratch` when only `AtStageBoundary`
/// is supported (Apple Silicon).
pub(super) fn encode_write_timestamp(
    encoder: &MetalEncoder,
    set: &DispatchQuerySet,
    query_index: u32,
) {
    let Some(set) = set.as_custom::<QuerySet>() else { return };
    encode_write_timestamp_direct(encoder, set, query_index);
}

pub(super) fn encode_write_timestamp_direct(
    encoder: &MetalEncoder,
    set: &QuerySet,
    query_index: u32,
) {
    let Some((shared, raw_arc)) = validate_timestamp_write_direct(set, query_index, &ENCODER_TIMESTAMP, || encoder.shared_arc()) else { return };
    let raw_arc = raw_arc.clone();
    if shared.counter_caps.blit_boundary {
        encoder.with_rec(|rec| {
            let Some(sample_buf) = raw_arc.timestamp() else { return };
            let Some(blit) = rec.blit("write_timestamp") else { return };
            // SAFETY: `validate_query_index` verified `query_index < set.count`, `sample_buf` is
            // kept alive in `rec.keep`, and `blit_boundary` verified `AtBlitBoundary` support.
            unsafe {
                blit.sampleCountersInBuffer_atSampleIndex_withBarrier(
                    sample_buf,
                    query_index as usize,
                    true,
                );
            }
            rec.keep.push(raw_arc);
        });
        return;
    }
    let Some(scratch) = shared.timestamp_scratch() else { return };
    encoder.with_rec(|rec| {
        let Some(sample_buf) = raw_arc.timestamp() else { return };
        let Some(cb) = rec.pass_buffer() else { return };
        let d = MTLBlitPassDescriptor::new();
        // SAFETY: attachment 0 exists on every `MTLBlitPassDescriptor`, and `validate_query_index`
        // verified `query_index < set.count` on a device supporting `AtStageBoundary`.
        unsafe {
            let attachment = d.sampleBufferAttachments().objectAtIndexedSubscript(0);
            attachment.setSampleBuffer(Some(sample_buf));
            attachment.setStartOfEncoderSampleIndex(MTLCounterDontSample);
            attachment.setEndOfEncoderSampleIndex(query_index as usize);
        }
        let Some(blit) = shared.blit_encoder_with_descriptor(cb, &d, "write_timestamp") else {
            rec.poison("Metal could not create a timestamp blit command encoder");
            return;
        };
        #[cfg(debug_assertions)]
        blit.setLabel(Some(&NSString::from_str("rune metal timestamp blit")));
        // Apple Silicon elides empty blit passes (leaving sample = 0); a 4-byte fill into our
        // tracked scratch buffer forces execution and orders consecutive `write_timestamp` calls.
        blit.fillBuffer_range_value(&scratch.0, NSRange::new(0, 4), 1);
        blit.endEncoding();
        rec.keep.push(raw_arc);
        rec.keep.push(scratch);
    });
}

fn encode_pass_timestamp(
    rec: &Mutex<Rec>,
    keep: &mut Keep,
    set: &DispatchQuerySet,
    query_index: u32,
    spec: &TimestampWriteSpec,
    sample: impl FnOnce(&ProtocolObject<dyn MTLCounterSampleBuffer>, usize),
) {
    let Some((_, raw)) = validate_timestamp_write(set, query_index, spec, || rec.lock().shared_arc()) else { return };
    let Some(sample_buf) = raw.timestamp() else { return };
    sample(sample_buf, query_index as usize);
    keep.push(raw.clone());
}

/// Encodes `RenderPass::write_timestamp` on devices advertising `TIMESTAMP_QUERY_INSIDE_PASSES`
/// (`AtDrawBoundary`), reporting a validation error otherwise.
pub(super) fn encode_render_pass_timestamp(
    rec: &Mutex<Rec>,
    enc: Option<&ProtocolObject<dyn MTLRenderCommandEncoder>>,
    keep: &mut Keep,
    set: &DispatchQuerySet,
    query_index: u32,
) {
    let Some(enc) = enc else { return };
    encode_pass_timestamp(rec, keep, set, query_index, &RENDER_PASS_TIMESTAMP, |sample_buf, idx| {
        // SAFETY: `validate_query_index` verified `query_index < set.count`, `sample_buf` is kept
        // alive in `keep`, and `draw_boundary` verified `AtDrawBoundary` support.
        unsafe { enc.sampleCountersInBuffer_atSampleIndex_withBarrier(sample_buf, idx, true); }
    });
}

/// Encodes `ComputePass::write_timestamp` on devices advertising `TIMESTAMP_QUERY_INSIDE_PASSES`
/// (`AtDispatchBoundary`), reporting a validation error otherwise.
pub(super) fn encode_compute_pass_timestamp(
    rec: &Mutex<Rec>,
    enc: Option<&ProtocolObject<dyn MTLComputeCommandEncoder>>,
    keep: &mut Keep,
    set: &DispatchQuerySet,
    query_index: u32,
) {
    let Some(enc) = enc else { return };
    encode_pass_timestamp(rec, keep, set, query_index, &COMPUTE_PASS_TIMESTAMP, |sample_buf, idx| {
        // SAFETY: `validate_query_index` verified `query_index < set.count`, `sample_buf` is kept
        // alive in `keep`, and `dispatch_boundary` verified `AtDispatchBoundary` support.
        unsafe { enc.sampleCountersInBuffer_atSampleIndex_withBarrier(sample_buf, idx, true); }
    });
}

/// Resolves validated `first..first + count` queries from `set` into `dst` at `offset` on `blit`.
pub(super) fn resolve_on_blit(
    blit: &ProtocolObject<dyn MTLBlitCommandEncoder>,
    set: &QueryRaw,
    first: u32,
    count: u32,
    dst: &ProtocolObject<dyn MTLBuffer>,
    offset: u64,
) {
    let Ok(dst_offset) = usize::try_from(offset) else { return };
    match &set.0 {
        QueryStorage::Timestamp(sample_buf) => {
            // SAFETY: caller validated `first + count <= set.count` and destination bounds via
            // `check_resolve_query_set`; both resources stay alive in `rec.keep`.
            unsafe {
                blit.resolveCounters_inRange_destinationBuffer_destinationOffset(
                    sample_buf,
                    NSRange::new(first as usize, count as usize),
                    dst,
                    dst_offset,
                );
            }
        }
        QueryStorage::Occlusion(occ_buf) => {
            let Some((src_offset, byte_len)) = occlusion_copy_span(first, count) else { return };
            // SAFETY: caller validated `first + count <= set.count` (bounding `src_offset +
            // byte_len <= occ_buf.length`) and `offset + byte_len <= dst.size`; both buffers stay
            // alive in `rec.keep`.
            unsafe {
                blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                    occ_buf,
                    src_offset,
                    dst,
                    dst_offset,
                    byte_len,
                );
            }
        }
        QueryStorage::Invalid => {}
    }
}

/// Current host monotonic timestamp in nanoseconds via `mach_absolute_time()` scaled by cached
/// `mach_timebase_info`, matching `wgpu-hal`'s Metal presentation timer clock.
pub(super) fn presentation_timestamp() -> wgpu::PresentationTimestamp {
    #[repr(C)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> libc::c_int;
        fn mach_absolute_time() -> u64;
    }
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo { numer: 1, denom: 1 };
        // SAFETY: `info` is a live, writable struct matching Apple's `mach_timebase_info_data_t`.
        let rc = unsafe { mach_timebase_info(&mut info) };
        if rc != 0 || info.numer == 0 || info.denom == 0 {
            (1, 1)
        } else {
            (info.numer, info.denom)
        }
    });
    // SAFETY: `mach_absolute_time` is an infallible thread-safe monotonic clock read.
    let ticks = unsafe { mach_absolute_time() };
    wgpu::PresentationTimestamp(scale_mach_ticks_to_ns(ticks, numer, denom))
}