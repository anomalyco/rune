use super::bounds::PlaybackCursor;
use super::gain::{DEFAULT_DECLICK_RAMP, GainTransition};
use super::{AudioClip, AudioClipError, AudioLoopBounds};
use crate::audio::AudioRenderInfo;
use std::time::Duration;

fn ramp_mono(frames: usize, rate: u32) -> AudioClip {
    let samples: Vec<f32> = (0..frames).map(|i| i as f32).collect();
    AudioClip::from_pcm_f32(rate, 1, samples).unwrap()
}

fn ramp_stereo(frames: usize, rate: u32) -> AudioClip {
    let mut samples = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        samples.push(i as f32);
        samples.push(-(i as f32));
    }
    AudioClip::from_pcm_f32(rate, 2, samples).unwrap()
}

fn render_info(frame_index: u64, sample_rate: u32, channels: u16) -> AudioRenderInfo {
    AudioRenderInfo {
        frame_index,
        sample_rate,
        channels,
        latency_frames: 0,
        last_accepted_frames: 0,
        discontinuity: false,
        presentation_time: None,
        hardware_latency: None,
    }
}

#[test]
fn bounds_validation_covers_valid_and_invalid_ranges() {
    assert_eq!(AudioLoopBounds::new().validate(100).unwrap(), (0..100, 0..100));
    assert_eq!(
        AudioLoopBounds::new().with_playable_range(10..90).validate(100).unwrap(),
        (10..90, 10..90)
    );
    assert_eq!(
        AudioLoopBounds::new().with_loop_range(20..80).validate(100).unwrap(),
        (0..100, 20..80)
    );
    assert_eq!(
        AudioLoopBounds::new()
            .with_playable_range(10..90)
            .with_loop_range(20..80)
            .validate(100)
            .unwrap(),
        (10..90, 20..80)
    );
    // 1-frame clip and 1-frame loop are valid.
    assert_eq!(
        AudioLoopBounds::new().with_loop_range(0..1).validate(1).unwrap(),
        (0..1, 0..1)
    );

    assert!(matches!(AudioLoopBounds::new().validate(0), Err(AudioClipError::InvalidRange(_))));
    assert!(matches!(
        AudioLoopBounds::new().with_playable_range(10..10).validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
    #[allow(clippy::reversed_empty_ranges)]
    let inverted = 50..40;
    assert!(matches!(
        AudioLoopBounds::new().with_playable_range(inverted).validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
    assert!(matches!(
        AudioLoopBounds::new().with_playable_range(0..101).validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
    assert!(matches!(
        AudioLoopBounds::new().with_loop_range(20..20).validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
    assert!(matches!(
        AudioLoopBounds::new()
            .with_playable_range(10..90)
            .with_loop_range(5..50)
            .validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
    assert!(matches!(
        AudioLoopBounds::new()
            .with_playable_range(10..90)
            .with_loop_range(50..91)
            .validate(100),
        Err(AudioClipError::InvalidRange(_))
    ));
}

#[test]
fn one_shot_playback_emits_partial_tail_before_eof() {
    let clip = ramp_mono(10, 48_000);
    let mut cur = PlaybackCursor::new(10, 48_000, 48_000);

    let mut buf = [0.0f32; 6];
    let (n1, eof1) = cur.render(&clip, &mut buf, render_info(0, 48_000, 1));
    assert_eq!((n1, eof1), (6, false));
    assert_eq!(&buf[..6], &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);

    // Tail quantum has 4 remaining frames: must NOT report EOF until OS accepts them.
    buf.fill(99.0);
    let (n2, eof2) = cur.render(&clip, &mut buf, render_info(6, 48_000, 1));
    assert_eq!((n2, eof2), (4, false));
    assert_eq!(&buf[..4], &[6.0, 7.0, 8.0, 9.0]);

    // Subsequent call after all 10 frames are accepted signals EOF cleanly.
    let (n3, eof3) = cur.render(&clip, &mut buf, render_info(10, 48_000, 1));
    assert_eq!((n3, eof3), (0, true));
    assert_eq!(cur.frame_position(10), 10);
}

#[test]
fn intro_plus_sub_range_loop_wraps_sample_accurately_across_prime_quanta() {
    // Playable window 10..40, intro 10..17 (7 frames), loop 17..28 (11 frames), outro 28..40.
    let clip = ramp_mono(50, 48_000);
    let mut cur = PlaybackCursor::new(50, 48_000, 48_000);
    let bounds = AudioLoopBounds::new().with_playable_range(10..40).with_loop_range(17..28);
    cur.rebase_bounds(bounds, 50, 0, 0).unwrap();
    cur.rebase_looping(true, 0, 0);

    let mut out = Vec::new();
    let mut stream = 0u64;
    let mut buf = [0.0f32; 13];
    for _ in 0..5 {
        let (n, eof) = cur.render(&clip, &mut buf, render_info(stream, 48_000, 1));
        assert_eq!((n, eof), (13, false));
        out.extend_from_slice(&buf[..n]);
        stream += n as u64;
    }

    let mut expected = Vec::new();
    for f in 10..17 {
        expected.push(f as f32);
    }
    while expected.len() < out.len() {
        for f in 17..28 {
            if expected.len() == out.len() {
                break;
            }
            expected.push(f as f32);
        }
    }
    assert_eq!(out, expected);

    // Check exact loop_count boundaries: intro (7) + first loop (11) = 18 frames -> loop 1 starts at 18.
    assert_eq!(cur.loop_count(0), 0);
    assert_eq!(cur.loop_count(17), 0);
    assert_eq!(cur.frame_position(17), 27);
    assert_eq!(cur.loop_count(18), 1);
    assert_eq!(cur.frame_position(18), 17);
    assert_eq!(cur.loop_count(29), 2);
    assert_eq!(cur.frame_position(29), 17);
}

#[test]
fn single_frame_and_ultra_short_loops_wrap_many_times_in_one_quantum() {
    let clip = ramp_mono(100, 44_100);
    let mut cur = PlaybackCursor::new(100, 44_100, 44_100);
    cur.rebase_bounds(AudioLoopBounds::new().with_playable_range(42..45).with_loop_range(42..43), 100, 0, 0)
        .unwrap();
    cur.rebase_looping(true, 0, 0);

    let mut buf = [0.0f32; 64];
    let (n, eof) = cur.render(&clip, &mut buf, render_info(0, 44_100, 1));
    assert_eq!((n, eof), (64, false));
    assert!(buf.iter().all(|&s| s == 42.0));
    assert_eq!(cur.loop_count(63), 63);

    // 3-frame loop.
    cur.rebase_bounds(AudioLoopBounds::new().with_playable_range(5..20).with_loop_range(7..10), 100, 0, 0)
        .unwrap();
    cur.reset_to(5, 44_100, false);
    let mut short = [0.0f32; 14];
    let (n, eof) = cur.render(&clip, &mut short, render_info(0, 44_100, 1));
    assert_eq!((n, eof), (14, false));
    assert_eq!(
        short,
        [5.0, 6.0, 7.0, 8.0, 9.0, 7.0, 8.0, 9.0, 7.0, 8.0, 9.0, 7.0, 8.0, 9.0]
    );
}

#[test]
fn disabling_loop_mid_body_plays_outro_tail_to_clean_eof() {
    // playable 0..15, loop 3..8, outro 8..15.
    let clip = ramp_mono(15, 48_000);
    let mut cur = PlaybackCursor::new(15, 48_000, 48_000);
    cur.rebase_bounds(AudioLoopBounds::new().with_loop_range(3..8), 15, 0, 0).unwrap();
    cur.rebase_looping(true, 0, 0);

    // Render 10 frames: 0,1,2, 3,4,5,6,7, 3,4 (now at clip frame 5 on loop 1).
    let mut first = [0.0f32; 10];
    let (n, eof) = cur.render(&clip, &mut first, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (10, false));
    assert_eq!(first, [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 3.0, 4.0]);

    // Turn off looping at accepted=10, heard=6.
    cur.rebase_looping(false, 10, 6);

    // Next 16 frames should emit 5,6,7 (finish loop), 8..15 (outro) = 10 frames total.
    let mut tail = [0.0f32; 16];
    let (n2, eof2) = cur.render(&clip, &mut tail, render_info(10, 48_000, 1));
    assert_eq!((n2, eof2), (10, false));
    assert_eq!(&tail[..10], &[5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0]);

    let (n3, eof3) = cur.render(&clip, &mut tail, render_info(20, 48_000, 1));
    assert_eq!((n3, eof3), (0, true));

    // Rollback across the rebase boundary (from 10 back to heard=6) must still be seamless!
    let mut replay = [0.0f32; 8];
    let (nr, eofr) = cur.render(&clip, &mut replay, render_info(6, 48_000, 1));
    assert_eq!((nr, eofr), (8, false));
    assert_eq!(replay, [6.0, 7.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
}

#[test]
fn seeking_into_outro_plays_to_end_even_when_looping() {
    let clip = ramp_mono(12, 48_000);
    let mut cur = PlaybackCursor::new(12, 48_000, 48_000);
    cur.rebase_bounds(AudioLoopBounds::new().with_loop_range(2..8), 12, 0, 0).unwrap();
    cur.rebase_looping(true, 0, 0);
    cur.reset_to(9, 48_000, false);

    let mut buf = [0.0f32; 8];
    let (n, eof) = cur.render(&clip, &mut buf, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (3, false));
    assert_eq!(&buf[..3], &[9.0, 10.0, 11.0]);
    assert_eq!(cur.render(&clip, &mut buf, render_info(3, 48_000, 1)), (0, true));
}

#[test]
fn tightening_loop_end_below_active_playhead_folds_into_new_loop() {
    let clip = ramp_mono(20, 48_000);
    let mut cur = PlaybackCursor::new(20, 48_000, 48_000);
    cur.rebase_bounds(AudioLoopBounds::new().with_loop_range(2..15), 20, 0, 0).unwrap();
    cur.rebase_looping(true, 0, 0);

    // Accepted 10 -> currently at frame 10 (inside old loop 2..15).
    cur.rebase_bounds(AudioLoopBounds::new().with_loop_range(4..8), 20, 10, 10).unwrap();

    let mut buf = [0.0f32; 6];
    let (n, eof) = cur.render(&clip, &mut buf, render_info(10, 48_000, 1));
    assert_eq!((n, eof), (6, false));
    assert_eq!(buf, [4.0, 5.0, 6.0, 7.0, 4.0, 5.0]);
}

#[test]
fn awaiting_flush_ignores_stale_nonzero_frame_index_until_zero() {
    let clip = ramp_mono(10, 48_000);
    let mut cur = PlaybackCursor::new(10, 48_000, 48_000);
    cur.reset_to(4, 48_000, true);

    let mut buf = [0.0f32; 4];
    // Stale pre-flush callback returns 0 without signaling EOF.
    assert_eq!(cur.render(&clip, &mut buf, render_info(500, 48_000, 1)), (0, false));
    // `frame_position` already reflects the seek target while awaiting flush.
    assert_eq!(cur.frame_position(500), 4);
    // Once flush completes (`frame_index == 0`), rendering starts from exact seek target.
    let (n, eof) = cur.render(&clip, &mut buf, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (4, false));
    assert_eq!(buf, [4.0, 5.0, 6.0, 7.0]);
}

#[test]
fn channel_adaptation_handles_upmix_downmix_and_padding() {
    let mono = ramp_mono(4, 48_000);
    let mut cur_m = PlaybackCursor::new(4, 48_000, 48_000);
    let mut stereo_out = [0.0f32; 8];
    let (n, _) = cur_m.render(&mono, &mut stereo_out, render_info(0, 48_000, 2));
    assert_eq!(n, 4);
    assert_eq!(stereo_out, [0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);

    let stereo = AudioClip::from_pcm_f32(48_000, 2, vec![1.0, 3.0, 2.0, 6.0]).unwrap();
    let mut cur_s = PlaybackCursor::new(2, 48_000, 48_000);
    let mut mono_out = [0.0f32; 2];
    let (n, _) = cur_s.render(&stereo, &mut mono_out, render_info(0, 48_000, 1));
    assert_eq!(n, 2);
    assert_eq!(mono_out, [2.0, 4.0]);

    let mut quad_out = [9.0f32; 8];
    let (n, _) = cur_s.render(&stereo, &mut quad_out, render_info(0, 48_000, 4));
    assert_eq!(n, 2);
    assert_eq!(quad_out, [1.0, 3.0, 0.0, 0.0, 2.0, 6.0, 0.0, 0.0]);
}

#[test]
fn resampled_loop_interpolates_across_loop_seam_and_handles_rate_change() {
    // 24 kHz clip played on 48 kHz output (2x upsample), loop 0..4 with values [0, 10, 20, 30].
    let clip = AudioClip::from_pcm_f32(24_000, 1, vec![0.0, 10.0, 20.0, 30.0]).unwrap();
    let mut cur = PlaybackCursor::new(4, 24_000, 48_000);
    cur.rebase_looping(true, 0, 0);

    let mut out = [0.0f32; 10];
    let (n, eof) = cur.render(&clip, &mut out, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (10, false));
    // Notice index 7 interpolates halfway between frame 3 (30.0) and wrapped frame 0 (0.0) = 15.0!
    assert_eq!(out, [0.0, 5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 15.0, 0.0, 5.0]);

    // Simulate a default-device handoff from 48 kHz -> 24 kHz at rolled-back stream frame 4
    // (which corresponds to source frame 2 = 20.0).
    let mut after = [0.0f32; 4];
    let (n2, eof2) = cur.render(&clip, &mut after, render_info(4, 24_000, 1));
    assert_eq!((n2, eof2), (4, false));
    assert_eq!(after, [20.0, 30.0, 0.0, 10.0]);
}

#[test]
fn large_stream_frame_offsets_have_zero_drift() {
    let clip = ramp_stereo(7, 44_100);
    let mut cur = PlaybackCursor::new(7, 44_100, 44_100);
    cur.rebase_looping(true, 0, 0);

    let big = 10_000_000_003u64;
    let mut out = [0.0f32; 4];
    let (n, eof) = cur.render(&clip, &mut out, render_info(big, 44_100, 2));
    assert_eq!((n, eof), (2, false));
    let f0 = (big % 7) as f32;
    let f1 = ((big + 1) % 7) as f32;
    assert_eq!(out, [f0, -f0, f1, -f1]);
}

#[test]
fn rate_half_one_point_five_and_double_render_exact_counts_and_samples() {
    let clip = AudioClip::from_pcm_f32(48_000, 1, vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0]).unwrap();

    // 0.5x: 6 source frames -> 12 output frames with linear midpoints.
    let mut half = PlaybackCursor::new(6, 48_000, 48_000);
    half.rebase_rate(0.5, 0, 0);
    let mut out_half = [0.0f32; 16];
    let (n, eof) = half.render(&clip, &mut out_half, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (12, false));
    assert_eq!(
        &out_half[..12],
        &[0.0, 5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 50.0]
    );
    assert_eq!(half.render(&clip, &mut out_half, render_info(12, 48_000, 1)), (0, true));
    assert_eq!(half.frame_position(0), 0);
    assert_eq!(half.frame_position(5), 2);
    assert_eq!(half.frame_position(11), 5);
    assert_eq!(half.frame_position(12), 6);

    // 1.5x: 6 source frames -> 4 output frames.
    let mut fast = PlaybackCursor::new(6, 48_000, 48_000);
    fast.rebase_rate(1.5, 0, 0);
    let mut out_fast = [0.0f32; 8];
    let (n, eof) = fast.render(&clip, &mut out_fast, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (4, false));
    assert_eq!(&out_fast[..4], &[0.0, 15.0, 30.0, 45.0]);
    assert_eq!(fast.render(&clip, &mut out_fast, render_info(4, 48_000, 1)), (0, true));
    assert_eq!(fast.frame_position(2), 3);
    assert_eq!(fast.frame_position(4), 6);

    // 2.0x: 6 source frames -> 3 output frames.
    let mut dbl = PlaybackCursor::new(6, 48_000, 48_000);
    dbl.rebase_rate(2.0, 0, 0);
    let mut out_dbl = [0.0f32; 8];
    let (n, eof) = dbl.render(&clip, &mut out_dbl, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (3, false));
    assert_eq!(&out_dbl[..3], &[0.0, 20.0, 40.0]);
    assert_eq!(dbl.render(&clip, &mut out_dbl, render_info(3, 48_000, 1)), (0, true));
    assert_eq!(dbl.frame_position(1), 2);
    assert_eq!(dbl.frame_position(3), 6);
}

#[test]
fn rate_cross_seam_linear_interpolation_across_intro_loop_and_outro() {
    // Playable 0..12: intro 0..3, loop 3..7 ([30, 40, 50, 60]), outro 7..12 ([70..110]).
    let samples: Vec<f32> = (0..12).map(|i| (i * 10) as f32).collect();
    let clip = AudioClip::from_pcm_f32(48_000, 1, samples).unwrap();
    let bounds = AudioLoopBounds::new().with_playable_range(0..12).with_loop_range(3..7);

    let mut cur = PlaybackCursor::new(12, 48_000, 48_000);
    cur.rebase_bounds(bounds, 12, 0, 0).unwrap();
    cur.rebase_looping(true, 0, 0);
    cur.rebase_rate(0.5, 0, 0);

    let mut out = [0.0f32; 18];
    let (n, eof) = cur.render(&clip, &mut out, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (18, false));
    // Index 13 is source 6.5: halfway between loop end frame 6 (60.0) and loop start frame 3
    // (30.0) = 45.0 — NOT outro frame 7 (70.0).
    assert_eq!(
        out,
        [
            0.0, 5.0, 10.0, 15.0, 20.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0, 55.0, 60.0, 45.0, 30.0,
            35.0, 40.0, 45.0,
        ]
    );
    assert_eq!(cur.loop_count(13), 0);
    assert_eq!(cur.frame_position(13), 6);
    assert_eq!(cur.loop_count(14), 1);
    assert_eq!(cur.frame_position(14), 3);
    assert_eq!(cur.loop_count(22), 2);
    assert_eq!(cur.frame_position(22), 3);

    // Disabling looping at accepted=20 (clip frame 6, frac 0) transitions seamlessly into outro.
    cur.rebase_looping(false, 20, 18);
    let mut tail = [0.0f32; 16];
    let (n2, eof2) = cur.render(&clip, &mut tail, render_info(20, 48_000, 1));
    assert_eq!((n2, eof2), (12, false));
    assert_eq!(
        &tail[..12],
        &[60.0, 65.0, 70.0, 75.0, 80.0, 85.0, 90.0, 95.0, 100.0, 105.0, 110.0, 110.0]
    );
    assert_eq!(cur.render(&clip, &mut tail, render_info(32, 48_000, 1)), (0, true));

    // Verify 1.5x cross-seam interpolation and loop wrap counts on the same intro/loop/outro.
    cur.reset_to(0, 48_000, false);
    cur.rebase_looping(true, 0, 0);
    cur.rebase_rate(1.5, 0, 0);
    let mut fast = [0.0f32; 9];
    let (n3, eof3) = cur.render(&clip, &mut fast, render_info(0, 48_000, 1));
    assert_eq!((n3, eof3), (9, false));
    // Index 7 is source 10.5 (frame 6 -> wrapped frame 3 = 45.0).
    assert_eq!(fast, [0.0, 15.0, 30.0, 45.0, 60.0, 35.0, 50.0, 45.0, 40.0]);
    assert_eq!(cur.loop_count(4), 0);
    assert_eq!(cur.loop_count(5), 1);
    assert_eq!(cur.loop_count(8), 2);
}

#[test]
fn live_rebase_rate_preserves_sub_frame_phase_and_rollback() {
    let samples: Vec<f32> = (0..10).map(|i| (i * 10) as f32).collect();
    let clip = AudioClip::from_pcm_f32(48_000, 1, samples).unwrap();
    let mut cur = PlaybackCursor::new(10, 48_000, 48_000);
    cur.rebase_rate(0.5, 0, 0);

    let mut first = [0.0f32; 3];
    assert_eq!(cur.render(&clip, &mut first, render_info(0, 48_000, 1)), (3, false));
    assert_eq!(first, [0.0, 5.0, 10.0]);

    // Stream frame 3 sits at source position 1.5 (clip_start=1, frac=0.5). Changing to 1.0x must
    // preserve that 0.5 sub-frame phase with zero jump or dropped sample.
    cur.rebase_rate(1.0, 3, 1);
    let mut after = [0.0f32; 3];
    assert_eq!(cur.render(&clip, &mut after, render_info(3, 48_000, 1)), (3, false));
    assert_eq!(after, [15.0, 25.0, 35.0]);

    // Roll back across the rate-change boundary to heard=1: must replay seamlessly.
    let mut replay = [0.0f32; 5];
    assert_eq!(cur.render(&clip, &mut replay, render_info(1, 48_000, 1)), (5, false));
    assert_eq!(replay, [5.0, 10.0, 15.0, 25.0, 35.0]);
}

#[test]
fn gain_envelope_ramping_and_rollback_determinism() {
    let clip = AudioClip::from_pcm_f32(48_000, 2, vec![1.0; 600 * 2]).unwrap();
    let mut cur = PlaybackCursor::with_gain(600, 48_000, 48_000, 1.0, false);

    let mut pre = [0.0f32; 10 * 2];
    assert_eq!(cur.render(&clip, &mut pre, render_info(0, 48_000, 2)), (10, false));
    assert!(pre.iter().all(|&s| s == 1.0));

    // 5 ms de-click ramp at 48 kHz = 240 frames anchored at stream frame 10 by the next render.
    cur.queue_volume(0.0, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 0);

    let mut ramp = [0.0f32; 250 * 2];
    assert_eq!(cur.render(&clip, &mut ramp, render_info(10, 48_000, 2)), (250, false));
    let mut prev = 1.0f32;
    let max_step = 1.0 / 240.0 + 1e-5;
    for i in 0..240 {
        let l = ramp[i * 2];
        let r = ramp[i * 2 + 1];
        assert_eq!(l, r);
        assert!(l <= prev, "ramp not monotonic at frame {i}: {l} > {prev}");
        assert!(prev - l <= max_step, "step too large at frame {i}: {}", prev - l);
        prev = l;
    }
    assert_eq!(ramp[239 * 2], 0.0);
    assert!(ramp[240 * 2..].iter().all(|&s| s == 0.0));

    // Rollback across start_frame=10 replays identical values bit-for-bit.
    let mut replay = [0.0f32; 14 * 2];
    assert_eq!(cur.render(&clip, &mut replay, render_info(6, 48_000, 2)), (14, false));
    assert!(replay[..4 * 2].iter().all(|&s| s == 1.0));
    assert_eq!(&replay[4 * 2..], &ramp[..10 * 2]);

    // Duration::ZERO snaps immediately on the next render quantum.
    cur.queue_volume(0.4, GainTransition::Linear(Duration::ZERO), false, 260);
    let mut snapped = [0.0f32; 4];
    assert_eq!(cur.render(&clip, &mut snapped, render_info(260, 48_000, 2)), (2, false));
    assert!(snapped.iter().all(|&s| (s - 0.4).abs() < 1e-6));

    // Resetting stream frame to 0 (flush/seek) snaps to target rather than reverting to `from_gain`.
    cur.queue_volume(0.8, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 260);
    cur.reset_to(0, 48_000, false);
    let mut post_reset = [0.0f32; 4];
    assert_eq!(cur.render(&clip, &mut post_reset, render_info(0, 48_000, 2)), (2, false));
    assert!(post_reset.iter().all(|&s| (s - 0.8).abs() < 1e-6));
}

#[test]
fn gain_envelope_preserves_unheard_history_across_retarget_and_rollback() {
    let clip = AudioClip::from_pcm_f32(48_000, 1, vec![1.0; 600]).unwrap();
    let mut cur = PlaybackCursor::with_gain(600, 48_000, 48_000, 1.0, false);

    // Start 1.0 -> 0.0 fade over 240 frames at stream frame 0, render 0..120.
    cur.queue_volume(0.0, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 0);
    let mut first_half = [0.0f32; 120];
    assert_eq!(cur.render(&clip, &mut first_half, render_info(0, 48_000, 1)), (120, false));
    assert!((first_half[60] - (1.0 - 61.0 / 240.0)).abs() < 1e-5);
    assert!((first_half[119] - 0.5).abs() < 1e-6);

    // Retarget to 0.8 at stream frame 120 while heard=0 (keeping seg0 unheard history intact).
    cur.queue_volume(0.8, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 0);
    let mut second_half = [0.0f32; 60];
    assert_eq!(cur.render(&clip, &mut second_half, render_info(120, 48_000, 1)), (60, false));
    assert!((second_half[0] - (0.5 + 0.3 / 240.0)).abs() < 1e-5);

    // Roll back to stream frame 60: must replay ~0.746 from the earlier fade, then cross into 0.5->0.8!
    let mut replay = [0.0f32; 80];
    assert_eq!(cur.render(&clip, &mut replay, render_info(60, 48_000, 1)), (80, false));
    assert_eq!(&replay[..60], &first_half[60..120]);
    assert_eq!(&replay[60..80], &second_half[..20]);
}

#[test]
fn rational_resampling_44100_to_48000_emits_exact_160_frames_without_slip() {
    let clip = ramp_mono(147, 44_100);
    let mut cur = PlaybackCursor::new(147, 44_100, 48_000);

    let mut out = [0.0f32; 200];
    let (n, eof) = cur.render(&clip, &mut out, render_info(0, 48_000, 1));
    assert_eq!((n, eof), (160, false));
    assert_eq!(cur.render(&clip, &mut out, render_info(160, 48_000, 1)), (0, true));
    assert_eq!(cur.frame_position(159), 146);
    assert_eq!(cur.frame_position(160), 147);

    // Zero loop/position slip after 10,000 exact loops (1,600,000 output frames).
    cur.rebase_looping(true, 0, 0);
    assert_eq!(cur.frame_position(160 * 10_000), 0);
    assert_eq!(cur.loop_count(160 * 10_000), 10_000);

    // 0.5x on the same 147-frame 44.1 -> 48 kHz clip emits exact 320 frames.
    let mut half = PlaybackCursor::new(147, 44_100, 48_000);
    half.rebase_rate(0.5, 0, 0);
    let mut out_half = [0.0f32; 400];
    assert_eq!(half.render(&clip, &mut out_half, render_info(0, 48_000, 1)), (320, false));
    assert_eq!(half.render(&clip, &mut out_half, render_info(320, 48_000, 1)), (0, true));

    // Mid-clip 1x -> 2x rebase after 2 accepted frames (exact phase 1 + 67/80) must emit exact
    // 2 + 79 = 81 frames total without Q32.32 remainder truncation to 82.
    let mut rebased = PlaybackCursor::new(147, 44_100, 48_000);
    let mut head = [0.0f32; 2];
    assert_eq!(rebased.render(&clip, &mut head, render_info(0, 48_000, 1)), (2, false));
    rebased.queue_rate(2.0, 0);
    let mut tail = [0.0f32; 100];
    assert_eq!(rebased.render(&clip, &mut tail, render_info(2, 48_000, 1)), (79, false));
    assert_eq!(rebased.render(&clip, &mut tail, render_info(81, 48_000, 1)), (0, true));
    assert_eq!(rebased.frame_position(81), 147);
}

#[test]
fn draining_rate_change_rebases_active_gain_fade_without_snapping() {
    let clip = AudioClip::from_pcm_f32(48_000, 1, vec![1.0; 200]).unwrap();
    let mut cur = PlaybackCursor::with_gain(200, 48_000, 48_000, 1.0, false);

    // Active 240-frame fade 1.0 -> 0.0 starting at stream frame 0.
    cur.queue_volume(0.0, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 0);
    let mut initial = [0.0f32; 120];
    assert_eq!(cur.render(&clip, &mut initial, render_info(0, 48_000, 1)), (120, false));

    // Restart from heard=60 during Draining: stream frame 0 must continue the fade from frame 60.
    assert!(cur.reset_for_rate_while_draining(2.0, 60, 48_000));
    let mut restarted = [0.0f32; 10];
    assert_eq!(cur.render(&clip, &mut restarted, render_info(0, 48_000, 1)), (10, false));
    for (i, &s) in restarted.iter().enumerate() {
        let expected = 1.0 - ((61 + i) as f32) / 240.0;
        assert!((s - expected).abs() < 1e-5, "frame {i}: got {s}, expected {expected}");
    }
}

#[test]
fn rapid_live_rate_changes_never_evict_unheard_segments() {
    let clip = ramp_mono(500, 48_000);
    let mut cur = PlaybackCursor::new(500, 48_000, 48_000);

    // Apply 12 live rate changes while heard=0 (exceeding the old fixed 8-segment capacity).
    for i in 1..=12u64 {
        cur.rebase_rate(1.0 + (i as f32) * 0.25, i * 10, 0);
    }

    // Earliest unheard segment (stream_start=0, rate=1.0) is still preserved for rollback/position.
    assert_eq!(cur.frame_position(5), 5);
    let mut early = [0.0f32; 4];
    assert_eq!(cur.render(&clip, &mut early, render_info(5, 48_000, 1)), (4, false));
    assert_eq!(early, [5.0, 6.0, 7.0, 8.0]);

    // Pruning behind heard=100 preserves exact position at 100 and later.
    let pos_at_100 = cur.frame_position(100);
    cur.rebase_rate(2.0, 130, 100);
    assert_eq!(cur.frame_position(100), pos_at_100);
}
