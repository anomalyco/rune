use super::{MAX_BACKDROP_BLURS, SIGMAS, SLOT, SLOTS, levels, target_capacity};

#[test]
fn levels_cover_the_range_continuously() {
    let top = SIGMAS.len() - 1;
    assert_eq!(levels(0.0, top), (1, 0.0));
    assert_eq!(levels(SIGMAS[top] * 4.0, top), (top, 1.0));
    let mut last = 0.0;
    for k in 1..400 {
        let sigma = k as f32 * 0.5;
        let (n, share) = levels(sigma, top);
        let (a, b) = (SIGMAS[n - 1], SIGMAS[n]);
        let got = (a * a + share * (b * b - a * a)).sqrt();
        assert!((got - sigma.clamp(SIGMAS[0], SIGMAS[top])).abs() < 1e-3, "sigma {sigma}: {got}");
        assert!(got >= last);
        last = got;
    }
}

#[test]
fn target_capacity_handles_large_buffer_limits_without_overflow_or_over_allocation() {
    let stride = SLOTS as u64 * SLOT;
    // Huge adapter limits (4 GiB+, u64::MAX) still grow only to the power-of-two needed for count.
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, 4 << 30), 16);
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, u64::MAX), 16);
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, MAX_BACKDROP_BLURS, u64::MAX), MAX_BACKDROP_BLURS);

    // Extreme counts cap cleanly to the u32 dynamic-offset range without arithmetic overflow.
    let cap = target_capacity(MAX_BACKDROP_BLURS, usize::MAX, u64::MAX);
    assert_eq!(cap, (u32::MAX as u64 / stride) as usize);
    let max_offset = ((cap - 1) * SLOTS + (SLOTS - 1)) as u64 * SLOT;
    assert!(max_offset <= u32::MAX as u64);
    assert!(cap as u64 * stride <= u32::MAX as u64);

    // Tiny buffer limits never shrink below current capacity.
    assert_eq!(target_capacity(MAX_BACKDROP_BLURS, 10, 4096), MAX_BACKDROP_BLURS);
}
