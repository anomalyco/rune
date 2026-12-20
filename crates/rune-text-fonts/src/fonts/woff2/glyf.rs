//! WOFF2 transformed `glyf`/`loca` and `hmtx` table reconstruction (W3C WOFF2 §5.1–§5.4).

use super::{Cursor, Woff2Error};

/// Maximum points allowed in a single reconstructed simple glyph (TrueType `endPtsOfContours` is `u16`).
const MAX_GLYPH_POINTS: usize = 65_535;
/// Maximum component records allowed in a single composite glyph (guards against malformed loops).
const MAX_COMPOSITE_COMPONENTS: usize = 4_096;

/// TrueType simple glyph point flags.
const TT_ON_CURVE: u8 = 0x01;
const TT_X_SHORT: u8 = 0x02;
const TT_Y_SHORT: u8 = 0x04;
const TT_REPEAT: u8 = 0x08;
const TT_X_SAME_OR_POS: u8 = 0x10;
const TT_Y_SAME_OR_POS: u8 = 0x20;
const TT_OVERLAP_SIMPLE: u8 = 0x40;

/// TrueType composite glyph component flags.
const COMP_ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const COMP_WE_HAVE_A_SCALE: u16 = 0x0008;
const COMP_MORE_COMPONENTS: u16 = 0x0020;
const COMP_WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const COMP_WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const COMP_WE_HAVE_INSTRUCTIONS: u16 = 0x0100;

/// Output of reconstructing a WOFF2-transformed `glyf` + `loca` pair.
pub struct ReconstructedGlyf {
    pub glyf: Vec<u8>,
    pub loca: Vec<u8>,
    pub index_format: u16,
    pub x_mins: Vec<i16>,
}

/// Reconstructs standard SFNT `glyf` and `loca` tables from a WOFF2-transformed `glyf` stream.
pub fn reconstruct_glyf_and_loca(
    data: &[u8],
    expected_loca_len: usize,
    max_bytes: usize,
) -> Result<ReconstructedGlyf, Woff2Error> {
    let mut header = Cursor::new(data);
    let reserved = header.read_u16()?;
    if reserved != 0 {
        return Err(Woff2Error::InvalidTransform("non-zero reserved field in transformed glyf"));
    }
    let option_flags = header.read_u16()?;
    if option_flags & !0x0001 != 0 {
        return Err(Woff2Error::InvalidTransform("unsupported optionFlags in transformed glyf"));
    }
    let has_overlap_bitmap = (option_flags & 0x0001) != 0;
    let num_glyphs = header.read_u16()? as usize;
    if num_glyphs == 0 {
        return Err(Woff2Error::InvalidTransform("transformed glyf has zero glyphs"));
    }
    let index_format = header.read_u16()?;
    if index_format > 1 {
        return Err(Woff2Error::InvalidTransform("invalid indexFormat in transformed glyf"));
    }
    let expected_loca = (num_glyphs + 1) * if index_format == 0 { 2 } else { 4 };
    if expected_loca_len != 0 && expected_loca_len != expected_loca {
        return Err(Woff2Error::InvalidTransform("loca origLength disagrees with glyf numGlyphs/indexFormat"));
    }
    if expected_loca > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }

    let n_contour_size = header.read_u32()? as usize;
    let n_points_size = header.read_u32()? as usize;
    let flag_size = header.read_u32()? as usize;
    let glyph_size = header.read_u32()? as usize;
    let composite_size = header.read_u32()? as usize;
    let bbox_size = header.read_u32()? as usize;
    let instruction_size = header.read_u32()? as usize;

    let mut n_contour = Cursor::new(header.read_bytes(n_contour_size)?);
    let mut n_points = Cursor::new(header.read_bytes(n_points_size)?);
    let mut flags = Cursor::new(header.read_bytes(flag_size)?);
    let mut glyph_stream = Cursor::new(header.read_bytes(glyph_size)?);
    let mut composite = Cursor::new(header.read_bytes(composite_size)?);
    let bbox_bytes = header.read_bytes(bbox_size)?;
    let mut instructions = Cursor::new(header.read_bytes(instruction_size)?);

    let overlap_bitmap: &[u8] = if has_overlap_bitmap {
        let len = num_glyphs.div_ceil(8);
        header.read_bytes(len)?
    } else {
        &[]
    };

    let bitmap_len = num_glyphs.div_ceil(32) * 4;
    if bbox_bytes.len() < bitmap_len {
        return Err(Woff2Error::InvalidTransform("bboxStream shorter than bboxBitmap"));
    }
    let bbox_bitmap = &bbox_bytes[..bitmap_len];
    let mut bbox_cursor = Cursor::new(&bbox_bytes[bitmap_len..]);

    let align = if index_format == 0 { 2 } else { 4 };
    let mut glyf_out = Vec::with_capacity(
        data.len().min(256 * 1024).min(max_bytes.saturating_sub(expected_loca)),
    );
    let mut offsets: Vec<usize> = Vec::with_capacity(num_glyphs + 1);
    let mut x_mins: Vec<i16> = Vec::with_capacity(num_glyphs);
    let mut points: Vec<(i32, i32, bool)> = Vec::new();
    let mut end_pts: Vec<u16> = Vec::new();
    let mut tt_flags: Vec<u8> = Vec::new();
    let mut x_coords: Vec<u8> = Vec::new();
    let mut y_coords: Vec<u8> = Vec::new();

    for glyph_id in 0..num_glyphs {
        offsets.push(glyf_out.len());
        let contours = n_contour.read_i16()?;
        let has_bbox = (bbox_bitmap[glyph_id >> 3] & (0x80u8 >> (glyph_id & 7))) != 0;

        if contours == 0 {
            if has_bbox {
                return Err(Woff2Error::InvalidTransform("empty glyph must not have explicit bbox"));
            }
            x_mins.push(0);
            continue;
        }

        if contours > 0 {
            let contour_count = contours as usize;
            end_pts.clear();
            let mut total_points: usize = 0;
            for _ in 0..contour_count {
                let count = n_points.read_255_u16()? as usize;
                if count == 0 {
                    return Err(Woff2Error::InvalidTransform("empty contour in simple glyph"));
                }
                total_points = total_points
                    .checked_add(count)
                    .ok_or(Woff2Error::InvalidTransform("glyph point count overflow"))?;
                if total_points > MAX_GLYPH_POINTS {
                    return Err(Woff2Error::InvalidTransform("invalid simple glyph point count"));
                }
                end_pts.push((total_points - 1) as u16);
            }

            points.clear();
            let mut x: i32 = 0;
            let mut y: i32 = 0;
            let mut x_min: i32 = i32::MAX;
            let mut y_min: i32 = i32::MAX;
            let mut x_max: i32 = i32::MIN;
            let mut y_max: i32 = i32::MIN;
            for _ in 0..total_points {
                let flag = flags.read_u8()?;
                let (dx, dy, on_curve) = decode_triplet(flag, &mut glyph_stream)?;
                x = x.checked_add(dx).ok_or(Woff2Error::InvalidTransform("glyph x coordinate overflow"))?;
                y = y.checked_add(dy).ok_or(Woff2Error::InvalidTransform("glyph y coordinate overflow"))?;
                if x < i32::from(i16::MIN)
                    || x > i32::from(i16::MAX)
                    || y < i32::from(i16::MIN)
                    || y > i32::from(i16::MAX)
                {
                    return Err(Woff2Error::InvalidTransform("glyph coordinate outside i16 range"));
                }
                x_min = x_min.min(x);
                y_min = y_min.min(y);
                x_max = x_max.max(x);
                y_max = y_max.max(y);
                points.push((x, y, on_curve));
            }

            let bbox = if has_bbox {
                [
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                ]
            } else {
                [x_min as i16, y_min as i16, x_max as i16, y_max as i16]
            };
            x_mins.push(bbox[0]);

            let instr_len = glyph_stream.read_255_u16()? as usize;
            let instr_bytes = instructions.read_bytes(instr_len)?;
            let overlap = has_overlap_bitmap
                && (overlap_bitmap[glyph_id >> 3] & (0x80u8 >> (glyph_id & 7))) != 0;

            encode_simple_glyph(
                &mut glyf_out,
                contours,
                bbox,
                &end_pts,
                instr_bytes,
                &points,
                overlap,
                &mut tt_flags,
                &mut x_coords,
                &mut y_coords,
            )?;
            pad_to(&mut glyf_out, align);
        } else if contours == -1 {
            if !has_bbox {
                return Err(Woff2Error::InvalidTransform("composite glyph missing explicit bbox"));
            }
            let bbox = [
                bbox_cursor.read_i16()?,
                bbox_cursor.read_i16()?,
                bbox_cursor.read_i16()?,
                bbox_cursor.read_i16()?,
            ];
            x_mins.push(bbox[0]);

            glyf_out.extend_from_slice(&(-1i16).to_be_bytes());
            for v in bbox {
                glyf_out.extend_from_slice(&v.to_be_bytes());
            }

            let mut have_instructions = false;
            let mut comp_count = 0usize;
            loop {
                comp_count += 1;
                if comp_count > MAX_COMPOSITE_COMPONENTS {
                    return Err(Woff2Error::InvalidTransform("composite glyph exceeds component limit"));
                }
                let comp_flags = composite.read_u16()?;
                let glyph_index = composite.read_u16()?;
                if (comp_flags & COMP_WE_HAVE_INSTRUCTIONS) != 0 {
                    have_instructions = true;
                }
                let arg_bytes = if (comp_flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 { 4 } else { 2 };
                let scale_bytes = if (comp_flags & COMP_WE_HAVE_A_SCALE) != 0 {
                    2
                } else if (comp_flags & COMP_WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                    4
                } else if (comp_flags & COMP_WE_HAVE_A_TWO_BY_TWO) != 0 {
                    8
                } else {
                    0
                };
                let payload = composite.read_bytes(arg_bytes + scale_bytes)?;
                glyf_out.extend_from_slice(&comp_flags.to_be_bytes());
                glyf_out.extend_from_slice(&glyph_index.to_be_bytes());
                glyf_out.extend_from_slice(payload);

                if (comp_flags & COMP_MORE_COMPONENTS) == 0 {
                    break;
                }
            }

            if have_instructions {
                let instr_len = glyph_stream.read_255_u16()? as usize;
                let instr_bytes = instructions.read_bytes(instr_len)?;
                let instr_u16 = u16::try_from(instr_len)
                    .map_err(|_| Woff2Error::InvalidTransform("composite instruction length overflow"))?;
                glyf_out.extend_from_slice(&instr_u16.to_be_bytes());
                glyf_out.extend_from_slice(instr_bytes);
            }
            pad_to(&mut glyf_out, align);
        } else {
            return Err(Woff2Error::InvalidTransform("invalid negative contour count"));
        }

        if glyf_out.len().saturating_add(expected_loca) > max_bytes {
            return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
        }
    }

    offsets.push(glyf_out.len());

    // Upgrade short loca to long loca only if re-encoded glyf exceeded 131,070 bytes.
    let final_index_format = if index_format == 0 && glyf_out.len() > usize::from(u16::MAX) * 2 {
        1u16
    } else {
        index_format
    };
    let loca_len = offsets.len() * if final_index_format == 0 { 2 } else { 4 };
    if glyf_out.len().saturating_add(loca_len) > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }
    let mut loca = Vec::with_capacity(loca_len);
    if final_index_format == 0 {
        for off in offsets {
            if (off & 1) != 0 {
                return Err(Woff2Error::InvalidTransform("unaligned short loca offset"));
            }
            let half = u16::try_from(off / 2)
                .map_err(|_| Woff2Error::InvalidTransform("short loca offset overflow"))?;
            loca.extend_from_slice(&half.to_be_bytes());
        }
    } else {
        for off in offsets {
            let off32 = u32::try_from(off)
                .map_err(|_| Woff2Error::InvalidTransform("long loca offset overflow"))?;
            loca.extend_from_slice(&off32.to_be_bytes());
        }
    }

    Ok(ReconstructedGlyf {
        glyf: glyf_out,
        loca,
        index_format: final_index_format,
        x_mins,
    })
}

/// Decodes one WOFF2 simple-glyph coordinate triplet (W3C WOFF2 §5.2 Table 2).
fn decode_triplet(flag: u8, glyph_stream: &mut Cursor<'_>) -> Result<(i32, i32, bool), Woff2Error> {
    let idx = flag & 0x7F;
    let on_curve = (flag & 0x80) == 0;
    let (dx, dy) = if idx < 10 {
        let b0 = i32::from(glyph_stream.read_u8()?);
        let mag = (i32::from(idx >> 1) << 8) + b0;
        (0, if (idx & 1) == 0 { -mag } else { mag })
    } else if idx < 20 {
        let k = idx - 10;
        let b0 = i32::from(glyph_stream.read_u8()?);
        let mag = (i32::from(k >> 1) << 8) + b0;
        (if (k & 1) == 0 { -mag } else { mag }, 0)
    } else if idx < 84 {
        let k = idx - 20;
        let b0 = i32::from(glyph_stream.read_u8()?);
        let dx_mag = 1 + (i32::from((k >> 4) & 3) << 4) + (b0 >> 4);
        let dy_mag = 1 + (i32::from((k >> 2) & 3) << 4) + (b0 & 0x0F);
        (
            if (k & 1) == 0 { -dx_mag } else { dx_mag },
            if (k & 2) == 0 { -dy_mag } else { dy_mag },
        )
    } else if idx < 120 {
        let k = idx - 84;
        let b0 = i32::from(glyph_stream.read_u8()?);
        let b1 = i32::from(glyph_stream.read_u8()?);
        let grp = i32::from(k >> 2);
        let dx_mag = 1 + (grp / 3) * 256 + b0;
        let dy_mag = 1 + (grp % 3) * 256 + b1;
        (
            if (k & 1) == 0 { -dx_mag } else { dx_mag },
            if (k & 2) == 0 { -dy_mag } else { dy_mag },
        )
    } else if idx < 124 {
        let k = idx - 120;
        let b0 = i32::from(glyph_stream.read_u8()?);
        let b1 = i32::from(glyph_stream.read_u8()?);
        let b2 = i32::from(glyph_stream.read_u8()?);
        let dx_mag = (b0 << 4) | (b1 >> 4);
        let dy_mag = ((b1 & 0x0F) << 8) | b2;
        (
            if (k & 1) == 0 { -dx_mag } else { dx_mag },
            if (k & 2) == 0 { -dy_mag } else { dy_mag },
        )
    } else {
        let k = idx - 124;
        let b0 = i32::from(glyph_stream.read_u8()?);
        let b1 = i32::from(glyph_stream.read_u8()?);
        let b2 = i32::from(glyph_stream.read_u8()?);
        let b3 = i32::from(glyph_stream.read_u8()?);
        let dx_mag = (b0 << 8) | b1;
        let dy_mag = (b2 << 8) | b3;
        (
            if (k & 1) == 0 { -dx_mag } else { dx_mag },
            if (k & 2) == 0 { -dy_mag } else { dy_mag },
        )
    };
    Ok((dx, dy, on_curve))
}

#[allow(clippy::too_many_arguments)]
fn encode_simple_glyph(
    out: &mut Vec<u8>,
    contours: i16,
    bbox: [i16; 4],
    end_pts: &[u16],
    instructions: &[u8],
    points: &[(i32, i32, bool)],
    overlap_simple: bool,
    tt_flags: &mut Vec<u8>,
    x_coords: &mut Vec<u8>,
    y_coords: &mut Vec<u8>,
) -> Result<(), Woff2Error> {
    let instr_u16 = u16::try_from(instructions.len())
        .map_err(|_| Woff2Error::InvalidTransform("simple glyph instruction length overflow"))?;
    out.extend_from_slice(&contours.to_be_bytes());
    for v in bbox {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for &end_pt in end_pts {
        out.extend_from_slice(&end_pt.to_be_bytes());
    }
    out.extend_from_slice(&instr_u16.to_be_bytes());
    out.extend_from_slice(instructions);

    tt_flags.clear();
    x_coords.clear();
    y_coords.clear();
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
            let dx16 = i16::try_from(dx)
                .map_err(|_| Woff2Error::InvalidTransform("glyph dx delta outside i16 range"))?;
            x_coords.extend_from_slice(&dx16.to_be_bytes());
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
            let dy16 = i16::try_from(dy)
                .map_err(|_| Woff2Error::InvalidTransform("glyph dy delta outside i16 range"))?;
            y_coords.extend_from_slice(&dy16.to_be_bytes());
        }
        tt_flags.push(f);
    }

    // Run-length encode repeated TrueType flags to keep `glyf` compact.
    let mut i = 0;
    while i < tt_flags.len() {
        let flag = tt_flags[i];
        let mut run = 1usize;
        while i + run < tt_flags.len() && tt_flags[i + run] == flag && run < 256 {
            run += 1;
        }
        if run >= 3 {
            out.push(flag | TT_REPEAT);
            out.push((run - 1) as u8);
        } else {
            for _ in 0..run {
                out.push(flag);
            }
        }
        i += run;
    }
    out.extend_from_slice(x_coords);
    out.extend_from_slice(y_coords);
    Ok(())
}

/// Extracts per-glyph `xMin` values from untransformed `glyf` and `loca` tables (needed when a
/// WOFF2 transforms `hmtx` while leaving `glyf` untransformed).
pub fn extract_untransformed_xmins(
    glyf: &[u8],
    loca: &[u8],
    num_glyphs: usize,
    index_format: u16,
) -> Result<Vec<i16>, Woff2Error> {
    if index_format > 1 {
        return Err(Woff2Error::InvalidTransform("invalid head.indexToLocFormat for hmtx"));
    }
    let stride = if index_format == 0 { 2 } else { 4 };
    let need = (num_glyphs + 1) * stride;
    if loca.len() < need {
        return Err(Woff2Error::InvalidTransform("loca table too short for numGlyphs"));
    }
    let read_off = |g: usize| -> usize {
        let pos = g * stride;
        if index_format == 0 {
            usize::from(u16::from_be_bytes([loca[pos], loca[pos + 1]])) * 2
        } else {
            u32::from_be_bytes([loca[pos], loca[pos + 1], loca[pos + 2], loca[pos + 3]]) as usize
        }
    };
    let mut x_mins = Vec::with_capacity(num_glyphs);
    for g in 0..num_glyphs {
        let start = read_off(g);
        let end = read_off(g + 1);
        if start > end || end > glyf.len() {
            return Err(Woff2Error::InvalidTransform("loca offset out of glyf bounds"));
        }
        if start == end {
            x_mins.push(0);
        } else {
            if end - start < 10 {
                return Err(Woff2Error::InvalidTransform("glyf entry shorter than 10-byte header"));
            }
            x_mins.push(i16::from_be_bytes([glyf[start + 2], glyf[start + 3]]));
        }
    }
    Ok(x_mins)
}

/// Reconstructs a standard SFNT `hmtx` table from a WOFF2-transformed `hmtx` stream (W3C WOFF2 §5.4).
pub fn reconstruct_hmtx(
    data: &[u8],
    hhea: &[u8],
    maxp: &[u8],
    x_mins: &[i16],
    max_bytes: usize,
) -> Result<Vec<u8>, Woff2Error> {
    if hhea.len() < 36 {
        return Err(Woff2Error::InvalidTransform("hhea table shorter than 36 bytes"));
    }
    if maxp.len() < 6 {
        return Err(Woff2Error::InvalidTransform("maxp table shorter than 6 bytes"));
    }
    let num_h_metrics = usize::from(u16::from_be_bytes([hhea[34], hhea[35]]));
    let num_glyphs = usize::from(u16::from_be_bytes([maxp[4], maxp[5]]));
    if num_h_metrics == 0 || num_h_metrics > num_glyphs {
        return Err(Woff2Error::InvalidTransform("invalid hhea.numberOfHMetrics"));
    }
    if x_mins.len() != num_glyphs {
        return Err(Woff2Error::InvalidTransform("glyf numGlyphs disagrees with maxp.numGlyphs"));
    }

    let mut cur = Cursor::new(data);
    let flags = cur.read_u8()?;
    if (flags & !0x03) != 0 || flags == 0 {
        return Err(Woff2Error::InvalidTransform("invalid transformed hmtx flags"));
    }
    let proportional_from_xmin = (flags & 0x01) != 0;
    let monospace_from_xmin = (flags & 0x02) != 0;

    let mono_count = num_glyphs - num_h_metrics;
    let prop_bytes = num_h_metrics
        .checked_mul(2)
        .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
    let mono_bytes = mono_count
        .checked_mul(2)
        .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
    let out_len = prop_bytes
        .checked_mul(2)
        .and_then(|v| v.checked_add(mono_bytes))
        .ok_or(Woff2Error::SizeLimitExceeded { limit: max_bytes })?;
    if out_len > max_bytes {
        return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
    }

    // Borrow the big-endian slices directly from `data` to validate exact length before the
    // single output allocation and eliminate intermediate `Vec` copies.
    let advances = cur.read_bytes(prop_bytes)?;
    let prop_lsbs = if proportional_from_xmin {
        None
    } else {
        Some(cur.read_bytes(prop_bytes)?)
    };
    let mono_lsbs = if monospace_from_xmin {
        None
    } else {
        Some(cur.read_bytes(mono_bytes)?)
    };

    if cur.remaining() != 0 {
        return Err(Woff2Error::InvalidTransform("trailing bytes in transformed hmtx"));
    }

    let mut out = Vec::with_capacity(out_len);
    if let Some(lsbs) = prop_lsbs {
        for (adv, lsb) in advances.chunks_exact(2).zip(lsbs.chunks_exact(2)) {
            out.extend_from_slice(&[adv[0], adv[1], lsb[0], lsb[1]]);
        }
    } else {
        for (adv, &lsb) in advances.chunks_exact(2).zip(&x_mins[..num_h_metrics]) {
            let lsb_be = lsb.to_be_bytes();
            out.extend_from_slice(&[adv[0], adv[1], lsb_be[0], lsb_be[1]]);
        }
    }
    if let Some(lsbs) = mono_lsbs {
        out.extend_from_slice(lsbs);
    } else {
        for &lsb in &x_mins[num_h_metrics..num_glyphs] {
            out.extend_from_slice(&lsb.to_be_bytes());
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}

#[inline]
fn pad_to(buf: &mut Vec<u8>, align: usize) {
    let rem = buf.len() % align;
    if rem != 0 {
        buf.resize(buf.len() + (align - rem), 0);
    }
}

#[cfg(test)]
mod tests {
    use super::{Woff2Error, reconstruct_hmtx};

    fn make_hhea(num_h_metrics: u16) -> [u8; 36] {
        let mut buf = [0u8; 36];
        buf[34..36].copy_from_slice(&num_h_metrics.to_be_bytes());
        buf
    }

    fn make_maxp(num_glyphs: u16) -> [u8; 6] {
        let mut buf = [0u8; 6];
        buf[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
        buf
    }

    fn pack_pairs(advances: &[u16], lsbs: &[i16], mono: &[i16]) -> Vec<u8> {
        let mut out = Vec::new();
        for (&adv, &lsb) in advances.iter().zip(lsbs) {
            out.extend_from_slice(&adv.to_be_bytes());
            out.extend_from_slice(&lsb.to_be_bytes());
        }
        for &lsb in mono {
            out.extend_from_slice(&lsb.to_be_bytes());
        }
        out
    }

    #[test]
    fn reconstruct_hmtx_matches_expected_across_flag_combos() {
        let hhea = make_hhea(3);
        let maxp = make_maxp(5);
        let x_mins: [i16; 5] = [10, -250, i16::MAX, -1, i16::MIN];
        let advances: [u16; 3] = [600, 0, u16::MAX];
        let stream_prop: [i16; 3] = [-12, 340, 0];
        let stream_mono: [i16; 2] = [77, -888];

        let mut data_01 = vec![0x01u8];
        for &adv in &advances {
            data_01.extend_from_slice(&adv.to_be_bytes());
        }
        for &lsb in &stream_mono {
            data_01.extend_from_slice(&lsb.to_be_bytes());
        }

        let mut data_02 = vec![0x02u8];
        for &adv in &advances {
            data_02.extend_from_slice(&adv.to_be_bytes());
        }
        for &lsb in &stream_prop {
            data_02.extend_from_slice(&lsb.to_be_bytes());
        }

        let mut data_03 = vec![0x03u8];
        for &adv in &advances {
            data_03.extend_from_slice(&adv.to_be_bytes());
        }

        assert_eq!(
            reconstruct_hmtx(&data_01, &hhea, &maxp, &x_mins, 16),
            Ok(pack_pairs(&advances, &x_mins[..3], &stream_mono)),
        );
        assert_eq!(
            reconstruct_hmtx(&data_02, &hhea, &maxp, &x_mins, 16),
            Ok(pack_pairs(&advances, &stream_prop, &x_mins[3..5])),
        );
        assert_eq!(
            reconstruct_hmtx(&data_03, &hhea, &maxp, &x_mins, 16),
            Ok(pack_pairs(&advances, &x_mins[..3], &x_mins[3..5])),
        );

        let hhea2 = make_hhea(2);
        let maxp2 = make_maxp(2);
        let x2: [i16; 2] = [4, -9];
        let adv2: [u16; 2] = [500, 600];
        let mut d01_eq = vec![0x01u8];
        d01_eq.extend_from_slice(&adv2[0].to_be_bytes());
        d01_eq.extend_from_slice(&adv2[1].to_be_bytes());
        let mut d02_eq = vec![0x02u8];
        d02_eq.extend_from_slice(&adv2[0].to_be_bytes());
        d02_eq.extend_from_slice(&adv2[1].to_be_bytes());
        d02_eq.extend_from_slice(&15i16.to_be_bytes());
        d02_eq.extend_from_slice(&(-20i16).to_be_bytes());
        let mut d03_eq = d01_eq.clone();
        d03_eq[0] = 0x03;

        assert_eq!(
            reconstruct_hmtx(&d01_eq, &hhea2, &maxp2, &x2, 8),
            Ok(pack_pairs(&adv2, &x2, &[])),
        );
        assert_eq!(
            reconstruct_hmtx(&d02_eq, &hhea2, &maxp2, &x2, 8),
            Ok(pack_pairs(&adv2, &[15, -20], &[])),
        );
        assert_eq!(
            reconstruct_hmtx(&d03_eq, &hhea2, &maxp2, &x2, 8),
            Ok(pack_pairs(&adv2, &x2, &[])),
        );
    }

    #[test]
    fn reconstruct_hmtx_rejects_invalid_flags_bounds_and_lengths() {
        let hhea = make_hhea(2);
        let maxp = make_maxp(3);
        let x_mins: [i16; 3] = [1, 2, 3];

        assert_eq!(
            reconstruct_hmtx(&[0x03], &[0u8; 35], &maxp, &x_mins, 64),
            Err(Woff2Error::InvalidTransform("hhea table shorter than 36 bytes")),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x03], &hhea, &[0u8; 5], &x_mins, 64),
            Err(Woff2Error::InvalidTransform("maxp table shorter than 6 bytes")),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x03], &make_hhea(0), &maxp, &x_mins, 64),
            Err(Woff2Error::InvalidTransform("invalid hhea.numberOfHMetrics")),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x03], &make_hhea(4), &maxp, &x_mins, 64),
            Err(Woff2Error::InvalidTransform("invalid hhea.numberOfHMetrics")),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x03], &hhea, &maxp, &[1, 2], 64),
            Err(Woff2Error::InvalidTransform("glyf numGlyphs disagrees with maxp.numGlyphs")),
        );
        assert_eq!(
            reconstruct_hmtx(&[], &hhea, &maxp, &x_mins, 64),
            Err(Woff2Error::TruncatedInput),
        );
        for bad_flags in [0x00u8, 0x04, 0x05, 0x80, 0xFF] {
            assert_eq!(
                reconstruct_hmtx(&[bad_flags, 0, 0, 0, 0], &hhea, &maxp, &x_mins, 64),
                Err(Woff2Error::InvalidTransform("invalid transformed hmtx flags")),
            );
        }

        // Size-limit check runs before reading table slices (even on truncated payload).
        assert_eq!(
            reconstruct_hmtx(&[0x03], &hhea, &maxp, &x_mins, 9),
            Err(Woff2Error::SizeLimitExceeded { limit: 9 }),
        );

        assert_eq!(
            reconstruct_hmtx(&[0x03, 0, 1, 0], &hhea, &maxp, &x_mins, 10),
            Err(Woff2Error::TruncatedInput),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x02, 0, 1, 0, 2, 0, 3, 0], &hhea, &maxp, &x_mins, 10),
            Err(Woff2Error::TruncatedInput),
        );
        assert_eq!(
            reconstruct_hmtx(&[0x01, 0, 1, 0, 2, 0], &hhea, &maxp, &x_mins, 10),
            Err(Woff2Error::TruncatedInput),
        );

        let trailing: [&[u8]; 3] = [
            &[0x01, 0, 1, 0, 2, 0, 3, 0xEE],
            &[0x02, 0, 1, 0, 2, 0, 3, 0, 4, 0xEE],
            &[0x03, 0, 1, 0, 2, 0xEE],
        ];
        for data in trailing {
            assert_eq!(
                reconstruct_hmtx(data, &hhea, &maxp, &x_mins, 10),
                Err(Woff2Error::InvalidTransform("trailing bytes in transformed hmtx")),
            );
        }
    }
}
