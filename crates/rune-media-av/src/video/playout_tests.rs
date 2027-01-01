use super::*;

fn ramp_pcm(len: usize, start: usize) -> Vec<f32> {
    (start..start + len).map(|i| i as f32).collect()
}

fn dc_pcm(frames: usize, channels: usize, level: f32) -> Vec<f32> {
    vec![level; frames * channels]
}

fn max_channel_step(samples: &[f32], channels: usize, prev_frame: &[f32]) -> f32 {
    let frames = samples.len() / channels;
    let mut prev = prev_frame.to_vec();
    let mut max_step = 0.0_f32;
    for f in 0..frames {
        let base = f * channels;
        for c in 0..channels {
            let cur = samples[base + c];
            let step = (cur - prev[c]).abs();
            if step > max_step {
                max_step = step;
            }
            prev[c] = cur;
        }
    }
    max_step
}

#[test]
fn pause_and_resume_preserves_exact_unheard_samples_with_zero_skip() {
    // 1000 Hz mono with 100 ms device buffer (100 frames) ahead of heard time.
    let rate = 1_000.0;
    let channels = 1;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);

    // Decode 1.5 s of unique sample indices in 50 ms chunks (simulating Media Foundation packets).
    for i in 0..30 {
        let pts = i as f64 * 0.05;
        feed.push_pcm(pts, ramp_pcm(50, i * 50), channels, rate, 0.0);
    }

    // Initial prefill writes 0.000..0.100 (100 ms buffered in WASAPI while heard_pos = 0.000).
    let mut out = vec![0.0; 100];
    assert_eq!(feed.fill(&mut playout, &mut out, channels, rate, 0.0, 0.0), None);
    assert!((feed.cursor.unwrap() - 0.1).abs() < 1e-9);

    // Steady playback advances to heard_pos = 0.400 while WASAPI stays 80 ms ahead (cursor = 0.480).
    for step in 0..38 {
        let mut block = vec![0.0; 10];
        let want = 0.100 + step as f64 * 0.010;
        let heard = (want - 0.080).max(0.0);
        assert!(feed.fill(&mut playout, &mut block, channels, rate, want, heard).is_some());
    }
    assert!((feed.cursor.unwrap() - 0.480).abs() < 1e-9);

    // User pauses while hearing 0.400 (and the displayed video frame may even sit slightly earlier
    // at 0.380). WASAPI Stop+Reset drops the unheard 0.400..0.480 in the OS ring, clearing cursor.
    feed.cursor = None;
    playout.reset_for_start();

    // Resume at 0.380 (100 ms prefill): every sample from 380..480 must still be retained!
    let mut resumed = vec![0.0; 100];
    assert_eq!(feed.fill(&mut playout, &mut resumed, channels, rate, 0.380, 0.380), None);
    assert!((feed.cursor.unwrap() - 0.480).abs() < 1e-9);

    // Past the 8-frame de-click fade-in, samples must match exact original indices (zero 60-80 ms
    // silence gap and zero skipped samples!).
    let ramp = ramp_frames(rate);
    assert!(resumed[0] > 0.0 && resumed[0] < 380.0, "first resumed sample should fade in from 0");
    for i in ramp..100 {
        let expected = (380 + i) as f32;
        assert!(
            (resumed[i] - expected).abs() < 1e-4,
            "sample {i}: got {}, expected {expected}",
            resumed[i]
        );
    }

    // A second immediate pause/resume at 0.410 also replays exact retained samples cleanly.
    feed.cursor = None;
    playout.reset_for_start();
    let mut resumed2 = vec![0.0; 50];
    feed.fill(&mut playout, &mut resumed2, channels, rate, 0.410, 0.410);
    for i in ramp..50 {
        let expected = (410 + i) as f32;
        assert!(
            (resumed2[i] - expected).abs() < 1e-4,
            "second resume sample {i}: got {}, expected {expected}",
            resumed2[i]
        );
    }
}

#[test]
fn declick_ramp_on_start_resume_and_set_gain_bounds_sample_steps() {
    let rate = 48_000.0;
    let channels = 2;
    let ramp_len = ramp_frames(rate);
    assert_eq!(ramp_len, 384, "8 ms at 48 kHz should be 384 frames");

    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);
    // Full-scale DC (+1.0 L, -1.0 R) makes any un-ramped discontinuity jump by 1.0 immediately.
    let mut dc = Vec::with_capacity(48_000 * channels);
    for _ in 0..48_000 {
        dc.push(1.0);
        dc.push(-1.0);
    }
    feed.push_pcm(0.0, dc, channels, rate, 0.0);

    // 1. Start from silence -> gain 1.0: max per-sample step is bounded by raised-cosine slope.
    let mut block1 = vec![0.0; 1_024 * channels];
    feed.fill(&mut playout, &mut block1, channels, rate, 0.0, 0.0);
    let max_step_start = max_channel_step(&block1, channels, &[0.0, 0.0]);
    assert!(
        max_step_start < 0.01,
        "start fade-in must have bounded step (< 0.01), got {max_step_start}"
    );
    assert!(block1[0].abs() < 0.001, "frame 0 must start near silence: {}", block1[0]);
    assert!((block1[ramp_len * channels] - 1.0).abs() < 1e-6);
    assert!((block1[ramp_len * channels + 1] - (-1.0)).abs() < 1e-6);

    // 2. Mid-playback set_gain(1.0 -> 0.25): smooth transition with bounded step (no zipper/click).
    let prev = [block1[1_023 * channels], block1[1_023 * channels + 1]];
    feed.set_gain(0.25);
    let mut block2 = vec![0.0; 1_024 * channels];
    let t1 = 1_024.0 / rate;
    feed.fill(&mut playout, &mut block2, channels, rate, t1, t1);
    let max_step_gain_down = max_channel_step(&block2, channels, &prev);
    assert!(
        max_step_gain_down < 0.01,
        "set_gain down must have bounded step (< 0.01), got {max_step_gain_down}"
    );
    assert!((block2[ramp_len * channels] - 0.25).abs() < 1e-6);

    // 3. Mid-ramp target reversal (0.25 -> 1.0 interrupted after 100 frames -> 0.0): no step jump!
    let prev2 = [block2[1_023 * channels], block2[1_023 * channels + 1]];
    feed.set_gain(1.0);
    let mut partial = vec![0.0; 100 * channels];
    let t2 = 2_048.0 / rate;
    feed.fill(&mut playout, &mut partial, channels, rate, t2, t2);
    let step_mid_a = max_channel_step(&partial, channels, &prev2);
    let prev3 = [partial[99 * channels], partial[99 * channels + 1]];

    feed.set_gain(0.0);
    let mut to_zero = vec![0.0; 1_024 * channels];
    let t3 = 2_148.0 / rate;
    feed.fill(&mut playout, &mut to_zero, channels, rate, t3, t3);
    let step_mid_b = max_channel_step(&to_zero, channels, &prev3);
    assert!(step_mid_a < 0.01 && step_mid_b < 0.01, "mid-ramp reversal clicked: {step_mid_a} / {step_mid_b}");
    assert_eq!(to_zero[1_023 * channels], 0.0);
    assert_eq!(to_zero[1_023 * channels + 1], 0.0);

    // 4. Pause & resume back to gain 0.8: resets to 0 and fades in smoothly again.
    feed.cursor = None;
    playout.reset_for_start();
    feed.set_gain(0.8);
    let mut resumed = vec![0.0; 1_024 * channels];
    feed.fill(&mut playout, &mut resumed, channels, rate, t2, t2);
    let step_resume = max_channel_step(&resumed, channels, &[0.0, 0.0]);
    assert!(step_resume < 0.01, "resume fade-in clicked: {step_resume}");
    assert!((resumed[ramp_len * channels] - 0.8).abs() < 1e-6);
}

#[test]
fn underrun_and_discontinuity_jump_fade_smoothly_without_cliffs() {
    let rate = 48_000.0;
    let channels = 1;
    let ramp_len = ramp_frames(rate);
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);

    // Push 1024 frames of +1.0 DC at t=0, then a chunk of -1.0 DC at t=1.0.
    feed.push_pcm(0.0, dc_pcm(1_024, channels, 1.0), channels, rate, 0.0);
    feed.push_pcm(1.0, dc_pcm(1_024, channels, -1.0), channels, rate, 0.0);

    // Render first 1024 frames (reaches steady +1.0).
    let mut b1 = vec![0.0; 1_024];
    feed.fill(&mut playout, &mut b1, channels, rate, 0.0, 0.0);
    assert!((b1[1_023] - 1.0).abs() < 1e-6);

    // Mid-stream jump past SLOP from +1.0 to -1.0 at t=1.0: crossfade prevents a 2.0 step cliff!
    let mut b2 = vec![0.0; 1_024];
    assert_eq!(feed.fill(&mut playout, &mut b2, channels, rate, 1.0, 1.0), None);
    let step_jump = max_channel_step(&b2, channels, &[b1[1_023]]);
    assert!(step_jump < 0.02, "discontinuity crossfade clicked: {step_jump}");
    assert!((b2[ramp_len] - (-1.0)).abs() < 1e-6);

    // Run off the end of buffered audio (underrun): fades smoothly from -1.0 to 0.0!
    let mut tail = vec![0.0; 1_024];
    let t_end = 1.0 + 1_024.0 / rate;
    feed.fill(&mut playout, &mut tail, channels, rate, t_end, t_end);
    let step_underrun = max_channel_step(&tail, channels, &[b2[1_023]]);
    assert!(step_underrun < 0.01, "underrun fade-out clicked: {step_underrun}");
    assert_eq!(tail[ramp_len], 0.0, "silence after fade-out must be exact zero");
}

#[test]
fn seek_flush_discards_stale_audio_and_bumps_flush_generation() {
    let rate = 1_000.0;
    let channels = 1;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);

    feed.push_pcm(0.0, dc_pcm(1_000, channels, 0.9), channels, rate, 0.0);
    let mut before = vec![0.0; 100];
    feed.fill(&mut playout, &mut before, channels, rate, 0.0, 0.0);
    assert_eq!(feed.flush_gen, 0);

    // Seek flushes the queue and resets cursor & playout so pre-seek audio can never replay.
    feed.flush();
    playout.reset_for_start();
    assert_eq!(feed.flush_gen, 1);
    assert_eq!(feed.samples, 0);
    assert!(feed.chunks.is_empty());
    assert_eq!(feed.cursor, None);

    // Filling before post-seek audio arrives outputs exact silence (zero pre-seek bleed).
    let mut gap = vec![99.0; 32];
    feed.fill(&mut playout, &mut gap, channels, rate, 10.0, 10.0);
    assert!(gap.iter().all(|&s| s == 0.0), "pre-seek audio leaked after flush");

    // Post-seek audio arrives at 10.0 and fades in cleanly from 0.0.
    feed.push_pcm(10.0, dc_pcm(200, channels, -0.5), channels, rate, 10.0);
    feed.cursor = None;
    let mut after = vec![0.0; 64];
    feed.fill(&mut playout, &mut after, channels, rate, 10.0, 10.0);
    assert!(after[0].abs() < 0.05, "post-seek frame 0 should fade in smoothly: {}", after[0]);
    let ramp = ramp_frames(rate);
    assert!((after[ramp] - (-0.5)).abs() < 1e-6);
}

#[test]
fn device_change_reopen_preserves_unplayed_samples_and_fades_in_smoothly() {
    let rate = 1_000.0;
    let channels = 1;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);
    let mut drift = Drift::default();

    for i in 0..20 {
        feed.push_pcm(i as f64 * 0.1, ramp_pcm(100, i * 100), channels, rate, 0.0);
    }

    // Old device buffered 0.500..0.600 while heard_pos was 0.500.
    let mut old_buf = vec![0.0; 100];
    assert_eq!(feed.fill(&mut playout, &mut old_buf, channels, rate, 0.500, 0.500), None);
    assert_eq!(drift.observe(Some(0.002), Some(Duration::from_millis(100))), None);

    // Mid-clip default-device switch invalidates old device (which loses its 100 ms OS buffer).
    // Worker resets cursor, drift, and playout, then opens the new device at heard_pos = 0.520.
    feed.cursor = None;
    drift.reset();
    playout.reset_for_start();

    let mut new_buf = vec![0.0; 100];
    assert_eq!(feed.fill(&mut playout, &mut new_buf, channels, rate, 0.520, 0.520), None);
    assert_eq!(drift.avg, 0.0);
    assert!(new_buf[0] > 0.0 && new_buf[0] < 520.0, "new device must fade in smoothly");
    let ramp = ramp_frames(rate);
    for i in ramp..100 {
        let expected = (520 + i) as f32;
        assert!(
            (new_buf[i] - expected).abs() < 1e-4,
            "new device sample {i}: got {}, expected {expected}",
            new_buf[i]
        );
    }
}

#[test]
fn retention_prunes_old_chunks_and_ahead_samples_ignores_retained_tail() {
    let rate = 1_000.0;
    let channels = 1;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);

    // Push 2.0 s of audio in 100 ms chunks.
    for i in 0..20 {
        feed.push_pcm(i as f64 * 0.1, dc_pcm(100, channels, 0.5), channels, rate, 0.0);
    }
    assert!(feed.is_full(channels, rate));

    // Advance playback to heard_pos = 1.000, want = 1.100 (100 ms buffer ahead of heard).
    let mut out = vec![0.0; 100];
    feed.fill(&mut playout, &mut out, channels, rate, 1.100, 1.000);

    // Chunks ending <= 1.000 - RETAIN_TAIL (0.700) must be evicted so memory stays bounded.
    let first_pts = feed.chunks.front().expect("retained chunks remain").pts;
    assert!(
        first_pts >= 0.600 - 1e-9 && first_pts <= 0.700 + 1e-9,
        "expected retained tail starting near 0.600..=0.700, got {first_pts}"
    );
    // Ahead of cursor (1.200..2.000 = 800 samples < AHEAD * 1000) is NOT full even though
    // total stored samples (including retained tail 0.700..1.200) is 1300!
    assert_eq!(feed.ahead_samples(channels, rate), 800);
    assert!(feed.samples > 1_000);
    assert!(!feed.is_full(channels, rate));
}

#[test]
fn sanitize_gain_clamps_and_rejects_non_finite_values() {
    assert_eq!(sanitize_gain(0.5), 0.5);
    assert_eq!(sanitize_gain(-2.0), 0.0);
    assert_eq!(sanitize_gain(3.0), 1.0);
    assert_eq!(sanitize_gain(f32::NAN), 0.0);
    assert_eq!(sanitize_gain(f32::INFINITY), 0.0);
    assert_eq!(sanitize_gain(f32::NEG_INFINITY), 0.0);
}

#[test]
fn heard_wait_uses_audio_clock_with_qpc_extrapolation_and_falls_back_when_invalid() {
    let latency = Duration::from_millis(10);
    let rate = 48_000.0;
    let padding = 3_840; // 80 ms -> buffered = 90 ms (with bias = 0).
    let written = 48_000; // 1.000 s written since Start().

    let stopped = heard_wait(latency, padding, rate, 0.015, written, None, None);
    assert!((stopped - 0.105).abs() < 1e-9, "{stopped}");

    let qpc_freq = 10_000_000i64;
    let qpc_100ns = 100_000_000u64;
    let qpc_now = 100_020_000i64;
    let reading = Some((905, 1_000, qpc_100ns));
    let wait = heard_wait(latency, padding, rate, 0.0, written, reading, Some((qpc_now, qpc_freq)));
    assert!((wait - 0.093).abs() < 1e-9, "{wait}");

    let qpc_freq_3m = 3_000_000i64;
    let qpc_now_3m = 30_006_000i64;
    let wait_3m =
        heard_wait(latency, padding, rate, 0.0, written, reading, Some((qpc_now_3m, qpc_freq_3m)));
    assert!((wait_3m - 0.093).abs() < 1e-9, "{wait_3m}");

    let neg = heard_wait(
        latency,
        padding,
        rate,
        0.0,
        written,
        Some((999, 1_000, qpc_100ns)),
        Some((qpc_now + 5_000_000, qpc_freq)),
    );
    assert!((neg - 0.090).abs() < 1e-9, "{neg}");

    let stuck = heard_wait(
        latency,
        padding,
        rate,
        0.0,
        written,
        Some((0, 1_000, qpc_100ns)),
        Some((qpc_now, qpc_freq)),
    );
    assert!((stuck - 0.090).abs() < 1e-9, "{stuck}");

    let clamped = heard_wait(latency, 0, rate, -0.5, 0, None, None);
    assert_eq!(clamped, 0.0);
}

#[test]
fn drift_smooths_before_nudging_and_learns_start_bias_during_settle_only() {
    let mut drift = Drift::default();
    for _ in 0..50 {
        assert_eq!(drift.observe(Some(0.002), Some(Duration::from_millis(200))), None);
    }
    assert_eq!(drift.observe(None, Some(Duration::from_millis(200))), None);
    assert_eq!(drift.avg, 0.0);

    let mut nudged = None;
    for _ in 0..20 {
        if let Some(n) = drift.observe(Some(-0.010), Some(Duration::from_millis(300))) {
            nudged = Some(n);
            break;
        }
    }
    let n = nudged.expect("expected drift to cross NUDGE");
    assert!(n < -NUDGE && n > -0.010, "{n}");
    assert!((drift.bias - (-n)).abs() < 1e-9, "bias should absorb -nudge: {}", drift.bias);
    assert_eq!(drift.avg, 0.0);

    let settled_bias = drift.bias;
    let mut later = None;
    for _ in 0..20 {
        if let Some(n) = drift.observe(Some(0.010), Some(Duration::from_secs(2))) {
            later = Some(n);
            break;
        }
    }
    assert!(later.is_some_and(|n| n > NUDGE));
    assert_eq!(drift.bias, settled_bias);
}

#[test]
fn heard_wait_and_drift_handle_zero_negative_and_nonfinite_rates_and_offsets() {
    let latency = Duration::from_millis(20);
    for rate in [0.0, -0.0, -48_000.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let w = heard_wait(
            latency,
            128,
            rate,
            0.01,
            512,
            Some((100, 48_000, 1_000)),
            Some((1_000, 10_000_000)),
        );
        assert!((w - 0.02).abs() < 1e-12, "rate={rate:?} w={w:?}");
    }
    for bias in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let w = heard_wait(latency, 0, 1_000.0, bias, 0, None, None);
        assert!((w - 0.02).abs() < 1e-12, "bias={bias:?} w={w:?}");
    }
    assert_eq!(heard_wait(latency, u32::MAX, f64::MIN_POSITIVE, 0.0, 0, None, None), 0.0);
    let tiny_rate = heard_wait(latency, 1, 1e-20, 0.0, 1, None, None);
    assert!(tiny_rate.is_finite() && tiny_rate <= MAX_HEARD_WAIT_SECS, "tiny_rate={tiny_rate:?}");
    assert_eq!(tiny_rate, MAX_HEARD_WAIT_SECS);
    assert!(Duration::try_from_secs_f64(tiny_rate).is_ok());
    let tiny_rate_clock = heard_wait(
        latency,
        1,
        1e-20,
        0.0,
        1,
        Some((0, 48_000, 1_000)),
        Some((1_000, 10_000_000)),
    );
    assert_eq!(tiny_rate_clock, MAX_HEARD_WAIT_SECS);
    assert!(Duration::try_from_secs_f64(tiny_rate_clock).is_ok());
    let slack_capped = heard_wait(
        Duration::from_secs(3_600),
        0,
        1_000.0,
        0.0,
        3_600_400,
        Some((0, 1_000, 1_000)),
        Some((1_000, 10_000_000)),
    );
    assert_eq!(slack_capped, MAX_HEARD_WAIT_SECS);
    let huge_latency = heard_wait(Duration::from_secs(100_000), 0, 48_000.0, 0.0, 0, None, None);
    assert_eq!(huge_latency, MAX_LATENCY_WAIT_SECS);
    assert!(Duration::try_from_secs_f64(huge_latency).is_ok());
    assert_eq!(heard_wait(Duration::MAX, 0, 0.0, 0.0, 0, None, None), MAX_LATENCY_WAIT_SECS);

    let mut drift = Drift::default();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        drift.avg = 0.002;
        assert_eq!(drift.observe(Some(bad), Some(Duration::from_millis(100))), None);
        assert_eq!(drift.avg, 0.0, "bad={bad:?}");
        assert_eq!(drift.bias, 0.0, "bad={bad:?}");
    }
}

#[test]
fn feed_playout_and_drift_guard_non_finite_timestamps_samples_and_bias() {
    let mut feed = Feed::new();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(feed.push_pcm(bad, vec![0.25, 0.5], 2, 1_000.0, 0.0), None);
    }
    assert_eq!(feed.push_pcm(0.0, vec![0.25, 0.5], 2, 1_000.0, f64::INFINITY), None);
    assert_eq!(feed.push_pcm(f64::MAX, vec![0.25, 0.5], 2, f64::MIN_POSITIVE, 0.0), None);
    assert_eq!(feed.samples, 0);

    assert!(
        feed.push_pcm(0.0, vec![f32::NAN, 0.25, f32::INFINITY, f32::NEG_INFINITY], 2, 1_000.0, f64::NAN)
            .is_some()
    );
    assert!(
        feed.push_pcm(0.002, vec![-0.5, f32::NAN], 2, 1_000.0, f64::NEG_INFINITY)
            .is_some()
    );
    assert_eq!(feed.chunks[0].samples, vec![0.0, 0.25, 0.0, 0.0]);
    assert_eq!(feed.chunks[1].samples, vec![-0.5, 0.0]);

    let mut playout = Playout::new(2, 1_000.0);
    let dirty = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5];
    let mut dst = [1.0f32; 4];
    playout.write_audio(&mut dst, &dirty, 0.0);
    assert_eq!(dst, [0.0; 4]);
    assert_eq!(playout.last_frame, [0.0; 2]);

    playout.write_audio(&mut dst, &dirty, 1.0);
    assert!(dst.iter().all(|v| v.is_finite()));
    assert!(playout.last_frame.iter().all(|v| v.is_finite()));

    playout.arm_discontinuity();
    playout.write_audio(&mut dst, &dirty, 1.0);
    assert!(dst.iter().all(|v| v.is_finite()));
    assert!(playout.last_frame.iter().all(|v| v.is_finite()));
    assert!(playout.xfade_from.iter().all(|v| v.is_finite()));

    let mut settle = [0.0f32; 16];
    playout.write_audio(&mut settle, &[0.5; 16], 1.0);
    let mut steady = [1.0f32; 2];
    playout.write_audio(&mut steady, &[f32::NAN, 0.5], 1.0);
    assert_eq!(steady, [0.0, 0.5]);

    feed.cursor = Some(0.5);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut out = vec![99.0f32; 9];
        assert_eq!(feed.fill(&mut playout, &mut out, 2, 1_000.0, bad, 0.5), None);
        assert_eq!(feed.cursor, Some(0.5));
        assert!(out[..8].iter().all(|v| v.is_finite()), "bad={bad:?} out={out:?}");
    }
    let mut tail = vec![99.0f32; 32];
    assert_eq!(feed.fill(&mut playout, &mut tail, 2, 1_000.0, f64::NAN, 0.5), None);
    assert_eq!(tail, vec![0.0; 32]);

    let mut zero_ch = vec![1.0f32; 4];
    assert_eq!(feed.fill(&mut playout, &mut zero_ch, 0, 1_000.0, f64::NAN, 0.0), None);
    assert_eq!(zero_ch, vec![0.0; 4]);

    let total_samples = feed.samples;
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        feed.cursor = Some(bad);
        assert_eq!(feed.ahead_samples(2, 1_000.0), total_samples);
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        feed.chunks.push_back(Chunk { pts: bad, samples: vec![0.1; 8] });
        feed.samples += 8;
    }
    feed.cursor = Some(0.0);
    assert_eq!(feed.ahead_samples(2, 1_000.0), total_samples);

    for bad_bias in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut drift = Drift { avg: 0.0, bias: bad_bias };
        let nudge = drift
            .observe(Some(0.1), Some(Duration::from_millis(100)))
            .expect("expected nudge");
        assert!(drift.bias.is_finite(), "bad_bias={bad_bias:?}");
        assert!((drift.bias - (-nudge)).abs() < 1e-12, "bad_bias={bad_bias:?} bias={}", drift.bias);
    }
}

#[test]
fn feed_plays_16khz_mono_64ms_packets_without_gaps_and_truncates_partial_stereo_frame() {
    let mut feed = Feed::new();
    let mut playout = Playout::new(1, 16_000.0);
    for i in 0..4usize {
        let pts = (i * 1024) as f64 / 16_000.0;
        let end = feed.push_pcm(pts, dc_pcm(1024, 1, 0.5), 1, 16_000.0, 0.0).expect("pushed");
        assert!((end - ((i + 1) * 1024) as f64 / 16_000.0).abs() < 1e-12);
    }
    let mut out = vec![0.0; 1024 * 4];
    assert_eq!(feed.fill(&mut playout, &mut out, 1, 16_000.0, 0.0, 0.0), None);
    // After the initial de-click fade-in, every packet boundary remains continuous at 0.5.
    assert!(out[512..].iter().all(|&s| (s - 0.5).abs() < 1e-5), "unexpected gap in 16 kHz mono output");

    let mut stereo = Feed::new();
    let end = stereo.push_pcm(0.0, vec![0.25, -0.25, 0.5, -0.5, 0.99], 2, 1_000.0, 0.0).expect("aligned");
    assert!((end - 0.002).abs() < 1e-12);
    assert_eq!(stereo.samples, 4);
    assert_eq!(stereo.chunks[0].samples, vec![0.25, -0.25, 0.5, -0.5]);
}

fn sine_pcm(frames: usize, channels: usize, sample_rate: f64, hz: f64, amp: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * channels);
    for f in 0..frames {
        let s = (2.0 * std::f64::consts::PI * hz * f as f64 / sample_rate).sin() as f32 * amp;
        for _ in 0..channels {
            out.push(s);
        }
    }
    out
}

fn measure_zero_crossing_hz(samples: &[f32], channels: usize, ch: usize, sample_rate: f64) -> f64 {
    let frames = samples.len() / channels;
    if frames < 2 {
        return 0.0;
    }
    let mut crossings = 0usize;
    let mut prev = samples[ch];
    for f in 1..frames {
        let cur = samples[f * channels + ch];
        if (prev < 0.0 && cur >= 0.0) || (prev >= 0.0 && cur < 0.0) {
            crossings += 1;
        }
        prev = cur;
    }
    (crossings as f64 * 0.5) * sample_rate / (frames - 1) as f64
}

#[test]
fn audible_rate_bounds_accept_normal_speeds_and_reject_extremes() {
    for ok in [MIN_AUDIBLE_RATE, 0.1, 0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 2.0, 3.0, MAX_AUDIBLE_RATE] {
        assert!(is_audible_rate(ok), "expected audible rate {ok}");
    }
    for bad in [
        0.0,
        -1.0,
        0.01,
        MIN_AUDIBLE_RATE * 0.5,
        MAX_AUDIBLE_RATE + 0.01,
        8.0,
        64.0,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(!is_audible_rate(bad), "expected muted rate {bad}");
    }
    assert!(is_unity_rate(1.0));
    assert!(is_unity_rate(1.0 + 1e-7));
    assert!(!is_unity_rate(1.01));
    assert!(!is_unity_rate(0.5));
}

#[test]
fn fill_at_rate_preserves_pitch_and_advances_cursor_by_speed() {
    let sr = 48_000.0;
    let channels = 1;
    let block_frames = 960; // 20 ms output block
    let blocks = 25; // 0.5 s wall-clock output
    for speed in [0.5_f64, 1.5, 2.0] {
        let mut feed = Feed::new();
        let mut playout = Playout::new(channels, sr);
        // Push 2.0 s of 440 Hz sine in 1024-frame packets (covers 0.5 s * 2.0x + grain lookahead).
        let total = 96_000usize;
        let src = sine_pcm(total, channels, sr, 440.0, 0.5);
        for (i, chunk) in src.chunks(1_024).enumerate() {
            let pts = (i * 1_024) as f64 / sr;
            feed.push_pcm(pts, chunk.to_vec(), channels, sr, 0.0).expect("pushed");
        }
        let mut rendered = Vec::with_capacity(block_frames * blocks);
        let mut block = vec![0.0_f32; block_frames];
        for b in 0..blocks {
            let want = (b * block_frames) as f64 * speed / sr;
            let off = feed.fill_at_rate(&mut playout, &mut block, channels, sr, want, want, speed);
            if b == 0 {
                assert_eq!(off, None, "speed={speed}");
            } else {
                let off = off.expect("continuous playout within SLOP");
                assert!(off.abs() < 1e-9, "speed={speed} b={b} off={off}");
            }
            rendered.extend_from_slice(&block);
        }
        let expected_cursor = (block_frames * blocks) as f64 * speed / sr;
        let cursor = feed.cursor.expect("cursor set");
        assert!((cursor - expected_cursor).abs() < 1e-9, "speed={speed} cursor={cursor}");

        // Skip initial 8 ms fade-in + first grain and verify pitch stays near 440 Hz.
        let steady = &rendered[2_400..];
        let rms = (steady.iter().map(|&s| s * s).sum::<f32>() / steady.len() as f32).sqrt();
        assert!(rms > 0.25, "speed={speed} output too quiet: rms={rms}");
        let hz = measure_zero_crossing_hz(steady, channels, 0, sr);
        assert!(
            (hz - 440.0).abs() < 25.0,
            "speed={speed} expected ~440 Hz pitch-preserved, got {hz:.1} Hz"
        );
    }
}

#[test]
fn fill_at_rate_preserves_dc_level_and_scales_slop_drift_and_read_ahead() {
    let sr = 1_000.0;
    let channels = 2;
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, sr);
    // 1.5 s of stereo DC (+0.6, -0.4): full at 1x (AHEAD = 1.0 s), not yet full at 2x (2.0 s).
    let mut pcm = Vec::with_capacity(1_500 * channels);
    for _ in 0..1_500 {
        pcm.push(0.6);
        pcm.push(-0.4);
    }
    feed.push_pcm(0.0, pcm, channels, sr, 0.0).expect("pushed");
    assert!(feed.is_full(channels, sr));
    assert!(playout.stretch.is_none(), "1x playout must not allocate time stretcher");

    let mut out = vec![0.0_f32; 100 * channels]; // 100 ms wall-clock = 200 ms media at 2x
    assert_eq!(feed.fill_at_rate(&mut playout, &mut out, channels, sr, 0.0, 0.0, 2.0), None);
    assert!(playout.stretch.is_some());
    assert!(!feed.is_full(channels, sr), "2x should keep 2.0 media seconds ahead");
    // After the 8-frame fade-in, periodic Hann COLA keeps both stereo channels flat.
    let ramp = ramp_frames(sr);
    for f in ramp..100 {
        assert!((out[f * 2] - 0.6).abs() < 1e-4, "f={f} L={}", out[f * 2]);
        assert!((out[f * 2 + 1] - (-0.4)).abs() < 1e-4, "f={f} R={}", out[f * 2 + 1]);
    }

    // Cursor is at 0.200 s. A 60 ms media offset at 2x is only 30 ms wall-clock (< SLOP = 40 ms).
    let off = feed
        .fill_at_rate(&mut playout, &mut out, channels, sr, 0.140, 0.140, 2.0)
        .expect("30 ms wall-clock offset stays within SLOP");
    assert!((off - 0.030).abs() < 1e-9, "off={off}");

    // Cursor is now 0.400 s. A 100 ms media offset at 2x is 50 ms wall-clock (> SLOP): jumps.
    assert_eq!(feed.fill_at_rate(&mut playout, &mut out, channels, sr, 0.500, 0.500, 2.0), None);
    assert!((feed.cursor.expect("cursor") - 0.700).abs() < 1e-9);

    // Switching back to 1.0x resets the stretcher and crossfades smoothly without a step click.
    let prev = [out[198], out[199]];
    let off_1x = feed
        .fill_at_rate(&mut playout, &mut out, channels, sr, 0.700, 0.700, 1.0)
        .expect("seamless 2x -> 1x");
    assert!(off_1x.abs() < 1e-9);
    assert!(!playout.is_stretched());
    assert!(max_channel_step(&out, channels, &prev) < 1e-3);
}

#[test]
fn fill_at_rate_stays_silent_before_gap_and_fades_out_at_eof_or_inaudible_rate() {
    let sr = 1_000.0;
    let mut feed = Feed::new();
    let mut playout = Playout::new(1, sr);
    feed.push_pcm(0.100, dc_pcm(100, 1, 0.5), 1, sr, 0.0).expect("pushed");

    // At 2x, 0.000..0.100 media seconds takes 50 output frames of silence, then audio begins.
    let mut out = vec![0.0_f32; 200];
    assert_eq!(feed.fill_at_rate(&mut playout, &mut out, 1, sr, 0.0, 0.0, 2.0), None);
    assert!(out[..50].iter().all(|&s| s == 0.0), "expected silence before chunk start");
    assert!(out[60..90].iter().all(|&s| s > 0.2), "expected audible stretched PCM");
    assert!(out[160..].iter().all(|&s| s == 0.0), "expected clean silence after EOF fade-out");

    // Inaudible rate (e.g. 16x or NaN) outputs silence and returns None.
    let mut muted = vec![1.0_f32; 32];
    assert_eq!(feed.fill_at_rate(&mut playout, &mut muted, 1, sr, 0.1, 0.1, 16.0), None);
    assert!(muted.iter().all(|&s| s == 0.0));
    assert_eq!(feed.fill_at_rate(&mut playout, &mut muted, 1, sr, 0.1, 0.1, f64::NAN), None);
    assert!(muted.iter().all(|&s| s == 0.0));
}

#[test]
fn loop_seam_with_aac_overrun_drops_overlapped_priming_and_plays_continuously() {
    let sr = 48_000.0;
    let packet = 1024usize;
    let packet_secs = packet as f64 / sr;
    let pass1_prev_pts = 140.0 * packet_secs; // 2.986667..3.008
    let pass1_last_pts = 141.0 * packet_secs; // 3.008..3.029333
    let epoch = 3.0;

    let mut feed = Feed::new();
    let mut playout = Playout::new(1, sr);
    feed.push_pcm(pass1_prev_pts, dc_pcm(packet, 1, 0.25), 1, sr, 0.0).expect("pass1 prev");
    let pass1_end =
        feed.push_pcm(pass1_last_pts, dc_pcm(packet, 1, 0.25), 1, sr, 0.0).expect("pass1 last");

    // Pass 2 starts at epoch = 3.0 while skip_before stays at pass1_end (3.029333 s).
    // Its first 1024-sample AAC priming packet ends at 3.021333 s and is dropped on push.
    assert_eq!(feed.push_pcm(epoch, dc_pcm(packet, 1, 0.0), 1, sr, pass1_end), None);
    // Its second packet (3.021333..3.042667 s) overlaps pass1_end for the first 384 frames.
    let mut pass2_first = vec![0.9_f32; 384];
    pass2_first.resize(packet, 0.75);
    let pass2_first_end = feed
        .push_pcm(epoch + packet_secs, pass2_first, 1, sr, pass1_end)
        .expect("pass2 straddling packet");
    feed.push_pcm(epoch + 2.0 * packet_secs, dc_pcm(packet, 1, 0.75), 1, sr, pass1_end)
        .expect("pass2 second");

    // Warm up through pass1_prev so the initial de-click fade-in completes before the seam.
    let mut warm = vec![0.0_f32; packet];
    assert_eq!(feed.fill(&mut playout, &mut warm, 1, sr, pass1_prev_pts, pass1_prev_pts), None);

    // Render across the 3.029333 s seam: 1024 frames from pass 1, then 640 frames from pass 2.
    let mut seam = vec![0.0_f32; packet + (packet - 384)];
    let off = feed
        .fill(&mut playout, &mut seam, 1, sr, pass1_last_pts, pass1_last_pts)
        .expect("continuous across seam");
    assert!(off.abs() < 1e-9, "off={off}");
    assert!(seam[..packet].iter().all(|&s| (s - 0.25).abs() < 1e-6));
    assert!(seam[packet..].iter().all(|&s| (s - 0.75).abs() < 1e-6));

    // Next write stays locked to the clock with zero drift.
    let mut after = vec![0.0_f32; packet];
    let off_after = feed
        .fill(&mut playout, &mut after, 1, sr, pass2_first_end, pass2_first_end)
        .expect("continuous after seam");
    assert!(off_after.abs() < 1e-9, "off_after={off_after}");
    assert!(after.iter().all(|&s| (s - 0.75).abs() < 1e-6));

    // Pruning past pass1_end drops both pass 1 chunks and keeps both pass 2 chunks.
    feed.discard_before(3.03, 1, sr);
    assert_eq!(feed.chunks.len(), 2);

    // Non-1x playout (read_window) also crosses the overlapping seam without dropping to silence.
    let mut fast_feed = Feed::new();
    let mut fast_playout = Playout::new(1, sr);
    fast_feed.push_pcm(pass1_prev_pts, dc_pcm(packet, 1, 0.5), 1, sr, 0.0).expect("p1 prev");
    let end = fast_feed.push_pcm(pass1_last_pts, dc_pcm(packet, 1, 0.5), 1, sr, 0.0).expect("p1 last");
    assert_eq!(fast_feed.push_pcm(epoch, dc_pcm(packet, 1, 0.0), 1, sr, end), None);
    for i in 1..=6 {
        fast_feed
            .push_pcm(epoch + i as f64 * packet_secs, dc_pcm(packet, 1, 0.5), 1, sr, end)
            .expect("p2 chunk");
    }
    let mut fast_out = vec![0.0_f32; 2_048];
    assert_eq!(
        fast_feed.fill_at_rate(&mut fast_playout, &mut fast_out, 1, sr, pass1_prev_pts, pass1_prev_pts, 2.0),
        None
    );
    let ramp = ramp_frames(sr);
    assert!(fast_out[ramp..].iter().all(|&s| (s - 0.5).abs() < 1e-3));
}

#[test]
fn writable_frames_holds_back_silence_above_low_water_until_audio_arrives() {
    let sr = 48_000.0;
    let mut feed = Feed::new();
    let mut playout = Playout::new(1, sr);
    let low_water = (sr * LOW_WATER_SECS).round() as u32; // 1920 frames (40 ms)

    // Before the first write (cursor == None), return full `free`.
    assert_eq!(feed.writable_frames(1, sr, 1.0, 4_320, 480), 480);

    // Push 2.990..3.008 s (864 frames) and drain 2.990..3.005 s (720 frames), leaving 144 frames.
    feed.push_pcm(2.990, dc_pcm(864, 1, 0.5), 1, sr, 0.0).expect("tail");
    let mut warm = vec![0.0_f32; 720];
    assert_eq!(feed.fill(&mut playout, &mut warm, 1, sr, 2.990, 2.900), None);

    // With 90 ms of padding, write only the remaining 144 real frames instead of 480 with silence.
    assert_eq!(feed.writable_frames(1, sr, 1.0, 4_320, 480), 144);
    let mut tail = vec![0.0_f32; 144];
    assert!(feed.fill(&mut playout, &mut tail, 1, sr, 3.005, 2.915).is_some());
    assert!(tail.iter().all(|&s| (s - 0.5).abs() < 1e-5));

    // Queue is now dry at 3.008 s: defer silence while padding stays >= low_water (40 ms).
    assert_eq!(feed.writable_frames(1, sr, 1.0, 3_840, 960), 0);
    assert_eq!(feed.writable_frames(1, sr, 1.0, low_water, 2_880), 0);
    assert_eq!(feed.writable_frames(1, sr, 2.0, 3_840, 960), 0);

    // Once padding dips below low_water, write only enough silence to refill to low_water.
    assert_eq!(feed.writable_frames(1, sr, 1.0, low_water - 240, 3_120), 240);
    // Tiny buffers smaller than low_water still clamp cleanly to `free`.
    assert_eq!(feed.writable_frames(1, sr, 1.0, 480, 480), 480);

    // When the next loop's audio arrives before padding hits low_water, playout stays continuous
    // with zero silence and no fade-in ramp.
    feed.push_pcm(3.008, dc_pcm(2_400, 1, 0.5), 1, sr, 3.008).expect("next loop");
    assert_eq!(feed.writable_frames(1, sr, 1.0, 2_400, 2_400), 2_400);
    let mut next = vec![0.0_f32; 480];
    let off = feed.fill(&mut playout, &mut next, 1, sr, 3.008, 2.958).expect("in sync");
    assert!(off.abs() < 1e-9);
    assert!(next.iter().all(|&s| (s - 0.5).abs() < 1e-5));

    // An internal gap before a later buffered chunk is not stalled.
    feed.cursor = Some(3.058);
    feed.push_pcm(3.100, dc_pcm(480, 1, 0.5), 1, sr, 0.0).expect("after gap");
    assert_eq!(feed.writable_frames(1, sr, 1.0, 4_320, 480), 480);
    assert_eq!(feed.writable_frames(1, sr, 1.5, 4_320, 480), 480);
}

#[test]
fn discard_staged_removes_only_next_loop_tail_and_keeps_current_pass() {
    let sr = 1_000.0;
    let mut feed = Feed::new();
    let p1_end = feed.push_pcm(2.908, dc_pcm(100, 2, 0.25), 2, sr, 0.0).expect("p1");
    feed.push_pcm(3.000, dc_pcm(100, 2, 0.75), 2, sr, p1_end).expect("p2 a");
    feed.push_pcm(3.100, dc_pcm(100, 2, 0.75), 2, sr, p1_end).expect("p2 b");
    assert_eq!(feed.chunks.len(), 3);
    assert_eq!(feed.samples, 600);

    feed.discard_staged(Some(p1_end), 3.000, 2, sr);
    assert_eq!(feed.chunks.len(), 1);
    assert_eq!(feed.samples, 200);
    assert!((feed.chunks[0].pts - 2.908).abs() < 1e-9);
}