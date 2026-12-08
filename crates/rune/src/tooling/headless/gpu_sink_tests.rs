//! Unit and end-to-end headless GPU tests for [`GpuFrameSink`], [`GpuFrameRequest`],
//! [`CapturedGpuFrame`], [`capture_color_info`], and [`App::gpu_frame_sink`].

use std::sync::{Arc, Mutex};

use crate::native_surface::{ColorGamut, ColorInfo, Matrix, Transfer};
use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR};
use crate::tooling::{
    CapturedGpuFrame, GpuFrameRequest, GpuFrameSink, capture_color_info, headless_run, record,
};
use crate::{App, AppSpec, Color, Cx, El, Tx, el};

use super::gpu_sink::{is_supported_format, resolve_capture_format, validate_format};

// --- Pure unit tests (no GPU adapter required) ---

#[test]
fn capture_color_info_matches_format_and_blend_mode() {
    let srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let linear = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb };

    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgba8Unorm, true), srgb);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Bgra8Unorm, true), srgb);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgba8Unorm, false), linear);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Bgra8Unorm, false), linear);

    // Hardware sRGB targets always hold sRGB-encoded bytes regardless of srgb_blend.
    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgba8UnormSrgb, false), srgb);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Bgra8UnormSrgb, false), srgb);

    // 10-bit and half-float capture targets blend in linear light.
    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgb10a2Unorm, false), linear);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgba16Float, false), linear);
    assert_eq!(capture_color_info(wgpu::TextureFormat::Rgba16Float, true), linear);
}

#[test]
fn supported_format_validation_and_blend_resolution() {
    for fmt in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::TextureFormat::Rgb10a2Unorm,
        wgpu::TextureFormat::Rgba16Float,
    ] {
        assert!(is_supported_format(fmt));
        assert!(validate_format(fmt).is_ok());
    }
    for bad in [
        wgpu::TextureFormat::R8Unorm,
        wgpu::TextureFormat::Depth24Plus,
        wgpu::TextureFormat::Rgba32Uint,
    ] {
        assert!(!is_supported_format(bad));
        assert!(validate_format(bad).is_err());
    }

    assert_eq!(resolve_capture_format(None, true), (OFFSCREEN_FORMAT, true));
    assert_eq!(resolve_capture_format(None, false), (OFFSCREEN_FORMAT_LINEAR, false));
    assert_eq!(
        resolve_capture_format(Some(wgpu::TextureFormat::Rgb10a2Unorm), true),
        (wgpu::TextureFormat::Rgb10a2Unorm, false),
    );
    assert_eq!(
        resolve_capture_format(Some(wgpu::TextureFormat::Rgba16Float), true),
        (wgpu::TextureFormat::Rgba16Float, false),
    );
    assert_eq!(
        resolve_capture_format(Some(wgpu::TextureFormat::Bgra8Unorm), false),
        (wgpu::TextureFormat::Bgra8Unorm, true),
    );
    assert_eq!(
        resolve_capture_format(Some(wgpu::TextureFormat::Bgra8UnormSrgb), true),
        (wgpu::TextureFormat::Bgra8UnormSrgb, false),
    );
}

#[test]
fn decode_readback_handles_bgra_rgb10a2_linear_and_rgba16float() {
    // BGRA8 swaps R and B in place.
    let bgra = vec![10, 20, 30, 255];
    assert_eq!(
        record::decode_readback_to_srgb_rgba8(bgra, wgpu::TextureFormat::Bgra8Unorm, true),
        vec![30, 20, 10, 255],
    );

    // Rgb10a2Unorm linear -> sRGB RGBA8.
    let g_10 = (0.25f32 * 1023.0).round() as u32;
    let packed = 1023u32 | (g_10 << 10) | (0u32 << 20) | (3u32 << 30);
    let out10 = record::decode_readback_to_srgb_rgba8(
        packed.to_le_bytes().to_vec(),
        wgpu::TextureFormat::Rgb10a2Unorm,
        true,
    );
    let want_g = (crate::color::srgb_encode(0.25) * 255.0).round() as i32;
    assert_eq!(out10[0], 255);
    assert!((out10[1] as i32 - want_g).abs() <= 1, "got {}, want {want_g}", out10[1]);
    assert_eq!(out10[2], 0);
    assert_eq!(out10[3], 255);

    // Rgba16Float extended linear -> clamped sRGB RGBA8.
    let f16_one: u16 = 0x3c00;
    let f16_over: u16 = 0x3e00; // 1.5 -> clamped to 1.0 -> 255
    let f16_neg: u16 = 0xb400; // -0.25 -> clamped to 0.0 -> 0
    let mut raw16 = Vec::new();
    for bits in [f16_over, f16_neg, 0x3400u16, f16_one] {
        raw16.extend_from_slice(&bits.to_le_bytes());
    }
    let out16 = record::decode_readback_to_srgb_rgba8(raw16, wgpu::TextureFormat::Rgba16Float, true);
    assert_eq!(out16[0], 255);
    assert_eq!(out16[1], 0);
    assert!((out16[2] as i32 - want_g).abs() <= 1);
    assert_eq!(out16[3], 255);
}

// --- End-to-end headless GPU tests ---

struct PoolLog {
    requests: Vec<GpuFrameRequest>,
    before_submits: Vec<usize>,
    completed_indices: Vec<usize>,
    completed_colors: Vec<ColorInfo>,
    completed_formats: Vec<wgpu::TextureFormat>,
    completed_times: Vec<f64>,
    allocated_textures: usize,
    reused_textures: usize,
    finish_calls: usize,
    dropped: bool,
}

impl Default for PoolLog {
    fn default() -> Self {
        Self {
            requests: Vec::new(),
            before_submits: Vec::new(),
            completed_indices: Vec::new(),
            completed_colors: Vec::new(),
            completed_formats: Vec::new(),
            completed_times: Vec::new(),
            allocated_textures: 0,
            reused_textures: 0,
            finish_calls: 0,
            dropped: false,
        }
    }
}

struct PooledGpuSink {
    format: Option<wgpu::TextureFormat>,
    pool: Vec<wgpu::Texture>,
    log: Arc<Mutex<PoolLog>>,
    fail_acquire_at: Option<usize>,
    fail_before_submit_at: Option<usize>,
    fail_complete_at: Option<usize>,
    omit_copy_src: bool,
}

impl PooledGpuSink {
    fn new(format: Option<wgpu::TextureFormat>, log: Arc<Mutex<PoolLog>>) -> Self {
        Self {
            format,
            pool: Vec::new(),
            log,
            fail_acquire_at: None,
            fail_before_submit_at: None,
            fail_complete_at: None,
            omit_copy_src: false,
        }
    }
}

impl Drop for PooledGpuSink {
    fn drop(&mut self) {
        self.log.lock().unwrap().dropped = true;
    }
}

impl GpuFrameSink for PooledGpuSink {
    fn format(&self) -> Option<wgpu::TextureFormat> {
        self.format
    }

    fn acquire(
        &mut self,
        device: &wgpu::Device,
        request: &GpuFrameRequest,
    ) -> Result<wgpu::Texture, String> {
        if self.fail_acquire_at == Some(request.index) {
            return Err(format!("acquire failed at frame {}", request.index));
        }
        let mut log = self.log.lock().unwrap();
        log.requests.push(*request);
        let usage = if self.omit_copy_src {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        } else {
            request.required_usage
        };
        if let Some(pos) = self.pool.iter().position(|t| {
            t.width() == request.width
                && t.height() == request.height
                && t.format() == request.format
                && t.usage().contains(usage)
        }) {
            log.reused_textures += 1;
            return Ok(self.pool.swap_remove(pos));
        }
        log.allocated_textures += 1;
        Ok(device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pooled-gpu-sink"),
            size: wgpu::Extent3d {
                width: request.width,
                height: request.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: request.format,
            usage,
            view_formats: &[],
        }))
    }

    fn before_submit(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        request: &GpuFrameRequest,
    ) -> Result<(), String> {
        if self.fail_before_submit_at == Some(request.index) {
            return Err(format!("before_submit failed at frame {}", request.index));
        }
        encoder.insert_debug_marker("gpu-frame-sink-signal");
        self.log.lock().unwrap().before_submits.push(request.index);
        Ok(())
    }

    fn on_complete(&mut self, frame: CapturedGpuFrame) -> Result<(), String> {
        if self.fail_complete_at == Some(frame.index) {
            return Err(format!("on_complete failed at frame {}", frame.index));
        }
        {
            let mut log = self.log.lock().unwrap();
            log.completed_indices.push(frame.index);
            log.completed_colors.push(frame.color);
            log.completed_formats.push(frame.format);
            log.completed_times.push(frame.time_s);
        }
        self.pool.push(frame.into_texture());
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().finish_calls += 1;
        Ok(())
    }
}

fn step_poll(step: &mut usize, _t: f64, _tx: &mut Tx) -> bool {
    *step += 1;
    true
}

fn step_view(step: &usize, _: &mut Cx<usize>) -> El {
    let color = match *step % 3 {
        0 => Color { r: 1.0, g: 0.25, b: 0.0, a: 1.0 },
        1 => Color { r: 0.0, g: 1.0, b: 0.25, a: 1.0 },
        _ => Color::p3(1.0, 0.0, 0.0),
    };
    el().w_full().h_full().fill(color)
}

fn test_app() -> App<usize> {
    let spec = AppSpec {
        poll: Some(step_poll),
        ..AppSpec::new("gpu-sink-test", (32.0, 20.0), || 0usize, step_view)
    };
    App::new(spec)
}

#[test]
fn headless_gpu_sink_reuses_pooled_textures_without_copy_src_or_readback() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    for (requested, want_fmt, want_transfer) in [
        (None, OFFSCREEN_FORMAT, Transfer::Srgb),
        (Some(wgpu::TextureFormat::Rgb10a2Unorm), wgpu::TextureFormat::Rgb10a2Unorm, Transfer::Linear),
        (Some(wgpu::TextureFormat::Rgba16Float), wgpu::TextureFormat::Rgba16Float, Transfer::Linear),
    ] {
        let log = Arc::new(Mutex::new(PoolLog::default()));
        test_app()
            .gpu_frame_sink(PooledGpuSink::new(requested, Arc::clone(&log)))
            .args(
                ["--start", "0.1", "--frames", "6", "--fps", "10", "--scale", "1", "--size", "32x20"]
                    .map(String::from),
            )
            .try_run()
            .unwrap_or_else(|e| panic!("gpu_frame_sink {requested:?} failed: {e}"));

        let log = log.lock().unwrap();
        assert_eq!(log.finish_calls, 1);
        assert!(log.dropped);
        assert_eq!(log.requests.len(), 6);
        assert_eq!(log.before_submits, vec![0, 1, 2, 3, 4, 5]);
        assert_eq!(log.completed_indices, vec![0, 1, 2, 3, 4, 5]);
        assert!(
            log.allocated_textures <= record::DEPTH,
            "pool should cap allocations at DEPTH ({}), allocated {}",
            record::DEPTH,
            log.allocated_textures,
        );
        assert!(log.reused_textures >= 3, "expected texture reuse across 6 frames");
        for (i, req) in log.requests.iter().enumerate() {
            assert_eq!(req.index, i);
            assert_eq!(req.size(), (32, 20));
            assert_eq!(req.format, want_fmt);
            assert!(!req.needs_copy_src(), "GPU-only run must not require COPY_SRC");
            assert_eq!(req.required_usage, wgpu::TextureUsages::RENDER_ATTACHMENT);
            assert_eq!(
                req.color,
                ColorInfo { matrix: Matrix::Bt709, transfer: want_transfer, gamut: ColorGamut::Srgb },
            );
            assert_eq!(log.completed_formats[i], want_fmt);
            assert_eq!(log.completed_colors[i], req.color);
            assert!((log.completed_times[i] - (i + 1) as f64 * 0.1).abs() < 1e-9);
        }
    }
}

#[test]
fn headless_gpu_sink_alongside_cpu_frame_sink_requests_copy_src_and_decodes_f16() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let log = Arc::new(Mutex::new(PoolLog::default()));
    let cpu_frames = Arc::new(Mutex::new(Vec::new()));
    let cpu_out = Arc::clone(&cpu_frames);

    test_app()
        .gpu_frame_sink(PooledGpuSink::new(Some(wgpu::TextureFormat::Rgba16Float), Arc::clone(&log)))
        .on_captured_frame(move |frame| {
            cpu_out.lock().unwrap().push(frame);
            Ok(())
        })
        .args(["--frames", "3", "--fps", "10", "--scale", "1", "--size", "16x12"].map(String::from))
        .try_run()
        .expect("companion CPU + GPU sink in Rgba16Float must succeed");

    let log = log.lock().unwrap();
    assert_eq!(log.completed_indices, vec![0, 1, 2]);
    assert!(log.requests.iter().all(|r| r.needs_copy_src()));
    let cpu = cpu_frames.lock().unwrap();
    assert_eq!(cpu.len(), 3);
    for frame in cpu.iter() {
        assert_eq!(frame.rgba.len(), 16 * 12 * 4);
    }
}

#[test]
fn headless_gpu_sink_untouched_on_zero_frames_and_rejects_bad_format_or_usage() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    // --frames 0 leaves the sink completely untouched (no acquire, no finish).
    let log = Arc::new(Mutex::new(PoolLog::default()));
    test_app()
        .gpu_frame_sink(PooledGpuSink::new(Some(wgpu::TextureFormat::Rgba16Float), Arc::clone(&log)))
        .args(["--frames", "0", "--size", "16x12"].map(String::from))
        .try_run()
        .expect("--frames 0 must succeed");
    {
        let log = log.lock().unwrap();
        assert!(log.requests.is_empty());
        assert_eq!(log.finish_calls, 0);
    }

    // Unsupported explicit format fails cleanly at startup.
    let bad_log = Arc::new(Mutex::new(PoolLog::default()));
    let err = test_app()
        .gpu_frame_sink(PooledGpuSink::new(Some(wgpu::TextureFormat::R8Unorm), Arc::clone(&bad_log)))
        .args(["--frames", "1", "--size", "16x12"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains("unsupported GpuFrameSink texture format"), "unexpected error: {err}");

    // Missing COPY_SRC when a companion CPU FrameSink is attached fails cleanly before wgpu validation.
    let usage_log = Arc::new(Mutex::new(PoolLog::default()));
    let mut omit_sink = PooledGpuSink::new(None, Arc::clone(&usage_log));
    omit_sink.omit_copy_src = true;
    let err = test_app()
        .gpu_frame_sink(omit_sink)
        .on_captured_frame(|_| Ok(()))
        .args(["--frames", "1", "--size", "16x12"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains("missing required usage"), "unexpected error: {err}");
    assert_eq!(usage_log.lock().unwrap().finish_calls, 0);
}

#[test]
fn headless_gpu_sink_errors_abort_without_calling_finish() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    for (mode, label) in [(0, "acquire failed"), (1, "before_submit failed"), (2, "on_complete failed")] {
        let log = Arc::new(Mutex::new(PoolLog::default()));
        let mut sink = PooledGpuSink::new(None, Arc::clone(&log));
        match mode {
            0 => sink.fail_acquire_at = Some(1),
            1 => sink.fail_before_submit_at = Some(1),
            _ => sink.fail_complete_at = Some(1),
        }
        let err = test_app()
            .gpu_frame_sink(sink)
            .args(["--frames", "4", "--fps", "10", "--scale", "1", "--size", "16x12"].map(String::from))
            .try_run()
            .unwrap_err();
        assert!(err.contains(label), "mode {mode}: expected {label:?}, got {err:?}");
        assert_eq!(log.lock().unwrap().finish_calls, 0, "mode {mode}: finish() must not run on error");
    }
}