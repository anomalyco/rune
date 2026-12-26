//! Validation for indirect compute dispatch and indirect render draw arguments.

#![forbid(unsafe_code)]

/// Required byte alignment for WebGPU and Metal indirect buffer offsets.
pub(crate) const INDIRECT_OFFSET_ALIGNMENT: crate::types::BufferAddress = 4;

/// Required byte alignment for WebGPU and Metal vertex buffer offsets.
pub(crate) const VERTEX_BUFFER_ALIGNMENT: crate::types::BufferAddress = 4;

/// Required byte alignment for `ComputePass::dispatch_workgroups_indirect` offsets in WebGPU and
/// Metal.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const DISPATCH_OFFSET_ALIGNMENT: crate::types::BufferAddress = INDIRECT_OFFSET_ALIGNMENT;

/// Byte size of `crate::types::wgt::DispatchIndirectArgs` (`[u32; 3]`, matching Metal's
/// `MTLDispatchThreadgroupsIndirectArguments`).
pub(crate) const DISPATCH_ARGS_SIZE: crate::types::BufferAddress =
    std::mem::size_of::<crate::types::wgt::DispatchIndirectArgs>() as crate::types::BufferAddress;

/// Byte size of `crate::types::wgt::DrawIndirectArgs` (`[u32; 4]`, matching Metal's
/// `MTLDrawPrimitivesIndirectArguments`).
pub(crate) const DRAW_ARGS_SIZE: crate::types::BufferAddress =
    std::mem::size_of::<crate::types::wgt::DrawIndirectArgs>() as crate::types::BufferAddress;

/// Byte size of `crate::types::wgt::DrawIndexedIndirectArgs` (`u32, u32, u32, i32, u32`, matching Metal's
/// `MTLDrawIndexedPrimitivesIndirectArguments`).
pub(crate) const DRAW_INDEXED_ARGS_SIZE: crate::types::BufferAddress =
    std::mem::size_of::<crate::types::wgt::DrawIndexedIndirectArgs>() as crate::types::BufferAddress;

/// Distinguishes non-indexed and indexed indirect render draw argument layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum IndirectDrawKind {
    /// `crate::types::wgt::DrawIndirectArgs` (16 bytes).
    Draw,
    /// `crate::types::wgt::DrawIndexedIndirectArgs` (20 bytes).
    DrawIndexed,
}

impl IndirectDrawKind {
    /// Byte stride between consecutive argument records for this draw kind.
    pub(crate) const fn stride(self) -> crate::types::BufferAddress {
        match self {
            Self::Draw => DRAW_ARGS_SIZE,
            Self::DrawIndexed => DRAW_INDEXED_ARGS_SIZE,
        }
    }

    const fn struct_name(self) -> &'static str {
        match self {
            Self::Draw => "DrawIndirectArgs",
            Self::DrawIndexed => "DrawIndexedIndirectArgs",
        }
    }
}

#[cold]
#[inline(never)]
fn indirect_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

fn validate_range(
    call_name: &str,
    struct_name: &str,
    usage: crate::types::BufferUsages,
    offset: crate::types::BufferAddress,
    total_bytes: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> Result<usize, String> {
    if !usage.contains(crate::types::BufferUsages::INDIRECT) {
        return Err(indirect_err(format_args!("{call_name} buffer is missing BufferUsages::INDIRECT")));
    }
    if !offset.is_multiple_of(INDIRECT_OFFSET_ALIGNMENT) {
        return Err(indirect_err(format_args!(
            "{call_name} offset {offset} must be a multiple of {INDIRECT_OFFSET_ALIGNMENT} bytes"
        )));
    }
    let end = offset.checked_add(total_bytes).ok_or_else(|| {
        indirect_err(format_args!("{call_name} offset {offset} overflows {total_bytes}-byte {struct_name}"))
    })?;
    if end > buffer_size {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds buffer size {buffer_size}"
        )));
    }
    if usize::try_from(end).is_err() {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds platform pointer width"
        )));
    }
    usize::try_from(offset).map_err(|_| {
        indirect_err(format_args!("{call_name} offset {offset} exceeds platform pointer width"))
    })
}

/// Validates an indirect compute dispatch buffer and offset before encoding Metal's
/// `dispatchThreadgroupsWithIndirectBuffer:indirectBufferOffset:threadsPerThreadgroup:`.
///
/// Returns the validated byte offset as `usize` or a WebGPU-aligned validation error message.
pub(crate) fn validate_dispatch(
    usage: crate::types::BufferUsages,
    offset: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> Result<usize, String> {
    validate_range(
        "dispatch_workgroups_indirect",
        "DispatchIndirectArgs",
        usage,
        offset,
        DISPATCH_ARGS_SIZE,
        buffer_size,
    )
}

/// Validates an indirect or multi-draw indirect render buffer, offset, and draw count before
/// encoding Metal's `drawPrimitives:indirectBuffer:indirectBufferOffset:` or
/// `drawIndexedPrimitives:indexType:indexBuffer:indexBufferOffset:indirectBuffer:indirectBufferOffset:`.
///
/// Even when `count == 0`, usage, 4-byte alignment, and `offset <= buffer_size` are checked to
/// match WebGPU and `wgpu-core`.
pub(crate) fn validate_draw(
    call_name: &str,
    kind: IndirectDrawKind,
    usage: crate::types::BufferUsages,
    offset: crate::types::BufferAddress,
    count: u32,
    buffer_size: crate::types::BufferAddress,
) -> Result<usize, String> {
    let stride = kind.stride();
    let total = stride.checked_mul(u64::from(count)).ok_or_else(|| {
        indirect_err(format_args!("{call_name} count {count} overflows {stride}-byte {}", kind.struct_name()))
    })?;
    validate_range(call_name, kind.struct_name(), usage, offset, total, buffer_size)
}

/// Validates a vertex buffer binding's `BufferUsages::VERTEX`, 4-byte offset alignment, and slice
/// bounds against `buffer_size`.
pub(crate) fn validate_vertex_buffer(
    call_name: &str,
    usage: crate::types::BufferUsages,
    offset: crate::types::BufferAddress,
    size: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> Result<usize, String> {
    if !usage.contains(crate::types::BufferUsages::VERTEX) {
        return Err(indirect_err(format_args!("{call_name} buffer is missing BufferUsages::VERTEX")));
    }
    if !offset.is_multiple_of(VERTEX_BUFFER_ALIGNMENT) {
        return Err(indirect_err(format_args!(
            "{call_name} offset {offset} must be a multiple of {VERTEX_BUFFER_ALIGNMENT} bytes"
        )));
    }
    let end = offset.checked_add(size).ok_or_else(|| {
        indirect_err(format_args!("{call_name} range {offset} + {size} overflows"))
    })?;
    if end > buffer_size {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds buffer size {buffer_size}"
        )));
    }
    if usize::try_from(end).is_err() {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds platform pointer width"
        )));
    }
    usize::try_from(offset).map_err(|_| {
        indirect_err(format_args!("{call_name} offset {offset} exceeds platform pointer width"))
    })
}

/// Returns the byte offset to pass to Metal's `setVertexBuffer:offset:atIndex:` for an already
/// validated vertex slice, avoiding `offset == buffer.length` on WebGPU-valid empty tail slices.
#[inline]
pub(crate) fn vertex_bind_offset(
    offset: usize,
    size: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> usize {
    if size == 0 && u64::try_from(offset).ok() == Some(buffer_size) {
        0
    } else {
        offset
    }
}

/// Validates an index buffer binding's `BufferUsages::INDEX`, element-size offset alignment
/// (2 bytes for `Uint16`, 4 bytes for `Uint32`), and slice bounds against `buffer_size`.
pub(crate) fn validate_index_buffer(
    call_name: &str,
    usage: crate::types::BufferUsages,
    format: crate::types::IndexFormat,
    offset: crate::types::BufferAddress,
    size: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> Result<(usize, crate::types::BufferAddress), String> {
    if !usage.contains(crate::types::BufferUsages::INDEX) {
        return Err(indirect_err(format_args!("{call_name} buffer is missing BufferUsages::INDEX")));
    }
    let stride = u64::from(format.byte_size());
    if !offset.is_multiple_of(stride) {
        return Err(indirect_err(format_args!(
            "{call_name} offset {offset} must be a multiple of {stride} bytes for {format:?}"
        )));
    }
    let end = offset.checked_add(size).ok_or_else(|| {
        indirect_err(format_args!("{call_name} range {offset} + {size} overflows"))
    })?;
    if end > buffer_size {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds buffer size {buffer_size}"
        )));
    }
    if usize::try_from(end).is_err() {
        return Err(indirect_err(format_args!(
            "{call_name} range {offset}..{end} exceeds platform pointer width"
        )));
    }
    let offset_usize = usize::try_from(offset).map_err(|_| {
        indirect_err(format_args!("{call_name} offset {offset} exceeds platform pointer width"))
    })?;
    Ok((offset_usize, stride))
}

/// Validates that a bound index buffer slice holds at least one aligned, in-bounds index before
/// encoding Metal's `drawIndexedPrimitives:indexType:indexBuffer:indexBufferOffset:indirectBuffer:indirectBufferOffset:`.
pub(crate) fn validate_indirect_index_slice(
    call_name: &str,
    offset: crate::types::BufferAddress,
    size: crate::types::BufferAddress,
    stride: crate::types::BufferAddress,
    buffer_size: crate::types::BufferAddress,
) -> Result<usize, String> {
    if stride == 0
        || !offset.is_multiple_of(stride)
        || size < stride
        || offset.checked_add(size).is_none_or(|end| end > buffer_size)
    {
        return Err(indirect_err(format_args!(
            "{call_name}: index buffer slice {offset}..+{size} has no usable {stride}-byte index within buffer size {buffer_size}"
        )));
    }
    usize::try_from(offset).map_err(|_| {
        indirect_err(format_args!(
            "{call_name} index buffer offset {offset} exceeds platform pointer width"
        ))
    })
}

#[cfg(test)]
#[path = "indirect_tests.rs"]
mod tests;
