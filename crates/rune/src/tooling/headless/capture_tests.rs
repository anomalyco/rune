//! Unit and end-to-end headless tests for script `resize` capture-target resizing across
//! `--snap`, `--out`, `--strip`, `--scale`, `--until-idle`, multi-resize, and transparent alpha
//! surfaces.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};

use rune_json::Value;

use super::{OutputSink, clamped_dims_px, crop_strided_rgba8, fit_frame_size, readback_depth_for, shot_needs_decoded_pixels};
use crate::tooling::{Args, Shot, headless, headless_run, record};
use crate::{App, AppSpec, Color, Cx, El, el};

const TEAL: Color = Color { r: 0.0, g: 0.75, b: 0.6, a: 1.0 };
const SEMI_BLUE: Color = Color { r: 0.2, g: 0.4, b: 1.0, a: 0.5 };

fn tmp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rune-headless-resize-{tag}-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn fill_app(size: (f32, f32), color: Color) -> App<Color> {
    let spec = AppSpec::new("resize-snap", size, || TEAL, |c: &Color, _: &mut Cx<Color>| -> El {
        el().key("root").w_full().h_full().fill(*c)
    });
    App::new(spec).init(move || color)
}

fn parse_args(v: &[&str]) -> Args {
    Args::parse_from(v.iter().map(|s| (*s).to_owned()).collect())
}

#[test]
fn clamped_dims_px_scales_rounds_and_clamps_bounds() {
    assert_eq!(clamped_dims_px((100.0, 80.0), 1.0, 8192), (100, 80));
    assert_eq!(clamped_dims_px((100.0, 80.0), 2.0, 8192), (200, 160));
    assert_eq!(clamped_dims_px((121.0, 61.0), 1.5, 8192), (182, 92));
    assert_eq!(clamped_dims_px((1.0, 1.0), 0.25, 8192), (1, 1));
    assert_eq!(clamped_dims_px((0.0, -50.0), 2.0, 8192), (1, 1));
    assert_eq!(clamped_dims_px((f32::NAN, f32::NEG_INFINITY), 2.0, 8192), (1, 1));
    assert_eq!(clamped_dims_px((f32::INFINITY, 5000.0), 2.0, 4096), (4096, 4096));
    assert_eq!(clamped_dims_px((10.0, 10.0), 1.0, 0), (1, 1));
}

#[test]
fn fit_frame_size_borrows_matching_and_crops_or_pads_mismatches() {
    let px = vec![
        1, 2, 3, 255, 4, 5, 6, 255,
        7, 8, 9, 255, 10, 11, 12, 255,
    ];
    let same = fit_frame_size(&px, (2, 2), (2, 2));
    assert!(matches!(same, Cow::Borrowed(_)));
    assert_eq!(same.as_ref(), px.as_slice());

    // Shrinking fixed size crops top-left without skewing row stride.
    let cropped = fit_frame_size(&px, (2, 2), (1, 2));
    assert_eq!(cropped.as_ref(), &[1, 2, 3, 255, 7, 8, 9, 255]);

    // Growing fixed size preserves pixels top-left and zero-pads new columns/rows.
    let padded = fit_frame_size(&px, (2, 2), (3, 2));
    assert_eq!(
        padded.as_ref(),
        &[
            1, 2, 3, 255, 4, 5, 6, 255, 0, 0, 0, 0,
            7, 8, 9, 255, 10, 11, 12, 255, 0, 0, 0, 0,
        ]
    );
}

#[test]
fn output_sink_locks_strip_and_allows_resized_snap_and_out() {
    let dir = tmp_dir("sink-lock");
    let snap = dir.join("snap.png");
    let out = dir.join("frames");
    let strip = dir.join("strip.png");
    let args = parse_args(&[
        "--scale", "1",
        "--snap", snap.to_str().unwrap(),
        "--out", out.to_str().unwrap(),
        "--strip", strip.to_str().unwrap(),
    ]);
    let clip_crop = Cell::new(None);
    let snap_crop = Cell::new(None);
    let cpu_boot = RefCell::new(None);
    let mut sink = OutputSink {
        args: &args,
        scale: 1.0,
        start_frame: 0,
        gap: 4,
        writer: record::Writer::new((2, 2)),
        pending_sink: None,
        strip: Vec::new(),
        strip_size: None,
        video_size: None,
        crops_px: Vec::new(),
        frames_written: 0,
        clip_crop: &clip_crop,
        snap_crop: &snap_crop,
        cpu_boot: &cpu_boot,
    };
    let frame0 = super::super::frame::FrameShot {
        shot: Shot { k: 0, dump: true, video: false, sink: false, snap: false },
        chrome: None,
        size: (2.0, 2.0),
        wp: 2,
        hp: 2,
        time_s: 0.0,
    };
    sink.deliver(frame0, vec![200; 2 * 2 * 4]).unwrap();
    let frame1 = super::super::frame::FrameShot {
        shot: Shot { k: 1, dump: true, video: false, sink: false, snap: true },
        chrome: None,
        size: (4.0, 3.0),
        wp: 4,
        hp: 3,
        time_s: 1.0 / 60.0,
    };
    sink.deliver(frame1, vec![100; 4 * 3 * 4]).unwrap();
    let strip_tiles = std::mem::take(&mut sink.strip);
    let strip_size = sink.strip_size;
    let crops_px = std::mem::take(&mut sink.crops_px);
    sink.writer.finish().unwrap();

    assert_eq!(strip_size, Some((2, 2)));
    assert_eq!(strip_tiles.len(), 2);
    assert_eq!(strip_tiles[0].len(), 2 * 2 * 4);
    assert_eq!(strip_tiles[1].len(), 2 * 2 * 4);
    crate::tooling::write_strip(&strip, &strip_tiles, strip_size.unwrap(), &crops_px, 4, 2).unwrap();
    assert_eq!(crate::tooling::test_png::open(&strip).unwrap().dimensions(), (8, 2));
    assert_eq!(crate::tooling::test_png::open(&snap).unwrap().dimensions(), (4, 3));
    assert_eq!(crate::tooling::test_png::open(out.join("frame_0000.png")).unwrap().dimensions(), (2, 2));
    assert_eq!(crate::tooling::test_png::open(out.join("frame_0001.png")).unwrap().dimensions(), (4, 3));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn script_resize_updates_snap_dimensions_for_explicit_at_and_until_idle() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("grow");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t": 0.02, "type": "resize", "dw": 60, "dh": 40, "dur": 0.05}]"#).unwrap();

    // Explicit --at exercises the async readback -> OutputSink::deliver path.
    let snap_at = dir.join("at.png");
    let clip_at = dir.join("at.json");
    headless(
        fill_app((100.0, 80.0), TEAL),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--size", "100x80",
            "--scale", "1",
            "--fps", "60",
            "--at", "0.15",
            "--snap", snap_at.to_str().unwrap(),
            "--clip-out", clip_at.to_str().unwrap(),
        ]),
    );
    let img = crate::tooling::test_png::open(&snap_at).unwrap();
    assert_eq!(img.dimensions(), (160, 120));
    let corner = img.get_pixel(150, 110).0;
    assert!(corner[1] > 170 && corner[2] > 130 && corner[0] < 10 && corner[3] == 255, "expanded pixel should be painted teal: {corner:?}");
    let clip: Value = rune_json::parse_owned(&std::fs::read_to_string(&clip_at).unwrap()).unwrap();
    assert_eq!(clip["sizePt"], rune_json::json!([160.0, 120.0]));
    assert_eq!(clip["pixelSize"], rune_json::json!([160, 120]));

    // Early stop via --until-idle exercises clip::finish_snapshot against state.target.
    let snap_idle = dir.join("idle.png");
    headless(
        fill_app((100.0, 80.0), TEAL),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--size", "100x80",
            "--scale", "1",
            "--fps", "60",
            "--until-idle", "0.05",
            "--max-duration", "2",
            "--snap", snap_idle.to_str().unwrap(),
        ]),
    );
    let idle_img = crate::tooling::test_png::open(&snap_idle).unwrap();
    assert_eq!(idle_img.dimensions(), (160, 120));
    let idle_corner = idle_img.get_pixel(150, 110).0;
    assert!(idle_corner[1] > 170 && idle_corner[2] > 130 && idle_corner[3] == 255, "finish_snapshot expanded pixel: {idle_corner:?}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn script_resize_handles_multi_resize_scale_factor_and_min_clamp() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("multi-scale");
    let script = dir.join("multi.json");
    std::fs::write(
        &script,
        r#"[
            {"t": 0.02, "type": "resize", "dw": 60, "dh": 40, "dur": 0.04},
            {"t": 0.12, "type": "resize", "dw": -80, "dh": -30, "dur": 0.04}
        ]"#,
    ).unwrap();

    let mid = dir.join("mid.png");
    headless(
        fill_app((100.0, 80.0), TEAL),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--scale", "2",
            "--fps", "60",
            "--at", "0.09",
            "--snap", mid.to_str().unwrap(),
        ]),
    );
    assert_eq!(crate::tooling::test_png::open(&mid).unwrap().dimensions(), (320, 240));

    let end = dir.join("end.png");
    headless(
        fill_app((100.0, 80.0), TEAL),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--scale", "2",
            "--fps", "60",
            "--at", "0.22",
            "--snap", end.to_str().unwrap(),
        ]),
    );
    assert_eq!(crate::tooling::test_png::open(&end).unwrap().dimensions(), (160, 180));

    // Fractional scale factor rounding: (100+21)*1.5 = 181.5 -> 182, (80-19)*1.5 = 91.5 -> 92.
    let frac_script = dir.join("frac.json");
    std::fs::write(&frac_script, r#"[{"t": 0.02, "type": "resize", "dw": 21, "dh": -19, "dur": 0.03}]"#).unwrap();
    let frac = dir.join("frac.png");
    headless(
        fill_app((100.0, 80.0), TEAL),
        parse_args(&[
            "--script", frac_script.to_str().unwrap(),
            "--scale", "1.5",
            "--fps", "60",
            "--at", "0.10",
            "--snap", frac.to_str().unwrap(),
        ]),
    );
    assert_eq!(crate::tooling::test_png::open(&frac).unwrap().dimensions(), (182, 92));

    // Oversized negative delta at sub-unit scale clamps cleanly to 1x1 physical pixel.
    let tiny_script = dir.join("tiny.json");
    std::fs::write(&tiny_script, r#"[{"t": 0.02, "type": "resize", "dw": -9999, "dh": -9999, "dur": 0.02}]"#).unwrap();
    let tiny = dir.join("tiny.png");
    headless(
        fill_app((40.0, 40.0), TEAL),
        parse_args(&[
            "--script", tiny_script.to_str().unwrap(),
            "--scale", "0.25",
            "--fps", "60",
            "--at", "0.08",
            "--snap", tiny.to_str().unwrap(),
        ]),
    );
    assert_eq!(crate::tooling::test_png::open(&tiny).unwrap().dimensions(), (1, 1));

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn script_resize_recreates_transparent_alpha_surface() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("transparent");
    let script = dir.join("script.json");
    std::fs::write(&script, r#"[{"t": 0.02, "type": "resize", "dw": 50, "dh": 30, "dur": 0.04}]"#).unwrap();
    let snap = dir.join("alpha.png");
    super::super::headless_configured(
        fill_app((60.0, 40.0), SEMI_BLUE),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--scale", "1",
            "--fps", "60",
            "--at", "0.12",
            "--snap", snap.to_str().unwrap(),
        ]),
        true,
    );
    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (110, 70));
    let px = img.get_pixel(100, 60).0;
    assert!(px[2] > 200 && px[3] > 100 && px[3] < 160, "expanded transparent pixel keeps semi-alpha blue: {px:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn script_resize_preserves_strip_and_resizes_out_and_snap_frames() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = headless_run::test_turn();
    let dir = tmp_dir("strip-out");
    let script = dir.join("script.json");
    std::fs::write(
        &script,
        r#"[
            {"t": 0.05, "type": "resize", "dw": 40, "dh": 30, "dur": 0.02},
            {"t": 0.15, "type": "resize", "dw": -50, "dh": -40, "dur": 0.02}
        ]"#,
    ).unwrap();
    let out = dir.join("frames");
    let strip = dir.join("strip.png");
    let snap = dir.join("end.png");
    headless(
        fill_app((80.0, 60.0), TEAL),
        parse_args(&[
            "--script", script.to_str().unwrap(),
            "--scale", "1",
            "--fps", "20",
            "--frames", "6",
            "--every", "2",
            "--cols", "3",
            "--out", out.to_str().unwrap(),
            "--strip", strip.to_str().unwrap(),
            "--snap", snap.to_str().unwrap(),
        ]),
    );
    // Frames 0 (t=0.00), 2 (t=0.10), 4 (t=0.20) dumped; snap at end frame 5 (t=0.25).
    assert_eq!(crate::tooling::test_png::open(out.join("frame_0000.png")).unwrap().dimensions(), (80, 60));
    assert_eq!(crate::tooling::test_png::open(out.join("frame_0002.png")).unwrap().dimensions(), (120, 90));
    assert_eq!(crate::tooling::test_png::open(out.join("frame_0004.png")).unwrap().dimensions(), (70, 50));
    assert_eq!(crate::tooling::test_png::open(&snap).unwrap().dimensions(), (70, 50));
    // Strip locked to first dumped frame (80x60), 3 columns with 4px gap at scale 1.
    assert_eq!(crate::tooling::test_png::open(&strip).unwrap().dimensions(), (80 * 3 + 4 * 2, 60));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn single_frame_and_first_pixels_capture_use_depth_one_and_skip_unconsumed_decode() {
    assert_eq!(readback_depth_for(&parse_args(&["--first-pixels"])), 1);
    assert_eq!(readback_depth_for(&parse_args(&["--frames", "1"])), 1);
    assert_eq!(readback_depth_for(&parse_args(&["--first-pixels", "--snap", "out.png"])), 1);
    assert_eq!(readback_depth_for(&parse_args(&["--frames", "4"])), record::DEPTH);
    assert_eq!(readback_depth_for(&parse_args(&["--first-pixels", "--frames", "4"])), record::DEPTH);
    assert_eq!(readback_depth_for(&parse_args(&["--first-pixels", "--video", "out.mp4"])), record::DEPTH);

    assert!(!shot_needs_decoded_pixels(Shot { k: 0, dump: false, video: false, sink: false, snap: false }));
    assert!(shot_needs_decoded_pixels(Shot { k: 0, dump: false, video: false, sink: false, snap: true }));
    assert!(shot_needs_decoded_pixels(Shot { k: 0, dump: true, video: false, sink: false, snap: false }));
    assert!(shot_needs_decoded_pixels(Shot { k: 0, dump: false, video: true, sink: false, snap: false }));
    assert!(shot_needs_decoded_pixels(Shot { k: 0, dump: false, video: false, sink: true, snap: false }));
}

fn make_rgba8_pair(w: u32, h: u32, padded_row: u32) -> (Vec<u8>, Vec<u8>) {
    let row_bytes = w as usize * 4;
    assert!(padded_row as usize >= row_bytes);
    let mut tight = Vec::with_capacity(row_bytes * h as usize);
    let mut strided = vec![0xA5u8; padded_row as usize * h as usize];
    for y in 0..h {
        let row_start = y as usize * padded_row as usize;
        for x in 0..w {
            let px = [
                x.wrapping_mul(7).wrapping_add(y.wrapping_mul(13)) as u8,
                x.wrapping_mul(3).wrapping_add(y.wrapping_mul(17)) as u8,
                x.wrapping_add(y.wrapping_mul(5)).wrapping_add(29) as u8,
                200u8.wrapping_add((x ^ y) as u8),
            ];
            tight.extend_from_slice(&px);
            let off = row_start + x as usize * 4;
            strided[off..off + 4].copy_from_slice(&px);
        }
    }
    (tight, strided)
}

#[test]
fn crop_strided_rgba8_matches_crop_for_padded_and_unpadded_buffers() {
    let cases: &[(u32, u32, u32, &[[u32; 4]])] = &[
        (
            100,
            50,
            512,
            &[[0, 0, 100, 50], [13, 7, 37, 29], [0, 0, 1, 1], [99, 49, 1, 1], [80, 40, 20, 10], [99, 10, 1, 15]],
        ),
        (64, 32, 256, &[[0, 0, 64, 32], [5, 3, 50, 20]]),
        (256, 128, 1024, &[[0, 0, 256, 128], [17, 23, 199, 81], [0, 127, 256, 1]]),
    ];
    for &(w, h, padded_row, rects) in cases {
        let (tight, strided) = make_rgba8_pair(w, h, padded_row);
        for &rect in rects {
            let expected = crate::tooling::crop::crop(&tight, w, rect);
            assert_eq!(
                crop_strided_rgba8(&strided, w, h, padded_row, rect).as_deref(),
                Some(expected.as_slice()),
                "mismatch for {w}x{h} (stride {padded_row}) rect {rect:?}",
            );
        }
    }
}

#[test]
fn crop_strided_rgba8_clamps_out_of_bounds_empty_and_truncated_inputs() {
    let (tight, strided) = make_rgba8_pair(100, 50, 512);
    assert_eq!(
        crop_strided_rgba8(&strided, 100, 50, 512, [80, 40, 50, 50]).as_deref(),
        Some(crate::tooling::crop::crop(&tight, 100, [80, 40, 20, 10]).as_slice()),
    );
    assert_eq!(
        crop_strided_rgba8(&strided, 100, 50, 512, [90, 45, u32::MAX, u32::MAX]).as_deref(),
        Some(crate::tooling::crop::crop(&tight, 100, [90, 45, 10, 5]).as_slice()),
    );
    for rect in [[10, 10, 0, 20], [10, 10, 20, 0], [0, 0, 0, 0], [100, 10, 5, 5], [10, 50, 5, 5], [u32::MAX, u32::MAX, 4, 4]] {
        assert_eq!(crop_strided_rgba8(&strided, 100, 50, 512, rect), Some(Vec::new()), "rect {rect:?}");
    }
    assert_eq!(crop_strided_rgba8(&[], 0, 0, 0, [0, 0, 10, 10]), Some(Vec::new()));
    // Exact final pixel row without trailing row padding succeeds; one byte shorter returns None.
    let exact_last = 49 * 512 + 100 * 4;
    assert_eq!(crop_strided_rgba8(&strided[..exact_last], 100, 50, 512, [0, 0, 100, 50]).as_deref(), Some(tight.as_slice()));
    assert_eq!(crop_strided_rgba8(&strided[..exact_last - 1], 100, 50, 512, [0, 0, 100, 50]), None);
    assert_eq!(crop_strided_rgba8(&[0u8; 3], 1, 1, 4, [0, 0, 1, 1]), None);
}

#[cfg(feature = "desktop-shell")]
#[test]
fn snap_composites_open_simulated_popup() {
    use crate::popup::{PopupHost, PopupPlacement, PopupSpec};
    use crate::Tx;

    const BG: Color = Color { r: 0.1, g: 0.15, b: 0.4, a: 1.0 };
    const POPUP_GREEN: Color = Color { r: 0.0, g: 0.85, b: 0.2, a: 1.0 };

    #[derive(Default)]
    struct State {
        host: PopupHost,
    }

    fn popup_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(POPUP_GREEN)
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BG)
    }

    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        if !s.host.has_live_popups() {
            let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 30.0, (80.0, 50.0)));
            let _ = s.host.open_stateful(&spec, |_| (), popup_view);
        }
        let _ = s.host.poll_events();
        let _ = s.host.schedule_retry_wake(tx);
        false
    }

    let _turn = headless_run::test_turn();
    let dir = tmp_dir("popup-snap");
    let snap = dir.join("out.png");
    let app = App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("popup-snap", (200.0, 120.0), State::default, view)
    });
    headless(
        app,
        parse_args(&[
            "--size", "200x120",
            "--scale", "1",
            "--snap", snap.to_str().unwrap(),
        ]),
    );
    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (200, 120));
    let outside = img.get_pixel(5, 5).0;
    assert!(outside[2] > outside[1] && outside[3] == 255, "background pixel outside popup: {outside:?}");
    let inside = img.get_pixel(60, 55).0;
    assert!(inside[1] > 170 && inside[0] < 30 && inside[3] == 255, "popup pixel should be green: {inside:?}");
    assert!(!rune_host::app::headless_run::has_headless_popup_snapshots());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(feature = "desktop-shell")]
#[test]
fn try_run_script_snap_opens_default_popup_host() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::popup::{PopupHost, PopupOutcome, PopupPlacement, PopupSpec};

    const BG: Color = Color { r: 0.1, g: 0.15, b: 0.4, a: 1.0 };
    const POPUP_GREEN: Color = Color { r: 0.0, g: 0.85, b: 0.2, a: 1.0 };

    struct State {
        host: PopupHost,
        opened_initial: Arc<AtomicBool>,
        handler_host_simulated: Arc<AtomicBool>,
    }

    fn menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(POPUP_GREEN)
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("open")
                .absolute(10.0, 10.0)
                .size(80.0, 24.0)
                .fill(Color::BLACK)
                .on_press(|s: &mut State| {
                    let fresh = PopupHost::new();
                    s.handler_host_simulated.store(fresh.is_simulated(), Ordering::SeqCst);
                    let spec = PopupSpec::new(PopupPlacement::at_point(20.0, 50.0, (120.0, 60.0)))
                        .dismiss_on_outside_click(false);
                    if let PopupOutcome::Native(_) = s.host.open_shared(&spec, menu) {
                        s.opened_initial.store(true, Ordering::SeqCst);
                    }
                }),
        )
    }

    let dir = tmp_dir("try-run-popup-snap");
    let script = dir.join("script.json");
    let snap = dir.join("out.png");
    std::fs::write(
        &script,
        r#"{"events":[{"t":0.1,"type":"tap","key":"open"},{"t":0.4,"type":"mark","name":"open"}]}"#,
    )
    .unwrap();

    let opened_initial = Arc::new(AtomicBool::new(false));
    let handler_host_simulated = Arc::new(AtomicBool::new(false));
    let o_init = Arc::clone(&opened_initial);
    let h_sim = Arc::clone(&handler_host_simulated);

    let prev_vp = rune_host::app::headless_run::headless_popup_viewport();
    let app = App::new(AppSpec::new(
        "try-run-popup",
        (240.0, 160.0),
        || State {
            host: PopupHost::new(),
            opened_initial: Arc::new(AtomicBool::new(false)),
            handler_host_simulated: Arc::new(AtomicBool::new(false)),
        },
        view,
    ))
    .init(move || State {
        host: PopupHost::new(),
        opened_initial: o_init,
        handler_host_simulated: h_sim,
    })
    .popup_host(|s: &mut State| &mut s.host)
    .args(
        [
            "--scale",
            "1",
            "--script",
            script.to_str().unwrap(),
            "--snap",
            snap.to_str().unwrap(),
            "--at",
            "mark:open",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    app.try_run().expect("headless try_run should succeed");

    assert!(opened_initial.load(Ordering::SeqCst), "initial PopupHost::new() should open a simulated popup");
    assert!(handler_host_simulated.load(Ordering::SeqCst), "handler-created PopupHost::new() should be simulated");
    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (240, 160));
    let outside = img.get_pixel(220, 10).0;
    assert!(outside[2] > outside[1] && outside[3] == 255, "background pixel outside popup: {outside:?}");
    let inside = img.get_pixel(80, 80).0;
    assert!(inside[1] > 170 && inside[0] < 30 && inside[3] == 255, "popup pixel should be green: {inside:?}");
    assert!(!rune_host::app::headless_run::has_headless_popup_snapshots());
    assert_eq!(rune_host::app::headless_run::headless_popup_viewport(), prev_vp);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(feature = "desktop-shell")]
#[test]
fn try_run_with_state_and_shared_window_popup_host_adopts_simulated() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use crate::SharedWindowSpec;
    use crate::popup::{PopupHost, PopupOutcome, PopupPlacement, PopupSpec};

    struct State {
        primary_host: PopupHost,
        secondary_host: PopupHost,
        primary_opened: Arc<AtomicBool>,
        secondary_opened: Arc<AtomicBool>,
    }

    fn menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(Color::BLACK)
    }

    fn primary_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("open-primary")
                .absolute(10.0, 10.0)
                .size(60.0, 20.0)
                .on_press(|s: &mut State| {
                    let spec = PopupSpec::new(PopupPlacement::at_point(10.0, 40.0, (80.0, 40.0)))
                        .dismiss_on_outside_click(false);
                    if let PopupOutcome::Native(_) = s.primary_host.open_shared(&spec, menu) {
                        s.primary_opened.store(true, Ordering::SeqCst);
                    }
                }),
        )
    }

    fn secondary_view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("open-secondary")
                .absolute(10.0, 10.0)
                .size(60.0, 20.0)
                .on_press(|s: &mut State| {
                    let spec = PopupSpec::new(PopupPlacement::at_point(10.0, 40.0, (80.0, 40.0)))
                        .dismiss_on_outside_click(false);
                    if let PopupOutcome::Native(_) = s.secondary_host.open_shared(&spec, menu) {
                        s.secondary_opened.store(true, Ordering::SeqCst);
                    }
                }),
        )
    }

    let dir = tmp_dir("try-run-popup-shared");
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    std::fs::write(
        &script,
        r#"{"events":[{"t":0.1,"type":"tap","key":"open-primary"},{"t":0.2,"window":"side"},{"t":0.3,"type":"tap","key":"open-secondary"},{"t":0.5,"type":"mark","name":"done"}]}"#,
    )
    .unwrap();

    let primary_opened = Arc::new(AtomicBool::new(false));
    let secondary_opened = Arc::new(AtomicBool::new(false));
    // Constructed before `try_run()`, while no headless popup viewport is active.
    let initial = State {
        primary_host: PopupHost::new(),
        secondary_host: PopupHost::new(),
        primary_opened: Arc::clone(&primary_opened),
        secondary_opened: Arc::clone(&secondary_opened),
    };

    let mut app = App::new(AppSpec::new(
        "try-run-popup-shared",
        (240.0, 160.0),
        || State {
            primary_host: PopupHost::new(),
            secondary_host: PopupHost::new(),
            primary_opened: Arc::new(AtomicBool::new(false)),
            secondary_opened: Arc::new(AtomicBool::new(false)),
        },
        primary_view,
    ))
    .with_state(initial)
    .popup_host(|s: &mut State| &mut s.primary_host)
    .args(
        [
            "--scale",
            "1",
            "--script",
            script.to_str().unwrap(),
            "--tree",
            tree.to_str().unwrap(),
            "--at",
            "mark:done",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    let _side = app.shared_window(
        SharedWindowSpec::new("side", "Side", (200.0, 140.0), secondary_view)
            .popup_host(|s: &mut State| &mut s.secondary_host),
    );
    app.try_run().expect("headless multi-window try_run should succeed");

    assert!(primary_opened.load(Ordering::SeqCst), "pre-built primary PopupHost should adopt simulated backend");
    assert!(secondary_opened.load(Ordering::SeqCst), "pre-built shared-window PopupHost should adopt simulated backend");
    std::fs::remove_dir_all(&dir).unwrap();
}