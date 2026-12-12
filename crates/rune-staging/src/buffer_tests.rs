//! Unit tests for `GrowBuffer` `1.5×` geometric growth above `512 KiB` while preserving
//! power-of-two growth below `512 KiB`.

use super::*;

#[test]
fn next_growth_capacity_preserves_pow2_below_512k_and_uses_1_5x_above() {
    let stride = 128usize;

    // Below 512 KiB: strict power-of-two doubling.
    assert_eq!(next_growth_capacity(64, 65, stride), 128);
    assert_eq!(next_growth_capacity(256, 257, stride), 512);
    assert_eq!(next_growth_capacity(512, 1_000, stride), 1_024);
    assert_eq!(next_growth_capacity(2_048, 2_049, stride), 4_096);

    // Cold jumps from below 512 KiB up to 1 MiB preserve existing power-of-two targets.
    assert_eq!(next_growth_capacity(256, 6_000, stride), 8_192);
    assert_eq!(next_growth_capacity(256, 8_192, stride), 8_192);

    // At/above 512 KiB: 1.5x geometric steps rounded to clean 256-item (32 KiB) multiples.
    assert_eq!(next_growth_capacity(4_096, 4_097, stride), 6_144);
    assert_eq!(next_growth_capacity(6_144, 6_145, stride), 9_216);
    assert_eq!(next_growth_capacity(9_216, 9_217, stride), 13_824);

    // Crossing 1 MiB (8,192 -> 8,193 / 8,200) steps to 1.5 MiB (12,288) instead of 2 MiB (16,384).
    assert_eq!(next_growth_capacity(8_192, 8_193, stride), 12_288);
    assert_eq!(next_growth_capacity(8_192, 8_200, stride), 12_288);
    assert_eq!(next_growth_capacity(12_288, 12_289, stride), 18_432);

    // Cold jump from initial 256 slots directly to 8,200 also lands at 1.5 MiB (12,288),
    // while 16,000 lands cleanly at 16,384 (2 MiB).
    assert_eq!(next_growth_capacity(256, 8_200, stride), 12_288);
    assert_eq!(next_growth_capacity(256, 16_000, stride), 16_384);

    // Clean 256-item / 32 KiB multiples hold across non-128-byte strides as well.
    for other_stride in [16usize, 32, 48, 64, 256] {
        let cur = (GROW_GEOMETRIC_THRESHOLD_BYTES as usize / other_stride).max(256);
        let count = cur + 1;
        let next = next_growth_capacity(cur, count, other_stride);
        assert!(next >= count, "stride={other_stride}: next {next} < count {count}");
        assert_eq!(next % GROW_MIN_ITEM_QUANTUM, 0, "stride={other_stride}: {next} not 256-aligned");
        assert!(
            next < count.next_power_of_two(),
            "stride={other_stride}: expected 1.5x {next} < pow2 {}",
            count.next_power_of_two(),
        );
    }

    // Overflow and degenerate inputs never wrap or panic.
    let huge = (usize::MAX >> 1) + 2;
    assert_eq!(next_growth_capacity(4, huge, 16), huge);
    assert_eq!(next_growth_capacity(4, 100, 0), 100);
    assert_eq!(next_growth_capacity(4, 0, 128), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn grow_buffer_steps_1_5x_above_512k_instead_of_doubling_to_2m() {
    let Some((device, _queue)) = crate::tests::gpu() else { return };
    let stride = 128usize;
    let min_bytes = 256 * stride as u64;

    // Stepping up from 512 KiB (4,096) -> 768 KiB (6,144) -> 1,152 KiB (9,216).
    let mut ramp = GrowBuffer::new(
        &device,
        "1.5x ramp test",
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        stride,
        256,
        0,
    );
    assert!(ramp.ensure(&device, 4_096));
    assert_eq!(ramp.capacity(), 4_096);
    assert_eq!(ramp.buffer().size(), 512 << 10);

    assert!(ramp.ensure(&device, 4_097));
    assert_eq!(ramp.capacity(), 6_144);
    assert_eq!(ramp.buffer().size(), 768 << 10);

    assert!(ramp.ensure(&device, 8_200));
    assert_eq!(ramp.capacity(), 9_216);
    assert_eq!(ramp.buffer().size(), 9_216 * 128);

    // Crossing 1 MiB (8,192) -> 8,193 allocates 1.5 MiB (12,288), saving 512 KiB vs 2 MiB,
    // does not thrash under shrink_if_oversized at active load, and shrinks cleanly when empty.
    let mut crossing = GrowBuffer::new(
        &device,
        "1.5x 1mib crossing test",
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        stride,
        256,
        0,
    );
    assert!(crossing.ensure(&device, 8_192));
    assert_eq!(crossing.capacity(), 8_192);
    assert!(crossing.ensure(&device, 8_193));
    assert_eq!(crossing.capacity(), 12_288);
    assert_eq!(crossing.buffer().size(), 12_288 * 128);
    assert!(!crossing.shrink_if_oversized(&device, 8_193 * 128, min_bytes));
    assert!(crossing.shrink_if_oversized(&device, 0, min_bytes));
    assert_eq!(crossing.capacity(), 256);
    assert_eq!(crossing.buffer().size(), min_bytes);
}