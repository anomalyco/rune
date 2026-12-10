use super::*;
use crate::audio::AudioClip;
use crate::clock::{FrameIndex, FrameRate};
use std::f32::consts::TAU;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

fn sine_clip(sample_rate: u32, channels: u16, frames: usize, freq_hz: f32) -> AudioClip {
    let ch = usize::from(channels);
    let mut pcm = Vec::with_capacity(frames * ch);
    for i in 0..frames {
        let t = (i as f32) / (sample_rate as f32);
        let s = (TAU * freq_hz * t).sin() * 0.8;
        for _ in 0..ch {
            pcm.push(s);
        }
    }
    AudioClip::from_pcm_f32(sample_rate, channels, pcm).expect("valid sine clip")
}

fn estimate_zero_crossing_freq(mono_or_interleaved: &[f32], channels: usize, sample_rate: u32) -> f32 {
    let frames = mono_or_interleaved.len() / channels;
    if frames < 4 {
        return 0.0;
    }
    let mut crossings = 0usize;
    let mut prev = mono_or_interleaved[0];
    for i in 1..frames {
        let cur = mono_or_interleaved[i * channels];
        if prev <= 0.0 && cur > 0.0 {
            crossings += 1;
        }
        prev = cur;
    }
    let secs = (frames as f32) / (sample_rate as f32);
    (crossings as f32) / secs
}

#[test]
fn streaming_pcm_ring_enforces_bounds_and_rolls_forward_and_backward() {
    let mut ring = StreamingPcmRing::new(48_000, 2, 8).expect("valid ring");
    assert_eq!(ring.capacity_frames(), 8);
    assert_eq!(ring.capacity_bytes(), 8 * 2 * 4);
    assert!(ring.is_empty());

    // Push 6 stereo frames (indices 0..6), including NaN sanitization.
    let mut first = Vec::new();
    for f in 0..6 {
        first.push(if f == 2 { f32::NAN } else { f as f32 });
        first.push(-(f as f32));
    }
    assert_eq!(ring.push_back_rolling(&first).unwrap(), 6);
    assert_eq!(ring.buffered_range(), 0..6);
    let mut frame = [0.0f32; 2];
    assert!(ring.read_frame(2, &mut frame));
    assert_eq!(frame, [0.0, -2.0]);

    // Push 5 more frames (indices 6..11) -> evicts oldest 3 frames, leaving 3..11.
    let mut second = Vec::new();
    for f in 6..11 {
        second.push(f as f32);
        second.push(-(f as f32));
    }
    assert_eq!(ring.push_back_rolling(&second).unwrap(), 5);
    assert_eq!(ring.buffered_range(), 3..11);
    assert!(!ring.contains_frame(2));
    assert!(ring.contains_frame(3));
    assert!(ring.contains_frame(10));

    // Copy wrapped range across circular wrap point.
    let mut copy = vec![0.0f32; 8 * 2];
    assert_eq!(ring.copy_range(3, &mut copy), 8);
    for i in 0..8 {
        let expected = (i + 3) as f32;
        assert_eq!(copy[i * 2], expected);
        assert_eq!(copy[i * 2 + 1], -expected);
    }

    // Prepend 3 frames (0..3) -> evicts newest 3 (8..11), leaving 0..8.
    let front = [0.0, 0.0, 1.0, -1.0, 2.0, -2.0];
    assert_eq!(ring.push_front_rolling(&front).unwrap(), 3);
    assert_eq!(ring.buffered_range(), 0..8);
    assert!(ring.read_frame(0, &mut frame));
    assert_eq!(frame, [0.0, 0.0]);
    assert!(ring.read_frame(7, &mut frame));
    assert_eq!(frame, [7.0, -7.0]);

    // Linear interpolation at fractional frame 1.5 -> midpoint between 1.0 and 2.0.
    assert!(ring.read_interpolated(1.5, &mut frame));
    assert!((frame[0] - 1.5).abs() < 1e-6);
    assert!((frame[1] + 1.5).abs() < 1e-6);
    assert!(!ring.read_interpolated(f64::NAN, &mut frame));
    assert!(!ring.read_interpolated(-1.0, &mut frame));
}

#[test]
fn streaming_pcm_ring_rejects_invalid_configs_and_huge_sizes() {
    assert!(StreamingPcmRing::new(0, 2, 16).is_err());
    assert!(StreamingPcmRing::new(48_000, 0, 16).is_err());
    assert!(StreamingPcmRing::new(48_000, 2, 0).is_err());
    // Exceeds 8 MiB ceiling: 2_000_000 stereo f32 frames = 16 MiB.
    assert!(StreamingPcmRing::new(48_000, 2, 2_000_000).is_err());
}

#[test]
fn pcm_window_streamer_fetches_bounded_windows_without_full_file_decode() {
    // Simulate a 10-minute 48 kHz stereo file (28,800,000 frames) lazily.
    let total_frames = 48_000u64 * 600;
    let frames_decoded = Arc::new(AtomicU64::new(0));
    let decoded_counter = frames_decoded.clone();

    let source = CallbackPcmSource::new(48_000, 2, total_frames, move |start, dst| {
        let frames = dst.len() / 2;
        decoded_counter.fetch_add(frames as u64, Ordering::Relaxed);
        for i in 0..frames {
            let v = ((start + i as u64) % 1_000) as f32 * 0.001;
            dst[i * 2] = v;
            dst[i * 2 + 1] = -v;
        }
        Ok(frames)
    })
    .expect("valid callback source");

    let streamer = PcmWindowStreamer::new(
        Arc::new(source),
        WindowStreamConfig::new()
            .ring_frames(4_096)
            .chunk_frames(512)
            .prefetch_behind_frames(512),
    )
    .expect("streamer starts");

    // Seek directly to minute 5 (frame 14,400,000) and fill window synchronously.
    let target = 48_000u64 * 300;
    let buffered = streamer.fill_sync(target, false).expect("fill_sync");
    assert!(buffered.contains(&target));
    assert!(buffered.end - buffered.start <= 4_096);

    // Total decoded frames must be tiny compared to the 28.8M-frame file!
    let total_decoded = frames_decoded.load(Ordering::Relaxed);
    assert!(
        total_decoded <= 16_384,
        "expected bounded window decode, decoded {total_decoded} frames"
    );

    let mut frame = [0.0f32; 2];
    let mut got_target = false;
    for _ in 0..64 {
        if streamer.read_frame(target, &mut frame) {
            got_target = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(got_target);
    let expected = (target % 1_000) as f32 * 0.001;
    assert!((frame[0] - expected).abs() < 1e-6);
    assert!((frame[1] + expected).abs() < 1e-6);

    // Wait-until-buffered works on background worker after cursor jump.
    let jump = 48_000u64 * 450;
    streamer.set_cursor(jump, true);
    assert!(streamer.wait_until_buffered(jump - 256..jump, Duration::from_secs(2)));
    let mut got_jump = false;
    for _ in 0..64 {
        if streamer.read_frame(jump - 1, &mut frame) {
            got_jump = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(got_jump);
}

#[test]
fn pcm_window_streamer_audio_reads_and_cursor_never_block_under_contention() {
    let source = CallbackPcmSource::new(48_000, 2, 48_000, |start, dst| {
        let frames = dst.len() / 2;
        for i in 0..frames {
            let v = ((start + i as u64) as f32) * 0.0001;
            dst[i * 2] = v;
            dst[i * 2 + 1] = -v;
        }
        Ok(frames)
    })
    .expect("valid source");

    let streamer = PcmWindowStreamer::new(
        Arc::new(source),
        WindowStreamConfig::new()
            .ring_frames(2_048)
            .chunk_frames(512)
            .prefetch_behind_frames(256),
    )
    .expect("streamer starts");
    streamer.fill_sync(0, false).expect("fill_sync");

    // Hold the internal mutex on this thread: any blocking lock call would deadlock immediately.
    let guard = streamer.hold_lock_for_test();
    let mut range_dst = [1.0f32; 16];
    assert_eq!(streamer.read_range(0, &mut range_dst), 0);
    assert!(range_dst.iter().all(|&s| s == 0.0));

    let mut frame_dst = [1.0f32; 2];
    assert!(!streamer.read_frame(0, &mut frame_dst));
    assert_eq!(frame_dst, [0.0, 0.0]);

    let mut interp_dst = [1.0f32; 2];
    assert!(!streamer.read_interpolated(0.5, &mut interp_dst));
    assert_eq!(interp_dst, [0.0, 0.0]);

    // Cursor updates remain lock-free under contention and take effect once the lock releases.
    let jump = 20_000u64;
    streamer.set_cursor(jump, false);
    drop(guard);

    assert!(streamer.wait_until_buffered(jump..jump + 256, Duration::from_secs(2)));
}

#[test]
fn jkl_shuttle_state_machine_transitions_and_mute_flags() {
    let config = ShuttleConfig::stereo_48k(480_000).frame_rate(FrameRate::NTSC_23_976);
    let mut state = ShuttleState::Paused {
        position_frames: 48_000.0,
    };

    // L escalates +1x -> +2x -> +4x -> +8x -> +8x
    let e = step_shuttle(&mut state, ShuttleEvent::PressL, &config);
    assert_eq!(state.rate(), ShuttleRate::Fwd1x);
    assert!(state.rate().is_audible());
    assert!(!state.rate().is_pitch_preserved());
    assert!(e.contains(ShuttleEffect::DeclickRamp));

    step_shuttle(&mut state, ShuttleEvent::PressL, &config);
    assert_eq!(state.rate(), ShuttleRate::Fwd2x);
    assert!(state.rate().is_audible());
    assert!(state.rate().is_pitch_preserved());

    step_shuttle(&mut state, ShuttleEvent::PressL, &config);
    assert_eq!(state.rate(), ShuttleRate::Fwd4x);
    assert!(!state.rate().is_audible());
    assert!(state.rate().is_muted_shuttle());

    step_shuttle(&mut state, ShuttleEvent::PressL, &config);
    assert_eq!(state.rate(), ShuttleRate::Fwd8x);
    assert!(!state.rate().is_audible());

    step_shuttle(&mut state, ShuttleEvent::PressL, &config);
    assert_eq!(state.rate(), ShuttleRate::Fwd8x);

    // Pressing J from forward immediately flips to -1x, then escalates to -2x -> -4x -> -8x.
    step_shuttle(&mut state, ShuttleEvent::PressJ, &config);
    assert_eq!(state.rate(), ShuttleRate::Rev1x);
    assert!(state.rate().is_audible());

    step_shuttle(&mut state, ShuttleEvent::PressJ, &config);
    assert_eq!(state.rate(), ShuttleRate::Rev2x);
    assert!(state.rate().is_audible());
    assert!(state.rate().is_pitch_preserved());

    step_shuttle(&mut state, ShuttleEvent::PressJ, &config);
    assert_eq!(state.rate(), ShuttleRate::Rev4x);
    assert!(state.rate().is_muted_shuttle());

    step_shuttle(&mut state, ShuttleEvent::PressJ, &config);
    assert_eq!(state.rate(), ShuttleRate::Rev8x);
    assert!(state.rate().is_muted_shuttle());

    // Pressing K stops to Paused cleanly.
    let k_eff = step_shuttle(&mut state, ShuttleEvent::PressK, &config);
    assert!(state.is_paused());
    assert!(k_eff.contains(ShuttleEffect::DeclickRamp));
}

#[test]
fn shuttle_2x_preserves_pitch_and_4x_8x_are_muted() {
    let clip = sine_clip(48_000, 2, 48_000 * 4, 440.0);
    let config = ShuttleConfig::stereo_48k(clip.total_frames());
    let mut transport = ShuttleTransport::new(config);

    // Enter +2x pitch-preserved shuttle at t = 0.5 s.
    transport.handle_event(ShuttleEvent::SeekFrame(24_000));
    transport.handle_event(ShuttleEvent::SetRate(ShuttleRate::Fwd2x));
    let mut buf = vec![0.0f32; 24_000 * 2]; // 0.5 s rendered -> advances 1.0 s (48,000 frames).
    let rendered = transport.render(&clip, &mut buf).expect("render 2x");
    assert_eq!(rendered, 24_000);
    assert!((transport.position_frames() - 72_000.0).abs() <= 2.0);

    // Skip initial ramp frames and measure pitch via zero-crossings: must stay near 440 Hz (not 880 Hz!).
    let steady = &buf[2_048 * 2..];
    let measured_hz = estimate_zero_crossing_freq(steady, 2, 48_000);
    assert!(
        (measured_hz - 440.0).abs() < 35.0,
        "expected ~440 Hz pitch-preserved at +2x, got {measured_hz:.1} Hz"
    );

    // Reverse -2x also preserves ~440 Hz pitch while moving backward by 48,000 frames.
    transport.handle_event(ShuttleEvent::SetRate(ShuttleRate::Rev2x));
    let mut rev_buf = vec![0.0f32; 24_000 * 2];
    transport.render(&clip, &mut rev_buf).expect("render -2x");
    assert!((transport.position_frames() - 24_000.0).abs() <= 2.0);
    let rev_hz = estimate_zero_crossing_freq(&rev_buf[2_048 * 2..], 2, 48_000);
    assert!(
        (rev_hz - 440.0).abs() < 35.0,
        "expected ~440 Hz pitch-preserved at -2x, got {rev_hz:.1} Hz"
    );

    // Shift into +4x muted shuttle: after the short de-click ramp, output is exact silence while
    // position advances at 4x speed!
    transport.handle_event(ShuttleEvent::SetRate(ShuttleRate::Fwd4x));
    let mut muted_buf = vec![0.0f32; 2_048 * 2];
    transport.render(&clip, &mut muted_buf).expect("render 4x");
    let post_ramp = &muted_buf[config.declick_len() * 2..];
    assert!(post_ramp.iter().all(|&s| s == 0.0), "+4x shuttle must be silent after de-click");
    assert!((transport.position_frames() - (24_000.0 + 2_048.0 * 4.0)).abs() <= 1.0);

    // +8x muted shuttle advances 8x and stays exact zero.
    let before_8x = transport.position_frames();
    transport.handle_event(ShuttleEvent::SetRate(ShuttleRate::Fwd8x));
    let mut buf8 = vec![0.0f32; 1_024 * 2];
    transport.render(&clip, &mut buf8).expect("render 8x");
    assert!(buf8[config.declick_len() * 2..].iter().all(|&s| s == 0.0));
    assert!((transport.position_frames() - (before_8x + 8_192.0)).abs() <= 1.0);
}

#[test]
fn single_frame_scrub_blips_emit_audible_click_free_snippets_without_full_decode() {
    let total = 48_000u64 * 120; // 2 minutes
    let reads = Arc::new(AtomicU64::new(0));
    let reads_clone = reads.clone();
    let source = CallbackPcmSource::new(48_000, 1, total, move |start, dst| {
        reads_clone.fetch_add(dst.len() as u64, Ordering::Relaxed);
        for (i, sample) in dst.iter_mut().enumerate() {
            let t = (start + i as u64) as f32 / 48_000.0;
            *sample = (TAU * 500.0 * t).sin() * 0.75;
        }
        Ok(dst.len())
    })
    .expect("valid source");

    let config = ShuttleConfig::new(48_000, 1, total)
        .expect("valid config")
        .frame_rate(FrameRate::FPS_24)
        .declick_frames(64);
    let mut transport = ShuttleTransport::new(config);
    transport.handle_event(ShuttleEvent::SeekFrame(48_000));

    // K+L steps forward 1 frame (2000 PCM frames at 24 fps / 48 kHz) and plays a Hann blip.
    transport.handle_event(ShuttleEvent::StepForwardFrame);
    assert!(transport.state().is_frame_blip());
    assert_eq!(transport.current_video_frame(), FrameIndex::new(25));

    let mut out = vec![0.0f32; 3_000];
    transport.render(&source, &mut out).expect("render blip");
    // Blip finishes within 2,000 frames and returns to Paused.
    assert!(transport.state().is_paused());

    // Peak energy inside the blip is clearly audible; tail after blip is silent.
    let peak = out[..2_000].iter().fold(0.0f32, |a, &b| a.max(b.abs()));
    assert!(peak > 0.5, "scrub blip should be audible, got peak {peak}");
    assert!(out[2_000..].iter().all(|&s| s == 0.0));

    // Click-free check: boundary samples taper smoothly to ~0 (no large step jump!).
    assert!(out[0].abs() < 0.02, "blip start should fade smoothly from 0");
    assert!(out[1_999].abs() < 0.02, "blip end should fade smoothly to 0");
    let max_step = out.windows(2).fold(0.0f32, |m, w| m.max((w[1] - w[0]).abs()));
    assert!(max_step < 0.12, "no click discontinuity expected, got max_step {max_step}");

    // Zero full-file decode spike: only the 2,000-frame blip window was read!
    assert_eq!(reads.load(Ordering::Relaxed), 2_000);

    // K+J steps back to frame 24 and plays a reverse blip.
    transport.handle_event(ShuttleEvent::StepBackFrame);
    assert_eq!(transport.current_video_frame(), FrameIndex::new(24));
    let mut back = vec![0.0f32; 2_500];
    transport.render(&source, &mut back).expect("render reverse blip");
    assert!(transport.state().is_paused());
    let back_peak = back[..2_000].iter().fold(0.0f32, |a, &b| a.max(b.abs()));
    assert!(back_peak > 0.5);
}

#[test]
fn shuttle_handles_empty_source_boundaries_and_declick_pause_smoothly() {
    // Empty source never panics on any event or render.
    let empty_src = CallbackPcmSource::new(48_000, 2, 0, |_s, _d| Ok(0)).unwrap();
    let mut empty_t = ShuttleTransport::new(ShuttleConfig::stereo_48k(0));
    let eff = empty_t.handle_event(ShuttleEvent::PressL);
    assert!(eff.contains(ShuttleEffect::ReachedBoundary));
    assert!(empty_t.state().is_paused());
    empty_t.handle_event(ShuttleEvent::StepForwardFrame);
    assert!(empty_t.state().is_paused());
    let mut buf = vec![1.0f32; 64];
    empty_t.render(&empty_src, &mut buf).unwrap();
    assert!(buf.iter().all(|&s| s == 0.0));

    // Constant DC signal paused mid-stream fades smoothly via de-click ramp (no 0.8 -> 0.0 cliff).
    let dc = AudioClip::from_pcm_f32(48_000, 1, vec![0.8; 4_096]).unwrap();
    let cfg = ShuttleConfig::new(48_000, 1, dc.total_frames())
        .unwrap()
        .declick_frames(64);
    let mut t = ShuttleTransport::new(cfg);
    t.handle_event(ShuttleEvent::PressL);
    let mut play_buf = vec![0.0f32; 256];
    t.render(&dc, &mut play_buf).unwrap();
    assert!((play_buf[255] - 0.8).abs() < 1e-5);

    t.handle_event(ShuttleEvent::PressK);
    let mut stop_buf = vec![0.0f32; 128];
    t.render(&dc, &mut stop_buf).unwrap();
    let jump = (stop_buf[0] - play_buf[255]).abs();
    assert!(jump < 0.05, "de-click pause must avoid cliff discontinuity, got {jump}");
    assert!(stop_buf[63].abs() < 1e-5);
    assert!(stop_buf[64..].iter().all(|&s| s == 0.0));
}