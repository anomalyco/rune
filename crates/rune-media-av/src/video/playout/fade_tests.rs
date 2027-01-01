use super::*;

fn sine_440_pcm(frames: usize, channels: usize, rate: f64) -> Vec<f32> {
    let mut pcm = Vec::with_capacity(frames * channels);
    for f in 0..frames {
        let s = (2.0 * std::f64::consts::PI * 440.0 * f as f64 / rate).sin() as f32;
        for _ in 0..channels {
            pcm.push(s);
        }
    }
    pcm
}

fn rms_window(samples: &[f32], channels: usize, start_frame: usize, len_frames: usize) -> f32 {
    let mut sum = 0.0_f64;
    let mut count = 0usize;
    for f in start_frame..start_frame + len_frames {
        for c in 0..channels {
            let v = f64::from(samples[f * channels + c]);
            sum += v * v;
            count += 1;
        }
    }
    if count == 0 { 0.0 } else { (sum / count as f64).sqrt() as f32 }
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
fn pause_pcm_fade_out_ramps_440hz_tone_smoothly_to_exact_silence_and_preserves_feed() {
    let rate = 48_000.0;
    let channels = 2;
    let ramp_len = ramp_frames(rate);
    let tail_len = fade_out_tail_frames(rate);
    let total_len = fade_out_total_frames(rate);
    assert_eq!(ramp_len, 384, "8 ms ramp at 48 kHz");
    assert_eq!(tail_len, 576, "12 ms trailing silence at 48 kHz");
    assert_eq!(total_len, 960, "20 ms total fade-out + tail at 48 kHz");

    let mut feed = Feed::new();
    feed.set_gain(0.1);
    feed.push_pcm(0.0, sine_440_pcm(48_000, channels, rate), channels, rate, 0.0);

    let mut playout = Playout::new(channels, rate);
    assert!(playout.is_silent(), "fresh playout starts silent");

    // Warm up 40 ms (1920 frames) so the 8 ms resume fade-in is fully settled at 0.1 gain.
    let mut warm = vec![0.0_f32; 1_920 * channels];
    feed.fill(&mut playout, &mut warm, channels, rate, 0.0, 0.0);
    assert!(!playout.is_silent());

    let cursor_before = feed.cursor;
    let samples_before = feed.samples;
    let chunks_before = feed.chunks.len();
    let steady_rms = rms_window(&warm, channels, 1_440, 480);
    assert!(steady_rms > 0.05, "expected audible steady tone, got rms={steady_rms}");

    let last_warm = [warm[1_919 * channels], warm[1_919 * channels + 1]];
    let mut fade = vec![0.0_f32; total_len * channels];
    let next = feed.fill_fade_out(&mut playout, &mut fade, channels, rate, cursor_before, 1.0);
    assert!(next.is_some());

    // Feed state is completely preserved (read-only) so resuming never loses unheard samples.
    assert_eq!(feed.cursor, cursor_before);
    assert_eq!(feed.samples, samples_before);
    assert_eq!(feed.chunks.len(), chunks_before);

    // 1 ms windows across the 8 ms fade decrease monotonically from near full level to near zero.
    let ms_frames = 48usize; // 1 ms at 48 kHz
    let levels: Vec<f32> = (0..8)
        .map(|ms| rms_window(&fade, channels, ms * ms_frames, ms_frames) / steady_rms)
        .collect();
    assert!(levels[0] > 0.85, "first ms should start near full tone: {levels:?}");
    assert!(
        levels[3] > 0.35 && levels[3] < 0.75,
        "mid-fade (~4 ms) should sit near half level: {levels:?}"
    );
    assert!(levels[7] < 0.15, "last ms of 8 ms fade should approach silence: {levels:?}");
    for win in levels.windows(2) {
        assert!(win[1] < win[0], "fade envelope must decrease across ms windows: {levels:?}");
    }

    // Per-sample step stays bounded by the 440 Hz tone slope + smooth raised-cosine envelope.
    let max_step = max_channel_step(&fade, channels, &last_warm);
    assert!(max_step < 0.01, "pause fade-out had click/discontinuity step {max_step}");

    // Trailing 12 ms after the 8 ms ramp is exact zero and marks playout silent.
    assert!(
        fade[ramp_len * channels..].iter().all(|&s| s == 0.0),
        "trailing silence after fade-out ramp must be exact zero"
    );
    assert!(playout.is_silent(), "playout should report silent after fade-out completes");
}

#[test]
fn multi_chunk_fade_out_matches_single_write_bit_for_bit() {
    let rate = 48_000.0;
    let channels = 2;
    let total = fade_out_total_frames(rate);

    let mut feed = Feed::new();
    feed.set_gain(0.5);
    feed.push_pcm(0.0, sine_440_pcm(4_800, channels, rate), channels, rate, 0.0);

    let mut playout_single = Playout::new(channels, rate);
    let mut warm = vec![0.0_f32; 1_000 * channels];
    feed.fill(&mut playout_single, &mut warm, channels, rate, 0.0, 0.0);
    let mut playout_chunked = playout_single.clone();
    let start_cursor = feed.cursor;

    let mut single = vec![0.0_f32; total * channels];
    feed.fill_fade_out(&mut playout_single, &mut single, channels, rate, start_cursor, 1.0);

    let mut chunked = Vec::with_capacity(total * channels);
    let mut cur = start_cursor;
    for chunk_frames in [200usize, 250, total - 450] {
        let mut buf = vec![0.0_f32; chunk_frames * channels];
        cur = feed.fill_fade_out(&mut playout_chunked, &mut buf, channels, rate, cur, 1.0);
        chunked.extend_from_slice(&buf);
    }

    assert_eq!(chunked, single, "multi-chunk fade-out must match a single write seamlessly");
    assert!(playout_chunked.is_silent());
}

#[test]
fn fade_out_on_empty_flushed_feed_and_mid_fade_in_reversal_avoids_clicks() {
    let rate = 48_000.0;
    let channels = 2;
    let ramp_len = ramp_frames(rate);
    let total = fade_out_total_frames(rate);

    // 1. Seek flush clears the queue before fade-out: decays last_frame smoothly to exact zero.
    let mut feed = Feed::new();
    let mut playout = Playout::new(channels, rate);
    let mut dc = Vec::with_capacity(2_000 * channels);
    for _ in 0..2_000 {
        dc.push(0.8);
        dc.push(-0.8);
    }
    feed.push_pcm(0.0, dc.clone(), channels, rate, 0.0);
    let mut warm = vec![0.0_f32; 1_000 * channels];
    feed.fill(&mut playout, &mut warm, channels, rate, 0.0, 0.0);
    let prev = [warm[999 * channels], warm[999 * channels + 1]];

    feed.flush();
    let mut seek_fade = vec![0.0_f32; total * channels];
    feed.fill_fade_out(&mut playout, &mut seek_fade, channels, rate, None, 1.0);
    let step = max_channel_step(&seek_fade, channels, &prev);
    assert!(step < 0.01, "flushed fade-out clicked with step {step}");
    assert!(seek_fade[ramp_len * channels..].iter().all(|&s| s == 0.0));
    assert!(playout.is_silent());

    // 2. Pause 2 ms into a resume fade-in: reverses smoothly without any step discontinuity.
    let mut feed2 = Feed::new();
    let mut playout2 = Playout::new(channels, rate);
    feed2.push_pcm(0.0, dc, channels, rate, 0.0);
    let mut partial_in = vec![0.0_f32; 96 * channels]; // 2 ms
    feed2.fill(&mut playout2, &mut partial_in, channels, rate, 0.0, 0.0);
    let prev2 = [partial_in[95 * channels], partial_in[95 * channels + 1]];
    assert!(prev2[0] > 0.05 && prev2[0] < 0.4, "expected mid-ramp level: {prev2:?}");

    let mut rev = vec![0.0_f32; total * channels];
    feed2.fill_fade_out(&mut playout2, &mut rev, channels, rate, feed2.cursor, 1.0);
    let rev_step = max_channel_step(&rev, channels, &prev2);
    assert!(rev_step < 0.01, "mid-ramp pause reversal clicked with step {rev_step}");
    assert!(rev[ramp_len * channels..].iter().all(|&s| s == 0.0));
    assert!(playout2.is_silent());
}

#[test]
fn fade_out_at_non_unity_playback_rate_ramps_smoothly_to_silence() {
    let rate = 48_000.0;
    let channels = 1;
    let ramp_len = ramp_frames(rate);
    let total = fade_out_total_frames(rate);

    let mut feed = Feed::new();
    feed.set_gain(0.5);
    feed.push_pcm(0.0, vec![1.0_f32; 48_000], channels, rate, 0.0);

    let mut playout = Playout::new(channels, rate);
    let mut warm = vec![0.0_f32; 2_400];
    feed.fill_at_rate(&mut playout, &mut warm, channels, rate, 0.0, 0.0, 1.5);
    let prev = [warm[2_399]];
    assert!((prev[0] - 0.5).abs() < 0.02, "expected steady stretched level: {}", prev[0]);

    let mut fade = vec![0.0_f32; total];
    feed.fill_fade_out(&mut playout, &mut fade, channels, rate, feed.cursor, 1.5);
    let step = max_channel_step(&fade, channels, &prev);
    assert!(step < 0.02, "stretched fade-out clicked with step {step}");
    assert!(fade[ramp_len..].iter().all(|&s| s == 0.0));
    assert!(playout.is_silent());
}

#[test]
fn already_silent_playout_reports_silent_for_zero_gain_and_settled_eof() {
    let rate = 48_000.0;
    let channels = 2;
    let mut feed = Feed::new();
    feed.set_gain(0.0);
    feed.push_pcm(0.0, sine_440_pcm(4_800, channels, rate), channels, rate, 0.0);

    let mut playout = Playout::new(channels, rate);
    let mut buf = vec![0.0_f32; 1_024 * channels];
    feed.fill(&mut playout, &mut buf, channels, rate, 0.0, 0.0);
    assert!(playout.is_silent(), "zero-gain playout should report silent");

    // Audible audio followed by > 8 ms of EOF silence also settles back to silent.
    let mut feed2 = Feed::new();
    feed2.set_gain(0.5);
    feed2.push_pcm(0.0, vec![0.5_f32; 512 * channels], channels, rate, 0.0);
    let mut playout2 = Playout::new(channels, rate);
    let mut buf2 = vec![0.0_f32; 1_536 * channels];
    feed2.fill(&mut playout2, &mut buf2, channels, rate, 0.0, 0.0);
    assert!(playout2.is_silent(), "settled EOF silence should report silent");
}

#[test]
fn target_padding_and_fade_out_deadline_bounds_leave_headroom_for_single_write() {
    let rate = 48_000.0;
    let ring = 4_800u32; // 100 ms ring buffer
    let target = target_padding_frames(rate, ring);
    assert_eq!(target, 1_920, "40 ms steady-state target at 48 kHz");
    assert_eq!(target_write_frames(rate, ring, 0), 1_920);
    assert_eq!(target_write_frames(rate, ring, 1_440), 480);
    assert_eq!(target_write_frames(rate, ring, 1_920), 0);
    assert_eq!(target_write_frames(rate, ring, 2_400), 0);

    // Remaining ring headroom (>= 60 ms) fits the entire 20 ms fade + tail in one GetBuffer call.
    let free_at_target = (ring - target) as usize;
    assert!(free_at_target >= fade_out_total_frames(rate));

    // Tiny ring buffers clamp cleanly.
    assert_eq!(target_padding_frames(rate, 960), 960);
    assert_eq!(target_write_frames(rate, 960, 480), 480);
    assert_eq!(target_padding_frames(rate, 0), 0);

    // Drain deadline scales with padding + fade and stays bounded in [60 ms, 250 ms].
    assert_eq!(fade_out_deadline(1_920, 960, rate), Duration::from_millis(120));
    assert_eq!(fade_out_deadline(0, 0, rate), DRAIN_DEADLINE_SLACK);
    assert_eq!(fade_out_deadline(48_000, 960, rate), MAX_DRAIN_DEADLINE);
    assert_eq!(fade_out_deadline(1_920, 960, 0.0), MAX_DRAIN_DEADLINE);
}

#[test]
fn stop_fade_plan_drains_buffered_audio_after_recent_zero_gain_or_eof_and_skips_once_settled() {
    let rate = 48_000.0;
    let channels = 2;
    let ramp_len = ramp_frames(rate); // 384 frames (8 ms)
    let tail_len = fade_out_tail_frames(rate); // 576 frames (12 ms)
    let padding = 1_440u32; // 30 ms still queued in WASAPI

    // 1. Fresh playout and zero-gain-from-start skip both writing and draining.
    let mut silent_feed = Feed::new();
    silent_feed.set_gain(0.0);
    silent_feed.push_pcm(0.0, sine_440_pcm(4_800, channels, rate), channels, rate, 0.0);
    let mut silent_playout = Playout::new(channels, rate);
    assert_eq!(
        silent_playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: 0, drain: false }
    );
    let mut zbuf = vec![0.0_f32; 1_920 * channels];
    silent_feed.fill(&mut silent_playout, &mut zbuf, channels, rate, 0.0, 0.0);
    assert!(silent_playout.is_silent());
    assert_eq!(
        silent_playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: 0, drain: false }
    );

    // 2. Audible playback -> set_gain(0.0) written 10 ms ago (384 ramp + 96 zero frames):
    //    write head is silent, yet WASAPI still holds pre-fade audio + ramp in `padding`.
    let mut feed = Feed::new();
    feed.set_gain(0.5);
    feed.push_pcm(0.0, vec![0.8_f32; 12_000 * channels], channels, rate, 0.0);
    let mut playout = Playout::new(channels, rate);
    let mut warm = vec![0.0_f32; 1_920 * channels];
    feed.fill(&mut playout, &mut warm, channels, rate, 0.0, 0.0);
    assert_eq!(
        playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: ramp_len + tail_len, drain: true }
    );

    feed.set_gain(0.0);
    let mut block_10ms = vec![0.0_f32; 480 * channels];
    feed.fill(&mut playout, &mut block_10ms, channels, rate, 1_920.0 / rate, 0.0);
    assert!(playout.is_silent(), "write head finished 8 ms ramp inside 10 ms write");
    // Frame 383 hit exact 0.0 + frames 384..480 (96 frames) = 97 trailing zero frames.
    assert_eq!(playout.silent_frames, 97);
    assert_eq!(
        playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: tail_len - 97, drain: true }
    );

    // After 15 ms more of zero-gain writes (720 frames -> 817 total >= tail_len, < padding + tail):
    // no extra tail frames needed, but still must drain `padding`.
    let mut block_15ms = vec![0.0_f32; 720 * channels];
    feed.fill(&mut playout, &mut block_15ms, channels, rate, 2_400.0 / rate, 0.0);
    assert_eq!(
        playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: 0, drain: true }
    );

    // Once silent_frames >= padding + tail_len (or padding == 0), skip both writing and draining.
    assert_eq!(
        playout.stop_fade_plan(0, rate),
        StopFadePlan { write_frames: 0, drain: false }
    );
    let mut settle = vec![0.0_f32; 1_200 * channels];
    feed.fill(&mut playout, &mut settle, channels, rate, 3_120.0 / rate, 0.0);
    assert!(playout.silent_frames >= u64::from(padding) + tail_len as u64);
    assert_eq!(
        playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: 0, drain: false }
    );

    // 3. EOF write_silence 10 ms ago with `padding = 1_440` also tops up tail and drains.
    let mut eof_feed = Feed::new();
    eof_feed.set_gain(0.5);
    eof_feed.push_pcm(0.0, vec![0.8_f32; 1_920 * channels], channels, rate, 0.0);
    let mut eof_playout = Playout::new(channels, rate);
    let mut eof_warm = vec![0.0_f32; 1_920 * channels];
    eof_feed.fill(&mut eof_playout, &mut eof_warm, channels, rate, 0.0, 0.0);
    let mut eof_10ms = vec![0.0_f32; 480 * channels];
    eof_feed.fill(&mut eof_playout, &mut eof_10ms, channels, rate, 1_920.0 / rate, 0.0);
    assert!(eof_playout.is_silent());
    assert_eq!(eof_playout.silent_frames, 97);
    assert_eq!(
        eof_playout.stop_fade_plan(padding, rate),
        StopFadePlan { write_frames: tail_len - 97, drain: true }
    );
}

#[test]
fn post_flush_overlapping_pts_with_cleared_cursor_decays_without_splicing_new_seek_audio() {
    let rate = 48_000.0;
    let channels = 1;
    let ramp_len = ramp_frames(rate);
    let total = fade_out_total_frames(rate);

    let mut feed = Feed::new();
    feed.set_gain(1.0);
    // Pre-seek audio at +0.8 DC on pts 3.000..3.040 (e.g. loop 2).
    feed.push_pcm(3.0, vec![0.8_f32; 1_920], channels, rate, 0.0);
    let mut playout = Playout::new(channels, rate);
    let mut warm = vec![0.0_f32; 960];
    feed.fill(&mut playout, &mut warm, channels, rate, 3.0, 3.0);
    let prev = [warm[959]];
    let pre_flush_gen = feed.flush_gen;

    // Seek flushes the queue and pushes unrelated post-seek audio (-0.9 DC) at overlapping PTS.
    feed.flush();
    assert_ne!(feed.flush_gen, pre_flush_gen);
    feed.push_pcm(3.0, vec![-0.9_f32; 1_920], channels, rate, 0.0);

    // Passing `None` when `flush_gen` no longer matches decays `last_frame` smoothly to 0.0
    // instead of splicing the unrelated -0.9 post-seek waveform onto +0.8.
    let mut fade = vec![0.0_f32; total];
    feed.fill_fade_out(&mut playout, &mut fade, channels, rate, None, 1.0);
    let step = max_channel_step(&fade, channels, &prev);
    assert!(step < 0.01, "post-flush fade-out spliced unrelated PCM with step {step}");
    assert!(fade[0] > 0.7, "fade-out should decay from +0.8, not jump to -0.9: {}", fade[0]);
    assert!(fade[ramp_len..].iter().all(|&s| s == 0.0));
}
