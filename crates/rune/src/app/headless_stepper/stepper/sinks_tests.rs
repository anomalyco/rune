//! Unit and GPU integration tests for [`HeadlessStepper`] frame sinks (`FrameSink`,
//! `GpuFrameSink`), shutter sink delivery, compositor GPU timestamps, and timestamp readback
//! error handling.

use super::super::gpu_sink::GpuSinkDriver;
use super::super::rgba::{HeadlessPixelFormat, decode_raw_to_linear_f32};
use super::resolve_stepper_capture_plan;
use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};
use crate::app::{CaptureEncode, CapturedGpuFrame, GpuFrameRequest, GpuFrameSink};

#[test]
fn stepper_capture_plan_and_rgb10a2_linear_decode() {
    struct DummySink {
        format: Option<rune_gpu::TextureFormat>,
        encode: CaptureEncode,
    }
    impl GpuFrameSink for DummySink {
        fn format(&self) -> Option<rune_gpu::TextureFormat> { self.format }
        fn encode(&self) -> CaptureEncode { self.encode }
        fn acquire(&mut self, _: &rune_gpu::Device, _: &GpuFrameRequest) -> Result<rune_gpu::Texture, String> {
            Err("unused".into())
        }
        fn on_complete(&mut self, _: CapturedGpuFrame) -> Result<(), String> { Ok(()) }
    }

    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::SrgbRgba8, None);
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (OFFSCREEN_FORMAT, OFFSCREEN_FORMAT, true, false),
    );
    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::SrgbRgba8, Some(false));
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (OFFSCREEN_FORMAT_LINEAR, OFFSCREEN_FORMAT_LINEAR, false, false),
    );
    let plan = resolve_stepper_capture_plan(None, HeadlessPixelFormat::LinearRgba16F, Some(true));
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgba16Float, false, false),
    );

    let drv_native = GpuSinkDriver::try_new(
        Box::new(DummySink { format: None, encode: CaptureEncode::Native }),
        1,
    )
    .unwrap();
    let plan =
        resolve_stepper_capture_plan(Some(&drv_native), HeadlessPixelFormat::LinearRgba16F, Some(true));
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgba16Float, false, false),
    );

    let drv_bgra = GpuSinkDriver::try_new(
        Box::new(DummySink {
            format: Some(rune_gpu::TextureFormat::Bgra8Unorm),
            encode: CaptureEncode::Native,
        }),
        1,
    )
    .unwrap();
    let plan =
        resolve_stepper_capture_plan(Some(&drv_bgra), HeadlessPixelFormat::SrgbRgba8, Some(false));
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm, true, false),
    );

    let drv_pq = GpuSinkDriver::try_new(
        Box::new(DummySink { format: None, encode: CaptureEncode::pq(1000.0) }),
        1,
    )
    .unwrap();
    let plan =
        resolve_stepper_capture_plan(Some(&drv_pq), HeadlessPixelFormat::SrgbRgba8, Some(true));
    assert_eq!(
        (plan.render_format, plan.sink_format, plan.srgb_blend, plan.needs_hdr_pass),
        (rune_gpu::TextureFormat::Rgba16Float, rune_gpu::TextureFormat::Rgb10a2Unorm, false, true),
    );

    assert!(
        GpuSinkDriver::try_new(
            Box::new(DummySink {
                format: Some(rune_gpu::TextureFormat::R8Unorm),
                encode: CaptureEncode::Native,
            }),
            1,
        )
        .is_err()
    );

    let packed = 1023u32 | (512u32 << 10) | (3u32 << 30);
    let lin10 = decode_raw_to_linear_f32(&packed.to_le_bytes(), rune_gpu::TextureFormat::Rgb10a2Unorm);
    assert_eq!(lin10.len(), 4);
    assert!((lin10[0] - 1.0).abs() < 1e-4);
    assert!((lin10[1] - 512.0 / 1023.0).abs() < 1e-4);
    assert!(lin10[2].abs() < 1e-5);
    assert!((lin10[3] - 1.0).abs() < 1e-4);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn timestamp_map_classification_and_decode() {
    use super::super::timings::{classify_timestamp_map, decode_timestamp_ms};

    assert_eq!(classify_timestamp_map(true, Some(Ok(()))), (true, true, false));
    assert_eq!(
        classify_timestamp_map(true, Some(Err(rune_gpu::BufferAsyncError))),
        (false, false, true),
    );
    assert_eq!(classify_timestamp_map(true, None), (false, false, true));
    assert_eq!(classify_timestamp_map(false, Some(Ok(()))), (false, true, true));
    assert_eq!(classify_timestamp_map(false, None), (false, false, true));

    let ms = decode_timestamp_ms(1_000, 2_500, 100.0).expect("valid tick delta");
    assert!((ms - 0.15).abs() < 1e-9);
    assert_eq!(decode_timestamp_ms(0, 0, 1.0), None);
    assert_eq!(decode_timestamp_ms(500, 400, 1.0), None);
    assert_eq!(decode_timestamp_ms(10, u64::MAX, 1.0), None);
    assert_eq!(decode_timestamp_ms(u64::MAX, u64::MAX, 1.0), None);
    assert_eq!(decode_timestamp_ms(10, 20, 0.0), None);
    assert_eq!(decode_timestamp_ms(10, 20, f32::NAN), None);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu_tests {
    use std::sync::{Arc, Mutex};

    use super::super::super::rgba::HeadlessStepperConfig;
    use super::super::HeadlessStepper;
    use super::*;
    use crate::compose::{Compositor, Frame};
    use crate::image::{ColorInfo, Transfer};
    use crate::render::Gpu;
    use crate::app::args::Shutter;
    use crate::app::{CapturedFrame, FrameSink};
    use crate::{App, AppSpec, Color, Cx, El, Tx, el};

    #[derive(Default)]
    struct AnimState {
        t: f64,
        capture_results: Vec<Result<(u32, u32), String>>,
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

    #[derive(Default)]
    struct CpuSinkLog {
        frames: Vec<CapturedFrame>,
        finish_calls: usize,
    }

    struct MockCpuSink {
        log: Arc<Mutex<CpuSinkLog>>,
        fail_at: Option<usize>,
        fail_finish: bool,
    }

    impl MockCpuSink {
        fn new(log: Arc<Mutex<CpuSinkLog>>) -> Self {
            Self { log, fail_at: None, fail_finish: false }
        }
    }

    impl FrameSink for MockCpuSink {
        fn frame(&mut self, frame: CapturedFrame) -> Result<(), String> {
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
        requests: Vec<GpuFrameRequest>,
        completed: Vec<(usize, rune_gpu::TextureFormat, ColorInfo, f64)>,
        finish_calls: usize,
    }

    struct MockGpuSink {
        format: Option<rune_gpu::TextureFormat>,
        log: Arc<Mutex<GpuSinkLog>>,
        pool: Vec<rune_gpu::Texture>,
        fail_acquire_at: Option<usize>,
        fail_before_submit_at: Option<usize>,
        fail_complete_at: Option<usize>,
    }

    impl MockGpuSink {
        fn new(format: Option<rune_gpu::TextureFormat>, log: Arc<Mutex<GpuSinkLog>>) -> Self {
            Self {
                format,
                log,
                pool: Vec::new(),
                fail_acquire_at: None,
                fail_before_submit_at: None,
                fail_complete_at: None,
            }
        }
    }

    impl GpuFrameSink for MockGpuSink {
        fn format(&self) -> Option<rune_gpu::TextureFormat> {
            self.format
        }

        fn acquire(
            &mut self,
            device: &rune_gpu::Device,
            request: &GpuFrameRequest,
        ) -> Result<rune_gpu::Texture, String> {
            {
                let mut log = self.log.lock().unwrap();
                log.events.push(format!("acquire:{}", request.index));
                log.requests.push(*request);
            }
            if self.fail_acquire_at == Some(request.index) {
                return Err(format!("acquire failed at frame {}", request.index));
            }
            if let Some(pos) = self.pool.iter().position(|t| {
                t.width() == request.width
                    && t.height() == request.height
                    && t.format() == request.format
                    && t.usage().contains(request.required_usage)
            }) {
                return Ok(self.pool.swap_remove(pos));
            }
            Ok(device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("stepper-mock-gpu-sink"),
                size: rune_gpu::Extent3d {
                    width: request.width,
                    height: request.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: request.format,
                usage: request.required_usage,
                view_formats: &[],
            }))
        }

        fn before_submit(
            &mut self,
            encoder: &mut rune_gpu::CommandEncoder,
            request: &GpuFrameRequest,
        ) -> Result<(), String> {
            encoder.insert_debug_marker("stepper-gpu-sink-before-submit");
            self.log.lock().unwrap().events.push(format!("before_submit:{}", request.index));
            if self.fail_before_submit_at == Some(request.index) {
                return Err(format!("before_submit failed at frame {}", request.index));
            }
            Ok(())
        }

        fn on_complete(&mut self, frame: CapturedGpuFrame) -> Result<(), String> {
            let idx = frame.index;
            {
                let mut log = self.log.lock().unwrap();
                log.events.push(format!("on_complete:{idx}"));
                log.completed.push((idx, frame.format, frame.color, frame.time_s));
            }
            self.pool.push(frame.into_texture());
            if self.fail_complete_at == Some(idx) {
                return Err(format!("on_complete failed at frame {idx}"));
            }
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
    fn stepper_frame_sink_delivers_per_step_preserves_readback_and_aborts_terminally() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let log = Arc::new(Mutex::new(CpuSinkLog::default()));

        let mut stepper = anim_app()
            .frame_sink(MockCpuSink::new(Arc::clone(&log)))
            .headless_stepper_with_gpu(
                Arc::clone(&gpu),
                HeadlessStepperConfig::default().fps(30.0).scale(1.0),
            )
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
        let unused_log = Arc::new(Mutex::new(CpuSinkLog::default()));
        let unused = anim_app()
            .frame_sink(MockCpuSink::new(Arc::clone(&unused_log)))
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().scale(1.0))
            .expect("create unused stepper");
        unused.finish().expect("finish unused");
        assert_eq!(unused_log.lock().unwrap().finish_calls, 0);

        // Sink error is terminal: retries fail immediately without delivering duplicate frames or calling finish().
        let err_log = Arc::new(Mutex::new(CpuSinkLog::default()));
        let mut err_sink = MockCpuSink::new(Arc::clone(&err_log));
        err_sink.fail_at = Some(1);
        let mut err_stepper = anim_app()
            .frame_sink(err_sink)
            .headless_stepper_with_gpu(Arc::clone(&gpu), HeadlessStepperConfig::default().scale(1.0))
            .expect("create err stepper");
        err_stepper.step_frame().expect("frame 0 ok");
        let err = err_stepper.step_frame().unwrap_err();
        assert!(err.contains("cpu sink failed at frame 1"), "unexpected error: {err}");
        let retry_err = err_stepper.step_frame().unwrap_err();
        assert!(retry_err.contains("sink previously failed"), "expected terminal error, got: {retry_err}");
        assert_eq!(err_log.lock().unwrap().frames.len(), 2, "retry must not re-deliver to failed sink");
        err_stepper.finish().expect("finish after error is a no-op");
        assert_eq!(err_log.lock().unwrap().finish_calls, 0);

        // finish() error propagates cleanly.
        let fin_log = Arc::new(Mutex::new(CpuSinkLog::default()));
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
    fn stepper_gpu_frame_sink_contract_standalone_companion_and_capture_frame_copy_src() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);

        // Standalone zero-readback GpuFrameSink; pending Tx::capture_frame requests COPY_SRC on demand.
        let log = Arc::new(Mutex::new(GpuSinkLog::default()));
        let mut stepper = anim_app()
            .gpu_frame_sink(MockGpuSink::new(None, Arc::clone(&log)))
            .headless_stepper_with_gpu(
                Arc::clone(&gpu),
                HeadlessStepperConfig::default().fps(20.0).scale(1.0),
            )
            .expect("create stepper with gpu_frame_sink");

        stepper.step_frame().expect("frame 0 without capture");
        {
            let g = log.lock().unwrap();
            assert_eq!(&g.events[0..3], &["acquire:0", "before_submit:0", "on_complete:0"]);
            assert_eq!(g.requests[0].required_usage, rune_gpu::TextureUsages::RENDER_ATTACHMENT);
            assert!(!g.requests[0].needs_copy_src());
        }
        assert!(
            stepper.read_rgba_buffer().is_err(),
            "zero-readback gpu_frame_sink without companion frame_sink must not return stale pixels",
        );

        // Queue Tx::capture_frame on frame 1 -> standalone GPU sink must request COPY_SRC and capture succeeds.
        stepper.update(|_, tx| {
            tx.capture_frame(|s: &mut AnimState, res, _| {
                s.capture_results.push(res.map(|px| (px.width, px.height)).map_err(|e| e.to_string()));
            });
        });
        stepper.step_frame().expect("frame 1 with capture_frame");
        stepper.step_frame().expect("frame 2 delivers capture callback and drops COPY_SRC again");
        {
            let g = log.lock().unwrap();
            assert!(g.requests[1].needs_copy_src(), "pending capture_frame must request COPY_SRC");
            assert!(!g.requests[2].needs_copy_src(), "frame without capture_frame must omit COPY_SRC");
        }
        assert_eq!(stepper.state().capture_results, vec![Ok((32, 24))]);
        stepper.finish().expect("finish gpu sink");
        assert_eq!(log.lock().unwrap().finish_calls, 1);

        // Companion GpuFrameSink (Rgba16Float) + FrameSink requests COPY_SRC and delivers both.
        let combo_gpu = Arc::new(Mutex::new(GpuSinkLog::default()));
        let combo_cpu = Arc::new(Mutex::new(CpuSinkLog::default()));
        let mut combo = anim_app()
            .gpu_frame_sink(MockGpuSink::new(
                Some(rune_gpu::TextureFormat::Rgba16Float),
                Arc::clone(&combo_gpu),
            ))
            .frame_sink(MockCpuSink::new(Arc::clone(&combo_cpu)))
            .headless_stepper_with_gpu(
                Arc::clone(&gpu),
                HeadlessStepperConfig::default().fps(20.0).scale(1.0),
            )
            .expect("create combo stepper");
        for i in 0..2usize {
            combo.step_frame().expect("step combo");
            let rgba = combo.read_rgba_buffer().expect("readback with companion sinks");
            let g = combo_gpu.lock().unwrap();
            assert_eq!(g.requests[i].format, rune_gpu::TextureFormat::Rgba16Float);
            assert!(g.requests[i].needs_copy_src());
            assert_eq!(g.completed[i].1, rune_gpu::TextureFormat::Rgba16Float);
            assert_eq!(g.completed[i].2.transfer, Transfer::Linear);
            let c = combo_cpu.lock().unwrap();
            assert_eq!(c.frames.len(), i + 1);
            assert_eq!(c.frames[i].rgba, rgba.bytes);
        }
        combo.finish().expect("finish combo");
        assert_eq!(combo_gpu.lock().unwrap().finish_calls, 1);
        assert_eq!(combo_cpu.lock().unwrap().finish_calls, 1);

        // Unsupported format fails cleanly at build time.
        let bad_log = Arc::new(Mutex::new(GpuSinkLog::default()));
        let bad = anim_app()
            .gpu_frame_sink(MockGpuSink::new(Some(rune_gpu::TextureFormat::R8Unorm), bad_log))
            .headless_stepper_with_gpu(gpu, HeadlessStepperConfig::default().scale(1.0));
        let bad_err = bad.err().expect("R8Unorm must fail");
        assert!(bad_err.contains("unsupported GpuFrameSink texture format"), "got {bad_err}");
    }

    #[test]
    fn stepper_gpu_frame_sink_failures_are_terminal_and_never_strand_captures() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);

        for (mode, expected_err, capture_should_succeed) in [
            (0usize, "acquire failed at frame 0", false),
            (1usize, "before_submit failed at frame 0", false),
            (2usize, "on_complete failed at frame 0", true),
        ] {
            let log = Arc::new(Mutex::new(GpuSinkLog::default()));
            let mut sink = MockGpuSink::new(None, Arc::clone(&log));
            match mode {
                0 => sink.fail_acquire_at = Some(0),
                1 => sink.fail_before_submit_at = Some(0),
                _ => sink.fail_complete_at = Some(0),
            }
            let mut stepper = anim_app()
                .gpu_frame_sink(sink)
                .headless_stepper_with_gpu(
                    Arc::clone(&gpu),
                    HeadlessStepperConfig::default().scale(1.0),
                )
                .expect("create failing gpu sink stepper");
            stepper.update(|_, tx| {
                tx.capture_frame(|s: &mut AnimState, res, _| {
                    s.capture_results.push(
                        res.map(|px| (px.width, px.height)).map_err(|e| e.to_string()),
                    );
                });
            });

            let err = stepper.step_frame().unwrap_err();
            assert!(err.contains(expected_err), "mode {mode}: got {err}");
            assert_eq!(
                stepper.state().capture_results.len(),
                1,
                "mode {mode}: capture_frame callback must be answered immediately, never stranded",
            );
            assert_eq!(
                stepper.state().capture_results[0].is_ok(),
                capture_should_succeed,
                "mode {mode}: unexpected capture result {:?}",
                stepper.state().capture_results[0],
            );

            // Retrying must fail terminally without invoking acquire/before_submit/on_complete again.
            let events_before_retry = log.lock().unwrap().events.len();
            let retry_err = stepper.step_frame().unwrap_err();
            assert!(retry_err.contains("sink previously failed"), "mode {mode}: got {retry_err}");
            assert_eq!(
                log.lock().unwrap().events.len(),
                events_before_retry,
                "mode {mode}: retry must not invoke failed GPU sink again",
            );

            drop(stepper);
            assert_eq!(
                log.lock().unwrap().finish_calls,
                0,
                "mode {mode}: finish() must not run after sink failure",
            );
        }
    }

    #[test]
    fn stepper_shutter_routes_step_frame_step_by_and_same_position_seeks_to_sinks() {
        let Some(gpu) = Gpu::test_headless() else { return };
        let gpu = Arc::new(gpu);
        let gpu_log = Arc::new(Mutex::new(GpuSinkLog::default()));
        let cpu_log = Arc::new(Mutex::new(CpuSinkLog::default()));

        let mut stepper = anim_app()
            .gpu_frame_sink(MockGpuSink::new(None, Arc::clone(&gpu_log)))
            .frame_sink(MockCpuSink::new(Arc::clone(&cpu_log)))
            .headless_stepper_with_gpu(
                gpu,
                HeadlessStepperConfig::default()
                    .fps(30.0)
                    .scale(1.0)
                    .shutter(Shutter::new(4, 360.0)),
            )
            .expect("create shuttered stepper with sinks");

        for i in 0..4usize {
            let (label, res) = match i {
                0 => ("step_frame", stepper.step_frame()),
                1 => ("step_by", stepper.step_by(1.0 / 30.0)),
                2 => ("same-frame seek", stepper.seek_to_frame(1)),
                _ => ("same-time seek", stepper.seek_to_time(1.0 / 30.0)),
            };
            res.unwrap_or_else(|e| panic!("{label} failed: {e}"));
            let g = gpu_log.lock().unwrap();
            assert_eq!(
                g.completed.len(),
                i + 1,
                "{label}: subframes must not emit separately to gpu sink",
            );
            assert!(
                g.requests[i].required_usage.contains(rune_gpu::TextureUsages::COPY_DST),
                "{label}: shuttered native gpu sink must request COPY_DST for averaged upload",
            );
            let c = cpu_log.lock().unwrap();
            assert_eq!(
                c.frames.len(),
                i + 1,
                "{label}: subframes must not emit separately to cpu sink",
            );
        }
        let rgba = stepper.read_rgba_buffer().expect("read shuttered rgba");
        assert_eq!(cpu_log.lock().unwrap().frames[3].rgba, rgba.bytes);
        stepper.finish().expect("finish shuttered stepper");
        assert_eq!(gpu_log.lock().unwrap().finish_calls, 1);
        assert_eq!(cpu_log.lock().unwrap().finish_calls, 1);
    }

    struct DefaultUiCompositor;

    impl Compositor<AnimState> for DefaultUiCompositor {
        fn render(&mut self, f: &mut Frame<'_, AnimState>) {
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
        let (comp_rgba, comp_timings) =
            comp_timed.step_and_read_rgba().expect("step compositor timed");
        assert_eq!(comp_rgba.bytes, base_rgba.bytes);
        let comp_pass = comp_timings
            .passes
            .iter()
            .find(|p| p.name == "compositor")
            .expect("expected compositor pass timing");
        assert!(comp_pass.pass_count >= 1);
        assert_eq!(comp_pass.gpu_ms, comp_timings.gpu_ms);

        let has_encoder_ts = comp_timed.gpu().device.features().contains(
            rune_gpu::Features::TIMESTAMP_QUERY | rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
        );
        if !has_encoder_ts {
            assert!(
                comp_timings.gpu_ms.is_none(),
                "must degrade to None without TIMESTAMP_QUERY_INSIDE_ENCODERS",
            );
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

        if let Some(gpu) = Gpu::test_headless() {
            let gpu = Arc::new(gpu);
            let has_both = gpu.device.features().contains(
                rune_gpu::Features::TIMESTAMP_QUERY | rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS,
            );
            let mut shared_comp = HeadlessStepper::with_gpu(
                anim_app().compositor(DefaultUiCompositor),
                gpu,
                HeadlessStepperConfig::default().scale(1.0).gpu_timestamps(true),
            )
            .expect("compositor with_gpu stepper");
            let t = shared_comp.step_frame().expect("step shared compositor");
            if !has_both {
                assert!(
                    t.gpu_ms.is_none(),
                    "must degrade cleanly to None without encoder timestamp feature",
                );
            } else if let Some(ms) = t.gpu_ms {
                assert!(ms.is_finite() && ms >= 0.0);
            }
        }
    }

    #[test]
    fn gpu_timer_handles_failed_buffer_map_without_panic_and_recovers_staging_buffer() {
        use super::super::super::timings::GpuTimer;

        let Some(gpu) = Gpu::test_headless() else { return };
        let Some(mut timer) = GpuTimer::new(&gpu) else { return };

        let scope = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        timer.read_buffer().destroy();
        assert!(timer.read_ms(&gpu.device).is_none());
        drop(rune_core::task::block_on(scope.pop()));

        let check = gpu.device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        let mapped = Arc::new(Mutex::new(None));
        let slot = Arc::clone(&mapped);
        timer.read_buffer().slice(..).map_async(rune_gpu::MapMode::Read, move |res| {
            *slot.lock().unwrap() = Some(res.is_ok());
        });
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely())
            .expect("poll recovered timestamp staging buffer");
        assert_eq!(*mapped.lock().unwrap(), Some(true));
        timer.read_buffer().unmap();
        assert!(
            rune_core::task::block_on(check.pop()).is_none(),
            "recovered timestamp staging buffer must produce no validation errors",
        );
    }

    #[test]
    fn stepper_and_build_renderer_apply_layer_cache_budget() {
        use rune_render_core::layers_core::policy::default_cache_budget_for_bpp;

        let Some(gpu) = Gpu::test_headless() else { return };
        let sdr_default = default_cache_budget_for_bpp(4);
        let hdr_default = default_cache_budget_for_bpp(8);
        let big = 96u64 << 20;

        let config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: OFFSCREEN_FORMAT,
            width: 64,
            height: 64,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        let base_params = rune_host::window::SurfaceParams {
            srgb_blend: true,
            frame_callback_paced: false,
            wide_color: false,
            wide_color_blend: crate::WideColorBlend::Linear,
            wide_color_depth: crate::WideColorDepth::Float16,
            vsync: true,
            present_mode: None,
            retain_large_damage: false,
            layer_cache_budget: None,
            frame_latency: 2,
            prewarm_effects: crate::PrewarmEffects::NONE,
            prewarm_shaders: &[],
        };
        let mut renderer = rune_host::window::build_renderer(&gpu, &config, None, &base_params, false)
            .expect("build default renderer");
        assert_eq!(renderer.cache_budget(), sdr_default);
        for bytes in [0, big, u64::MAX] {
            let params = rune_host::window::SurfaceParams {
                layer_cache_budget: Some(bytes),
                ..base_params
            };
            renderer = rune_host::window::build_renderer(&gpu, &config, Some(renderer), &params, false)
                .expect("re-attach renderer with explicit cache budget");
            assert_eq!(renderer.cache_budget(), bytes);
        }

        fn cached_view(tick: &u32, _: &mut Cx<u32>) -> El {
            crate::col()
                .w_full()
                .h_full()
                .child(el().size(64.0, 64.0).fill(Color::BLACK).cache())
                .child(el().absolute((*tick % 16) as f32, 0.0).size(8.0, 8.0).fill(Color::WHITE))
        }
        let make_app = || App::new(AppSpec::new("cache-budget", (128.0, 128.0), || 0u32, cached_view));

        for (fmt, expected_default) in [
            (HeadlessPixelFormat::SrgbRgba8, sdr_default),
            (HeadlessPixelFormat::LinearRgba16F, hdr_default),
        ] {
            let cfg = HeadlessStepperConfig::default().size(128.0, 128.0).scale(1.0).pixel_format(fmt);
            let default_stepper = HeadlessStepper::new(make_app(), cfg.clone()).expect("default stepper");
            assert_eq!(default_stepper.renderer().cache_budget(), expected_default);

            let big_stepper = HeadlessStepper::new(make_app().layer_cache_budget(big), cfg).expect("big stepper");
            assert_eq!(big_stepper.renderer().cache_budget(), big);
        }

        let cfg = HeadlessStepperConfig::default().size(128.0, 128.0).scale(1.0);
        let mut zero_stepper = HeadlessStepper::new(make_app().layer_cache_budget(0), cfg.clone())
            .expect("zero-budget stepper");
        assert_eq!(zero_stepper.renderer().cache_budget(), 0);
        let zero_t = zero_stepper.step_frame().expect("step zero-budget");
        assert_eq!(zero_t.layer_bytes, 0);

        let mut max_stepper = HeadlessStepper::new(make_app().layer_cache_budget(u64::MAX), cfg)
            .expect("max-budget stepper");
        assert_eq!(max_stepper.renderer().cache_budget(), u64::MAX);
        let _ = max_stepper.step_frame().expect("step max-budget frame 1");
        max_stepper.update(|tick, _| *tick += 1);
        let max_t = max_stepper.step_frame().expect("step max-budget frame 2");
        assert!(max_t.layer_bytes > 0, "expected cached layer retained under u64::MAX budget");
    }
}