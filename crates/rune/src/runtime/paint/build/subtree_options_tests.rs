//! Unit tests for `Tx::capture_subtree_with`, `Tx::capture_subtree_with_erased`,
//! `SubtreeCaptureOptions`, band-tiling / grid stitching, `max_bytes` / overflow guards,
//! `.secure()` redaction, and `Pixels::to_png` integration (#9905).

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use rune_paint::{
    CaptureTile, MAX_CAPTURE_TILES, MAX_SUBTREE_CAPTURE_BYTES, blit_capture_tile,
    checked_capture_bytes, plan_capture_tiles,
};

use super::tests::pixel_at;
use crate::render::cpu_boot::CpuPainter;
use crate::{
    Color, Cx, DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, El, Env, Pixels, Runtime, SubtreeCaptureOptions,
    TextStyle, Tx, el, text,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const YELLOW: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };

fn quadrant_card_view(_: &(), _: &mut Cx<()>) -> El {
    quadrant_card_el()
}

fn quadrant_card_el() -> El {
    // 40x30 card at (20, 10) divided into four 20x15 primary-color quadrants over a magenta root.
    el().w_full()
        .h_full()
        .fill(Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 })
        .child(
            el().key("card")
                .absolute(20.0, 10.0)
                .size(40.0, 30.0)
                .child(el().absolute(0.0, 0.0).size(20.0, 15.0).fill(RED))
                .child(el().absolute(20.0, 0.0).size(20.0, 15.0).fill(GREEN))
                .child(el().absolute(0.0, 15.0).size(20.0, 15.0).fill(BLUE))
                .child(el().absolute(20.0, 15.0).size(20.0, 15.0).fill(YELLOW)),
        )
}

#[test]
fn subtree_capture_options_defaults_and_size_invariants() {
    assert_eq!(DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, 256 * 1024 * 1024);
    assert_eq!(DEFAULT_SUBTREE_CAPTURE_MAX_BYTES, MAX_SUBTREE_CAPTURE_BYTES);
    assert_eq!(SubtreeCaptureOptions::DEFAULT_MAX_BYTES, DEFAULT_SUBTREE_CAPTURE_MAX_BYTES);
    assert_eq!(SubtreeCaptureOptions::default(), SubtreeCaptureOptions::new());
    let def = SubtreeCaptureOptions::default();
    assert_eq!(def.scale, None);
    assert_eq!(def.rect, None);
    assert_eq!(def.max_bytes, DEFAULT_SUBTREE_CAPTURE_MAX_BYTES);

    let opts = SubtreeCaptureOptions::new()
        .scale(3.0)
        .rect([4.0, 8.0, 20.0, 10.0])
        .max_bytes(4096);
    assert_eq!(opts.scale, Some(3.0));
    assert_eq!(opts.rect, Some([4.0, 8.0, 20.0, 10.0]));
    assert_eq!(opts.max_bytes, 4096);

    assert!(std::mem::size_of::<Tx>() <= 400);
    assert_eq!(std::mem::size_of::<El>(), 192);
}

#[test]
fn tx_capture_subtree_with_scale_rect_and_erased_delivery() {
    #[derive(Default)]
    struct App {
        scaled: Option<Result<Pixels, String>>,
        sliced: Option<Result<Pixels, String>>,
        erased: Option<Result<Pixels, String>>,
        downscaled: Option<Result<Pixels, String>>,
    }

    let mut rt = Runtime::new(
        App::default(),
        |_: &App, _| quadrant_card_el(),
        (100.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.capture_subtree_with("card", SubtreeCaptureOptions::new().scale(2.0), |s: &mut App, res, _| {
            s.scaled = Some(res);
        });
        // Slice spanning the right half (x=20..40) and bottom half (y=15..30) at 2x -> 40x30 yellow.
        tx.capture_subtree_with(
            "card",
            SubtreeCaptureOptions::new().scale(2.0).rect([20.0, 15.0, 20.0, 15.0]),
            |s: &mut App, res, _| s.sliced = Some(res),
        );
        // Slice crossing the center seam (x=10..30, y=5..25) at 1x -> 20x20 with all 4 quadrants.
        tx.capture_subtree_with_erased(
            "card",
            SubtreeCaptureOptions::new().rect([10.0, 5.0, 20.0, 20.0]),
            |s, res, _| s.downcast::<App>().erased = Some(res),
        );
        tx.capture_subtree_with("card", SubtreeCaptureOptions::new().scale(0.5), |s: &mut App, res, _| {
            s.downscaled = Some(res);
        });
    });
    rt.frame(0.0);
    rt.frame(0.0);

    let (sw, sh, srgba) = rt.state.scaled.unwrap().expect("2x capture").to_rgba().unwrap();
    assert_eq!((sw, sh), (80, 60));
    assert_eq!(pixel_at(&srgba, sw, 10, 10), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&srgba, sw, 60, 10), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&srgba, sw, 10, 45), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&srgba, sw, 60, 45), [255, 255, 0, 255]);

    let (yw, yh, yrgba) = rt.state.sliced.unwrap().expect("2x sliced capture").to_rgba().unwrap();
    assert_eq!((yw, yh), (40, 30));
    assert_eq!(pixel_at(&yrgba, yw, 0, 0), [255, 255, 0, 255]);
    assert_eq!(pixel_at(&yrgba, yw, 39, 29), [255, 255, 0, 255]);

    let (ew, eh, ergba) = rt.state.erased.unwrap().expect("erased sliced capture").to_rgba().unwrap();
    assert_eq!((ew, eh), (20, 20));
    assert_eq!(pixel_at(&ergba, ew, 2, 2), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&ergba, ew, 15, 2), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&ergba, ew, 2, 15), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&ergba, ew, 15, 15), [255, 255, 0, 255]);

    let dw_px = rt.state.downscaled.unwrap().expect("0.5x capture");
    assert_eq!(dw_px.size(), (20, 15));

    #[cfg(feature = "png")]
    {
        let png = dw_px.to_png().expect("captured Pixels::to_png");
        let dec = rune_codecs::png::decode_rgba8(&png, rune_codecs::DecodeLimits::default())
            .expect("decode captured PNG");
        assert_eq!((dec.info.width, dec.info.height), (20, 15));
        assert_eq!(dec.pixels, dw_px.to_rgba().unwrap().2);
    }
}

#[test]
fn rect_pagination_captures_tall_element_exceeding_single_capture_dim() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full().h_full().child(
                el().key("doc")
                    .absolute(0.0, 0.0)
                    .size(20.0, 20_000.0)
                    .child(el().absolute(0.0, 0.0).size(20.0, 100.0).fill(RED))
                    .child(el().absolute(0.0, 19_900.0).size(20.0, 100.0).fill(BLUE)),
            )
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Uncropped legacy capture still rejects > MAX_CAPTURE_DIM (16,384).
    assert!(rt.core_mut().prepare_subtree_capture("doc").is_err());

    // Page slice near the bottom of the 20,000pt element succeeds with bounded memory.
    crate::el::used::mark_subtree_capture();
    let tail = rt
        .core_mut()
        .capture_subtree_pixels_with_core(
            "doc",
            SubtreeCaptureOptions::new().rect([0.0, 19_950.0, 20.0, 100.0]),
        )
        .expect("tail page slice must succeed");
    let (w, h, rgba) = tail.to_rgba().unwrap();
    assert_eq!((w, h), (20, 100));
    assert_eq!(pixel_at(&rgba, w, 10, 10), [0, 0, 255, 255]);
    // Past the 20,000pt bottom edge (local y >= 20,000 -> slice y >= 50) stays transparent.
    assert_eq!(pixel_at(&rgba, w, 10, 75), [0, 0, 0, 0]);
}

#[test]
fn prepare_subtree_capture_with_rejects_invalid_scale_rect_and_max_bytes() {
    let mut rt = Runtime::new((), quadrant_card_view, (100.0, 80.0), Env::new(true, 1.0));
    assert!(
        rt.core_mut()
            .prepare_subtree_capture_with("card", SubtreeCaptureOptions::default())
            .is_err(),
        "unbuilt runtime must Err"
    );
    rt.frame(0.0);

    for bad_scale in [0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e35] {
        assert!(
            rt.core_mut()
                .prepare_subtree_capture_with("card", SubtreeCaptureOptions::new().scale(bad_scale))
                .is_err(),
            "scale {bad_scale:?} must be rejected"
        );
    }

    for bad_rect in [
        [0.0, 0.0, 0.0, 10.0],
        [0.0, 0.0, 10.0, 0.0],
        [0.0, 0.0, -5.0, 10.0],
        [0.0, 0.0, 10.0, -5.0],
        [f32::NAN, 0.0, 10.0, 10.0],
        [0.0, f32::INFINITY, 10.0, 10.0],
        [0.0, 0.0, f32::INFINITY, 10.0],
        [0.0, 0.0, 0.01, 10.0],
    ] {
        assert!(
            rt.core_mut()
                .prepare_subtree_capture_with("card", SubtreeCaptureOptions::new().rect(bad_rect))
                .is_err(),
            "rect {bad_rect:?} must be rejected"
        );
    }

    // 40x30 RGBA8 = 4800 bytes: exact limit succeeds, limit - 1 and 0 fail.
    let exact = 40u64 * 30 * 4;
    assert!(
        rt.core_mut()
            .prepare_subtree_capture_with("card", SubtreeCaptureOptions::new().max_bytes(exact))
            .is_ok()
    );
    assert!(
        rt.core_mut()
            .prepare_subtree_capture_with("card", SubtreeCaptureOptions::new().max_bytes(exact - 1))
            .is_err()
    );
    assert!(
        rt.core_mut()
            .prepare_subtree_capture_with("card", SubtreeCaptureOptions::new().max_bytes(0))
            .is_err()
    );
    // Hostile max_bytes(u64::MAX) is still capped at MAX_CAPTURE_BYTES (16384x16384 = 1 GiB).
    assert!(
        rt.core_mut()
            .prepare_subtree_capture_with(
                "card",
                SubtreeCaptureOptions::new()
                    .rect([0.0, 0.0, 16_384.0, 16_384.0])
                    .max_bytes(u64::MAX),
            )
            .is_err()
    );
    // Overflow and tile-count guards in `rune_paint`.
    assert_eq!(checked_capture_bytes(0, 10, MAX_SUBTREE_CAPTURE_BYTES), None);
    assert_eq!(checked_capture_bytes(u32::MAX, u32::MAX, u64::MAX), None);
    assert!(plan_capture_tiles(u32::MAX, u32::MAX, 4096, u64::MAX).is_err());
    assert!(plan_capture_tiles(1, (MAX_CAPTURE_TILES as u32) + 1, 1, MAX_SUBTREE_CAPTURE_BYTES).is_err());
    let (single, bytes) = plan_capture_tiles(10, 10, 16, 400).expect("exact 10x10 plan");
    assert_eq!(bytes, 400);
    assert_eq!(single, vec![CaptureTile { x: 0, y: 0, width: 10, height: 10 }]);
}

#[test]
fn hosted_prepare_allows_tiling_for_with_and_preserves_legacy_rejection() {
    #[derive(Default)]
    struct App {
        legacy: Option<Result<Pixels, String>>,
        tiled: Option<Result<Pixels, String>>,
    }

    let mut rt = Runtime::new(
        App::default(),
        |_: &App, _| {
            el().w_full()
                .h_full()
                .child(el().key("wide").size(80.0, 10.0).fill(Color::WHITE))
        },
        (100.0, 20.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_subtree_capture_hosted(true);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.capture_subtree("wide", |s: &mut App, res, _| s.legacy = Some(res));
        tx.capture_subtree_with(
            "wide",
            SubtreeCaptureOptions::new().max_bytes(4096),
            |s: &mut App, res, _| s.tiled = Some(res),
        );
    });
    rt.frame(0.0);

    let (prepared, resolved_now) = rt.core_mut().prepare_pending_subtree_captures_with(32);
    assert!(resolved_now, "legacy oversize capture must resolve immediately");
    assert_eq!(prepared.len(), 1, "capture_subtree_with must stay prepared for tiling");
    let (_, cap, max_bytes, allow_tiling) = &prepared[0];
    assert_eq!(cap.size, (80, 10));
    assert_eq!(*max_bytes, 4096);
    assert!(*allow_tiling);

    rt.frame(0.0);
    assert!(
        rt.state
            .legacy
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap_err()
            .contains("exceeds GPU max texture size 32")
    );
    assert!(rt.state.tiled.is_none());
}

#[test]
fn tiled_shift_and_blit_stitch_seam_free_matching_untiled_cpu_capture() {
    let mut rt = Runtime::new((), quadrant_card_view, (100.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut painter = CpuPainter::new(1);
    let capture = rt
        .core_mut()
        .prepare_subtree_capture_with("card", SubtreeCaptureOptions::default())
        .expect("prepare full card");
    let expected = {
        let core = rt.core_mut();
        painter
            .capture_prepared_subtree(&capture, "card", &mut core.text.atlas, &core.images)
            .expect("untiled CPU capture")
            .to_rgba()
            .unwrap()
            .2
    };

    // Test both vertical-band tiling (width fits, height split) and 2D non-divisible grid tiling,
    // stitching in reverse order to verify order independence.
    for (tile_dim, expected_count) in [(16, 6), (40, 2), (17, 6)] {
        let (tiles, total_bytes) = plan_capture_tiles(40, 30, tile_dim, MAX_SUBTREE_CAPTURE_BYTES)
            .expect("plan tiles");
        assert_eq!(tiles.len(), expected_count, "tile_dim={tile_dim}");
        let mut stitched = vec![0u8; total_bytes];
        for tile in tiles.into_iter().rev() {
            let shifted = capture.shifted_tile(tile.x, tile.y, tile.width, tile.height);
            let tile_rgba = {
                let core = rt.core_mut();
                painter
                    .capture_prepared_subtree(&shifted, "card", &mut core.text.atlas, &core.images)
                    .expect("tile CPU capture")
                    .to_rgba()
                    .unwrap()
                    .2
            };
            assert!(blit_capture_tile(&mut stitched, 40, 30, tile, &tile_rgba));
        }
        assert_eq!(stitched, expected, "stitched pixels must match untiled for tile_dim={tile_dim}");
    }

    // Out-of-bounds and mismatched lengths are rejected without panicking.
    let mut dst = vec![0u8; 4 * 4 * 4];
    assert!(!blit_capture_tile(&mut dst, 4, 4, CaptureTile { x: 3, y: 0, width: 2, height: 1 }, &[0u8; 8]));
    assert!(!blit_capture_tile(&mut dst, 4, 4, CaptureTile { x: u32::MAX, y: 0, width: 1, height: 1 }, &[0u8; 4]));
    assert!(!blit_capture_tile(&mut dst, 4, 4, CaptureTile { x: 0, y: 0, width: 1, height: 1 }, &[0u8; 3]));
    assert!(!blit_capture_tile(&mut dst[..4], 4, 4, CaptureTile { x: 0, y: 0, width: 1, height: 1 }, &[0u8; 4]));
}

#[test]
fn capture_subtree_with_preserves_secure_text_masking_and_cache_isolation() {
    fn capture_secret(secret: &'static str) -> (Vec<u8>, usize) {
        struct App {
            secret: &'static str,
            out: Option<Result<Pixels, String>>,
        }
        let mut rt = Runtime::new(
            App { secret, out: None },
            |s: &App, _| {
                el().w_full().h_full().child(
                    el().key("sec").size(160.0, 32.0).child(
                        text(s.secret).font(TextStyle::new(16.0, 400.0)).color(Color::WHITE).secure(),
                    ),
                )
            },
            (180.0, 48.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.capture_subtree_with(
                "sec",
                SubtreeCaptureOptions::new().scale(2.0),
                |s: &mut App, res, _| s.out = Some(res),
            );
        });
        rt.frame(0.0);
        rt.frame(0.0);
        let px = rt.state.out.take().unwrap().expect("secure subtree capture");
        let (w, h, rgba) = px.to_rgba().unwrap();
        assert_eq!((w, h), (320, 64));
        let cached = rt.core().paint.isolated_text_quads.or_init().len();
        (rgba, cached)
    }

    let (long_rgba, long_cached) = capture_secret("super-secret-passphrase-12345");
    let (short_rgba, short_cached) = capture_secret("x");
    assert_eq!(long_rgba, short_rgba, ".secure() text must mask content and length identically");
    assert_eq!(long_cached, 0, ".secure() text must not populate isolated_text_quads");
    assert_eq!(short_cached, 0, ".secure() text must not populate isolated_text_quads");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gpu_tiled_readback_matches_untiled_capture() {
    use crate::render::subtree_readback::SubtreeReadbackQueue;
    use crate::render::{Gpu, OFFSCREEN_FORMAT, Renderer};

    let Some(gpu) = Gpu::test_headless() else { return };
    let mut rt = Runtime::new((), quadrant_card_view, (100.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let expected = renderer
        .capture_subtree_pixels(&gpu.device, &gpu.queue, &mut rt, "card")
        .expect("untiled GPU capture")
        .to_rgba()
        .unwrap()
        .2;

    let prepared = rt
        .core_mut()
        .prepare_subtree_capture_with("card", SubtreeCaptureOptions::default())
        .expect("prepare card");
    let mut queue = SubtreeReadbackQueue::default();
    let core = rt.core_mut();
    let immediate = queue.submit_prepared_with_max_dim(
        &gpu,
        &mut renderer,
        &mut core.images,
        &mut core.text.atlas,
        &[(42, prepared, MAX_SUBTREE_CAPTURE_BYTES, true)],
        16,
        || {},
    );
    assert!(immediate.is_empty(), "tiled GPU submit must succeed asynchronously");
    let mut done = Vec::new();
    for _ in 0..64 {
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely())
            .expect("poll readback");
        done.extend(queue.poll(Some(&gpu.device), false));
        if queue.is_empty() {
            break;
        }
    }
    assert!(queue.is_empty(), "tiled GPU readback must complete");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, 42);
    let (w, h, rgba) = done[0].1.as_ref().expect("tiled GPU pixels").to_rgba().unwrap();
    assert_eq!((w, h), (40, 30));
    assert_eq!(rgba, expected, "tiled GPU readback must match untiled capture byte-for-byte");
}