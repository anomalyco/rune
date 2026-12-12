use std::time::Duration;

use serde_json::Value;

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
    let parsed: Value = serde_json::from_str(&json_text).expect("valid JSON");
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
    let pretty: Value = serde_json::from_str(&timings.to_json_pretty()).expect("valid pretty JSON");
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
    let v: Value = serde_json::from_str(&bad.to_json()).expect("sanitized JSON");
    assert_eq!(v["time_s"], 0.0);
    assert_eq!(v["update_ms"], 0.0);
    assert_eq!(v["layout_ms"], 0.0);
    assert_eq!(v["paint_ms"], 0.0);
    assert_eq!(v["encode_ms"], 0.0);
    assert!(v["gpu_ms"].is_null());
    assert_eq!(v["passes"][0]["cpu_ms"], 0.0);
    assert_eq!(v["passes"][0]["gpu_ms"], 0.0);

    let series_json = PassTimings::export_series_json(&[bad.clone(), PassTimings { frame_index: 1, ..bad }]);
    let series: Value = serde_json::from_str(&series_json).expect("valid series JSON");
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
        rgba: decode_raw_to_linear_f32(&bytes, wgpu::TextureFormat::Rgba8Unorm),
        raw_bytes: bytes.clone(),
        format: wgpu::TextureFormat::Rgba8Unorm,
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

    assert_eq!(HeadlessPixelFormat::SrgbRgba8.texture_format(), wgpu::TextureFormat::Rgba8Unorm);
    assert!(HeadlessPixelFormat::SrgbRgba8.srgb_blend());
    assert_eq!(
        HeadlessPixelFormat::LinearBlendSrgbRgba8.texture_format(),
        wgpu::TextureFormat::Rgba8UnormSrgb
    );
    assert!(!HeadlessPixelFormat::LinearBlendSrgbRgba8.srgb_blend());
    assert_eq!(
        HeadlessPixelFormat::LinearRgba16F.texture_format(),
        wgpu::TextureFormat::Rgba16Float
    );
    assert!(!HeadlessPixelFormat::LinearRgba16F.srgb_blend());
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
fn stepper_capture_plan_and_rgb10a2_linear_decode() {
    use super::gpu_sink::GpuSinkDriver;
    use super::stepper::resolve_stepper_capture_plan;
    use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};
    use crate::tooling::{CaptureEncode, CapturedGpuFrame, GpuFrameRequest, GpuFrameSink};

    struct DummySink {
        format: Option<wgpu::TextureFormat>,
        encode: CaptureEncode,
    }
    impl GpuFrameSink for DummySink {
        fn format(&self) -> Option<wgpu::TextureFormat> { self.format }
        fn encode(&self) -> CaptureEncode { self.encode }
        fn acquire(&mut self, _: &wgpu::Device, _: &GpuFrameRequest) -> Result<wgpu::Texture, String> {
            Err("unused".into())
        }
        fn on_complete(&mut self, _: CapturedGpuFrame) -> Result<(), String> { Ok(()) }
    }

    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::SrgbRgba8, None);
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, true, false));
    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::SrgbRgba8, Some(false));
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT_LINEAR, false, false));
    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::LinearRgba16F, Some(true));
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgba16Float, false, false));

    let drv_native = GpuSinkDriver::try_new(Box::new(DummySink { format: None, encode: CaptureEncode::Native }), 1).unwrap();
    let plan = resolve_stepper_capture_plan(Some(&drv_native), HeadlessPixelFormat::LinearRgba16F, Some(true));
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgba16Float, false, false));

    let drv_bgra = GpuSinkDriver::try_new(Box::new(DummySink { format: Some(wgpu::TextureFormat::Bgra8Unorm), encode: CaptureEncode::Native }), 1).unwrap();
    let plan = resolve_stepper_capture_plan(Some(&drv_bgra), HeadlessPixelFormat::SrgbRgba8, Some(false));
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (wgpu::TextureFormat::Bgra8Unorm, wgpu::TextureFormat::Bgra8Unorm, true, false));

    let drv_pq = GpuSinkDriver::try_new(Box::new(DummySink { format: None, encode: CaptureEncode::pq(1000.0) }), 1).unwrap();
    let plan = resolve_stepper_capture_plan(Some(&drv_pq), HeadlessPixelFormat::SrgbRgba8, Some(true));
    assert_eq!((plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass), (wgpu::TextureFormat::Rgba16Float, wgpu::TextureFormat::Rgb10a2Unorm, false, true));

    assert!(GpuSinkDriver::try_new(Box::new(DummySink { format: Some(wgpu::TextureFormat::R8Unorm), encode: CaptureEncode::Native }), 1).is_err());

    let packed = 1023u32 | (512u32 << 10) | (0u32 << 20) | (3u32 << 30);
    let lin10 = decode_raw_to_linear_f32(&packed.to_le_bytes(), wgpu::TextureFormat::Rgb10a2Unorm);
    assert_eq!(lin10.len(), 4);
    assert!((lin10[0] - 1.0).abs() < 1e-4);
    assert!((lin10[1] - 512.0 / 1023.0).abs() < 1e-4);
    assert!(lin10[2].abs() < 1e-5);
    assert!((lin10[3] - 1.0).abs() < 1e-4);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use serde_json::Value;

    use super::*;
    use crate::render::Gpu;
    use crate::{App, AppSpec, Color, Cx, El, Tx, el};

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
            let parsed: Value = serde_json::from_str(&tt.to_json()).expect("valid timings json");
            assert_eq!(parsed["frame_index"], tt.frame_index);
            assert_eq!(parsed["instance_count"], tt.instance_count);
            assert_eq!(parsed["cache_hits"], tt.cache_hits);
            assert_eq!(parsed["cache_misses"], tt.cache_misses);
        }

        assert_eq!(timed.timings_history().len(), 4);
        let exported: Value =
            serde_json::from_str(&timed.export_timings_json()).expect("valid history json");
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
        assert_eq!(linear.format, wgpu::TextureFormat::Rgba16Float);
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

    #[derive(Default)]
    struct CpuSinkLog {
        frames: Vec<crate::tooling::CapturedFrame>,
        finish_calls: usize,
    }

    struct MockCpuSink {
        log: Arc<std::sync::Mutex<CpuSinkLog>>,
        fail_at: Option<usize>,
        fail_finish: bool,
    }

    impl MockCpuSink {
        fn new(log: Arc<std::sync::Mutex<CpuSinkLog>>) -> Self {
            Self { log, fail_at: None, fail_finish: false }
        }
    }

    impl crate::tooling::FrameSink for MockCpuSink {
        fn frame(&mut self, frame: crate::tooling::CapturedFrame) -> Result<(), String> {
            let idx = frame.index;
            self.log.lock().unwrap().frames.push(frame);
            if self.fail_at == Some(idx) {
                return Err(format!("cpu sink failed at frame {idx}"));
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<(), String> {
            self.log.lock().unwrap().finish_calls += 1;
            if self.fail_finish {
                return Err("cpu sink finish failed".into());
            }
            Ok(())
        }
    }

    #[derive(Default)]
    struct GpuSinkLog {
        events: Vec<String>,
        requests: Vec<crate::tooling::GpuFrameRequest>,
        completed: Vec<(usize, wgpu::TextureFormat, crate::image::ColorInfo, f64)>,
        finish_calls: usize,
    }

    struct MockGpuSink {
        format: Option<wgpu::TextureFormat>,
        log: Arc<std::sync::Mutex<GpuSinkLog>>,
        pool: Vec<wgpu::Texture>,
        fail_before_submit_at: Option<usize>,
    }

    impl MockGpuSink {
        fn new(format: Option<wgpu::TextureFormat>, log: Arc<std::sync::Mutex<GpuSinkLog>>) -> Self {
            Self { format, log, pool: Vec::new(), fail_before_submit_at: None }
        }
    }

    impl crate::tooling::GpuFrameSink for MockGpuSink {
        fn format(&self) -> Option<wgpu::TextureFormat> {
            self.format
        }

        fn acquire(
            &mut self,
            device: &wgpu::Device,
            request: &crate::tooling::GpuFrameRequest,
        ) -> Result<wgpu::Texture, String> {
            {
                let mut log = self.log.lock().unwrap();
                log.events.push(format!("acquire:{}", request.index));
                log.requests.push(*request);
            }
            if let Some(pos) = self.pool.iter().position(|t| {
                t.width() == request.width
                    && t.height() == request.height
                    && t.format() == request.format
                    && t.usage().contains(request.required_usage)
            }) {
                return Ok(self.pool.swap_remove(pos));
            }
            Ok(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("stepper-mock-gpu-sink"),
                size: wgpu::Extent3d {
                    width: request.width,
                    height: request.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: request.format,
                usage: request.required_usage,
                view_formats: &[],
            }))
        }

        fn before_submit(
            &mut self,
            encoder: &mut wgpu::CommandEncoder,
            request: &crate::tooling::GpuFrameRequest,
        ) -> Result<(), String> {
            encoder.insert_debug_marker("stepper-gpu-sink-before-submit");
            self.log.lock().unwrap().events.push(format!("before_submit:{}", request.index));
            if self.fail_before_submit_at == Some(request.index) {
                return Err(format!("before_submit failed at frame {}", request.index));
            }
            Ok(())
        }

        fn on_complete(&mut self, frame: crate::tooling::CapturedGpuFrame) -> Result<(), String> {
            {
                let mut log = self.log.lock().unwrap();
                log.events.push(format!("on_complete:{}", frame.index));
                log.completed.push((frame.index, frame.format, frame.color, frame.time_s));
            }
            self.pool.push(frame.into_texture());
            Ok(())
        }

        fn finish(&mut self) -> Result<(), String> {
            let mut log = self.log.lock().unwrap();
            log.events.push("finish".into());
            log.finish_calls += 1;
            Ok(())
        }
    }

    #[test]
    fn stepper_frame_sink_delivers_per_step_and_preserves_readback() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let log = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));

        let mut stepper = anim_app()
            .frame_sink(MockCpuSink::new(Arc::clone(&log)))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().fps(30.0).scale(1.0))
            .expect("create stepper with frame_sink");

        for i in 0..3usize {
            let timings = stepper.step_frame().expect("step frame");
            let rgba = stepper.read_rgba_buffer().expect("readback alongside frame_sink");
            let guard = log.lock().unwrap();
            assert_eq!(guard.frames.len(), i + 1, "frame_sink must fire synchronously on step {i}");
            let f = &guard.frames[i];
            assert_eq!(f.index, i);
            assert_eq!(f.size(), (32, 24));
            assert_eq!(f.scale, 1.0);
            assert!((f.time_s - timings.time_s).abs() < 1e-9);
            assert_eq!(f.rgba, rgba.bytes);
        }
        stepper.finish().expect("finish frame_sink");
        assert_eq!(log.lock().unwrap().finish_calls, 1);

        // Zero stepped frames leaves sink untouched on finish.
        let unused_log = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));
        let unused = anim_app()
            .frame_sink(MockCpuSink::new(Arc::clone(&unused_log)))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().scale(1.0))
            .expect("create unused stepper");
        unused.finish().expect("finish unused");
        assert_eq!(unused_log.lock().unwrap().finish_calls, 0);

        // Sink error skips finish().
        let err_log = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));
        let mut err_sink = MockCpuSink::new(Arc::clone(&err_log));
        err_sink.fail_at = Some(1);
        let mut err_stepper = anim_app()
            .frame_sink(err_sink)
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().scale(1.0))
            .expect("create err stepper");
        err_stepper.step_frame().expect("frame 0 ok");
        let err = err_stepper.step_frame().unwrap_err();
        assert!(err.contains("cpu sink failed at frame 1"), "unexpected error: {err}");
        err_stepper.finish().expect("finish after error is a no-op");
        assert_eq!(err_log.lock().unwrap().finish_calls, 0);

        // finish() error propagates cleanly.
        let fin_log = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));
        let mut fin_sink = MockCpuSink::new(Arc::clone(&fin_log));
        fin_sink.fail_finish = true;
        let mut fin_stepper = anim_app()
            .frame_sink(fin_sink)
            .headless_stepper_with_gpu(gpu, HeadlessStepperConfig::default().scale(1.0))
            .expect("create fin stepper");
        fin_stepper.step_frame().expect("frame 0 ok");
        let fin_err = fin_stepper.finish().unwrap_err();
        assert!(fin_err.contains("cpu sink finish failed"), "unexpected finish error: {fin_err}");
        assert_eq!(fin_log.lock().unwrap().finish_calls, 1);
    }

    #[test]
    fn stepper_gpu_frame_sink_fires_contract_standalone_and_alongside_cpu_sink() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);

        // Standalone zero-readback GpuFrameSink.
        let log = Arc::new(std::sync::Mutex::new(GpuSinkLog::default()));
        let mut stepper = anim_app()
            .gpu_frame_sink(MockGpuSink::new(None, Arc::clone(&log)))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().fps(20.0).scale(1.0))
            .expect("create stepper with gpu_frame_sink");

        for i in 0..3usize {
            stepper.step_frame().expect("step gpu sink frame");
            let guard = log.lock().unwrap();
            assert_eq!(
                &guard.events[i * 3..(i + 1) * 3],
                &[format!("acquire:{i}"), format!("before_submit:{i}"), format!("on_complete:{i}")],
            );
            assert_eq!(guard.requests[i].required_usage, wgpu::TextureUsages::RENDER_ATTACHMENT);
            assert!(!guard.requests[i].needs_copy_src());
            assert_eq!(guard.completed[i].0, i);
            assert!((guard.completed[i].3 - i as f64 / 20.0).abs() < 1e-9);
        }
        assert!(
            stepper.read_rgba_buffer().is_err(),
            "zero-readback gpu_frame_sink without companion frame_sink must not return stale pixels"
        );
        stepper.finish().expect("finish gpu sink");
        assert_eq!(log.lock().unwrap().finish_calls, 1);

        // Companion GpuFrameSink (Rgba16Float) + FrameSink requests COPY_SRC and delivers both.
        let combo_gpu = Arc::new(std::sync::Mutex::new(GpuSinkLog::default()));
        let combo_cpu = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));
        let mut combo = anim_app()
            .gpu_frame_sink(MockGpuSink::new(Some(wgpu::TextureFormat::Rgba16Float), Arc::clone(&combo_gpu)))
            .frame_sink(MockCpuSink::new(Arc::clone(&combo_cpu)))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().fps(20.0).scale(1.0))
            .expect("create combo stepper");
        for i in 0..2usize {
            combo.step_frame().expect("step combo");
            let rgba = combo.read_rgba_buffer().expect("readback with companion sinks");
            let g = combo_gpu.lock().unwrap();
            assert_eq!(g.requests[i].format, wgpu::TextureFormat::Rgba16Float);
            assert!(g.requests[i].needs_copy_src());
            assert_eq!(g.completed[i].1, wgpu::TextureFormat::Rgba16Float);
            assert_eq!(g.completed[i].2.transfer, crate::image::Transfer::Linear);
            let c = combo_cpu.lock().unwrap();
            assert_eq!(c.frames.len(), i + 1);
            assert_eq!(c.frames[i].rgba, rgba.bytes);
        }
        combo.finish().expect("finish combo");
        assert_eq!(combo_gpu.lock().unwrap().finish_calls, 1);
        assert_eq!(combo_cpu.lock().unwrap().finish_calls, 1);

        // Unsupported format fails cleanly at build time; before_submit error skips finish().
        let bad_log = Arc::new(std::sync::Mutex::new(GpuSinkLog::default()));
        let bad = anim_app()
            .gpu_frame_sink(MockGpuSink::new(Some(wgpu::TextureFormat::R8Unorm), bad_log))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().scale(1.0));
        let bad_err = bad.err().expect("R8Unorm must fail");
        assert!(bad_err.contains("unsupported GpuFrameSink texture format"), "got {bad_err}");

        let fail_log = Arc::new(std::sync::Mutex::new(GpuSinkLog::default()));
        let mut fail_sink = MockGpuSink::new(None, Arc::clone(&fail_log));
        fail_sink.fail_before_submit_at = Some(0);
        let mut fail_stepper = anim_app()
            .gpu_frame_sink(fail_sink)
            .headless_stepper_with_gpu(gpu, HeadlessStepperConfig::default().scale(1.0))
            .expect("create fail stepper");
        let err = fail_stepper.step_frame().unwrap_err();
        assert!(err.contains("before_submit failed"), "got {err}");
        drop(fail_stepper);
        assert_eq!(fail_log.lock().unwrap().finish_calls, 0);
    }

    #[test]
    fn stepper_shutter_delivers_averaged_frames_to_gpu_and_cpu_sinks() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let gpu_log = Arc::new(std::sync::Mutex::new(GpuSinkLog::default()));
        let cpu_log = Arc::new(std::sync::Mutex::new(CpuSinkLog::default()));

        let mut stepper = anim_app()
            .gpu_frame_sink(MockGpuSink::new(None, Arc::clone(&gpu_log)))
            .frame_sink(MockCpuSink::new(Arc::clone(&cpu_log)))
            .headless_stepper_with_gpu(
                gpu,
                HeadlessStepperConfig::default()
                    .fps(30.0)
                    .scale(1.0)
                    .shutter(super::super::Shutter::new(4, 360.0)),
            )
            .expect("create shuttered stepper with sinks");

        for i in 0..2usize {
            stepper.step_frame().expect("step shuttered frame");
            let rgba = stepper.read_rgba_buffer().expect("read shuttered rgba");
            let g = gpu_log.lock().unwrap();
            assert_eq!(g.completed.len(), i + 1, "subframes must not emit separately to gpu sink");
            assert!(
                g.requests[i].required_usage.contains(wgpu::TextureUsages::COPY_DST),
                "shuttered native gpu sink must request COPY_DST for averaged upload",
            );
            let c = cpu_log.lock().unwrap();
            assert_eq!(c.frames.len(), i + 1, "subframes must not emit separately to cpu sink");
            assert_eq!(c.frames[i].rgba, rgba.bytes);
        }
        stepper.finish().expect("finish shuttered stepper");
        assert_eq!(gpu_log.lock().unwrap().finish_calls, 1);
        assert_eq!(cpu_log.lock().unwrap().finish_calls, 1);
    }

    struct DefaultUiCompositor;

    impl crate::compose::Compositor<AnimState> for DefaultUiCompositor {
        fn render(&mut self, f: &mut crate::compose::Frame<'_, AnimState>) {
            f.draw_ui();
        }
    }

    #[test]
    fn stepper_compositor_records_gpu_ms_when_supported_and_degrades_cleanly() {
        if !Gpu::test_adapter_available() {
            return;
        }

        let mut baseline = HeadlessStepper::new(
            anim_app(),
            HeadlessStepperConfig::default().scale(1.0).gpu_timestamps(true),
        )
        .expect("baseline stepper");
        let (base_rgba, base_timings) = baseline.step_and_read_rgba().expect("step baseline");

        let mut comp_timed = HeadlessStepper::new(
            anim_app().compositor(DefaultUiCompositor),
            HeadlessStepperConfig::default().scale(1.0).gpu_timestamps(true),
        )
        .expect("compositor timed stepper");
        let (comp_rgba, comp_timings) = comp_timed.step_and_read_rgba().expect("step compositor timed");
        assert_eq!(comp_rgba.bytes, base_rgba.bytes);
        let comp_pass = comp_timings
            .passes
            .iter()
            .find(|p| p.name == "compositor")
            .expect("expected compositor pass timing");
        assert!(comp_pass.pass_count >= 1);
        assert_eq!(comp_pass.gpu_ms, comp_timings.gpu_ms);

        let has_encoder_ts = comp_timed.gpu().device.features().contains(
            wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
        );
        if !has_encoder_ts {
            assert!(comp_timings.gpu_ms.is_none(), "must degrade to None without TIMESTAMP_QUERY_INSIDE_ENCODERS");
        } else if let Some(ms) = comp_timings.gpu_ms {
            assert!(ms.is_finite() && ms >= 0.0, "unexpected compositor gpu_ms: {ms}");
        } else if base_timings.gpu_ms.is_some() {
            panic!("compositor gpu_ms should be recorded when device supports TIMESTAMP_QUERY_INSIDE_ENCODERS");
        }

        let mut comp_untimed = HeadlessStepper::new(
            anim_app().compositor(DefaultUiCompositor),
            HeadlessStepperConfig::default().scale(1.0).gpu_timestamps(false),
        )
        .expect("compositor untimed stepper");
        let untimed = comp_untimed.step_frame().expect("step compositor untimed");
        assert!(untimed.gpu_ms.is_none());
        assert!(untimed.passes.iter().all(|p| p.gpu_ms.is_none()));

        // Reusing a device that may lack TIMESTAMP_QUERY_INSIDE_ENCODERS degrades cleanly.
        if let Some(gpu) = Gpu::test_headless() {
            let gpu = Arc::new(gpu);
            let has_both = gpu.device.features().contains(
                wgpu::Features::TIMESTAMP_QUERY | wgpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
            );
            let mut shared_comp = HeadlessStepper::with_gpu(
                anim_app().compositor(DefaultUiCompositor),
                gpu,
                HeadlessStepperConfig::default().scale(1.0).gpu_timestamps(true),
            )
            .expect("compositor with_gpu stepper");
            let t = shared_comp.step_frame().expect("step shared compositor");
            if !has_both {
                assert!(t.gpu_ms.is_none(), "must degrade cleanly to None without encoder timestamp feature");
            } else if let Some(ms) = t.gpu_ms {
                assert!(ms.is_finite() && ms >= 0.0);
            }
        }
    }
}