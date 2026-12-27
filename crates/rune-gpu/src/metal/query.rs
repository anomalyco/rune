//! Occlusion and timestamp query sets, hardware counter-sampling capability probes, pass/encoder
//! query encoding helpers, and `mach_absolute_time` presentation timestamps for Rune's native
//! Metal backend.
//!
//! - **Occlusion queries** (`crate::types::QueryType::Occlusion`, WebGPU core) allocate a zero-initialized
//!   `MTLStorageModeShared` `MTLBuffer` sized `count * 8` bytes, attach it via
//!   `MTLRenderPassDescriptor::setVisibilityResultBuffer`, toggle `MTLVisibilityResultMode::Boolean`
//!   and `Disabled` at `query_index * 8` (matching `wgpu-hal` and WebGPU's boolean `0`/`1` contract),
//!   and resolve little-endian `u64` results via blit `copyFromBuffer`.
//! - **Timestamp queries** (`crate::types::QueryType::Timestamp`) allocate an `MTLCounterSampleBuffer` on
//!   the `"timestamp"` counter set. Pass boundaries use sample buffer attachments; between-pass
//!   `CommandEncoder::write_timestamp` uses `sampleCountersInBuffer:atSampleIndex:withBarrier:` on
//!   devices supporting `AtBlitBoundary` (AMD/Intel Macs) and a stage-boundary
//!   `MTLBlitPassDescriptor` pass with a 4-byte `fillBuffer` into a dedicated scratch buffer on
//!   `AtStageBoundary`-only devices (Apple Silicon); in-pass `write_timestamp` uses
//!   `sampleCountersInBuffer:atSampleIndex:withBarrier:` when both `AtDrawBoundary` and
//!   `AtDispatchBoundary` are supported.
//! - **Pipeline-statistics queries** (`crate::types::QueryType::PipelineStatistics`) probe Metal's
//!   `"statistic"` counter set honestly for diagnostics but stay unadvertised (matching `wgpu-hal`
//!   30.0.1), because Metal lacks native in-pass delta-packed queries for
//!   `crate::types::PipelineStatisticsTypes`. Never fakes zeros.
//! - **Presentation timestamps** read `mach_absolute_time()` scaled by cached `mach_timebase_info`
//!   in 128-bit nanosecond math, matching `wgpu-hal`'s Metal presentation timer clock.

#![allow(unsafe_code)]

use std::sync::{Arc, OnceLock};

use rune_objc::metal::{
    MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLBuffer, MTLComputePassDescriptor,
    MTLCounterDontSample, MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor,
    MTLCounterSampleBufferError, MTLCounterSamplingPoint, MTLCounterSet, MTLDevice,
    MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLResourceOptions, MTLStorageMode,
    MTLVisibilityResultMode,
};
use rune_objc::{NSRange, NSString, Retained, sel};
use rune_core::sync::Mutex;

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
pub(super) struct TimestampScratch(pub(super) Obj<MTLBuffer>);
send_sync!(TimestampScratch);

impl TimestampScratch {
    pub(super) fn new(shared: &Shared) -> Option<Self> {
        #[cfg(test)]
        if shared.take_fault(super::device::fault::TIMESTAMP_SCRATCH) {
            return None;
        }
        let raw = shared
            .device
            .new_buffer_with_length(TIMESTAMP_SCRATCH_BYTES, MTLResourceOptions::StorageModeShared)?;
        #[cfg(debug_assertions)]
        raw.set_label(Some(&NSString::from_str("rune metal timestamp scratch")));
        Some(Self(raw))
    }
}

/// Underlying Metal storage backing a [`QuerySet`].
#[derive(Debug)]
pub(crate) enum QueryStorage {
    Invalid,
    Occlusion(Obj<MTLBuffer>),
    Timestamp(Obj<MTLCounterSampleBuffer>),
}

#[derive(Debug)]
pub(crate) struct QueryRaw(pub(super) QueryStorage);
send_sync!(QueryRaw);

impl QueryRaw {
    pub(super) fn is_valid(&self) -> bool {
        !matches!(self.0, QueryStorage::Invalid)
    }

    pub(super) fn occlusion(&self) -> Option<&MTLBuffer> {
        match &self.0 {
            QueryStorage::Occlusion(buf) => Some(&**buf),
            QueryStorage::Timestamp(_) | QueryStorage::Invalid => None,
        }
    }

    pub(super) fn timestamp(&self) -> Option<&MTLCounterSampleBuffer> {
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
    /// Logical `MetalDevice` identity (`Shared::device_id`) that created this query set.
    pub(super) device_id: usize,
}
super::shader::debug_stub!(QuerySet);

pub(super) fn counter_error_filter(code: isize) -> crate::types::ErrorFilter {
    match MTLCounterSampleBufferError(code) {
        MTLCounterSampleBufferError::OutOfMemory => crate::types::ErrorFilter::OutOfMemory,
        MTLCounterSampleBufferError::Invalid => crate::types::ErrorFilter::Validation,
        _ => crate::types::ErrorFilter::Internal,
    }
}

/// Probes Metal counter sets and sampling points on `device`, guarding against pre-macOS 11 /
/// pre-iOS 14 runtimes and proxy classes that omit counter-sampling selectors.
pub(super) fn probe_counter_caps(device: &MTLDevice) -> CounterCaps {
    let available = super::os_at_least((11, 0, 0), (14, 0, 0), (14, 0, 0), (1, 0, 0));
    let obj = device.as_any_object();
    if !available
        || !super::responds_to(obj, sel!(supportsCounterSampling:))
        || !super::responds_to(obj, sel!(counterSets))
    {
        return CounterCaps::default();
    }
    let (mut has_timestamp, mut statistic_set) = (false, false);
    if let Some(sets) = device.counter_sets() {
        for i in 0..sets.len() {
            let Some(ptr) = sets.get_raw(i) else { continue };
            if ptr.is_null() { continue }
            // SAFETY: `MTLDevice.counterSets` holds live `id<MTLCounterSet>` entries.
            let set = unsafe { &*ptr.cast::<MTLCounterSet>() };
            match set.name().to_string_utf8().as_str() {
                "timestamp" => has_timestamp = true,
                "statistic" => statistic_set = true,
                _ => {}
            }
        }
    }
    let at_stage = device.supports_counter_sampling(MTLCounterSamplingPoint::AtStageBoundary);
    let timestamp_stage = has_timestamp && at_stage;
    if !timestamp_stage {
        return CounterCaps { statistic_set, ..CounterCaps::default() };
    }
    CounterCaps {
        timestamp_stage: true,
        blit_boundary: device.supports_counter_sampling(MTLCounterSamplingPoint::AtBlitBoundary),
        draw_boundary: device.supports_counter_sampling(MTLCounterSamplingPoint::AtDrawBoundary),
        dispatch_boundary: device.supports_counter_sampling(MTLCounterSamplingPoint::AtDispatchBoundary),
        statistic_set,
    }
}

/// Whether passes can sample timestamps at their boundaries: stage-boundary sampling and a
/// `"timestamp"` counter set.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn supported(device: &Obj<MTLDevice>) -> bool {
    probe_counter_caps(device).timestamp_stage
}

fn alloc_counter_buffer(
    shared: &Shared,
    desc: &MTLCounterSampleBufferDescriptor,
) -> Result<Obj<MTLCounterSampleBuffer>, (crate::types::ErrorFilter, String)> {
    #[cfg(test)]
    {
        if shared.take_fault(super::device::fault::COUNTER_BUFFER_OOM) {
            return Err((crate::types::ErrorFilter::OutOfMemory, "injected counter sample buffer OOM".to_owned()));
        }
        if shared.take_fault(super::device::fault::COUNTER_BUFFER_INVALID) {
            return Err((crate::types::ErrorFilter::Validation, "injected invalid counter sample buffer".to_owned()));
        }
    }
    shared
        .device
        .new_counter_sample_buffer(desc)
        .map_err(|e| {
            let (code, msg) = super::error_code_and_message(e);
            (counter_error_filter(code), msg)
        })
}

impl QuerySet {
    fn invalid(device_id: usize, kind: Option<QueryKind>, count: u32) -> Self {
        Self { raw: Arc::new(QueryRaw(QueryStorage::Invalid)), kind, count, device_id }
    }

    pub(super) fn new(shared: &Shared, desc: &crate::types::QuerySetDescriptor<crate::types::Label<'_>>) -> Self {
        let label = desc.label.unwrap_or("query set");
        match desc.ty {
            crate::types::QueryType::Occlusion => Self::new_occlusion(shared, desc, label),
            crate::types::QueryType::Timestamp => Self::new_timestamp(shared, desc, label),
        }
    }

    fn new_occlusion(shared: &Shared, desc: &crate::types::QuerySetDescriptor<crate::types::Label<'_>>, label: &str) -> Self {
        let byte_size = match validate_query_set_count(desc.count, label) {
            Ok(size) => size,
            Err(msg) => {
                shared.report(crate::types::ErrorFilter::Validation, msg);
                return Self::invalid(shared.device_id(), Some(QueryKind::Occlusion), desc.count);
            }
        };
        let Ok(len) = usize::try_from(byte_size) else {
            shared.report(
                crate::types::ErrorFilter::OutOfMemory,
                format!("{label}: occlusion query buffer size {byte_size} exceeds address space"),
            );
            return Self::invalid(shared.device_id(), Some(QueryKind::Occlusion), desc.count);
        };
        #[cfg(test)]
        if shared.take_fault(super::device::fault::OCCLUSION_BUFFER) {
            shared.report(
                crate::types::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not allocate {len}-byte occlusion query buffer"),
            );
            return Self::invalid(shared.device_id(), Some(QueryKind::Occlusion), desc.count);
        }
        let Some(raw) = shared
            .device
            .new_buffer_with_length(len, MTLResourceOptions::StorageModeShared)
        else {
            shared.report(
                crate::types::ErrorFilter::OutOfMemory,
                format!("{label}: Metal could not allocate {len}-byte occlusion query buffer"),
            );
            return Self::invalid(shared.device_id(), Some(QueryKind::Occlusion), desc.count);
        };
        #[cfg(debug_assertions)]
        if let Some(lbl) = desc.label {
            raw.set_label(Some(&NSString::from_str(lbl)));
        }
        Self {
            raw: Arc::new(QueryRaw(QueryStorage::Occlusion(raw))),
            kind: Some(QueryKind::Occlusion),
            count: desc.count,
            device_id: shared.device_id(),
        }
    }

    fn new_timestamp(shared: &Shared, desc: &crate::types::QuerySetDescriptor<crate::types::Label<'_>>, label: &str) -> Self {
        if let Err(msg) = validate_query_set_count(desc.count, label) {
            shared.report(crate::types::ErrorFilter::Validation, msg);
            return Self::invalid(shared.device_id(), Some(QueryKind::Timestamp), desc.count);
        }
        let d = MTLCounterSampleBufferDescriptor::new();
        d.set_storage_mode(MTLStorageMode::Shared);
        // SAFETY: `validate_query_set_count` bounded `desc.count` to `1..=4096`, within Metal's
        // sample buffer limit.
        unsafe { d.set_sample_count(desc.count as usize) };
        if let Some(lbl) = desc.label {
            d.set_label(Some(&NSString::from_str(lbl)));
        }
        #[cfg(test)]
        let hide_sets = shared.take_fault(super::device::fault::COUNTER_SETS);
        #[cfg(not(test))]
        let hide_sets = false;
        let has_selector = super::os_at_least((11, 0, 0), (14, 0, 0), (14, 0, 0), (1, 0, 0))
            && super::responds_to(shared.device.as_any_object(), sel!(counterSets));
        let timestamp = (!hide_sets && has_selector)
            .then(|| shared.device.counter_sets())
            .flatten()
            .and_then(|sets| {
                for i in 0..sets.len() {
                    let Some(ptr) = sets.get_raw(i) else { continue };
                    if ptr.is_null() { continue }
                    // SAFETY: `MTLDevice.counterSets` holds live `id<MTLCounterSet>` entries.
                    let set = unsafe { &*ptr.cast::<MTLCounterSet>() };
                    if set.name().to_string_utf8() == "timestamp" {
                        // SAFETY: `ptr` is retained before `sets` drops.
                        return unsafe { Retained::retain_raw(ptr.cast_mut().cast::<MTLCounterSet>()) };
                    }
                }
                None
            });
        let Some(timestamp) = timestamp else {
            shared.report(
                crate::types::ErrorFilter::Validation,
                format!("{label}: Metal device has no timestamp counter set"),
            );
            return Self::invalid(shared.device_id(), Some(QueryKind::Timestamp), desc.count);
        };
        d.set_counter_set(Some(&timestamp));
        let storage = match alloc_counter_buffer(shared, &d) {
            Ok(raw) => QueryStorage::Timestamp(raw),
            Err((filter, message)) => {
                shared.report(filter, format!("{label}: a Metal counter sample buffer: {message}"));
                QueryStorage::Invalid
            }
        };
        Self {
            raw: Arc::new(QueryRaw(storage)),
            kind: Some(QueryKind::Timestamp),
            count: desc.count,
            device_id: shared.device_id(),
        }
    }
}

/// A pass's timestamp index as Metal takes it (`MTLCounterDontSample` when omitted).
fn sample_index(at: Option<u32>) -> usize {
    at.map_or(MTLCounterDontSample, |i| i as usize)
}

fn attach_pass_timestamps_set(
    shared: &Shared,
    keep: &mut Keep,
    set: &QuerySet,
    (beginning, end): (Option<u32>, Option<u32>),
    caller: &str,
    attach: impl FnOnce(&MTLCounterSampleBuffer, usize, usize),
) -> bool {
    if !set.raw.is_valid() { return false }
    let Some(kind) = set.kind else { return false };
    match validate_pass_timestamp_writes(kind, set.count, beginning, end, caller) {
        Ok(false) => return true,
        Ok(true) => {}
        Err(msg) => {
            shared.report(crate::types::ErrorFilter::Validation, msg);
            return false;
        }
    }
    if !shared.counter_caps.timestamp_stage {
        shared.report(
            crate::types::ErrorFilter::Validation,
            super::unsupported_message(format_args!("pass timestamp writes")),
        );
        return false;
    }
    let Some(sample_buf) = set.raw.timestamp() else { return false };
    attach(sample_buf, sample_index(beginning), sample_index(end));
    keep.push(set.raw.clone());
    true
}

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
                let attachment = d.sample_buffer_attachments().object_at_indexed_subscript(0);
                attachment.set_sample_buffer(Some(sample_buf));
                attachment.set_start_of_vertex_sample_index(start);
                attachment.set_end_of_vertex_sample_index(MTLCounterDontSample);
                attachment.set_start_of_fragment_sample_index(MTLCounterDontSample);
                attachment.set_end_of_fragment_sample_index(end);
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
                let attachment = d.sample_buffer_attachments().object_at_indexed_subscript(0);
                attachment.set_sample_buffer(Some(sample_buf));
                attachment.set_start_of_encoder_sample_index(start);
                attachment.set_end_of_encoder_sample_index(end);
            }
        },
    )
}

/// Validates and attaches `occlusion_query_set` as `visibilityResultBuffer` on
/// `MTLRenderPassDescriptor`. Returns `Err(())` when the pass should be invalidated.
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
            crate::types::ErrorFilter::Validation,
            "CommandEncoder::begin_render_pass: occlusion_query_set requires a QueryType::Occlusion query set".to_owned(),
        );
        return Err(());
    };
    d.set_visibility_result_buffer(Some(occ_buf));
    keep.push(set.raw.clone());
    Ok(Some(Box::new(OcclusionTracker::new(set.count))))
}

fn step_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&MTLRenderCommandEncoder>,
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
        Ok(offset) => {
            // SAFETY: `tracker` is `Some` only when `attach_render_occlusion_direct` attached a
            // `visibilityResultBuffer` of `query_count * 8` bytes, `mode` is `Boolean` or
            // `Disabled`, and `OcclusionTracker` only yields 8-byte-aligned `offset = index * 8`
            // with `index < query_count`.
            unsafe { enc.set_visibility_result_mode(mode, offset) };
        }
        Err(msg) => {
            let shared = rec.lock().shared_arc();
            shared.report(crate::types::ErrorFilter::Validation, msg);
        }
    }
}

/// Starts occlusion query `query_index` on `enc` using `MTLVisibilityResultMode::Boolean`
/// (matching `wgpu-hal` and WebGPU's `0`/`1` boolean visibility contract).
pub(super) fn begin_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&MTLRenderCommandEncoder>,
    tracker: Option<&mut OcclusionTracker>,
    query_index: u32,
) {
    step_occlusion(rec, enc, tracker, MTLVisibilityResultMode::Boolean, "RenderPass::begin_occlusion_query", |t| t.begin(query_index));
}

/// Ends the active occlusion query on `enc`.
pub(super) fn end_occlusion(
    rec: &Mutex<Rec>,
    enc: Option<&MTLRenderCommandEncoder>,
    tracker: Option<&mut OcclusionTracker>,
) {
    step_occlusion(rec, enc, tracker, MTLVisibilityResultMode::Disabled, "RenderPass::end_occlusion_query", OcclusionTracker::end);
}

/// Disables any unclosed occlusion query before `endEncoding`, returning its query index so
/// `Drop` can report a validation error once the encoder is safely closed.
pub(super) fn disable_active_occlusion(
    enc: &MTLRenderCommandEncoder,
    tracker: Option<&mut OcclusionTracker>,
) -> Option<u32> {
    let (index, offset) = tracker.and_then(OcclusionTracker::finish)?;
    // SAFETY: `tracker` is `Some` only when `attach_render_occlusion_direct` attached a
    // `visibilityResultBuffer` of `query_count * 8` bytes, and `OcclusionTracker::finish` yields
    // an 8-byte-aligned in-bounds offset (or `0`) while disabling visibility recording.
    unsafe { enc.set_visibility_result_mode(MTLVisibilityResultMode::Disabled, offset) };
    Some(index)
}

struct TimestampWriteSpec {
    supported: fn(CounterCaps) -> bool,
    unsupported: &'static str,
    feature: crate::types::Features,
    feature_name: &'static str,
    caller: &'static str,
}

const ENCODER_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.timestamp_stage,
    unsupported: "timestamps between passes",
    feature: crate::types::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
    feature_name: "TIMESTAMP_QUERY_INSIDE_ENCODERS",
    caller: "CommandEncoder::write_timestamp",
};
const RENDER_PASS_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.draw_boundary,
    unsupported: "timestamps inside passes",
    feature: crate::types::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
    feature_name: "TIMESTAMP_QUERY_INSIDE_PASSES",
    caller: "RenderPass::write_timestamp",
};
const COMPUTE_PASS_TIMESTAMP: TimestampWriteSpec = TimestampWriteSpec {
    supported: |c: CounterCaps| c.dispatch_boundary,
    unsupported: "timestamps inside passes",
    feature: crate::types::Features::TIMESTAMP_QUERY_INSIDE_PASSES,
    feature_name: "TIMESTAMP_QUERY_INSIDE_PASSES",
    caller: "ComputePass::write_timestamp",
};

/// Validates a `write_timestamp` call (between passes or inside a pass) against hardware counter
/// caps, enabled `crate::types::Features`, and query-set bounds.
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
        shared.report(crate::types::ErrorFilter::Validation, format!("{} requires Features::{}", spec.caller, spec.feature_name));
        return None;
    }
    let kind = set.kind?;
    if let Err(msg) = validate_query_index(kind, QueryKind::Timestamp, set.count, query_index, spec.caller) {
        shared.report(crate::types::ErrorFilter::Validation, msg);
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
                blit.sample_counters_in_buffer(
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
            let attachment = d.sample_buffer_attachments().object_at_indexed_subscript(0);
            attachment.set_sample_buffer(Some(sample_buf));
            attachment.set_start_of_encoder_sample_index(MTLCounterDontSample);
            attachment.set_end_of_encoder_sample_index(query_index as usize);
        }
        // SAFETY: `rec.pass_buffer()` closed any active encoder on uncommitted `cb`, and `d`
        // references validated `sample_buf` and `query_index`.
        let Some(blit) = (unsafe { shared.blit_encoder_with_descriptor(cb, &d, "write_timestamp") })
        else {
            rec.poison("Metal could not create a timestamp blit command encoder");
            return;
        };
        #[cfg(debug_assertions)]
        blit.set_label(Some(&NSString::from_str("rune metal timestamp blit")));
        // Apple Silicon elides empty blit passes (leaving sample = 0); a 4-byte fill into our
        // tracked scratch buffer forces execution and orders consecutive `write_timestamp` calls.
        // SAFETY: `scratch.0` was allocated on `shared.device` with `TIMESTAMP_SCRATCH_BYTES` (16)
        // bytes, `0..4` is non-empty and in bounds, and `blit` is an active encoder.
        unsafe { blit.fill_buffer(&scratch.0, NSRange::new(0, 4), 1) };
        // SAFETY: `blit` was created above and is ended once here.
        unsafe { blit.end_encoding() };
        rec.keep.push(raw_arc);
        rec.keep.push(scratch);
    });
}

/// Resolves validated `first..first + count` queries from `set` into `dst` at `offset` on `blit`.
pub(super) fn resolve_on_blit(
    blit: &MTLBlitCommandEncoder,
    set: &QueryRaw,
    first: u32,
    count: u32,
    dst: &MTLBuffer,
    offset: u64,
) {
    let Ok(dst_offset) = usize::try_from(offset) else { return };
    match &set.0 {
        QueryStorage::Timestamp(sample_buf) => {
            // SAFETY: caller validated `first + count <= set.count` and destination bounds via
            // `check_resolve_query_set`; both resources stay alive in `rec.keep`.
            unsafe {
                blit.resolve_counters(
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
                blit.copy_from_buffer_to_buffer(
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
pub(super) fn presentation_timestamp() -> crate::types::PresentationTimestamp {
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
    crate::types::PresentationTimestamp(scale_mach_ticks_to_ns(ticks, numer, denom))
}