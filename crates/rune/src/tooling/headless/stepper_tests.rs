use std::time::Duration;

use rune_json::Value;

use super::rgba::{
    HeadlessPixelFormat, HeadlessStepperConfig, LinearRgbaFrame, RgbaFrame,
    decode_raw_to_linear_f32,
};
use super::stepper::HeadlessStepper;
use super::timings::{PassTimings, RenderPassTiming, StageAccumulator};
use crate::{FrameCacheCounts, FrameStage, StageBoundary};

#[test]
fn pass_timings_json_serialization_fields_and_roundtrip() {
    let timings = PassTimings {
        frame_index: 7,
        time_s: 0.125,
        update_ms: 1.23456,
        layout_ms: 0.45678,
        paint_ms: 0.32109,
        encode_ms: 0.87654,
        gpu_ms: Some(0.51234),
        instance_count: 42,
        extra_passes: 2,
        layer_targets: 1,
        layer_bytes: 65_536,
        layer_allocations: 1,
        cache_hits: 15,
        cache_misses: 3,
        cache_counts: FrameCacheCounts::new(5, 1, 10, 2),
        settle_passes: 1,
        settled: true,
        passes: vec![
            RenderPassTiming::new("upload", 0.1114, None, 0),
            RenderPassTiming::new("frame", 0.5432, Some(0.51234), 3),
            RenderPassTiming::new("submit", 0.2219, None, 0),
        ],
    };

    let json_text = timings.to_json();
    let parsed: Value = rune_json::parse_owned(&json_text).expect("valid JSON");
    assert_eq!(parsed["frame_index"], 7);
    assert_eq!(parsed["time_s"], 0.125);
    assert_eq!(parsed["update_ms"], 1.235);
    assert_eq!(parsed["layout_ms"], 0.457);
    assert_eq!(parsed["paint_ms"], 0.321);
    assert_eq!(parsed["encode_ms"], 0.877);
    assert_eq!(parsed["total_cpu_ms"], 2.111);
    assert_eq!(parsed["gpu_ms"], 0.512);
    assert_eq!(parsed["instance_count"], 42);
    assert_eq!(parsed["extra_passes"], 2);
    assert_eq!(parsed["layer_targets"], 1);
    assert_eq!(parsed["layer_bytes"], 65_536);
    assert_eq!(parsed["layer_allocations"], 1);
    assert_eq!(parsed["cache_hits"], 15);
    assert_eq!(parsed["cache_misses"], 3);
    assert_eq!(parsed["cache_counts"]["memo_hits"], 5);
    assert_eq!(parsed["cache_counts"]["memo_misses"], 1);
    assert_eq!(parsed["cache_counts"]["paint_hits"], 10);
    assert_eq!(parsed["cache_counts"]["paint_misses"], 2);
    assert_eq!(parsed["settle_passes"], 1);
    assert_eq!(parsed["settled"], true);

    let passes = parsed["passes"].as_array().expect("passes array");
    assert_eq!(passes.len(), 3);
    assert_eq!(passes[0]["name"], "upload");
    assert!(passes[0]["gpu_ms"].is_null());
    assert_eq!(passes[0]["pass_count"], 0);
    assert_eq!(passes[1]["name"], "frame");
    assert_eq!(passes[1]["gpu_ms"], 0.512);
    assert_eq!(passes[1]["pass_count"], 3);
    assert_eq!(passes[2]["name"], "submit");

    // Pretty JSON parses to the exact same Value.
    let pretty: Value = rune_json::parse_owned(&timings.to_json_pretty()).expect("valid pretty JSON");
    assert_eq!(pretty, parsed);
}

#[test]
fn pass_timings_sanitizes_non_finite_and_negative_values_and_serializes_series() {
    let bad = PassTimings {
        frame_index: 0,
        time_s: f64::NAN,
        update_ms: -2.0,
        layout_ms: f64::INFINITY,
        paint_ms: f64::NEG_INFINITY,
        encode_ms: f64::NAN,
        gpu_ms: None,
        passes: vec![RenderPassTiming::new("frame", f64::NAN, Some(-0.5), 1)],
        ..PassTimings::default()
    };
    let v: Value = rune_json::parse_owned(&bad.to_json()).expect("sanitized JSON");
    assert_eq!(v["time_s"], 0.0);
    assert_eq!(v["update_ms"], 0.0);
    assert_eq!(v["layout_ms"], 0.0);
    assert_eq!(v["paint_ms"], 0.0);
    assert_eq!(v["encode_ms"], 0.0);
    assert!(v["gpu_ms"].is_null());
    assert_eq!(v["passes"][0]["cpu_ms"], 0.0);
    assert_eq!(v["passes"][0]["gpu_ms"], 0.0);

    let series_json = PassTimings::export_series_json(&[bad.clone(), PassTimings { frame_index: 1, ..bad }]);
    let series: Value = rune_json::parse_owned(&series_json).expect("valid series JSON");
    let arr = series.as_array().expect("series array");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["frame_index"], 0);
    assert_eq!(arr[1]["frame_index"], 1);
}

#[test]
fn rgba_frame_dimensions_pixels_rows_raw_write_and_linear_decode() {
    let bytes = vec![
        255, 0, 0, 255, 0, 255, 0, 128, // row 0: red, translucent green
        0, 0, 255, 255, 255, 255, 255, 0, // row 1: blue, transparent white
    ];
    let frame = RgbaFrame::new(2, 2, bytes.clone());
    assert_eq!(frame.size(), (2, 2));
    assert_eq!(frame.expected_byte_len(), 16);
    assert_eq!(frame.pixel(0, 0), Some([255, 0, 0, 255]));
    assert_eq!(frame.pixel(1, 0), Some([0, 255, 0, 128]));
    assert_eq!(frame.pixel(0, 1), Some([0, 0, 255, 255]));
    assert_eq!(frame.pixel(1, 1), Some([255, 255, 255, 0]));
    assert_eq!(frame.pixel(2, 0), None);
    assert_eq!(frame.pixel(0, 2), None);
    assert_eq!(frame.row(0), Some(&bytes[0..8]));
    assert_eq!(frame.row(1), Some(&bytes[8..16]));
    assert_eq!(frame.row(2), None);

    let mut raw_out = Vec::new();
    frame.write_raw(&mut raw_out).expect("write raw");
    assert_eq!(raw_out, bytes);

    let lin = frame.to_linear_f32();
    assert_eq!(lin.len(), 16);
    assert!((lin[0] - 1.0).abs() < 1e-5);
    assert!(lin[1].abs() < 1e-5);
    assert!(lin[2].abs() < 1e-5);
    assert!((lin[3] - 1.0).abs() < 1e-5);

    let linear_frame = LinearRgbaFrame {
        width: 2,
        height: 2,
        rgba: decode_raw_to_linear_f32(&bytes, rune_gpu::TextureFormat::Rgba8Unorm),
        raw_bytes: bytes.clone(),
        format: rune_gpu::TextureFormat::Rgba8Unorm,
    };
    assert_eq!(linear_frame.size(), (2, 2));
    assert_eq!(linear_frame.pixel(0, 0), Some([lin[0], lin[1], lin[2], lin[3]]));
    assert_eq!(linear_frame.pixel(2, 0), None);
    let mut raw_lin_out = Vec::new();
    linear_frame.write_raw(&mut raw_lin_out).expect("write raw linear");
    assert_eq!(raw_lin_out, bytes);
}

#[test]
fn stepper_config_validation_rejects_invalid_values() {
    assert!(HeadlessStepperConfig::default().validate().is_ok());
    assert!(HeadlessStepperConfig::default().fps(0.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().fps(-60.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().fps(f64::NAN).validate().is_err());
    assert!(HeadlessStepperConfig::default().scale(0.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().scale(f32::INFINITY).validate().is_err());
    assert!(HeadlessStepperConfig::default().size(0.0, 100.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().size(100.0, -1.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().size(120.0, 80.0).validate().is_ok());

    assert_eq!(HeadlessPixelFormat::SrgbRgba8.texture_format(), rune_gpu::TextureFormat::Rgba8Unorm);
    assert!(HeadlessPixelFormat::SrgbRgba8.srgb_blend());
    assert_eq!(
        HeadlessPixelFormat::LinearBlendSrgbRgba8.texture_format(),
        rune_gpu::TextureFormat::Rgba8UnormSrgb
    );
    assert!(!HeadlessPixelFormat::LinearBlendSrgbRgba8.srgb_blend());
    assert_eq!(
        HeadlessPixelFormat::LinearRgba16F.texture_format(),
        rune_gpu::TextureFormat::Rgba16Float
    );
    assert!(!HeadlessPixelFormat::LinearRgba16F.srgb_blend());
}

#[test]
fn stepper_config_fps_bounds_and_seek_step_cap() {
    assert!(HeadlessStepperConfig::default().fps(1e-4).validate().is_ok());
    assert!(HeadlessStepperConfig::default().fps(100_000.0).validate().is_ok());
    for bad_fps in [0.5e-4, 100_001.0, f64::MIN_POSITIVE, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(HeadlessStepperConfig::default().fps(bad_fps).validate().is_err(), "fps={bad_fps}");
    }
    assert!(HeadlessStepperConfig::default().scale(f32::NAN).validate().is_err());
    assert!(HeadlessStepperConfig::default().scale(-1.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().size(f32::INFINITY, 10.0).validate().is_err());
    assert!(HeadlessStepperConfig::default().size(10.0, f32::NAN).validate().is_err());

    assert_eq!(super::stepper::checked_seek_steps(0.0, 10_000_000.0, 1.0).unwrap().1, 10_000_000);
    assert!(super::stepper::checked_seek_steps(0.0, 10_000_000.5, 1.0).is_err());
    assert!(super::stepper::checked_seek_steps(1.0, 10_000_001.5, 1.0).is_err());
    assert!(super::stepper::checked_seek_steps(0.0, 10_000_000.0 / 60.0, 1.0 / 60.0).is_ok());
    assert!(super::stepper::checked_seek_steps(0.0, 10_000_000.0 / 60.0 + 0.01, 1.0 / 60.0).is_err());
    assert!(super::stepper::checked_seek_steps(0.0, 10_000_001.0, 1.0).is_err());
    assert!(super::stepper::checked_seek_steps(0.0, f64::MAX, 1.0 / 60.0).is_err());
    assert!(super::stepper::checked_seek_steps(-f64::MAX, f64::MAX, 1.0).is_err());
    assert!(super::stepper::checked_seek_steps(0.0, 1.0, 0.0).is_err());
    assert!(super::stepper::checked_seek_steps(0.0, f64::NAN, 1.0).is_err());
}

#[test]
fn stage_accumulator_tracks_nested_and_repeated_layout_and_paint_spans() {
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(2);
    let t2 = t0 + Duration::from_millis(5);
    let t3 = t0 + Duration::from_millis(9);
    let t4 = t0 + Duration::from_millis(12);
    let t5 = t0 + Duration::from_millis(15);

    let mut acc = StageAccumulator::default();
    // Nested layout spans must only count outer span [t0..t3] = 9 ms.
    acc.record(FrameStage::Layout, StageBoundary::Begin, t0);
    acc.record(FrameStage::Layout, StageBoundary::Begin, t1);
    acc.record(FrameStage::Layout, StageBoundary::End, t2);
    acc.record(FrameStage::Layout, StageBoundary::End, t3);
    // Separate paint span [t4..t5] = 3 ms.
    acc.record(FrameStage::Paint, StageBoundary::Begin, t4);
    acc.record(FrameStage::Paint, StageBoundary::End, t5);
    // Unrelated stages are ignored.
    acc.record(FrameStage::View, StageBoundary::Begin, t0);
    acc.record(FrameStage::View, StageBoundary::End, t5);

    assert!((acc.layout_ms() - 9.0).abs() < 1e-3, "got {}", acc.layout_ms());
    assert!((acc.paint_ms() - 3.0).abs() < 1e-3, "got {}", acc.paint_ms());

    acc.reset();
    assert_eq!(acc.layout_ms(), 0.0);
    assert_eq!(acc.paint_ms(), 0.0);
}

#[test]
fn headless_stepper_size_is_pointer_sized_and_independent_of_state() {
    assert_eq!(std::mem::size_of::<HeadlessStepper<()>>(), std::mem::size_of::<usize>());
    assert_eq!(
        std::mem::size_of::<HeadlessStepper<[u8; 256 * 1024]>>(),
        std::mem::size_of::<usize>(),
    );
    const fn read_const<S: 'static>(
        s: &HeadlessStepper<S>,
    ) -> (u64, f64, (u32, u32), (f32, f32), f32, f64) {
        (s.frame_index(), s.time_s(), s.pixel_size(), s.logical_size(), s.scale(), s.fps())
    }
    let _ = read_const::<()>;
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use rune_json::Value;

    use super::super::shutter::Shutter;
    use super::*;
    use crate::render::Gpu;
    use crate::{App, AppSpec, Color, Cx, El, FrameGate, FrameObservation, Tx, el};

    #[derive(Default)]
    struct AnimState {
        t: f64,
    }

    fn anim_poll(s: &mut AnimState, t: f64, _tx: &mut Tx) -> bool {
        if (s.t - t).abs() > 1e-12 {
            s.t = t;
            true
        } else {
            false
        }
    }

    fn anim_view(s: &AnimState, _: &mut Cx<AnimState>) -> El {
        // Linearly ramp red channel with virtual time and move a white bar across the viewport.
        let r = (s.t * 2.0).clamp(0.0, 1.0) as f32;
        let bar_w = (8.0 + s.t * 60.0).clamp(8.0, 32.0) as f32;
        el().w_full()
            .h_full()
            .fill(Color { r, g: 0.25, b: 0.125, a: 1.0 })
            .child(el().key("bar").w(bar_w).h(8.0).fill(Color::WHITE))
    }

    fn anim_app() -> App<AnimState> {
        let mut spec = AppSpec::new("Anim", (32.0, 24.0), AnimState::default, anim_view);
        spec.poll = Some(anim_poll);
        App::new(spec)
    }

    #[test]
    fn stepper_read_rgba_buffer_exact_dimensions_and_solid_color_pixels() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let spec = AppSpec::new(
            "Solid",
            (16.0, 12.0),
            || (),
            |_: &(), _: &mut Cx<()>| {
                el().w_full()
                    .h_full()
                    .fill(Color { r: 1.0, g: 0.25, b: 0.0, a: 1.0 })
            },
        );
        let mut stepper = App::new(spec)
            .headless_stepper_with_gpu(
                gpu,
                HeadlessStepperConfig::default().scale(2.0).fps(60.0),
            )
            .expect("create stepper");

        assert!(
            stepper.read_rgba_buffer().is_err(),
            "read_rgba_buffer before first step must return an error"
        );

        let (frame, timings) = stepper.step_and_read_rgba().expect("step and read");
        assert_eq!(frame.size(), (32, 24));
        assert_eq!(frame.bytes.len(), 32 * 24 * 4);
        assert_eq!(timings.frame_index, 0);
        assert_eq!(timings.time_s, 0.0);
        assert!(timings.instance_count > 0);
        assert!(timings.settled);

        let want_g = (crate::color::srgb_encode(0.25) * 255.0).round() as i32;
        let center = frame.pixel(16, 12).expect("center pixel");
        assert_eq!(center[0], 255);
        assert!(
            (i32::from(center[1]) - want_g).abs() <= 2,
            "got {}, want ~{want_g}",
            center[1]
        );
        assert_eq!(center[2], 0);
        assert_eq!(center[3], 255);

        // Reading a second time on the same frame returns identical bytes from cache.
        let again = stepper.read_rgba_buffer().expect("cached read");
        assert_eq!(again, frame);

        // Resizing updates dimensions cleanly.
        stepper.resize((20.0, 10.0), 1.0).expect("resize");
        let (resized, _) = stepper.step_and_read_rgba().expect("step after resize");
        assert_eq!(resized.size(), (20, 10));
        assert_eq!(resized.bytes.len(), 20 * 10 * 4);
    }

    #[test]
    fn stepper_multi_frame_animation_is_deterministic_frame_for_frame() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let cfg = HeadlessStepperConfig::default().fps(30.0).scale(1.0);

        let mut a = anim_app()
            .headless_stepper_with_gpu(Arc::clone(&gpu), cfg.clone())
            .expect("stepper a");
        let mut b = anim_app()
            .headless_stepper_with_gpu(Arc::clone(&gpu), cfg)
            .expect("stepper b");

        let mut frames_a = Vec::new();
        for i in 0..8u64 {
            let (fa, ta) = a.step_and_read_rgba().expect("step a");
            let (fb, tb) = b.step_and_read_rgba().expect("step b");
            assert_eq!(ta.frame_index, i);
            assert_eq!(tb.frame_index, i);
            assert_eq!(fa.size(), (32, 24));
            assert_eq!(
                fa.bytes, fb.bytes,
                "frame {i} RGBA bytes must be deterministic across runs"
            );
            frames_a.push(fa);
        }
        assert_ne!(
            frames_a[0].bytes, frames_a[7].bytes,
            "animation must visibly progress across stepped frames"
        );
    }

    #[test]
    fn stepper_seek_to_time_and_seek_to_frame_match_step_by_step() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let cfg = HeadlessStepperConfig::default().fps(60.0).scale(1.0);

        let mut stepped = anim_app()
            .headless_stepper_with_gpu(Arc::clone(&gpu), cfg.clone())
            .expect("stepped");
        for _ in 0..=10 {
            stepped.step_frame().expect("step");
        }
        let stepped_rgba = stepped.read_rgba_buffer().expect("read stepped");

        let mut sought_frame = anim_app()
            .headless_stepper_with_gpu(Arc::clone(&gpu), cfg.clone())
            .expect("sought frame");
        let t_frame = sought_frame.seek_to_frame(10).expect("seek frame 10");
        let frame_rgba = sought_frame.read_rgba_buffer().expect("read sought frame");
        assert_eq!(t_frame.frame_index, 10);
        assert_eq!(frame_rgba.bytes, stepped_rgba.bytes);

        let mut sought_time = anim_app()
            .headless_stepper_with_gpu(Arc::clone(&gpu), cfg)
            .expect("sought time");
        let target_t = 10.0 / 60.0;
        let t_time = sought_time.seek_to_time(target_t).expect("seek time");
        let time_rgba = sought_time.read_rgba_buffer().expect("read sought time");
        assert_eq!(t_time.frame_index, 10);
        assert!((t_time.time_s - target_t).abs() < 1e-9);
        assert_eq!(time_rgba.bytes, stepped_rgba.bytes);

        // Invalid seeks are rejected cleanly.
        assert!(sought_time.seek_to_time(-0.1).is_err());
        assert!(sought_time.seek_to_time(f64::NAN).is_err());
        assert!(sought_time.seek_to_time(0.05).is_err(), "backward time seek must fail");
        assert!(sought_frame.seek_to_frame(5).is_err(), "backward frame seek must fail");
    }

    #[test]
    fn stepper_settles_layout_callbacks_and_settle_ready_before_readback() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);

        #[derive(Default)]
        struct SettleState {
            measured_w: f32,
            async_ready: bool,
        }

        fn view(s: &SettleState, _: &mut Cx<SettleState>) -> El {
            let fill = if s.async_ready && s.measured_w >= 15.5 {
                Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }
            } else {
                Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }
            };
            el().key("root")
                .w_full()
                .h_full()
                .fill(fill)
                .on_layout(|s: &mut SettleState, r| s.measured_w = r[2])
        }

        let spec = AppSpec::new("Settle", (16.0, 16.0), SettleState::default, view);
        let app = App::new(spec);
        let handle = app.handle();
        let ready_flag = Arc::new(AtomicBool::new(false));
        let ready_bg = Arc::clone(&ready_flag);
        let worker = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            ready_bg.store(true, Ordering::Release);
            handle.update(|s, _| s.async_ready = true);
        });

        let mut stepper = app
            .settle_ready(Duration::from_secs(2), |s| s.async_ready)
            .headless_stepper_with_gpu(gpu, HeadlessStepperConfig::default().scale(1.0))
            .expect("create settle stepper");

        let (frame, timings) = stepper.step_and_read_rgba().expect("step settled");
        worker.join().expect("join worker");

        assert!(ready_flag.load(Ordering::Acquire));
        assert!(timings.settled);
        assert!(stepper.state().async_ready);
        assert!(stepper.state().measured_w >= 15.5);
        let px = frame.pixel(8, 8).expect("center pixel");
        assert_eq!(px, [0, 255, 0, 255], "settled frame must render green");
    }

    #[test]
    fn stepper_timings_and_json_export_do_not_perturb_determinism() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);

        let mut timed = anim_app()
            .headless_stepper_with_gpu(
                Arc::clone(&gpu),
                HeadlessStepperConfig::default().gpu_timestamps(true),
            )
            .expect("timed stepper");
        timed.set_record_history(true);

        let mut untimed = anim_app()
            .headless_stepper_with_gpu(
                Arc::clone(&gpu),
                HeadlessStepperConfig::default().gpu_timestamps(false),
            )
            .expect("untimed stepper");

        for _ in 0..4 {
            let (ft, tt) = timed.step_and_read_rgba().expect("step timed");
            let (fu, tu) = untimed.step_and_read_rgba().expect("step untimed");
            assert_eq!(
                ft.bytes, fu.bytes,
                "enabling GPU timestamps must not perturb rendered pixels"
            );
            assert!(tt.update_ms >= 0.0 && tt.encode_ms >= 0.0);
            assert!(tt.layout_ms >= 0.0 && tt.paint_ms >= 0.0);
            assert!(tt.instance_count > 0);
            assert!(tu.gpu_ms.is_none());
            assert!(
                tt.passes.iter().any(|p| p.name == "frame" && p.pass_count >= 1),
                "expected frame pass entry, got {:?}",
                tt.passes
            );
            let parsed: Value = rune_json::parse_owned(&tt.to_json()).expect("valid timings json");
            assert_eq!(parsed["frame_index"], tt.frame_index);
            assert_eq!(parsed["instance_count"], tt.instance_count);
            assert_eq!(parsed["cache_hits"], tt.cache_hits);
            assert_eq!(parsed["cache_misses"], tt.cache_misses);
        }

        assert_eq!(timed.timings_history().len(), 4);
        let exported: Value =
            rune_json::parse_owned(&timed.export_timings_json()).expect("valid history json");
        assert_eq!(exported.as_array().expect("array").len(), 4);
    }

    #[test]
    fn stepper_linear_rgba16f_readback_preserves_extended_range_and_srgb_fallback() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let spec = AppSpec::new(
            "P3",
            (8.0, 8.0),
            || Color::p3(1.0, 0.0, 0.0),
            |c: &Color, _: &mut Cx<Color>| el().w_full().h_full().fill(*c),
        );
        let mut stepper = HeadlessStepper::with_gpu(
            App::new(spec),
            gpu,
            HeadlessStepperConfig::default()
                .scale(1.0)
                .pixel_format(HeadlessPixelFormat::LinearRgba16F),
        )
        .expect("create f16 stepper");

        stepper.step_frame().expect("step f16");
        let linear = stepper
            .read_linear_rgba_buffer()
            .expect("read linear f16 buffer");
        assert_eq!(linear.size(), (8, 8));
        assert_eq!(linear.format, rune_gpu::TextureFormat::Rgba16Float);
        assert_eq!(linear.raw_bytes.len(), 8 * 8 * 8);
        let px = linear.pixel(4, 4).expect("center f16 pixel");
        assert!(px[0] > 1.1, "expected extended-range P3 red > 1.1, got {}", px[0]);
        assert!(px[1] < -0.02, "expected negative P3 green, got {}", px[1]);
        assert!((px[3] - 1.0).abs() < 0.01);

        let srgb = stepper.read_rgba_buffer().expect("read srgb conversion");
        assert_eq!(srgb.size(), (8, 8));
        assert_eq!(srgb.bytes.len(), 8 * 8 * 4);
        let srgb_px = srgb.pixel(4, 4).expect("center srgb pixel");
        assert_eq!(srgb_px[0], 255);
        assert_eq!(srgb_px[1], 0);
        assert_eq!(srgb_px[3], 255);
    }

    #[test]
    fn stepper_transparent_readback_outputs_straight_alpha() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let spec = AppSpec::new(
            "Alpha",
            (8.0, 8.0),
            || (),
            |_: &(), _: &mut Cx<()>| {
                el().w_full()
                    .h_full()
                    .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 0.5 })
            },
        );
        let mut stepper = App::new(spec)
            .headless_stepper_with_gpu(
                gpu,
                HeadlessStepperConfig::default().scale(1.0).transparent(true),
            )
            .expect("create transparent stepper");

        let (frame, _) = stepper.step_and_read_rgba().expect("step transparent");
        let px = frame.pixel(4, 4).expect("center pixel");
        assert!(px[0] >= 250, "straight red must stay ~255, got {px:?}");
        assert!(px[1] <= 5, "green must stay ~0, got {px:?}");
        assert!(px[2] <= 5, "blue must stay ~0, got {px:?}");
        assert!(
            (i32::from(px[3]) - 128).abs() <= 3,
            "alpha must be ~128, got {px:?}"
        );
    }

    #[test]
    fn headless_stepper_runs_on_1mib_thread_stack() {
        if !Gpu::test_adapter_available() {
            return;
        }
        let handle = std::thread::Builder::new()
            .name("rune-stepper-1mib".into())
            .stack_size(1024 * 1024)
            .spawn(|| {
                let spec = AppSpec::new("Test", (64.0, 64.0), || (), |_: &(), _: &mut Cx<()>| el());
                let mut stepper = App::new(spec)
                    .headless_stepper(HeadlessStepperConfig::default())
                    .expect("create stepper on 1 MiB stack");
                let (frame, timings) = stepper.step_and_read_rgba().expect("step and read");
                assert_eq!(frame.size(), stepper.pixel_size());
                assert_eq!(timings.frame_index, 0);
                let shared_gpu = Arc::clone(stepper.gpu());
                stepper.finish().expect("finish stepper");

                let spec2 =
                    AppSpec::new("Shared", (32.0, 32.0), || (), |_: &(), _: &mut Cx<()>| el());
                let mut shared = App::new(spec2)
                    .headless_stepper_with_gpu(
                        shared_gpu,
                        HeadlessStepperConfig::default().scale(1.0),
                    )
                    .expect("create shared-gpu stepper on 1 MiB stack");
                let (frame2, _) = shared.step_and_read_rgba().expect("step shared");
                assert_eq!(frame2.size(), (32, 32));
                shared.finish().expect("finish shared stepper");
            })
            .expect("spawn 1 MiB thread");
        if let Err(payload) = handle.join() {
            std::panic::resume_unwind(payload);
        }
    }

    #[test]
    fn stepper_shuttered_frame_fires_encoded_and_observation_once_and_caps_seek() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let encoded = Arc::new(AtomicUsize::new(0));
        let obs_encoded = Arc::new(AtomicUsize::new(0));
        let redraw_begins = Arc::new(AtomicUsize::new(0));
        let redraw_ends = Arc::new(AtomicUsize::new(0));
        let redraw_open = Arc::new(AtomicBool::new(false));
        let (enc, obs_enc, rb, re, ro) = (
            Arc::clone(&encoded),
            Arc::clone(&obs_encoded),
            Arc::clone(&redraw_begins),
            Arc::clone(&redraw_ends),
            Arc::clone(&redraw_open),
        );
        let app = anim_app()
            .on_frame_encoded(move |_| { enc.fetch_add(1, Ordering::Relaxed); })
            .on_frame_observation_when(FrameGate::new(true), move |ev| match ev {
                FrameObservation::Encoded(_) => {
                    assert!(!ro.load(Ordering::Relaxed), "Redraw::End must precede Encoded");
                    obs_enc.fetch_add(1, Ordering::Relaxed);
                }
                FrameObservation::Stage(stage) if stage.stage() == FrameStage::Redraw => match stage.boundary() {
                    StageBoundary::Begin => {
                        ro.store(true, Ordering::Relaxed);
                        rb.fetch_add(1, Ordering::Relaxed);
                    }
                    StageBoundary::End => {
                        ro.store(false, Ordering::Relaxed);
                        re.fetch_add(1, Ordering::Relaxed);
                    }
                },
                _ => {}
            });
        let mut shuttered = HeadlessStepper::with_gpu(
            app,
            Arc::clone(&gpu),
            HeadlessStepperConfig::default().fps(60.0).scale(1.0).shutter(Shutter::new(4, 180.0)),
        )
        .expect("create shuttered stepper");
        assert!(shuttered.seek_to_time(200_000.0).is_err());
        assert!(shuttered.seek_to_time(10_000_000.0 / 60.0 + 0.01).is_err());
        assert!(shuttered.seek_to_time(f64::MAX).is_err());
        assert_eq!((encoded.load(Ordering::Relaxed), obs_encoded.load(Ordering::Relaxed)), (0, 0));

        shuttered.step_frame().expect("shuttered frame 0");
        assert_eq!(encoded.load(Ordering::Relaxed), 1);
        assert_eq!(obs_encoded.load(Ordering::Relaxed), 1);
        assert_eq!(redraw_begins.load(Ordering::Relaxed), 1);
        assert_eq!(redraw_ends.load(Ordering::Relaxed), 1);

        shuttered.step_frame().expect("shuttered frame 1");
        assert_eq!(encoded.load(Ordering::Relaxed), 2);
        assert_eq!(obs_encoded.load(Ordering::Relaxed), 2);
        assert_eq!(redraw_begins.load(Ordering::Relaxed), 2);
        assert_eq!(redraw_ends.load(Ordering::Relaxed), 2);

        let mut plain = HeadlessStepper::with_gpu(
            anim_app(),
            gpu,
            HeadlessStepperConfig::default().fps(60.0).scale(1.0),
        )
        .expect("create plain stepper");
        assert!(plain.seek_to_time(200_000.0).is_err());
        assert!(plain.seek_to_time(10_000_000.0 / 60.0 + 0.01).is_err());
        assert!(plain.seek_to_time(f64::MAX).is_err());
    }
}