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

#[test]
fn pyramid_target_size_shrinks_past_four_times_area_and_keeps_hysteresis() {
    use super::pyramid_target_size;
    let cap = [1472, 832];
    assert_eq!(pyramid_target_size(None, [128, 64], cap), [128, 64]);
    // Within 4× area: keep existing dimensions to avoid reallocation jitter.
    assert_eq!(pyramid_target_size(Some([192, 64]), [128, 64], cap), [192, 64]);
    assert_eq!(pyramid_target_size(Some([128, 128]), [128, 64], cap), [128, 128]);
    // Orientation shift within 4× area: grow monotonically up to cap.
    assert_eq!(pyramid_target_size(Some([128, 128]), [192, 64], cap), [192, 128]);
    // Full-window dropzone blur closed, leaving only a small button blur: shrink immediately.
    assert_eq!(pyramid_target_size(Some([1408, 768]), [64, 64], cap), [64, 64]);
    // Mild window shrink within 4× area clamps to the new cap.
    assert_eq!(pyramid_target_size(Some([1408, 768]), [960, 576], [1024, 640]), [1024, 640]);
    // Orientation flip whose union would overshoot 4× area switches directly to `need`.
    assert_eq!(pyramid_target_size(Some([64, 512]), [256, 64], cap), [256, 64]);
    // Degenerate zero `need` clamps to `STEP`.
    assert_eq!(pyramid_target_size(None, [0, 0], cap), [super::STEP, super::STEP]);
}

#[test]
fn backdrop_retention_releases_after_idle_frames_and_resets_on_use() {
    use crate::render::pass::{
        BACKDROP_IDLE_FRAMES, BackdropRetention, BackdropRetentionEffect, BackdropRetentionEvent,
    };
    let mut state = BackdropRetention::default();
    assert_eq!(state, BackdropRetention::Active);
    for frame in 1..BACKDROP_IDLE_FRAMES {
        assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Keep);
        assert_eq!(state, BackdropRetention::IdleCounting { idle_frames: frame });
    }
    // A single active frame resets the idle counter back to Active.
    assert_eq!(state.step(BackdropRetentionEvent::Used), BackdropRetentionEffect::Keep);
    assert_eq!(state, BackdropRetention::Active);
    // Reaching BACKDROP_IDLE_FRAMES consecutive unused frames emits Release.
    for _ in 1..BACKDROP_IDLE_FRAMES {
        assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Keep);
    }
    assert_eq!(state.step(BackdropRetentionEvent::Unused), BackdropRetentionEffect::Release);
    assert_eq!(state, BackdropRetention::Active);
}
