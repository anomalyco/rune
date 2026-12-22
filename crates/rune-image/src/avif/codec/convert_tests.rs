use super::*;

pub(in super::super) fn convert_mono_u8_into(
    y: &[u8],
    w: usize,
    h: usize,
    range: Range,
    hdr: bool,
    out: &mut Vec<u8>,
) -> Result<(), ImageError> {
    if hdr {
        let tf = ColorTransform::new(crate::ColorGamut::Srgb, super::super::super::color::TransferKind::Linear);
        convert_mono_hdr(Plane::new(y, w), w, h, 8, range, tf, None, out)
    } else {
        convert_mono(Plane::new(y, w), w, h, 8, range, out)
    }
}

pub(in super::super) fn convert_color_u8_into(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    dims: (usize, usize),
    chroma: Chroma,
    mode: u8,
    out: &mut Vec<u8>,
) -> Result<(), ImageError> {
    let (w, h) = dims;
    let (cw, _) = chroma_dims(w, h, chroma);
    let planes = YuvPlanes { y: Plane::new(y, w), u: Plane::new(u, cw), v: Plane::new(v, cw) };
    match mode {
        0 => convert_color(planes, w, h, 8, chroma, ColorMatrix::Identity, Range::Full, out),
        1 => convert_color(planes, w, h, 8, chroma, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, out),
        2 => convert_color(planes, w, h, 8, chroma, ColorMatrix::YCgCo, Range::Full, out),
        _ => {
            let tf = ColorTransform::new(crate::ColorGamut::Srgb, super::super::super::color::TransferKind::Linear);
            convert_color_hdr(planes, w, h, 8, chroma, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, tf, None, out)
        }
    }
}

fn run_packed(
    y: &[u16],
    u: &[u16],
    v: &[u16],
    w: usize,
    h: usize,
    bpc: u32,
    chroma: Chroma,
    matrix: ColorMatrix,
    range: Range,
) -> Vec<u8> {
    let (cw, _) = chroma_dims(w, h, chroma);
    let mut out = Vec::with_capacity(w * h * 4);
    if bpc == 8 {
        let y8: Vec<u8> = y.iter().map(|&s| s as u8).collect();
        let u8p: Vec<u8> = u.iter().map(|&s| s as u8).collect();
        let v8p: Vec<u8> = v.iter().map(|&s| s as u8).collect();
        let planes = YuvPlanes { y: Plane::new(&y8, w), u: Plane::new(&u8p, cw), v: Plane::new(&v8p, cw) };
        convert_color(planes, w, h, 8, chroma, matrix, range, &mut out).unwrap();
    } else {
        let planes = YuvPlanes { y: Plane::new(y, w), u: Plane::new(u, cw), v: Plane::new(v, cw) };
        convert_color(planes, w, h, bpc, chroma, matrix, range, &mut out).unwrap();
    }
    out
}

fn encode_ycbcr(rgb: [f64; 3], matrix: StandardMatrix, bpc: u32, range: Range) -> [u16; 3] {
    let (kr, kb) = matrix.kr_kb();
    let kg = 1.0 - kr - kb;
    let [r, g, b] = rgb;
    let y = kr * r + kg * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    let p = RangeParams::new(bpc, range);
    let max = f64::from((1u32 << bpc) - 1);
    let q = |v: f64| v.round().clamp(0.0, max) as u16;
    [
        q(f64::from(p.y_bias) + y * f64::from(p.y_span)),
        q(f64::from(p.c_bias) + cb * f64::from(p.c_span)),
        q(f64::from(p.c_bias) + cr * f64::from(p.c_span)),
    ]
}

fn encode_ycgco(rgb: [f64; 3], bpc: u32, range: Range) -> [u16; 3] {
    let p = RangeParams::new(bpc, range);
    let [r, g, b] = rgb.map(|c| c * f64::from(p.y_span));
    let max = f64::from((1u32 << bpc) - 1);
    let q = |v: f64| v.round().clamp(0.0, max) as u16;
    [
        q(f64::from(p.y_bias) + 0.25 * r + 0.5 * g + 0.25 * b),
        q(f64::from(p.c_bias) - 0.25 * r + 0.5 * g - 0.25 * b),
        q(f64::from(p.c_bias) + 0.5 * r - 0.5 * b),
    ]
}

#[test]
fn standard_matrices_roundtrip_primaries_across_depths_and_ranges() {
    let matrices = [
        StandardMatrix::Bt601,
        StandardMatrix::Bt709,
        StandardMatrix::Bt2020,
        StandardMatrix::Fcc,
        StandardMatrix::Smpte240,
        StandardMatrix::Bt470_6,
    ];
    let colors: [(&str, [f64; 3], [u8; 3], bool); 9] = [
        ("black", [0.0, 0.0, 0.0], [0, 0, 0], true),
        ("white", [1.0, 1.0, 1.0], [255, 255, 255], true),
        ("red", [1.0, 0.0, 0.0], [255, 0, 0], false),
        ("green", [0.0, 1.0, 0.0], [0, 255, 0], false),
        ("blue", [0.0, 0.0, 1.0], [0, 0, 255], false),
        ("cyan", [0.0, 1.0, 1.0], [0, 255, 255], false),
        ("magenta", [1.0, 0.0, 1.0], [255, 0, 255], false),
        ("yellow", [1.0, 1.0, 0.0], [255, 255, 0], false),
        ("midgray", [0.5, 0.5, 0.5], [128, 128, 128], false),
    ];
    let samplings = [(Chroma::Cs444, "444"), (Chroma::Cs422, "422"), (Chroma::Cs420, "420")];
    for matrix in matrices {
        for range in [Range::Limited, Range::Full] {
            for bpc in [8u32, 10, 12, 16] {
                for (chroma, cname) in samplings {
                    let (cw, ch) = chroma_dims(3, 3, chroma);
                    for (label, rgb, exp, exact) in colors {
                        let [y, u, v] = encode_ycbcr(rgb, matrix, bpc, range);
                        let (up, vp) = (vec![u; cw * ch], vec![v; cw * ch]);
                        let out = run_packed(&[y; 9], &up, &vp, 3, 3, bpc, chroma, ColorMatrix::Standard(matrix), range);
                        let tol = u8::from(!exact);
                        for px in out.as_chunks::<4>().0 {
                            assert_eq!(px[3], 255);
                            for c in 0..3 {
                                assert!(
                                    px[c].abs_diff(exp[c]) <= tol,
                                    "{matrix:?} {range:?} {bpc}b {cname} {label}: got {px:?}, want {exp:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn matrices_produce_distinct_outputs_for_same_chroma() {
    let greens = [StandardMatrix::Bt601, StandardMatrix::Bt709, StandardMatrix::Bt2020].map(|m| {
        run_packed(&[128], &[40], &[220], 1, 1, 8, Chroma::Cs444, ColorMatrix::Standard(m), Range::Full)[1]
    });
    assert_eq!(greens, [93, 101, 90]);
}

#[test]
fn identity_gbr_and_ycgco_across_depths_and_ranges() {
    for bpc in [8u32, 10, 12, 16] {
        for range in [Range::Limited, Range::Full] {
            let p = RangeParams::new(bpc, range);
            let (lo, hi) = (p.y_bias as u16, (p.y_bias + p.y_span) as u16);
            let g = [lo, hi, lo, hi, lo];
            let b = [lo, hi, lo, lo, hi];
            let r = [lo, hi, hi, lo, lo];
            let out = run_packed(&g, &b, &r, 5, 1, bpc, Chroma::Cs444, ColorMatrix::Identity, range);
            assert_eq!(
                out,
                [0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255],
                "GBR {bpc}b {range:?}"
            );
            let primaries = [
                ([0.0, 0.0, 0.0], [0u8, 0, 0]),
                ([1.0, 1.0, 1.0], [255, 255, 255]),
                ([1.0, 0.0, 0.0], [255, 0, 0]),
                ([0.0, 1.0, 0.0], [0, 255, 0]),
                ([0.0, 0.0, 1.0], [0, 0, 255]),
            ];
            for (rgb, exp) in primaries {
                let [y, u, v] = encode_ycgco(rgb, bpc, range);
                let got = run_packed(&[y], &[u], &[v], 1, 1, bpc, Chroma::Cs444, ColorMatrix::YCgCo, range);
                assert_eq!(got[3], 255);
                for c in 0..3 {
                    assert!(got[c].abs_diff(exp[c]) <= 1, "YCgCo {bpc}b {range:?}: got {got:?}, want {exp:?}");
                }
            }
        }
    }
}

#[test]
fn monochrome_400_limited_full_and_clamping() {
    let mut out8 = Vec::with_capacity(20);
    let y8 = [0u8, 16, 126, 235, 255];
    convert_mono(Plane::new(&y8, 5), 5, 1, 8, Range::Limited, &mut out8).unwrap();
    assert_eq!(out8, [0, 0, 0, 255, 0, 0, 0, 255, 128, 128, 128, 255, 255, 255, 255, 255, 255, 255, 255, 255]);
    convert_mono(Plane::new(&y8, 5), 5, 1, 8, Range::Full, &mut out8).unwrap();
    assert_eq!([out8[0], out8[4], out8[16]], [0, 16, 255]);

    for (bpc, mid_full, lo_lim, hi_lim) in
        [(10u32, 512u16, 64u16, 940u16), (12, 2048, 256, 3760), (16, 32768, 4096, 60160)]
    {
        let mut out = Vec::with_capacity(12);
        convert_mono(Plane::new(&[0u16, mid_full, u16::MAX], 3), 3, 1, bpc, Range::Full, &mut out).unwrap();
        assert_eq!([out[0], out[4], out[8]], [0, 128, 255]);
        convert_mono(Plane::new(&[0u16, lo_lim, hi_lim], 3), 3, 1, bpc, Range::Limited, &mut out).unwrap();
        assert_eq!([out[0], out[4], out[8]], [0, 0, 255]);
    }
}

#[test]
fn odd_dimensions_subsampling_and_padded_strides() {
    fn px(buf: &[u8], x: usize, y: usize) -> &[u8] { &buf[(y * 3 + x) * 4..(y * 3 + x + 1) * 4] }
    let m = ColorMatrix::Standard(StandardMatrix::Bt709);
    let y_packed = [128u16; 9];
    let packed_out = run_packed(&y_packed, &[40, 220, 200, 60], &[220, 40, 200, 60], 3, 3, 8, Chroma::Cs420, m, Range::Full);
    // Stride 5 with poison padding (0x55) and a tight last row (2 * 5 + 3 = 13).
    let y_padded = [128u8, 128, 128, 0x55, 0x55, 128, 128, 128, 0x55, 0x55, 128, 128, 128];
    let u_padded = [40u8, 220, 0x55, 200, 60];
    let v_padded = [220u8, 40, 0x55, 200, 60];
    let mut padded_out = Vec::with_capacity(36);
    let planes = YuvPlanes { y: Plane::new(&y_padded, 5), u: Plane::new(&u_padded, 3), v: Plane::new(&v_padded, 3) };
    convert_color(planes, 3, 3, 8, Chroma::Cs420, m, Range::Full, &mut padded_out).unwrap();
    assert_eq!(packed_out.as_slice(), padded_out.as_slice());

    assert_eq!(px(&packed_out, 0, 0), px(&packed_out, 1, 0));
    assert_eq!(px(&packed_out, 0, 0), px(&packed_out, 0, 1));
    assert_ne!(px(&packed_out, 0, 0), px(&packed_out, 2, 0));
    assert_ne!(px(&packed_out, 0, 0), px(&packed_out, 0, 2));
    assert_eq!(px(&packed_out, 0, 2), px(&packed_out, 1, 2));
    assert_ne!(px(&packed_out, 0, 2), px(&packed_out, 2, 2));

    let out422 = run_packed(&y_packed, &[40, 220, 200, 60, 100, 180], &[220, 40, 200, 60, 180, 100], 3, 3, 8, Chroma::Cs422, m, Range::Full);
    assert_eq!(px(&out422, 0, 0), px(&out422, 1, 0));
    assert_ne!(px(&out422, 0, 0), px(&out422, 0, 1));
    assert_eq!(px(&out422, 0, 1), px(&out422, 1, 1));
    assert_ne!(px(&out422, 0, 1), px(&out422, 2, 1));
}

#[test]
fn rejects_invalid_planes_dimensions_and_matrices() {
    let mut out = Vec::with_capacity(16);
    let buf4 = [128u8; 4];
    let ok = Plane::new(&buf4, 2);
    let ok3 = YuvPlanes { y: ok, u: ok, v: ok };
    let bt601 = ColorMatrix::Standard(StandardMatrix::Bt601);
    assert!(convert_mono(ok, 0, 1, 8, Range::Full, &mut out).is_err());
    assert!(convert_mono(ok, 1, 0, 8, Range::Full, &mut out).is_err());
    assert!(convert_mono(Plane::new(&[0u8; 4], 1), 2, 2, 8, Range::Full, &mut out).is_err());
    assert!(convert_mono(Plane::new(&[0u8; 4], usize::MAX), 2, 2, 8, Range::Full, &mut out).is_err());
    let short_u = YuvPlanes { y: ok, u: Plane::new(&[128u8; 1], 2), v: ok };
    assert!(convert_color(short_u, 2, 2, 8, Chroma::Cs444, bt601, Range::Full, &mut out).is_err());
    assert!(convert_mono(ok, 2, 2, 8, Range::Full, &mut Vec::with_capacity(15)).is_err());
    assert!(convert_mono(ok, 2, 2, 9, Range::Full, &mut out).is_err());
    assert!(convert_mono(ok, 2, 2, 10, Range::Full, &mut out).is_err());
    assert!(convert_color(ok3, 2, 2, 8, Chroma::Cs420, ColorMatrix::Identity, Range::Full, &mut out).is_err());
    assert!(convert_color(ok3, 2, 2, 8, Chroma::Mono, bt601, Range::Full, &mut out).is_err());
    for (kr, kb) in [(0.5, 0.5), (f64::NAN, 0.1), (f64::INFINITY, 0.0)] {
        assert!(YcbcrTransform::new(StandardMatrix::Custom(kr, kb), 8, Range::Full).is_err());
    }
    // Reject unsupported BT.2020 constant-luminance (10); BT.2020 NCL (9) succeeds.
    assert!(matrix_from_cicp(10).is_err());
    assert!(matrix_from_cicp(9).is_ok());
}

#[test]
fn alpha_plane_writes_straight_and_unpremultiplied() {
    let mut pixels = [64u8, 0, 128, 99, 200, 100, 50, 99];
    write_alpha_plane(Plane::new(&[128u8, 0], 2), 2, 1, 8, Range::Full, &mut pixels, false).unwrap();
    assert_eq!(pixels, [64, 0, 128, 128, 200, 100, 50, 0]);
    write_alpha_plane(Plane::new(&[128u8, 0], 2), 2, 1, 8, Range::Full, &mut pixels, true).unwrap();
    assert_eq!(pixels, [128, 0, 255, 128, 0, 0, 0, 0]);

    let mut p10 = [0u8; 12];
    write_alpha_plane(Plane::new(&[64u16, 502, 940], 3), 3, 1, 10, Range::Limited, &mut p10, false).unwrap();
    assert_eq!([p10[3], p10[7], p10[11]], [0, 128, 255]);
}

#[test]
fn hdr_10_and_12_bit_conversion_tonemaps_before_8_bit_quantization() {
    use super::super::super::color::TransferKind;
    use crate::ColorGamut;

    let pq = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Pq);
    let hlg = ColorTransform::new(ColorGamut::Bt2020, TransferKind::Hlg);

    // 10-bit full-range PQ: 393 and 395 both quantize to 8-bit 98, yet remain distinct when
    // converted directly from u16 planes before 8-bit quantization.
    let y_pair = [393u16, 395u16];
    let mut mono_out = Vec::with_capacity(8);
    convert_mono_hdr(Plane::new(&y_pair, 2), 2, 1, 10, Range::Full, pq, None, &mut mono_out).unwrap();
    assert!(mono_out[4] > mono_out[0], "got {mono_out:?}");

    // 10-bit and 12-bit limited-range BT.2020 PQ/HLG neutral ramps stay monotonic and map
    // black -> 0, peak -> 255, and PQ diffuse white brighter than naive 8-bit quantization.
    for (bpc, lo, hi, mid) in [(10u32, 64u16, 940u16, 573u16), (12, 256, 3760, 2292)] {
        let chroma_mid = 1u16 << (bpc - 1);
        let y = [0u16, lo, mid, hi];
        let uv = [chroma_mid; 4];
        let planes = YuvPlanes { y: Plane::new(&y, 4), u: Plane::new(&uv, 4), v: Plane::new(&uv, 4) };
        for tf in [pq, hlg] {
            let mut out = Vec::with_capacity(16);
            convert_color_hdr(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, tf, None, &mut out).unwrap();
            assert_eq!([out[0], out[4], out[12]], [0, 0, 255]);
            assert!(out[8] > out[4] && out[8] < out[12], "{bpc}b {tf:?}: {out:?}");
        }
        let mut pq_out = Vec::with_capacity(16);
        let mut raw_out = Vec::with_capacity(16);
        convert_color_hdr(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, pq, None, &mut pq_out).unwrap();
        convert_color(planes, 4, 1, bpc, Chroma::Cs444, ColorMatrix::Standard(StandardMatrix::Bt2020), Range::Limited, &mut raw_out).unwrap();
        assert!(pq_out[8] > raw_out[8] + 50, "{bpc}b pq={} raw={}", pq_out[8], raw_out[8]);
    }

    // Reject invalid custom matrix in HDR float path as well.
    assert!(YcbcrFloat::new(StandardMatrix::Custom(0.5, 0.5), 10, Range::Full).is_err());
}

#[test]
fn premultiplied_hdr_unpremultiplies_before_transfer_and_tonemap() {
    use super::super::super::color::TransferKind;
    use crate::ColorGamut;

    let linear = ColorTransform::new(ColorGamut::Srgb, TransferKind::Linear);
    let pq = ColorTransform::new(ColorGamut::Srgb, TransferKind::Pq);
    let hlg = ColorTransform::new(ColorGamut::Srgb, TransferKind::Hlg);

    // Linear premultiplied 0.25 at alpha 0.5 -> straight 0.5 -> sRGB ~188 (not 255).
    // Also cover alpha == 0 (zeroed) and rgb > alpha (clamped to 1.0 -> 255).
    let y8 = [64u8, 200, 200];
    let a8 = [128u8, 0, 64];
    let premul8 = PremulAlpha::new(AlphaSamples::U8(Plane::new(&a8, 3)), 8, Range::Full).unwrap();
    let mut out8 = Vec::with_capacity(12);
    convert_mono_hdr(Plane::new(&y8, 3), 3, 1, 8, Range::Full, linear, Some(premul8), &mut out8).unwrap();
    assert_eq!(out8, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 64]);

    // 10-bit Identity GBR and YCbCr color paths (odd width 3 exercises pair + tail).
    let c10 = [256u16, 256, 800];
    let a10 = [512u16, 0, 200];
    let premul10 = PremulAlpha::new(AlphaSamples::U16(Plane::new(&a10, 3)), 10, Range::Full).unwrap();
    let gbr = YuvPlanes { y: Plane::new(&c10, 3), u: Plane::new(&c10, 3), v: Plane::new(&c10, 3) };
    let mut out10 = Vec::with_capacity(12);
    convert_color_hdr(gbr, 3, 1, 10, Chroma::Cs444, ColorMatrix::Identity, Range::Full, linear, Some(premul10), &mut out10).unwrap();
    assert_eq!(out10, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 50]);

    let uv10 = [512u16, 512];
    let yuv = YuvPlanes { y: Plane::new(&c10, 3), u: Plane::new(&uv10, 2), v: Plane::new(&uv10, 2) };
    let mut yuv_out = Vec::with_capacity(12);
    convert_color_hdr(yuv, 3, 1, 10, Chroma::Cs420, ColorMatrix::Standard(StandardMatrix::Bt709), Range::Full, linear, Some(premul10), &mut yuv_out).unwrap();
    assert_eq!(yuv_out, [188, 188, 188, 128, 0, 0, 0, 0, 255, 255, 255, 50]);

    // PQ and HLG 10-bit 256 at alpha 512 unpremultiply to straight 0.5 before EOTF/OETF.
    for tf in [pq, hlg] {
        let mut out = Vec::with_capacity(12);
        convert_mono_hdr(Plane::new(&c10, 3), 3, 1, 10, Range::Full, tf, Some(premul10), &mut out).unwrap();
        let want = tf.map_mono_to_srgb_u8(0.5);
        assert_eq!(&out[0..4], &[want, want, want, 128], "{tf:?}");
        assert_eq!(&out[4..8], &[0, 0, 0, 0], "{tf:?}");
        assert_eq!(&out[8..12], &[255, 255, 255, 50], "{tf:?}");
    }

    // Undersized alpha plane is rejected cleanly.
    let short_a = PremulAlpha::new(AlphaSamples::U8(Plane::new(&[128u8], 1)), 8, Range::Full).unwrap();
    assert!(convert_mono_hdr(Plane::new(&y8, 3), 3, 1, 8, Range::Full, linear, Some(short_a), &mut out8).is_err());
}

const REF_FIXED_SHIFT: u32 = 20;

fn ref_scale_clamped_to_u8(val: i32, span: i32) -> u8 {
    let clamped = val.clamp(0, span) as u32;
    let span_u = span as u32;
    ((clamped * 255 + span_u / 2) / span_u) as u8
}

struct RefYcbcr {
    y_bias: i64,
    c_bias: i64,
    y_coef: i64,
    cr_r: i64,
    cb_b: i64,
    cr_g: i64,
    cb_g: i64,
    shift: u32,
    round: i64,
}

impl RefYcbcr {
    fn new(matrix: StandardMatrix, bpc: u32, range: Range) -> Self {
        let (kr, kb) = matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let p = RangeParams::new(bpc, range);
        let shift = REF_FIXED_SHIFT + (bpc - 8);
        let scale = f64::from(1u32 << shift);
        let y_scale = 255.0 / f64::from(p.y_span) * scale;
        let c_scale = 255.0 / f64::from(p.c_span) * scale;
        Self {
            y_bias: i64::from(p.y_bias),
            c_bias: i64::from(p.c_bias),
            y_coef: y_scale.round() as i64,
            cr_r: (2.0 * (1.0 - kr) * c_scale).round() as i64,
            cb_b: (2.0 * (1.0 - kb) * c_scale).round() as i64,
            cr_g: (2.0 * (1.0 - kr) * kr / kg * c_scale).round() as i64,
            cb_g: (2.0 * (1.0 - kb) * kb / kg * c_scale).round() as i64,
            shift,
            round: 1i64 << (shift - 1),
        }
    }

    fn pixel(&self, y: i32, u: i32, v: i32) -> [u8; 4] {
        let ys = (i64::from(y) - self.y_bias) * self.y_coef;
        let cb = i64::from(u) - self.c_bias;
        let cr = i64::from(v) - self.c_bias;
        let r = ((ys + self.cr_r * cr + self.round) >> self.shift).clamp(0, 255) as u8;
        let g = ((ys - self.cr_g * cr - self.cb_g * cb + self.round) >> self.shift).clamp(0, 255) as u8;
        let b = ((ys + self.cb_b * cb + self.round) >> self.shift).clamp(0, 255) as u8;
        [r, g, b, 255]
    }
}

fn ref_ycgco_pixel(y: i32, u: i32, v: i32, p: RangeParams) -> [u8; 4] {
    let (yv, cg, co) = (y - p.y_bias, u - p.c_bias, v - p.c_bias);
    let t = yv - cg;
    [
        ref_scale_clamped_to_u8(t + co, p.y_span),
        ref_scale_clamped_to_u8(yv + cg, p.y_span),
        ref_scale_clamped_to_u8(t - co, p.y_span),
        255,
    ]
}

fn fill_strided(w: usize, h: usize, stride: usize, bpc: u32, seed: &mut u64, tight_tail: bool) -> Vec<u16> {
    let len = if tight_tail { (h - 1) * stride + w } else { h * stride };
    let mut buf = vec![0x5A5Au16; len];
    let max = (1u32 << bpc) - 1;
    for row in 0..h {
        for x in 0..w {
            *seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let pick = (*seed >> 33) as u32;
            let val = match pick & 31 {
                0 => 0,
                1 => max,
                2 => 1u32 << (bpc - 1),
                3 if bpc == 10 || bpc == 12 => u32::from(u16::MAX),
                _ => pick & max,
            };
            buf[row * stride + x] = val as u16;
        }
    }
    buf
}

fn call_mono_strided(y: &[u16], stride: usize, w: usize, h: usize, bpc: u32, range: Range, out: &mut Vec<u8>) {
    if bpc == 8 {
        let y8: Vec<u8> = y.iter().map(|&s| s as u8).collect();
        convert_mono(Plane::new(&y8, stride), w, h, 8, range, out).unwrap();
    } else {
        convert_mono(Plane::new(y, stride), w, h, bpc, range, out).unwrap();
    }
}

fn call_color_strided(
    y: &[u16],
    u: &[u16],
    v: &[u16],
    layout: (usize, usize, usize, usize),
    bpc: u32,
    cfg: (Chroma, ColorMatrix, Range),
    out: &mut Vec<u8>,
) {
    let (w, h, ys, cs) = layout;
    let (chroma, matrix, range) = cfg;
    if bpc == 8 {
        let y8: Vec<u8> = y.iter().map(|&s| s as u8).collect();
        let u8p: Vec<u8> = u.iter().map(|&s| s as u8).collect();
        let v8p: Vec<u8> = v.iter().map(|&s| s as u8).collect();
        let planes = YuvPlanes { y: Plane::new(&y8, ys), u: Plane::new(&u8p, cs), v: Plane::new(&v8p, cs) };
        convert_color(planes, w, h, 8, chroma, matrix, range, out).unwrap();
    } else {
        let planes = YuvPlanes { y: Plane::new(y, ys), u: Plane::new(u, cs), v: Plane::new(v, cs) };
        convert_color(planes, w, h, bpc, chroma, matrix, range, out).unwrap();
    }
}

#[test]
fn range_params_q41_matches_exact_division_exhaustively() {
    let mut clamped_count = 0usize;
    let mut raw_count = 0usize;
    for bpc in [8u32, 10, 12, 16] {
        for range in [Range::Limited, Range::Full] {
            let p = RangeParams::new(bpc, range);
            assert_eq!(p.scale_y(i32::MIN), 0);
            assert_eq!(p.scale_y(-1), 0);
            assert_eq!(p.scale_y(p.y_span + 1), 255);
            assert_eq!(p.scale_y(i32::MAX), 255);
            for clamped in 0..=p.y_span {
                let want = ref_scale_clamped_to_u8(clamped, p.y_span);
                assert_eq!(p.scale_y(clamped), want, "{bpc}b {range:?} clamped={clamped}");
                clamped_count += 1;
            }
            for sample in 0u32..(1u32 << bpc) {
                let raw = sample as i32 - p.y_bias;
                let want = ref_scale_clamped_to_u8(raw, p.y_span);
                assert_eq!(p.scale_y(raw), want, "{bpc}b {range:?} sample={sample}");
                raw_count += 1;
            }
        }
    }
    assert_eq!(clamped_count, 131_579);
    assert_eq!(raw_count, 141_824);
}

#[test]
fn alpha_scaling_uses_own_range_params_across_depths() {
    let mut seed = 0xA1F4_2026_1222u64;
    let (w, h, stride) = (17usize, 3usize, 21usize);
    for bpc in [8u32, 10, 12, 16] {
        for range in [Range::Full, Range::Limited] {
            let p = RangeParams::new(bpc, range);
            let plane = fill_strided(w, h, stride, bpc, &mut seed, true);
            let mut pixels = vec![0x33u8; w * h * 4];
            if bpc == 8 {
                let p8: Vec<u8> = plane.iter().map(|&s| s as u8).collect();
                write_alpha_plane(Plane::new(&p8, stride), w, h, 8, range, &mut pixels, false).unwrap();
                let premul = PremulAlpha::new(AlphaSamples::U8(Plane::new(&p8, stride)), 8, range).unwrap();
                for row in 0..h {
                    let a_row = premul.row(row, w);
                    for x in 0..w {
                        let raw = i32::from(p8[row * stride + x]) - p.y_bias;
                        let want = ref_scale_clamped_to_u8(raw, p.y_span);
                        let (af, au8) = premul.sample_at(a_row, x);
                        assert!((0.0..=1.0).contains(&af));
                        assert_eq!(au8, want);
                    }
                }
            } else {
                write_alpha_plane(Plane::new(&plane, stride), w, h, bpc, range, &mut pixels, false).unwrap();
                let premul = PremulAlpha::new(AlphaSamples::U16(Plane::new(&plane, stride)), bpc, range).unwrap();
                for row in 0..h {
                    let a_row = premul.row(row, w);
                    for x in 0..w {
                        let raw = i32::from(plane[row * stride + x]) - p.y_bias;
                        let want = ref_scale_clamped_to_u8(raw, p.y_span);
                        let (af, au8) = premul.sample_at(a_row, x);
                        assert!((0.0..=1.0).contains(&af));
                        assert_eq!(au8, want);
                    }
                }
            }
            for row in 0..h {
                for x in 0..w {
                    let want = ref_scale_clamped_to_u8(i32::from(plane[row * stride + x]) - p.y_bias, p.y_span);
                    let base = (row * w + x) * 4;
                    assert_eq!(&pixels[base..base + 4], &[0x33, 0x33, 0x33, want]);
                }
            }
        }
    }
}

#[test]
fn sdr_paths_match_scalar_reference_across_dims_strides_and_depths() {
    let dims = [(1usize, 1usize), (1, 2), (2, 1), (3, 3), (17, 15), (64, 64)];
    let matrices = [
        StandardMatrix::Bt601,
        StandardMatrix::Bt709,
        StandardMatrix::Bt2020,
        StandardMatrix::Fcc,
        StandardMatrix::Smpte240,
        StandardMatrix::Bt470_6,
    ];
    let samplings = [(Chroma::Cs420, "420"), (Chroma::Cs422, "422"), (Chroma::Cs444, "444")];
    let mut seed = 0x5EED_F00D_CAFE_BABEu64;

    for (di, &(w, h)) in dims.iter().enumerate() {
        let total = w * h * 4;
        for (bi, &bpc) in [8u32, 10, 12, 16].iter().enumerate() {
            for (ri, &range) in [Range::Limited, Range::Full].iter().enumerate() {
                let p = RangeParams::new(bpc, range);
                for (pi, &pad) in [0usize, 5].iter().enumerate() {
                    let tight = pad != 0;
                    let ys = w + pad;
                    let y = fill_strided(w, h, ys, bpc, &mut seed, tight);
                    let mut out = if pad == 0 { Vec::with_capacity(total) } else { vec![0xA5u8; total] };
                    let cap = out.capacity();

                    call_mono_strided(&y, ys, w, h, bpc, range, &mut out);
                    assert_eq!((out.len(), out.capacity()), (total, cap));
                    for row in 0..h {
                        for x in 0..w {
                            let g = ref_scale_clamped_to_u8(i32::from(y[row * ys + x]) - p.y_bias, p.y_span);
                            assert_eq!(&out[(row * w + x) * 4..(row * w + x + 1) * 4], &[g, g, g, 255]);
                        }
                    }

                    let b = fill_strided(w, h, ys, bpc, &mut seed, tight);
                    let r = fill_strided(w, h, ys, bpc, &mut seed, tight);
                    out.fill(0x5A);
                    call_color_strided(&y, &b, &r, (w, h, ys, ys), bpc, (Chroma::Cs444, ColorMatrix::Identity, range), &mut out);
                    assert_eq!((out.len(), out.capacity()), (total, cap));
                    for row in 0..h {
                        for x in 0..w {
                            let idx = row * ys + x;
                            let want = [
                                ref_scale_clamped_to_u8(i32::from(r[idx]) - p.y_bias, p.y_span),
                                ref_scale_clamped_to_u8(i32::from(y[idx]) - p.y_bias, p.y_span),
                                ref_scale_clamped_to_u8(i32::from(b[idx]) - p.y_bias, p.y_span),
                                255,
                            ];
                            assert_eq!(&out[(row * w + x) * 4..(row * w + x + 1) * 4], &want);
                        }
                    }

                    let std_m = matrices[(di + bi + ri + pi) % matrices.len()];
                    let ref_m = RefYcbcr::new(std_m, bpc, range);
                    for (chroma, cname) in samplings {
                        let (cw, ch) = chroma_dims(w, h, chroma);
                        let cs = cw + pad;
                        let u = fill_strided(cw, ch, cs, bpc, &mut seed, tight);
                        let v = fill_strided(cw, ch, cs, bpc, &mut seed, tight);
                        let (sx, sy) = match chroma {
                            Chroma::Cs420 => (1usize, 1usize),
                            Chroma::Cs422 => (1, 0),
                            Chroma::Cs444 | Chroma::Mono => (0, 0),
                        };

                        out.fill(0x5A);
                        call_color_strided(&y, &u, &v, (w, h, ys, cs), bpc, (chroma, ColorMatrix::Standard(std_m), range), &mut out);
                        assert_eq!((out.len(), out.capacity()), (total, cap));
                        for row in 0..h {
                            for x in 0..w {
                                let ci = (row >> sy) * cs + (x >> sx);
                                let want = ref_m.pixel(i32::from(y[row * ys + x]), i32::from(u[ci]), i32::from(v[ci]));
                                assert_eq!(
                                    &out[(row * w + x) * 4..(row * w + x + 1) * 4],
                                    &want,
                                    "{std_m:?} {cname} {w}x{h} {bpc}b {range:?} pad={pad} ({x},{row})"
                                );
                            }
                        }

                        out.fill(0x5A);
                        call_color_strided(&y, &u, &v, (w, h, ys, cs), bpc, (chroma, ColorMatrix::YCgCo, range), &mut out);
                        assert_eq!((out.len(), out.capacity()), (total, cap));
                        for row in 0..h {
                            for x in 0..w {
                                let ci = (row >> sy) * cs + (x >> sx);
                                let want = ref_ycgco_pixel(i32::from(y[row * ys + x]), i32::from(u[ci]), i32::from(v[ci]), p);
                                assert_eq!(&out[(row * w + x) * 4..(row * w + x + 1) * 4], &want);
                            }
                        }
                    }
                }
            }
        }
    }

    // Shrinking an oversized reused buffer keeps capacity and invalid matrix leaves output intact.
    let mut big = vec![0xA5u8; 3 * 3 * 4 + 32];
    let big_cap = big.capacity();
    convert_mono(Plane::new(&[128u8; 9], 3), 3, 3, 8, Range::Full, &mut big).unwrap();
    assert_eq!((big.len(), big.capacity()), (36, big_cap));
    assert!(big.as_chunks::<4>().0.iter().all(|&px| px == [128, 128, 128, 255]));
    let bad = YuvPlanes { y: Plane::new(&[1u8; 4], 2), u: Plane::new(&[1u8], 1), v: Plane::new(&[1u8], 1) };
    let mut keep = vec![7u8; 16];
    assert!(convert_color(bad, 2, 2, 8, Chroma::Cs420, ColorMatrix::Standard(StandardMatrix::Custom(0.5, 0.5)), Range::Full, &mut keep).is_err());
    assert_eq!(keep, vec![7u8; 16]);
}
