use super::{
    ByteBatch, Cursor, TRIPLET_LUT, TT_ON_CURVE, TT_OVERLAP_SIMPLE, TT_REPEAT, TT_X_SAME_OR_POS,
    TT_X_SHORT, TT_Y_SAME_OR_POS, TT_Y_SHORT, TripletSpec, Woff2Error, decode_simple_glyph_points,
    decode_triplet, encode_delta, reconstruct_glyf_and_loca, reconstruct_hmtx,
};

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_u8(&mut self) -> u8 {
        self.next_u64() as u8
    }

    fn next_range(&mut self, bound: usize) -> usize {
        (self.next_u64() % (bound as u64)) as usize
    }
}

fn ref_decode_triplet(flag: u8, cur: &mut Cursor<'_>) -> Result<(i32, i32, bool), Woff2Error> {
    let idx = flag & 0x7F;
    let on_curve = (flag & 0x80) == 0;
    let (dx, dy) = if idx < 10 {
        let b0 = i32::from(cur.read_u8()?);
        let mag = (i32::from(idx >> 1) << 8) + b0;
        (0, if (idx & 1) == 0 { -mag } else { mag })
    } else if idx < 20 {
        let k = idx - 10;
        let b0 = i32::from(cur.read_u8()?);
        let mag = (i32::from(k >> 1) << 8) + b0;
        (if (k & 1) == 0 { -mag } else { mag }, 0)
    } else if idx < 84 {
        let k = idx - 20;
        let b0 = i32::from(cur.read_u8()?);
        let dx_mag = 1 + (i32::from((k >> 4) & 3) << 4) + (b0 >> 4);
        let dy_mag = 1 + (i32::from((k >> 2) & 3) << 4) + (b0 & 0x0F);
        (if (k & 1) == 0 { -dx_mag } else { dx_mag }, if (k & 2) == 0 { -dy_mag } else { dy_mag })
    } else if idx < 120 {
        let k = idx - 84;
        let b0 = i32::from(cur.read_u8()?);
        let b1 = i32::from(cur.read_u8()?);
        let grp = i32::from(k >> 2);
        let dx_mag = 1 + (grp / 3) * 256 + b0;
        let dy_mag = 1 + (grp % 3) * 256 + b1;
        (if (k & 1) == 0 { -dx_mag } else { dx_mag }, if (k & 2) == 0 { -dy_mag } else { dy_mag })
    } else if idx < 124 {
        let k = idx - 120;
        let b0 = i32::from(cur.read_u8()?);
        let b1 = i32::from(cur.read_u8()?);
        let b2 = i32::from(cur.read_u8()?);
        let dx_mag = (b0 << 4) | (b1 >> 4);
        let dy_mag = ((b1 & 0x0F) << 8) | b2;
        (if (k & 1) == 0 { -dx_mag } else { dx_mag }, if (k & 2) == 0 { -dy_mag } else { dy_mag })
    } else {
        let k = idx - 124;
        let b0 = i32::from(cur.read_u8()?);
        let b1 = i32::from(cur.read_u8()?);
        let b2 = i32::from(cur.read_u8()?);
        let b3 = i32::from(cur.read_u8()?);
        let dx_mag = (b0 << 8) | b1;
        let dy_mag = (b2 << 8) | b3;
        (if (k & 1) == 0 { -dx_mag } else { dx_mag }, if (k & 2) == 0 { -dy_mag } else { dy_mag })
    };
    Ok((dx, dy, on_curve))
}

fn ref_encode_points(
    points: &[(i32, i32, bool)],
    overlap_simple: bool,
) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut raw_flags = Vec::with_capacity(points.len());
    let mut x_coords = Vec::new();
    let mut y_coords = Vec::new();
    let mut prev_x = 0i32;
    let mut prev_y = 0i32;
    for (i, &(x, y, on_curve)) in points.iter().enumerate() {
        let dx = x - prev_x;
        let dy = y - prev_y;
        prev_x = x;
        prev_y = y;
        let mut f = if on_curve { TT_ON_CURVE } else { 0 };
        if i == 0 && overlap_simple {
            f |= TT_OVERLAP_SIMPLE;
        }
        if dx == 0 {
            f |= TT_X_SAME_OR_POS;
        } else if (1..=255).contains(&dx) {
            f |= TT_X_SHORT | TT_X_SAME_OR_POS;
            x_coords.push(dx as u8);
        } else if (-255..=-1).contains(&dx) {
            f |= TT_X_SHORT;
            x_coords.push((-dx) as u8);
        } else {
            x_coords.extend_from_slice(&i16::try_from(dx).unwrap().to_be_bytes());
        }
        if dy == 0 {
            f |= TT_Y_SAME_OR_POS;
        } else if (1..=255).contains(&dy) {
            f |= TT_Y_SHORT | TT_Y_SAME_OR_POS;
            y_coords.push(dy as u8);
        } else if (-255..=-1).contains(&dy) {
            f |= TT_Y_SHORT;
            y_coords.push((-dy) as u8);
        } else {
            y_coords.extend_from_slice(&i16::try_from(dy).unwrap().to_be_bytes());
        }
        raw_flags.push(f);
    }
    let mut rle = Vec::new();
    let mut i = 0usize;
    while i < raw_flags.len() {
        let flag = raw_flags[i];
        let mut run = 1usize;
        while i + run < raw_flags.len() && raw_flags[i + run] == flag && run < 256 {
            run += 1;
        }
        if run >= 3 {
            rle.extend_from_slice(&[flag | TT_REPEAT, (run - 1) as u8]);
        } else {
            rle.resize(rle.len() + run, flag);
        }
        i += run;
    }
    (rle, x_coords, y_coords)
}

fn push_255_u16(out: &mut Vec<u8>, v: u16) {
    if v < 253 {
        out.push(v as u8);
    } else if v < 506 {
        out.extend_from_slice(&[255, (v - 253) as u8]);
    } else if v < 759 {
        out.extend_from_slice(&[254, (v - 506) as u8]);
    } else {
        out.push(253);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn encode_triplet_16(dx: i32, dy: i32, on_curve: bool) -> (u8, [u8; 4]) {
    let k = u8::from(dx >= 0) | (u8::from(dy >= 0) << 1);
    let flag = (124 + k) | if on_curve { 0 } else { 0x80 };
    let ax = (dx.unsigned_abs() as u16).to_be_bytes();
    let ay = (dy.unsigned_abs() as u16).to_be_bytes();
    (flag, [ax[0], ax[1], ay[0], ay[1]])
}

fn pack_transformed_glyf(
    num_glyphs: u16,
    index_format: u16,
    n_contour: &[u8],
    n_points: &[u8],
    flags: &[u8],
    glyph_stream: &[u8],
    bbox: &[u8],
    overlap: &[u8],
) -> Vec<u8> {
    let option_flags: u16 = u16::from(!overlap.is_empty());
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&option_flags.to_be_bytes());
    out.extend_from_slice(&num_glyphs.to_be_bytes());
    out.extend_from_slice(&index_format.to_be_bytes());
    for len in [
        n_contour.len(),
        n_points.len(),
        flags.len(),
        glyph_stream.len(),
        0usize,
        bbox.len(),
        0usize,
    ] {
        out.extend_from_slice(&(len as u32).to_be_bytes());
    }
    out.extend_from_slice(n_contour);
    out.extend_from_slice(n_points);
    out.extend_from_slice(flags);
    out.extend_from_slice(glyph_stream);
    out.extend_from_slice(bbox);
    out.extend_from_slice(overlap);
    out
}

#[test]
fn triplet_lut_is_512_bytes_and_matches_reference_exhaustively() {
    assert_eq!(std::mem::size_of::<TripletSpec>(), 4);
    assert_eq!(std::mem::size_of_val(&TRIPLET_LUT), 512);
    for (idx, &spec) in TRIPLET_LUT.iter().enumerate() {
        let expected_bytes = match spec.layout() {
            0..=2 => 1,
            3 => 2,
            4 => 3,
            5 => 4,
            other => panic!("unexpected layout {other} at {idx}"),
        };
        assert_eq!(spec.n_bytes(), expected_bytes, "idx={idx}");
        assert!(spec.delta_x() <= 1024 && spec.delta_y() <= 1024, "idx={idx}");
    }

    const BOUNDARY: [u8; 8] = [0x00, 0x01, 0x0F, 0x10, 0x7F, 0x80, 0xFE, 0xFF];
    let mut payload = [0u8; 4];
    for flag in 0u8..=255 {
        let n = TRIPLET_LUT[usize::from(flag & 0x7F)].n_bytes();
        let total = 1usize << (n * 3);
        for combo in 0..total {
            for lane in 0..n {
                payload[lane] = BOUNDARY[(combo >> (lane * 3)) & 7];
            }
            let slice = &payload[..n];
            let mut c_ref = Cursor::new(slice);
            let mut c_lut = Cursor::new(slice);
            assert_eq!(decode_triplet(flag, &mut c_lut), ref_decode_triplet(flag, &mut c_ref));
            assert_eq!(c_lut.pos(), n);
            assert_eq!(c_ref.pos(), n);
        }
        for short_len in 0..n {
            let short = &payload[..short_len];
            assert_eq!(decode_triplet(flag, &mut Cursor::new(short)), Err(Woff2Error::TruncatedInput));
            assert_eq!(
                ref_decode_triplet(flag, &mut Cursor::new(short)),
                Err(Woff2Error::TruncatedInput),
            );
        }
    }
}

#[test]
fn fused_point_decode_handles_empty_deltas_and_rle_boundaries() {
    let mut rle = vec![0xAA];
    let mut xs = vec![0xBB];
    let mut ys = vec![0xCC];
    let empty_bbox = decode_simple_glyph_points(
        0,
        true,
        &mut Cursor::new(&[]),
        &mut Cursor::new(&[]),
        &mut rle,
        &mut xs,
        &mut ys,
    );
    assert_eq!(empty_bbox, Ok([0, 0, 0, 0]));
    assert!(rle.is_empty() && xs.is_empty() && ys.is_empty());

    const VALS: [i32; 9] = [-32_768, -256, -255, -1, 0, 1, 255, 256, 32_767];
    for dx in VALS {
        for dy in VALS {
            let (f, pay) = encode_triplet_16(dx, dy, true);
            let bbox = decode_simple_glyph_points(
                1,
                false,
                &mut Cursor::new(&[f]),
                &mut Cursor::new(&pay),
                &mut rle,
                &mut xs,
                &mut ys,
            )
            .unwrap();
            assert_eq!(bbox, [dx as i16, dy as i16, dx as i16, dy as i16]);
            assert_eq!((rle.clone(), xs.clone(), ys.clone()), ref_encode_points(&[(dx, dy, true)], false));
        }
    }

    for bad in [i32::MIN, -32_769, 32_768] {
        let mut scratch = Vec::new();
        assert_eq!(
            encode_delta(bad, TT_X_SHORT, TT_X_SAME_OR_POS, &mut scratch, "overflow"),
            Err(Woff2Error::InvalidTransform("overflow")),
        );
    }

    for run in [1usize, 2, 3, 4, 254, 255, 256, 257, 258, 259, 511, 512, 513] {
        for on_curve in [true, false] {
            for overlap in [false, true] {
                for wide in [false, true] {
                    let mut flags = Vec::with_capacity(run);
                    let mut gs = Vec::with_capacity(run * 4);
                    let mut pts = Vec::with_capacity(run);
                    let mut x = 0i32;
                    let mut y = 0i32;
                    for k in 0..run {
                        let dx = if wide { if (k & 1) == 0 { 300 } else { -300 } } else { 1 };
                        let dy = if wide { dx } else { 0 };
                        let (f, pay) = encode_triplet_16(dx, dy, on_curve);
                        flags.push(f);
                        gs.extend_from_slice(&pay);
                        x += dx;
                        y += dy;
                        pts.push((x, y, on_curve));
                    }
                    let got_bbox = decode_simple_glyph_points(
                        run,
                        overlap,
                        &mut Cursor::new(&flags),
                        &mut Cursor::new(&gs),
                        &mut rle,
                        &mut xs,
                        &mut ys,
                    )
                    .unwrap();
                    let (er, ex, ey) = ref_encode_points(&pts, overlap);
                    assert_eq!((&rle, &xs, &ys), (&er, &ex, &ey), "run={run} wide={wide}");
                    assert_eq!(got_bbox[0], pts.iter().map(|p| p.0).min().unwrap() as i16);
                    assert_eq!(got_bbox[2], pts.iter().map(|p| p.0).max().unwrap() as i16);
                    if !on_curve && !overlap && wide {
                        match run {
                            1 => assert_eq!(rle, [0x00]),
                            2 => assert_eq!(rle, [0x00, 0x00]),
                            3 => assert_eq!(rle, [TT_REPEAT, 2]),
                            256 => assert_eq!(rle, [TT_REPEAT, 255]),
                            257 => assert_eq!(rle, [TT_REPEAT, 255, 0x00]),
                            512 => assert_eq!(rle, [TT_REPEAT, 255, TT_REPEAT, 255]),
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn reconstruct_glyf_checks_overflow_bbox_overlap_and_size_limit() {
    for (dx, dy) in [(-32_769, 0), (32_768, 0), (0, -32_769), (0, 32_768)] {
        let (f, pay) = encode_triplet_16(dx, dy, true);
        let gs = [pay[0], pay[1], pay[2], pay[3], 0];
        let g = pack_transformed_glyf(1, 0, &1i16.to_be_bytes(), &[1], &[f], &gs, &[0; 4], &[]);
        assert_eq!(
            reconstruct_glyf_and_loca(&g, 0, 1024).err(),
            Some(Woff2Error::InvalidTransform("glyph coordinate outside i16 range")),
        );
    }

    for (x0, dx1, y0, dy1, msg) in [
        (-20_000, 40_000, 0, 0, "glyph dx delta outside i16 range"),
        (20_000, -40_000, 0, 0, "glyph dx delta outside i16 range"),
        (-32_768, 65_535, 0, 0, "glyph dx delta outside i16 range"),
        (0, 0, -20_000, 40_000, "glyph dy delta outside i16 range"),
        (0, 0, 32_767, -65_535, "glyph dy delta outside i16 range"),
    ] {
        let (f0, p0) = encode_triplet_16(x0, y0, true);
        let (f1, p1) = encode_triplet_16(dx1, dy1, true);
        let mut gs = Vec::with_capacity(9);
        gs.extend_from_slice(&p0);
        gs.extend_from_slice(&p1);
        gs.push(0);
        let g = pack_transformed_glyf(1, 0, &1i16.to_be_bytes(), &[2], &[f0, f1], &gs, &[0; 4], &[]);
        assert_eq!(
            reconstruct_glyf_and_loca(&g, 0, 1024).err(),
            Some(Woff2Error::InvalidTransform(msg)),
        );
    }

    // Explicit vs implicit bbox + empty glyph rejecting explicit bbox.
    let bad_empty = pack_transformed_glyf(1, 0, &0i16.to_be_bytes(), &[], &[], &[], &[0x80, 0, 0, 0], &[]);
    assert_eq!(
        reconstruct_glyf_and_loca(&bad_empty, 0, 1024).err(),
        Some(Woff2Error::InvalidTransform("empty glyph must not have explicit bbox")),
    );
    let mut nc = Vec::with_capacity(20);
    let mut np = Vec::with_capacity(10);
    let mut fl = Vec::with_capacity(30);
    let mut gs = Vec::with_capacity(40);
    for gid in 0..10u8 {
        nc.extend_from_slice(&1i16.to_be_bytes());
        np.push(3);
        fl.extend_from_slice(&[11, 11, 11]);
        gs.extend_from_slice(&[gid + 1, 2, 2, 0]);
    }
    let mut bb = vec![0x40u8, 0, 0, 0]; // glyph 1 has explicit bbox
    for v in [-50i16, -25, 400, 500] {
        bb.extend_from_slice(&v.to_be_bytes());
    }
    let overlap_bm = [0x81u8, 0xC0]; // glyphs 0, 7, 8, 9
    let raw = pack_transformed_glyf(10, 0, &nc, &np, &fl, &gs, &bb, &overlap_bm);
    let rg = reconstruct_glyf_and_loca(&raw, 22, 1024).unwrap();
    assert_eq!(rg.x_mins[0], 1);
    assert_eq!(rg.x_mins[1], -50);
    assert_eq!(&rg.glyf[0..10], &[0u8, 1, 0, 1, 0, 0, 0, 5, 0, 0][..]);
    let base_flag = TT_ON_CURVE | TT_X_SHORT | TT_X_SAME_OR_POS | TT_Y_SAME_OR_POS;
    for gid in 0..10usize {
        let off = usize::from(u16::from_be_bytes([rg.loca[gid * 2], rg.loca[gid * 2 + 1]])) * 2;
        let first_flag = rg.glyf[off + 14];
        let flagged = matches!(gid, 0 | 7 | 8 | 9);
        assert_eq!((first_flag & TT_OVERLAP_SIMPLE) != 0, flagged, "gid={gid}");
        if flagged {
            assert_eq!(first_flag, base_flag | TT_OVERLAP_SIMPLE);
            assert_eq!(rg.glyf[off + 15], base_flag);
            assert_eq!(rg.glyf[off + 16], base_flag);
        } else {
            assert_eq!(first_flag, base_flag | TT_REPEAT);
            assert_eq!(rg.glyf[off + 15], 2);
        }
    }

    let exact = rg.glyf.len() + rg.loca.len();
    assert!(reconstruct_glyf_and_loca(&raw, 22, exact).is_ok());
    assert_eq!(
        reconstruct_glyf_and_loca(&raw, 22, exact - 1).err(),
        Some(Woff2Error::SizeLimitExceeded { limit: exact - 1 }),
    );
}

#[test]
fn batched_loca_and_hmtx_match_across_256_byte_boundaries() {
    for ng in [1usize, 62, 63, 64, 65, 126, 127, 128, 129, 255, 256] {
        for ifmt in [0u16, 1] {
            let align = if ifmt == 0 { 2 } else { 4 };
            let stride = align;
            let mut nc = Vec::with_capacity(ng * 2);
            let mut np = Vec::new();
            let mut fl = Vec::new();
            let mut gs = Vec::new();
            let mut expected_offs = Vec::with_capacity(ng + 1);
            let mut cur_off = 0usize;
            for gid in 0..ng {
                expected_offs.push(cur_off);
                if gid % 3 == 0 {
                    nc.extend_from_slice(&0i16.to_be_bytes());
                } else {
                    nc.extend_from_slice(&1i16.to_be_bytes());
                    np.push(1);
                    fl.push(11);
                    gs.extend_from_slice(&[7, 0]);
                    cur_off += 16usize.div_ceil(align) * align;
                }
            }
            expected_offs.push(cur_off);
            let bb = vec![0u8; ng.div_ceil(32) * 4];
            let raw = pack_transformed_glyf(ng as u16, ifmt, &nc, &np, &fl, &gs, &bb, &[]);
            let rg = reconstruct_glyf_and_loca(&raw, (ng + 1) * stride, 1 << 20).unwrap();
            assert_eq!(rg.index_format, ifmt);
            for (i, &want) in expected_offs.iter().enumerate() {
                let got = if ifmt == 0 {
                    usize::from(u16::from_be_bytes([rg.loca[i * 2], rg.loca[i * 2 + 1]])) * 2
                } else {
                    u32::from_be_bytes([
                        rg.loca[i * 4],
                        rg.loca[i * 4 + 1],
                        rg.loca[i * 4 + 2],
                        rg.loca[i * 4 + 3],
                    ]) as usize
                };
                assert_eq!(got, want, "ng={ng} ifmt={ifmt} i={i}");
            }
        }
    }

    // Force short `loca` upgrade to long `loca` once `glyf.len() > 131_070`.
    let ng = 130usize;
    let mut nc = Vec::with_capacity(ng * 2);
    let mut np = Vec::new();
    let mut fl = Vec::with_capacity(ng * 600);
    let mut gs = Vec::with_capacity(ng * 2_401);
    for _ in 0..ng {
        nc.extend_from_slice(&1i16.to_be_bytes());
        push_255_u16(&mut np, 600);
        for k in 0..600usize {
            let (f, pay) = encode_triplet_16(if (k & 1) == 0 { 1 } else { -1 }, 0, true);
            fl.push(f);
            gs.extend_from_slice(&pay);
        }
        gs.push(0);
    }
    let bb = [0u8; 20];
    assert_eq!(bb.len(), ng.div_ceil(32) * 4);
    let raw = pack_transformed_glyf(ng as u16, 0, &nc, &np, &fl, &gs, &bb, &[]);
    let rg = reconstruct_glyf_and_loca(&raw, (ng + 1) * 2, 1 << 22).unwrap();
    assert_eq!(rg.index_format, 1);
    assert!(rg.glyf.len() > usize::from(u16::MAX) * 2);
    assert_eq!(rg.loca.len(), (ng + 1) * 4);
    let tail = &rg.loca[rg.loca.len() - 4..];
    let last_off = u32::from_be_bytes([tail[0], tail[1], tail[2], tail[3]]) as usize;
    assert_eq!(last_off, rg.glyf.len());

    // Batched `reconstruct_hmtx` across 256-byte flush boundaries and 4->2 byte transitions.
    let mut rng = SplitMix64(0x1234_5678_9ABC_DEF0);
    for nh in [1usize, 62, 63, 64, 65, 128, 129] {
        for mc in [0usize, 1, 2, 3, 127, 128, 129] {
            let ng = nh + mc;
            let mut hhea = [0u8; 36];
            hhea[34..36].copy_from_slice(&(nh as u16).to_be_bytes());
            let mut maxp = [0u8; 6];
            maxp[4..6].copy_from_slice(&(ng as u16).to_be_bytes());
            let x_mins: Vec<i16> = (0..ng).map(|_| rng.next_u64() as i16).collect();
            let advs: Vec<u16> = (0..nh).map(|_| rng.next_u64() as u16).collect();
            let pls: Vec<i16> = (0..nh).map(|_| rng.next_u64() as i16).collect();
            let mls: Vec<i16> = (0..mc).map(|_| rng.next_u64() as i16).collect();
            for flag in [0x01u8, 0x02, 0x03] {
                let mut data = vec![flag];
                for &a in &advs {
                    data.extend_from_slice(&a.to_be_bytes());
                }
                if (flag & 0x01) == 0 {
                    for &l in &pls {
                        data.extend_from_slice(&l.to_be_bytes());
                    }
                }
                if (flag & 0x02) == 0 {
                    for &l in &mls {
                        data.extend_from_slice(&l.to_be_bytes());
                    }
                }
                let mut want = Vec::with_capacity(nh * 4 + mc * 2);
                for i in 0..nh {
                    want.extend_from_slice(&advs[i].to_be_bytes());
                    let lsb = if (flag & 0x01) != 0 { x_mins[i] } else { pls[i] };
                    want.extend_from_slice(&lsb.to_be_bytes());
                }
                for i in 0..mc {
                    let lsb = if (flag & 0x02) != 0 { x_mins[nh + i] } else { mls[i] };
                    want.extend_from_slice(&lsb.to_be_bytes());
                }
                assert_eq!(reconstruct_hmtx(&data, &hhea, &maxp, &x_mins, want.len()), Ok(want));
            }
        }
    }

    let mut out = Vec::new();
    {
        let mut batch = ByteBatch::new(&mut out);
        batch.flush();
    }
    assert!(out.is_empty());
}

#[test]
fn fused_point_decode_matches_reference_on_10000_seeded_glyphs() {
    let mut rng = SplitMix64(0xCAFE_BABE_DEAD_BEEF);
    let mut rle = Vec::new();
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for _ in 0..10_000 {
        let count = 1 + rng.next_range(32);
        let overlap = (rng.next_u8() & 1) != 0;
        let mut flags = Vec::with_capacity(count);
        let mut gs = Vec::with_capacity(count * 4);
        let mut pts = Vec::with_capacity(count);
        let mut x = 0i32;
        let mut y = 0i32;
        for _ in 0..count {
            let mut flag = rng.next_u8();
            let mut pay = [rng.next_u8(), rng.next_u8(), rng.next_u8(), rng.next_u8()];
            let mut n = TRIPLET_LUT[usize::from(flag & 0x7F)].n_bytes();
            let (mut dx, mut dy, mut on_curve) =
                ref_decode_triplet(flag, &mut Cursor::new(&pay[..n])).unwrap();
            let in_i16 = |v: i32| v >= i32::from(i16::MIN) && v <= i32::from(i16::MAX);
            if !in_i16(x + dx) || !in_i16(y + dy) || !in_i16(dx) || !in_i16(dy) {
                let (f2, p2) = encode_triplet_16(-x / 2, -y / 2, (flag & 0x80) == 0);
                flag = f2;
                pay = p2;
                n = 4;
                (dx, dy, on_curve) = ref_decode_triplet(flag, &mut Cursor::new(&pay)).unwrap();
            }
            x += dx;
            y += dy;
            flags.push(flag);
            gs.extend_from_slice(&pay[..n]);
            pts.push((x, y, on_curve));
        }
        let got_bbox = decode_simple_glyph_points(
            count,
            overlap,
            &mut Cursor::new(&flags),
            &mut Cursor::new(&gs),
            &mut rle,
            &mut xs,
            &mut ys,
        )
        .unwrap();
        let want_bbox = [
            pts.iter().map(|p| p.0).min().unwrap() as i16,
            pts.iter().map(|p| p.1).min().unwrap() as i16,
            pts.iter().map(|p| p.0).max().unwrap() as i16,
            pts.iter().map(|p| p.1).max().unwrap() as i16,
        ];
        assert_eq!(got_bbox, want_bbox);
        let (er, ex, ey) = ref_encode_points(&pts, overlap);
        assert_eq!((&rle, &xs, &ys), (&er, &ex, &ey));
    }
}
