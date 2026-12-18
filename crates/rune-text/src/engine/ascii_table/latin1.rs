//! On-demand fail-closed OpenType audit and pair-kerning table for precomposed Latin-1 letters
//! (`U+00C0..=U+00FF` excluding `×` `U+00D7` and `÷` `U+00F7`).
//!
//! Built lazily on the first non-ASCII Latin-1 row of a style (zero bytes and zero work for pure
//! ASCII documents). Any Latin-1 letter covered by a matching `GSUB` substitution or non-advance
//! `GPOS` positioning is dropped; any ASCII byte that can anchor a `GSUB` rule when combined with
//! the Latin-1 set is excluded from `safe_ascii_mask`. Consequently, zero `GSUB` substitutions can
//! fire on any row whose characters belong strictly to `safe_ascii_mask ∪ eligible_mask`.

#![forbid(unsafe_code)]

use rune_font::audit::{
    ChainedSequenceContext, ClassDef, Coverage, Gdef, Gpos, Gsub, LookupFlag, PairPos,
    PositionSubtables, SequenceContext, SubstitutionSubtables, ValueFormat, ValueRecord,
};
use rune_font::{
    BufferClusterLevel, Direction, Feature, FontRef, GlyphId, ShapeOptions, Shaper, UnicodeBuffer,
    tags,
};

use super::{ASCII_COUNT, ASCII_START, AsciiShapeTable, audit, has_byte};

/// Slot count covering `U+00C0..=U+00FF` (indexed by `cp - 0xC0`, i.e. UTF-8 trail byte `b1 - 0x80`).
pub(crate) const LATIN1_COUNT: usize = 64;

/// Bitmask of the 62 precomposed Latin-1 letters (`U+00C0..=U+00FF \ {×, ÷}`).
const LETTER_MASK: u64 = u64::MAX ^ (1_u64 << (0xD7 - 0xC0)) ^ (1_u64 << (0xF7 - 0xC0));

/// Maps a 2-byte UTF-8 sequence `(b0, b1)` to its `0..64` Latin-1 letter slot, if eligible.
#[inline]
pub(crate) const fn latin1_slot(b0: u8, b1: u8) -> Option<usize> {
    if b0 == 0xC3 && b1 >= 0x80 && b1 <= 0xBF {
        let s = (b1 - 0x80) as usize;
        if (LETTER_MASK & (1_u64 << s)) != 0 {
            Some(s)
        } else {
            None
        }
    } else {
        None
    }
}

/// Verified single-glyph advances and exact `GPOS` pair-kerning deltas for precomposed Latin-1
/// letters combined with `safe_ascii_mask` ASCII bytes on one face/feature configuration.
pub(crate) struct Latin1Table {
    pub(crate) eligible_mask: u64,
    pub(crate) safe_ascii_mask: u128,
    pub(crate) base_x_advance: [i32; LATIN1_COUNT],
    /// Flat `ASCII_COUNT * LATIN1_COUNT` pair delta (font units) for `(ascii, latin1)`.
    pub(crate) kern_al: Box<[i16]>,
    /// Flat `LATIN1_COUNT * ASCII_COUNT` pair delta (font units) for `(latin1, ascii)`.
    pub(crate) kern_la: Box<[i16]>,
    /// Flat `LATIN1_COUNT * LATIN1_COUNT` pair delta (font units) for `(latin1, latin1)`.
    pub(crate) kern_ll: Box<[i16]>,
}

struct GlyphSets {
    asc: [GlyphId; ASCII_COUNT],
    lat: [GlyphId; LATIN1_COUNT],
    asc_mask: u128,
    lat_mask: u64,
    safe_asc: u128,
    safe_lat: u64,
}

impl GlyphSets {
    fn contains(&self, g: GlyphId) -> bool {
        if g == GlyphId::NOTDEF {
            return false;
        }
        for s in 0..ASCII_COUNT {
            if has_byte(self.asc_mask, ASCII_START + s as u8) && self.asc[s] == g {
                return true;
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.lat_mask & (1_u64 << s)) != 0 && self.lat[s] == g {
                return true;
            }
        }
        false
    }

    fn hits_cov(&self, cov: &Coverage<'_>) -> bool {
        for s in 0..ASCII_COUNT {
            if has_byte(self.asc_mask, ASCII_START + s as u8) && cov.get(self.asc[s]).is_some() {
                return true;
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.lat_mask & (1_u64 << s)) != 0 && cov.get(self.lat[s]).is_some() {
                return true;
            }
        }
        false
    }

    fn hits_class(&self, cd: &ClassDef<'_>, class: u16) -> bool {
        for s in 0..ASCII_COUNT {
            if has_byte(self.asc_mask, ASCII_START + s as u8) && cd.get(self.asc[s]) == class {
                return true;
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.lat_mask & (1_u64 << s)) != 0 && cd.get(self.lat[s]) == class {
                return true;
            }
        }
        false
    }

    fn drop_gid(&mut self, g: GlyphId) {
        for s in 0..ASCII_COUNT {
            let b = ASCII_START + s as u8;
            if has_byte(self.safe_asc, b) && self.asc[s] == g {
                self.safe_asc &= !(1_u128 << b);
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.safe_lat & (1_u64 << s)) != 0 && self.lat[s] == g {
                self.safe_lat &= !(1_u64 << s);
            }
        }
    }

    fn drop_cov(&mut self, cov: &Coverage<'_>) {
        for s in 0..ASCII_COUNT {
            let b = ASCII_START + s as u8;
            if has_byte(self.safe_asc, b) && cov.get(self.asc[s]).is_some() {
                self.safe_asc &= !(1_u128 << b);
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.safe_lat & (1_u64 << s)) != 0 && cov.get(self.lat[s]).is_some() {
                self.safe_lat &= !(1_u64 << s);
            }
        }
    }

    fn drop_cov_class(&mut self, cov: &Coverage<'_>, cd: &ClassDef<'_>, class: u16) {
        for s in 0..ASCII_COUNT {
            let b = ASCII_START + s as u8;
            if has_byte(self.safe_asc, b)
                && cov.get(self.asc[s]).is_some()
                && cd.get(self.asc[s]) == class
            {
                self.safe_asc &= !(1_u128 << b);
            }
        }
        for s in 0..LATIN1_COUNT {
            if (self.safe_lat & (1_u64 << s)) != 0
                && cov.get(self.lat[s]).is_some()
                && cd.get(self.lat[s]) == class
            {
                self.safe_lat &= !(1_u64 << s);
            }
        }
    }
}

#[inline]
fn add_kern_delta(
    kern: &mut [i16],
    matched: &mut [bool],
    idx: usize,
    v1: ValueRecord,
    lat_mask: &mut u64,
    lat_slot: usize,
) {
    if matched[idx] {
        return;
    }
    matched[idx] = true;
    if v1.x_placement != 0 || v1.y_placement != 0 || v1.y_advance != 0 {
        *lat_mask &= !(1_u64 << lat_slot);
        return;
    }
    if v1.x_advance != 0 {
        match kern[idx].checked_add(v1.x_advance) {
            Some(sum) => kern[idx] = sum,
            None => *lat_mask &= !(1_u64 << lat_slot),
        }
    }
}

impl Latin1Table {
    /// Audits the 62 precomposed Latin-1 letters against `font_ref` and `ascii`, collecting active
    /// `latn` lookups on demand so pure-ASCII tables pay zero overhead. Returns `None` if no
    /// letter is safe or the face lacks static advance bounds.
    pub(crate) fn build(
        font_ref: &FontRef<'_>,
        ascii: &AsciiShapeTable,
        shaper: &Shaper<'_>,
        features: &[Feature],
        font_size: f32,
    ) -> Option<Self> {
        // `advance_bounds()` guarantees `!has_language`, `!has_nonzero_coords`, `!has_legacy_kern_active`,
        // `!any_skip_non_marks`, and `!nested_unsafe`.
        ascii.advance_bounds().filter(|b| !b.has_pair_value2)?;
        if features.iter().any(|f| !f.is_global()) {
            return None;
        }
        let mark_cd = Gdef::from_font(font_ref)
            .ok()?
            .and_then(|gdef| gdef.glyph_class_def());
        let is_mark = |g: GlyphId| mark_cd.is_some_and(|cd| cd.get(g) == 3);
        let charmap = font_ref.cmap().ok()?;

        let mut base_x_advance = [0_i32; LATIN1_COUNT];
        let mut lat_gids = [GlyphId::NOTDEF; LATIN1_COUNT];
        let mut lat_mask = 0_u64;
        let mut buf = UnicodeBuffer::default();
        for s in 0..LATIN1_COUNT {
            if (LETTER_MASK & (1_u64 << s)) == 0 {
                continue;
            }
            let Some(ch) = char::from_u32(0xC0 + s as u32) else {
                continue;
            };
            let Some(cmap_gid) = charmap.map(ch) else {
                continue;
            };
            if cmap_gid == GlyphId::NOTDEF || is_mark(cmap_gid) {
                continue;
            }
            buf.set_cluster_level(BufferClusterLevel::MonotoneCharacters);
            buf.add(ch, 0);
            buf.set_direction(Direction::LeftToRight);
            buf.set_script(tags::LATN);
            let opts = ShapeOptions::new()
                .features(features)
                .point_size(Some(font_size));
            let gbuf = shaper.shape(buf, opts);
            let (infos, positions) = (gbuf.glyph_infos(), gbuf.glyph_positions());
            if infos.len() == 1
                && positions.len() == 1
                && let Ok(gid16) = u16::try_from(infos[0].glyph_id)
                && GlyphId::new(gid16) == cmap_gid
            {
                let pos = positions[0];
                if pos.x_offset == 0 && pos.y_offset == 0 && pos.y_advance == 0 {
                    lat_mask |= 1_u64 << s;
                    lat_gids[s] = cmap_gid;
                    base_x_advance[s] = pos.x_advance;
                }
            }
            buf = gbuf.clear();
        }
        if lat_mask == 0 {
            return None;
        }

        let mut asc_gids = [GlyphId::NOTDEF; ASCII_COUNT];
        let asc_mask = ascii.eligible_mask & super::PRINTABLE_MASK;
        for s in 0..ASCII_COUNT {
            let b = ASCII_START + s as u8;
            if has_byte(asc_mask, b) {
                asc_gids[s] = GlyphId::new(ascii.glyph_id(b));
            }
        }
        let mut gs = GlyphSets {
            asc: asc_gids,
            lat: lat_gids,
            asc_mask,
            lat_mask,
            safe_asc: asc_mask,
            safe_lat: lat_mask,
        };
        let active_tags = audit::active_feature_tags(features);
        if let Some(gsub) = Gsub::from_font(font_ref).ok()? {
            let (sl, fl) = (gsub.script_list().ok()?, gsub.feature_list().ok()?);
            let active = (!gsub.has_feature_variations())
                .then(|| audit::default_latin_lookups(&sl, &fl, &active_tags))??;
            audit_gsub_latin1(&gsub, &active, &mut gs)?;
        }
        if gs.safe_lat == 0 || gs.safe_asc == 0 {
            return None;
        }
        let mut kern_al = vec![0_i16; ASCII_COUNT * LATIN1_COUNT];
        let mut kern_la = vec![0_i16; LATIN1_COUNT * ASCII_COUNT];
        let mut kern_ll = vec![0_i16; LATIN1_COUNT * LATIN1_COUNT];
        if let Some(gpos) = Gpos::from_font(font_ref).ok()? {
            let (sl, fl) = (gpos.script_list().ok()?, gpos.feature_list().ok()?);
            let active = (!gpos.has_feature_variations())
                .then(|| audit::default_latin_lookups(&sl, &fl, &active_tags))??;
            let kerns = [&mut kern_al[..], &mut kern_la[..], &mut kern_ll[..]];
            audit_gpos_latin1(&gpos, &active, &mut gs, kerns)?;
        }
        if gs.safe_lat == 0 || gs.safe_asc == 0 {
            return None;
        }
        Some(Self {
            eligible_mask: gs.safe_lat,
            safe_ascii_mask: gs.safe_asc,
            base_x_advance,
            kern_al: kern_al.into_boxed_slice(),
            kern_la: kern_la.into_boxed_slice(),
            kern_ll: kern_ll.into_boxed_slice(),
        })
    }
}

fn skips_non_marks(flag: LookupFlag) -> bool {
    flag.contains(LookupFlag::IGNORE_BASE_GLYPHS) || flag.contains(LookupFlag::IGNORE_LIGATURES)
}

fn audit_gsub_latin1(gsub: &Gsub<'_>, active: &[u16], gs: &mut GlyphSets) -> Option<()> {
    let lookups = gsub.lookup_list().ok()?;
    for &li in active {
        let lookup = lookups.get(usize::from(li)).ok()?;
        if skips_non_marks(lookup.lookup_flag()) {
            return None;
        }
        match lookup.subtables().ok()? {
            // `subtables()` strictly unwraps ExtensionSubst (type 7) and returns `Err` on
            // invalid/nested/out-of-bounds/mixed/unknown inner types; also reject empty ones.
            SubstitutionSubtables::EmptyExtension => return None,
            SubstitutionSubtables::Single(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    for s in 0..ASCII_COUNT {
                        let b = ASCII_START + s as u8;
                        if has_byte(gs.safe_asc, b) && sub.apply(gs.asc[s]).ok()?.is_some() {
                            gs.safe_asc &= !(1_u128 << b);
                        }
                    }
                    for s in 0..LATIN1_COUNT {
                        if (gs.safe_lat & (1_u64 << s)) != 0 && sub.apply(gs.lat[s]).ok()?.is_some()
                        {
                            gs.safe_lat &= !(1_u64 << s);
                        }
                    }
                }
            }
            SubstitutionSubtables::Multiple(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Alternate(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Reverse(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.coverage());
                }
            }
            SubstitutionSubtables::Ligature(subs) => {
                for sub in subs.iter() {
                    let sub = sub.ok()?;
                    let (cov, lsets) = (sub.coverage(), sub.ligature_sets());
                    for s in 0..ASCII_COUNT {
                        let b = ASCII_START + s as u8;
                        if !has_byte(gs.safe_asc, b) {
                            continue;
                        }
                        if let Some(ci) = cov.get(gs.asc[s]) {
                            for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                                if lig
                                    .ok()?
                                    .component_glyph_ids()
                                    .iter()
                                    .all(|c| gs.contains(c))
                                {
                                    gs.safe_asc &= !(1_u128 << b);
                                    break;
                                }
                            }
                        }
                    }
                    for s in 0..LATIN1_COUNT {
                        if (gs.safe_lat & (1_u64 << s)) == 0 {
                            continue;
                        }
                        if let Some(ci) = cov.get(gs.lat[s]) {
                            for lig in lsets.get(usize::from(ci)).ok()?.ligatures().iter() {
                                if lig
                                    .ok()?
                                    .component_glyph_ids()
                                    .iter()
                                    .all(|c| gs.contains(c))
                                {
                                    gs.safe_lat &= !(1_u64 << s);
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::Contextual(subs) => {
                for sub in subs.iter() {
                    match sub.ok()? {
                        SequenceContext::Format1(f1) => {
                            let (cov, rsets) = (f1.coverage(), f1.seq_rule_sets());
                            for (g, ci) in cov_union_iter(gs, &cov) {
                                let Some(rs) = rsets.get(ci).ok()? else {
                                    continue;
                                };
                                for rule in rs.seq_rules().iter() {
                                    let rule = rule.ok()?;
                                    if !rule.seq_lookup_records().is_empty()
                                        && rule.input_sequence().iter().all(|c| gs.contains(c))
                                    {
                                        gs.drop_gid(g);
                                        break;
                                    }
                                }
                            }
                        }
                        SequenceContext::Format2(f2) => {
                            let (cov, cd, rsets) =
                                (f2.coverage(), f2.class_def(), f2.class_seq_rule_sets());
                            for (ci, rs) in rsets.iter().enumerate() {
                                let Some(rs) = rs.ok()? else { continue };
                                for rule in rs.class_seq_rules().iter() {
                                    let rule = rule.ok()?;
                                    if !rule.seq_lookup_records().is_empty()
                                        && rule
                                            .input_sequence()
                                            .iter()
                                            .all(|c| gs.hits_class(&cd, c))
                                    {
                                        gs.drop_cov_class(&cov, &cd, ci as u16);
                                        break;
                                    }
                                }
                            }
                        }
                        SequenceContext::Format3(f3) => {
                            if !f3.seq_lookup_records().is_empty() {
                                let mut it = f3.coverages().iter();
                                let first = it.next()?.ok()?;
                                if gs.hits_cov(&first) && all_covs_hit(gs, it)? {
                                    gs.drop_cov(&first);
                                }
                            }
                        }
                    }
                }
            }
            SubstitutionSubtables::ChainContextual(subs) => {
                for sub in subs.iter() {
                    match sub.ok()? {
                        ChainedSequenceContext::Format1(f1) => {
                            let (cov, rsets) = (f1.coverage(), f1.chained_seq_rule_sets());
                            for (g, ci) in cov_union_iter(gs, &cov) {
                                let Some(rs) = rsets.get(ci).ok()? else {
                                    continue;
                                };
                                for rule in rs.chained_seq_rules().iter() {
                                    let rule = rule.ok()?;
                                    if !rule.seq_lookup_records().is_empty()
                                        && rule.backtrack_sequence().iter().all(|c| gs.contains(c))
                                        && rule.input_sequence().iter().all(|c| gs.contains(c))
                                        && rule.lookahead_sequence().iter().all(|c| gs.contains(c))
                                    {
                                        gs.drop_gid(g);
                                        break;
                                    }
                                }
                            }
                        }
                        ChainedSequenceContext::Format2(f2) => {
                            let (cov, bcd, icd, lcd, rsets) = (
                                f2.coverage(),
                                f2.backtrack_class_def(),
                                f2.input_class_def(),
                                f2.lookahead_class_def(),
                                f2.chained_class_seq_rule_sets(),
                            );
                            for (ci, rs) in rsets.iter().enumerate() {
                                let Some(rs) = rs.ok()? else { continue };
                                for rule in rs.chained_class_seq_rules().iter() {
                                    let rule = rule.ok()?;
                                    if !rule.seq_lookup_records().is_empty()
                                        && rule
                                            .backtrack_sequence()
                                            .iter()
                                            .all(|c| gs.hits_class(&bcd, c))
                                        && rule
                                            .input_sequence()
                                            .iter()
                                            .all(|c| gs.hits_class(&icd, c))
                                        && rule
                                            .lookahead_sequence()
                                            .iter()
                                            .all(|c| gs.hits_class(&lcd, c))
                                    {
                                        gs.drop_cov_class(&cov, &icd, ci as u16);
                                        break;
                                    }
                                }
                            }
                        }
                        ChainedSequenceContext::Format3(f3) => {
                            if !f3.seq_lookup_records().is_empty()
                                && all_covs_hit(gs, f3.backtrack_coverages().iter())?
                                && all_covs_hit(gs, f3.lookahead_coverages().iter())?
                            {
                                let mut it = f3.input_coverages().iter();
                                let first = it.next()?.ok()?;
                                if gs.hits_cov(&first) && all_covs_hit(gs, it)? {
                                    gs.drop_cov(&first);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Some(())
}

fn cov_union_iter(gs: &GlyphSets, cov: &Coverage<'_>) -> Vec<(GlyphId, usize)> {
    let mut out = Vec::new();
    for s in 0..ASCII_COUNT {
        if has_byte(gs.safe_asc, ASCII_START + s as u8)
            && let Some(ci) = cov.get(gs.asc[s])
        {
            out.push((gs.asc[s], usize::from(ci)));
        }
    }
    for s in 0..LATIN1_COUNT {
        if (gs.safe_lat & (1_u64 << s)) != 0
            && let Some(ci) = cov.get(gs.lat[s])
        {
            out.push((gs.lat[s], usize::from(ci)));
        }
    }
    out
}

fn all_covs_hit<'a>(
    gs: &GlyphSets,
    it: impl Iterator<Item = Result<Coverage<'a>, rune_font::FontError>>,
) -> Option<bool> {
    for res in it {
        let cov = res.ok()?;
        if !gs.hits_cov(&cov) {
            return Some(false);
        }
    }
    Some(true)
}

#[inline]
const fn is_bad_pair_format(vf1: ValueFormat, vf2: ValueFormat) -> bool {
    !vf2.is_empty() || vf1.contains(ValueFormat::Y_ADVANCE)
}

fn audit_gpos_latin1(
    gpos: &Gpos<'_>,
    active: &[u16],
    gs: &mut GlyphSets,
    [kern_al, kern_la, kern_ll]: [&mut [i16]; 3],
) -> Option<()> {
    let lookups = gpos.lookup_list().ok()?;
    for &li in active {
        let lookup = lookups.get(usize::from(li)).ok()?;
        if skips_non_marks(lookup.lookup_flag()) {
            return None;
        }
        match lookup.subtables().ok()? {
            PositionSubtables::EmptyExtension => return None,
            PositionSubtables::Single(_) => {}
            PositionSubtables::Cursive(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.coverage());
                }
            }
            PositionSubtables::MarkToBase(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.mark_coverage());
                }
            }
            PositionSubtables::MarkToLig(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.mark_coverage());
                }
            }
            PositionSubtables::MarkToMark(subs) => {
                for sub in subs.iter() {
                    gs.drop_cov(&sub.ok()?.mark1_coverage());
                }
            }
            PositionSubtables::Contextual(_) | PositionSubtables::ChainContextual(_) => {
                return None;
            }
            PositionSubtables::Pair(subs) => {
                let (asc_gids, safe_asc, lat_gids, safe_lat) =
                    (&gs.asc, gs.safe_asc, &gs.lat, &mut gs.safe_lat);
                let mut m_al = vec![false; ASCII_COUNT * LATIN1_COUNT];
                let mut m_la = vec![false; LATIN1_COUNT * ASCII_COUNT];
                let mut m_ll = vec![false; LATIN1_COUNT * LATIN1_COUNT];
                for sub in subs.iter() {
                    match sub.ok()? {
                        PairPos::Format1(f1) => {
                            let cov = f1.coverage();
                            let bad = is_bad_pair_format(f1.value_format1(), f1.value_format2());
                            for a in 0..ASCII_COUNT {
                                if !has_byte(safe_asc, ASCII_START + a as u8) {
                                    continue;
                                }
                                let Some(ci) = cov.get(asc_gids[a]) else {
                                    continue;
                                };
                                if bad {
                                    *safe_lat = 0;
                                    return Some(());
                                }
                                for rec in f1.pair_set(usize::from(ci)).ok()?.iter() {
                                    for ls in 0..LATIN1_COUNT {
                                        if (*safe_lat & (1_u64 << ls)) != 0
                                            && lat_gids[ls] == rec.second_glyph
                                        {
                                            add_kern_delta(
                                                kern_al,
                                                &mut m_al,
                                                a * LATIN1_COUNT + ls,
                                                rec.value1,
                                                safe_lat,
                                                ls,
                                            );
                                        }
                                    }
                                }
                            }
                            for ls in 0..LATIN1_COUNT {
                                if (*safe_lat & (1_u64 << ls)) == 0 {
                                    continue;
                                }
                                let Some(ci) = cov.get(lat_gids[ls]) else {
                                    continue;
                                };
                                if bad {
                                    *safe_lat &= !(1_u64 << ls);
                                    continue;
                                }
                                for rec in f1.pair_set(usize::from(ci)).ok()?.iter() {
                                    for a in 0..ASCII_COUNT {
                                        if has_byte(safe_asc, ASCII_START + a as u8)
                                            && asc_gids[a] == rec.second_glyph
                                        {
                                            add_kern_delta(
                                                kern_la,
                                                &mut m_la,
                                                ls * ASCII_COUNT + a,
                                                rec.value1,
                                                safe_lat,
                                                ls,
                                            );
                                        }
                                    }
                                    for ls2 in 0..LATIN1_COUNT {
                                        if (*safe_lat & (1_u64 << ls2)) != 0
                                            && lat_gids[ls2] == rec.second_glyph
                                        {
                                            add_kern_delta(
                                                kern_ll,
                                                &mut m_ll,
                                                ls * LATIN1_COUNT + ls2,
                                                rec.value1,
                                                safe_lat,
                                                ls,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        PairPos::Format2(f2) => {
                            let cov = f2.coverage();
                            let bad = is_bad_pair_format(f2.value_format1(), f2.value_format2());
                            let (cd1, cd2) = (f2.class_def1(), f2.class_def2());
                            let (c1_cnt, c2_cnt) = (f2.class1_count(), f2.class2_count());
                            let mut asc_c2 = [0_u16; ASCII_COUNT];
                            for (dst, &g) in asc_c2.iter_mut().zip(asc_gids) {
                                *dst = cd2.get(g);
                            }
                            let mut lat_c2 = [0_u16; LATIN1_COUNT];
                            for (dst, &g) in lat_c2.iter_mut().zip(lat_gids) {
                                *dst = cd2.get(g);
                            }
                            for a in 0..ASCII_COUNT {
                                if !has_byte(safe_asc, ASCII_START + a as u8)
                                    || cov.get(asc_gids[a]).is_none()
                                {
                                    continue;
                                }
                                if bad {
                                    *safe_lat = 0;
                                    return Some(());
                                }
                                let c1 = cd1.get(asc_gids[a]);
                                if c1 >= c1_cnt {
                                    return None;
                                }
                                for ls in 0..LATIN1_COUNT {
                                    if (*safe_lat & (1_u64 << ls)) == 0 {
                                        continue;
                                    }
                                    let c2 = lat_c2[ls];
                                    if c2 >= c2_cnt {
                                        return None;
                                    }
                                    let [v1, _] = f2.values(c1, c2).ok()?;
                                    add_kern_delta(
                                        kern_al,
                                        &mut m_al,
                                        a * LATIN1_COUNT + ls,
                                        v1,
                                        safe_lat,
                                        ls,
                                    );
                                }
                            }
                            for ls in 0..LATIN1_COUNT {
                                if (*safe_lat & (1_u64 << ls)) == 0
                                    || cov.get(lat_gids[ls]).is_none()
                                {
                                    continue;
                                }
                                if bad {
                                    *safe_lat &= !(1_u64 << ls);
                                    continue;
                                }
                                let c1 = cd1.get(lat_gids[ls]);
                                if c1 >= c1_cnt {
                                    return None;
                                }
                                for a in 0..ASCII_COUNT {
                                    if !has_byte(safe_asc, ASCII_START + a as u8) {
                                        continue;
                                    }
                                    let c2 = asc_c2[a];
                                    if c2 >= c2_cnt {
                                        return None;
                                    }
                                    let [v1, _] = f2.values(c1, c2).ok()?;
                                    add_kern_delta(
                                        kern_la,
                                        &mut m_la,
                                        ls * ASCII_COUNT + a,
                                        v1,
                                        safe_lat,
                                        ls,
                                    );
                                }
                                for ls2 in 0..LATIN1_COUNT {
                                    if (*safe_lat & (1_u64 << ls2)) == 0 {
                                        continue;
                                    }
                                    let c2 = lat_c2[ls2];
                                    if c2 >= c2_cnt {
                                        return None;
                                    }
                                    let [v1, _] = f2.values(c1, c2).ok()?;
                                    add_kern_delta(
                                        kern_ll,
                                        &mut m_ll,
                                        ls * LATIN1_COUNT + ls2,
                                        v1,
                                        safe_lat,
                                        ls,
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_pair_y_advance_and_value_format2() {
        assert!(!is_bad_pair_format(ValueFormat::EMPTY, ValueFormat::EMPTY));
        assert!(!is_bad_pair_format(
            ValueFormat::X_ADVANCE,
            ValueFormat::EMPTY
        ));
        assert!(is_bad_pair_format(
            ValueFormat::Y_ADVANCE,
            ValueFormat::EMPTY
        ));
        assert!(is_bad_pair_format(
            ValueFormat(ValueFormat::X_ADVANCE.bits() | ValueFormat::Y_ADVANCE.bits()),
            ValueFormat::EMPTY,
        ));
        assert!(is_bad_pair_format(
            ValueFormat::X_ADVANCE,
            ValueFormat::X_ADVANCE
        ));

        let mut kern = [0_i16; 1];
        let mut matched = [false; 1];
        let mut mask = 1_u64 << 3;
        add_kern_delta(
            &mut kern,
            &mut matched,
            0,
            ValueRecord {
                x_advance: -40,
                y_advance: 12,
                ..ValueRecord::default()
            },
            &mut mask,
            3,
        );
        assert_eq!(mask, 0);
        assert_eq!(kern[0], 0);
    }
}
