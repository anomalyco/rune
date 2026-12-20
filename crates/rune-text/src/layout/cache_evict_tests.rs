//! Unit tests for the `O(N)` radix-narrowing SLRU cutoff helper in `cache_evict`.

use super::{Cutoff, compute_cutoff};

fn reference_cutoff(items: &[(u32, usize)], budget: usize) -> (Cutoff, usize, Option<usize>) {
    if budget == 0 {
        return (Cutoff { age: 0, room: 0 }, 0, items.is_empty().then_some(0));
    }
    let mut sorted = items.to_vec();
    sorted.sort_unstable_by_key(|&(age, _)| age);
    let (mut younger, mut kept, mut cutoff) = (0usize, 0usize, u32::MAX);
    for (i, &(age, cost)) in sorted.iter().enumerate() {
        if i > 0 && sorted[i - 1].0 != age {
            younger = kept;
        }
        kept = kept.saturating_add(cost);
        if kept > budget {
            cutoff = age;
            break;
        }
    }
    if cutoff == u32::MAX {
        return (Cutoff { age: u32::MAX, room: 0 }, kept, Some(kept));
    }
    (Cutoff { age: cutoff, room: budget.saturating_sub(younger) }, younger, None)
}

fn unpack(
    (cutoff, younger, all_fit): (Cutoff, usize, Option<usize>),
) -> (u32, usize, usize, Option<usize>) {
    (cutoff.age, cutoff.room, younger, all_fit)
}

#[test]
fn compute_cutoff_matches_sorted_reference_across_edges() {
    let cases: &[(&str, &[(u32, usize)], usize)] = &[
        ("empty budget 0", &[], 0),
        ("empty budget 10", &[], 10),
        ("empty budget max", &[], usize::MAX),
        ("nonempty zero-cost budget 0", &[(0, 0)], 0),
        ("nonempty budget 0", &[(5, 10)], 0),
        ("all fit exact", &[(3, 4), (1, 6)], 10),
        ("all fit slack", &[(3, 4), (1, 6)], 25),
        ("single age tie", &[(7, 4), (7, 4), (7, 4)], 10),
        ("zero cost middle", &[(1, 10), (2, 0), (3, 1)], 10),
        ("straddle 256 exact", &[(256, 30), (250, 10), (260, 40), (255, 20)], 30),
        ("straddle 256 split", &[(256, 30), (250, 10), (260, 40), (255, 20)], 29),
        ("span 255", &[(255, 10), (0, 5)], 5),
        ("span 256 boundary", &[(256, 10), (0, 5), (255, 7)], 12),
        ("span 256 first bucket", &[(256, 10), (0, 5), (255, 7)], 5),
        ("span 100k", &[(100_000, 9), (50_000, 6), (0, 4), (50_000, 5)], 14),
        ("span u32 max minus 1", &[(u32::MAX - 1, 100), (0, 10), (500, 20)], 25),
        ("span 0 to u32 max overflow", &[(0, 10), (u32::MAX, 100)], 50),
        ("u32 max all fit", &[(u32::MAX, 10), (1, 5)], 20),
        ("u32 max single overflow", &[(u32::MAX, 100)], 50),
        ("u32 max mixed overflow", &[(1, 10), (u32::MAX, 100)], 50),
        ("u32 max present before cutoff", &[(u32::MAX, 40), (1, 60)], 50),
        ("usize max budget all fit", &[(1, usize::MAX - 1), (2, 100)], usize::MAX),
        ("usize max saturating tie", &[(1, usize::MAX - 1), (2, 100)], usize::MAX - 1),
        ("usize max saturating split", &[(1, usize::MAX - 1), (2, 100)], usize::MAX - 2),
        ("usize max bucket sat lo", &[(0, 10), (256, usize::MAX - 5), (257, 20), (512, 1)], 10),
        (
            "usize max bucket sat hi",
            &[(0, 10), (256, usize::MAX - 5), (257, 20), (512, 1)],
            usize::MAX - 1,
        ),
    ];
    for &(name, items, budget) in cases {
        assert_eq!(
            unpack(compute_cutoff(items, budget)),
            unpack(reference_cutoff(items, budget)),
            "case={name}",
        );
    }

    // Multiple `u32::MAX` entries overflowing `budget` return the deterministic saturated total
    // rather than an order-dependent early-break partial sum from the old unstable sort.
    let dup_max = [(u32::MAX, 40), (u32::MAX, 40), (u32::MAX, 40)];
    assert_eq!(unpack(compute_cutoff(&dup_max, 50)), (u32::MAX, 0, 120, Some(120)));

    // Deterministic sweep across narrow, straddling, boundary-clustered, and full-u32 spans.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for step in 0u32..256 {
        let len = (next() % 32) as usize;
        let items: Vec<(u32, usize)> = (0..len)
            .map(|_| {
                let age = match step % 4 {
                    0 => (next() % 4) as u32,
                    1 => 240 + (next() % 40) as u32,
                    2 => ((next() % 4) * 256 + (next() % 4)) as u32,
                    _ => (next() as u32) % u32::MAX,
                };
                let cost = (next() % 128) as usize;
                (age, cost)
            })
            .collect();
        let budget = if step % 9 == 0 { 0 } else { (next() % 2048) as usize };
        assert_eq!(
            unpack(compute_cutoff(&items, budget)),
            unpack(reference_cutoff(&items, budget)),
            "step={step}",
        );
    }
}
