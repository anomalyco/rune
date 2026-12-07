//! Deterministic tests for atlas-level animated image pause/resume (`ImageAtlas::set_animated_images_paused`).

use std::sync::{Arc, OnceLock};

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
        motion: Some(Box::new(Motion::eager(chains.collect(), ends, None))),
        intrinsic: None,
        gamut: ColorGamut::Srgb,
    };
    let state = Arc::new(State {
        id: [seed; 32],
        pixels: Pixels::new(),
        decoded: OnceLock::new(),
    });
    let img = Image::new(state);
    img.finish(Ok::<_, ImageError>(decoded));
    img
}

fn pixel_at(atlas: &ImageAtlas, placed: Placed) -> [u8; 4] {
    let page = &atlas.pages[placed.page];
    let off = ((placed.rect[1] * page.width + placed.rect[0]) * 4) as usize;
    [page.data[off], page.data[off + 1], page.data[off + 2], page.data[off + 3]]
}

fn encode_solid_gif(w: u32, h: u32, frames: &[([u8; 4], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
    enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
    for &(rgba, delay_ms) in frames {
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba(rgba));
        let delay = image::Delay::from_numer_denom_ms(delay_ms, 1);
        enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
    }
    drop(enc);
    out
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
    #[cfg(debug_assertions)]
    let copies_at_pause = atlas.copies;
    for t in [1.5, 2.0, 5.0, 100.0, 10_000.0] {
        let (p, next) = atlas.place_at(img.pixels(), [4.0, 4.0], Some(t)).unwrap();
        assert_eq!(p, p1, "slot must remain stable at t={t}");
        assert_eq!(pixel_at(&atlas, p), GREEN, "held frame must not flicker or advance at t={t}");
        assert_eq!(next, None, "paused image must schedule no wake deadline at t={t}");
    }
    #[cfg(debug_assertions)]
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