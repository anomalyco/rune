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
    assert_eq!(std::mem::size_of::<El>(), 160);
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

    // Page slice extending past the 20,000pt bottom edge clamps to [0, elem_h] -> 20x50.
    crate::el::used::mark_subtree_capture();
    let tail = rt
        .core_mut()
        .capture_subtree_pixels_with_core(
            "doc",
            SubtreeCaptureOptions::new().rect([0.0, 19_950.0, 20.0, 100.0]),
        )
        .expect("tail page slice must succeed");
    let (w, h, rgba) = tail.to_rgba().unwrap();
    assert_eq!((w, h), (20, 50));
    assert_eq!(pixel_at(&rgba, w, 10, 0), [0, 0, 255, 255]);
    assert_eq!(pixel_at(&rgba, w, 10, 49), [0, 0, 255, 255]);

    // Partially negative and oversized rects clamp to the element's bounds.
    let mut card_rt = Runtime::new((), quadrant_card_view, (100.0, 80.0), Env::new(true, 1.0));
    card_rt.frame(0.0);
    let neg = card_rt
        .core_mut()
        .capture_subtree_pixels_with_core(
            "card",
            SubtreeCaptureOptions::new().rect([-10.0, -5.0, 25.0, 15.0]),
        )
        .expect("partially negative rect must clamp to element bounds");
    let (nw, nh, nrgba) = neg.to_rgba().unwrap();
    assert_eq!((nw, nh), (15, 10));
    assert_eq!(pixel_at(&nrgba, nw, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&nrgba, nw, 14, 9), [255, 0, 0, 255]);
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
        [-20.0, 0.0, 10.0, 10.0],
        [0.0, -20.0, 10.0, 10.0],
        [40.0, 0.0, 10.0, 10.0],
        [0.0, 30.0, 10.0, 10.0],
        [f32::MAX, 0.0, 10.0, 10.0],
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
    // Giant out-of-bounds rect on a 40x30 element clamps to its bounds rather than allocating
    // a huge transparent buffer.
    let clamped = rt
        .core_mut()
        .prepare_subtree_capture_with(
            "card",
            SubtreeCaptureOptions::new()
                .rect([-100.0, -100.0, 16_384.0, 16_384.0])
                .max_bytes(u64::MAX),
        )
        .expect("oversized rect clamps to card bounds");
    assert_eq!(clamped.size, (40, 30));
    // Hostile max_bytes(u64::MAX) is still capped at MAX_CAPTURE_BYTES (16000x12000 = 768 MiB).
    let over_cap = rt
        .core_mut()
        .prepare_subtree_capture_with(
            "card",
            SubtreeCaptureOptions::new().scale(400.0).max_bytes(u64::MAX),
        )
        .err()
        .expect("max_bytes(u64::MAX) must remain capped at MAX_CAPTURE_BYTES");
    assert!(over_cap.contains("exceeding capture limit"), "unexpected error: {over_cap}");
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
    fn assert_tiled_matches(
        view: fn(&(), &mut Cx<()>) -> El,
        viewport: (f32, f32),
        key: &str,
        expected_size: (u32, u32),
        cases: &[(u32, usize, bool)],
    ) {
        let mut rt = Runtime::new((), view, viewport, Env::new(true, 1.0));
        rt.frame(0.0);
        let mut painter = CpuPainter::new(1);
        let capture = rt
            .core_mut()
            .prepare_subtree_capture_with(key, SubtreeCaptureOptions::default())
            .expect("prepare full subtree");
        assert_eq!(capture.size, expected_size, "key={key}");
        let expected = {
            let core = rt.core_mut();
            painter
                .capture_prepared_subtree(&capture, key, &mut core.text.atlas, &core.images)
                .expect("untiled CPU capture")
                .to_rgba()
                .unwrap()
                .2
        };
        let (w, h) = expected_size;
        for &(tile_dim, expected_count, expect_full_width_bands) in cases {
            let (tiles, total_bytes) =
                plan_capture_tiles(w, h, tile_dim, MAX_SUBTREE_CAPTURE_BYTES).expect("plan tiles");
            assert!(tiles.len() > 1, "key={key} tile_dim={tile_dim} must emit multiple tiles");
            assert_eq!(tiles.len(), expected_count, "key={key} tile_dim={tile_dim}");
            if expect_full_width_bands {
                assert!(
                    tiles.iter().all(|t| t.x == 0 && t.width == w),
                    "key={key} tile_dim={tile_dim} must emit full-width vertical bands"
                );
            }
            let mut stitched = vec![0u8; total_bytes];
            for tile in tiles.into_iter().rev() {
                let shifted = capture.shifted_tile(tile.x, tile.y, tile.width, tile.height);
                let tile_rgba = {
                    let core = rt.core_mut();
                    painter
                        .capture_prepared_subtree(&shifted, key, &mut core.text.atlas, &core.images)
                        .expect("tile CPU capture")
                        .to_rgba()
                        .unwrap()
                        .2
                };
                assert!(blit_capture_tile(&mut stitched, w, h, tile, &tile_rgba));
            }
            assert_eq!(
                stitched, expected,
                "stitched pixels must match untiled for key={key} tile_dim={tile_dim}"
            );
        }
    }

    fn tall_card_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 })
            .child(
                el().key("tall")
                    .absolute(20.0, 10.0)
                    .size(40.0, 90.0)
                    .child(el().absolute(0.0, 0.0).size(40.0, 30.0).fill(RED))
                    .child(el().absolute(0.0, 30.0).size(40.0, 30.0).fill(GREEN))
                    .child(el().absolute(0.0, 60.0).size(20.0, 30.0).fill(BLUE))
                    .child(el().absolute(20.0, 60.0).size(20.0, 30.0).fill(YELLOW)),
            )
    }

    // 2D non-divisible grid tiling on 40x30 (3x2 = 6 tiles) and genuine full-width vertical-band
    // tiling on tall 40x90 (tile_dim=40 -> 3 bands, tile_dim=45 -> 2 bands), stitched in reverse.
    assert_tiled_matches(quadrant_card_view, (100.0, 80.0), "card", (40, 30), &[
        (16, 6, false),
        (17, 6, false),
    ]);
    assert_tiled_matches(tall_card_view, (100.0, 120.0), "tall", (40, 90), &[
        (40, 3, true),
        (45, 2, true),
    ]);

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

#[test]
fn tiled_capture_masks_secure_node_crossing_tile_boundary() {
    fn render_tiled_and_sliced(secret: &'static str) -> (Vec<u8>, Vec<u8>, usize) {
        let mut rt = Runtime::new(
            secret,
            |s: &&'static str, _| {
                el().w_full().h_full().child(
                    el().key("sec")
                        .size(120.0, 60.0)
                        .child(
                            text(*s)
                                .absolute(8.0, 14.0)
                                .size(104.0, 24.0)
                                .font(TextStyle::new(16.0, 400.0))
                                .color(Color::WHITE)
                                .secure(),
                        )
                        .child(
                            el().absolute(8.0, 40.0).size(104.0, 20.0).secure().child(
                                text(*s).font(TextStyle::new(16.0, 400.0)).color(Color::WHITE),
                            ),
                        ),
                )
            },
            (140.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let mut painter = CpuPainter::new(1);
        let capture = rt
            .core_mut()
            .prepare_subtree_capture_with("sec", SubtreeCaptureOptions::new().scale(2.0))
            .expect("prepare secure subtree");
        assert_eq!(capture.size, (240, 120));
        let untiled = {
            let core = rt.core_mut();
            painter
                .capture_prepared_subtree(&capture, "sec", &mut core.text.atlas, &core.images)
                .expect("untiled secure capture")
                .to_rgba()
                .unwrap()
                .2
        };
        // tile_dim=48 splits 240x120 into 5x3=15 tiles so seams at x=48..192 and y=48, 96 cut
        // directly through both the direct `.secure()` text and inherited `.secure()` container.
        let (tiles, total_bytes) =
            plan_capture_tiles(240, 120, 48, MAX_SUBTREE_CAPTURE_BYTES).expect("plan secure tiles");
        assert_eq!(tiles.len(), 15);
        assert!(tiles.len() > 1);
        let mut stitched = vec![0u8; total_bytes];
        for tile in tiles.into_iter().rev() {
            let shifted = capture.shifted_tile(tile.x, tile.y, tile.width, tile.height);
            let tile_rgba = {
                let core = rt.core_mut();
                painter
                    .capture_prepared_subtree(&shifted, "sec", &mut core.text.atlas, &core.images)
                    .expect("secure tile capture")
                    .to_rgba()
                    .unwrap()
                    .2
            };
            assert!(blit_capture_tile(&mut stitched, 240, 120, tile, &tile_rgba));
        }
        assert_eq!(stitched, untiled, "tiled .secure() capture must match untiled capture");

        let sliced_cap = rt
            .core_mut()
            .prepare_subtree_capture_with(
                "sec",
                SubtreeCaptureOptions::new().scale(2.0).rect([24.0, 20.0, 60.0, 32.0]),
            )
            .expect("prepare cropped secure subtree");
        assert_eq!(sliced_cap.size, (120, 64));
        let sliced = {
            let core = rt.core_mut();
            painter
                .capture_prepared_subtree(&sliced_cap, "sec", &mut core.text.atlas, &core.images)
                .expect("cropped secure capture")
                .to_rgba()
                .unwrap()
                .2
        };
        let cached = rt.core().paint.isolated_text_quads.or_init().len();
        (stitched, sliced, cached)
    }

    let (long_tiled, long_sliced, long_cached) =
        render_tiled_and_sliced("super-secret-passphrase-12345");
    let (short_tiled, short_sliced, short_cached) = render_tiled_and_sliced("x");
    assert_eq!(long_tiled, short_tiled, ".secure() across tile seams must mask identically");
    assert_eq!(long_sliced, short_sliced, ".secure() across crop seams must mask identically");
    assert_eq!(long_cached, 0, "tiled .secure() capture must not populate isolated_text_quads");
    assert_eq!(short_cached, 0, "tiled .secure() capture must not populate isolated_text_quads");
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

#[test]
fn tx_and_runtime_capture_el_render_detached_tree_with_transparent_alpha() {
    #[derive(Default)]
    struct App {
        typed: Option<Result<Pixels, String>>,
        erased: Option<Result<Pixels, String>>,
        bad_size: Option<Result<Pixels, String>>,
        bad_scale: Option<Result<Pixels, String>>,
    }
    let badge = || {
        el().w_full()
            .h_full()
            .child(el().absolute(10.0, 8.0).size(20.0, 12.0).fill(RED))
            .child(text("Hi").color(BLUE).absolute(10.0, 22.0))
    };
    let mut rt = Runtime::new(
        App::default(),
        |_, _: &mut Cx<App>| el().w_full().h_full().fill(GREEN),
        (100.0, 80.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let live_before = rt.instances.clone();

    let sync_px = rt.capture_el_pixels(badge(), (60.0, 40.0), 2.0).expect("sync capture_el_pixels");
    let (sw, sh, srgba) = sync_px.to_rgba().expect("rgba");
    assert_eq!((sw, sh), (120, 80));
    assert_eq!(pixel_at(&srgba, sw, 2, 2)[3], 0, "untouched corner must be transparent (alpha 0)");
    assert_eq!(pixel_at(&srgba, sw, 118, 78)[3], 0, "far corner must be transparent (alpha 0)");
    assert_eq!(pixel_at(&srgba, sw, 30, 24), [255, 0, 0, 255], "red box must render at 2x scale");
    assert_eq!(
        bytemuck::cast_slice::<crate::render::Instance, u32>(&rt.instances),
        bytemuck::cast_slice::<crate::render::Instance, u32>(&live_before),
        "detached capture must not alter the live window's instances",
    );

    rt.update(|_, tx| {
        tx.capture_el(badge(), (60.0, 40.0), 2.0, |s: &mut App, res, _| s.typed = Some(res));
        tx.capture_el_erased(el().size(10.0, 10.0).fill(BLUE), (20.0, 20.0), 1.0, |s, res, _| {
            if let Some(app) = s.cast::<App>() {
                app.erased = Some(res);
            }
        });
        tx.capture_el(el(), (0.0, 20.0), 1.0, |s: &mut App, res, _| s.bad_size = Some(res));
        tx.capture_el(el(), (20.0, 20.0), f32::NAN, |s: &mut App, res, _| s.bad_scale = Some(res));
    });
    rt.frame(0.0);
    rt.frame(0.0);

    let (tw, th, trgba) = rt.state.typed.take().expect("typed delivered").expect("typed ok").to_rgba().unwrap();
    assert_eq!((tw, th), (120, 80));
    assert_eq!(trgba, srgba);
    let (ew, eh, ergba) = rt.state.erased.take().expect("erased delivered").expect("erased ok").to_rgba().unwrap();
    assert_eq!((ew, eh), (20, 20));
    assert_eq!(pixel_at(&ergba, ew, 18, 18)[3], 0);
    assert_eq!(pixel_at(&ergba, ew, 4, 4), [0, 0, 255, 255]);
    assert!(rt.state.bad_size.take().expect("bad_size delivered").is_err());
    assert!(rt.state.bad_scale.take().expect("bad_scale delivered").is_err());
}