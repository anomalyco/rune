use super::super::{INLINE_CLIP_VERTS, MAX_RETAINED_PTS, clip_poly_halfplane};
use super::*;

#[allow(clippy::too_many_arguments)]
fn ref_push_radial(
    out: &mut Vec<Instance>,
    pts_px: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    center_px: [f32; 2],
    u_px: [f32; 2],
    v_px: [f32; 2],
    stops: &[(f32, [f32; 4])],
    clip: [f32; 4],
    packed_fade: [u32; 4],
) {
    let det = u_px[0] * v_px[1] - u_px[1] * v_px[0];
    if !det.is_finite() || det.abs() <= 1e-6 {
        emit_solid_mesh(
            out,
            pts_px,
            tris,
            stops[stops.len() - 1].1,
            clip,
            packed_fade,
        );
        return;
    }
    let inv_det = 1.0 / det;
    let norm_pts: Vec<[f32; 2]> = pts_px
        .iter()
        .map(|&p| {
            let dx = p[0] - center_px[0];
            let dy = p[1] - center_px[1];
            [
                (v_px[1] * dx - v_px[0] * dy) * inv_det,
                (-u_px[1] * dx + u_px[0] * dy) * inv_det,
            ]
        })
        .collect();
    let max_r = norm_pts
        .iter()
        .map(|&q| q[0].hypot(q[1]))
        .filter(|r| r.is_finite())
        .fold(0.0f32, f32::max);
    let radius_px = u_px[0].hypot(u_px[1]).max(v_px[0].hypot(v_px[1]));
    let sectors = ((radius_px * 0.4).ceil() as usize).clamp(MIN_RADIAL_SECTORS, MAX_RADIAL_SECTORS);
    let inv_cos_half = 1.0 / (PI / sectors as f32).cos();
    let mut raw_steps = Vec::new();
    let mut cuts = Vec::new();
    build_cuts_into(
        stops,
        radius_px,
        MAX_RADIAL_RINGS,
        3.0,
        48.0,
        false,
        &mut raw_steps,
        &mut cuts,
    );
    if cuts[0] > 1e-6 {
        cuts.insert(0, 0.0);
    }
    let inner_end = cuts[cuts.len() - 1];
    if max_r > inner_end {
        cuts.push((max_r * inv_cos_half) * 1.02 + 1.0);
    }
    let dirs: Vec<[f32; 2]> = (0..sectors)
        .map(|j| {
            let a = TAU * (j as f32 / sectors as f32);
            let (s, c) = a.sin_cos();
            [c * u_px[0] + s * v_px[0], c * u_px[1] + s * v_px[1]]
        })
        .collect();
    let ring_pt = |r: f32, j: usize| [center_px[0] + r * dirs[j][0], center_px[1] + r * dirs[j][1]];
    let last_fill = stops[stops.len() - 1].1;
    let mut buf_a = Vec::with_capacity(8);
    let mut buf_b = Vec::with_capacity(8);
    let mut cell = Vec::with_capacity(4);
    for &([ia, ib, ic], aa) in tris {
        let (a, mut b, mut c) = (pts_px[ia], pts_px[ib], pts_px[ic]);
        let (qa, qb, qc) = (norm_pts[ia], norm_pts[ib], norm_pts[ic]);
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if !area2.is_finite() || area2.abs() < AREA_EPS {
            continue;
        }
        let (aa_ab, aa_bc, aa_ca) = if area2 < 0.0 {
            std::mem::swap(&mut b, &mut c);
            ((aa & 4) != 0, (aa & 2) != 0, (aa & 1) != 0)
        } else {
            ((aa & 1) != 0, (aa & 2) != 0, (aa & 4) != 0)
        };
        let tri_r_min = origin_dist_to_tri(qa, qb, qc);
        if tri_r_min >= inner_end {
            let tri_aa = (aa_ab as u32) | ((aa_bc as u32) << 1) | ((aa_ca as u32) << 2);
            emit_tri(out, a, b, c, tri_aa, last_fill, clip, packed_fade);
            continue;
        }
        let tri_r_max = qa[0]
            .hypot(qa[1])
            .max(qb[0].hypot(qb[1]))
            .max(qc[0].hypot(qc[1]));
        let (tx0, ty0) = (a[0].min(b[0]).min(c[0]), a[1].min(b[1]).min(c[1]));
        let (tx1, ty1) = (a[0].max(b[0]).max(c[0]), a[1].max(b[1]).max(c[1]));
        for m in 0..cuts.len() - 1 {
            let (r_in, r_out) = (cuts[m], cuts[m + 1]);
            if tri_r_max < r_in || tri_r_min > r_out * inv_cos_half {
                continue;
            }
            let fill = if r_in >= inner_end {
                last_fill
            } else {
                sample_premul(stops, (r_in + r_out) * 0.5)
            };
            if fill[3] <= 0.0005 {
                continue;
            }
            for j in 0..sectors {
                let jn = (j + 1) % sectors;
                cell.clear();
                if r_in <= 1e-6 {
                    cell.push(PolyVert {
                        p: center_px,
                        edge_aa: false,
                    });
                    cell.push(PolyVert {
                        p: ring_pt(r_out, j),
                        edge_aa: false,
                    });
                    cell.push(PolyVert {
                        p: ring_pt(r_out, jn),
                        edge_aa: false,
                    });
                } else {
                    cell.push(PolyVert {
                        p: ring_pt(r_in, j),
                        edge_aa: false,
                    });
                    cell.push(PolyVert {
                        p: ring_pt(r_out, j),
                        edge_aa: false,
                    });
                    cell.push(PolyVert {
                        p: ring_pt(r_out, jn),
                        edge_aa: false,
                    });
                    cell.push(PolyVert {
                        p: ring_pt(r_in, jn),
                        edge_aa: false,
                    });
                }
                let (mut cx0, mut cy0, mut cx1, mut cy1) = (
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                );
                for v in &cell {
                    cx0 = cx0.min(v.p[0]);
                    cy0 = cy0.min(v.p[1]);
                    cx1 = cx1.max(v.p[0]);
                    cy1 = cy1.max(v.p[1]);
                }
                if cx1 < tx0 || cx0 > tx1 || cy1 < ty0 || cy0 > ty1 {
                    continue;
                }
                clip_poly_halfplane(&cell, &mut buf_a, a, b, aa_ab);
                if buf_a.len() < 3 {
                    continue;
                }
                clip_poly_halfplane(&buf_a, &mut buf_b, b, c, aa_bc);
                if buf_b.len() < 3 {
                    continue;
                }
                clip_poly_halfplane(&buf_b, &mut buf_a, c, a, aa_ca);
                if buf_a.len() < 3 {
                    continue;
                }
                let last = buf_a.len() - 1;
                for k in 1..last {
                    let tri_aa = ((k == 1 && buf_a[0].edge_aa) as u32)
                        | ((buf_a[k].edge_aa as u32) << 1)
                        | (((k + 1 == last && buf_a[last].edge_aa) as u32) << 2);
                    emit_tri(
                        out,
                        buf_a[0].p,
                        buf_a[k].p,
                        buf_a[k + 1].p,
                        tri_aa,
                        fill,
                        clip,
                        packed_fade,
                    );
                }
            }
        }
    }
}

fn assert_instances_bit_eq(got: &[Instance], want: &[Instance], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: instance count mismatch");
    for (idx, (a, b)) in got.iter().zip(want).enumerate() {
        assert_eq!(
            a.params[1], KIND_TRIANGLE,
            "{label}[{idx}]: expected KIND_TRIANGLE"
        );
        assert_eq!(
            bytemuck::bytes_of(a),
            bytemuck::bytes_of(b),
            "{label}[{idx}]: instance bytes differ"
        );
    }
}

fn assert_poly_bit_eq(got: &[PolyVert], want: &[PolyVert], label: &str) {
    assert_eq!(got.len(), want.len(), "{label}: vertex count mismatch");
    for (idx, (a, b)) in got.iter().zip(want).enumerate() {
        assert_eq!(
            a.p.map(f32::to_bits),
            b.p.map(f32::to_bits),
            "{label}[{idx}]: position mismatch"
        );
        assert_eq!(a.edge_aa, b.edge_aa, "{label}[{idx}]: edge_aa mismatch");
    }
}

#[test]
fn push_radial_matches_reference_for_interior_clipped_and_degenerate_triangles() {
    assert_eq!(MAX_RADIAL_SECTORS, 40);
    assert_eq!(INLINE_CLIP_VERTS, 8);
    let clip = [0.0, 0.0, 500.0, 500.0];
    let fade = [0; 4];
    let stops_basic = [
        (0.0, [1.0, 0.0, 0.0, 1.0]),
        (0.5, [0.0, 0.8, 0.2, 0.8]),
        (1.0, [0.0, 0.0, 1.0, 1.0]),
    ];
    let stops_offset = [
        (0.15, [0.9, 0.4, 0.1, 1.0]),
        (0.45, [0.0, 0.0, 0.0, 0.0]),
        (0.85, [0.2, 0.3, 0.9, 0.9]),
    ];

    let mut scratch = GradientScratch::new();
    let cases: &[(
        &str,
        &[[f32; 2]],
        &[([usize; 3], u32)],
        [f32; 2],
        [f32; 2],
        [f32; 2],
        &[(f32, [f32; 4])],
        bool,
    )] = &[
        (
            "interior_center",
            &[[40.0, 40.0], [180.0, 50.0], [95.0, 175.0]],
            &[([0, 1, 2], 7)],
            [100.0, 100.0],
            [60.0, 0.0],
            [0.0, 60.0],
            &stops_basic,
            true,
        ),
        (
            "clipped_cw_and_exterior",
            &[
                [90.0, 80.0],
                [170.0, 60.0],
                [160.0, 160.0],
                [260.0, 260.0],
                [310.0, 260.0],
                [280.0, 310.0],
            ],
            &[([0, 2, 1], 5), ([3, 4, 5], 3)],
            [100.0, 100.0],
            [45.0, 20.0],
            [-15.0, 55.0],
            &stops_offset,
            true,
        ),
        (
            "max_sectors_clamp",
            &[[20.0, 20.0], [420.0, 30.0], [210.0, 410.0]],
            &[([0, 1, 2], 6)],
            [200.0, 200.0],
            [400.0, 0.0],
            [0.0, 400.0],
            &stops_basic,
            true,
        ),
        (
            "min_sectors_clamp",
            &[[95.0, 95.0], [115.0, 95.0], [105.0, 115.0]],
            &[([0, 1, 2], 7)],
            [100.0, 100.0],
            [4.0, 0.0],
            [0.0, 4.0],
            &stops_basic,
            true,
        ),
        (
            "degenerate_collinear_and_valid",
            &[
                [10.0, 10.0],
                [50.0, 50.0],
                [90.0, 90.0],
                [60.0, 120.0],
                [130.0, 90.0],
            ],
            &[([0, 1, 2], 7), ([1, 3, 4], 2)],
            [80.0, 80.0],
            [50.0, 0.0],
            [0.0, 50.0],
            &stops_basic,
            true,
        ),
        (
            "degenerate_basis_zero",
            &[[10.0, 10.0], [90.0, 10.0], [50.0, 90.0]],
            &[([0, 1, 2], 7)],
            [50.0, 50.0],
            [10.0, 0.0],
            [20.0, 0.0],
            &stops_basic,
            true,
        ),
        (
            "degenerate_basis_nan",
            &[[10.0, 10.0], [90.0, 10.0], [50.0, 90.0]],
            &[([0, 1, 2], 7)],
            [50.0, 50.0],
            [f32::NAN, 0.0],
            [0.0, 10.0],
            &stops_basic,
            true,
        ),
        (
            "empty_tris",
            &[[10.0, 10.0], [90.0, 10.0], [50.0, 90.0]],
            &[],
            [50.0, 50.0],
            [40.0, 0.0],
            [0.0, 40.0],
            &stops_basic,
            false,
        ),
    ];

    for &(label, pts, tris, center, u, v, stops, expect_nonempty) in cases {
        scratch.pts_px.clear();
        scratch.pts_px.extend_from_slice(pts);
        let mut got = Vec::new();
        let mut want = Vec::new();
        push_radial(
            &mut got,
            &mut scratch,
            tris,
            center,
            u,
            v,
            stops,
            clip,
            fade,
        );
        ref_push_radial(&mut want, pts, tris, center, u, v, stops, clip, fade);
        if expect_nonempty {
            assert!(
                !got.is_empty(),
                "{label}: expected emitted KIND_TRIANGLE instances"
            );
        } else {
            assert!(got.is_empty(), "{label}: expected zero instances");
        }
        assert_instances_bit_eq(&got, &want, label);
    }
}

#[test]
fn poly_clip_stays_inline_for_polar_cells_and_spills_cleanly() {
    let center = [100.0, 100.0];
    let sectors = 20usize;
    let ring_pt = |r: f32, j: usize| {
        let (s, c) = (TAU * (j as f32 / sectors as f32)).sin_cos();
        [center[0] + r * c, center[1] + r * s]
    };
    let tris = [
        ([20.0, 20.0], [220.0, 30.0], [100.0, 210.0]),
        ([92.0, 88.0], [148.0, 96.0], [112.0, 146.0]),
        ([100.0, 100.0], [100.001, 100.0], [100.0, 100.001]),
    ];

    let mut buf_a = PolyClip::default();
    let mut buf_b = PolyClip::new();
    let mut ref_a = Vec::with_capacity(8);
    let mut ref_b = Vec::with_capacity(8);
    for (a, b, c) in tris {
        for (r_in, r_out) in [(0.0f32, 16.0f32), (16.0, 36.0), (36.0, 64.0)] {
            for j in 0..sectors {
                let jn = (j + 1) % sectors;
                let (cell_buf, len) = if r_in == 0.0 {
                    (
                        [
                            PolyVert {
                                p: center,
                                edge_aa: false,
                            },
                            PolyVert {
                                p: ring_pt(r_out, j),
                                edge_aa: false,
                            },
                            PolyVert {
                                p: ring_pt(r_out, jn),
                                edge_aa: false,
                            },
                            PolyVert::default(),
                        ],
                        3,
                    )
                } else {
                    (
                        [
                            PolyVert {
                                p: ring_pt(r_in, j),
                                edge_aa: false,
                            },
                            PolyVert {
                                p: ring_pt(r_out, j),
                                edge_aa: false,
                            },
                            PolyVert {
                                p: ring_pt(r_out, jn),
                                edge_aa: false,
                            },
                            PolyVert {
                                p: ring_pt(r_in, jn),
                                edge_aa: false,
                            },
                        ],
                        4,
                    )
                };
                let cell = &cell_buf[..len];
                clip_poly_halfplane_poly(cell, &mut buf_a, a, b, true);
                clip_poly_halfplane(cell, &mut ref_a, a, b, true);
                assert!(matches!(buf_a, PolyClip::Inline { .. }));
                clip_poly_halfplane_poly(buf_a.as_slice(), &mut buf_b, b, c, false);
                clip_poly_halfplane(&ref_a, &mut ref_b, b, c, false);
                assert!(matches!(buf_b, PolyClip::Inline { .. }));
                clip_poly_halfplane_poly(buf_b.as_slice(), &mut buf_a, c, a, true);
                clip_poly_halfplane(&ref_b, &mut ref_a, c, a, true);
                assert!(matches!(buf_a, PolyClip::Inline { .. }));
                assert_poly_bit_eq(buf_a.as_slice(), &ref_a, "polar_cell");
            }
        }
    }

    // Inputs above `INLINE_CLIP_VERTS` spill safely to `Heap` with bit-identical output.
    let n = INLINE_CLIP_VERTS + 4;
    let poly: Vec<PolyVert> = (0..n)
        .map(|i| {
            let a = TAU * (i as f32 / n as f32);
            PolyVert {
                p: [50.0 + 20.0 * a.cos(), 50.0 + 20.0 * a.sin()],
                edge_aa: (i & 1) == 0,
            }
        })
        .collect();
    let mut spill = PolyClip::new();
    let mut want = Vec::new();
    clip_poly_halfplane_poly(&poly, &mut spill, [0.0, 0.0], [100.0, 0.0], true);
    clip_poly_halfplane(&poly, &mut want, [0.0, 0.0], [100.0, 0.0], true);
    assert!(matches!(spill, PolyClip::Heap(_)));
    assert_eq!(spill.as_slice().len(), n);
    assert_poly_bit_eq(spill.as_slice(), &want, "heap_spill");
    spill.clear();
    assert!(spill.as_slice().is_empty());
}

#[test]
fn gradient_scratch_reuses_and_trims_norm_pts() {
    let clip = [0.0, 0.0, 300.0, 300.0];
    let fade = [0; 4];
    let stops = [(0.0, [1.0, 0.0, 0.0, 1.0]), (1.0, [0.0, 0.0, 1.0, 1.0])];
    let mut scratch = GradientScratch::new();
    let mut out = Vec::new();

    scratch
        .pts_px
        .extend((0..8).map(|i| [20.0 + i as f32 * 10.0, 20.0 + (i & 1) as f32 * 40.0]));
    push_radial(
        &mut out,
        &mut scratch,
        &[([0, 1, 2], 7)],
        [50.0, 50.0],
        [40.0, 0.0],
        [0.0, 40.0],
        &stops,
        clip,
        fade,
    );
    let (norm_ptr, norm_cap) = (scratch.norm_pts.as_ptr(), scratch.norm_pts.capacity());
    assert_eq!(scratch.norm_pts.len(), 8);
    assert!(norm_cap >= 8 && norm_cap <= MAX_RETAINED_PTS);

    scratch.pts_px.truncate(6);
    out.clear();
    push_radial(
        &mut out,
        &mut scratch,
        &[([0, 1, 2], 7)],
        [50.0, 50.0],
        [40.0, 0.0],
        [0.0, 40.0],
        &stops,
        clip,
        fade,
    );
    assert_eq!(
        (
            scratch.norm_pts.as_ptr(),
            scratch.norm_pts.capacity(),
            scratch.norm_pts.len()
        ),
        (norm_ptr, norm_cap, 6)
    );

    scratch.trim_retained();
    assert!(scratch.norm_pts.is_empty());
    assert_eq!(scratch.norm_pts.capacity(), norm_cap);

    let n_large = MAX_RETAINED_PTS + 256;
    scratch.pts_px.extend((0..n_large).map(|i| {
        let a = TAU * (i as f32 / n_large as f32);
        [100.0 + 60.0 * a.cos(), 100.0 + 60.0 * a.sin()]
    }));
    out.clear();
    push_radial(
        &mut out,
        &mut scratch,
        &[([0, 1, 2], 7)],
        [100.0, 100.0],
        [50.0, 0.0],
        [0.0, 50.0],
        &stops,
        clip,
        fade,
    );
    assert!(scratch.norm_pts.capacity() > MAX_RETAINED_PTS);

    scratch.trim_retained();
    assert!(scratch.norm_pts.is_empty() && scratch.norm_pts.capacity() <= MAX_RETAINED_PTS);
    assert!(scratch.pts_px.is_empty() && scratch.pts_px.capacity() <= MAX_RETAINED_PTS);

    // Stale `norm_pts` entries are cleared before use.
    let small_pts = [[30.0, 30.0], [110.0, 30.0], [70.0, 110.0]];
    scratch.pts_px.extend_from_slice(&small_pts);
    scratch.norm_pts.push([9999.0, 9999.0]);
    out.clear();
    let mut want = Vec::new();
    push_radial(
        &mut out,
        &mut scratch,
        &[([0, 1, 2], 7)],
        [70.0, 70.0],
        [45.0, 0.0],
        [0.0, 45.0],
        &stops,
        clip,
        fade,
    );
    ref_push_radial(
        &mut want,
        &small_pts,
        &[([0, 1, 2], 7)],
        [70.0, 70.0],
        [45.0, 0.0],
        [0.0, 45.0],
        &stops,
        clip,
        fade,
    );
    assert_eq!(scratch.norm_pts.len(), small_pts.len());
    assert_instances_bit_eq(&out, &want, "cleared_stale_norm_pts");
}

#[test]
fn build_cuts_into_prepend_zero_matches_insert_zero() {
    let c0 = [1.0, 0.0, 0.0, 1.0];
    let c1 = [0.0, 0.0, 1.0, 1.0];
    let just_above = f32::from_bits(1e-6_f32.to_bits() + 1);
    let cases: &[(&str, &[(f32, [f32; 4])], bool)] = &[
        ("above_eps", &[(0.25, c0), (1.0, c1)], true),
        ("just_above_eps", &[(just_above, c0), (0.5, c1)], true),
        ("exact_eps", &[(1e-6, c0), (1.0, c1)], false),
        ("zero", &[(0.0, c0), (1.0, c1)], false),
        ("neg_zero", &[(-0.0, c0), (1.0, c1)], false),
        ("negative", &[(-0.25, c0), (0.5, c1)], false),
        ("nan_first", &[(f32::NAN, c0), (1.0, c1)], false),
        ("single_above_eps", &[(0.4, c0)], true),
        ("single_at_zero", &[(0.0, c0)], false),
    ];
    let mut raw = Vec::new();
    let mut expected = Vec::new();
    let mut actual = Vec::new();
    for &(name, stops, expects_zero) in cases {
        build_cuts_into(stops, 200.0, MAX_RADIAL_RINGS, 3.0, 48.0, false, &mut raw, &mut expected);
        if expected[0] > 1e-6 {
            expected.insert(0, 0.0);
        }
        build_cuts_into(stops, 200.0, MAX_RADIAL_RINGS, 3.0, 48.0, true, &mut raw, &mut actual);
        if expects_zero {
            assert_eq!(actual[0].to_bits(), 0.0_f32.to_bits(), "case {name}");
        }
        let exp_bits: Vec<u32> = expected.iter().map(|v| v.to_bits()).collect();
        let act_bits: Vec<u32> = actual.iter().map(|v| v.to_bits()).collect();
        assert_eq!(act_bits, exp_bits, "case {name}");
    }
}
