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
    let mut end_pts: Vec<u16> = Vec::new();
    let mut rle_flags: Vec<u8> = Vec::new();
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

            let overlap = has_overlap_bitmap
                && (overlap_bitmap[glyph_id >> 3] & (0x80u8 >> (glyph_id & 7))) != 0;
            let computed_bbox = decode_simple_glyph_points(
                total_points,
                overlap,
                &mut flags,
                &mut glyph_stream,
                &mut rle_flags,
                &mut x_coords,
                &mut y_coords,
            )?;

            let bbox = if has_bbox {
                [
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                    bbox_cursor.read_i16()?,
                ]
            } else {
                computed_bbox
            };
            x_mins.push(bbox[0]);

            let instr_len = glyph_stream.read_255_u16()?;
            let instr_bytes = instructions.read_bytes(usize::from(instr_len))?;
            // 10-byte glyph header + 2-byte instructionLength + endPts + payload slices.
            let record_len = 12
                + end_pts.len() * 2
                + instr_bytes.len()
                + rle_flags.len()
                + x_coords.len()
                + y_coords.len();
            let padded_record_len = record_len.div_ceil(align) * align;
            if glyf_out.len().saturating_add(padded_record_len).saturating_add(expected_loca)
                > max_bytes
            {
                return Err(Woff2Error::SizeLimitExceeded { limit: max_bytes });
            }
            glyf_out.reserve(padded_record_len);
            glyf_out.extend_from_slice(&contours.to_be_bytes());
            for v in bbox {
                glyf_out.extend_from_slice(&v.to_be_bytes());
            }
            for &end_pt in &end_pts {
                glyf_out.extend_from_slice(&end_pt.to_be_bytes());
            }
            glyf_out.extend_from_slice(&instr_len.to_be_bytes());
            glyf_out.extend_from_slice(instr_bytes);
            glyf_out.extend_from_slice(&rle_flags);
            glyf_out.extend_from_slice(&x_coords);
            glyf_out.extend_from_slice(&y_coords);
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
    {
        let mut batch = ByteBatch::new(&mut loca);
        if final_index_format == 0 {
            for off in offsets {
                if (off & 1) != 0 {
                    return Err(Woff2Error::InvalidTransform("unaligned short loca offset"));
                }
                let half = u16::try_from(off / 2)
                    .map_err(|_| Woff2Error::InvalidTransform("short loca offset overflow"))?;
                batch.push_array(half.to_be_bytes());
            }
        } else {
            for off in offsets {
                let off32 = u32::try_from(off)
                    .map_err(|_| Woff2Error::InvalidTransform("long loca offset overflow"))?;
                batch.push_array(off32.to_be_bytes());
            }
        }
        batch.flush();
    }

    Ok(ReconstructedGlyf {
        glyf: glyf_out,
        loca,
        index_format: final_index_format,
        x_mins,
    })
}

/// Packed W3C WOFF2 §5.2 Table 2 descriptor for one triplet flag index (`0..=127`, 4 bytes).
///
/// Bits: `0..=2` byte count (`1..=4`), `3..=5` layout (`0` y8, `1` x8, `2` x4y4, `3` x8y8,
/// `4` x12y12, `5` x16y16), `6` `x_neg`, `7` `y_neg`, `8..=18` `delta_x`, `19..=29` `delta_y`.
#[derive(Clone, Copy)]
struct TripletSpec(u32);

impl TripletSpec {
    const fn new(n_bytes: u8, layout: u8, x_neg: bool, y_neg: bool, dx: u16, dy: u16) -> Self {
        Self(
            (n_bytes as u32)
                | ((layout as u32) << 3)
                | ((x_neg as u32) << 6)
                | ((y_neg as u32) << 7)
                | ((dx as u32) << 8)
                | ((dy as u32) << 19),
        )
    }

    #[inline]
    const fn n_bytes(self) -> usize { (self.0 & 0x07) as usize }
    #[inline]
    const fn layout(self) -> u32 { (self.0 >> 3) & 0x07 }
    #[inline]
    const fn x_neg(self) -> bool { (self.0 & (1 << 6)) != 0 }
    #[inline]
    const fn y_neg(self) -> bool { (self.0 & (1 << 7)) != 0 }
    #[inline]
    const fn delta_x(self) -> i32 { ((self.0 >> 8) & 0x7FF) as i32 }
    #[inline]
    const fn delta_y(self) -> i32 { ((self.0 >> 19) & 0x7FF) as i32 }
}

const fn build_triplet_lut() -> [TripletSpec; 128] {
    let mut table = [TripletSpec(0); 128];
    let mut i = 0usize;
    while i < 128 {
        let idx = i as u16;
        table[i] = if idx < 10 {
            TripletSpec::new(1, 0, false, (idx & 1) == 0, 0, (idx >> 1) << 8)
        } else if idx < 20 {
            let k = idx - 10;
            TripletSpec::new(1, 1, (k & 1) == 0, false, (k >> 1) << 8, 0)
        } else if idx < 84 {
            let k = idx - 20;
            TripletSpec::new(
                1, 2, (k & 1) == 0, (k & 2) == 0,
                1 + (((k >> 4) & 3) << 4), 1 + (((k >> 2) & 3) << 4),
            )
        } else if idx < 120 {
            let k = idx - 84;
            let grp = k >> 2;
            TripletSpec::new(
                2, 3, (k & 1) == 0, (k & 2) == 0,
                1 + (grp / 3) * 256, 1 + (grp % 3) * 256,
            )
        } else if idx < 124 {
            let k = idx - 120;
            TripletSpec::new(3, 4, (k & 1) == 0, (k & 2) == 0, 0, 0)
        } else {
            let k = idx - 124;
            TripletSpec::new(4, 5, (k & 1) == 0, (k & 2) == 0, 0, 0)
        };
        i += 1;
    }
    table
}

/// 512-byte `.rodata` lookup table mapping WOFF2 triplet flag index (`0..=127`) to its spec.
static TRIPLET_LUT: [TripletSpec; 128] = build_triplet_lut();

/// Decodes one WOFF2 simple-glyph coordinate triplet (W3C WOFF2 §5.2 Table 2).
#[inline]
fn decode_triplet(flag: u8, glyph_stream: &mut Cursor<'_>) -> Result<(i32, i32, bool), Woff2Error> {
    let spec = TRIPLET_LUT[usize::from(flag & 0x7F)];
    let on_curve = (flag & 0x80) == 0;
    let raw = glyph_stream.read_bytes(spec.n_bytes())?;
    let (rx, ry) = match raw {
        [b0] => {
            let b0 = i32::from(*b0);
            match spec.layout() {
                0 => (0, b0),
                1 => (b0, 0),
                _ => (b0 >> 4, b0 & 0x0F),
            }
        }
        [b0, b1] => (i32::from(*b0), i32::from(*b1)),
        [b0, b1, b2] => {
            let b0 = i32::from(*b0);
            let b1 = i32::from(*b1);
            let b2 = i32::from(*b2);
            ((b0 << 4) | (b1 >> 4), ((b1 & 0x0F) << 8) | b2)
        }
        [b0, b1, b2, b3] => (
            (i32::from(*b0) << 8) | i32::from(*b1),
            (i32::from(*b2) << 8) | i32::from(*b3),
        ),
        _ => unreachable!(),
    };
    let dx_mag = spec.delta_x() + rx;
    let dy_mag = spec.delta_y() + ry;
    let dx = if spec.x_neg() { -dx_mag } else { dx_mag };
    let dy = if spec.y_neg() { -dy_mag } else { dy_mag };
    Ok((dx, dy, on_curve))
}

#[inline]
fn encode_delta(
    delta: i32,
    short_bit: u8,
    same_or_pos_bit: u8,
    coords: &mut Vec<u8>,
    overflow_msg: &'static str,
) -> Result<u8, Woff2Error> {
    if delta == 0 {
        Ok(same_or_pos_bit)
    } else if (1..=255).contains(&delta) {
        coords.push(delta as u8);
        Ok(short_bit | same_or_pos_bit)
    } else if (-255..=-1).contains(&delta) {
        coords.push((-delta) as u8);
        Ok(short_bit)
    } else {
        let d16 = i16::try_from(delta).map_err(|_| Woff2Error::InvalidTransform(overflow_msg))?;
        coords.extend_from_slice(&d16.to_be_bytes());
        Ok(0)
    }
}

#[inline]
fn flush_flag_run(out: &mut Vec<u8>, flag: u8, run_len: usize) {
    match run_len {
        0 => {}
        1 => out.push(flag),
        2 => out.extend_from_slice(&[flag, flag]),
        _ => out.extend_from_slice(&[flag | TT_REPEAT, (run_len - 1) as u8]),
    }
}

/// Decodes, validates, bounds-computes, and encodes one simple glyph's points in a single pass.
fn decode_simple_glyph_points(
    total_points: usize,
    overlap_simple: bool,
    flags: &mut Cursor<'_>,
    glyph_stream: &mut Cursor<'_>,
    rle_flags: &mut Vec<u8>,
    x_coords: &mut Vec<u8>,
    y_coords: &mut Vec<u8>,
) -> Result<[i16; 4], Woff2Error> {
    rle_flags.clear();
    x_coords.clear();
    y_coords.clear();
    if total_points == 0 {
        return Ok([0, 0, 0, 0]);
    }

    let flag_slice = flags.read_bytes(total_points)?;
    let mut x = 0i32;
    let mut y = 0i32;
    let mut x_min = i32::MAX;
    let mut y_min = i32::MAX;
    let mut x_max = i32::MIN;
    let mut y_max = i32::MIN;
    let mut run_flag = 0u8;
    let mut run_len = 0usize;

    for (i, &flag) in flag_slice.iter().enumerate() {
        let (dx, dy, on_curve) = decode_triplet(flag, glyph_stream)?;
        // `x`/`y` stay in `i16` and `dx`/`dy` in `-65_535..=65_535`, so `i32` cannot overflow.
        x += dx;
        y += dy;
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

        let mut f = if on_curve { TT_ON_CURVE } else { 0 };
        if i == 0 && overlap_simple {
            f |= TT_OVERLAP_SIMPLE;
        }
        f |= encode_delta(dx, TT_X_SHORT, TT_X_SAME_OR_POS, x_coords, "glyph dx delta outside i16 range")?;
        f |= encode_delta(dy, TT_Y_SHORT, TT_Y_SAME_OR_POS, y_coords, "glyph dy delta outside i16 range")?;

        if run_len > 0 && f == run_flag && run_len < 256 {
            run_len += 1;
        } else {
            flush_flag_run(rle_flags, run_flag, run_len);
            run_flag = f;
            run_len = 1;
        }
    }
    flush_flag_run(rle_flags, run_flag, run_len);
    Ok([x_min as i16, y_min as i16, x_max as i16, y_max as i16])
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
    {
        let mut batch = ByteBatch::new(&mut out);
        if let Some(lsbs) = prop_lsbs {
            for (adv, lsb) in advances.chunks_exact(2).zip(lsbs.chunks_exact(2)) {
                batch.push_array([adv[0], adv[1], lsb[0], lsb[1]]);
            }
        } else {
            for (adv, &lsb) in advances.chunks_exact(2).zip(&x_mins[..num_h_metrics]) {
                let lsb_be = lsb.to_be_bytes();
                batch.push_array([adv[0], adv[1], lsb_be[0], lsb_be[1]]);
            }
        }
        if let Some(lsbs) = mono_lsbs {
            batch.push_slice(lsbs);
        } else {
            for &lsb in &x_mins[num_h_metrics..num_glyphs] {
                batch.push_array(lsb.to_be_bytes());
            }
            batch.flush();
        }
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(out)
}

/// Accumulates short big-endian writes in a 256-byte stack buffer before flushing to a `Vec<u8>`.
struct ByteBatch<'a> {
    out: &'a mut Vec<u8>,
    buf: [u8; 256],
    len: usize,
}

impl<'a> ByteBatch<'a> {
    #[inline]
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, buf: [0u8; 256], len: 0 }
    }

    #[inline]
    fn push_array<const N: usize>(&mut self, bytes: [u8; N]) {
        debug_assert!(N <= self.buf.len());
        if self.len + N > self.buf.len() {
            self.flush();
        }
        self.buf[self.len..self.len + N].copy_from_slice(&bytes);
        self.len += N;
    }

    #[inline]
    fn push_slice(&mut self, bytes: &[u8]) {
        self.flush();
        self.out.extend_from_slice(bytes);
    }

    #[inline]
    fn flush(&mut self) {
        if self.len != 0 {
            self.out.extend_from_slice(&self.buf[..self.len]);
            self.len = 0;
        }
    }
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

#[cfg(test)]
#[path = "glyf_fast_tests.rs"]
mod glyf_fast_tests;
