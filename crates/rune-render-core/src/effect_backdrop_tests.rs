use crate::effect_backdrop::{EffectBackdropInput, plan_effect_backdrop_batches};

fn input(at: u32) -> EffectBackdropInput {
    EffectBackdropInput {
        at,
        target: None,
        region_px: [0.0; 4],
        coalesce: true,
    }
}

#[test]
fn plan_effect_backdrop_batches_preserves_tie_order_past_insertion_threshold() {
    assert!(plan_effect_backdrop_batches(&[], &[], &[], |_| None).is_empty());
    assert_eq!(plan_effect_backdrop_batches(&[input(7)], &[], &[], |_| None), vec![vec![0]]);

    // 32 inputs (> INSERTION_THRESHOLD = 20 in rune_core::sort) exercise the heapsort path with
    // repeated keys to ensure equal-key ties retain their original input index order.
    let inputs: Vec<EffectBackdropInput> = (0..32u32).map(|i| input((31 - i) % 5)).collect();
    let mut expected: Vec<usize> = (0..inputs.len()).collect();
    expected.sort_by_key(|&i| inputs[i].at);
    let expected: Vec<Vec<usize>> = expected.into_iter().map(|i| vec![i]).collect();

    assert_eq!(plan_effect_backdrop_batches(&inputs, &[], &[], |_| None), expected);
}
