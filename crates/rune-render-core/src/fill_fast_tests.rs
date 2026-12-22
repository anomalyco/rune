//! Fast CPU-only unit tests for `FillPass` staging scratch pooling, 4× hysteresis shrink,
//! idle release, inline vs. spilled `PendingFillPages`, empty-page skipping, and `Instance`
//! packing layout (no GPU adapter required).

use rune_paint::atlas::Fill;

use super::*;

fn sample_fill(seed: u32) -> QueuedFill {
    QueuedFill {
        rect: [seed * 4 + 2, seed * 3 + 5, 10 + (seed % 7), 12 + (seed % 5)],
        fill: Fill {
            record: 100 + seed,
            hint: seed % 4,
            scale: 0.0625_f32 + (seed as f32) * 0.01_f32,
            radius: ((seed % 3) as f32) * 0.5_f32,
            pen: [-(seed as f32) * 0.25_f32, 8.5_f32 + (seed as f32) * 0.125_f32],
            coverage: seed % 3,
        },
    }
}

fn fill_batch(start: u32, count: usize) -> Vec<QueuedFill> {
    (0..count).map(|offset| sample_fill(start + offset as u32)).collect()
}

#[test]
fn empty_batches_stay_inline_and_never_allocate_scratch() {
    let mut scratch = Vec::new();
    let empty = pack_fill_instances(&mut scratch, &[]);
    assert!(empty.is_empty());
    assert!(!empty.spilled());
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 0);

    clear_and_shrink_fill_scratch(&mut scratch, 0);
    assert_eq!(scratch.capacity(), 0);

    let all_empty: Vec<(usize, Vec<QueuedFill>)> =
        (0..10_usize).map(|page| (page, Vec::new())).collect();
    let skipped = pack_fill_instances(&mut scratch, &all_empty);
    assert!(skipped.is_empty());
    assert!(!skipped.spilled());
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 0);
}

#[test]
fn page_ranges_stay_inline_through_eight_and_spill_past_eight() {
    assert_eq!(FILL_PAGE_INLINE, 8);
    assert_eq!(PendingFillPages::inline_capacity(), 8);

    for page_count in 1..=10_usize {
        let mut seed = 0_u32;
        let mut pages = Vec::with_capacity(page_count);
        let mut expected = Vec::with_capacity(page_count);
        let mut cursor = 0_u32;
        for idx in 0..page_count {
            let len = (idx % 3) + 1;
            let page_id = idx * 2;
            pages.push((page_id, fill_batch(seed, len)));
            let next = cursor + len as u32;
            expected.push((page_id, cursor..next));
            cursor = next;
            seed += len as u32;
        }

        let mut scratch = Vec::new();
        let out = pack_fill_instances(&mut scratch, &pages);
        assert_eq!(out.len(), page_count);
        assert_eq!(out.spilled(), page_count > FILL_PAGE_INLINE);
        assert_eq!(scratch.len(), cursor as usize);
        assert_eq!(out[0].0, expected[0].0);
        assert_eq!(out[0].1.clone(), expected[0].1);

        let borrowed: Vec<(usize, std::ops::Range<u32>)> =
            out.iter().map(|(page, range)| (*page, range.clone())).collect();
        assert_eq!(borrowed, expected);

        let owned: Vec<(usize, std::ops::Range<u32>)> = out.into_iter().collect();
        assert_eq!(owned, expected);
    }
}

#[test]
fn empty_pages_are_skipped_without_spilling_inline_storage() {
    let pages = [
        (0_usize, Vec::new()),
        (1, fill_batch(0, 2)),
        (2, fill_batch(2, 1)),
        (3, Vec::new()),
        (4, fill_batch(3, 3)),
        (5, fill_batch(6, 1)),
        (6, fill_batch(7, 2)),
        (7, fill_batch(9, 1)),
        (8, fill_batch(10, 4)),
        (9, Vec::new()),
        (10, fill_batch(14, 2)),
    ];
    let mut scratch = Vec::new();
    let out = pack_fill_instances(&mut scratch, &pages);
    assert_eq!(out.len(), FILL_PAGE_INLINE);
    assert!(!out.spilled());
    assert_eq!(scratch.len(), 16);

    let collected: Vec<(usize, std::ops::Range<u32>)> = out.into_iter().collect();
    assert_eq!(
        collected,
        [
            (1, 0..2),
            (2, 2..3),
            (4, 3..6),
            (5, 6..7),
            (6, 7..9),
            (7, 9..10),
            (8, 10..14),
            (10, 14..16),
        ],
    );
}

#[test]
fn scratch_reuses_pointer_and_capacity_across_steady_batches() {
    let mut scratch = Vec::new();
    let first = [(0_usize, fill_batch(0, 20)), (1, fill_batch(20, 28))];
    let ranges_first = pack_fill_instances(&mut scratch, &first);
    assert_eq!(ranges_first.len(), 2);
    assert_eq!(scratch.len(), 48);
    let ptr = scratch.as_ptr();
    let cap = scratch.capacity();
    assert!(cap >= 48);

    clear_and_shrink_fill_scratch(&mut scratch, 48);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(scratch.as_ptr(), ptr);

    let second = [(2_usize, fill_batch(100, 12)), (0, fill_batch(112, 20))];
    let ranges_second = pack_fill_instances(&mut scratch, &second);
    assert_eq!(ranges_second.into_iter().collect::<Vec<_>>(), [(2, 0..12), (0, 12..32)]);
    assert_eq!(scratch.len(), 32);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(scratch.as_ptr(), ptr);
    assert_eq!(bytemuck::bytes_of(&scratch[0]), bytemuck::bytes_of(&instance(&sample_fill(100))));
    assert_eq!(bytemuck::bytes_of(&scratch[31]), bytemuck::bytes_of(&instance(&sample_fill(131))));

    // Packing directly without a prior clear still resets stale items from `0`.
    let third = [(0_usize, fill_batch(200, 5))];
    let ranges_third = pack_fill_instances(&mut scratch, &third);
    assert_eq!(ranges_third.into_iter().collect::<Vec<_>>(), [(0, 0..5)]);
    assert_eq!(scratch.len(), 5);
    assert_eq!(scratch.capacity(), cap);
    assert_eq!(scratch.as_ptr(), ptr);
}

#[test]
fn hysteresis_shrinks_at_exact_4x_and_release_frees_to_zero() {
    let below_limit = FILL_INSTANCE_FLOOR * 4 - 1;
    let mut just_under = Vec::with_capacity(below_limit);
    clear_and_shrink_fill_scratch(&mut just_under, 16);
    assert_eq!(just_under.capacity(), below_limit);

    let mut exact = Vec::with_capacity(FILL_INSTANCE_FLOOR * 4);
    clear_and_shrink_fill_scratch(&mut exact, 16);
    assert_eq!(exact.capacity(), FILL_INSTANCE_FLOOR);

    // Burst 512 -> steady 16 shrinks to the 64-instance floor -> idle release drops to 0.
    let mut scratch = Vec::new();
    let burst = [(0_usize, fill_batch(0, 512))];
    let burst_ranges = pack_fill_instances(&mut scratch, &burst);
    assert_eq!(burst_ranges.into_iter().collect::<Vec<_>>(), [(0, 0..512)]);
    assert!(scratch.capacity() >= 512);
    clear_and_shrink_fill_scratch(&mut scratch, 512);
    assert!(scratch.is_empty());
    assert!(scratch.capacity() >= 512);

    let steady = [(0_usize, fill_batch(512, 16))];
    let steady_ranges = pack_fill_instances(&mut scratch, &steady);
    assert_eq!(steady_ranges.into_iter().collect::<Vec<_>>(), [(0, 0..16)]);
    clear_and_shrink_fill_scratch(&mut scratch, 16);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), FILL_INSTANCE_FLOOR);

    release_fill_scratch(&mut scratch);
    assert!(scratch.is_empty());
    assert_eq!(scratch.capacity(), 0);
    release_fill_scratch(&mut scratch);
    assert_eq!(scratch.capacity(), 0);

    // Empty batch after a burst also trims back to the 64-instance floor.
    let mut post_burst_empty = Vec::with_capacity(512);
    let none = pack_fill_instances(&mut post_burst_empty, &[]);
    assert!(none.is_empty());
    clear_and_shrink_fill_scratch(&mut post_burst_empty, 0);
    assert_eq!(post_burst_empty.capacity(), FILL_INSTANCE_FLOOR);

    // Above-floor target uses `used` directly (`101 * 4 = 404 > 400`, `100 * 4 = 400 <= 400`).
    let mut above_floor = Vec::with_capacity(400);
    clear_and_shrink_fill_scratch(&mut above_floor, 101);
    assert_eq!(above_floor.capacity(), 400);
    clear_and_shrink_fill_scratch(&mut above_floor, 100);
    assert_eq!(above_floor.capacity(), 100);

    // Overflow in `keep * 4` does not panic or shrink.
    let mut guard = Vec::with_capacity(128);
    clear_and_shrink_fill_scratch(&mut guard, usize::MAX);
    assert_eq!(guard.capacity(), 128);
}

#[test]
fn packed_instances_are_bit_exact_and_out_of_range_pages_filter_in_order() {
    assert_eq!(std::mem::size_of::<Instance>(), 128);
    let q0 = sample_fill(0);
    let q1 = sample_fill(17);
    let q2 = sample_fill(42);
    let q3 = sample_fill(99);
    let pages = [
        (0_usize, vec![q0, q1]),
        (3, vec![q2]),
        (1, Vec::new()),
        (5, vec![q3]),
        (2, vec![q1, q3, q0]),
    ];

    let mut scratch = Vec::new();
    let out = pack_fill_instances(&mut scratch, &pages);
    let flat = [q0, q1, q2, q3, q1, q3, q0];
    assert_eq!(scratch.len(), flat.len());
    for (packed, queued) in scratch.iter().zip(flat.iter()) {
        assert_eq!(bytemuck::bytes_of(packed), bytemuck::bytes_of(&instance(queued)));
    }

    let inst = scratch[1];
    assert_eq!(inst.rect.map(f32::to_bits), [69.0_f32, 55.0_f32, 15.0_f32, 16.0_f32].map(f32::to_bits));
    assert_eq!(
        inst.radii.map(f32::to_bits),
        [
            70.0_f32 - 4.25_f32,
            56.0_f32 + 10.625_f32,
            0.0625_f32 + 17.0_f32 * 0.01_f32,
            1.0_f32,
        ]
        .map(f32::to_bits),
    );
    assert_eq!(inst.fill.map(f32::to_bits), [1.0_f32; 4].map(f32::to_bits));
    assert_eq!(inst.border.map(f32::to_bits), [117.0_f32, 1.0_f32, 1.0_f32, 2.0_f32].map(f32::to_bits));
    assert_eq!(inst.params.map(f32::to_bits), [0.0_f32, KIND_GLYPH, 0.0_f32, -1.0_f32].map(f32::to_bits));
    assert_eq!(inst.uv.map(f32::to_bits), [0.0_f32; 4].map(f32::to_bits));
    assert_eq!(inst.clip.map(f32::to_bits), NO_CLIP.map(f32::to_bits));
    assert_eq!(inst.fade, [0_u32; 4]);

    let max_page = 2_usize;
    let kept: Vec<(usize, std::ops::Range<u32>)> =
        out.into_iter().filter(|(page, _)| *page <= max_page).collect();
    assert_eq!(kept, [(0, 0..2), (2, 4..7)]);
}
