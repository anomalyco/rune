use crate::be::{
    Cursor, F2Dot14, GlyphId, Tag, i16_at, round_f32_to_i32, slice_at, tags, try_reserve,
    try_resize_fill, u16_at, u32_at,
};
use crate::error::FontError;
use crate::glyf::{GlyphScratch, MAX_COMPOSITE_DEPTH};
use crate::gvar::{Gvar, GvarInput, PHANTOM_POINTS, Point};
#[cfg(all(
    feature = "autohint",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
use crate::hint::autohint;
use crate::hint::math::{F26Dot6, Point26, PointI32, mul_16dot16, scale_funit};
use crate::hint::state::{MAX_INSTRUCTIONS, Vm};
use crate::hint::zone::{DefTable, ON_CURVE, ProgramKind};
use crate::hint::{HintError, HintInstance, HintMode, HintScratch, copy_into};
use crate::hvar::Hvar;
use crate::metrics::{Head, Hhea, Hmtx, Vmtx};
use crate::outline::{GlyphMetrics, OutlineSink, compute_bbox, emit_contours, outline_glyph_scaled_dyn};
use crate::sfnt::{FontRef, TableRecord};
use crate::var::has_non_zero_coords;

const X_SHORT_VECTOR: u8 = 0x02;
const Y_SHORT_VECTOR: u8 = 0x04;
const REPEAT_FLAG: u8 = 0x08;
const X_IS_SAME_OR_POSITIVE: u8 = 0x10;
const Y_IS_SAME_OR_POSITIVE: u8 = 0x20;

/// Emits a glyph outline in scaled pixel coordinates (`ppem`, y-up) hinted with `instance`.
///
/// Falls back to scaled unhinted outlines when `instance.mode()` is [`HintMode::None`] or when
/// the font carries `CFF `/`CFF2` outlines instead of TrueType `glyf`.
pub fn outline_glyph_hinted(
    font: &FontRef<'_>,
    instance: &HintInstance,
    gid: GlyphId,
    scratch: &mut GlyphScratch,
    sink: &mut dyn OutlineSink,
) -> Result<GlyphMetrics, HintError> {
    #[cfg(all(
        feature = "autohint",
        not(all(target_arch = "wasm32", target_os = "unknown"))
    ))]
    if let Some(metrics) = instance.autohint_metrics() {
        return autohint::outline_glyph_autohinted(
            font,
            instance.ppem(),
            instance.units_per_em(),
            instance.coords(),
            metrics,
            gid,
            scratch,
            sink,
        );
    }
    if !instance.has_glyf || instance.effective_mode() == HintMode::None {
        let scale = instance.ppem() / instance.units_per_em().max(1) as f32;
        return outline_glyph_scaled_dyn(font, gid, instance.coords(), scale, scratch, sink)
            .map_err(HintError::Font);
    }
    scratch.hint.reset();
    let mut loader = HintLoader::from_font(font, instance)?;
    loader.load_glyph(gid, 0, scratch)?;
    let x_shift = loader.phantom[0].x;
    if x_shift != F26Dot6::ZERO {
        for pt in &mut scratch.hint.out_scaled {
            pt.x -= x_shift;
        }
    }
    let count = scratch.hint.out_scaled.len();
    scratch.points.clear();
    try_reserve(&mut scratch.points, count)?;
    for i in 0..count {
        let pt = scratch.hint.out_scaled[i];
        let tag = scratch.hint.out_tags[i];
        scratch.points.push(Point {
            x: pt.x.to_f32(),
            y: pt.y.to_f32(),
            on_curve: (tag & ON_CURVE) != 0,
        });
    }
    scratch.contour_ends.clear();
    try_reserve(&mut scratch.contour_ends, scratch.hint.out_contours.len())?;
    for &end in &scratch.hint.out_contours {
        scratch.contour_ends.push(end as usize);
    }
    let bbox = compute_bbox(&scratch.points);
    emit_contours(&scratch.points, &scratch.contour_ends, sink);
    let advance_width = if instance.mode().preserves_linear_metrics() {
        loader.linear_advance * (instance.ppem() / instance.units_per_em().max(1) as f32)
    } else {
        (loader.phantom[1].x - loader.phantom[0].x).to_f32()
    };
    let lsb = match bbox {
        Some(r) => r.x_min,
        None => scale_funit(loader.top_lsb, instance.scale()).to_f32(),
    };
    Ok(GlyphMetrics {
        advance_width,
        lsb,
        bbox,
    })
}

/// Pre-validated SFNT table byte ranges and header scalars cached on [`HintInstance`].
///
/// Guards reuse against the face's length, SFNT version, table count, first directory record,
/// `head` directory record, and `head.checkSumAdjustment`, falling back to full lookups when
/// a caller supplies a different [`FontRef`] or builds an instance via
/// [`HintInstance::from_program`].
#[derive(Clone, Copy, Debug)]
pub(super) struct HintTables {
    data_len: usize,
    sfnt_version: u32,
    num_tables: u16,
    first_record: TableRecord,
    head_record: TableRecord,
    head_check_adj: u32,
    long_loca: bool,
    num_glyphs: u16,
    number_of_h_metrics: u16,
    hmtx: (u32, u32),
    vmtx: Option<(u32, u32, u16)>,
    v_ascender: i32,
    v_height: i32,
    loca: (u32, u32),
    glyf: (u32, u32),
    fpgm: (u32, u32),
    prep: (u32, u32),
    hvar: Option<(u32, u32)>,
    gvar: Option<(u32, u32)>,
}

impl HintTables {
    pub(super) fn from_font(font: &FontRef<'_>, coords: &[F2Dot14]) -> Option<Self> {
        let data = font.data();
        let head_record = font.table_record(tags::HEAD)?;
        let first_record = font.table_records().next()?;
        let head_bytes = table_slice(data, (head_record.offset, head_record.length))?;
        let head = Head::parse(head_bytes).ok()?;
        let head_check_adj = u32_at(head_bytes, 8)?;
        let maxp = font.maxp().ok()?;
        let hhea = font.hhea().ok()?;
        let hmtx = validated_range(font, tags::HMTX)?;
        Hmtx::parse(
            table_slice(data, hmtx)?,
            hhea.number_of_h_metrics,
            maxp.num_glyphs,
        )
        .ok()?;
        let (v_ascender, v_height) = vertical_metrics(font, hhea);
        let vmtx = match font.vhea().ok()? {
            None => None,
            Some(vhea) => match font.table_record(tags::VMTX) {
                None => None,
                Some(rec) => {
                    let bytes = table_slice(data, (rec.offset, rec.length))?;
                    Vmtx::parse(bytes, vhea.number_of_long_ver_metrics, maxp.num_glyphs).ok()?;
                    Some((rec.offset, rec.length, vhea.number_of_long_ver_metrics))
                }
            },
        };
        let loca = validated_range(font, tags::LOCA)?;
        let glyf = validated_range(font, tags::GLYF)?;
        let fpgm = validated_range(font, tags::FPGM).unwrap_or((0, 0));
        let prep = validated_range(font, tags::PREP).unwrap_or((0, 0));
        let varied = has_non_zero_coords(coords);
        let hvar = if varied {
            match font.table_record(tags::HVAR) {
                None => None,
                Some(rec) => {
                    let bytes = table_slice(data, (rec.offset, rec.length))?;
                    Hvar::parse(bytes).ok()?;
                    Some((rec.offset, rec.length))
                }
            }
        } else {
            None
        };
        let gvar = if varied {
            match font.table_record(tags::GVAR) {
                None => None,
                Some(rec) => {
                    let bytes = table_slice(data, (rec.offset, rec.length))?;
                    Gvar::parse(bytes).ok()?;
                    Some((rec.offset, rec.length))
                }
            }
        } else {
            None
        };
        Some(Self {
            data_len: data.len(),
            sfnt_version: font.sfnt_version(),
            num_tables: font.num_tables(),
            first_record,
            head_record,
            head_check_adj,
            long_loca: head.is_long_loca(),
            num_glyphs: maxp.num_glyphs,
            number_of_h_metrics: hhea.number_of_h_metrics,
            hmtx,
            vmtx,
            v_ascender,
            v_height,
            loca,
            glyf,
            fpgm,
            prep,
            hvar,
            gvar,
        })
    }

    #[inline]
    fn matches(&self, font: &FontRef<'_>) -> bool {
        let data = font.data();
        data.len() == self.data_len
            && font.sfnt_version() == self.sfnt_version
            && font.num_tables() == self.num_tables
            && font.table_records().next() == Some(self.first_record)
            && font.table_record(tags::HEAD) == Some(self.head_record)
            && (self.head_record.offset as usize)
                .checked_add(8)
                .and_then(|off| u32_at(data, off))
                == Some(self.head_check_adj)
    }

    fn loader<'a>(&self, font: &FontRef<'a>, instance: &'a HintInstance) -> Option<HintLoader<'a>> {
        if !self.matches(font) {
            return None;
        }
        let data = font.data();
        let hmtx = Hmtx::parse(
            table_slice(data, self.hmtx)?,
            self.number_of_h_metrics,
            self.num_glyphs,
        )
        .ok()?;
        let vmtx = match self.vmtx {
            Some((off, len, num_long)) => {
                Some(Vmtx::parse(table_slice(data, (off, len))?, num_long, self.num_glyphs).ok()?)
            }
            None => None,
        };
        let loca = table_slice(data, self.loca)?;
        let glyf = table_slice(data, self.glyf)?;
        let fpgm = table_slice(data, self.fpgm)?;
        let prep = table_slice(data, self.prep)?;
        let hvar = match self.hvar {
            Some(range) => Some(Hvar::parse(table_slice(data, range)?).ok()?),
            None => None,
        };
        let gvar = match self.gvar {
            Some(range) => Some(Gvar::parse(table_slice(data, range)?).ok()?),
            None => None,
        };
        Some(HintLoader {
            long_loca: self.long_loca,
            num_glyphs: self.num_glyphs,
            hmtx,
            vmtx,
            v_ascender: self.v_ascender,
            v_height: self.v_height,
            loca,
            glyf,
            fpgm,
            prep,
            hvar,
            gvar,
            instance,
            visited_components: 0,
            remaining_instructions: MAX_INSTRUCTIONS,
            phantom: [Point26::ZERO; PHANTOM_POINTS],
            linear_advance: 0.0,
            top_lsb: 0,
        })
    }
}

#[inline]
fn table_slice(data: &[u8], range: (u32, u32)) -> Option<&[u8]> {
    slice_at(data, range.0 as usize, range.1 as usize)
}

fn validated_range(font: &FontRef<'_>, tag: Tag) -> Option<(u32, u32)> {
    let rec = font.table_record(tag)?;
    table_slice(font.data(), (rec.offset, rec.length))?;
    Some((rec.offset, rec.length))
}

fn vertical_metrics(font: &FontRef<'_>, hhea: Hhea) -> (i32, i32) {
    match font.os2() {
        Ok(os2) if os2.s_typo_ascender != 0 || os2.s_typo_descender != 0 => (
            os2.s_typo_ascender as i32,
            os2.s_typo_ascender as i32 - os2.s_typo_descender as i32,
        ),
        _ => (
            hhea.ascender as i32,
            hhea.ascender as i32 - hhea.descender as i32,
        ),
    }
}

pub(super) struct HintLoader<'a> {
    long_loca: bool,
    num_glyphs: u16,
    hmtx: Hmtx<'a>,
    vmtx: Option<Vmtx<'a>>,
    v_ascender: i32,
    v_height: i32,
    loca: &'a [u8],
    glyf: &'a [u8],
    pub(super) fpgm: &'a [u8],
    pub(super) prep: &'a [u8],
    pub(super) hvar: Option<Hvar<'a>>,
    pub(super) gvar: Option<Gvar<'a>>,
    pub(super) instance: &'a HintInstance,
    pub(super) visited_components: usize,
    pub(super) remaining_instructions: usize,
    pub(super) phantom: [Point26; PHANTOM_POINTS],
    pub(super) linear_advance: f32,
    top_lsb: i32,
}

impl<'a> HintLoader<'a> {
    fn from_font(font: &FontRef<'a>, instance: &'a HintInstance) -> Result<Self, HintError> {
        if let Some(loader) = instance
            .tables
            .as_ref()
            .and_then(|tables| tables.loader(font, instance))
        {
            return Ok(loader);
        }
        Self::from_font_uncached(font, instance)
    }

    #[inline(never)]
    fn from_font_uncached(font: &FontRef<'a>, instance: &'a HintInstance) -> Result<Self, HintError> {
        let head = font.head()?;
        let maxp = font.maxp()?;
        let hhea = font.hhea()?;
        let hmtx = Hmtx::parse(
            font.expect_table(tags::HMTX)?,
            hhea.number_of_h_metrics,
            maxp.num_glyphs,
        )?;
        let (v_ascender, v_height) = vertical_metrics(font, hhea);
        let vmtx = font.vmtx()?;
        let loca = font.expect_table(tags::LOCA)?;
        let glyf = font.expect_table(tags::GLYF)?;
        let fpgm = font.table_data(tags::FPGM).unwrap_or(&[]);
        let prep = font.table_data(tags::PREP).unwrap_or(&[]);
        let varied = has_non_zero_coords(instance.coords());
        let hvar = if varied { font.hvar()? } else { None };
        let gvar = if varied { font.gvar()? } else { None };
        Ok(Self {
            long_loca: head.is_long_loca(),
            num_glyphs: maxp.num_glyphs,
            hmtx,
            vmtx,
            v_ascender,
            v_height,
            loca,
            glyf,
            fpgm,
            prep,
            hvar,
            gvar,
            instance,
            visited_components: 0,
            remaining_instructions: MAX_INSTRUCTIONS,
            phantom: [Point26::ZERO; PHANTOM_POINTS],
            linear_advance: 0.0,
            top_lsb: 0,
        })
    }

    fn glyph_slice(&self, gid: GlyphId) -> Result<&'a [u8], FontError> {
        if gid.0 >= self.num_glyphs {
            return Err(FontError::InvalidGlyphId);
        }
        let err = FontError::InvalidTable(tags::LOCA);
        let idx = gid.0 as usize;
        let (start, end) = if self.long_loca {
            (
                u32_at(self.loca, idx.checked_mul(4).ok_or(FontError::Overflow)?)
                    .ok_or(err)? as usize,
                u32_at(
                    self.loca,
                    (idx + 1).checked_mul(4).ok_or(FontError::Overflow)?,
                )
                .ok_or(err)? as usize,
            )
        } else {
            (
                u16_at(self.loca, idx.checked_mul(2).ok_or(FontError::Overflow)?)
                    .ok_or(err)? as usize
                    * 2,
                u16_at(
                    self.loca,
                    (idx + 1).checked_mul(2).ok_or(FontError::Overflow)?,
                )
                .ok_or(err)? as usize
                    * 2,
            )
        };
        if end < start || end > self.glyf.len() {
            return Err(err);
        }
        Ok(&self.glyf[start..end])
    }

    fn setup_phantom(
        &mut self,
        gid: GlyphId,
        x_min: i16,
        y_max: i16,
        is_top: bool,
    ) -> Result<(), FontError> {
        let (adv, lsb) = self.hmtx.h_metrics(gid).ok_or(FontError::InvalidGlyphId)?;
        let (adv_eff, lsb_eff) = if let Some(hvar) = self.hvar {
            (
                adv as f32 + hvar.advance_delta(gid, self.instance.coords()),
                lsb as f32 + hvar.lsb_delta(gid, self.instance.coords()).unwrap_or(0.0),
            )
        } else {
            (adv as f32, lsb as f32)
        };
        self.linear_advance = adv_eff;
        let adv_i = round_f32_to_i32(adv_eff);
        let lsb_i = round_f32_to_i32(lsb_eff);
        if is_top {
            self.top_lsb = lsb_i;
        }
        let (vadv, tsb) = match self.vmtx.and_then(|v| v.v_metrics(gid)) {
            Some((a, t)) => (a as i32, t as i32),
            None => (self.v_height, self.v_ascender - y_max as i32),
        };
        let p0x = (x_min as i32).wrapping_sub(lsb_i);
        let p2y = (y_max as i32).wrapping_add(tsb);
        // Raw unscaled font units stored in `.0` until scaled by the caller.
        self.phantom[0] = Point26::new(F26Dot6(p0x), F26Dot6::ZERO);
        self.phantom[1] = Point26::new(F26Dot6(p0x.wrapping_add(adv_i)), F26Dot6::ZERO);
        self.phantom[2] = Point26::new(F26Dot6::ZERO, F26Dot6(p2y));
        self.phantom[3] = Point26::new(F26Dot6::ZERO, F26Dot6(p2y.wrapping_sub(vadv)));
        Ok(())
    }

    pub(super) fn load_glyph(
        &mut self,
        gid: GlyphId,
        depth: usize,
        scratch: &mut GlyphScratch,
    ) -> Result<(), HintError> {
        if depth >= MAX_COMPOSITE_DEPTH {
            return Err(FontError::CompositeDepthExceeded.into());
        }
        let slice = self.glyph_slice(gid)?;
        if slice.is_empty() {
            self.setup_phantom(gid, 0, 0, depth == 0)?;
            return self.finish_empty(gid, scratch);
        }
        let err = FontError::InvalidTable(tags::GLYF);
        if slice.len() < 10 {
            return Err(err.into());
        }
        let num_contours = i16_at(slice, 0).ok_or(err)?;
        let x_min = i16_at(slice, 2).ok_or(err)?;
        let y_max = i16_at(slice, 8).ok_or(err)?;
        self.setup_phantom(gid, x_min, y_max, depth == 0)?;
        if num_contours == 0 {
            return self.finish_empty(gid, scratch);
        }
        let body = Cursor::at(slice, 10)?;
        if num_contours > 0 {
            self.load_simple(gid, num_contours as usize, body, scratch)
        } else {
            self.load_composite(gid, body, depth, scratch)
        }
    }

    fn finish_empty(&mut self, gid: GlyphId, scratch: &mut GlyphScratch) -> Result<(), HintError> {
        if self.hvar.is_none() {
            if let Some(gvar) = self.gvar {
                let input = GvarInput {
                    gid,
                    coords: self.instance.coords(),
                    point_count: 0,
                    orig_points: &[],
                    contour_ends: &[],
                };
                if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                    let pp0_dx = scratch.gvar.total_dx[0];
                    let pp1_dx = scratch.gvar.total_dx[1];
                    self.phantom[0].x.0 = self.phantom[0].x.0.wrapping_add(round_f32_to_i32(pp0_dx));
                    self.phantom[1].x.0 = self.phantom[1].x.0.wrapping_add(round_f32_to_i32(pp1_dx));
                    self.linear_advance += pp1_dx - pp0_dx;
                }
            }
        }
        let scale = self.instance.scale();
        for p in &mut self.phantom {
            *p = Point26::new(scale_funit(p.x.0, scale), scale_funit(p.y.0, scale));
        }
        Ok(())
    }

    fn load_simple(
        &mut self,
        gid: GlyphId,
        num_contours: usize,
        mut cur: Cursor<'_>,
        scratch: &mut GlyphScratch,
    ) -> Result<(), HintError> {
        let err = FontError::InvalidTable(tags::GLYF);
        let point_base = scratch.hint.out_scaled.len();
        scratch.local_contour_ends.clear();
        try_reserve(&mut scratch.local_contour_ends, num_contours)?;
        let mut prev_end: Option<u16> = None;
        for _ in 0..num_contours {
            let end = cur.read_u16().map_err(|_| err)?;
            if let Some(prev) = prev_end {
                if end <= prev {
                    return Err(err.into());
                }
            }
            prev_end = Some(end);
            scratch.local_contour_ends.push(end);
        }
        let num_points = prev_end.map_or(0, |e| e as usize + 1);
        if point_base + num_points > u16::MAX as usize {
            return Err(FontError::Overflow.into());
        }
        let instr_len = cur.read_u16().map_err(|_| err)? as usize;
        let ins = cur.read_bytes(instr_len).map_err(|_| err)?;

        scratch.flags.clear();
        try_reserve(&mut scratch.flags, num_points)?;
        while scratch.flags.len() < num_points {
            let flag = cur.read_u8().map_err(|_| err)?;
            scratch.flags.push(flag);
            if (flag & REPEAT_FLAG) != 0 {
                let repeat = cur.read_u8().map_err(|_| err)? as usize;
                if scratch.flags.len() + repeat > num_points {
                    return Err(err.into());
                }
                scratch.flags.resize(scratch.flags.len() + repeat, flag);
            }
        }

        let total = num_points + PHANTOM_POINTS;
        scratch.hint.glyph.resize_zero(total)?;
        let mut x = 0i32;
        for (i, &flag) in scratch.flags.iter().enumerate() {
            let dx = read_coord_delta(&mut cur, flag, X_SHORT_VECTOR, X_IS_SAME_OR_POSITIVE, err)?;
            x = x.wrapping_add(dx);
            scratch.hint.glyph.unscaled[i].x = x;
            scratch.hint.glyph.tags[i] = flag & ON_CURVE;
        }
        let mut y = 0i32;
        for (i, &flag) in scratch.flags.iter().enumerate() {
            let dy = read_coord_delta(&mut cur, flag, Y_SHORT_VECTOR, Y_IS_SAME_OR_POSITIVE, err)?;
            y = y.wrapping_add(dy);
            scratch.hint.glyph.unscaled[i].y = y;
        }
        for i in 0..PHANTOM_POINTS {
            scratch.hint.glyph.unscaled[num_points + i] =
                PointI32::new(self.phantom[i].x.0, self.phantom[i].y.0);
        }

        let scale = self.instance.scale();
        let mut have_deltas = false;
        if let Some(gvar) = self.gvar {
            scratch.points.clear();
            try_reserve(&mut scratch.points, num_points)?;
            for i in 0..num_points {
                let u = scratch.hint.glyph.unscaled[i];
                scratch.points.push(Point {
                    x: u.x as f32,
                    y: u.y as f32,
                    on_curve: (scratch.hint.glyph.tags[i] & ON_CURVE) != 0,
                });
            }
            let input = GvarInput {
                gid,
                coords: self.instance.coords(),
                point_count: num_points,
                orig_points: &scratch.points,
                contour_ends: &scratch.local_contour_ends,
            };
            if gvar.compute_deltas(&input, &mut scratch.gvar)? {
                have_deltas = true;
                let apply_h_gvar = self.hvar.is_none();
                for i in 0..total {
                    let is_h_phantom = i == num_points || i == num_points + 1;
                    let u = scratch.hint.glyph.unscaled[i];
                    if is_h_phantom && !apply_h_gvar {
                        scratch.hint.glyph.cur[i] =
                            Point26::new(scale_funit(u.x, scale), scale_funit(u.y, scale));
                        continue;
                    }
                    let dx_f = scratch.gvar.total_dx.get(i).copied().unwrap_or(0.0);
                    let dy_f = scratch.gvar.total_dy.get(i).copied().unwrap_or(0.0);
                    let dx26 = round_f32_to_i32(dx_f * 64.0);
                    let dy26 = round_f32_to_i32(dy_f * 64.0);
                    let sx = mul_16dot16(u.x.wrapping_shl(6).wrapping_add(dx26), scale);
                    let sy = mul_16dot16(u.y.wrapping_shl(6).wrapping_add(dy26), scale);
                    scratch.hint.glyph.cur[i] =
                        Point26::new(F26Dot6(F26Dot6(sx).to_i32()), F26Dot6(F26Dot6(sy).to_i32()));
                    scratch.hint.glyph.unscaled[i] = PointI32::new(
                        u.x.wrapping_add(round_f32_to_i32(dx_f)),
                        u.y.wrapping_add(round_f32_to_i32(dy_f)),
                    );
                }
                if apply_h_gvar {
                    let pp0_dx = scratch.gvar.total_dx.get(num_points).copied().unwrap_or(0.0);
                    let pp1_dx = scratch.gvar.total_dx.get(num_points + 1).copied().unwrap_or(0.0);
                    self.linear_advance += pp1_dx - pp0_dx;
                }
            }
        }
        if !have_deltas {
            for i in 0..total {
                let u = scratch.hint.glyph.unscaled[i];
                scratch.hint.glyph.cur[i] =
                    Point26::new(scale_funit(u.x, scale), scale_funit(u.y, scale));
            }
        }

        self.phantom
            .copy_from_slice(&scratch.hint.glyph.cur[num_points..total]);
        if self.instance.is_enabled() {
            if !ins.is_empty() {
                scratch
                    .hint
                    .glyph
                    .orig
                    .copy_from_slice(&scratch.hint.glyph.cur);
                for p in &mut scratch.hint.glyph.cur[num_points..total] {
                    *p = p.round();
                }
                copy_into(&mut scratch.hint.glyph.contours, &scratch.local_contour_ends)?;
                let update_phantom = run_glyph_vm(
                    self.instance,
                    self.fpgm,
                    self.prep,
                    ins,
                    false,
                    &mut self.remaining_instructions,
                    &mut scratch.hint,
                )?;
                if update_phantom {
                    self.phantom
                        .copy_from_slice(&scratch.hint.glyph.cur[num_points..total]);
                }
            } else if !self.instance.backward_compatibility() {
                for p in &mut self.phantom {
                    *p = p.round();
                }
            }
        }

        try_reserve(&mut scratch.hint.out_scaled, num_points)?;
        try_reserve(&mut scratch.hint.out_tags, num_points)?;
        try_reserve(&mut scratch.hint.out_contours, num_contours)?;
        scratch
            .hint
            .out_scaled
            .extend_from_slice(&scratch.hint.glyph.cur[..num_points]);
        scratch
            .hint
            .out_tags
            .extend_from_slice(&scratch.hint.glyph.tags[..num_points]);
        let base_u16 = point_base as u16;
        for &end in &scratch.local_contour_ends {
            scratch.hint.out_contours.push(end + base_u16);
        }
        Ok(())
    }
}

fn read_coord_delta(
    cur: &mut Cursor<'_>,
    flag: u8,
    short_bit: u8,
    same_or_pos_bit: u8,
    err: FontError,
) -> Result<i32, FontError> {
    if (flag & short_bit) != 0 {
        let v = cur.read_u8().map_err(|_| err)? as i32;
        Ok(if (flag & same_or_pos_bit) != 0 { v } else { -v })
    } else if (flag & same_or_pos_bit) != 0 {
        Ok(0)
    } else {
        Ok(cur.read_i16().map_err(|_| err)? as i32)
    }
}

pub(super) fn run_glyph_vm(
    instance: &HintInstance,
    fpgm: &[u8],
    prep: &[u8],
    ins: &[u8],
    is_composite: bool,
    remaining_instructions: &mut usize,
    scratch: &mut HintScratch,
) -> Result<bool, HintError> {
    if *remaining_instructions == 0 {
        return Ok(false);
    }
    let setup_cost = instance
        .cvt
        .len()
        .saturating_add(instance.storage.len())
        .saturating_add(instance.twilight_cur.len())
        / 16;
    if setup_cost >= *remaining_instructions {
        *remaining_instructions = 0;
        return Ok(false);
    }
    *remaining_instructions -= setup_cost;
    if scratch.stack.len() < instance.max_stack {
        try_resize_fill(&mut scratch.stack, instance.max_stack, 0)?;
    }
    copy_into(&mut scratch.cvt, &instance.cvt)?;
    copy_into(&mut scratch.storage, &instance.storage)?;
    copy_into(&mut scratch.twilight.orig, &instance.twilight_orig)?;
    copy_into(&mut scratch.twilight.cur, &instance.twilight_cur)?;
    copy_into(&mut scratch.twilight.tags, &instance.twilight_tags)?;
    scratch.twilight.unscaled.clear();
    let tw_len = scratch.twilight.cur.len().min(u16::MAX as usize) as u16;
    copy_into(&mut scratch.twilight.contours, &[tw_len])?;
    let mut vm = Vm::new(
        instance.retained,
        &mut scratch.stack[..instance.max_stack],
        &mut scratch.cvt,
        &mut scratch.storage,
        &mut scratch.twilight,
        &mut scratch.glyph,
        DefTable::Ref(&instance.fdefs),
        DefTable::Ref(&instance.idefs),
        &instance.coords,
        instance.axis_count,
    );
    vm.max_instructions = *remaining_instructions;
    vm.graphics.pedantic = false;
    // Matches FreeType/skrifa: non-pedantic per-glyph bytecode errors retain the outline
    // accumulated so far without overwriting phantom metrics or discarding the glyph.
    let ok = match vm.run(ProgramKind::Glyph, fpgm, prep, ins, is_composite) {
        Ok(()) => {
            *remaining_instructions = remaining_instructions.saturating_sub(vm.executed);
            true
        }
        Err(HintError::InstructionBudgetExceeded) => {
            *remaining_instructions = 0;
            false
        }
        Err(_) => {
            *remaining_instructions = remaining_instructions.saturating_sub(vm.executed);
            false
        }
    };
    Ok(ok && !vm.graphics.backward_compatibility)
}
