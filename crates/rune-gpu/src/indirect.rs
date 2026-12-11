//! Validation for indirect compute dispatch and indirect render draw arguments.

#![forbid(unsafe_code)]

/// Required byte alignment for WebGPU and Metal indirect buffer offsets.
pub(crate) const INDIRECT_OFFSET_ALIGNMENT: wgpu::BufferAddress = 4;

/// Required byte alignment for `ComputePass::dispatch_workgroups_indirect` offsets in WebGPU and
/// Metal.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const DISPATCH_OFFSET_ALIGNMENT: wgpu::BufferAddress = INDIRECT_OFFSET_ALIGNMENT;

/// Byte size of `wgpu::wgt::DispatchIndirectArgs` (`[u32; 3]`, matching Metal's
/// `MTLDispatchThreadgroupsIndirectArguments`).
pub(crate) const DISPATCH_ARGS_SIZE: wgpu::BufferAddress =
    std::mem::size_of::<wgpu::wgt::DispatchIndirectArgs>() as wgpu::BufferAddress;

/// Byte size of `wgpu::wgt::DrawIndirectArgs` (`[u32; 4]`, matching Metal's
/// `MTLDrawPrimitivesIndirectArguments`).
pub(crate) const DRAW_ARGS_SIZE: wgpu::BufferAddress =
    std::mem::size_of::<wgpu::wgt::DrawIndirectArgs>() as wgpu::BufferAddress;

/// Byte size of `wgpu::wgt::DrawIndexedIndirectArgs` (`u32, u32, u32, i32, u32`, matching Metal's
/// `MTLDrawIndexedPrimitivesIndirectArguments`).
pub(crate) const DRAW_INDEXED_ARGS_SIZE: wgpu::BufferAddress =
    std::mem::size_of::<wgpu::wgt::DrawIndexedIndirectArgs>() as wgpu::BufferAddress;

/// Distinguishes non-indexed and indexed indirect render draw argument layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IndirectDrawKind {
    /// `wgpu::wgt::DrawIndirectArgs` (16 bytes).
    Draw,
    /// `wgpu::wgt::DrawIndexedIndirectArgs` (20 bytes).
    DrawIndexed,
}

impl IndirectDrawKind {
    /// Byte stride between consecutive argument records for this draw kind.
    pub(crate) const fn stride(self) -> wgpu::BufferAddress {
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
    usage: wgpu::BufferUsages,
    offset: wgpu::BufferAddress,
    total_bytes: wgpu::BufferAddress,
    buffer_size: wgpu::BufferAddress,
) -> Result<usize, String> {
    if !usage.contains(wgpu::BufferUsages::INDIRECT) {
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
    usage: wgpu::BufferUsages,
    offset: wgpu::BufferAddress,
    buffer_size: wgpu::BufferAddress,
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
    usage: wgpu::BufferUsages,
    offset: wgpu::BufferAddress,
    count: u32,
    buffer_size: wgpu::BufferAddress,
) -> Result<usize, String> {
    let stride = kind.stride();
    let total = stride.checked_mul(u64::from(count)).ok_or_else(|| {
        indirect_err(format_args!("{call_name} count {count} overflows {stride}-byte {}", kind.struct_name()))
    })?;
    validate_range(call_name, kind.struct_name(), usage, offset, total, buffer_size)
}

#[cfg(test)]
#[path = "indirect_tests.rs"]
mod tests;
