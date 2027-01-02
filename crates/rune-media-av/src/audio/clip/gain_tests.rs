use super::bounds::PlaybackCursor;
use super::gain::{DEFAULT_DECLICK_RAMP, GainTransition};
use super::{AudioClip, AudioClipPlayer};
use crate::audio::AudioRenderInfo;
use std::time::Duration;

fn dc_mono(frames: usize, rate: u32) -> AudioClip {
    AudioClip::from_pcm_f32(rate, 1, vec![1.0; frames]).unwrap()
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
fn exponential_ramp_hits_geometric_midpoint_and_exact_zero_endpoints() {
    let clip = dc_mono(2_000, 48_000);
    let mut cur = PlaybackCursor::with_gain(2_000, 48_000, 48_000, 1.0, false);

    // 1.0 -> 0.01 over 10 ms (480 frames at 48 kHz): exact Web Audio formula g_from * (g_to/g_from)^t.
    cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut ramp = [0.0f32; 500];
    assert_eq!(cur.render(&clip, &mut ramp, render_info(0, 48_000, 1)), (500, false));

    // Exact geometric midpoint sqrt(1.0 * 0.01) = 0.1 at t = 0.5 (step 240 -> frame 239).
    assert!((ramp[239] - 0.1).abs() < 1e-6, "midpoint={}, expected 0.1", ramp[239]);
    assert!((cur.envelope_gain(240) - 0.1).abs() < 1e-6);
    assert!((cur.effective_gain(240) - 0.1).abs() < 1e-6);

    // Quarter and three-quarter points follow exact geometric progression.
    let expected_q1 = 0.01_f64.powf(0.25) as f32;
    let expected_q3 = 0.01_f64.powf(0.75) as f32;
    assert!((ramp[119] - expected_q1).abs() < 1e-6, "q1={}, expected {expected_q1}", ramp[119]);
    assert!((ramp[359] - expected_q3).abs() < 1e-6, "q3={}, expected {expected_q3}", ramp[359]);

    // Strictly monotonic and settles to exact 0.01 at step 480 (frame 479) and afterward.
    for i in 1..480 {
        assert!(
            ramp[i] < ramp[i - 1],
            "not strictly decreasing at {i}: {} >= {}",
            ramp[i],
            ramp[i - 1]
        );
    }
    assert_eq!(ramp[479], 0.01);
    assert!(ramp[480..].iter().all(|&s| s == 0.01));
    assert_eq!(cur.envelope_gain(480), 0.01);

    // Fade-out 1.0 -> 0.0: smooth perceptual decay with exact 0.0 endpoint (zero -80 dBFS DC leak).
    let mut cur_out = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 1.0, false);
    cur_out.queue_volume(0.0, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut out = [0.0f32; 500];
    assert_eq!(cur_out.render(&clip, &mut out, render_info(0, 48_000, 1)), (500, false));
    assert!(out[0] < 1.0 && out[0] > 0.9);
    // Through -80 dBFS (1e-4) floor, midpoint is ~0.0099 (~-40 dB), much quieter than linear 0.5.
    assert!(out[239] > 0.009 && out[239] < 0.011, "fade-out midpoint={}", out[239]);
    for i in 1..480 {
        assert!(out[i] <= out[i - 1], "fade-out rose at {i}: {} > {}", out[i], out[i - 1]);
    }
    assert_eq!(out[479], 0.0, "fade-out must reach exact 0.0 without DC leak");
    assert!(out[480..].iter().all(|&s| s == 0.0));
    assert_eq!(cur_out.envelope_gain(480), 0.0);

    // Fade-in 0.0 -> 1.0: symmetric perceptual curve starting from exact 0.0 and reaching exact 1.0.
    let mut cur_in = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 0.0, false);
    cur_in.queue_volume(1.0, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut fade_in = [0.0f32; 500];
    assert_eq!(cur_in.render(&clip, &mut fade_in, render_info(0, 48_000, 1)), (500, false));
    assert_eq!(cur_in.envelope_gain(0), 0.0);
    assert!(fade_in[0] > 0.0 && fade_in[0] < 1e-4, "fade-in start={}", fade_in[0]);
    assert!(fade_in[239] > 0.009 && fade_in[239] < 0.011, "fade-in midpoint={}", fade_in[239]);
    for i in 1..480 {
        assert!(
            fade_in[i] >= fade_in[i - 1],
            "fade-in dropped at {i}: {} < {}",
            fade_in[i],
            fade_in[i - 1]
        );
    }
    assert_eq!(fade_in[479], 1.0);
    assert!(fade_in[480..].iter().all(|&s| s == 1.0));

    // Sub-floor endpoints (both < 1e-4) fall back cleanly to linear interpolation without NaN.
    let mut cur_sub = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 0.0, false);
    cur_sub.queue_volume(5e-5, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut sub = [0.0f32; 480];
    assert_eq!(cur_sub.render(&clip, &mut sub, render_info(0, 48_000, 1)), (480, false));
    assert!(sub.iter().all(|s| s.is_finite()));
    assert!((sub[239] - 2.5e-5).abs() < 1e-7);
    assert_eq!(sub[479], 5e-5);
}

#[test]
fn target_curve_follows_rc_decay_and_settles_to_exact_target() {
    let total = 7_000;
    let clip = dc_mono(total, 48_000);
    let mut cur = PlaybackCursor::with_gain(total as u64, 48_000, 48_000, 1.0, false);

    // 1.0 -> 0.0 with tau = 10 ms (480 frames at 48 kHz).
    // settle_frames = ceil(ln(1e6) * 480.0) = 6632.
    cur.queue_volume(0.0, GainTransition::Target(Duration::from_millis(10)), false, 0);
    let mut out = vec![0.0f32; total];
    assert_eq!(cur.render(&clip, &mut out, render_info(0, 48_000, 1)), (total, false));

    let exp_m1 = (-1.0_f64).exp() as f32;
    let exp_m2 = (-2.0_f64).exp() as f32;
    assert!((out[479] - exp_m1).abs() < 1e-6, "1*tau={}, expected {exp_m1}", out[479]);
    assert!((out[959] - exp_m2).abs() < 1e-6, "2*tau={}, expected {exp_m2}", out[959]);
    assert!((cur.envelope_gain(480) - exp_m1).abs() < 1e-6);
    assert!((cur.envelope_gain(960) - exp_m2).abs() < 1e-6);

    for i in 1..6_632 {
        assert!(out[i] <= out[i - 1], "RC decay rose at {i}: {} > {}", out[i], out[i - 1]);
    }
    // Still slightly positive on the frame before settle, then exact 0.0 from settle_frames onward.
    assert!(out[6_630] > 0.0 && out[6_630] < 2e-6, "pre-settle={}", out[6_630]);
    assert_eq!(out[6_631], 0.0);
    assert!(out[6_632..].iter().all(|&s| s == 0.0));
    assert_eq!(cur.envelope_gain(6_632), 0.0);

    // Upward RC approach: 0.2 -> 0.8 with tau = 10 ms.
    let mut cur_up = PlaybackCursor::with_gain(total as u64, 48_000, 48_000, 0.2, false);
    cur_up.queue_volume(0.8, GainTransition::Target(Duration::from_millis(10)), false, 0);
    let mut up = vec![0.0f32; total];
    assert_eq!(cur_up.render(&clip, &mut up, render_info(0, 48_000, 1)), (total, false));
    let expected_up_1 = (0.8 - 0.6 * (-1.0_f64).exp()) as f32;
    let expected_up_2 = (0.8 - 0.6 * (-2.0_f64).exp()) as f32;
    assert!((up[479] - expected_up_1).abs() < 1e-6);
    assert!((up[959] - expected_up_2).abs() < 1e-6);
    assert_eq!(up[6_631], 0.8);
    assert!(up[6_632..].iter().all(|&s| s == 0.8));

    // Duration::ZERO snaps immediately on the next live quantum for both Target and Exponential.
    let short_clip = dc_mono(64, 48_000);
    let mut cur_snap = PlaybackCursor::with_gain(64, 48_000, 48_000, 0.2, false);
    let mut pre = [0.0f32; 8];
    assert_eq!(cur_snap.render(&short_clip, &mut pre, render_info(0, 48_000, 1)), (8, false));
    assert!(pre.iter().all(|&s| s == 0.2));
    cur_snap.queue_volume(0.35, GainTransition::Target(Duration::ZERO), false, 8);
    let mut snap_tgt = [0.0f32; 8];
    assert_eq!(cur_snap.render(&short_clip, &mut snap_tgt, render_info(8, 48_000, 1)), (8, false));
    assert!(snap_tgt.iter().all(|&s| s == 0.35));
    cur_snap.queue_volume(0.75, GainTransition::Exponential(Duration::ZERO), false, 16);
    let mut snap_exp = [0.0f32; 8];
    assert_eq!(cur_snap.render(&short_clip, &mut snap_exp, render_info(16, 48_000, 1)), (8, false));
    assert!(snap_exp.iter().all(|&s| s == 0.75));
}

#[test]
fn muted_playback_advances_volume_ramps_silently_in_both_directions() {
    let clip = dc_mono(2_000, 48_000);

    // Direction 1: start unmuted, mute mid-ramp, stay muted while volume continues advancing, then
    // unmute and verify volume kept advancing silently without pausing or snapping.
    let mut cur = PlaybackCursor::with_gain(2_000, 48_000, 48_000, 1.0, false);
    cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(20)), false, 0);

    // Frames 0..240 (unmuted): 1.0 -> 0.01^(1/4).
    let mut seg1 = [0.0f32; 240];
    assert_eq!(cur.render(&clip, &mut seg1, render_info(0, 48_000, 1)), (240, false));
    let expected_q1 = 0.01_f64.powf(0.25) as f32;
    assert!((seg1[239] - expected_q1).abs() < 1e-6);
    assert!((cur.envelope_gain(240) - expected_q1).abs() < 1e-6);
    assert!((cur.effective_gain(240) - expected_q1).abs() < 1e-6);

    // Mute at frame 240 (5 ms = 240-frame linear de-click fade on independent mute track).
    cur.queue_muted(true, DEFAULT_DECLICK_RAMP, false, 240);
    let mut seg2 = [0.0f32; 240];
    assert_eq!(cur.render(&clip, &mut seg2, render_info(240, 48_000, 1)), (240, false));
    // Halfway through mute fade (frame 359): mute = 0.5, vol = 0.01^(360/960).
    let expected_vol_360 = 0.01_f64.powf(360.0 / 960.0) as f32;
    assert!((seg2[119] - expected_vol_360 * 0.5).abs() < 1e-5);
    assert_eq!(seg2[239], 0.0);

    // Frames 480..720: fully muted (O(1) bulk zero), while volume ramp silently crosses 0.5 -> 0.75.
    let mut seg3 = [1.0f32; 240];
    assert_eq!(cur.render(&clip, &mut seg3, render_info(480, 48_000, 1)), (240, false));
    assert!(seg3.iter().all(|&s| s == 0.0));
    assert!((cur.envelope_gain(480) - 0.1).abs() < 1e-6);
    assert_eq!(cur.effective_gain(480), 0.0);
    let expected_q3 = 0.01_f64.powf(0.75) as f32;
    assert!((cur.envelope_gain(720) - expected_q3).abs() < 1e-6);
    assert_eq!(cur.effective_gain(720), 0.0);

    // Unmute at frame 720 (240-frame fade 0.0 -> 1.0 while volume finishes 720..960 to 0.01).
    cur.queue_muted(false, DEFAULT_DECLICK_RAMP, false, 720);
    let mut seg4 = [0.0f32; 280];
    assert_eq!(cur.render(&clip, &mut seg4, render_info(720, 48_000, 1)), (280, false));
    let expected_vol_840 = 0.01_f64.powf(840.0 / 960.0) as f32;
    assert!((seg4[119] - expected_vol_840 * 0.5).abs() < 1e-5);
    assert!((seg4[239] - 0.01).abs() < 1e-6);
    assert!(seg4[240..].iter().all(|&s| s == 0.01));
    assert_eq!(cur.envelope_gain(960), 0.01);
    assert_eq!(cur.effective_gain(960), 0.01);

    // Direction 2: start ALREADY muted, queue an exponential ramp, advance half the ramp silently,
    // then unmute and confirm the ramp continued from the midpoint rather than stuck at 1.0.
    let mut muted_cur = PlaybackCursor::with_gain(2_000, 48_000, 48_000, 1.0, true);
    muted_cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    assert_eq!(muted_cur.volume(), 0.01);

    let mut silent_half = [1.0f32; 240];
    assert_eq!(muted_cur.render(&clip, &mut silent_half, render_info(0, 48_000, 1)), (240, false));
    assert!(silent_half.iter().all(|&s| s == 0.0));
    assert!((muted_cur.envelope_gain(240) - 0.1).abs() < 1e-6);
    assert_eq!(muted_cur.effective_gain(240), 0.0);

    // Unmute instantly (Duration::ZERO) at frame 240: frame 240 resumes right after midpoint 0.1.
    muted_cur.queue_muted(false, Duration::ZERO, false, 240);
    let mut audible_half = [0.0f32; 260];
    assert_eq!(
        muted_cur.render(&clip, &mut audible_half, render_info(240, 48_000, 1)),
        (260, false)
    );
    let expected_step_241 = 0.01_f64.powf(241.0 / 480.0) as f32;
    assert!(
        (audible_half[0] - expected_step_241).abs() < 1e-6,
        "unmuted frame 240={}, expected {expected_step_241}",
        audible_half[0]
    );
    assert_eq!(audible_half[239], 0.01);
    assert!(audible_half[240..].iter().all(|&s| s == 0.01));
    assert_eq!(muted_cur.effective_gain(480), 0.01);
}

#[test]
fn pause_rollback_and_draining_rate_rebase_preserve_exact_curve_continuity() {
    let clip = dc_mono(1_000, 48_000);

    // 1) Pause/underrun rollback across an exponential ramp retargeted mid-flight into a Target
    // decay replays identical bit-for-bit samples.
    let mut cur = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 1.0, false);
    cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut first = [0.0f32; 200];
    assert_eq!(cur.render(&clip, &mut first, render_info(0, 48_000, 1)), (200, false));

    cur.queue_volume(0.8, GainTransition::Target(Duration::from_millis(10)), false, 0);
    let mut second = [0.0f32; 100];
    assert_eq!(cur.render(&clip, &mut second, render_info(200, 48_000, 1)), (100, false));
    assert!(second[0] > first[199], "target retarget should begin rising from first[199]");

    let mut replay = [0.0f32; 100];
    assert_eq!(cur.render(&clip, &mut replay, render_info(150, 48_000, 1)), (100, false));
    assert_eq!(&replay[..50], &first[150..200]);
    assert_eq!(&replay[50..100], &second[..50]);

    // 2) Draining set_rate(2.0) rebase preserves exact Exponential curve continuity via step_offset.
    let mut exp_cur = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 1.0, false);
    exp_cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut pre_exp = [0.0f32; 200];
    assert_eq!(exp_cur.render(&clip, &mut pre_exp, render_info(0, 48_000, 1)), (200, false));

    assert!(exp_cur.reset_for_rate_while_draining(2.0, 100, 48_000));
    // While awaiting_flush, envelope_gain reports the exact last heard gain (frame 99 -> step 100).
    assert_eq!(exp_cur.envelope_gain(100), pre_exp[99]);

    let mut post_exp = [0.0f32; 400];
    assert_eq!(exp_cur.render(&clip, &mut post_exp, render_info(0, 48_000, 1)), (400, false));
    assert_eq!(&post_exp[..100], &pre_exp[100..200]);
    // Step 100 + 140 = 240 (exact geometric midpoint 0.1) lands at post-rebase frame 139.
    assert!((post_exp[139] - 0.1).abs() < 1e-6, "rebased midpoint={}", post_exp[139]);
    // Step 100 + 380 = 480 (exact end 0.01) lands at post-rebase frame 379.
    assert_eq!(post_exp[379], 0.01);
    assert!(post_exp[380..].iter().all(|&s| s == 0.01));

    // 3) Draining set_rate(2.0) rebase preserves exact Target RC curve continuity via step_offset.
    let mut tgt_cur = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 1.0, false);
    tgt_cur.queue_volume(0.0, GainTransition::Target(Duration::from_millis(10)), false, 0);
    let mut pre_tgt = [0.0f32; 200];
    assert_eq!(tgt_cur.render(&clip, &mut pre_tgt, render_info(0, 48_000, 1)), (200, false));

    assert!(tgt_cur.reset_for_rate_while_draining(2.0, 100, 48_000));
    assert_eq!(tgt_cur.envelope_gain(100), pre_tgt[99]);

    let mut post_tgt = [0.0f32; 400];
    assert_eq!(tgt_cur.render(&clip, &mut post_tgt, render_info(0, 48_000, 1)), (400, false));
    assert_eq!(&post_tgt[..100], &pre_tgt[100..200]);
    // Step 100 + 380 = 480 (1 * tau) lands at post-rebase frame 379.
    let exp_m1 = (-1.0_f64).exp() as f32;
    assert!(
        (post_tgt[379] - exp_m1).abs() < 1e-6,
        "rebased 1*tau={}, expected {exp_m1}",
        post_tgt[379]
    );
}

#[test]
fn player_exponential_target_and_gain_accessors_smoke() {
    let clip = dc_mono(1_000, 48_000);
    let player = AudioClipPlayer::open_silent(clip).unwrap();

    assert_eq!(player.volume(), 1.0);
    assert_eq!(player.envelope_gain(), 1.0);
    assert_eq!(player.effective_gain(), 1.0);

    // Paused calls snap immediately and keep configured target vs mute state distinct.
    player.set_volume_exponential(0.25, Duration::from_millis(20));
    assert_eq!(player.volume(), 0.25);
    assert_eq!(player.envelope_gain(), 0.25);
    assert_eq!(player.effective_gain(), 0.25);

    player.set_muted(true);
    assert_eq!(player.volume(), 0.25);
    assert_eq!(player.envelope_gain(), 0.25);
    assert_eq!(player.effective_gain(), 0.0);

    player.set_volume_target(0.6, Duration::from_millis(15));
    assert_eq!(player.volume(), 0.6);
    assert_eq!(player.envelope_gain(), 0.6);
    assert_eq!(player.effective_gain(), 0.0);

    // Non-finite inputs are ignored; out-of-range finite inputs clamp to 0.0..=1.0.
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        player.set_volume_exponential(invalid, Duration::from_millis(10));
        player.set_volume_target(invalid, Duration::from_millis(10));
        assert_eq!(player.volume(), 0.6);
        assert_eq!(player.envelope_gain(), 0.6);
    }

    player.set_volume_exponential(-0.5, Duration::ZERO);
    assert_eq!(player.volume(), 0.0);
    assert_eq!(player.envelope_gain(), 0.0);

    player.set_volume_target(2.5, Duration::ZERO);
    assert_eq!(player.volume(), 1.0);
    assert_eq!(player.envelope_gain(), 1.0);
    assert_eq!(player.effective_gain(), 0.0);

    player.set_muted(false);
    assert_eq!(player.effective_gain(), 1.0);
}

#[test]
fn heard_gain_preserves_prior_audible_value_at_zero_duration_transition_boundary() {
    let clip = dc_mono(500, 48_000);

    // 1) Pruning at `start_frame == heard` after a live Duration::ZERO snap must keep reporting
    // the last audible gain before the snap until at least one post-snap frame is heard.
    let mut cur = PlaybackCursor::with_gain(500, 48_000, 48_000, 1.0, false);
    let mut head = [0.0f32; 100];
    assert_eq!(cur.render(&clip, &mut head, render_info(0, 48_000, 1)), (100, false));
    assert!(head.iter().all(|&s| s == 1.0));

    cur.queue_volume(0.25, GainTransition::Linear(Duration::ZERO), false, 100);
    let mut snap_buf = [0.0f32; 20];
    assert_eq!(cur.render(&clip, &mut snap_buf, render_info(100, 48_000, 1)), (20, false));
    assert!(snap_buf.iter().all(|&s| s == 0.25));
    assert_eq!(cur.envelope_gain(100), 1.0);
    assert_eq!(cur.effective_gain(100), 1.0);

    // Trigger prune_before(100) via a subsequent live queue call while heard is still 100.
    cur.queue_volume(0.8, GainTransition::Linear(DEFAULT_DECLICK_RAMP), false, 100);
    assert_eq!(cur.envelope_gain(100), 1.0);
    assert_eq!(cur.effective_gain(100), 1.0);
    assert_eq!(cur.envelope_gain(101), 0.25);

    // Same boundary invariant on the independent mute track.
    let mut mute_cur = PlaybackCursor::with_gain(500, 48_000, 48_000, 1.0, false);
    let mut m_head = [0.0f32; 100];
    assert_eq!(mute_cur.render(&clip, &mut m_head, render_info(0, 48_000, 1)), (100, false));
    mute_cur.queue_muted(true, Duration::ZERO, false, 100);
    let mut m_snap = [1.0f32; 20];
    assert_eq!(mute_cur.render(&clip, &mut m_snap, render_info(100, 48_000, 1)), (20, false));
    assert!(m_snap.iter().all(|&s| s == 0.0));
    mute_cur.queue_muted(false, DEFAULT_DECLICK_RAMP, false, 100);
    assert_eq!(mute_cur.effective_gain(100), 1.0);
    assert_eq!(mute_cur.effective_gain(101), 0.0);

    // 2) Rebase during Draining with a pending Duration::ZERO snap preserves the pre-snap audible
    // gain while awaiting_flush, then transitions to the snapped gain once rendered and heard.
    let mut drain_cur = PlaybackCursor::with_gain(500, 48_000, 48_000, 1.0, false);
    let mut d_head = [0.0f32; 100];
    assert_eq!(drain_cur.render(&clip, &mut d_head, render_info(0, 48_000, 1)), (100, false));
    drain_cur.queue_volume(0.25, GainTransition::Exponential(Duration::ZERO), false, 100);
    assert!(drain_cur.reset_for_rate_while_draining(2.0, 100, 48_000));
    assert_eq!(drain_cur.envelope_gain(100), 1.0);
    assert_eq!(drain_cur.effective_gain(100), 1.0);

    let mut d_post = [0.0f32; 10];
    assert_eq!(drain_cur.render(&clip, &mut d_post, render_info(0, 48_000, 1)), (10, false));
    assert!(d_post.iter().all(|&s| s == 0.25));
    assert_eq!(drain_cur.envelope_gain(0), 1.0);
    assert_eq!(drain_cur.envelope_gain(1), 0.25);

    // 3) Pre-frame-0 live Duration::ZERO snap preserves initial gain at heard == 0.
    let mut zero_cur = PlaybackCursor::with_gain(500, 48_000, 48_000, 1.0, false);
    zero_cur.queue_volume(0.25, GainTransition::Target(Duration::ZERO), false, 0);
    let mut z_out = [0.0f32; 16];
    assert_eq!(zero_cur.render(&clip, &mut z_out, render_info(0, 48_000, 1)), (16, false));
    assert!(z_out.iter().all(|&s| s == 0.25));
    assert_eq!(zero_cur.envelope_gain(0), 1.0);
    assert_eq!(zero_cur.envelope_gain(1), 0.25);
}

#[test]
fn rapid_volume_retargets_while_muted_bulk_zero_and_unmute_at_exact_curve_level() {
    let clip = dc_mono(3_000, 48_000);
    let mut cur = PlaybackCursor::with_gain(3_000, 48_000, 48_000, 1.0, true);

    // Accumulate 200 rapid live volume retargets while muted and heard == 0 (unpruned history).
    let mut scratch = [1.0f32; 8];
    for i in 0..200u64 {
        let target = if i % 2 == 0 { 0.8 } else { 0.2 };
        let transition = match i % 3 {
            0 => GainTransition::Linear(Duration::from_millis(5)),
            1 => GainTransition::Exponential(Duration::from_millis(10)),
            _ => GainTransition::Target(Duration::from_millis(4)),
        };
        cur.queue_volume(target, transition, false, 0);
        assert_eq!(cur.render(&clip, &mut scratch, render_info(i * 8, 48_000, 1)), (8, false));
        assert!(scratch.iter().all(|&s| s == 0.0), "audible leak during muted retarget {i}");
    }

    // Anchor a final 10 ms (480-frame) exponential ramp to 0.01 at stream frame 1600.
    let start_gain = cur.envelope_gain(1_600);
    assert!(start_gain > 0.1 && start_gain <= 1.0, "unexpected start_gain={start_gain}");
    cur.queue_volume(0.01, GainTransition::Exponential(Duration::from_millis(10)), false, 0);
    let mut silent_half = [1.0f32; 240];
    assert_eq!(cur.render(&clip, &mut silent_half, render_info(1_600, 48_000, 1)), (240, false));
    assert!(silent_half.iter().all(|&s| s == 0.0));

    // Roll back and bulk-zero across all 200 volume segment boundaries in one quantum.
    let mut full_rollback = vec![1.0f32; 1_840];
    assert_eq!(cur.render(&clip, &mut full_rollback, render_info(0, 48_000, 1)), (1_840, false));
    assert!(full_rollback.iter().all(|&s| s == 0.0));
    assert_eq!(cur.effective_gain(1_840), 0.0);

    // At frame 1840 (midpoint of 1600..2080), envelope_gain equals exact geometric midpoint.
    let expected_mid = (f64::from(start_gain) * 0.01_f64).sqrt() as f32;
    assert!(
        (cur.envelope_gain(1_840) - expected_mid).abs() < 1e-6,
        "midpoint={}, expected {expected_mid}",
        cur.envelope_gain(1_840)
    );

    // Unmute at frame 1840 and confirm playback resumes directly on the exact exponential curve.
    cur.queue_muted(false, Duration::ZERO, false, 1_840);
    let mut post_unmute = [0.0f32; 260];
    assert_eq!(cur.render(&clip, &mut post_unmute, render_info(1_840, 48_000, 1)), (260, false));
    let expected_step_241 =
        (f64::from(start_gain) * (0.01_f64 / f64::from(start_gain)).powf(241.0 / 480.0)) as f32;
    assert!(
        (post_unmute[0] - expected_step_241).abs() < 1e-6,
        "post_unmute[0]={}, expected {expected_step_241}",
        post_unmute[0]
    );
    assert_eq!(post_unmute[239], 0.01);
    assert!(post_unmute[240..].iter().all(|&s| s == 0.01));
    assert_eq!(cur.effective_gain(2_080), 0.01);

    // Mid-quantum mute settle fast path: mute-out 0..240 followed by many volume retargets in
    // 240..500 must fade smoothly over 0..240 and zero cleanly across 240..500 on full rollback.
    let mut settle_cur = PlaybackCursor::with_gain(1_000, 48_000, 48_000, 1.0, false);
    settle_cur.queue_muted(true, DEFAULT_DECLICK_RAMP, false, 0);
    let mut mute_tail = [0.0f32; 240];
    assert_eq!(settle_cur.render(&clip, &mut mute_tail, render_info(0, 48_000, 1)), (240, false));
    for i in 0..20u64 {
        settle_cur.queue_volume(
            if i % 2 == 0 { 0.9 } else { 0.1 },
            GainTransition::Exponential(Duration::from_millis(5)),
            false,
            0,
        );
        let mut s = [1.0f32; 13];
        assert_eq!(
            settle_cur.render(&clip, &mut s, render_info(240 + i * 13, 48_000, 1)),
            (13, false)
        );
        assert!(s.iter().all(|&x| x == 0.0));
    }
    let mut combined = [1.0f32; 500];
    assert_eq!(settle_cur.render(&clip, &mut combined, render_info(0, 48_000, 1)), (500, false));
    assert_eq!(&combined[..240], &mute_tail[..]);
    assert!(combined[240..].iter().all(|&s| s == 0.0));
}
