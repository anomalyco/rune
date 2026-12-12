use super::{BoundVertex, PassRenderState, clamp_scissor};

#[test]
fn pass_render_state_deduplicates_bindings_and_clears_style_block_on_pipeline_change() {
    let mut state = PassRenderState::default();

    // Scissor deduplication.
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(!state.set_scissor([0, 0, 800, 600]));
    assert!(state.set_scissor([16, 16, 400, 300]));
    assert_eq!(state.applied_scissor, Some([16, 16, 400, 300]));

    // Group 0 deduplication.
    assert!(state.set_group0(0x1000));
    assert!(!state.set_group0(0x1000));
    assert!(state.set_group0(0x2000));
    assert!(!state.set_group0(0x2000));

    // Vertex buffer deduplication.
    assert!(state.set_vertex(BoundVertex::Wide));
    assert!(!state.set_vertex(BoundVertex::Wide));
    assert!(state.set_vertex(BoundVertex::Compact));
    assert!(!state.set_vertex(BoundVertex::Compact));

    // Pipeline & compact style-block deduplication: switching pipeline clears style block
    // because dynamic bind group 1 is tied to the bound pipeline layout.
    assert!(state.set_pipeline(0xA000));
    assert!(!state.set_pipeline(0xA000));
    assert!(state.set_style_block(3));
    assert!(!state.set_style_block(3));
    assert!(state.set_style_block(4));
    assert!(!state.set_style_block(4));

    // Switching pipeline clears bound_style_block, forcing rebind even for the same block index.
    assert!(state.set_pipeline(0xB000));
    assert_eq!(state.bound_style_block, None);
    assert!(state.set_style_block(4));
    assert!(!state.set_style_block(4));

    // Scissor changes never invalidate pipeline, bind group, vertex buffer, or style block.
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(!state.set_pipeline(0xB000));
    assert!(!state.set_group0(0x2000));
    assert!(!state.set_vertex(BoundVertex::Compact));
    assert!(!state.set_style_block(4));

    // Explicit reset clears every tracked field so external pass mutations can never drift.
    state.reset();
    assert_eq!(state, PassRenderState::default());
    assert!(state.set_scissor([0, 0, 800, 600]));
    assert!(state.set_pipeline(0xB000));
    assert!(state.set_group0(0x2000));
    assert!(state.set_vertex(BoundVertex::Compact));
    assert!(state.set_style_block(4));
}

#[test]
fn clamp_scissor_intersects_bounds_and_handles_disjoint_or_saturated_rects() {
    // No bound passes rect through unchanged.
    assert_eq!(clamp_scissor([10, 20, 100, 50], None), [10, 20, 100, 50]);

    // Overlapping bound clamps to exact intersection.
    assert_eq!(
        clamp_scissor([10, 20, 100, 50], Some([50, 30, 80, 100])),
        [50, 30, 60, 40],
    );

    // Identical clamped result across different outer/inner clips enables scissor dedup.
    let bound = Some([40, 40, 20, 20]);
    let full = clamp_scissor([0, 0, 800, 600], bound);
    let inner = clamp_scissor([20, 20, 200, 200], bound);
    assert_eq!(full, [40, 40, 20, 20]);
    assert_eq!(inner, full);

    let mut state = PassRenderState::default();
    assert!(state.set_scissor(full));
    assert!(!state.set_scissor(inner));

    // Disjoint bound collapses to zero width/height without underflow.
    assert_eq!(clamp_scissor([0, 0, 10, 10], Some([50, 50, 20, 20])), [50, 50, 0, 0]);

    // Extreme u32 coordinates saturate safely without wrap-around.
    assert_eq!(
        clamp_scissor([u32::MAX - 10, 0, 100, 50], Some([u32::MAX - 20, 0, 15, 50])),
        [u32::MAX - 10, 0, 5, 50],
    );
}