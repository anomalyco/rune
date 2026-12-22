//! Deterministic tests for atlas-level animated image pause/resume (`ImageAtlas::set_animated_images_paused`).

use std::sync::Arc;

use super::{AnimationControl, Motion};
use crate::pixels::{Backing, ImageAtlas, Pixels, Placed};
use crate::{ColorGamut, Decoded, Image, ImageCache, ImageError, ImageLimits, State, mip_chain};

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const YELLOW: [u8; 4] = [255, 255, 0, 255];

fn eager_image(seed: u8, colors: &[[u8; 4]], ends: Vec<f64>) -> Image {
    let mut chains = colors
        .iter()
        .map(|rgba| mip_chain(4, 4, &rgba.repeat(16)).unwrap().mips);
    let first = chains.next().unwrap();
    let decoded = Decoded {
        mips: first,
        blocks: None,
        motion: Some(Box::new(Motion::eager(chains.collect(), ends, None))),
        intrinsic: None,
        gamut: ColorGamut::Srgb,
        opaque: false,
    };
    let state = Arc::new(State::new([seed; 32], Pixels::new()));
    let img = Image::new(state);
    img.finish(Ok::<_, ImageError>(decoded));
    img
}

fn pixel_at(atlas: &ImageAtlas, placed: Placed) -> [u8; 4] {
    let page = &atlas.pages[placed.page];
    let off = ((placed.rect[1] * page.width + placed.rect[0]) * 4) as usize;
    [page.data()[off], page.data()[off + 1], page.data()[off + 2], page.data()[off + 3]]
}

fn encode_solid_gif(w: u32, h: u32, frames: &[([u8; 4], u32)]) -> Vec<u8> {
    let conv: Vec<([u8; 4], u16)> = frames.iter().map(|&(c, d)| (c, d as u16)).collect();
    crate::test_fixtures::encode_gif_solid_frames(w as u16, h as u16, &conv, true)
}

#[test]
fn pause_holds_frame_suppresses_deadlines_and_resumes_without_burst_skip() {
    let img = eager_image(1, &[RED, GREEN, BLUE, YELLOW], vec![1.0, 2.0, 3.0, 4.0]);
    let mut atlas = ImageAtlas::default();
    assert!(!atlas.animated_images_paused(), "unpaused by default");

    // Advance into frame 1 (t = 1.25, 0.75s remaining before frame 2).
    let (p0, n0) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p0), RED);
    assert_eq!(n0, Some(1.0));

    let (p1, n1) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(1.25)).unwrap();
    assert_eq!(pixel_at(&atlas, p1), GREEN);
    assert_eq!(n1, Some(2.0));

    // Pause: state flips once, subsequent pause calls are idempotent no-ops.
    assert!(atlas.set_animated_images_paused(true));
    assert!(atlas.animated_images_paused());
    assert!(!atlas.set_animated_images_paused(true));

    // Advance far across many loop periods while paused: frame 1 stays held, zero copies, zero deadline.
    let copies_at_pause = atlas.copies;
    for t in [1.5, 2.0, 5.0, 100.0, 10_000.0] {
        let (p, next) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(t)).unwrap();
        assert_eq!(p, p1, "slot must remain stable at t={t}");
        assert_eq!(pixel_at(&atlas, p), GREEN, "held frame must not flicker or advance at t={t}");
        assert_eq!(next, None, "paused image must schedule no wake deadline at t={t}");
    }
    assert_eq!(atlas.copies, copies_at_pause, "paused repaints must copy zero pixels");

    // Resume after 10_000s paused: state flips once, repeat resume is idempotent no-op.
    assert!(atlas.set_animated_images_paused(false));
    assert!(!atlas.animated_images_paused());
    assert!(!atlas.set_animated_images_paused(false));

    // First draw after resume at t = 10_000.0 re-anchors without skipping or backward ULP jitter.
    let (pr, nr) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(10_000.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pr), GREEN);
    let resume_next = nr.expect("resumed image must arm its remaining frame deadline");
    assert!((resume_next - 10_000.75).abs() < 1e-9, "got {resume_next}");

    // Just before 0.75s elapses: still frame 1.
    let (p_mid, _) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(10_000.5)).unwrap();
    assert_eq!(pixel_at(&atlas, p_mid), GREEN);

    // At 10_000.75: advances smoothly to frame 2 (NOT skipping straight through 2500 loops).
    let (p2, n2) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(10_000.75)).unwrap();
    assert_eq!(pixel_at(&atlas, p2), BLUE);
    assert!((n2.unwrap() - 10_001.75).abs() < 1e-9);
}

#[test]
fn multiple_images_resumed_at_large_timestamp_share_exact_boundary_without_ulp_flicker() {
    // Frame 1 starts at exactly 0.1s; naive `now - (now - 0.1)` drifts below 0.1 at large `now`.
    let a = eager_image(10, &[RED, GREEN, BLUE], vec![0.1, 0.2, 0.3]);
    let b = eager_image(11, &[RED, GREEN, BLUE], vec![0.1, 0.2, 0.3]);
    let mut atlas = ImageAtlas::default();

    let _ = atlas.place_at(a.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    let _ = atlas.place_at(b.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    let (pa1, _) = atlas.place_at(a.pixels(), [4.0, 4.0], Some(0.1)).unwrap();
    let (pb1, _) = atlas.place_at(b.pixels(), [4.0, 4.0], Some(0.1)).unwrap();
    assert_eq!(pixel_at(&atlas, pa1), GREEN);
    assert_eq!(pixel_at(&atlas, pb1), GREEN);

    assert!(atlas.set_animated_images_paused(true));
    assert!(atlas.set_animated_images_paused(false));

    // Resume at t = 100.0 (where `100.0 - (100.0 - 0.1) < 0.1` in f64!).
    let (pa_r, na_r) = atlas.place_at(a.pixels(), [4.0, 4.0], Some(100.0)).unwrap();
    let (pb_r, nb_r) = atlas.place_at(b.pixels(), [4.0, 4.0], Some(100.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pa_r), GREEN, "first image must hold frame 1 on resume");
    assert_eq!(pixel_at(&atlas, pb_r), GREEN, "second image must not flicker back to frame 0");
    assert!((na_r.unwrap() - 100.1).abs() < 1e-9);
    assert!((nb_r.unwrap() - 100.1).abs() < 1e-9);
}

#[test]
fn pause_before_first_draw_and_newly_inserted_images_while_paused() {
    let first = eager_image(20, &[RED, GREEN, BLUE], vec![1.0, 2.0, 3.0]);
    let second = eager_image(21, &[BLUE, YELLOW], vec![0.5, 1.0]);
    let mut atlas = ImageAtlas::default();

    // Paused before any timed draw ever occurred.
    assert!(atlas.set_animated_images_paused(true));
    let (p_first0, n_first0) = atlas.place_at(first.pixels(), [4.0, 4.0], Some(5.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_first0), RED);
    assert_eq!(n_first0, None);

    // Another animated image inserted later while still paused.
    let (p_second0, n_second0) = atlas.place_at(second.pixels(), [4.0, 4.0], Some(25.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_second0), BLUE);
    assert_eq!(n_second0, None);

    // Neither advances while paused.
    let (p_first_hold, n_first_hold) = atlas.place_at(first.pixels(), [4.0, 4.0], Some(90.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_first_hold), RED);
    assert_eq!(n_first_hold, None);

    // Resume at t = 100.0: both begin advancing cleanly from frame 0.
    assert!(atlas.set_animated_images_paused(false));
    let (pf_r, nf_r) = atlas.place_at(first.pixels(), [4.0, 4.0], Some(100.0)).unwrap();
    let (ps_r, ns_r) = atlas.place_at(second.pixels(), [4.0, 4.0], Some(100.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pf_r), RED);
    assert_eq!(pixel_at(&atlas, ps_r), BLUE);
    assert!((nf_r.unwrap() - 101.0).abs() < 1e-9);
    assert!((ns_r.unwrap() - 100.5).abs() < 1e-9);

    let (pf_mid, _) = atlas.place_at(first.pixels(), [4.0, 4.0], Some(100.5)).unwrap();
    let (ps_mid, _) = atlas.place_at(second.pixels(), [4.0, 4.0], Some(100.5)).unwrap();
    assert_eq!(pixel_at(&atlas, pf_mid), RED);
    assert_eq!(pixel_at(&atlas, ps_mid), YELLOW);

    // Insert a third image during a second pause while existing images are mid-animation.
    assert!(atlas.set_animated_images_paused(true));
    let third = eager_image(22, &[YELLOW, RED], vec![0.4, 0.8]);
    let (pt0, nt0) = atlas.place_at(third.pixels(), [4.0, 4.0], Some(200.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pt0), YELLOW);
    assert_eq!(nt0, None);

    assert!(atlas.set_animated_images_paused(false));
    let (pf_r2, nf_r2) = atlas.place_at(first.pixels(), [4.0, 4.0], Some(300.0)).unwrap();
    let (pt_r2, nt_r2) = atlas.place_at(third.pixels(), [4.0, 4.0], Some(300.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pf_r2), RED);
    assert_eq!(pixel_at(&atlas, pt_r2), YELLOW);
    assert!((nf_r2.unwrap() - 300.5).abs() < 1e-9, "first retains 0.5s remaining");
    assert!((nt_r2.unwrap() - 300.4).abs() < 1e-9, "third starts with full 0.4s frame 0");
}

#[test]
fn pause_resume_pause_without_intervening_frame_preserves_frozen_position() {
    let img = eager_image(30, &[RED, GREEN, BLUE], vec![1.0, 2.0, 3.0]);
    let mut atlas = ImageAtlas::default();

    let _ = atlas.place_at(img.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    let (p1, _) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(1.2)).unwrap();
    assert_eq!(pixel_at(&atlas, p1), GREEN);

    // Toggle pause -> resume -> pause with no draw in between.
    assert!(atlas.set_animated_images_paused(true));
    assert!(atlas.set_animated_images_paused(false));
    assert!(!atlas.set_animated_images_paused(false));
    assert!(atlas.set_animated_images_paused(true));
    assert!(!atlas.set_animated_images_paused(true));

    let (p_hold, n_hold) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(50.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_hold), GREEN);
    assert_eq!(n_hold, None);

    assert!(atlas.set_animated_images_paused(false));
    let (p_res, n_res) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(80.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_res), GREEN);
    assert!((n_res.unwrap() - 80.8).abs() < 1e-9);
}

#[test]
fn controlled_views_keep_independent_per_image_pause_state() {
    let img = eager_image(40, &[RED, GREEN, BLUE], vec![1.0, 2.0, 3.0]);
    let ctrl_playing = AnimationControl::new();
    let ctrl_paused = AnimationControl::new();
    ctrl_paused.pause();
    ctrl_paused.seek_frame(2); // held on BLUE
    let ctrl_new_while_paused = AnimationControl::new();

    let view_playing = img.controlled(&ctrl_playing);
    let view_paused = img.controlled(&ctrl_paused);
    let view_new = img.controlled(&ctrl_new_while_paused);
    let mut atlas = ImageAtlas::default();

    let (pp0, np0) = atlas.place_at(&view_playing, [4.0, 4.0], Some(0.0)).unwrap();
    let (px0, nx0) = atlas.place_at(&view_paused, [4.0, 4.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pp0), RED);
    assert_eq!(np0, Some(1.0));
    assert_eq!(pixel_at(&atlas, px0), BLUE);
    assert_eq!(nx0, None);

    let (pp1, _) = atlas.place_at(&view_playing, [4.0, 4.0], Some(1.3)).unwrap();
    assert_eq!(pixel_at(&atlas, pp1), GREEN);

    // Window pause holds the playing controlled view without mutating its `is_playing()` flag.
    assert!(atlas.set_animated_images_paused(true));
    assert!(ctrl_playing.is_playing());
    assert!(!ctrl_paused.is_playing());

    let (pp_hold, np_hold) = atlas.place_at(&view_playing, [4.0, 4.0], Some(40.0)).unwrap();
    let (px_hold, nx_hold) = atlas.place_at(&view_paused, [4.0, 4.0], Some(40.0)).unwrap();
    let (pn_hold, nn_hold) = atlas.place_at(&view_new, [4.0, 4.0], Some(40.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pp_hold), GREEN);
    assert_eq!(np_hold, None);
    assert_eq!(pixel_at(&atlas, px_hold), BLUE);
    assert_eq!(nx_hold, None);
    assert_eq!(pixel_at(&atlas, pn_hold), RED);
    assert_eq!(nn_hold, None);

    // Explicit seek/step on an individually paused control still updates its shown frame while paused.
    ctrl_paused.seek_frame(0);
    let (px_seek, nx_seek) = atlas.place_at(&view_paused, [4.0, 4.0], Some(45.0)).unwrap();
    assert_eq!(pixel_at(&atlas, px_seek), RED);
    assert_eq!(nx_seek, None);

    // Global resume resumes playing views smoothly, and does NOT unpause `ctrl_paused`.
    assert!(atlas.set_animated_images_paused(false));
    let (pp_res, np_res) = atlas.place_at(&view_playing, [4.0, 4.0], Some(100.0)).unwrap();
    let (px_res, nx_res) = atlas.place_at(&view_paused, [4.0, 4.0], Some(100.0)).unwrap();
    let (pn_res, nn_res) = atlas.place_at(&view_new, [4.0, 4.0], Some(100.0)).unwrap();
    assert_eq!(pixel_at(&atlas, pp_res), GREEN);
    assert!((np_res.unwrap() - 100.7).abs() < 1e-9);
    assert_eq!(pixel_at(&atlas, px_res), RED);
    assert_eq!(nx_res, None, "global resume must not unpause an individually paused control");
    assert!(!ctrl_paused.is_playing());
    assert_eq!(pixel_at(&atlas, pn_res), RED);
    assert!((nn_res.unwrap() - 101.0).abs() < 1e-9);

    // Advance after resume: playing views advance; individually paused control remains held.
    let (pp_next, _) = atlas.place_at(&view_playing, [4.0, 4.0], Some(100.7)).unwrap();
    let (px_next, nx_next) = atlas.place_at(&view_paused, [4.0, 4.0], Some(100.7)).unwrap();
    assert_eq!(pixel_at(&atlas, pp_next), BLUE);
    assert_eq!(pixel_at(&atlas, px_next), RED);
    assert_eq!(nx_next, None);
}

#[test]
fn multi_atlas_isolation_and_clear_persistence_and_gpu_backing() {
    let shared = eager_image(50, &[RED, GREEN, BLUE], vec![1.0, 2.0, 3.0]);
    let mut paused_atlas = ImageAtlas::default();
    let mut live_atlas = ImageAtlas::default();

    let _ = paused_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(0.0)).unwrap();
    let _ = live_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(0.0)).unwrap();

    assert!(paused_atlas.set_animated_images_paused(true));
    assert!(!live_atlas.animated_images_paused());

    // Pausing one window's atlas does not disturb another window sharing the same Image.
    let (pp, np) = paused_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(1.5)).unwrap();
    let (pl, nl) = live_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(1.5)).unwrap();
    assert_eq!(pixel_at(&paused_atlas, pp), RED);
    assert_eq!(np, None);
    assert_eq!(pixel_at(&live_atlas, pl), GREEN);
    assert_eq!(nl, Some(2.0));

    // `clear()` (hidden rest) preserves the paused state.
    assert!(paused_atlas.clear());
    assert!(paused_atlas.animated_images_paused());
    let (pp_after, np_after) = paused_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(20.0)).unwrap();
    assert_eq!(pixel_at(&paused_atlas, pp_after), RED);
    assert_eq!(np_after, None);

    // GPU-backed atlas drains zero uploads across paused repaints.
    paused_atlas.set_backing(Backing::Gpu);
    let mut initial_uploads = 0usize;
    paused_atlas.drain_page_uploads(0, false, |_, _, _, _, _| initial_uploads += 1);
    let _ = initial_uploads;
    let (_, np_gpu) = paused_atlas.place_at(shared.pixels(), [4.0, 4.0], Some(50.0)).unwrap();
    assert_eq!(np_gpu, None);
    let mut paused_uploads = 0usize;
    paused_atlas.drain_page_uploads(0, false, |_, _, _, _, _| paused_uploads += 1);
    assert_eq!(paused_uploads, 0, "GPU-backed atlas must upload zero rects while paused");
}

#[test]
fn streamed_animation_holds_frame_with_no_deadline_or_prefetch_when_paused() {
    let gif = encode_solid_gif(16, 16, &[(RED, 100), (GREEN, 100), (BLUE, 100)]);
    let cache = ImageCache::new(Arc::new(|| {}));
    // Force stream-backed decode with a tiny threshold (1 byte).
    let limits = ImageLimits::new().with_stream_animations_over(1);
    let img = cache.load_with_limits(gif, limits);
    assert_eq!(img.wait(), Ok([16, 16]));
    assert!(img.is_animated());

    let mut atlas = ImageAtlas::default();
    assert!(atlas.set_animated_images_paused(true));

    // Newly inserted streamed animation while paused stays on frame 0 with no deadline.
    let (p0, n0) = atlas.place_at(img.pixels(), [16.0, 16.0], Some(0.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p0), RED);
    assert_eq!(n0, None);

    let (p_later, n_later) = atlas.place_at(img.pixels(), [16.0, 16.0], Some(5.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_later), RED);
    assert_eq!(n_later, None);

    // Resume arms the first frame deadline starting from resume time.
    assert!(atlas.set_animated_images_paused(false));
    let (p_res, n_res) = atlas.place_at(img.pixels(), [16.0, 16.0], Some(10.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_res), RED);
    assert!((n_res.unwrap() - 10.1).abs() < 1e-6);
}
#[test]
fn control_queries_and_transport_clamp_large_wall_gaps_to_max_gap() {
    use std::time::Duration;
    use super::clock::MAX_GAP;

    let img = eager_image(60, &[RED, GREEN, BLUE], vec![0.5, 1.0, 1.5]);
    let ends = [0.5, 1.0, 1.5];
    let long_sleep = Duration::from_secs(60);

    // Non-looping clip at t = 0.1 must stay on frame 0 and NOT jump to Mode::Ended after sleep.
    let ctrl = AnimationControl::new();
    ctrl.set_looping(false);
    let view = img.controlled(&ctrl);
    let mut atlas = ImageAtlas::default();
    assert!(atlas.place_at(&view, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view, [4.0, 4.0], Some(0.1)).is_some());
    let t0 = ctrl.last_paint_instant().expect("painted playing control records instant");

    // Sub-MAX_GAP delta advances accurately.
    assert!((ctrl.time_at(t0 + Duration::from_millis(100)) - 0.2).abs() < 1e-9);
    assert_eq!(ctrl.current_frame_at(t0 + Duration::from_millis(100)), 0);

    // Large sleep gap clamps to MAX_GAP across all read-only queries and evaluate_at(None).
    let after_sleep = t0 + long_sleep;
    assert!((ctrl.time_at(after_sleep) - (0.1 + MAX_GAP)).abs() < 1e-9);
    assert_eq!(ctrl.current_frame_at(after_sleep), 0);
    assert!(ctrl.is_playing_at(after_sleep), "must not jump straight to Mode::Ended");
    assert_eq!(ctrl.evaluate_at(None, &ends, false, None, after_sleep).frame, 0);

    // `play()` after sleep sees `ended == false` and does NOT restart to 0.0.
    ctrl.play_at(after_sleep);
    assert!((ctrl.time_at(after_sleep) - (0.1 + MAX_GAP)).abs() < 1e-9);

    // `pause()` folds only the clamped MAX_GAP delta.
    let ctrl_pause = AnimationControl::new();
    ctrl_pause.set_looping(false);
    let view_pause = img.controlled(&ctrl_pause);
    assert!(atlas.place_at(&view_pause, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view_pause, [4.0, 4.0], Some(0.1)).is_some());
    let tp = ctrl_pause.last_paint_instant().unwrap();
    ctrl_pause.pause_at(tp + long_sleep);
    assert!(!ctrl_pause.is_playing_at(tp + long_sleep * 2));
    assert!((ctrl_pause.time_at(tp + long_sleep * 2) - (0.1 + MAX_GAP)).abs() < 1e-9);
    assert_eq!(ctrl_pause.current_frame_at(tp + long_sleep * 2), 0);

    // `step()` uses the clamped frame (0 -> 1), not the unbounded end frame (2).
    let ctrl_step = AnimationControl::new();
    ctrl_step.set_looping(false);
    let view_step = img.controlled(&ctrl_step);
    assert!(atlas.place_at(&view_step, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view_step, [4.0, 4.0], Some(0.1)).is_some());
    let ts = ctrl_step.last_paint_instant().unwrap();
    ctrl_step.step_at(1, ts + long_sleep);
    assert_eq!(ctrl_step.current_frame_at(ts + long_sleep), 1);

    // Rate scales the clamped wall delta (2.0x * MAX_GAP = 0.5s, NOT 2.0x * 60s).
    let ctrl_rate = AnimationControl::new();
    ctrl_rate.set_looping(false);
    ctrl_rate.set_rate(2.0);
    let view_rate = img.controlled(&ctrl_rate);
    assert!(atlas.place_at(&view_rate, [4.0, 4.0], Some(0.0)).is_some());
    let tr = ctrl_rate.last_paint_instant().unwrap();
    assert!((ctrl_rate.time_at(tr + long_sleep) - (2.0 * MAX_GAP)).abs() < 1e-9);
    assert_eq!(ctrl_rate.current_frame_at(tr + long_sleep), 1);
    assert!(ctrl_rate.is_playing_at(tr + long_sleep));
}

#[test]
fn repeated_transport_folds_without_paint_share_single_max_gap_budget() {
    use std::time::Duration;
    use super::clock::MAX_GAP;

    let img = eager_image(61, &[RED, GREEN, BLUE, YELLOW], vec![1.0, 2.0, 3.0, 4.0]);
    let ctrl = AnimationControl::new();
    ctrl.set_looping(true);
    let view = img.controlled(&ctrl);
    let mut atlas = ImageAtlas::default();

    assert!(atlas.place_at(&view, [4.0, 4.0], Some(1.0)).is_some());
    let t0 = ctrl.last_paint_instant().unwrap();

    // First fold consumes 0.10s of the 0.25s budget at 1.0x -> media_time = 0.10.
    ctrl.set_rate_at(2.0, t0 + Duration::from_millis(100));
    assert!((ctrl.time_at(t0 + Duration::from_millis(100)) - 0.10).abs() < 1e-9);

    // Second fold after a 60s sleep consumes only the remaining 0.15s at 2.0x -> media_time = 0.40.
    let expected = 0.10 + (MAX_GAP - 0.10) * 2.0;
    ctrl.set_rate_at(4.0, t0 + Duration::from_secs(60));
    assert!((ctrl.time_at(t0 + Duration::from_secs(60)) - expected).abs() < 1e-9);

    // Further folds and queries without a real paint advance by 0.0 (budget exhausted).
    ctrl.set_looping_at(false, t0 + Duration::from_secs(120));
    ctrl.set_rate_at(1.0, t0 + Duration::from_secs(180));
    assert!((ctrl.time_at(t0 + Duration::from_secs(240)) - expected).abs() < 1e-9);
    assert!(ctrl.is_playing_at(t0 + Duration::from_secs(240)));

    // Next real frame stepping by MAX_GAP lines up cleanly (no 59.75s stall) and refills budget.
    let (p_wake, _) = atlas.place_at(&view, [4.0, 4.0], Some(1.0 + MAX_GAP)).unwrap();
    assert_eq!(pixel_at(&atlas, p_wake), RED);
    let t_wake = ctrl.last_paint_instant().unwrap();
    assert!((ctrl.time_at(t_wake + Duration::from_millis(100)) - (expected + 0.10)).abs() < 1e-9);
    // Advancing past wake moves playback forward immediately instead of stalling.
    let (p_next, _) = atlas.place_at(&view, [4.0, 4.0], Some(1.0 + MAX_GAP + 0.7)).unwrap();
    assert_eq!(pixel_at(&atlas, p_next), GREEN);
}

#[test]
fn atlas_pause_freezes_control_queries_and_transport_immediately_without_repaint() {
    use std::time::Duration;

    // 100ms frames so even a clamped MAX_GAP (0.25s) would advance 2 frames / end if pause were ignored.
    let img = eager_image(62, &[RED, GREEN, BLUE], vec![0.1, 0.2, 0.3]);
    let ends = [0.1, 0.2, 0.3];
    let long_sleep = Duration::from_secs(60);
    let mut atlas = ImageAtlas::default();

    let ctrl_query = AnimationControl::new();
    ctrl_query.set_looping(false);
    let view_query = img.controlled(&ctrl_query);

    let ctrl_pause = AnimationControl::new();
    ctrl_pause.set_looping(false);
    let view_pause = img.controlled(&ctrl_pause);

    let ctrl_frame_anchor = AnimationControl::new();
    ctrl_frame_anchor.seek_frame(1);
    let view_frame_anchor = img.controlled(&ctrl_frame_anchor);

    let ctrl_step = AnimationControl::new();
    let view_step = img.controlled(&ctrl_step);

    let ctrl_loop = AnimationControl::new();
    let view_loop = img.controlled(&ctrl_loop);

    assert!(atlas.place_at(&view_query, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view_pause, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view_step, [4.0, 4.0], Some(0.0)).is_some());
    assert!(atlas.place_at(&view_loop, [4.0, 4.0], Some(0.0)).is_some());

    assert!(atlas.place_at(&view_query, [4.0, 4.0], Some(0.05)).is_some());
    assert!(atlas.place_at(&view_pause, [4.0, 4.0], Some(0.05)).is_some());
    assert!(atlas.place_at(&view_frame_anchor, [4.0, 4.0], Some(0.05)).is_some());
    assert!(atlas.place_at(&view_step, [4.0, 4.0], Some(0.05)).is_some());
    assert!(atlas.place_at(&view_loop, [4.0, 4.0], Some(0.05)).is_some());

    let t0 = ctrl_query.last_paint_instant().unwrap();
    let later = t0 + long_sleep;

    // Pause the atlas with NO subsequent repaint.
    assert!(atlas.set_animated_images_paused(true));

    // Read-only queries, play(), and untimed evaluate_at(None) must not advance at all.
    assert_eq!(ctrl_query.time_at(later), 0.05);
    assert_eq!(ctrl_query.current_frame_at(later), 0);
    assert!(ctrl_query.is_playing_at(later), "atlas pause must keep per-view playing state and not end clip");
    assert_eq!(ctrl_query.evaluate_at(None, &ends, false, None, later).frame, 0);
    ctrl_query.play_at(later);
    assert_eq!(ctrl_query.time_at(later), 0.05, "play() must not reset non-ended clip while paused");

    // `set_rate()` while paused folds zero wall delta and keeps the clip un-ended.
    ctrl_query.set_rate_at(2.0, later);
    assert_eq!(ctrl_query.time_at(later + long_sleep), 0.05);
    assert!(ctrl_query.is_playing_at(later + long_sleep));

    // `set_looping(false)` while paused folds zero wall delta.
    ctrl_loop.set_looping_at(false, later);
    assert_eq!(ctrl_loop.time_at(later + long_sleep), 0.05);
    assert!(ctrl_loop.is_playing_at(later + long_sleep));

    // `pause()` while atlas-paused captures exact frozen media time (and exact frame anchor).
    ctrl_pause.pause_at(later);
    assert_eq!(ctrl_pause.time_at(later + long_sleep), 0.05);
    assert_eq!(ctrl_pause.current_frame_at(later + long_sleep), 0);
    ctrl_frame_anchor.pause_at(later);
    assert_eq!(ctrl_frame_anchor.current_frame_at(later + long_sleep), 1);
    assert_eq!(ctrl_frame_anchor.time_at(later + long_sleep), 0.1);

    // `step(1)` while atlas-paused steps from frozen frame 0 -> 1 (not 2 -> 0).
    ctrl_step.step_at(1, later);
    assert_eq!(ctrl_step.current_frame_at(later), 1);

    // Repainting while paused also keeps queries frozen at 0.05.
    let (p_hold, n_hold) = atlas.place_at(&view_query, [4.0, 4.0], Some(50.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_hold), RED);
    assert_eq!(n_hold, None);
    let t_hold = ctrl_query.last_paint_instant().unwrap();
    assert_eq!(ctrl_query.time_at(t_hold + long_sleep), 0.05);

    // Resuming enters `Resuming` (no paint yet): queries stay frozen until a draw re-anchors.
    assert!(atlas.set_animated_images_paused(false));
    assert_eq!(ctrl_query.time_at(t_hold + long_sleep), 0.05);
    assert_eq!(ctrl_loop.time_at(later + long_sleep), 0.05);

    // Painting `view_query` transitions the atlas to `Running`, keeping unpainted `ctrl_loop` frozen!
    let (p_res, n_res) = atlas.place_at(&view_query, [4.0, 4.0], Some(100.0)).unwrap();
    assert_eq!(pixel_at(&atlas, p_res), RED);
    // Remaining frame-0 time is (0.1 - 0.05) / 2.0 = 0.025s after the 2.0x rate change.
    assert!((n_res.unwrap() - 100.025).abs() < 1e-9);
    let t_res = ctrl_query.last_paint_instant().unwrap();
    assert!((ctrl_query.time_at(t_res + Duration::from_millis(10)) - 0.07).abs() < 1e-9);
    assert_eq!(ctrl_loop.time_at(t_res + long_sleep), 0.05, "unpainted control stays frozen until drawn");

    // Once `view_loop` draws after resume, it advances on the resumed effective clock and extrapolates again.
    let (pl_res, _) = atlas.place_at(&view_loop, [4.0, 4.0], Some(100.02)).unwrap();
    assert_eq!(pixel_at(&atlas, pl_res), RED);
    let tl_res = ctrl_loop.last_paint_instant().unwrap();
    assert!((ctrl_loop.time_at(tl_res + Duration::from_millis(10)) - 0.08).abs() < 1e-9);
}

#[test]
fn per_view_pause_multi_atlas_isolation_and_dropped_atlas_freeze_extrapolation() {
    use std::time::Duration;
    use super::clock::MAX_GAP;

    let img = eager_image(63, &[RED, GREEN, BLUE], vec![0.5, 1.0, 1.5]);
    let ends = [0.5, 1.0, 1.5];
    let long_sleep = Duration::from_secs(60);

    // Per-view paused control never advances across queries or transport while atlas runs.
    let ctrl_self_paused = AnimationControl::new();
    let view_self_paused = img.controlled(&ctrl_self_paused);
    let mut live_atlas = ImageAtlas::default();
    assert!(live_atlas.place_at(&view_self_paused, [4.0, 4.0], Some(0.0)).is_some());
    assert!(live_atlas.place_at(&view_self_paused, [4.0, 4.0], Some(0.2)).is_some());
    let t_sp = ctrl_self_paused.last_paint_instant().unwrap();
    ctrl_self_paused.pause_at(t_sp);
    assert_eq!(ctrl_self_paused.time_at(t_sp + long_sleep), 0.2);
    assert_eq!(ctrl_self_paused.current_frame_at(t_sp + long_sleep), 0);
    assert!(!ctrl_self_paused.is_playing_at(t_sp + long_sleep));
    ctrl_self_paused.set_rate_at(4.0, t_sp + long_sleep);
    ctrl_self_paused.set_looping_at(false, t_sp + long_sleep);
    assert_eq!(ctrl_self_paused.time_at(t_sp + long_sleep * 2), 0.2);
    assert_eq!(ctrl_self_paused.evaluate_at(None, &ends, false, None, t_sp + long_sleep * 2).frame, 0);
    ctrl_self_paused.step_at(1, t_sp + long_sleep * 2);
    assert_eq!(ctrl_self_paused.current_frame_at(t_sp + long_sleep * 3), 1);

    // Multi-atlas isolation: pausing `paused_atlas` freezes `ctrl_a` without freezing `ctrl_b`.
    let ctrl_a = AnimationControl::new();
    let ctrl_b = AnimationControl::new();
    let view_a = img.controlled(&ctrl_a);
    let view_b = img.controlled(&ctrl_b);
    let mut paused_atlas = ImageAtlas::default();
    assert!(paused_atlas.place_at(&view_a, [4.0, 4.0], Some(0.0)).is_some());
    assert!(live_atlas.place_at(&view_b, [4.0, 4.0], Some(0.0)).is_some());
    let ta = ctrl_a.last_paint_instant().unwrap();
    let tb = ctrl_b.last_paint_instant().unwrap();

    assert!(paused_atlas.set_animated_images_paused(true));
    assert_eq!(ctrl_a.time_at(ta + long_sleep), 0.0);
    assert!((ctrl_b.time_at(tb + long_sleep) - MAX_GAP).abs() < 1e-9);

    // Untimed evaluate_at(None) with `paused = true` freezes even a control from a live atlas.
    let img_short = eager_image(64, &[RED, GREEN, BLUE], vec![0.1, 0.2, 0.3]);
    let ctrl_cross = AnimationControl::new();
    let view_cross = img_short.controlled(&ctrl_cross);
    assert!(live_atlas.place_at(&view_cross, [4.0, 4.0], Some(0.0)).is_some());
    let tc = ctrl_cross.last_paint_instant().unwrap();
    assert_eq!(ctrl_cross.evaluate_at(None, &[0.1, 0.2, 0.3], true, None, tc + long_sleep).frame, 0);

    // Dropping the originating atlas stops wall-clock extrapolation cleanly.
    drop(live_atlas);
    assert_eq!(ctrl_b.time_at(tb + long_sleep), 0.0);
}

fn encode_rect_gif(
    cw: u16,
    ch: u16,
    palette: &[[u8; 3]; 4],
    frames: &[(u16, u16, u16, u16, u8, Option<u8>, &[u8])],
) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&cw.to_le_bytes());
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&[0x81, 0, 0]); // 4-entry global color table
    for rgb in palette {
        out.extend_from_slice(rgb);
    }
    for &(left, top, fw, fh, dispose, transp, indices) in frames {
        assert_eq!(indices.len(), usize::from(fw) * usize::from(fh));
        let packed = ((dispose & 0x07) << 2) | u8::from(transp.is_some());
        out.extend_from_slice(&[0x21, 0xf9, 0x04, packed, 10, 0, transp.unwrap_or(0), 0x00]);
        out.push(0x2c);
        for v in [left, top, fw, fh] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&[0x00, 2]); // no LCT, min_code_size = 2 (clear=4, eoi=5)
        let (mut lzw, mut bits, mut nbits) = (Vec::new(), 0u32, 0u8);
        let mut emit = |code: u8| {
            bits |= u32::from(code) << nbits;
            nbits += 3;
            while nbits >= 8 {
                lzw.push((bits & 0xff) as u8);
                bits >>= 8;
                nbits -= 8;
            }
        };
        for &idx in indices {
            assert!(idx < 4);
            emit(4);
            emit(idx);
        }
        emit(5);
        if nbits > 0 {
            lzw.push((bits & 0xff) as u8);
        }
        for chunk in lzw.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00);
    }
    out.push(0x3b);
    out
}

#[test]
fn gif_first_frame_only_skips_canvas_and_reuses_frame_buf_for_subrects() {
    use super::frames::GifFrames;

    let pal = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
    let z = [0u8; 4];
    let lim = ImageLimits::new();
    fn at(buf: &[u8], w: usize, x: usize, y: usize) -> &[u8] { &buf[(y * w + x) * 4..(y * w + x) * 4 + 4] }

    // Full-canvas frame 0 with transparency + Dispose::Background: first_frame_only skips canvas.
    let f0_idx = [0, 1, 2, 3];
    let f1_idx = [3, 3, 3, 3];
    let full_gif = encode_rect_gif(2, 2, &pal, &[
        (0, 0, 2, 2, 2, Some(1), &f0_idx),
        (0, 0, 2, 2, 1, None, &f1_idx),
    ]);
    let (mut owned, ..) = GifFrames::open(Arc::<[u8]>::from(full_gif.as_slice()), lim, false).unwrap();
    let expected0 = owned.next_frame().unwrap().unwrap().rgba;
    assert_eq!(expected0, [RED, z, BLUE, YELLOW].concat());

    let (mut first, ..) = GifFrames::open(full_gif.as_slice(), lim.with_first_frame_only(true), false).unwrap();
    let got0 = first.next_frame().unwrap().unwrap().rgba;
    assert_eq!(got0, expected0);
    assert!(first.canvas.is_none(), "full-canvas first_frame_only must skip canvas allocation");
    assert!(first.next_frame().is_none(), "first_frame_only must stop after frame 0");
    let super::AnimatedFirstFrame::Done(Ok((2, 2, fast0, _))) = super::decode_first_frame_rgba(&full_gif, lim) else {
        panic!("expected decoded GIF first frame");
    };
    assert_eq!(fast0, expected0);
    let exact = lim.with_max_alloc(16).with_first_frame_only(true);
    let (mut exact_it, ..) = GifFrames::open(full_gif.as_slice(), exact, false).unwrap();
    assert_eq!(exact_it.next_frame().unwrap().unwrap().rgba, expected0);
    let (mut tight_it, ..) = GifFrames::open(full_gif.as_slice(), lim.with_max_alloc(15).with_first_frame_only(true), false).unwrap();
    assert!(tight_it.next_frame().unwrap().is_err());

    // Sub-rect frame 0 under first_frame_only composites onto transparent canvas, then stops.
    let sub0_idx = [1, 1, 1, 1];
    let sub0_gif = encode_rect_gif(4, 4, &pal, &[
        (1, 1, 2, 2, 1, None, &sub0_idx),
        (0, 0, 1, 1, 1, None, &[0]),
    ]);
    let (mut s_owned, ..) = GifFrames::open(Arc::<[u8]>::from(sub0_gif.as_slice()), lim, false).unwrap();
    let s_want = s_owned.next_frame().unwrap().unwrap().rgba;
    let (mut s_first, ..) = GifFrames::open(sub0_gif.as_slice(), lim.with_first_frame_only(true), false).unwrap();
    assert_eq!(s_first.next_frame().unwrap().unwrap().rgba, s_want);
    assert!(s_first.canvas.is_none() && s_first.frame_buf.is_empty());
    assert!(s_first.next_frame().is_none());

    // Multi-frame sub-rect GIF: borrowed parity + frame_buf allocation reuse across sub-rects.
    let red16 = [0u8; 16];
    let sub1 = [0, 1, 1, 1]; // index 0 transparent at (1,1)
    let sub2 = [2, 2, 2, 2];
    let sub3 = [3];
    let anim = encode_rect_gif(4, 4, &pal, &[
        (0, 0, 4, 4, 1, None, &red16),
        (1, 1, 2, 2, 1, Some(0), &sub1),
        (2, 2, 2, 2, 2, None, &sub2),
        (0, 0, 1, 1, 3, None, &sub3),
    ]);
    let (mut b_it, ..) = GifFrames::open(anim.as_slice(), lim, false).unwrap();
    let (mut o_it, ..) = GifFrames::open(Arc::<[u8]>::from(anim.as_slice()), lim, false).unwrap();
    let mut b_frames = Vec::new();
    let mut ptr_cap = None;
    for i in 0..4usize {
        let bf = b_it.next_frame().unwrap().unwrap().rgba;
        let of = o_it.next_frame().unwrap().unwrap().rgba;
        assert_eq!(bf, of, "borrowed GIF frame {i} parity");
        if i == 1 {
            ptr_cap = Some((b_it.frame_buf.as_ptr().addr(), b_it.frame_buf.capacity()));
            assert!(b_it.frame_buf.capacity() >= 16);
        } else if i >= 2 {
            assert_eq!((b_it.frame_buf.as_ptr().addr(), b_it.frame_buf.capacity()), ptr_cap.unwrap(), "frame_buf reused on frame {i}");
        }
        b_frames.push(bf);
    }
    assert!(b_it.next_frame().is_none() && o_it.next_frame().is_none());
    assert_eq!((at(&b_frames[1], 4, 1, 1), at(&b_frames[1], 4, 2, 1)), (&RED[..], &GREEN[..]));
    assert_eq!((at(&b_frames[2], 4, 2, 2), at(&b_frames[2], 4, 1, 2)), (&BLUE[..], &GREEN[..]));
    assert_eq!((at(&b_frames[3], 4, 0, 0), at(&b_frames[3], 4, 2, 2)), (&YELLOW[..], &z[..]));
}

#[cfg(feature = "png")]
#[test]
fn apng_borrowed_matches_owned_and_first_frame_only() {
    use super::frames::ApngFrames;

    let encode_apng = |frames: &[([u8; 4], u8)]| -> Vec<u8> {
        let push = crate::test_fixtures::push_png_chunk;
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = 2u32.to_be_bytes().to_vec();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push(&mut out, b"IHDR", &ihdr);
        let mut actl = (frames.len() as u32).to_be_bytes().to_vec();
        actl.extend_from_slice(&[0; 4]);
        push(&mut out, b"acTL", &actl);
        let mut seq = 0u32;
        for (i, &(rgba, blend)) in frames.iter().enumerate() {
            let mut fc = Vec::with_capacity(26);
            for v in [seq, 2, 2, 0, 0] { fc.extend_from_slice(&v.to_be_bytes()); }
            fc.extend_from_slice(&[0, 1, 0, 10, 0, blend]);
            push(&mut out, b"fcTL", &fc);
            seq += 1;
            let png = crate::test_fixtures::encode_png_solid(2, 2, rgba);
            let (mut pos, mut data) = (8usize, Vec::new());
            while pos + 12 <= png.len() {
                let n = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
                if &png[pos + 4..pos + 8] == b"IDAT" { data.extend_from_slice(&png[pos + 8..pos + 8 + n]); }
                pos += 12 + n;
            }
            if i == 0 {
                push(&mut out, b"IDAT", &data);
            } else {
                let mut fd = seq.to_be_bytes().to_vec();
                fd.extend_from_slice(&data);
                push(&mut out, b"fdAT", &fd);
                seq += 1;
            }
        }
        push(&mut out, b"IEND", &[]);
        out
    };

    let lim = ImageLimits::new();
    let apng = encode_apng(&[(RED, 0), (GREEN, 0)]);
    let (mut b_it, ..) = ApngFrames::open(apng.as_slice(), lim, false).unwrap().unwrap();
    let (mut o_it, ..) = ApngFrames::open(Arc::<[u8]>::from(apng.as_slice()), lim, false).unwrap().unwrap();
    for i in 0..2 {
        assert_eq!(b_it.next_frame().unwrap().unwrap().rgba, o_it.next_frame().unwrap().unwrap().rgba, "frame {i}");
    }
    assert!(b_it.next_frame().is_none() && o_it.next_frame().is_none());

    let dirty = encode_apng(&[([200, 100, 50, 0], 1), (BLUE, 0)]);
    let (mut f_it, ..) = ApngFrames::open(dirty.as_slice(), lim.with_first_frame_only(true), false).unwrap().unwrap();
    let f0 = f_it.next_frame().unwrap().unwrap().rgba;
    assert_eq!(f0, vec![0u8; 16]);
    assert!(f_it.next_frame().is_none());
    let super::AnimatedFirstFrame::Done(Ok((2, 2, fast, _))) = super::decode_first_frame_rgba(&dirty, lim) else {
        panic!("expected decoded APNG first frame");
    };
    assert_eq!(fast, f0);
}