use super::super::{Feed, Playout, ramp_frames};
use super::fade_out_tail_frames;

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
            max_step = max_step.max((cur - prev[c]).abs());
            prev[c] = cur;
        }
    }
    max_step
}

#[test]
fn fill_fade_out_ramps_440hz_tone_smoothly_and_preserves_feed_state() {
    let sr = 48_000.0;
    let ch = 2;
    let total = 24_000usize;
    let mut pcm = Vec::with_capacity(total * ch);
    for i in 0..total {
        let s = (2.0 * std::f64::consts::PI * 440.0 * i as f64 / sr).sin() as f32;
        pcm.push(s);
        pcm.push(-s);
    }
    let mut feed = Feed::new();
    feed.set_gain(0.1);
    feed.push_pcm(0.0, pcm, ch, sr, 0.0).expect("tone");

    let mut playout = Playout::new(ch, sr);
    let mut warmup = vec![0.0_f32; 960 * ch];
    feed.fill(&mut playout, &mut warmup, ch, sr, 0.0, 0.0);
    assert!(!playout.is_silent());

    let (cursor_before, chunks_before, samples_before, gain_before) =
        (feed.cursor, feed.chunks.len(), feed.samples, feed.gain);
    let ramp = ramp_frames(sr);
    let tail_frames = fade_out_tail_frames(sr);
    assert_eq!(tail_frames, 384 + 480);
    let mut tail = vec![1.0_f32; tail_frames * ch];
    feed.fill_fade_out(&mut playout, &mut tail, ch, sr, cursor_before, 1.0);

    assert_eq!(feed.cursor, cursor_before);
    assert_eq!(feed.chunks.len(), chunks_before);
    assert_eq!(feed.samples, samples_before);
    assert_eq!(feed.gain, gain_before);
    assert!(playout.is_silent());

    // Natural 440 Hz step at 48 kHz and gain 0.1 is ~0.0058; no click at the pause boundary.
    let prev = &warmup[(960 - 1) * ch..];
    let step = max_channel_step(&tail, ch, prev);
    assert!(step < 0.007, "pause fade-out had discontinuity step {step}");

    let peak_ms = |ms: usize| -> f32 {
        tail[ms * 48 * ch..(ms + 1) * 48 * ch].iter().fold(0.0_f32, |m, &s| m.max(s.abs()))
    };
    let (p0, p_mid, p_last) = (peak_ms(0), peak_ms(3).max(peak_ms(4)), peak_ms(7));
    assert!(p0 > 0.07, "first ms should start near full 0.1 level, got {p0}");
    assert!(p_mid > 0.02 && p_mid < 0.08, "mid-ramp should be attenuated, got {p_mid}");
    assert!(p_last < 0.015, "final ramp ms should be near silence, got {p_last}");
    assert!(tail[ramp * ch..].iter().all(|&s| s == 0.0), "silence pad must be exact zero");

    // Resuming replays retained audio with the untouched user gain and a smooth fade-in.
    playout.reset_for_start();
    feed.cursor = None;
    let mut resumed = vec![0.0_f32; 960 * ch];
    feed.fill(&mut playout, &mut resumed, ch, sr, 0.01, 0.01);
    assert!(resumed[0].abs() < 1e-3);
    let resumed_peak = resumed[ramp * ch..].iter().fold(0.0_f32, |m, &s| m.max(s.abs()));
    assert!((resumed_peak - 0.1).abs() < 1e-3, "expected restored 0.1 gain, got {resumed_peak}");
}

#[test]
fn fill_fade_out_handles_zero_crossing_mid_ramp_eof_and_missing_cursor() {
    let sr = 48_000.0;
    let ramp = ramp_frames(sr);
    let tail_frames = fade_out_tail_frames(sr);

    // 1. Zero-crossing last frame during active playback still fades the continuing waveform.
    let mut sine: Vec<f32> = (0..2_000)
        .map(|i| (2.0 * std::f64::consts::PI * 1_000.0 * i as f64 / sr).sin() as f32)
        .collect();
    sine[479] = 0.0;
    let mut feed = Feed::new();
    feed.push_pcm(0.0, sine, 1, sr, 0.0).expect("sine");
    let mut playout = Playout::new(1, sr);
    let mut warm = vec![0.0_f32; 480];
    feed.fill(&mut playout, &mut warm, 1, sr, 0.0, 0.0);
    assert_eq!(warm[479], 0.0);
    assert!(!playout.is_silent(), "zero crossing must not count as settled silence");
    let mut tail = vec![0.0_f32; tail_frames];
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, feed.cursor, 1.0);
    assert!(tail[..96].iter().any(|&s| s.abs() > 0.5), "tone should fade out, not cut at zero");
    assert!(tail[ramp..].iter().all(|&s| s == 0.0));

    // 2. Queue runs dry 100 frames into the 384-frame ramp: finishes decaying within the pad.
    let mut feed = Feed::new();
    feed.push_pcm(0.0, dc_pcm(580, 1, 1.0), 1, sr, 0.0).expect("short");
    let mut playout = Playout::new(1, sr);
    feed.fill(&mut playout, &mut warm, 1, sr, 0.0, 0.0);
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, feed.cursor, 1.0);
    assert!(max_channel_step(&tail, 1, &[1.0]) < 0.01);
    assert!(tail[100 + ramp..].iter().all(|&s| s == 0.0));
    assert!(playout.is_silent());

    // 3. Missing cursor (e.g. flushed before shutdown) decays last_frame smoothly to zero.
    let mut feed = Feed::new();
    feed.push_pcm(0.0, dc_pcm(480, 1, -0.8), 1, sr, 0.0).expect("dc");
    let mut playout = Playout::new(1, sr);
    feed.fill(&mut playout, &mut warm, 1, sr, 0.0, 0.0);
    feed.flush();
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, None, 1.0);
    assert!(max_channel_step(&tail, 1, &[-0.8]) < 0.01);
    assert!(tail[ramp..].iter().all(|&s| s == 0.0));
    assert!(playout.is_silent());

    // 4. Mid-fade-in reversal has no step jump.
    let mut feed = Feed::new();
    feed.push_pcm(0.0, dc_pcm(2_000, 1, 1.0), 1, sr, 0.0).expect("dc");
    let mut playout = Playout::new(1, sr);
    let mut partial = vec![0.0_f32; 100];
    feed.fill(&mut playout, &mut partial, 1, sr, 0.0, 0.0);
    let last = partial[99];
    assert!(last > 0.0 && last < 1.0);
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, feed.cursor, 1.0);
    assert!(max_channel_step(&tail, 1, &[last]) < 0.01);
    assert!(tail[ramp..].iter().all(|&s| s == 0.0));
}

#[test]
fn fill_fade_out_stays_silent_when_settled_and_supports_stretched_rate() {
    let sr = 48_000.0;
    let tail_frames = fade_out_tail_frames(sr);
    assert_eq!(fade_out_tail_frames(1_000.0), 18);
    assert_eq!(fade_out_tail_frames(0.0), 2);
    assert_eq!(fade_out_tail_frames(f64::NAN), 2);

    let mut feed = Feed::new();
    feed.push_pcm(0.0, dc_pcm(9_600, 1, 0.6), 1, sr, 0.0).expect("dc");
    let mut playout = Playout::new(1, sr);
    assert!(playout.is_silent());
    let mut tail = vec![1.0_f32; tail_frames];
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, Some(0.0), 1.0);
    assert!(tail.iter().all(|&s| s == 0.0));

    // Zero-gain ramp completion settles to silent.
    let mut warm = vec![0.0_f32; 480];
    feed.fill(&mut playout, &mut warm, 1, sr, 0.0, 0.0);
    feed.set_gain(0.0);
    feed.fill(&mut playout, &mut warm, 1, sr, 0.01, 0.01);
    assert!(playout.is_silent());

    // Non-1x stretched playback fades out smoothly without mutating cursor or gain.
    feed.set_gain(1.0);
    feed.cursor = None;
    playout.reset_for_start();
    let mut stretched = vec![0.0_f32; 2_400];
    feed.fill_at_rate(&mut playout, &mut stretched, 1, sr, 0.0, 0.0, 1.5);
    let cursor_before = feed.cursor;
    let last = *stretched.last().unwrap();
    feed.fill_fade_out(&mut playout, &mut tail, 1, sr, cursor_before, 1.5);
    assert_eq!(feed.cursor, cursor_before);
    assert_eq!(feed.gain, 1.0);
    assert!(max_channel_step(&tail, 1, &[last]) < 0.02);
    assert!(tail[ramp_frames(sr)..].iter().all(|&s| s == 0.0));
    assert!(playout.is_silent());
}
