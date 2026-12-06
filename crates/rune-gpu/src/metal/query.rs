//! Timestamp query sets: a counter sample buffer that passes sample into at their boundaries
//! and `resolve_query_set` resolves into a buffer, as wgpu-hal does.

#![allow(unsafe_code)]

use std::sync::Arc;

use objc2_foundation::NSString;
use objc2_metal::{
    MTLCounterDontSample, MTLCounterSampleBuffer, MTLCounterSampleBufferDescriptor, MTLCounterSampleBufferError, MTLCounterSamplingPoint,
    MTLCounterSet, MTLDevice, MTLStorageMode,
};
use wgpu::custom::*;

use super::{Obj, Shared, send_sync};

#[derive(Debug)]
pub(crate) struct QuerySet {
    pub(super) raw: Arc<QueryRaw>,
    /// The queries the set was made with, which a resolve's range must fit.
    pub(super) count: u32,
}

#[derive(Debug)]
pub(crate) struct QueryRaw(pub(super) Option<Obj<dyn MTLCounterSampleBuffer>>);
send_sync!(QueryRaw);

pub(super) fn counter_error_filter(code: isize) -> wgpu::ErrorFilter {
    match MTLCounterSampleBufferError(code) {
        MTLCounterSampleBufferError::OutOfMemory => wgpu::ErrorFilter::OutOfMemory,
        MTLCounterSampleBufferError::Invalid => wgpu::ErrorFilter::Validation,
        _ => wgpu::ErrorFilter::Internal,
    }
}

/// Whether passes can sample timestamps at their boundaries: stage-boundary sampling and a
/// `timestamp` counter set, which `QuerySet::new` samples into.
pub(super) fn supported(device: &Obj<dyn MTLDevice>) -> bool {
    device.supportsCounterSampling(MTLCounterSamplingPoint::AtStageBoundary)
        && device.counterSets().is_some_and(|sets| sets.iter().any(|s| s.name().to_string() == "timestamp"))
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
    pub(super) fn new(shared: &Shared, desc: &wgpu::QuerySetDescriptor<'_>) -> Self {
        if !matches!(desc.ty, wgpu::QueryType::Timestamp) { super::unsupported!("{:?} queries", desc.ty) }
        let label = desc.label.unwrap_or("query set");
        let d = MTLCounterSampleBufferDescriptor::new();
        d.setStorageMode(MTLStorageMode::Shared);
        // SAFETY: wgpu limits a query set to 4096 queries, within Metal's sample buffer size.
        unsafe { d.setSampleCount(desc.count.max(1) as usize) };
        if let Some(label) = desc.label { d.setLabel(&NSString::from_str(label)); }
        #[cfg(test)]
        let hide_sets = shared.take_fault(super::device::fault::COUNTER_SETS);
        #[cfg(not(test))]
        let hide_sets = false;
        let timestamp = (!hide_sets)
            .then(|| shared.device.counterSets())
            .flatten()
            .and_then(|sets| sets.iter().find(|s| s.name().to_string() == "timestamp"));
        let Some(timestamp) = timestamp else {
            shared.report(wgpu::ErrorFilter::Validation, format!("{label}: Metal device has no timestamp counter set"));
            return QuerySet { raw: Arc::new(QueryRaw(None)), count: desc.count };
        };
        d.setCounterSet(Some(&timestamp));
        let raw = match alloc_counter_buffer(shared, &d) {
            Ok(raw) => Some(raw),
            Err((filter, message)) => {
                shared.report(filter, format!("{label}: a Metal counter sample buffer: {message}"));
                None
            }
        };
        QuerySet { raw: Arc::new(QueryRaw(raw)), count: desc.count }
    }
}

impl QuerySetInterface for QuerySet {
    fn destroy(&self) {}
}

/// A pass's timestamp indices as Metal takes them.
pub(super) fn index(at: Option<u32>) -> usize { at.map_or(MTLCounterDontSample, |i| i as usize) }
