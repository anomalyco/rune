use super::*;
use super::gpu_tests::{Gpu, draw, pixel};
use super::hdr::{
    HLG_PEAK_SCALE, bt2390_eetf_edr, decode_rgb_linear, effective_headroom, hdr_uniform,
    hlg_inv_oetf, parse_content_light_level_info, parse_mastering_display_max_nits,
    resolve_content_peak_nits, sanitize_headroom, sanitize_peak_nits,
};
use super::transfer_tests::{pixel_f16, render_into, render_into_on};

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let unbiased = exp - 127 + 15;
    if unbiased >= 31 {
        return sign | 0x7c00;
    }
    if unbiased <= 0 {
        if unbiased < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - unbiased + 13);
        return sign | (m as u16);
    }
    let rounded = (mant + 0x0000_1000) >> 13;
    if rounded == 0x0400 {
        return sign | (((unbiased + 1) as u16) << 10);
    }
    sign | ((unbiased as u16) << 10) | (rounded as u16)
}

fn rgba16f_solid(width: u32, height: u32, rgba: [f32; 4], color: ColorInfo) -> ByteFrame {
    let mut px = [0u8; 8];
    for (i, ch) in rgba.into_iter().enumerate() {
        px[i * 2..i * 2 + 2].copy_from_slice(&f32_to_f16(ch).to_le_bytes());
    }
    ByteFrame {
        width,
        height,
        format: Format::Rgba16Float,
        color,
        planes: [px.repeat((width * height) as usize), Vec::new()],
    }
}

fn p010_solid(
    width: u32,
    height: u32,
    y_code10: u16,
    cb_code10: u16,
    cr_code10: u16,
    format: Format,
    color: ColorInfo,
) -> ByteFrame {
    let y_bytes = (y_code10 << 6).to_le_bytes();
    let cb_bytes = (cb_code10 << 6).to_le_bytes();
    let cr_bytes = (cr_code10 << 6).to_le_bytes();
    let uv_pair = [cb_bytes[0], cb_bytes[1], cr_bytes[0], cr_bytes[1]];
    let n = (width * height) as usize;
    ByteFrame {
        width,
        height,
        format,
        color,
        planes: [y_bytes.repeat(n), uv_pair.repeat(n / 4)],
    }
}

fn srgb_u8(x: f32) -> u8 {
    (rune_core::color::srgb_encode(x.clamp(0.0, 1.0)).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[test]
fn pq_eotf_inverse_and_reference_white_anchors() {
    assert_eq!(pq_eotf(-0.1), 0.0);
    assert_eq!(pq_eotf(0.0), 0.0);
    assert_eq!(pq_eotf(f32::NAN), 0.0);
    assert_eq!(pq_eotf(1.0), 1.0);
    assert_eq!(pq_eotf(1.5), 1.0);
    assert_eq!(pq_inv_eotf(0.0), 0.0);
    assert_eq!(pq_inv_eotf(1.0), 1.0);

    for nits in [0.0f32, 1.0, 18.0, 100.0, 203.0, 400.0, 1000.0, 4000.0, 10_000.0] {
        let norm = nits / PQ_PEAK_NITS;
        let signal = pq_inv_eotf(norm);
        let back_nits = pq_eotf(signal) * PQ_PEAK_NITS;
        let tol = (nits * 1e-4).max(1e-4);
        assert!((back_nits - nits).abs() < tol, "nits={nits}: signal={signal}, back={back_nits}");

        let edr = linear(signal, Transfer::Pq);
        let want_edr = nits / SDR_REFERENCE_WHITE_NITS;
        assert!((edr - want_edr).abs() < (want_edr * 1e-4).max(1e-4), "nits={nits}: edr={edr}, want={want_edr}");
    }

    // Peak 10_000 / 203 ≈ 49.2611 linear EDR.
    assert!((linear(1.0, Transfer::Pq) - (10_000.0 / 203.0)).abs() < 1e-4);
}

#[test]
fn hlg_inverse_oetf_continuity_and_ootf_normalization() {
    // Continuity across the piecewise knee at E' = 0.5 (scene light = 1/12).
    let at_half = hlg_inv_oetf(0.5);
    let above_half = hlg_inv_oetf(0.5 + 1e-5);
    assert!((at_half - 1.0 / 12.0).abs() < 1e-6);
    assert!((above_half - at_half).abs() < 1e-4);
    assert_eq!(hlg_inv_oetf(0.0), 0.0);
    assert!((hlg_inv_oetf(1.0) - 1.0).abs() < 1e-5);

    // 75% HLG neutral white equals 1.0 (203 cd/m² per ITU-R BT.2408).
    assert!((linear(0.75, Transfer::Hlg) - 1.0).abs() < 1e-5);
    assert!((linear(1.0, Transfer::Hlg) - HLG_PEAK_SCALE).abs() < 1e-5);
    assert_eq!(linear(0.0, Transfer::Hlg), 0.0);

    // RGB OOTF equals scalar linear() on neutral grays across every gamut.
    for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
        for x in [0.0f32, 0.25, 0.5, 0.75, 0.9, 1.0] {
            let rgb = hlg_to_linear_edr_rgb([x, x, x], gamut);
            let s = linear(x, Transfer::Hlg);
            for c in 0..3 {
                assert!((rgb[c] - s).abs() < 1e-5, "{gamut:?} x={x}: rgb={rgb:?}, scalar={s}");
            }
        }
    }

    // Pure BT.2020 red has lower scene luminance Y_s (0.2627) than neutral white, so OOTF gain
    // compresses pure red slightly relative to scalar per-channel E^1.2 while staying > 1.0 at peak.
    let red = hlg_to_linear_edr_rgb([1.0, 0.0, 0.0], ColorGamut::Bt2020);
    assert!(red[0] > 3.5 && red[0] < HLG_PEAK_SCALE && red[1] == 0.0 && red[2] == 0.0, "{red:?}");
}

#[test]
fn bt2390_eetf_passes_below_knee_and_rolls_off_monotonically() {
    // 4000-nit mastering at headroom 16.0: 100, 203, 1000 pass through; 4000 rolls off to 16.0.
    let patches = [100.0f32, 203.0, 1000.0, 2000.0, 3000.0, 4000.0];
    let mut prev = -1.0f32;
    for nits in patches {
        let edr = nits / SDR_REFERENCE_WHITE_NITS;
        let out = tone_map_bt2390([edr, edr, edr], 4000.0, 16.0)[0];
        assert!(out > prev, "non-monotonic at {nits} nits: {out} <= {prev}");
        assert!(out <= 16.0, "exceeded headroom 16.0 at {nits} nits: {out}");
        prev = out;
    }
    assert!((tone_map_bt2390([100.0 / 203.0; 3], 4000.0, 16.0)[0] - 100.0 / 203.0).abs() < 1e-4);
    assert!((tone_map_bt2390([1.0; 3], 4000.0, 16.0)[0] - 1.0).abs() < 1e-4);
    assert!((tone_map_bt2390([1000.0 / 203.0; 3], 4000.0, 16.0)[0] - 1000.0 / 203.0).abs() < 1e-3);
    assert!((tone_map_bt2390([4000.0 / 203.0; 3], 4000.0, 16.0)[0] - 16.0).abs() < 1e-3);

    // At headroom 1.0 (SDR), all patches stay in [0, 1] and remain strictly increasing up to peak.
    for peak in [1000.0f32, 4000.0, 10_000.0] {
        let mut prev_sdr = -1.0f32;
        for step in 0..=16 {
            let edr = (peak / SDR_REFERENCE_WHITE_NITS) * (step as f32 / 16.0);
            let out = bt2390_eetf_edr(edr, peak / SDR_REFERENCE_WHITE_NITS, 1.0);
            assert!(out >= prev_sdr, "peak={peak} step={step}: {out} < {prev_sdr}");
            assert!(out <= 1.0 + 1e-5, "peak={peak} step={step}: {out} > 1.0");
            prev_sdr = out;
        }
        assert!((prev_sdr - 1.0).abs() < 1e-4, "peak={peak}: endpoint {prev_sdr}");
    }

    // Hue/ratio preservation: scaling by maxRGB keeps channel ratios identical.
    let warm = [10.0, 4.0, 1.0];
    let mapped = tone_map_bt2390(warm, 4000.0, 1.0);
    assert!((mapped[1] / mapped[0] - 0.4).abs() < 1e-5, "{mapped:?}");
    assert!((mapped[2] / mapped[0] - 0.1).abs() < 1e-5, "{mapped:?}");

    // Sanitization guards non-finite and out-of-range inputs.
    assert_eq!(sanitize_headroom(f32::NAN), 1.0);
    assert_eq!(sanitize_headroom(f32::INFINITY), 1.0);
    assert_eq!(sanitize_headroom(0.5), 1.0);
    assert_eq!(sanitize_headroom(16.0), 16.0);
    assert_eq!(sanitize_peak_nits(f32::NAN), DEFAULT_HDR_PEAK_NITS);
    assert_eq!(sanitize_peak_nits(0.0), DEFAULT_HDR_PEAK_NITS);
    assert_eq!(sanitize_peak_nits(120.0), SDR_REFERENCE_WHITE_NITS);
    assert_eq!(sanitize_peak_nits(50_000.0), PQ_PEAK_NITS);
    assert_eq!(hdr_uniform(Transfer::Srgb, Some(4000.0), 16.0), [1.0, 1.0, 0.0, 0.0]);
}

#[test]
fn hdr10_clli_and_mdcv_metadata_parsers_and_fallback() {
    // 4-byte big-endian clli: MaxCLL = 4000, MaxFALL = 600.
    let mut clli = [0u8; 4];
    clli[0..2].copy_from_slice(&4000u16.to_be_bytes());
    clli[2..4].copy_from_slice(&600u16.to_be_bytes());
    assert_eq!(parse_content_light_level_info(&clli), Some(4000.0));
    assert_eq!(parse_content_light_level_info(&[0, 0, 2, 0]), None);
    assert_eq!(parse_content_light_level_info(&[0, 100]), None);

    // 24-byte big-endian mdcv: max_display_mastering_luminance at bytes 16..20 (0.0001 cd/m² units).
    let mut mdcv = [0u8; 24];
    mdcv[16..20].copy_from_slice(&(1000u32 * 10_000).to_be_bytes());
    assert_eq!(parse_mastering_display_max_nits(&mdcv), Some(1000.0));
    mdcv[16..20].copy_from_slice(&(4000u32 * 10_000).to_be_bytes());
    assert_eq!(parse_mastering_display_max_nits(&mdcv), Some(4000.0));
    mdcv[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(parse_mastering_display_max_nits(&mdcv), None);
    assert_eq!(parse_mastering_display_max_nits(&[0u8; 23]), None);

    // Precedence: MaxCLL > mastering display > 1000 cd/m² default.
    assert_eq!(resolve_content_peak_nits(Some(2500.0), Some(4000.0)), 2500.0);
    assert_eq!(resolve_content_peak_nits(None, Some(4000.0)), 4000.0);
    assert_eq!(resolve_content_peak_nits(Some(0.0), Some(4000.0)), 4000.0);
    assert_eq!(resolve_content_peak_nits(None, None), DEFAULT_HDR_PEAK_NITS);
    assert_eq!(resolve_content_peak_nits(Some(100.0), None), SDR_REFERENCE_WHITE_NITS);
}

#[test]
fn pq_and_hlg_gpu_rendering_headroom_and_linear_unclamped_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    assert_hdr_gpu_rendering(&gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn pq_and_hlg_gpu_rendering_headroom_and_linear_unclamped_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_hdr_gpu_rendering(&gpu);
}

fn assert_hdr_gpu_rendering(gpu: &Gpu) {
    let mut f16_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba16Float);
    let mut sdr_renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    assert_eq!(f16_renderer.edr_headroom(), 1.0);
    f16_renderer.set_edr_headroom(f32::NAN);
    assert_eq!(f16_renderer.edr_headroom(), 1.0);

    let surface = NativeSurface::new();
    let mut id = 1u64;

    // 1. Transfer::Linear stays unclamped (> 1.0 and < 0.0) on Rgba16Float, regardless of headroom,
    //    and converts BT.2020 gamut without spurious sRGB decode.
    let lin_color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb };
    surface.push_bytes(rgba16f_solid(8, 8, [4.5, -0.5, 12.0, 1.0], lin_color), id).unwrap();
    id += 1;
    let px = pixel_f16(
        &render_into(gpu, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
        8,
        4,
        4,
    );
    assert!((px[0] - 4.5).abs() < 0.02 && (px[1] + 0.5).abs() < 0.02 && (px[2] - 12.0).abs() < 0.05, "unclamped linear: {px:?}");

    // On srgb_blend SDR target, Transfer::Linear encodes to sRGB and clamps cleanly.
    surface.push_bytes(rgba16f_solid(8, 8, [4.5, 0.25, -0.5, 1.0], lin_color), id).unwrap();
    id += 1;
    let sdr_lin = pixel(
        &render_into(gpu, &mut sdr_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm),
        8,
        4,
        4,
    );
    assert_eq!(sdr_lin[0], 255);
    assert!(sdr_lin[1].abs_diff(srgb_u8(0.25)) <= 1, "sdr linear g={}", sdr_lin[1]);
    assert_eq!(sdr_lin[2], 0);

    // 2. PQ patches (100, 203, 1000, 4000 cd/m²) with 4000-nit content peak at headroom 16.0 vs 1.0.
    let pq_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    f16_renderer.set_edr_headroom(16.0);
    assert_eq!(f16_renderer.edr_headroom(), 16.0);
    let mut vals_16 = Vec::new();
    for nits in [100.0f32, 203.0, 1000.0, 4000.0] {
        let e = pq_inv_eotf(nits / PQ_PEAK_NITS);
        surface.push_bytes_with_peak_nits(rgba16f_solid(8, 8, [e, e, e, 1.0], pq_color), id, 4000.0).unwrap();
        id += 1;
        let out = pixel_f16(
            &render_into(gpu, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
            8,
            4,
            4,
        );
        vals_16.push(out[0]);
    }
    assert!((vals_16[0] - 0.4926).abs() < 0.02, "100 nit @ 16x: {vals_16:?}");
    assert!((vals_16[1] - 1.0).abs() < 0.03, "203 nit @ 16x: {vals_16:?}");
    assert!((vals_16[2] - 4.926).abs() < 0.1, "1000 nit @ 16x: {vals_16:?}");
    assert!(vals_16[3] > vals_16[2] && vals_16[3] <= 16.05, "4000 nit @ 16x: {vals_16:?}");
    assert!(vals_16.windows(2).all(|w| w[1] > w[0]), "not monotonic @ 16x: {vals_16:?}");

    // With headroom 1.0, every PQ patch tone-maps to <= 1.0 and stays monotonic.
    f16_renderer.set_edr_headroom(1.0);
    sdr_renderer.set_edr_headroom(16.0); // Non-float target must ignore >1.0 and force 1.0.
    let mut vals_1 = Vec::new();
    for nits in [100.0f32, 203.0, 1000.0, 4000.0] {
        let e = pq_inv_eotf(nits / PQ_PEAK_NITS);
        surface.push_bytes_with_peak_nits(rgba16f_solid(8, 8, [e, e, e, 1.0], pq_color), id, 4000.0).unwrap();
        id += 1;
        let out = pixel_f16(
            &render_into(gpu, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
            8,
            4,
            4,
        );
        let want = tone_map_bt2390([nits / SDR_REFERENCE_WHITE_NITS; 3], 4000.0, 1.0)[0];
        assert!(out[0] <= 1.01, "1x exceeded 1.0 at {nits}: {out:?}");
        assert!((out[0] - want).abs() < 0.02, "1x mismatch at {nits}: got {}, want {want}", out[0]);
        vals_1.push(out[0]);

        let sdr = pixel(
            &render_into(gpu, &mut sdr_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm),
            8,
            4,
            4,
        );
        assert!(sdr[0].abs_diff(srgb_u8(want)) <= 2, "sdr PQ {nits}: got {}, want {}", sdr[0], srgb_u8(want));
    }
    assert!(vals_1.windows(2).all(|w| w[1] > w[0]), "not monotonic @ 1x: {vals_1:?}");

    // 3. HLG patches: 75% == 1.0 and 100% ≈ 4.9224 at headroom 16.0; all <= 1.0 at headroom 1.0.
    let hlg_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };
    f16_renderer.set_edr_headroom(16.0);
    for (sig, want) in [(0.0f32, 0.0f32), (0.5, linear(0.5, Transfer::Hlg)), (0.75, 1.0), (1.0, HLG_PEAK_SCALE)] {
        surface.push_bytes(rgba16f_solid(8, 8, [sig, sig, sig, 1.0], hlg_color), id).unwrap();
        id += 1;
        let out = pixel_f16(
            &render_into(gpu, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
            8,
            4,
            4,
        );
        assert!((out[0] - want).abs() < 0.03, "HLG {sig} @ 16x: got {:?}, want {want}", out);
    }
    f16_renderer.set_edr_headroom(1.0);
    surface.push_bytes(rgba16f_solid(8, 8, [1.0, 1.0, 1.0, 1.0], hlg_color), id).unwrap();
    let hlg_sdr = pixel_f16(
        &render_into(gpu, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
        8,
        4,
        4,
    );
    assert!(hlg_sdr[0] <= 1.01 && hlg_sdr[0] > 0.98, "HLG 1.0 @ 1x: {hlg_sdr:?}");
}

#[test]
fn p010_and_bt2020_gpu_shader_matches_p010_reference_wgpu() {
    let Some((device, queue)) = super::importer_tests::headless_wgpu_with_16bit_norm() else { return };
    assert_p010_bt2020_shader_parity(&device, &queue);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn p010_and_bt2020_gpu_shader_matches_p010_reference_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_p010_bt2020_shader_parity(&gpu.device, &gpu.queue);
}

fn assert_p010_bt2020_shader_parity(device: &rune_gpu::Device, queue: &rune_gpu::Queue) {
    let mut f16_renderer = SurfaceRenderer::new(device, rune_gpu::TextureFormat::Rgba16Float);
    let surface = NativeSurface::new();
    let mut id = 100u64;

    // 10-bit P010 video & full range + BT.2020 matrix + BT.2020 primaries vs p010_reference within 1/1023 (f16 tol ~0.002).
    let sdr_bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    for (format, codes) in [
        (Format::P010Video, [64u16, 512, 512]),    // video black
        (Format::P010Video, [940, 512, 512]),      // video white
        (Format::P010Video, [294, 387, 960]),      // pure BT.2020 red (extended linear sRGB > 1.65, g < -0.12)
        (Format::P010Video, [658, 189, 100]),      // pure BT.2020 green
        (Format::P010Video, [116, 960, 476]),      // pure BT.2020 blue
        (Format::P010Full, [0, 512, 512]),         // full black
        (Format::P010Full, [1023, 512, 512]),      // full white (65472 / 65535 -> exact 1.0)
        (Format::P010Full, [269, 369, 1023]),      // full BT.2020 red
    ] {
        let frame = p010_solid(8, 8, codes[0], codes[1], codes[2], format, sdr_bt2020);
        surface.push_bytes(frame, id).unwrap();
        id += 1;
        let bytes = render_into_on(
            device,
            queue,
            &mut f16_renderer,
            &[draw(&surface, [0.0, 0.0, 8.0, 8.0])],
            (8, 8),
            rune_gpu::TextureFormat::Rgba16Float,
        );
        let got = pixel_f16(&bytes, 8, 4, 4);
        let want = p010_reference(codes[0] << 6, codes[1] << 6, codes[2] << 6, format, sdr_bt2020);
        for c in 0..3 {
            // f16 ULP near 1.66 is 1/1024 (~0.00098); allow 0.002 to cover half-float quantization.
            assert!(
                (got[c] - want[c]).abs() < 0.002,
                "{format:?} {codes:?} ch {c}: got {got:?}, want {want:?}"
            );
        }
    }

    // 10-bit P010Video + BT.2020 + PQ neutral patches (100, 203, 1000, 4000 cd/m²) at headroom 16.0 and 1.0.
    let pq_bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    f16_renderer.set_edr_headroom(16.0);
    let pq_codes = [100.0f32, 203.0, 1000.0, 4000.0].map(|nits| {
        (64.0 + pq_inv_eotf(nits / PQ_PEAK_NITS) * 876.0).round() as u16
    });
    let mut prev = -1.0f32;
    for (idx, code10) in pq_codes.into_iter().enumerate() {
        let frame = p010_solid(8, 8, code10, 512, 512, Format::P010Video, pq_bt2020);
        surface.push_bytes_with_peak_nits(frame, id, 4000.0).unwrap();
        id += 1;
        let bytes = render_into_on(
            device,
            queue,
            &mut f16_renderer,
            &[draw(&surface, [0.0, 0.0, 8.0, 8.0])],
            (8, 8),
            rune_gpu::TextureFormat::Rgba16Float,
        );
        let got = pixel_f16(&bytes, 8, 4, 4)[0];
        assert!(got > prev && got <= 16.05, "P010 PQ idx={idx} code={code10}: got={got}, prev={prev}");
        prev = got;
        if idx == 0 {
            assert!((got - 0.492).abs() < 0.02, "100 nit P010 PQ: {got}");
        } else if idx == 1 {
            assert!((got - 1.0).abs() < 0.02, "203 nit P010 PQ: {got}");
        } else if idx == 2 {
            assert!((got - 4.93).abs() < 0.06, "1000 nit P010 PQ: {got}");
        }
    }
    // Raw untone-mapped parity against p010_reference when headroom >= PQ peak (50.0 > 49.26).
    f16_renderer.set_edr_headroom(50.0);
    let raw_pq = p010_solid(8, 8, pq_codes[3], 512, 512, Format::P010Video, pq_bt2020);
    surface.push_bytes_with_peak_nits(raw_pq, id, 10_000.0).unwrap();
    let got_raw = pixel_f16(
        &render_into_on(device, queue, &mut f16_renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
        8,
        4,
        4,
    );
    let want_raw = p010_reference(pq_codes[3] << 6, 512 << 6, 512 << 6, Format::P010Video, pq_bt2020);
    assert!((got_raw[0] - want_raw[0]).abs() < 0.05, "raw PQ 4000 nit: got {got_raw:?}, want {want_raw:?}");
}

#[test]
fn tone_map_bt2390_and_decode_handle_inf_and_nan_without_black_inversion() {
    let white_inf = tone_map_bt2390([f32::INFINITY; 3], 1000.0, 1.0);
    for ch in white_inf {
        assert!(ch.is_finite() && (ch - 1.0).abs() < 1e-4, "white_inf={white_inf:?}");
    }

    let white_max = tone_map_bt2390([f32::MAX; 3], 4000.0, 2.0);
    for ch in white_max {
        assert!(ch.is_finite() && (ch - 2.0).abs() < 1e-3, "white_max={white_max:?}");
    }

    let mixed = tone_map_bt2390([f32::INFINITY, 1.0, f32::NAN], 1000.0, 1.0);
    assert!(mixed.iter().all(|c| c.is_finite()), "mixed={mixed:?}");
    assert!((mixed[0] - 1.0).abs() < 1e-4, "mixed={mixed:?}");
    assert!((0.0..1e-4).contains(&mixed[1]), "mixed={mixed:?}");
    assert_eq!(mixed[2], 0.0, "mixed={mixed:?}");

    assert_eq!(tone_map_bt2390([f32::NAN, f32::NEG_INFINITY, -2.0], 1000.0, 1.0), [0.0; 3]);

    for transfer in [
        Transfer::Linear,
        Transfer::Srgb,
        Transfer::Bt709,
        Transfer::Pq,
        Transfer::Hlg,
    ] {
        let decoded = decode_rgb_linear(
            [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            transfer,
            ColorGamut::Bt2020,
        );
        assert!(decoded.iter().all(|c| c.is_finite()), "transfer={transfer:?} decoded={decoded:?}");
        assert_eq!(decoded[0], 0.0, "transfer={transfer:?}");
        assert!(decoded[1] > 0.9, "transfer={transfer:?} decoded={decoded:?}");
        assert_eq!(decoded[2], 0.0, "transfer={transfer:?}");
    }
    assert_eq!(
        decode_rgb_linear([f32::NAN, 4.5, -0.5], Transfer::Linear, ColorGamut::Bt2020),
        [0.0, 4.5, -0.5]
    );
    assert_eq!(
        decode_rgb_linear(
            [f32::INFINITY, f32::NEG_INFINITY, 100_000.0],
            Transfer::Linear,
            ColorGamut::Bt2020,
        ),
        [f32::MAX, 0.0, 100_000.0]
    );
}

#[test]
fn effective_headroom_and_uniform_follow_active_target_and_sanitize() {
    use rune_gpu::TextureFormat as Tf;

    let pq_full = PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS;
    for fmt in [Tf::Bgra8Unorm, Tf::Rgba8Unorm, Tf::Bgra8UnormSrgb, Tf::Rgba8UnormSrgb, Tf::Rgb10a2Unorm] {
        assert_eq!(effective_headroom(fmt, false, 16.0), 1.0, "{fmt:?} linear");
        assert_eq!(effective_headroom(fmt, true, pq_full), 1.0, "{fmt:?} srgb_blend");
    }
    for fmt in [Tf::Rgba16Float, Tf::Rgba32Float] {
        assert_eq!(effective_headroom(fmt, false, 1.0), 1.0, "{fmt:?} 1x");
        assert_eq!(effective_headroom(fmt, false, 16.0), 16.0, "{fmt:?} 16x");
        assert_eq!(effective_headroom(fmt, false, pq_full), pq_full, "{fmt:?} full PQ");
        assert_eq!(effective_headroom(fmt, true, 16.0), 1.0, "{fmt:?} srgb_blend clamps");
    }
    for bad in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -10.0, 0.0, -0.0, 0.5, 0.999] {
        assert_eq!(effective_headroom(Tf::Rgba16Float, false, bad), 1.0, "bad={bad:?}");
    }

    // SDR -> HDR -> SDR transition updates `Uniforms.hdr.y` (`target_edr`) while non-HDR stays 1.0.
    let sdr_u = hdr_uniform(Transfer::Pq, Some(1000.0), effective_headroom(Tf::Bgra8UnormSrgb, false, 16.0));
    let hdr_u = hdr_uniform(Transfer::Pq, Some(1000.0), effective_headroom(Tf::Rgba16Float, false, 16.0));
    let back_u = hdr_uniform(Transfer::Pq, Some(1000.0), effective_headroom(Tf::Bgra8Unorm, true, 16.0));
    assert_eq!(sdr_u[1], 1.0);
    assert_eq!(hdr_u[1], 16.0);
    assert_eq!(back_u[1], 1.0);
    assert_eq!(
        hdr_uniform(Transfer::Linear, None, effective_headroom(Tf::Rgba16Float, false, 16.0)),
        [1.0, 1.0, 0.0, 0.0]
    );
    assert_eq!(
        hdr_uniform(Transfer::Srgb, None, effective_headroom(Tf::Rgba16Float, false, 16.0)),
        [1.0, 1.0, 0.0, 0.0]
    );
}

#[test]
fn surface_renderer_dynamic_target_format_preserves_and_reverts_pq_highlights_wgpu() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut renderer = SurfaceRenderer::new(&gpu.device, rune_gpu::TextureFormat::Rgba8Unorm);
    assert_eq!(renderer.target_format(), rune_gpu::TextureFormat::Rgba8Unorm);

    let surface = NativeSurface::new();
    let pq_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let e_1000 = pq_inv_eotf(1000.0 / PQ_PEAK_NITS);
    surface
        .push_bytes_with_peak_nits(rgba16f_solid(8, 8, [e_1000, e_1000, e_1000, 1.0], pq_color), 1, 1000.0)
        .unwrap();

    // Populate the initial SDR pipeline cache first.
    let sdr_px = pixel(
        &render_into(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm),
        8, 4, 4,
    );
    assert!(sdr_px[0] > 0);

    // Promote the same renderer to linear Rgba16Float with full PQ headroom: 1,000 nits -> ~4.926.
    renderer.set_target_format(rune_gpu::TextureFormat::Rgba16Float);
    renderer.set_srgb_blend(false);
    renderer.set_edr_headroom(PQ_PEAK_NITS / SDR_REFERENCE_WHITE_NITS);
    assert_eq!(renderer.target_format(), rune_gpu::TextureFormat::Rgba16Float);
    let hdr_px = pixel_f16(
        &render_into(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba16Float),
        8, 4, 4,
    );
    assert!((hdr_px[0] - (1000.0 / SDR_REFERENCE_WHITE_NITS)).abs() < 0.1, "hdr_px={hdr_px:?}");

    // Demote back to SDR and verify non-finite headroom clamps to 1.0.
    renderer.set_target_format(rune_gpu::TextureFormat::Rgba8Unorm);
    renderer.set_srgb_blend(true);
    renderer.set_edr_headroom(f32::NAN);
    assert_eq!(renderer.target_format(), rune_gpu::TextureFormat::Rgba8Unorm);
    assert_eq!(renderer.edr_headroom(), 1.0);
    let back_px = pixel(
        &render_into(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8), rune_gpu::TextureFormat::Rgba8Unorm),
        8, 4, 4,
    );
    assert_eq!(back_px, sdr_px);
}
