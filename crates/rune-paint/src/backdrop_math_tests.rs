use crate::backdrop_math::{
    EffectBackdropInput, GapSummary, LayerStep, gap_touches_region, level_scissor,
    plan_effect_backdrop_batches,
    summarize_gap,
};
use crate::{Instance, KIND_EFFECT, KIND_LAYER, NO_CLIP};

fn layer_inst() -> Instance {
    let mut inst: Instance = bytemuck::Zeroable::zeroed();
    inst.params[1] = KIND_LAYER;
    inst
}

fn effect_inst(rect: [f32; 4]) -> Instance {
    let mut inst: Instance = bytemuck::Zeroable::zeroed();
    inst.rect = rect;
    inst.clip = NO_CLIP;
    inst.params[0] = 1.0;
    inst.params[1] = KIND_EFFECT;
    inst
}

#[test]
fn non_finite_composite_layer_bounds_act_as_barrier() {
    let stream = [layer_inst()];
    let non_finite_bounds: [[f32; 4]; 9] = [
        [f32::NAN, 0.0, 100.0, 100.0],
        [0.0, f32::NAN, 100.0, 100.0],
        [0.0, 0.0, f32::NAN, 100.0],
        [0.0, 0.0, 100.0, f32::NAN],
        [f32::NEG_INFINITY, 0.0, 100.0, 100.0],
        [0.0, 0.0, f32::INFINITY, 100.0],
        [f32::NEG_INFINITY, 0.0, f32::INFINITY, 100.0],
        [f32::INFINITY, 0.0, f32::INFINITY, 100.0],
        [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY],
    ];

    for bounds in non_finite_bounds {
        let layer_at = |idx: u32| {
            (idx == 0).then_some(LayerStep::Composite { end: 0, bounds })
        };
        let gap = summarize_gap(0, 1, &stream, &[], &layer_at);
        assert!(gap.barrier, "expected barrier=true for bounds={bounds:?}, got {gap:?}");
        assert!(gap.bounds.is_none(), "expected bounds=None for bounds={bounds:?}, got {gap:?}");
        assert!(
            gap_touches_region(gap, [500.0, 500.0, 600.0, 600.0], &stream, &layer_at),
            "expected gap_touches_region=true for bounds={bounds:?}"
        );
        // Synthetic non-barrier summary that enters `scan_gap_range` must still fail closed.
        let synthetic = GapSummary {
            start: 0,
            end: 1,
            barrier: false,
            bounds: Some([0.0, 0.0, 100.0, 100.0]),
        };
        assert!(
            gap_touches_region(synthetic, [10.0, 10.0, 20.0, 20.0], &stream, &layer_at),
            "expected scan_gap_range=true for bounds={bounds:?}"
        );
    }

    // Disjoint effect backdrop slots must not coalesce across a non-finite composite layer.
    let s0 = effect_inst([10.0, 10.0, 40.0, 40.0]);
    let s1 = effect_inst([200.0, 10.0, 40.0, 40.0]);
    let instances = [s0, layer_inst(), s1];
    let inputs = [
        EffectBackdropInput { at: 0, target: None, region_px: [10.0, 10.0, 50.0, 50.0], coalesce: true },
        EffectBackdropInput { at: 2, target: None, region_px: [200.0, 10.0, 240.0, 50.0], coalesce: true },
    ];
    for bounds in non_finite_bounds {
        let groups = plan_effect_backdrop_batches(&inputs, &instances, &[], |idx| {
            (idx == 1).then_some(LayerStep::Composite { end: 1, bounds })
        });
        assert_eq!(
            groups,
            vec![vec![0], vec![1]],
            "expected non-finite composite bounds={bounds:?} to prevent coalescing"
        );
    }

    // Finite non-empty and finite empty composite layers preserve existing behavior.
    let finite_non_empty = |idx: u32| {
        (idx == 0).then_some(LayerStep::Composite { end: 0, bounds: [10.0, 20.0, 40.0, 50.0] })
    };
    let gap = summarize_gap(0, 1, &stream, &[], &finite_non_empty);
    assert!(!gap.barrier);
    assert_eq!(gap.bounds, Some([10.0, 20.0, 40.0, 50.0]));
    assert!(!gap_touches_region(gap, [500.0, 500.0, 600.0, 600.0], &stream, &finite_non_empty));
    assert!(gap_touches_region(gap, [30.0, 40.0, 60.0, 70.0], &stream, &finite_non_empty));

    for empty_bounds in [[40.0, 20.0, 40.0, 50.0], [50.0, 20.0, 10.0, 50.0]] {
        let finite_empty = |idx: u32| {
            (idx == 0).then_some(LayerStep::Composite { end: 0, bounds: empty_bounds })
        };
        let gap = summarize_gap(0, 1, &stream, &[], &finite_empty);
        assert!(!gap.barrier);
        assert!(gap.bounds.is_none());
        assert!(!gap_touches_region(gap, [0.0, 0.0, 100.0, 100.0], &stream, &finite_empty));
    }

    assert_eq!(
        plan_effect_backdrop_batches(&inputs, &instances, &[], |idx| {
            (idx == 1).then_some(LayerStep::Composite { end: 1, bounds: [500.0, 500.0, 530.0, 530.0] })
        }),
        vec![vec![0, 1]],
    );
    assert_eq!(
        plan_effect_backdrop_batches(&inputs, &instances, &[], |idx| {
            (idx == 1).then_some(LayerStep::Composite { end: 1, bounds: [40.0, 20.0, 40.0, 50.0] })
        }),
        vec![vec![0, 1]],
    );
}

#[test]
fn level_scissor_saturates_large_regions_and_high_mip_levels() {
    assert_eq!(level_scissor([0.0, 0.0, 1e20, 1e20], [0.0, 0.0], [512, 512], 1), (0, 0, 256, 256));
    assert_eq!(
        level_scissor([0.0, 0.0, f32::INFINITY, f32::INFINITY], [0.0, 0.0], [512, 256], 0),
        (0, 0, 512, 256)
    );
    assert_eq!(
        level_scissor([0.0, 0.0, 100.0, 100.0], [0.0, 0.0], [u32::MAX, u32::MAX], 30),
        (0, 0, 3, 3)
    );
    for m in [31, 32, 63, usize::MAX] {
        assert_eq!(level_scissor([0.0, 0.0, 100.0, 100.0], [0.0, 0.0], [512, 512], m), (0, 0, 1, 1));
        assert_eq!(
            level_scissor([0.0, 0.0, 1e20, 1e20], [0.0, 0.0], [u32::MAX, u32::MAX], m),
            (0, 0, 1, 1)
        );
    }
}
