//! Pure, cross-platform validation and clock-scaling helpers for Metal occlusion and timestamp
//! queries.
//!
//! Because `wgpu` forwards calls on a `custom` backend without running `wgpu-core`'s validation
//! pass, these checks enforce WebGPU's query-set bounds, type compatibility, alignment, and
//! in-pass occlusion state machine before encoding Metal commands.

#![forbid(unsafe_code)]

/// Maximum queries allowed in a single `crate::types::QuerySet` (matches WebGPU / `wgpu-core`).
pub(crate) const MAX_QUERIES: u32 = crate::types::QUERY_SET_MAX_QUERIES;

/// Byte size of one resolved occlusion or timestamp query slot (`8` bytes, little-endian `u64`).
pub(crate) const QUERY_BYTES: u64 = crate::types::QUERY_SIZE as u64;

/// Required byte alignment for `CommandEncoder::resolve_query_set` destination offsets (`256`).
#[cfg(test)]
pub(crate) const RESOLVE_ALIGNMENT: u64 = crate::types::QUERY_RESOLVE_BUFFER_ALIGNMENT;

/// Formats a rejected query call out of line: only a bad call pays for the message.
#[cold]
#[inline(never)]
fn query_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Supported query set kinds on Rune's native Metal backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueryKind {
    /// Core WebGPU boolean visibility query (`MTLVisibilityResultMode::Boolean`, 0 or 1 `u64`).
    Occlusion,
    /// GPU counter-sample timestamp query (`MTLCounterSampleBuffer` `"timestamp"` counter set).
    Timestamp,
}

impl QueryKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Occlusion => "Occlusion",
            Self::Timestamp => "Timestamp",
        }
    }
}

/// Validates a `crate::types::QuerySetDescriptor::count` (`1..=QUERY_SET_MAX_QUERIES`) and returns the
/// backing byte size (`count * QUERY_SIZE`) for occlusion query visibility buffers.
pub(crate) fn validate_query_set_count(count: u32, label: &str) -> Result<u64, String> {
    if count == 0 {
        return Err(query_err(format_args!("{label}: query set count must be greater than 0")));
    }
    if count > MAX_QUERIES {
        return Err(query_err(format_args!(
            "{label}: query set count {count} exceeds maximum {MAX_QUERIES}"
        )));
    }
    u64::from(count)
        .checked_mul(QUERY_BYTES)
        .ok_or_else(|| query_err(format_args!("{label}: query set byte size overflows u64")))
}

/// Validates that `query_set` has the expected [`QueryKind`] and that `index < count`, returning
/// the 8-byte-aligned byte offset `index * QUERY_SIZE`.
pub(crate) fn validate_query_index(
    actual: QueryKind,
    expected: QueryKind,
    count: u32,
    index: u32,
    call: &str,
) -> Result<u64, String> {
    if actual != expected {
        return Err(query_err(format_args!(
            "{call}: query set has type {}, expected {}",
            actual.label(),
            expected.label(),
        )));
    }
    if index >= count {
        return Err(query_err(format_args!(
            "{call}: query index {index} is out of bounds for query set of size {count}"
        )));
    }
    u64::from(index)
        .checked_mul(QUERY_BYTES)
        .ok_or_else(|| query_err(format_args!("{call}: query index {index} byte offset overflows u64")))
}

/// Validates render or compute pass `timestamp_writes` (`QueryKind::Timestamp`, indices within
/// `0..count`, and distinct when both are present). Returns `true` if at least one boundary index
/// is set and should be attached to Metal's pass descriptor.
pub(crate) fn validate_pass_timestamp_writes(
    actual: QueryKind,
    count: u32,
    beginning: Option<u32>,
    end: Option<u32>,
    call: &str,
) -> Result<bool, String> {
    if actual != QueryKind::Timestamp {
        return Err(query_err(format_args!(
            "{call}: timestamp_writes requires a Timestamp query set, got {}",
            actual.label(),
        )));
    }
    if let Some(i) = beginning
        && i >= count
    {
        return Err(query_err(format_args!(
            "{call}: beginning_of_pass_write_index {i} is out of bounds for query set of size {count}"
        )));
    }
    if let Some(i) = end
        && i >= count
    {
        return Err(query_err(format_args!(
            "{call}: end_of_pass_write_index {i} is out of bounds for query set of size {count}"
        )));
    }
    if let (Some(b), Some(e)) = (beginning, end)
        && b == e
    {
        return Err(query_err(format_args!(
            "{call}: beginning_of_pass_write_index and end_of_pass_write_index must differ (both are {b})"
        )));
    }
    Ok(beginning.is_some() || end.is_some())
}

/// Computes `(source_offset_bytes, byte_length)` for resolving `count` occlusion queries starting
/// at `first` via `copyFromBuffer:sourceOffset:toBuffer:destinationOffset:size:`.
///
/// Caller must validate `first + count <= set.count` first; checked arithmetic guards against
/// overflow on all pointer widths.
pub(crate) fn occlusion_copy_span(first: u32, count: u32) -> Option<(usize, usize)> {
    let src_offset = u64::from(first).checked_mul(QUERY_BYTES)?;
    let byte_len = u64::from(count).checked_mul(QUERY_BYTES)?;
    src_offset.checked_add(byte_len)?;
    Some((usize::try_from(src_offset).ok()?, usize::try_from(byte_len).ok()?))
}

/// Converts a query index into a `usize` byte offset into a visibility result buffer.
fn query_byte_offset(index: u32, call: &str) -> Result<usize, String> {
    let bytes = u64::from(index)
        .checked_mul(QUERY_BYTES)
        .ok_or_else(|| query_err(format_args!("{call}: query index {index} byte offset overflows u64")))?;
    usize::try_from(bytes)
        .map_err(|_| query_err(format_args!("{call}: query index {index} byte offset exceeds platform address space")))
}

#[cold]
#[inline(never)]
fn begin_out_of_bounds_err(index: u32, query_count: u32) -> String {
    format!(
        "RenderPass::begin_occlusion_query: query index {index} is out of bounds for query set of size {query_count}"
    )
}

#[cold]
#[inline(never)]
fn begin_while_active_err(index: u32, active: u32) -> String {
    format!("RenderPass::begin_occlusion_query: query {index} started while query {active} is still active")
}

#[cold]
#[inline(never)]
fn begin_reused_err(index: u32) -> String {
    format!("RenderPass::begin_occlusion_query: query {index} was already used in this render pass")
}

/// Per-render-pass occlusion query state machine, heap-allocated behind `Option<Box<_>>` only when
/// `RenderPassDescriptor::occlusion_query_set` is `Some`.
///
/// Enforces WebGPU's occlusion query rules:
/// - `query_index < query_count`
/// - at most one active occlusion query at a time
/// - each `query_index` used at most once per render pass
/// - `end_occlusion_query` pairs with an active `begin_occlusion_query`
/// - no occlusion query left active when the render pass finishes
#[derive(Debug)]
pub(crate) struct OcclusionTracker {
    query_count: u32,
    active: Option<u32>,
    used: Box<[u64]>,
}

impl OcclusionTracker {
    /// Creates a fresh tracker for a render pass bound to an occlusion query set of `query_count`
    /// queries.
    pub(crate) fn new(query_count: u32) -> Self {
        let words = query_count.div_ceil(64) as usize;
        Self {
            query_count,
            active: None,
            used: vec![0u64; words].into_boxed_slice(),
        }
    }

    /// Validates and starts occlusion query `index`, returning its 8-byte-aligned visibility buffer
    /// offset for `setVisibilityResultMode:MTLVisibilityResultModeBoolean offset:`.
    pub(crate) fn begin(&mut self, index: u32) -> Result<usize, String> {
        if index >= self.query_count {
            return Err(begin_out_of_bounds_err(index, self.query_count));
        }
        if let Some(active) = self.active {
            return Err(begin_while_active_err(index, active));
        }
        let word = (index / 64) as usize;
        let bit = 1u64 << (index % 64);
        if let Some(slot) = self.used.get(word)
            && (*slot & bit) != 0
        {
            return Err(begin_reused_err(index));
        }
        let offset = query_byte_offset(index, "RenderPass::begin_occlusion_query")?;
        if let Some(slot) = self.used.get_mut(word) {
            *slot |= bit;
        }
        self.active = Some(index);
        Ok(offset)
    }

    /// Validates and ends the active occlusion query, returning its visibility buffer offset for
    /// `setVisibilityResultMode:MTLVisibilityResultModeDisabled offset:`.
    pub(crate) fn end(&mut self) -> Result<usize, String> {
        let Some(index) = self.active.take() else {
            return Err(
                "RenderPass::end_occlusion_query: no occlusion query is currently active".into(),
            );
        };
        query_byte_offset(index, "RenderPass::end_occlusion_query")
    }

    /// Clears any unclosed occlusion query when the render pass ends or is invalidated, returning
    /// `(index, byte_offset)` so Metal visibility counting can be disabled before `endEncoding`.
    pub(crate) fn finish(&mut self) -> Option<(u32, usize)> {
        let index = self.active.take()?;
        let offset = query_byte_offset(index, "RenderPass::end_occlusion_query").unwrap_or(0);
        Some((index, offset))
    }
}

/// Scales raw `mach_absolute_time()` ticks into nanoseconds using `mach_timebase_info`'s
/// `(numer, denom)` ratio in 128-bit arithmetic, matching `wgpu-hal`'s Metal `PresentationTimer`.
///
/// Falls back to a `1 / 1` ratio if either component is zero so division can never panic.
pub(crate) const fn scale_mach_ticks_to_ns(ticks: u64, numer: u32, denom: u32) -> u128 {
    if numer == 0 || denom == 0 {
        return ticks as u128;
    }
    ((ticks as u128) * (numer as u128)) / (denom as u128)
}

/// Returns the nanoseconds-per-timestamp-tick period for `device_name`, matching `wgpu-hal`'s
/// Metal backend (`83.333` for Intel Macs, `1.0` for Apple Silicon and AMD GPUs).
pub(crate) fn timestamp_period_for_device(device_name: &str) -> f32 {
    if device_name.starts_with("Intel") {
        83.333
    } else {
        1.0
    }
}

#[cfg(test)]
#[path = "query_check_tests.rs"]
mod tests;