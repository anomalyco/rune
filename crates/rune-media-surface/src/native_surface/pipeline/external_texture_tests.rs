#![forbid(unsafe_code)]

use super::super::*;
use super::external_texture::format_matches_target_color_space;

const ALL_ORIENTS: [Orient; 8] = [
    Orient::UP,
    Orient::ROTATE_90_CW,
    Orient::ROTATE_180,
    Orient::ROTATE_270_CW,
    Orient::FLIP_H,
    Orient::FLIP_V,
    Orient::TRANSPOSE,
    Orient::TRANSVERSE,
];

const IDENTITY_YUV: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

const IDENTITY_GAMUT: [f32; 9] = [
    1.0, 0.0, 0.0,
    0.0, 1.0, 0.0,
    0.0, 0.0, 1.0,
];

const IDENTITY_AFFINE: [f32; 6] = [
    1.0, 0.0,
    0.0, 1.0,
    0.0, 0.0,
];

/// Evaluates Naga's exact multi-plane external-texture color conversion formula from
/// `vendor/naga/src/back/msl/writer.rs`.
fn eval_naga_color(desc: &rune_gpu::ExternalTextureDescriptor<'_>, y: f32, u: f32, v: f32) -> [f32; 3] {
    let m = desc.yuv_conversion_matrix;
    let src_gamma = [
        m[0] * y + m[4] * u + m[8] * v + m[12],
        m[1] * y + m[5] * u + m[9] * v + m[13],
        m[2] * y + m[6] * u + m[10] * v + m[14],
    ];
    let stf = desc.src_transfer_function;
    let src_lin = src_gamma.map(|x| {
        if x < stf.k * stf.b {
            x / stf.k
        } else {
            ((x + stf.a - 1.0) / stf.a).powf(stf.g)
        }
    });
    let g = desc.gamut_conversion_matrix;
    let dst_lin = [
        g[0] * src_lin[0] + g[3] * src_lin[1] + g[6] * src_lin[2],
        g[1] * src_lin[0] + g[4] * src_lin[1] + g[7] * src_lin[2],
        g[2] * src_lin[0] + g[5] * src_lin[1] + g[8] * src_lin[2],
    ];
    let dtf = desc.dst_transfer_function;
    dst_lin.map(|x| {
        if x < dtf.b {
            dtf.k * x
        } else {
            dtf.a * x.powf(1.0 / dtf.g) - (dtf.a - 1.0)
        }
    })
}

fn raw_ycbcr_to_gamma_rgb(y: f32, u: f32, v: f32, matrix: Matrix) -> [f32; 3] {
    let (kr, kb) = matrix_kr_kb(matrix);
    let r = y + 2.0 * (1.0 - kr) * v;
    let b = y + 2.0 * (1.0 - kb) * u;
    let g = (y - kr * r - kb * b) / (1.0 - kr - kb);
    [r, g, b]
}

#[test]
fn linear_srgb_descriptor_matches_nv12_and_p010_references_across_all_color_combos() {
    let nv12_samples: [[u8; 3]; 6] = [
        [16, 128, 128],
        [235, 128, 128],
        [128, 128, 128],
        [128, 96, 172],
        [160, 150, 90],
        [92, 168, 140],
    ];
    let p010_samples: [[u16; 3]; 6] = [
        [64 << 6, 512 << 6, 512 << 6],
        [940 << 6, 512 << 6, 512 << 6],
        [512 << 6, 512 << 6, 512 << 6],
        [512 << 6, 384 << 6, 680 << 6],
        [294 << 6, 387 << 6, 960 << 6],
        [658 << 6, 189 << 6, 100 << 6],
    ];

    for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
        for transfer in [Transfer::Linear, Transfer::Srgb, Transfer::Bt709] {
            for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
                let color = ColorInfo { matrix, transfer, gamut };
                for fmt in [Format::Nv12Video, Format::Nv12Full] {
                    let desc = external_texture_descriptor(
                        [16, 8],
                        fmt,
                        color,
                        Orient::UP,
                        false,
                        ExternalTextureOptions::default(),
                        Some("nv12"),
                    )
                    .unwrap();
                    assert_eq!(desc.format, rune_gpu::ExternalTextureFormat::Nv12);
                    assert_eq!([desc.width, desc.height], [16, 8]);
                    assert_eq!(desc.dst_transfer_function, rune_gpu::ExternalTextureTransferFunction::default());
                    for [y, cb, cr] in nv12_samples {
                        let got = eval_naga_color(
                            &desc,
                            f32::from(y) / 255.0,
                            f32::from(cb) / 255.0,
                            f32::from(cr) / 255.0,
                        );
                        let want = nv12_reference(y, cb, cr, fmt, color);
                        let (yn, un, vn) = if fmt == Format::Nv12Video {
                            ((f32::from(y) - 16.0) / 219.0, (f32::from(cb) - 128.0) / 224.0, (f32::from(cr) - 128.0) / 224.0)
                        } else {
                            (f32::from(y) / 255.0, (f32::from(cb) - 128.0) / 255.0, (f32::from(cr) - 128.0) / 255.0)
                        };
                        let raw_rgb = raw_ycbcr_to_gamma_rgb(yn, un, vn, matrix);
                        if transfer != Transfer::Linear
                            && raw_rgb.iter().any(|&c| !(-1e-6..=1.0 + 1e-6).contains(&c))
                        {
                            continue;
                        }
                        for ch in 0..3 {
                            assert!(
                                (got[ch] - want[ch]).abs() < 1e-5,
                                "{fmt:?} {color:?} [{y},{cb},{cr}] ch {ch}: got={}, want={}",
                                got[ch],
                                want[ch],
                            );
                        }
                    }
                }

                for fmt in [Format::P010Video, Format::P010Full] {
                    let desc = external_texture_descriptor(
                        [16, 8],
                        fmt,
                        color,
                        Orient::UP,
                        false,
                        ExternalTextureOptions::default(),
                        Some("p010"),
                    )
                    .unwrap();
                    assert_eq!(desc.format, rune_gpu::ExternalTextureFormat::Nv12);
                    for [y, cb, cr] in p010_samples {
                        let got = eval_naga_color(
                            &desc,
                            f32::from(y) / 65_535.0,
                            f32::from(cb) / 65_535.0,
                            f32::from(cr) / 65_535.0,
                        );
                        let want = p010_reference(y, cb, cr, fmt, color);
                        let (yn, un, vn) = if fmt == Format::P010Video {
                            ((f32::from(y) - 4096.0) / 56_064.0, (f32::from(cb) - 32_768.0) / 57_344.0, (f32::from(cr) - 32_768.0) / 57_344.0)
                        } else {
                            (f32::from(y) / 65_472.0, (f32::from(cb) - 32_768.0) / 65_472.0, (f32::from(cr) - 32_768.0) / 65_472.0)
                        };
                        let raw_rgb = raw_ycbcr_to_gamma_rgb(yn, un, vn, matrix);
                        if transfer != Transfer::Linear
                            && raw_rgb.iter().any(|&c| !(-1e-6..=1.0 + 1e-6).contains(&c))
                        {
                            continue;
                        }
                        for ch in 0..3 {
                            assert!(
                                (got[ch] - want[ch]).abs() < 1e-5,
                                "{fmt:?} {color:?} [{y},{cb},{cr}] ch {ch}: got={}, want={}",
                                got[ch],
                                want[ch],
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn bt709_and_bt601_video_range_matrices_match_standard_coefficients() {
    let bt709 = external_texture_descriptor(
        [4, 4],
        Format::Nv12Video,
        ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        Orient::UP,
        false,
        ExternalTextureOptions::default(),
        None,
    )
    .unwrap();
    let expected_709: [f32; 16] = [
        1.164_383_6, 1.164_383_6, 1.164_383_6, 0.0,
        0.0, -0.213_248_6, 2.112_401_8, 0.0,
        1.792_741_1, -0.532_909_3, 0.0, 0.0,
        -0.972_945_1, 0.301_482_7, -1.133_402_2, 1.0,
    ];
    for i in 0..16 {
        assert!((bt709.yuv_conversion_matrix[i] - expected_709[i]).abs() < 1e-6, "bt709[{i}]");
    }

    let bt601 = external_texture_descriptor(
        [4, 4],
        Format::Nv12Video,
        ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        Orient::UP,
        false,
        ExternalTextureOptions::default(),
        None,
    )
    .unwrap();
    let expected_601: [f32; 16] = [
        1.164_383_6, 1.164_383_6, 1.164_383_6, 0.0,
        0.0, -0.391_762_3, 2.017_232_1, 0.0,
        1.596_026_8, -0.812_967_6, 0.0, 0.0,
        -0.874_202_2, 0.531_667_8, -1.085_630_8, 1.0,
    ];
    for i in 0..16 {
        assert!((bt601.yuv_conversion_matrix[i] - expected_601[i]).abs() < 1e-6, "bt601[{i}]");
    }
}

#[test]
fn target_color_spaces_encode_srgb_display_p3_and_preserve_d65_white() {
    for src_gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
        let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: src_gamut };
        let lin_srgb = nv12_reference(140, 108, 162, Format::Nv12Video, color);
        let lin_p3 = rune_core::color::linear_srgb_to_p3(lin_srgb);

        for (space, want_sample) in [
            (ExternalTextureColorSpace::LinearSrgb, lin_srgb),
            (ExternalTextureColorSpace::Srgb, lin_srgb.map(rune_core::color::srgb_encode)),
            (ExternalTextureColorSpace::LinearDisplayP3, lin_p3),
            (ExternalTextureColorSpace::DisplayP3, lin_p3.map(rune_core::color::srgb_encode)),
        ] {
            let desc = external_texture_descriptor(
                [8, 8],
                Format::Nv12Video,
                color,
                Orient::UP,
                false,
                ExternalTextureOptions::new().with_color_space(space),
                None,
            )
            .unwrap();
            // D65 reference white stays [1, 1, 1] across every gamut and transfer pair.
            let white = eval_naga_color(&desc, 235.0 / 255.0, 128.0 / 255.0, 128.0 / 255.0);
            for ch in 0..3 {
                assert!(
                    (white[ch] - 1.0).abs() < 1e-5,
                    "{src_gamut:?} -> {space:?} white[{ch}]={}",
                    white[ch]
                );
            }
            let got = eval_naga_color(&desc, 140.0 / 255.0, 108.0 / 255.0, 162.0 / 255.0);
            for ch in 0..3 {
                assert!(
                    (got[ch] - want_sample[ch]).abs() < 1e-5,
                    "{src_gamut:?} -> {space:?} sample[{ch}]: got={}, want={}",
                    got[ch],
                    want_sample[ch]
                );
            }
        }
    }
}

#[test]
fn hdr_transfers_rejected_for_piecewise_power_spaces_and_allowed_for_source_encoded() {
    for transfer in [Transfer::Pq, Transfer::Hlg] {
        let color = ColorInfo { matrix: Matrix::Bt2020, transfer, gamut: ColorGamut::Bt2020 };
        for space in [
            ExternalTextureColorSpace::LinearSrgb,
            ExternalTextureColorSpace::Srgb,
            ExternalTextureColorSpace::LinearDisplayP3,
            ExternalTextureColorSpace::DisplayP3,
        ] {
            let err = external_texture_descriptor(
                [16, 16],
                Format::P010Video,
                color,
                Orient::UP,
                false,
                ExternalTextureOptions::new().with_color_space(space),
                None,
            )
            .unwrap_err();
            assert!(err.contains(&format!("{transfer:?}")), "missing transfer name in {err}");
            assert!(err.contains("SourceEncoded"), "missing SourceEncoded guidance in {err}");
        }

        let raw = external_texture_descriptor(
            [16, 16],
            Format::P010Video,
            color,
            Orient::UP,
            false,
            ExternalTextureOptions::new().with_color_space(ExternalTextureColorSpace::SourceEncoded),
            Some("hdr-raw"),
        )
        .unwrap();
        assert_eq!(raw.gamut_conversion_matrix, IDENTITY_GAMUT);
        assert_eq!(raw.src_transfer_function, rune_gpu::ExternalTextureTransferFunction::default());
        assert_eq!(raw.dst_transfer_function, rune_gpu::ExternalTextureTransferFunction::default());
        // Neutral mid-gray code passes straight through YUV matrix without transfer decode.
        let y_mid = (502u16 << 6) as f32 / 65_535.0;
        let c_mid = (512u16 << 6) as f32 / 65_535.0;
        let got = eval_naga_color(&raw, y_mid, c_mid, c_mid);
        let want = (502.0 - 64.0) / 876.0;
        for ch in 0..3 {
            assert!((got[ch] - want).abs() < 1e-5, "{transfer:?} mid[{ch}]={}", got[ch]);
        }
    }
}

#[test]
fn all_sixteen_orient_and_mirror_combinations_match_video_wgsl_exactly() {
    let [bw, bh] = [6u32, 4u32];
    for orient in ALL_ORIENTS {
        let [uw, uh] = orient.upright([bw, bh]);
        for mirrored in [false, true] {
            let desc = external_texture_descriptor(
                [bw, bh],
                Format::Nv12Video,
                ColorInfo::default(),
                orient,
                mirrored,
                ExternalTextureOptions::default(),
                None,
            )
            .unwrap();
            assert_eq!([desc.width, desc.height], [uw, uh], "{orient:?} mirrored={mirrored}");

            let st = desc.sample_transform;
            let apply_affine = |m: [f32; 6], x: f32, y: f32| -> [f32; 2] {
                [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
            };

            // Naga's textureSampleBaseClampToEdge clamps against min/max of transformed (0,0) and (1,1).
            let b0 = apply_affine(st, 0.0, 0.0);
            let b1 = apply_affine(st, 1.0, 1.0);
            assert_eq!([b0[0].min(b1[0]), b0[1].min(b1[1])], [0.0, 0.0], "{orient:?} m={mirrored}");
            assert_eq!([b0[0].max(b1[0]), b0[1].max(b1[1])], [1.0, 1.0], "{orient:?} m={mirrored}");

            let lt = desc.load_transform;
            for y in 0..uh {
                for x in 0..uw {
                    // video.wgsl exact pixel-center transform.
                    let mut lx = x as f32 + 0.5;
                    let ly = y as f32 + 0.5;
                    if mirrored {
                        lx = uw as f32 - lx;
                    }
                    let dx = lx - uw as f32 * 0.5;
                    let dy = ly - uh as f32 * 0.5;
                    let o = orient.0.map(f32::from);
                    let bx = o[0] * dx + o[1] * dy + bw as f32 * 0.5;
                    let by = o[2] * dx + o[3] * dy + bh as f32 * 0.5;

                    let got_uv = apply_affine(st, (x as f32 + 0.5) / uw as f32, (y as f32 + 0.5) / uh as f32);
                    assert!(
                        (got_uv[0] - bx / bw as f32).abs() < 1e-6
                            && (got_uv[1] - by / bh as f32).abs() < 1e-6,
                        "sample {orient:?} m={mirrored} ({x},{y}): got={got_uv:?}, want=[{}, {}]",
                        bx / bw as f32,
                        by / bh as f32,
                    );

                    let loaded = apply_affine(lt, x as f32, y as f32);
                    let tx = loaded[0].round() as i32;
                    let ty = loaded[1].round() as i32;
                    assert_eq!(
                        [tx, ty],
                        [bx.floor() as i32, by.floor() as i32],
                        "load {orient:?} m={mirrored} ({x},{y})",
                    );
                    assert!((0..bw as i32).contains(&tx) && (0..bh as i32).contains(&ty));
                }
            }

            // Opting out of orientation keeps raw buffer dimensions and identity transforms.
            let raw = external_texture_descriptor(
                [bw, bh],
                Format::Nv12Video,
                ColorInfo::default(),
                orient,
                mirrored,
                ExternalTextureOptions::new().with_apply_orient(false),
                None,
            )
            .unwrap();
            assert_eq!([raw.width, raw.height], [bw, bh]);
            assert_eq!(raw.sample_transform, IDENTITY_AFFINE);
            assert_eq!(raw.load_transform, IDENTITY_AFFINE);
        }
    }
}

#[test]
fn descriptor_validation_and_single_plane_metadata() {
    assert!(external_texture_descriptor([0, 8], Format::Bgra, ColorInfo::default(), Orient::UP, false, Default::default(), None).is_err());
    assert!(external_texture_descriptor([8, 0], Format::Bgra, ColorInfo::default(), Orient::UP, false, Default::default(), None).is_err());
    assert!(external_texture_descriptor([7, 8], Format::Nv12Video, ColorInfo::default(), Orient::UP, false, Default::default(), None).is_err());
    assert!(external_texture_descriptor([8, 7], Format::P010Full, ColorInfo::default(), Orient::UP, false, Default::default(), None).is_err());
    assert!(external_texture_descriptor([8, 8], Format::Bgra, ColorInfo::default(), Orient([2, 0, 0, 1]), false, Default::default(), None).is_err());

    // Odd dimensions are valid for single-plane formats.
    for fmt in [Format::Bgra, Format::Rgba16Float] {
        let desc = external_texture_descriptor(
            [7, 5],
            fmt,
            ColorInfo::default(),
            Orient::UP,
            false,
            ExternalTextureOptions::default(),
            Some("single"),
        )
        .unwrap();
        assert_eq!(desc.format, rune_gpu::ExternalTextureFormat::Rgba);
        assert_eq!(desc.yuv_conversion_matrix, IDENTITY_YUV);
        assert_eq!([desc.width, desc.height], [7, 5]);
    }

    // matches_target_color_space accounts for Naga skipping single-plane conversion.
    let srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let p3_srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::DisplayP3 };
    let lin_srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb };
    let lin_p3 = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::DisplayP3 };

    assert!(!format_matches_target_color_space(Format::Bgra, srgb, ExternalTextureColorSpace::LinearSrgb));
    assert!(format_matches_target_color_space(Format::Bgra, srgb, ExternalTextureColorSpace::Srgb));
    assert!(format_matches_target_color_space(Format::Bgra, srgb, ExternalTextureColorSpace::SourceEncoded));
    assert!(format_matches_target_color_space(Format::Bgra, p3_srgb, ExternalTextureColorSpace::DisplayP3));
    assert!(!format_matches_target_color_space(Format::Bgra, p3_srgb, ExternalTextureColorSpace::Srgb));
    assert!(format_matches_target_color_space(Format::Rgba16Float, lin_srgb, ExternalTextureColorSpace::LinearSrgb));
    assert!(format_matches_target_color_space(Format::Rgba16Float, lin_p3, ExternalTextureColorSpace::LinearDisplayP3));
    assert!(!format_matches_target_color_space(Format::Rgba16Float, lin_srgb, ExternalTextureColorSpace::Srgb));
    assert!(format_matches_target_color_space(Format::Nv12Video, srgb, ExternalTextureColorSpace::LinearSrgb));
    assert!(format_matches_target_color_space(Format::P010Video, p3_srgb, ExternalTextureColorSpace::LinearSrgb));

    const OPTS: ExternalTextureOptions = ExternalTextureOptions::new()
        .with_color_space(ExternalTextureColorSpace::DisplayP3)
        .with_apply_orient(false);
    assert_eq!(OPTS.color_space, ExternalTextureColorSpace::DisplayP3);
    assert!(!OPTS.apply_orient);
    assert_eq!(ExternalTextureOptions::default().color_space, ExternalTextureColorSpace::LinearSrgb);
    assert!(ExternalTextureOptions::default().apply_orient);
}

#[cfg(not(target_arch = "wasm32"))]
mod gpu {
    use super::super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw};
    use super::super::super::*;

    const SAMPLE_EXTERNAL_WGSL: &str = r#"
@group(0) @binding(0) var ext_tex: texture_external;
@group(0) @binding(1) var ext_smp: sampler;

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex fn vs(@builtin(vertex_index) i: u32) -> Out {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Out(vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0), uv);
}

@fragment fn fs_sample(in: Out) -> @location(0) vec4<f32> {
    return textureSampleBaseClampToEdge(ext_tex, ext_smp, in.uv);
}

@fragment fn fs_load(in: Out) -> @location(0) vec4<f32> {
    let dims = textureDimensions(ext_tex);
    let coord = vec2<u32>(floor(in.pos.xy));
    return textureLoad(ext_tex, min(coord, dims - vec2<u32>(1u, 1u)));
}
"#;

    fn render_external(
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        ext: &ExternalSurface,
        entry_point: &str,
        filter: rune_gpu::FilterMode,
        submit_via: Option<&SurfaceImporter>,
    ) -> Vec<u8> {
        let [w, h] = ext.dimensions();
        crate::register_wgsl_compiler();
        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("ext-surface-test"),
            source: rune_gpu::ShaderSource::Wgsl(SAMPLE_EXTERNAL_WGSL.into()),
        });
        let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("ext-surface-bgl"),
            entries: &[
                rune_gpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::ExternalTexture,
                    count: None,
                },
                rune_gpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("ext-surface-pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("ext-surface-pipe"),
            layout: Some(&layout),
            vertex: rune_gpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(rune_gpu::FragmentState {
                module: &shader,
                entry_point: Some(entry_point),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format: OFFSCREEN_FORMAT,
                    blend: None,
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            mag_filter: filter,
            min_filter: filter,
            ..Default::default()
        });
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("ext-surface-bg"),
            layout: &bgl,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: ext.binding_resource() },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let target = Offscreen::new(device, w, h);
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("ext-surface-pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        target.copy(&mut encoder);
        if let Some(importer) = submit_via {
            importer.submit(queue, encoder);
        } else {
            queue.submit([encoder.finish()]);
        }
        target.read(device)
    }

    fn quadrant_nv12(color: ColorInfo) -> ByteFrame {
        // 8x4 frame split into four 4x2 uniform blocks (all channels strictly in [0, 1]).
        let blocks: [[u8; 3]; 4] = [
            [160, 100, 162], // top-left: warm peach
            [150, 152, 92],  // top-right: teal-green
            [96, 176, 118],  // bottom-left: sky blue
            [210, 128, 128], // bottom-right: bright neutral
        ];
        let (w, h) = (8usize, 4usize);
        let mut y = vec![0u8; w * h];
        let mut uv = vec![128u8; w * h / 2];
        for row in 0..h {
            for col in 0..w {
                let q = (row / 2) * 2 + (col / 4);
                y[row * w + col] = blocks[q][0];
            }
        }
        for row in 0..(h / 2) {
            for col in 0..(w / 2) {
                let q = row * 2 + (col / 2);
                let idx = row * w + col * 2;
                uv[idx] = blocks[q][1];
                uv[idx + 1] = blocks[q][2];
            }
        }
        ByteFrame {
            width: w as u32,
            height: h as u32,
            format: Format::Nv12Video,
            color,
            planes: [y, uv],
        }
    }

    fn assert_pixels_close(got: &[u8], want: &[u8], max_delta: u8, label: &str) {
        assert_eq!(got.len(), want.len(), "{label}: buffer length mismatch");
        for (i, (&g, &w)) in got.iter().zip(want.iter()).enumerate() {
            let d = g.abs_diff(w);
            assert!(
                d <= max_delta,
                "{label}: byte {i} (px {}, ch {}) got {g}, want {w} (delta {d} > {max_delta})",
                i / 4,
                i % 4,
            );
        }
    }

    fn wgpu_device_with_external_texture() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
        let base = Gpu::headless_wgpu()?;
        if !base.adapter.features().contains(rune_gpu::Features::EXTERNAL_TEXTURE) {
            return None;
        }
        let wanted = rune_gpu::Features::EXTERNAL_TEXTURE
            | (base.adapter.features() & rune_gpu::Features::TEXTURE_FORMAT_16BIT_NORM);
        let (device, queue) = rune_core::task::block_on(base.adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("ext-tex-test"),
            required_features: wanted,
            required_limits: base.adapter.limits(),
            ..Default::default()
        }))
        .ok()?;
        Some((device, queue))
    }

    #[test]
    fn empty_surface_and_missing_feature_behave_cleanly_without_panicking() {
        let Some(gpu) = Gpu::headless_wgpu() else { return };
        let mut importer = SurfaceImporter::new(&gpu.device);
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let surface = NativeSurface::new();

        // Empty surface returns Ok(None) even when EXTERNAL_TEXTURE is not enabled.
        assert!(surface.external_texture(&mut importer, &gpu.queue).unwrap().is_none());
        assert!(importer.import_external(&gpu.queue, &surface).unwrap().is_none());
        assert!(renderer.surface_external_texture(&gpu.queue, &surface).unwrap().is_none());

        if !gpu.device.features().contains(rune_gpu::Features::EXTERNAL_TEXTURE) {
            surface.push_bytes(synthetic(8, 8, 0), 1).unwrap();
            let err = surface.external_texture(&mut importer, &gpu.queue).unwrap_err();
            assert!(err.contains("EXTERNAL_TEXTURE"), "unexpected error: {err}");
            assert_eq!(surface.last_error(), None, "feature error must not poison last_error");
            assert_eq!(importer.cached_len(), 0, "feature pre-check must skip wasted upload");

            let imported = importer.import(&gpu.queue, &surface).unwrap().unwrap();
            let err2 = imported.external_texture(&gpu.device).unwrap_err();
            assert!(err2.contains("EXTERNAL_TEXTURE"), "unexpected error: {err2}");
        }
    }

    #[test]
    fn byte_frame_nv12_external_texture_matches_surface_renderer_when_supported() {
        let Some((device, queue)) = wgpu_device_with_external_texture() else { return };
        let mut importer = SurfaceImporter::new(&device);
        let mut renderer = SurfaceRenderer::new(&device, OFFSCREEN_FORMAT);
        let surface = NativeSurface::new();

        let color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 };
        surface
            .push_bytes_oriented(quadrant_nv12(color), 42, Orient::ROTATE_90_CW)
            .unwrap();
        surface.set_mirrored(true);

        let ext = surface
            .external_texture(&mut importer, &queue)
            .unwrap()
            .expect("external texture present");
        assert_eq!(ext.frame_id(), 42);
        assert_eq!(ext.revision(), surface.revision());
        assert_eq!(ext.size(), [8, 4]);
        assert_eq!(ext.upright_size(), [4, 8]);
        assert_eq!(ext.dimensions(), [4, 8]);
        assert_eq!(ext.format(), Format::Nv12Video);
        assert_eq!(ext.external_format(), rune_gpu::ExternalTextureFormat::Nv12);
        assert_eq!(ext.color(), color);
        assert_eq!(ext.color_space(), ExternalTextureColorSpace::LinearSrgb);
        assert_eq!(ext.orient(), Orient::ROTATE_90_CW);
        assert!(ext.mirrored());
        assert!(ext.orient_applied());
        assert!(ext.color_converted_in_shader());
        assert!(ext.matches_target_color_space());

        let got_load = render_external(&device, &queue, &ext, "fs_load", rune_gpu::FilterMode::Nearest, Some(&importer));
        let got_sample = render_external(&device, &queue, &ext, "fs_sample", rune_gpu::FilterMode::Nearest, Some(&importer));

        // Compare against SurfaceRenderer's own 1:1 draw of the exact same oriented/mirrored surface.
        let draws = [draw(&surface, [0.0, 0.0, 4.0, 8.0])];
        renderer.prepare(&device, &queue, &draws, (4, 8));
        assert_eq!(surface.last_error(), None);
        let target = Offscreen::new(&device, 4, 8);
        let mut enc = device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("ref-pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut enc);
        renderer.submit(&queue, enc);
        let want = target.read(&device);

        assert_pixels_close(&got_load, &want, 1, "wgpu byteframe fs_load vs SurfaceRenderer");
        assert_pixels_close(&got_sample, &want, 1, "wgpu byteframe fs_sample vs SurfaceRenderer");

        // Destroying one ExternalSurface must not prevent obtaining a fresh live handle for the same frame.
        ext.destroy();
        let fresh = renderer
            .surface_external_texture(&queue, &surface)
            .unwrap()
            .expect("fresh handle");
        assert_eq!(renderer.cached_import_count(), 1, "shares plane cache with prepare()");
        let got_fresh = render_external(&device, &queue, &fresh, "fs_load", rune_gpu::FilterMode::Nearest, None);
        assert_pixels_close(&got_fresh, &want, 1, "fresh handle after destroy()");
    }

    #[cfg(all(any(target_os = "macos", target_os = "ios"), feature = "metal-backend"))]
    #[test]
    fn macos_420v_cvpixelbuffer_external_texture_matches_native_surface_draw_and_releases() {
        use super::super::super::gpu_tests::render;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
        assert!(
            gpu.device.features().contains(rune_gpu::Features::EXTERNAL_TEXTURE),
            "native Metal device must enable EXTERNAL_TEXTURE via free_features"
        );

        let surface = NativeSurface::new();
        let mut importer = SurfaceImporter::new(&gpu.device);
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);

        // 1. Standard 420v (Nv12Video) BT.709 color bars matching #4573's Done-when criterion.
        let bars = synthetic(16, 12, 0);
        let released = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel();
        let rel_flag = released.clone();
        let pb = macos::PixelBuffer::from_bytes(&bars)
            .unwrap()
            .on_release(move || {
                rel_flag.fetch_add(1, Ordering::SeqCst);
                tx.send(()).ok();
            });
        surface.push(pb, 100).unwrap();

        let ext = surface
            .external_texture(&mut importer, &gpu.queue)
            .unwrap()
            .expect("420v external texture");
        assert_eq!(ext.format(), Format::Nv12Video);
        assert_eq!(ext.dimensions(), [16, 12]);
        assert!(ext.color_converted_in_shader());
        assert!(ext.matches_target_color_space());
        assert_eq!(importer.live_planes(), 2);

        let want_bars = render(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 16.0, 12.0])], (16, 12));
        let got_load = render_external(&gpu.device, &gpu.queue, &ext, "fs_load", rune_gpu::FilterMode::Nearest, Some(&importer));
        let got_sample = render_external(&gpu.device, &gpu.queue, &ext, "fs_sample", rune_gpu::FilterMode::Nearest, Some(&importer));
        assert_pixels_close(&got_load, &want_bars, 1, "macos 420v fs_load vs SurfaceRenderer");
        assert_pixels_close(&got_sample, &want_bars, 1, "macos 420v fs_sample vs SurfaceRenderer");

        // Shared cache through SurfaceRenderer::surface_external_texture.
        let shared = renderer
            .surface_external_texture(&gpu.queue, &surface)
            .unwrap()
            .expect("shared renderer external texture");
        assert_eq!(renderer.cached_import_count(), 1);
        let got_shared = render_external(&gpu.device, &gpu.queue, &shared, "fs_load", rune_gpu::FilterMode::Nearest, None);
        assert_pixels_close(&got_shared, &want_bars, 1, "macos 420v shared renderer external texture");

        // Releasing ExternalSurface + clearing surface & caches fires PixelBuffer::on_release promptly.
        // Re-query `renderer.surface_external_texture` as well as `importer.import`, because
        // `prepare(&[])` keeps direct compositor cache entries alive until `last_direct_gen + 1 < frame_gen`.
        ext.destroy();
        drop(ext);
        shared.destroy();
        drop(shared);
        surface.clear();
        assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
        assert!(renderer.surface_external_texture(&gpu.queue, &surface).unwrap().is_none());
        renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 12));
        assert_eq!(renderer.cached_import_count(), 0);
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("poll");
        gpu.wait(&rx, std::time::Duration::from_secs(5))
            .expect("PixelBuffer::on_release must fire once ExternalSurface retires");
        assert_eq!(released.load(Ordering::SeqCst), 1);
        assert_eq!(importer.live_planes(), 0, "CoreVideo plane mapping leaked");
        assert_eq!(renderer.live_planes(), 0, "renderer CoreVideo plane mapping leaked");

        // 2. Oriented + mirrored 420v with Display P3 gamut.
        let p3_color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 };
        let p3_pb = macos::PixelBuffer::from_bytes(&quadrant_nv12(p3_color)).unwrap();
        surface.push_oriented(p3_pb, 101, Orient::ROTATE_270_CW).unwrap();
        surface.set_mirrored(true);
        let p3_ext = surface.external_texture(&mut importer, &gpu.queue).unwrap().unwrap();
        assert_eq!(p3_ext.dimensions(), [4, 8]);
        let want_p3 = render(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 4.0, 8.0])], (4, 8));
        let got_p3 = render_external(&gpu.device, &gpu.queue, &p3_ext, "fs_sample", rune_gpu::FilterMode::Nearest, Some(&importer));
        assert_pixels_close(&got_p3, &want_p3, 1, "macos 420v P3 ROTATE_270_CW mirrored");

        // 3. 10-bit x420 (P010Video) with SourceEncoded PQ transfer succeeds cleanly.
        let mut y_bytes = Vec::with_capacity(8 * 4 * 2);
        for _ in 0..(8 * 4) {
            y_bytes.extend_from_slice(&(512u16 << 6).to_le_bytes());
        }
        let mut uv_bytes = Vec::with_capacity(4 * 2 * 4);
        for _ in 0..(4 * 2) {
            uv_bytes.extend_from_slice(&(512u16 << 6).to_le_bytes());
            uv_bytes.extend_from_slice(&(512u16 << 6).to_le_bytes());
        }
        let pq_frame = ByteFrame {
            width: 8,
            height: 4,
            format: Format::P010Video,
            color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
            planes: [y_bytes, uv_bytes],
        };
        let pq_pb = macos::PixelBuffer::from_bytes(&pq_frame).unwrap();
        surface.set_mirrored(false);
        surface.push(pq_pb, 102).unwrap();
        assert!(surface.external_texture(&mut importer, &gpu.queue).is_err(), "PQ rejected for LinearSrgb");
        let pq_ext = surface
            .external_texture_with(
                &mut importer,
                &gpu.queue,
                ExternalTextureOptions::new().with_color_space(ExternalTextureColorSpace::SourceEncoded),
            )
            .unwrap()
            .expect("PQ P010 SourceEncoded external texture");
        assert_eq!(pq_ext.format(), Format::P010Video);
        assert_eq!(pq_ext.external_format(), rune_gpu::ExternalTextureFormat::Nv12);
        let pq_px = render_external(&gpu.device, &gpu.queue, &pq_ext, "fs_load", rune_gpu::FilterMode::Nearest, Some(&importer));
        assert_eq!(pq_px.len(), 8 * 4 * 4);
        assert!(
            pq_px[0] > 150 && pq_px[0].abs_diff(pq_px[1]) <= 1 && pq_px[1].abs_diff(pq_px[2]) <= 1,
            "neutral gray PQ sample: {:?}",
            &pq_px[..4]
        );
    }
}
