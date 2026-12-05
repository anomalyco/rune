use super::bounds::PlaybackCursor;
use super::{AudioClip, AudioClipError, AudioLoopBounds};
use crate::audio::AudioRenderInfo;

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
