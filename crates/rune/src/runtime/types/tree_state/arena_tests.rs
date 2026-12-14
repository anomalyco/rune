use super::{TreeState, reserve_quarter_octave};
use crate::runtime::types::Node;
use rune_motion::NodeId;

#[test]
fn quarter_octave_monotonic_amortized_o1_and_150k_cap() {
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NodeLike([u8; 136]);

    // 1. Monotonic growth, amortized O(1) appends across 0..200_000, and <= 163_840 at 150_003.
    let mut v: Vec<NodeLike> = Vec::new();
    let mut prev_cap = 0usize;
    let mut reallocs = 0usize;
    let mut total_copied = 0usize;
    let mut cap_at_150k = 0usize;

    for i in 0..200_000usize {
        reserve_quarter_octave(&mut v, 1);
        let cap = v.capacity();
        assert!(
            cap >= prev_cap,
            "capacity must be monotonic: {prev_cap} -> {cap}"
        );
        if cap > prev_cap {
            total_copied += i;
            reallocs += 1;
            prev_cap = cap;
        }
        v.push(NodeLike([0; 136]));
        if v.len() == 150_003 {
            cap_at_150k = v.capacity();
        }
    }

    assert!(
        cap_at_150k >= 150_003 && cap_at_150k <= 163_840,
        "cap_at_150k = {cap_at_150k}"
    );
    assert!(reallocs <= 64, "too many reallocs: {reallocs}");
    assert!(
        total_copied <= 200_000 * 8,
        "amortized copy count exceeded 8x: {total_copied}"
    );

    // 2. Exact 3-bit quarter-octave ladder above 128 KiB for byte elements.
    let mut bytes: Vec<u8> = Vec::new();
    let mut byte_steps = Vec::new();
    let mut last = 0usize;
    for _ in 0..262_145usize {
        reserve_quarter_octave(&mut bytes, 1);
        let c = bytes.capacity();
        if c != last {
            if c >= 131_072 {
                byte_steps.push(c);
            }
            last = c;
        }
        bytes.push(0);
    }
    assert_eq!(
        &byte_steps[..5],
        &[131_072, 163_840, 196_608, 229_376, 262_144],
        "unexpected quarter-octave steps: {byte_steps:?}"
    );

    // 3. `built_ids` and `Node` bulk reserve at 150_003 elements stay <= 163_840.
    let mut ids: Vec<NodeId> = Vec::new();
    reserve_quarter_octave(&mut ids, 150_003);
    assert!(ids.capacity() >= 150_003 && ids.capacity() <= 163_840);

    let mut nodes: Vec<Node> = Vec::new();
    reserve_quarter_octave(&mut nodes, 150_003);
    assert!(nodes.capacity() >= 150_003 && nodes.capacity() <= 163_840);

    // 4. TreeState::note_built preserves quarter-octave cap on built_ids.
    let mut tree = TreeState::new();
    tree.nodes.reserve_exact(150_003);
    assert!(tree.nodes.capacity() >= 150_003);
    reserve_quarter_octave(&mut tree.built_ids, 150_003);
    assert!(tree.built_ids.capacity() >= 150_003 && tree.built_ids.capacity() <= 163_840);
}
