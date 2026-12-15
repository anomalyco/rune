//! Unit and end-to-end headless GPU tests for BT.2020 PQ / HLG [`GpuFrameSink`] encoding
//! ([`CaptureEncode`], `HdrEncodePass`, and matching BT.2020 [`ColorInfo`]).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::color::{linear_bt2020_to_srgb, linear_p3_to_srgb};
use crate::image::{
    ColorGamut, ColorInfo, DEFAULT_HDR_PEAK_NITS, Matrix, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS,
    Transfer, pq_eotf, pq_inv_eotf,
};
#[cfg(feature = "media")]
use crate::native_surface::hlg_to_linear_edr_rgb;
use crate::render::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, f16_bits_to_f32};
use crate::tooling::{
    CaptureEncode, CapturedGpuFrame, GpuFrameRequest, GpuFrameSink, capture_color_info,
    headless_run,
};
use crate::{App, AppSpec, Color, Cx, El, el, row};

use super::gpu_sink::{
    CapturePlan, is_hdr_encode_format, resolve_capture_plan, validate_format_and_encode,
};
#[cfg(feature = "media")]
use super::hdr_encode::{HLG_PEAK_SCALE, encode_hlg_bt2020_cpu, hlg_oetf};
use super::hdr_encode::{
    HdrEncodeUniforms, WGSL, encode_hdr_bt2020_cpu, encode_pq_bt2020_cpu, sanitize_pq_params,
};

// --- Pure unit tests (no GPU adapter required) ---

#[test]
fn wgsl_parses_validates_and_matches_uniform_layout() {
    use std::mem::{offset_of, size_of};
    use naga::{
        TypeInner,
        front::wgsl,
        proc::Layouter,
        valid::{Capabilities, ValidationFlags, Validator},
    };

    let module = wgsl::parse_str(WGSL)
        .unwrap_or_else(|e| panic!("hdr_encode WGSL parse failed: {}", e.emit_to_string(WGSL)));
    Validator::new(ValidationFlags::all(), Capabilities::default())
        .validate(&module)
        .unwrap_or_else(|e| panic!("hdr_encode WGSL validation failed: {e}"));

    let mut layouter = Layouter::default();
    layouter
        .update(module.to_ctx())
        .unwrap_or_else(|e| panic!("hdr_encode WGSL layout failed: {e}"));

    let (handle, ty) = module
        .types
        .iter()
        .find(|(_, t)| t.name.as_deref() == Some("HdrEncodeUniforms"))
        .expect("WGSL struct HdrEncodeUniforms not found");
    assert_eq!(layouter[handle].size as usize, size_of::<HdrEncodeUniforms>());
    let TypeInner::Struct { members, span } = &ty.inner else {
        panic!("HdrEncodeUniforms is not a struct");
    };
    assert_eq!(*span as usize, size_of::<HdrEncodeUniforms>());
    let expected: &[(&str, usize)] = &[
        ("params", offset_of!(HdrEncodeUniforms, params)),
        ("flags", offset_of!(HdrEncodeUniforms, flags)),
    ];
    assert_eq!(members.len(), expected.len());
    for (member, &(name, offset)) in members.iter().zip(expected) {
        assert_eq!(member.name.as_deref(), Some(name));
        assert_eq!(member.offset as usize, offset, "offset mismatch for {name}");
    }
}

#[test]
fn capture_encode_color_info_validation_and_plan_resolution() {
    assert_eq!(CaptureEncode::default(), CaptureEncode::Native);
    assert!(!CaptureEncode::Native.is_hdr());
    assert!(CaptureEncode::pq(4000.0).is_hdr());
    assert!(CaptureEncode::hlg().is_hdr());

    // Native encoding matches `capture_color_info` across every supported format.
    for fmt in [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::Rgb10a2Unorm,
        rune_gpu::TextureFormat::Rgba16Float,
    ] {
        for srgb_blend in [false, true] {
            assert_eq!(
                CaptureEncode::Native.color_info(fmt, srgb_blend),
                capture_color_info(fmt, srgb_blend),
            );
        }
    }

    // PQ and HLG tag output as BT.2020 with matching transfer regardless of blend flag.
    let want_pq = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let want_hlg = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Hlg,
        gamut: ColorGamut::Bt2020,
    };
    for fmt in [rune_gpu::TextureFormat::Rgb10a2Unorm, rune_gpu::TextureFormat::Rgba16Float] {
        assert!(is_hdr_encode_format(fmt));
        assert_eq!(CaptureEncode::pq(4000.0).color_info(fmt, false), want_pq);
        assert_eq!(CaptureEncode::pq(4000.0).color_info(fmt, true), want_pq);
        assert_eq!(CaptureEncode::Hlg.color_info(fmt, false), want_hlg);
        assert_eq!(CaptureEncode::Hlg.color_info(fmt, true), want_hlg);
        assert!(validate_format_and_encode(Some(fmt), CaptureEncode::pq(4000.0)).is_ok());
        assert!(validate_format_and_encode(Some(fmt), CaptureEncode::Hlg).is_ok());
    }

    // HDR defaults to Rgb10a2Unorm sink target and renders into Rgba16Float linear light.
    assert!(validate_format_and_encode(None, CaptureEncode::pq(1000.0)).is_ok());
    assert!(validate_format_and_encode(None, CaptureEncode::Hlg).is_ok());
    assert_eq!(
        resolve_capture_plan(None, CaptureEncode::pq(4000.0), true),
        CapturePlan {
            render_format: rune_gpu::TextureFormat::Rgba16Float,
            sink_format: rune_gpu::TextureFormat::Rgb10a2Unorm,
            srgb_blend: false,
            needs_hdr_pass: true,
        },
    );
    assert_eq!(
        resolve_capture_plan(Some(rune_gpu::TextureFormat::Rgba16Float), CaptureEncode::Hlg, true),
        CapturePlan {
            render_format: rune_gpu::TextureFormat::Rgba16Float,
            sink_format: rune_gpu::TextureFormat::Rgba16Float,
            srgb_blend: false,
            needs_hdr_pass: true,
        },
    );

    // Native plan preserves default SDR formats bit-for-bit.
    assert_eq!(
        resolve_capture_plan(None, CaptureEncode::Native, true),
        CapturePlan {
            render_format: OFFSCREEN_FORMAT,
            sink_format: OFFSCREEN_FORMAT,
            srgb_blend: true,
            needs_hdr_pass: false,
        },
    );
    assert_eq!(
        resolve_capture_plan(None, CaptureEncode::Native, false),
        CapturePlan {
            render_format: OFFSCREEN_FORMAT_LINEAR,
            sink_format: OFFSCREEN_FORMAT_LINEAR,
            srgb_blend: false,
            needs_hdr_pass: false,
        },
    );

    // 8-bit formats are rejected for HDR PQ / HLG encoding.
    for fmt in [
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureFormat::Rgba8UnormSrgb,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureFormat::R8Unorm,
    ] {
        assert!(!is_hdr_encode_format(fmt));
        assert!(validate_format_and_encode(Some(fmt), CaptureEncode::pq(1000.0)).is_err());
        assert!(validate_format_and_encode(Some(fmt), CaptureEncode::Hlg).is_err());
    }
}

#[test]
fn pq_param_sanitization_handles_custom_white_bounds_and_non_finite() {
    assert_eq!(sanitize_pq_params(203.0, 4000.0), (203.0, 4000.0));
    assert_eq!(sanitize_pq_params(100.0, 1000.0), (100.0, 1000.0));
    assert_eq!(sanitize_pq_params(f32::NAN, f32::NAN), (SDR_REFERENCE_WHITE_NITS, DEFAULT_HDR_PEAK_NITS));
    assert_eq!(sanitize_pq_params(-10.0, 0.0), (SDR_REFERENCE_WHITE_NITS, DEFAULT_HDR_PEAK_NITS));
    assert_eq!(sanitize_pq_params(f32::INFINITY, f32::INFINITY), (SDR_REFERENCE_WHITE_NITS, DEFAULT_HDR_PEAK_NITS));
    assert_eq!(sanitize_pq_params(203.0, 50.0), (203.0, 203.0));
    assert_eq!(sanitize_pq_params(203.0, 50_000.0), (203.0, PQ_PEAK_NITS));
    assert_eq!(sanitize_pq_params(2000.0, f32::NAN), (2000.0, 2000.0));
}

#[test]
fn cpu_pq_bt2020_round_trips_with_rune_media_pq_eotf_and_bt2020_decode() {
    let patches = [0.0f32, 0.5, 1.0, 4.93, 19.7];
    let mut prev = -1.0f32;
    for lin in patches {
        let enc = encode_pq_bt2020_cpu([lin, lin, lin], SDR_REFERENCE_WHITE_NITS, 4000.0);
        assert!((enc[0] - enc[1]).abs() < 1e-6 && (enc[1] - enc[2]).abs() < 1e-6);
        let want = pq_inv_eotf((lin * SDR_REFERENCE_WHITE_NITS) / PQ_PEAK_NITS);
        assert!((enc[0] - want).abs() < 1e-5, "lin={lin}: enc={}, want={want}", enc[0]);
        assert!(enc[0] > prev, "non-monotonic at lin={lin}: {} <= {prev}", enc[0]);
        prev = enc[0];

        // Round-trip through rune-media's PQ EOTF + BT.2020 -> linear sRGB decode.
        let bt2020_edr = enc.map(|c| pq_eotf(c) * (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS));
        let back = linear_bt2020_to_srgb(bt2020_edr);
        for c in 0..3 {
            let tol = (lin * 1e-4).max(1e-4);
            assert!((back[c] - lin).abs() < tol, "lin={lin}: back={back:?}");
        }
    }

    // Saturated sRGB and Display P3 colors round-trip through PQ + BT.2020 decode.
    for rgb in [
        [1.0, 0.25, 0.0],
        [0.0, 2.5, 0.5],
        [4.0, 1.0, 0.25],
        linear_p3_to_srgb([0.0, 1.0, 0.0]),
        linear_p3_to_srgb([0.0, 0.0, 1.0]),
    ] {
        let enc = encode_pq_bt2020_cpu(rgb, SDR_REFERENCE_WHITE_NITS, 4000.0);
        let bt2020_edr = enc.map(|c| pq_eotf(c) * (PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS));
        let back = linear_bt2020_to_srgb(bt2020_edr);
        for c in 0..3 {
            let tol = (rgb[c].abs() * 1e-3).max(1e-3);
            assert!((back[c] - rgb[c]).abs() < tol, "rgb={rgb:?}, back={back:?}");
        }
    }

    // Highlights above `peak_nits` clip cleanly to `pq_inv_eotf(peak_nits / 10_000)`.
    let clipped = encode_pq_bt2020_cpu([40.0, 40.0, 40.0], SDR_REFERENCE_WHITE_NITS, 4000.0);
    let peak_code = pq_inv_eotf(4000.0 / PQ_PEAK_NITS);
    assert!((clipped[0] - peak_code).abs() < 1e-5);

    // Custom SDR diffuse white (100 cd/m²) scales linear 1.0 to 100 cd/m².
    let white_100 = encode_pq_bt2020_cpu([1.0, 1.0, 1.0], 100.0, 1000.0);
    assert!((white_100[0] - pq_inv_eotf(100.0 / PQ_PEAK_NITS)).abs() < 1e-5);

    // NaN and negative values clamp cleanly to 0; +Inf clips cleanly to peak.
    assert_eq!(encode_pq_bt2020_cpu([f32::NAN, -1.0, f32::NEG_INFINITY], 203.0, 4000.0), [0.0; 3]);
    let inf_enc = encode_pq_bt2020_cpu([f32::INFINITY; 3], 203.0, 4000.0);
    assert!((inf_enc[0] - peak_code).abs() < 1e-5);
}

#[cfg(feature = "media")]
#[test]
fn cpu_hlg_bt2020_round_trips_with_rune_media_hlg_decode() {
    // OETF knee continuity at E = 1/12 (0.5 signal) and endpoint 1.0.
    assert_eq!(hlg_oetf(0.0), 0.0);
    assert_eq!(hlg_oetf(-0.1), 0.0);
    assert_eq!(hlg_oetf(f32::NAN), 0.0);
    assert!((hlg_oetf(1.0 / 12.0) - 0.5).abs() < 1e-6);
    assert!((hlg_oetf(1.0 / 12.0 + 1e-5) - 0.5).abs() < 1e-4);
    assert!((hlg_oetf(1.0) - 1.0).abs() < 1e-5);

    // 1.0 (203 cd/m² SDR white) encodes to 75% HLG; HLG_PEAK_SCALE encodes to 100% HLG.
    let sdr_white = encode_hlg_bt2020_cpu([1.0, 1.0, 1.0]);
    for c in 0..3 {
        assert!((sdr_white[c] - 0.75).abs() < 1e-5, "sdr_white={sdr_white:?}");
    }
    let peak = encode_hlg_bt2020_cpu([HLG_PEAK_SCALE; 3]);
    for c in 0..3 {
        assert!((peak[c] - 1.0).abs() < 1e-5, "peak={peak:?}");
    }

    // Round-trip neutral and saturated colors against rune-media's `hlg_to_linear_edr_rgb` +
    // `linear_bt2020_to_srgb`.
    for rgb in [
        [0.0, 0.0, 0.0],
        [0.25, 0.25, 0.25],
        [0.5, 0.5, 0.5],
        [1.0, 1.0, 1.0],
        [2.5, 1.0, 0.25],
        [3.0, 0.2, 0.1],
        [HLG_PEAK_SCALE, HLG_PEAK_SCALE, HLG_PEAK_SCALE],
        linear_p3_to_srgb([0.0, 1.0, 0.0]),
        linear_p3_to_srgb([0.0, 0.0, 1.0]),
    ] {
        let enc = encode_hlg_bt2020_cpu(rgb);
        let bt2020_edr = hlg_to_linear_edr_rgb(enc, ColorGamut::Bt2020);
        let back = linear_bt2020_to_srgb(bt2020_edr);
        for c in 0..3 {
            let tol = (rgb[c].abs() * 1e-4).max(1e-4);
            assert!((back[c] - rgb[c]).abs() < tol, "rgb={rgb:?}, enc={enc:?}, back={back:?}");
        }
    }

    // NaN / negative clamp to 0; values past 1000 cd/m² clip cleanly to 1.0.
    assert_eq!(encode_hlg_bt2020_cpu([f32::NAN, -2.0, f32::NEG_INFINITY]), [0.0; 3]);
    assert_eq!(encode_hlg_bt2020_cpu([25.0, 25.0, 25.0]), [1.0; 3]);
}

// --- End-to-end headless GPU tests ---

struct ReadbackFrame {
    format: rune_gpu::TextureFormat,
    color: ColorInfo,
    width: u32,
    bytes: Vec<u8>,
}

struct ReadbackLog {
    requests: Vec<GpuFrameRequest>,
    frames: Vec<ReadbackFrame>,
}

struct HdrReadbackSink {
    format: Option<rune_gpu::TextureFormat>,
    encode: CaptureEncode,
    device: Option<rune_gpu::Device>,
    pending: VecDeque<(rune_gpu::Texture, rune_staging::Readback)>,
    log: Arc<Mutex<ReadbackLog>>,
}

impl HdrReadbackSink {
    fn new(
        format: Option<rune_gpu::TextureFormat>,
        encode: CaptureEncode,
        log: Arc<Mutex<ReadbackLog>>,
    ) -> Self {
        Self { format, encode, device: None, pending: VecDeque::new(), log }
    }
}

impl GpuFrameSink for HdrReadbackSink {
    fn format(&self) -> Option<rune_gpu::TextureFormat> {
        self.format
    }

    fn encode(&self) -> CaptureEncode {
        self.encode
    }

    fn acquire(
        &mut self,
        device: &rune_gpu::Device,
        request: &GpuFrameRequest,
    ) -> Result<rune_gpu::Texture, String> {
        self.device = Some(device.clone());
        self.log.lock().unwrap().requests.push(*request);
        let texture = device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("hdr-test-sink"),
            size: rune_gpu::Extent3d {
                width: request.width,
                height: request.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: request.format,
            usage: request.required_usage | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let bpp = request.format.block_copy_size(None).unwrap_or(4);
        let rb = rune_staging::Readback::new(device, "hdr-test-rb", request.width, request.height, bpp);
        self.pending.push_back((texture.clone(), rb));
        Ok(texture)
    }

    fn before_submit(
        &mut self,
        encoder: &mut rune_gpu::CommandEncoder,
        _request: &GpuFrameRequest,
    ) -> Result<(), String> {
        if let Some((texture, rb)) = self.pending.back() {
            rb.copy_from(encoder, texture);
        }
        Ok(())
    }

    fn on_complete(&mut self, frame: CapturedGpuFrame) -> Result<(), String> {
        let (_, rb) = self.pending.pop_front().expect("pending readback");
        let bytes = rb.read(self.device.as_ref().expect("device"));
        self.log.lock().unwrap().frames.push(ReadbackFrame {
            format: frame.format,
            color: frame.color,
            width: frame.width,
            bytes,
        });
        Ok(())
    }
}

fn unpack_rgb10a2_at(frame: &ReadbackFrame, x: u32, y: u32) -> [u32; 4] {
    let idx = ((y * frame.width + x) * 4) as usize;
    let v = u32::from_le_bytes([
        frame.bytes[idx],
        frame.bytes[idx + 1],
        frame.bytes[idx + 2],
        frame.bytes[idx + 3],
    ]);
    [v & 0x3ff, (v >> 10) & 0x3ff, (v >> 20) & 0x3ff, (v >> 30) & 0x3]
}

fn unpack_f16_rgba_at(frame: &ReadbackFrame, x: u32, y: u32) -> [f32; 4] {
    let idx = ((y * frame.width + x) * 8) as usize;
    let lane = |c: usize| {
        let o = idx + c * 2;
        f16_bits_to_f32(u16::from_le_bytes([frame.bytes[o], frame.bytes[o + 1]]))
    };
    [lane(0), lane(1), lane(2), lane(3)]
}

const PQ_PATCH_VALUES: [f32; 6] = [0.0, 0.5, 1.0, 4.93, 19.7, 30.0];

fn pq_patches_view(_: &(), _: &mut Cx<()>) -> El {
    PQ_PATCH_VALUES.into_iter().fold(row().w_full().h_full(), |r, v| {
        r.child(el().w(8.0).h_full().fill(Color { r: v, g: v, b: v, a: 1.0 }))
    })
}

fn custom_pq_view(_: &(), _: &mut Cx<()>) -> El {
    let colors = [
        Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
        Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
        Color { r: 5.0, g: 5.0, b: 5.0, a: 1.0 },
        Color { r: 10.0, g: 10.0, b: 10.0, a: 1.0 },
        Color::p3(1.0, 0.0, 0.0),
        Color { r: 2.0, g: 0.5, b: 0.1, a: 1.0 },
    ];
    colors.into_iter().fold(row().w_full().h_full(), |r, c| {
        r.child(el().w(8.0).h_full().fill(c))
    })
}

#[cfg(feature = "media")]
fn hlg_patches_view(_: &(), _: &mut Cx<()>) -> El {
    let colors = [
        Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
        Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 },
        Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 },
        Color { r: 2.5, g: 2.5, b: 2.5, a: 1.0 },
        Color { r: HLG_PEAK_SCALE, g: HLG_PEAK_SCALE, b: HLG_PEAK_SCALE, a: 1.0 },
        Color { r: 2.0, g: 0.75, b: 0.25, a: 1.0 },
    ];
    colors.into_iter().fold(row().w_full().h_full(), |r, c| {
        r.child(el().w(8.0).h_full().fill(c))
    })
}

#[test]
fn headless_gpu_sink_pq_10bit_matches_pq_inv_eotf_monotonic_and_tagged_bt2020() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    let log = Arc::new(Mutex::new(ReadbackLog { requests: Vec::new(), frames: Vec::new() }));
    let encode = CaptureEncode::pq(4000.0);
    App::new(AppSpec::new("hdr-pq-10bit", (48.0, 8.0), || (), pq_patches_view))
        .gpu_frame_sink(HdrReadbackSink::new(
            Some(rune_gpu::TextureFormat::Rgb10a2Unorm),
            encode,
            Arc::clone(&log),
        ))
        .args(["--frames", "1", "--scale", "1", "--size", "48x8"].map(String::from))
        .try_run()
        .expect("PQ 10-bit headless capture must succeed");

    let log = log.lock().unwrap();
    let want_color = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    assert_eq!(log.requests.len(), 1);
    assert_eq!(log.requests[0].format, rune_gpu::TextureFormat::Rgb10a2Unorm);
    assert_eq!(log.requests[0].color, want_color);
    assert!(!log.requests[0].needs_copy_src());

    assert_eq!(log.frames.len(), 1);
    let frame = &log.frames[0];
    assert_eq!(frame.format, rune_gpu::TextureFormat::Rgb10a2Unorm);
    assert_eq!(frame.color, want_color);

    let mut prev_code: i32 = -1;
    for (i, lin) in PQ_PATCH_VALUES.into_iter().enumerate() {
        let px = unpack_rgb10a2_at(frame, (i as u32) * 8 + 4, 4);
        assert_eq!(px[3], 3, "patch {i}: expected opaque 2-bit alpha");
        let want_nits = (lin * SDR_REFERENCE_WHITE_NITS).min(4000.0);
        let want_code = (pq_inv_eotf(want_nits / PQ_PEAK_NITS) * 1023.0).round() as i32;
        for ch in 0..3 {
            let got = px[ch] as i32;
            assert!(
                (got - want_code).abs() <= 1,
                "patch {i} (lin={lin}, nits={want_nits}) ch={ch}: got code {got}, want {want_code}",
            );
        }
        if i < 5 {
            assert!(
                px[0] as i32 > prev_code,
                "patch {i} (lin={lin}) not strictly monotonic: {} <= {prev_code}",
                px[0],
            );
            prev_code = px[0] as i32;
        }
    }
}

#[test]
fn headless_gpu_sink_pq_rgba16float_custom_sdr_white_and_wide_gamut() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    let encode = CaptureEncode::pq_with_sdr_white(100.0, 1000.0);
    let log = Arc::new(Mutex::new(ReadbackLog { requests: Vec::new(), frames: Vec::new() }));
    App::new(AppSpec::new("hdr-pq-f16", (48.0, 8.0), || (), custom_pq_view))
        .gpu_frame_sink(HdrReadbackSink::new(
            Some(rune_gpu::TextureFormat::Rgba16Float),
            encode,
            Arc::clone(&log),
        ))
        .args(["--frames", "1", "--scale", "1", "--size", "48x8"].map(String::from))
        .try_run()
        .expect("PQ Rgba16Float headless capture must succeed");

    let log = log.lock().unwrap();
    let frame = &log.frames[0];
    assert_eq!(frame.format, rune_gpu::TextureFormat::Rgba16Float);
    assert_eq!(
        frame.color,
        ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
    );

    let p3_red = linear_p3_to_srgb([1.0, 0.0, 0.0]);
    let inputs = [
        [0.0, 0.0, 0.0],
        [1.0, 1.0, 1.0],
        [5.0, 5.0, 5.0],
        [10.0, 10.0, 10.0],
        p3_red,
        [2.0, 0.5, 0.1],
    ];
    for (i, rgb) in inputs.into_iter().enumerate() {
        let px = unpack_f16_rgba_at(frame, (i as u32) * 8 + 4, 4);
        assert!((px[3] - 1.0).abs() < 1e-3, "patch {i}: alpha={}", px[3]);
        let want = encode_hdr_bt2020_cpu(rgb, encode);
        for c in 0..3 {
            assert!(
                (px[c] - want[c]).abs() <= 2e-3,
                "patch {i} ch={c}: got {}, want {}",
                px[c],
                want[c],
            );
        }
        // Round-trip GPU output back through rune-media PQ EOTF + BT.2020 -> linear sRGB.
        let bt2020_edr = [px[0], px[1], px[2]].map(|v| pq_eotf(v) * (PQ_PEAK_NITS / 100.0));
        let back = linear_bt2020_to_srgb(bt2020_edr);
        for c in 0..3 {
            let tol = (rgb[c].abs() * 0.03).max(0.02);
            assert!((back[c] - rgb[c]).abs() < tol, "patch {i} ch={c}: back={back:?}, want={rgb:?}");
        }
    }
}

#[cfg(feature = "media")]
#[test]
fn headless_gpu_sink_hlg_10bit_default_and_f16_round_trip_with_rune_media() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    let inputs = [
        [0.0, 0.0, 0.0],
        [0.5, 0.5, 0.5],
        [1.0, 1.0, 1.0],
        [2.5, 2.5, 2.5],
        [HLG_PEAK_SCALE, HLG_PEAK_SCALE, HLG_PEAK_SCALE],
        [2.0, 0.75, 0.25],
    ];
    let want_color = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Hlg,
        gamut: ColorGamut::Bt2020,
    };

    for (requested, want_fmt) in [
        (None, rune_gpu::TextureFormat::Rgb10a2Unorm),
        (Some(rune_gpu::TextureFormat::Rgba16Float), rune_gpu::TextureFormat::Rgba16Float),
    ] {
        let log = Arc::new(Mutex::new(ReadbackLog { requests: Vec::new(), frames: Vec::new() }));
        App::new(AppSpec::new("hdr-hlg", (48.0, 8.0), || (), hlg_patches_view))
            .gpu_frame_sink(HdrReadbackSink::new(requested, CaptureEncode::Hlg, Arc::clone(&log)))
            .args(["--frames", "1", "--scale", "1", "--size", "48x8"].map(String::from))
            .try_run()
            .unwrap_or_else(|e| panic!("HLG {requested:?} failed: {e}"));

        let log = log.lock().unwrap();
        let frame = &log.frames[0];
        assert_eq!(frame.format, want_fmt);
        assert_eq!(frame.color, want_color);

        for (i, rgb) in inputs.into_iter().enumerate() {
            let want = encode_hlg_bt2020_cpu(rgb);
            let got = match want_fmt {
                rune_gpu::TextureFormat::Rgb10a2Unorm => {
                    let px = unpack_rgb10a2_at(frame, (i as u32) * 8 + 4, 4);
                    assert_eq!(px[3], 3);
                    for c in 0..3 {
                        let want_code = (want[c] * 1023.0).round() as i32;
                        assert!(
                            (px[c] as i32 - want_code).abs() <= 1,
                            "HLG 10-bit patch {i} ch={c}: got {}, want {want_code}",
                            px[c],
                        );
                    }
                    [px[0] as f32 / 1023.0, px[1] as f32 / 1023.0, px[2] as f32 / 1023.0]
                }
                _ => {
                    let px = unpack_f16_rgba_at(frame, (i as u32) * 8 + 4, 4);
                    assert!((px[3] - 1.0).abs() < 1e-3);
                    for c in 0..3 {
                        assert!(
                            (px[c] - want[c]).abs() <= 2e-3,
                            "HLG f16 patch {i} ch={c}: got {}, want {}",
                            px[c],
                            want[c],
                        );
                    }
                    [px[0], px[1], px[2]]
                }
            };
            let bt2020_edr = hlg_to_linear_edr_rgb(got, ColorGamut::Bt2020);
            let back = linear_bt2020_to_srgb(bt2020_edr);
            for c in 0..3 {
                let tol = (rgb[c].abs() * 0.03).max(0.02);
                assert!(
                    (back[c] - rgb[c]).abs() < tol,
                    "HLG {want_fmt:?} patch {i} ch={c}: back={back:?}, want={rgb:?}",
                );
            }
        }
    }
}

#[test]
fn headless_gpu_sink_hdr_rejects_8bit_format_and_keeps_companion_srgb_readback_valid() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    // 8-bit format with PQ fails cleanly at startup.
    let bad_log = Arc::new(Mutex::new(ReadbackLog { requests: Vec::new(), frames: Vec::new() }));
    let err = App::new(AppSpec::new("hdr-bad-fmt", (16.0, 8.0), || (), pq_patches_view))
        .gpu_frame_sink(HdrReadbackSink::new(
            Some(rune_gpu::TextureFormat::Rgba8Unorm),
            CaptureEncode::pq(1000.0),
            bad_log,
        ))
        .args(["--frames", "1", "--scale", "1", "--size", "16x8"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(
        err.contains("expected Rgb10a2Unorm or Rgba16Float"),
        "unexpected error: {err}",
    );

    // Companion CPU FrameSink alongside HDR GpuFrameSink reads sRGB from the linear scene while
    // leaving GpuFrameRequest::needs_copy_src() false on the lent HDR texture.
    let hdr_log = Arc::new(Mutex::new(ReadbackLog { requests: Vec::new(), frames: Vec::new() }));
    let cpu_frames = Arc::new(Mutex::new(Vec::new()));
    let cpu_out = Arc::clone(&cpu_frames);
    App::new(AppSpec::new("hdr-companion", (48.0, 8.0), || (), pq_patches_view))
        .gpu_frame_sink(HdrReadbackSink::new(
            Some(rune_gpu::TextureFormat::Rgb10a2Unorm),
            CaptureEncode::pq(4000.0),
            Arc::clone(&hdr_log),
        ))
        .on_captured_frame(move |frame| {
            cpu_out.lock().unwrap().push(frame);
            Ok(())
        })
        .args(["--frames", "1", "--scale", "1", "--size", "48x8"].map(String::from))
        .try_run()
        .expect("companion CPU + HDR GPU sink must succeed");

    let hdr = hdr_log.lock().unwrap();
    assert!(!hdr.requests[0].needs_copy_src());
    let cpu = cpu_frames.lock().unwrap();
    assert_eq!(cpu.len(), 1);
    // Patch 2 (x=20, y=4) is linear 1.0 -> sRGB 255; Patch 1 (x=12, y=4) is linear 0.5 -> sRGB ~188.
    let px_white = &cpu[0].rgba[((4 * 48 + 20) * 4) as usize..((4 * 48 + 20) * 4 + 4) as usize];
    assert_eq!(px_white, &[255, 255, 255, 255]);
    let px_half = &cpu[0].rgba[((4 * 48 + 12) * 4) as usize..((4 * 48 + 12) * 4 + 4) as usize];
    let want_half = (crate::color::srgb_encode(0.5) * 255.0).round() as u8;
    assert!(px_half[0].abs_diff(want_half) <= 1, "companion sRGB half={px_half:?}, want {want_half}");
}