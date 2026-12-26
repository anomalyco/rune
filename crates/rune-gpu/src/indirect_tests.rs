use std::mem::{align_of, offset_of, size_of};

use crate::types::{BufferUsages, IndexFormat};

use super::{
    DISPATCH_ARGS_SIZE, DISPATCH_OFFSET_ALIGNMENT, DRAW_ARGS_SIZE, DRAW_INDEXED_ARGS_SIZE,
    INDIRECT_OFFSET_ALIGNMENT, IndirectDrawKind, VERTEX_BUFFER_ALIGNMENT, validate_dispatch,
    validate_draw, validate_index_buffer, validate_indirect_index_slice, validate_vertex_buffer,
    vertex_bind_offset,
};

#[test]
fn dispatch_indirect_args_matches_metal_layout() {
    type Args = crate::types::wgt::DispatchIndirectArgs;
    assert_eq!(DISPATCH_OFFSET_ALIGNMENT, 4);
    assert_eq!(INDIRECT_OFFSET_ALIGNMENT, 4);
    assert_eq!(DISPATCH_ARGS_SIZE, 12);
    assert_eq!(size_of::<Args>(), 12);
    assert_eq!(align_of::<Args>(), 4);
    assert_eq!(offset_of!(Args, x), 0);
    assert_eq!(offset_of!(Args, y), 4);
    assert_eq!(offset_of!(Args, z), 8);
}

#[test]
fn draw_indirect_args_match_metal_layouts() {
    type Draw = crate::types::wgt::DrawIndirectArgs;
    assert_eq!(DRAW_ARGS_SIZE, 16);
    assert_eq!(IndirectDrawKind::Draw.stride(), 16);
    assert_eq!(size_of::<Draw>(), 16);
    assert_eq!(align_of::<Draw>(), 4);
    assert_eq!(offset_of!(Draw, vertex_count), 0);
    assert_eq!(offset_of!(Draw, instance_count), 4);
    assert_eq!(offset_of!(Draw, first_vertex), 8);
    assert_eq!(offset_of!(Draw, first_instance), 12);

    type DrawIndexed = crate::types::wgt::DrawIndexedIndirectArgs;
    assert_eq!(DRAW_INDEXED_ARGS_SIZE, 20);
    assert_eq!(IndirectDrawKind::DrawIndexed.stride(), 20);
    assert_eq!(size_of::<DrawIndexed>(), 20);
    assert_eq!(align_of::<DrawIndexed>(), 4);
    assert_eq!(offset_of!(DrawIndexed, index_count), 0);
    assert_eq!(offset_of!(DrawIndexed, instance_count), 4);
    assert_eq!(offset_of!(DrawIndexed, first_index), 8);
    assert_eq!(offset_of!(DrawIndexed, base_vertex), 12);
    assert_eq!(offset_of!(DrawIndexed, first_instance), 16);
}

#[test]
fn valid_offsets_and_combined_usages_succeed() {
    assert_eq!(validate_dispatch(BufferUsages::INDIRECT, 0, 12), Ok(0));
    assert_eq!(
        validate_dispatch(
            BufferUsages::INDIRECT | BufferUsages::STORAGE | BufferUsages::COPY_DST,
            16,
            28,
        ),
        Ok(16)
    );
    assert_eq!(validate_dispatch(BufferUsages::INDIRECT | BufferUsages::COPY_DST, 4, 16), Ok(4));
    assert_eq!(validate_dispatch(BufferUsages::INDIRECT, 256, 512), Ok(256));

    let combined = BufferUsages::INDIRECT | BufferUsages::STORAGE | BufferUsages::COPY_DST;
    assert_eq!(validate_draw("draw_indirect", IndirectDrawKind::Draw, combined, 0, 1, 16), Ok(0));
    assert_eq!(validate_draw("draw_indirect", IndirectDrawKind::Draw, combined, 4, 1, 20), Ok(4));
    assert_eq!(
        validate_draw("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, combined, 0, 1, 20),
        Ok(0)
    );
    assert_eq!(
        validate_draw("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, combined, 12, 1, 32),
        Ok(12)
    );
    assert_eq!(
        validate_draw("multi_draw_indirect", IndirectDrawKind::Draw, combined, 8, 3, 56),
        Ok(8)
    );
    assert_eq!(
        validate_draw(
            "multi_draw_indexed_indirect",
            IndirectDrawKind::DrawIndexed,
            combined,
            4,
            4,
            84,
        ),
        Ok(4)
    );
    // Zero-count multi-draws are valid when offset <= buffer_size.
    assert_eq!(
        validate_draw("multi_draw_indirect", IndirectDrawKind::Draw, combined, 0, 0, 0),
        Ok(0)
    );
    assert_eq!(
        validate_draw("multi_draw_indirect", IndirectDrawKind::Draw, combined, 16, 0, 16),
        Ok(16)
    );
}

#[test]
fn missing_indirect_usage_is_rejected() {
    let err = validate_dispatch(BufferUsages::STORAGE | BufferUsages::COPY_DST, 0, 64).unwrap_err();
    assert!(err.contains("INDIRECT"), "unexpected error: {err}");

    for (name, kind, count) in [
        ("draw_indirect", IndirectDrawKind::Draw, 1),
        ("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, 1),
        ("multi_draw_indirect", IndirectDrawKind::Draw, 0),
        ("multi_draw_indexed_indirect", IndirectDrawKind::DrawIndexed, 2),
    ] {
        let err = validate_draw(name, kind, BufferUsages::VERTEX | BufferUsages::INDEX, 0, count, 64)
            .unwrap_err();
        assert!(err.contains(name) && err.contains("INDIRECT"), "unexpected error: {err}");
    }
}

#[test]
fn misaligned_offsets_are_rejected() {
    for offset in [1u64, 2, 3, 5, 6, 7, 13, 14, 15] {
        let err = validate_dispatch(BufferUsages::INDIRECT, offset, 64).unwrap_err();
        assert!(err.contains("multiple of 4"), "offset {offset} error: {err}");

        let err = validate_draw("draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, offset, 1, 64)
            .unwrap_err();
        assert!(err.contains("multiple of 4"), "draw offset {offset} error: {err}");

        let err = validate_draw(
            "draw_indexed_indirect",
            IndirectDrawKind::DrawIndexed,
            BufferUsages::INDIRECT,
            offset,
            1,
            64,
        )
        .unwrap_err();
        assert!(err.contains("multiple of 4"), "indexed offset {offset} error: {err}");

        let err = validate_draw(
            "multi_draw_indirect",
            IndirectDrawKind::Draw,
            BufferUsages::INDIRECT,
            offset,
            0,
            64,
        )
        .unwrap_err();
        assert!(err.contains("multiple of 4"), "zero-count offset {offset} error: {err}");
    }
}

#[test]
fn out_of_bounds_and_overflow_ranges_are_rejected() {
    for size in [0u64, 4, 8, 11] {
        let err = validate_dispatch(BufferUsages::INDIRECT, 0, size).unwrap_err();
        assert!(err.contains("exceeds buffer size"), "size {size} error: {err}");
    }
    for (offset, size) in [(4u64, 12u64), (12, 16), (16, 24), (20, 28)] {
        let err = validate_dispatch(BufferUsages::INDIRECT, offset, size).unwrap_err();
        assert!(err.contains("exceeds buffer size"), "offset {offset} size {size} error: {err}");
    }
    // 4-byte aligned value near u64::MAX must not wrap around.
    let aligned_max = u64::MAX - 3;
    assert_eq!(aligned_max % 4, 0);
    let err = validate_dispatch(BufferUsages::INDIRECT, aligned_max, u64::MAX).unwrap_err();
    assert!(err.contains("overflows"), "overflow error: {err}");

    // Single draw and indexed draw boundary sizes.
    assert!(validate_draw("draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 0, 1, 15).is_err());
    assert!(validate_draw("draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 4, 1, 16).is_err());
    assert!(
        validate_draw("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, BufferUsages::INDIRECT, 0, 1, 19)
            .is_err()
    );
    assert!(
        validate_draw("draw_indexed_indirect", IndirectDrawKind::DrawIndexed, BufferUsages::INDIRECT, 4, 1, 20)
            .is_err()
    );

    // Multi-draw overrun on the last record.
    let err = validate_draw("multi_draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 16, 3, 60)
        .unwrap_err();
    assert!(err.contains("exceeds buffer size"), "multi draw overrun: {err}");
    let err = validate_draw(
        "multi_draw_indexed_indirect",
        IndirectDrawKind::DrawIndexed,
        BufferUsages::INDIRECT,
        0,
        3,
        56,
    )
    .unwrap_err();
    assert!(err.contains("exceeds buffer size"), "multi indexed overrun: {err}");

    // Zero-count multi-draw still rejects offset > buffer_size.
    let err = validate_draw("multi_draw_indirect", IndirectDrawKind::Draw, BufferUsages::INDIRECT, 20, 0, 16)
        .unwrap_err();
    assert!(err.contains("exceeds buffer size"), "zero-count oob: {err}");

    // Overflow on offset + count * stride.
    let err = validate_draw(
        "multi_draw_indirect",
        IndirectDrawKind::Draw,
        BufferUsages::INDIRECT,
        aligned_max,
        1,
        u64::MAX,
    )
    .unwrap_err();
    assert!(err.contains("overflows"), "draw overflow: {err}");
    let err = validate_draw(
        "multi_draw_indexed_indirect",
        IndirectDrawKind::DrawIndexed,
        BufferUsages::INDIRECT,
        u64::MAX - 15,
        1,
        u64::MAX,
    )
    .unwrap_err();
    assert!(err.contains("overflows"), "indexed overflow: {err}");
}

#[test]
fn index_buffer_and_indirect_slice_validation() {
    let idx = BufferUsages::INDEX;
    assert_eq!(validate_index_buffer("set_index", idx, IndexFormat::Uint16, 2, 4, 8), Ok((2, 2)));
    assert_eq!(validate_index_buffer("set_index", idx, IndexFormat::Uint32, 4, 4, 8), Ok((4, 4)));
    assert_eq!(validate_index_buffer("set_index", idx, IndexFormat::Uint32, 8, 0, 8), Ok((8, 4)));
    assert!(validate_index_buffer("set_index", BufferUsages::VERTEX, IndexFormat::Uint16, 0, 4, 8).is_err());
    assert!(validate_index_buffer("set_index", idx, IndexFormat::Uint16, 1, 2, 8).is_err());
    assert!(validate_index_buffer("set_index", idx, IndexFormat::Uint32, 2, 4, 8).is_err());
    assert!(validate_index_buffer("set_index", idx, IndexFormat::Uint16, 6, 4, 8).is_err());
    assert!(validate_index_buffer("set_index", idx, IndexFormat::Uint32, u64::MAX - 3, 8, u64::MAX).is_err());

    assert_eq!(validate_indirect_index_slice("draw", 2, 2, 2, 8), Ok(2));
    assert_eq!(validate_indirect_index_slice("draw", 4, 4, 4, 8), Ok(4));
    assert!(validate_indirect_index_slice("draw", 0, 0, 2, 8).is_err());
    assert!(validate_indirect_index_slice("draw", 0, 1, 2, 8).is_err());
    assert!(validate_indirect_index_slice("draw", 0, 2, 4, 8).is_err());
    assert!(validate_indirect_index_slice("draw", 2, 4, 4, 8).is_err());
    assert!(validate_indirect_index_slice("draw", 6, 4, 2, 8).is_err());
    assert!(validate_indirect_index_slice("draw", 8, 2, 2, 8).is_err());
}

#[test]
fn vertex_buffer_validation_enforces_usage_alignment_and_bounds() {
    assert_eq!(VERTEX_BUFFER_ALIGNMENT, 4);
    let vtx = BufferUsages::VERTEX;
    assert_eq!(validate_vertex_buffer("set_vertex", vtx, 0, 16, 16), Ok(0));
    assert_eq!(validate_vertex_buffer("set_vertex", vtx, 4, 12, 16), Ok(4));
    assert_eq!(validate_vertex_buffer("set_vertex", vtx, 16, 0, 16), Ok(16));
    assert_eq!(vertex_bind_offset(4, 12, 16), 4);
    assert_eq!(vertex_bind_offset(16, 0, 16), 0);
    assert_eq!(vertex_bind_offset(0, 0, 0), 0);

    // Missing VERTEX usage.
    let err = validate_vertex_buffer("set_vertex", BufferUsages::INDEX, 0, 16, 16).unwrap_err();
    assert!(err.contains("BufferUsages::VERTEX"), "{err}");

    // Unaligned offset (including issue #12210 repro `.slice(1..)`).
    for bad_offset in [1, 2, 3, 5, 15] {
        let err = validate_vertex_buffer("set_vertex", vtx, bad_offset, 4, 64).unwrap_err();
        assert!(err.contains("multiple of 4"), "{bad_offset}: {err}");
    }

    // Slice end exceeding buffer size or overflowing.
    let err = validate_vertex_buffer("set_vertex", vtx, 8, 12, 16).unwrap_err();
    assert!(err.contains("exceeds buffer size"), "{err}");
    let err = validate_vertex_buffer("set_vertex", vtx, 20, 0, 16).unwrap_err();
    assert!(err.contains("exceeds buffer size"), "{err}");
    let err = validate_vertex_buffer("set_vertex", vtx, u64::MAX - 3, 8, u64::MAX).unwrap_err();
    assert!(err.contains("overflows"), "{err}");
}
