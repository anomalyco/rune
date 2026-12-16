//! OpenType `SequenceContext` (formats 1–3) and `ChainedSequenceContext` (formats 1–3) audit views.

use crate::be::{Cursor, Tag, u16_at};
use crate::error::FontError;

use super::{
    AuditSubtable, ClassDef, Coverage, GlyphArray, Offset16Array, OptOffset16Array, SeqLookupArray,
    U16Array, read_glyph_array, read_offset16_array, read_seq_lookup_array, read_u16_array,
    req_subtable, u16_array_at,
};

/// Nested lookup application recorded inside contextual `GSUB` and `GPOS` rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SequenceLookupRecord {
    pub sequence_index: u16,
    pub lookup_list_index: u16,
}

impl SequenceLookupRecord {
    #[inline]
    pub const fn sequence_index(self) -> u16 {
        self.sequence_index
    }

    #[inline]
    pub const fn lookup_list_index(self) -> u16 {
        self.lookup_list_index
    }
}

/// OpenType `SequenceContext` subtable (GSUB type 5 / GPOS type 7), formats 1 through 3.
#[derive(Clone, Copy, Debug)]
pub enum SequenceContext<'a> {
    Format1(SequenceContextFormat1<'a>),
    Format2(SequenceContextFormat2<'a>),
    Format3(SequenceContextFormat3<'a>),
}

impl<'a> SequenceContext<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let fmt = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        match fmt {
            1 => SequenceContextFormat1::parse(data, tag).map(Self::Format1),
            2 => SequenceContextFormat2::parse(data, tag).map(Self::Format2),
            3 => SequenceContextFormat3::parse(data, tag).map(Self::Format3),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

impl<'a> AuditSubtable<'a> for SequenceContext<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        Self::parse(data, tag)
    }
}

/// `SequenceContext` Format 1 (simple glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct SequenceContextFormat1<'a> {
    coverage: Coverage<'a>,
    rule_sets: OptOffset16Array<'a, SequenceRuleSet<'a>>,
}

impl<'a> SequenceContextFormat1<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let cov_off = u16_at(data, 2).ok_or(err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let coverage = Coverage::parse(req_subtable(data, cov_off, tag)?).map_err(|_| err)?;
        let offsets = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            coverage,
            rule_sets: OptOffset16Array::new(data, offsets, usize::from(count), tag),
        })
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn seq_rule_sets(&self) -> OptOffset16Array<'a, SequenceRuleSet<'a>> {
        self.rule_sets
    }
}

/// Set of [`SequenceRule`] entries for a single initial glyph in [`SequenceContextFormat1`].
#[derive(Clone, Copy, Debug)]
pub struct SequenceRuleSet<'a>(Offset16Array<'a, SequenceRule<'a>>);

impl<'a> AuditSubtable<'a> for SequenceRuleSet<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let count = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let offsets = u16_array_at(data, 2, count, tag)?;
        Ok(Self(Offset16Array::new(
            data,
            offsets,
            usize::from(count),
            tag,
        )))
    }
}

impl<'a> SequenceRuleSet<'a> {
    #[inline]
    pub const fn seq_rules(&self) -> Offset16Array<'a, SequenceRule<'a>> {
        self.0
    }
}

/// Single glyph-sequence rule (`glyphCount - 1` trailing glyphs plus nested lookups).
#[derive(Clone, Copy, Debug)]
pub struct SequenceRule<'a> {
    input_sequence: GlyphArray<'a>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> AuditSubtable<'a> for SequenceRule<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        let glyph_count = cur.read_u16().map_err(|_| err)?;
        let rest = glyph_count.checked_sub(1).ok_or(err)?;
        let lookup_count = cur.read_u16().map_err(|_| err)?;
        let input_sequence = read_glyph_array(&mut cur, rest, tag)?;
        let lookups = read_seq_lookup_array(&mut cur, lookup_count, tag)?;
        Ok(Self {
            input_sequence,
            lookups,
        })
    }
}

impl<'a> SequenceRule<'a> {
    #[inline]
    pub const fn input_sequence(&self) -> GlyphArray<'a> {
        self.input_sequence
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}

/// `SequenceContext` Format 2 (class-based glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct SequenceContextFormat2<'a> {
    coverage: Coverage<'a>,
    class_def: ClassDef<'a>,
    rule_sets: OptOffset16Array<'a, ClassSequenceRuleSet<'a>>,
}

impl<'a> SequenceContextFormat2<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let cov_off = u16_at(data, 2).ok_or(err)?;
        let cd_off = u16_at(data, 4).ok_or(err)?;
        let count = u16_at(data, 6).ok_or(err)?;
        let coverage = Coverage::parse(req_subtable(data, cov_off, tag)?).map_err(|_| err)?;
        let class_def = ClassDef::parse(req_subtable(data, cd_off, tag)?).map_err(|_| err)?;
        let offsets = u16_array_at(data, 8, count, tag)?;
        Ok(Self {
            coverage,
            class_def,
            rule_sets: OptOffset16Array::new(data, offsets, usize::from(count), tag),
        })
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn class_def(&self) -> ClassDef<'a> {
        self.class_def
    }

    #[inline]
    pub const fn class_seq_rule_sets(&self) -> OptOffset16Array<'a, ClassSequenceRuleSet<'a>> {
        self.rule_sets
    }
}

/// Set of [`ClassSequenceRule`] entries for one initial glyph class.
#[derive(Clone, Copy, Debug)]
pub struct ClassSequenceRuleSet<'a>(Offset16Array<'a, ClassSequenceRule<'a>>);

impl<'a> AuditSubtable<'a> for ClassSequenceRuleSet<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let count = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let offsets = u16_array_at(data, 2, count, tag)?;
        Ok(Self(Offset16Array::new(
            data,
            offsets,
            usize::from(count),
            tag,
        )))
    }
}

impl<'a> ClassSequenceRuleSet<'a> {
    #[inline]
    pub const fn class_seq_rules(&self) -> Offset16Array<'a, ClassSequenceRule<'a>> {
        self.0
    }
}

/// Single class-sequence rule (`glyphCount - 1` trailing class values plus nested lookups).
#[derive(Clone, Copy, Debug)]
pub struct ClassSequenceRule<'a> {
    input_sequence: U16Array<'a>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> AuditSubtable<'a> for ClassSequenceRule<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        let glyph_count = cur.read_u16().map_err(|_| err)?;
        let rest = glyph_count.checked_sub(1).ok_or(err)?;
        let lookup_count = cur.read_u16().map_err(|_| err)?;
        let input_sequence = read_u16_array(&mut cur, rest, tag)?;
        let lookups = read_seq_lookup_array(&mut cur, lookup_count, tag)?;
        Ok(Self {
            input_sequence,
            lookups,
        })
    }
}

impl<'a> ClassSequenceRule<'a> {
    #[inline]
    pub const fn input_sequence(&self) -> U16Array<'a> {
        self.input_sequence
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}

/// `SequenceContext` Format 3 (coverage-based glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct SequenceContextFormat3<'a> {
    coverages: Offset16Array<'a, Coverage<'a>>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> SequenceContextFormat3<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        cur.skip(2).map_err(|_| err)?;
        let glyph_count = cur.read_u16().map_err(|_| err)?;
        let lookup_count = cur.read_u16().map_err(|_| err)?;
        let coverages = read_offset16_array(data, &mut cur, glyph_count, tag)?;
        let lookups = read_seq_lookup_array(&mut cur, lookup_count, tag)?;
        Ok(Self { coverages, lookups })
    }

    #[inline]
    pub const fn coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.coverages
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}

/// OpenType `ChainedSequenceContext` subtable (GSUB type 6 / GPOS type 8), formats 1 through 3.
#[derive(Clone, Copy, Debug)]
pub enum ChainedSequenceContext<'a> {
    Format1(ChainedSequenceContextFormat1<'a>),
    Format2(ChainedSequenceContextFormat2<'a>),
    Format3(ChainedSequenceContextFormat3<'a>),
}

impl<'a> ChainedSequenceContext<'a> {
    pub fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let fmt = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        match fmt {
            1 => ChainedSequenceContextFormat1::parse(data, tag).map(Self::Format1),
            2 => ChainedSequenceContextFormat2::parse(data, tag).map(Self::Format2),
            3 => ChainedSequenceContextFormat3::parse(data, tag).map(Self::Format3),
            _ => Err(FontError::UnsupportedFormat),
        }
    }
}

impl<'a> AuditSubtable<'a> for ChainedSequenceContext<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        Self::parse(data, tag)
    }
}

/// `ChainedSequenceContext` Format 1 (simple glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct ChainedSequenceContextFormat1<'a> {
    coverage: Coverage<'a>,
    rule_sets: OptOffset16Array<'a, ChainedSequenceRuleSet<'a>>,
}

impl<'a> ChainedSequenceContextFormat1<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let cov_off = u16_at(data, 2).ok_or(err)?;
        let count = u16_at(data, 4).ok_or(err)?;
        let coverage = Coverage::parse(req_subtable(data, cov_off, tag)?).map_err(|_| err)?;
        let offsets = u16_array_at(data, 6, count, tag)?;
        Ok(Self {
            coverage,
            rule_sets: OptOffset16Array::new(data, offsets, usize::from(count), tag),
        })
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn chained_seq_rule_sets(&self) -> OptOffset16Array<'a, ChainedSequenceRuleSet<'a>> {
        self.rule_sets
    }
}

/// Set of [`ChainedSequenceRule`] entries for one initial glyph.
#[derive(Clone, Copy, Debug)]
pub struct ChainedSequenceRuleSet<'a>(Offset16Array<'a, ChainedSequenceRule<'a>>);

impl<'a> AuditSubtable<'a> for ChainedSequenceRuleSet<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let count = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let offsets = u16_array_at(data, 2, count, tag)?;
        Ok(Self(Offset16Array::new(
            data,
            offsets,
            usize::from(count),
            tag,
        )))
    }
}

impl<'a> ChainedSequenceRuleSet<'a> {
    #[inline]
    pub const fn chained_seq_rules(&self) -> Offset16Array<'a, ChainedSequenceRule<'a>> {
        self.0
    }
}

/// Single chained glyph-sequence rule.
#[derive(Clone, Copy, Debug)]
pub struct ChainedSequenceRule<'a> {
    backtrack: GlyphArray<'a>,
    input: GlyphArray<'a>,
    lookahead: GlyphArray<'a>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> AuditSubtable<'a> for ChainedSequenceRule<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        let bc = cur.read_u16().map_err(|_| err)?;
        let backtrack = read_glyph_array(&mut cur, bc, tag)?;
        let ic = cur.read_u16().map_err(|_| err)?.checked_sub(1).ok_or(err)?;
        let input = read_glyph_array(&mut cur, ic, tag)?;
        let lc = cur.read_u16().map_err(|_| err)?;
        let lookahead = read_glyph_array(&mut cur, lc, tag)?;
        let sc = cur.read_u16().map_err(|_| err)?;
        let lookups = read_seq_lookup_array(&mut cur, sc, tag)?;
        Ok(Self {
            backtrack,
            input,
            lookahead,
            lookups,
        })
    }
}

impl<'a> ChainedSequenceRule<'a> {
    #[inline]
    pub const fn backtrack_sequence(&self) -> GlyphArray<'a> {
        self.backtrack
    }

    #[inline]
    pub const fn input_sequence(&self) -> GlyphArray<'a> {
        self.input
    }

    #[inline]
    pub const fn lookahead_sequence(&self) -> GlyphArray<'a> {
        self.lookahead
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}

/// `ChainedSequenceContext` Format 2 (class-based glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct ChainedSequenceContextFormat2<'a> {
    coverage: Coverage<'a>,
    backtrack_cd: ClassDef<'a>,
    input_cd: ClassDef<'a>,
    lookahead_cd: ClassDef<'a>,
    rule_sets: OptOffset16Array<'a, ChainedClassSequenceRuleSet<'a>>,
}

impl<'a> ChainedSequenceContextFormat2<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let coverage = Coverage::parse(req_subtable(data, u16_at(data, 2).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let backtrack_cd = ClassDef::parse(req_subtable(data, u16_at(data, 4).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let input_cd = ClassDef::parse(req_subtable(data, u16_at(data, 6).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let lookahead_cd = ClassDef::parse(req_subtable(data, u16_at(data, 8).ok_or(err)?, tag)?)
            .map_err(|_| err)?;
        let count = u16_at(data, 10).ok_or(err)?;
        let offsets = u16_array_at(data, 12, count, tag)?;
        Ok(Self {
            coverage,
            backtrack_cd,
            input_cd,
            lookahead_cd,
            rule_sets: OptOffset16Array::new(data, offsets, usize::from(count), tag),
        })
    }

    #[inline]
    pub const fn coverage(&self) -> Coverage<'a> {
        self.coverage
    }

    #[inline]
    pub const fn backtrack_class_def(&self) -> ClassDef<'a> {
        self.backtrack_cd
    }

    #[inline]
    pub const fn input_class_def(&self) -> ClassDef<'a> {
        self.input_cd
    }

    #[inline]
    pub const fn lookahead_class_def(&self) -> ClassDef<'a> {
        self.lookahead_cd
    }

    #[inline]
    pub const fn chained_class_seq_rule_sets(
        &self,
    ) -> OptOffset16Array<'a, ChainedClassSequenceRuleSet<'a>> {
        self.rule_sets
    }
}

/// Set of [`ChainedClassSequenceRule`] entries for one initial glyph class.
#[derive(Clone, Copy, Debug)]
pub struct ChainedClassSequenceRuleSet<'a>(Offset16Array<'a, ChainedClassSequenceRule<'a>>);

impl<'a> AuditSubtable<'a> for ChainedClassSequenceRuleSet<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let count = u16_at(data, 0).ok_or(FontError::InvalidTable(tag))?;
        let offsets = u16_array_at(data, 2, count, tag)?;
        Ok(Self(Offset16Array::new(
            data,
            offsets,
            usize::from(count),
            tag,
        )))
    }
}

impl<'a> ChainedClassSequenceRuleSet<'a> {
    #[inline]
    pub const fn chained_class_seq_rules(&self) -> Offset16Array<'a, ChainedClassSequenceRule<'a>> {
        self.0
    }
}

/// Single chained class-sequence rule.
#[derive(Clone, Copy, Debug)]
pub struct ChainedClassSequenceRule<'a> {
    backtrack: U16Array<'a>,
    input: U16Array<'a>,
    lookahead: U16Array<'a>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> AuditSubtable<'a> for ChainedClassSequenceRule<'a> {
    fn parse_subtable(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        let bc = cur.read_u16().map_err(|_| err)?;
        let backtrack = read_u16_array(&mut cur, bc, tag)?;
        let ic = cur.read_u16().map_err(|_| err)?.checked_sub(1).ok_or(err)?;
        let input = read_u16_array(&mut cur, ic, tag)?;
        let lc = cur.read_u16().map_err(|_| err)?;
        let lookahead = read_u16_array(&mut cur, lc, tag)?;
        let sc = cur.read_u16().map_err(|_| err)?;
        let lookups = read_seq_lookup_array(&mut cur, sc, tag)?;
        Ok(Self {
            backtrack,
            input,
            lookahead,
            lookups,
        })
    }
}

impl<'a> ChainedClassSequenceRule<'a> {
    #[inline]
    pub const fn backtrack_sequence(&self) -> U16Array<'a> {
        self.backtrack
    }

    #[inline]
    pub const fn input_sequence(&self) -> U16Array<'a> {
        self.input
    }

    #[inline]
    pub const fn lookahead_sequence(&self) -> U16Array<'a> {
        self.lookahead
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}

/// `ChainedSequenceContext` Format 3 (coverage-based glyph contexts).
#[derive(Clone, Copy, Debug)]
pub struct ChainedSequenceContextFormat3<'a> {
    backtrack: Offset16Array<'a, Coverage<'a>>,
    input: Offset16Array<'a, Coverage<'a>>,
    lookahead: Offset16Array<'a, Coverage<'a>>,
    lookups: SeqLookupArray<'a>,
}

impl<'a> ChainedSequenceContextFormat3<'a> {
    fn parse(data: &'a [u8], tag: Tag) -> Result<Self, FontError> {
        let err = FontError::InvalidTable(tag);
        let mut cur = Cursor::new(data);
        cur.skip(2).map_err(|_| err)?;
        let bc = cur.read_u16().map_err(|_| err)?;
        let backtrack = read_offset16_array(data, &mut cur, bc, tag)?;
        let ic = cur.read_u16().map_err(|_| err)?;
        let input = read_offset16_array(data, &mut cur, ic, tag)?;
        let lc = cur.read_u16().map_err(|_| err)?;
        let lookahead = read_offset16_array(data, &mut cur, lc, tag)?;
        let sc = cur.read_u16().map_err(|_| err)?;
        let lookups = read_seq_lookup_array(&mut cur, sc, tag)?;
        Ok(Self {
            backtrack,
            input,
            lookahead,
            lookups,
        })
    }

    #[inline]
    pub const fn backtrack_coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.backtrack
    }

    #[inline]
    pub const fn input_coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.input
    }

    #[inline]
    pub const fn lookahead_coverages(&self) -> Offset16Array<'a, Coverage<'a>> {
        self.lookahead
    }

    #[inline]
    pub const fn seq_lookup_records(&self) -> SeqLookupArray<'a> {
        self.lookups
    }
}
