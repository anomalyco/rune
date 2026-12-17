use alloc::vec::Vec;
use core::fmt;

use crate::error::FontError;

/// Four-byte OpenType tag (table, script, feature, or variation axis identifier).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Tag(pub [u8; 4]);

impl Tag {
    /// Creates a tag from four ASCII bytes.
    #[inline]
    pub const fn new(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }

    /// Creates a tag from a big-endian `u32`.
    #[inline]
    pub const fn from_u32(raw: u32) -> Self {
        Self(raw.to_be_bytes())
    }

    /// Returns the tag encoded as a big-endian `u32`.
    #[inline]
    pub const fn to_u32(self) -> u32 {
        u32::from_be_bytes(self.0)
    }

    /// Returns the underlying four bytes.
    #[inline]
    pub const fn to_bytes(self) -> [u8; 4] {
        self.0
    }
}

impl From<[u8; 4]> for Tag {
    #[inline]
    fn from(bytes: [u8; 4]) -> Self {
        Self(bytes)
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for &b in &self.0 {
            let ch = if (0x20..=0x7E).contains(&b) {
                b as char
            } else {
                '?'
            };
            fmt::Write::write_char(f, ch)?;
        }
        Ok(())
    }
}

impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tag(\"{self}\")")
    }
}

/// Standard OpenType table and script/feature tags.
pub mod tags {
    use super::Tag;

    pub const HEAD: Tag = Tag::new(*b"head");
    pub const HHEA: Tag = Tag::new(*b"hhea");
    pub const MAXP: Tag = Tag::new(*b"maxp");
    pub const OS2: Tag = Tag::new(*b"OS/2");
    pub const POST: Tag = Tag::new(*b"post");
    pub const HMTX: Tag = Tag::new(*b"hmtx");
    pub const NAME: Tag = Tag::new(*b"name");
    pub const CMAP: Tag = Tag::new(*b"cmap");
    pub const LOCA: Tag = Tag::new(*b"loca");
    pub const GLYF: Tag = Tag::new(*b"glyf");
    pub const FPGM: Tag = Tag::new(*b"fpgm");
    pub const PREP: Tag = Tag::new(*b"prep");
    pub const CVT: Tag = Tag::new(*b"cvt ");
    pub const CVAR: Tag = Tag::new(*b"cvar");
    pub const GASP: Tag = Tag::new(*b"gasp");
    pub const FVAR: Tag = Tag::new(*b"fvar");
    pub const AVAR: Tag = Tag::new(*b"avar");
    pub const HVAR: Tag = Tag::new(*b"HVAR");
    pub const GVAR: Tag = Tag::new(*b"gvar");
    pub const CFF: Tag = Tag::new(*b"CFF ");
    pub const CFF2: Tag = Tag::new(*b"CFF2");
    pub const VHEA: Tag = Tag::new(*b"vhea");
    pub const VMTX: Tag = Tag::new(*b"vmtx");
    pub const VVAR: Tag = Tag::new(*b"VVAR");
    pub const MVAR: Tag = Tag::new(*b"MVAR");
    pub const STAT: Tag = Tag::new(*b"STAT");
    pub const SBIX: Tag = Tag::new(*b"sbix");
    pub const CBDT: Tag = Tag::new(*b"CBDT");
    pub const CBLC: Tag = Tag::new(*b"CBLC");
    pub const EBDT: Tag = Tag::new(*b"EBDT");
    pub const EBLC: Tag = Tag::new(*b"EBLC");
    pub const SVG: Tag = Tag::new(*b"SVG ");
    pub const COLR: Tag = Tag::new(*b"COLR");
    pub const CPAL: Tag = Tag::new(*b"CPAL");
    pub const GDEF: Tag = Tag::new(*b"GDEF");
    pub const GSUB: Tag = Tag::new(*b"GSUB");
    pub const KERN: Tag = Tag::new(*b"kern");
    pub const GPOS: Tag = Tag::new(*b"GPOS");
    pub const DFLT: Tag = Tag::new(*b"DFLT");
    pub const LATN: Tag = Tag::new(*b"latn");
    pub const ARAB: Tag = Tag::new(*b"arab");
    pub const SYRC: Tag = Tag::new(*b"syrc");
    pub const HEBR: Tag = Tag::new(*b"hebr");
    pub const HANG: Tag = Tag::new(*b"hang");
    pub const JAMO: Tag = Tag::new(*b"jamo");
    pub const DEVA: Tag = Tag::new(*b"deva");
    pub const DEV2: Tag = Tag::new(*b"dev2");
    pub const BENG: Tag = Tag::new(*b"beng");
    pub const BNG2: Tag = Tag::new(*b"bng2");
    pub const GURU: Tag = Tag::new(*b"guru");
    pub const GUR2: Tag = Tag::new(*b"gur2");
    pub const GUJR: Tag = Tag::new(*b"gujr");
    pub const GJR2: Tag = Tag::new(*b"gjr2");
    pub const ORYA: Tag = Tag::new(*b"orya");
    pub const ORY2: Tag = Tag::new(*b"ory2");
    pub const TAML: Tag = Tag::new(*b"taml");
    pub const TML2: Tag = Tag::new(*b"tml2");
    pub const TELU: Tag = Tag::new(*b"telu");
    pub const TEL2: Tag = Tag::new(*b"tel2");
    pub const KNDA: Tag = Tag::new(*b"knda");
    pub const KND2: Tag = Tag::new(*b"knd2");
    pub const MLYM: Tag = Tag::new(*b"mlym");
    pub const MLM2: Tag = Tag::new(*b"mlm2");
    pub const SINH: Tag = Tag::new(*b"sinh");
    pub const THAI: Tag = Tag::new(*b"thai");
    pub const LAO: Tag = Tag::new(*b"lao ");
    pub const KHMR: Tag = Tag::new(*b"khmr");
    pub const MYMR: Tag = Tag::new(*b"mymr");
    pub const MYM2: Tag = Tag::new(*b"mym2");
    pub const TIBT: Tag = Tag::new(*b"tibt");
    pub const ADLM: Tag = Tag::new(*b"adlm");
    pub const BALI: Tag = Tag::new(*b"bali");
    pub const BATK: Tag = Tag::new(*b"batk");
    pub const BRAH: Tag = Tag::new(*b"brah");
    pub const BUGI: Tag = Tag::new(*b"bugi");
    pub const BUHD: Tag = Tag::new(*b"buhd");
    pub const CAKM: Tag = Tag::new(*b"cakm");
    pub const CHAM: Tag = Tag::new(*b"cham");
    pub const EGYP: Tag = Tag::new(*b"egyp");
    pub const GRAN: Tag = Tag::new(*b"gran");
    pub const HANO: Tag = Tag::new(*b"hano");
    pub const JAVA: Tag = Tag::new(*b"java");
    pub const KALI: Tag = Tag::new(*b"kali");
    pub const KAWI: Tag = Tag::new(*b"kawi");
    pub const KHAR: Tag = Tag::new(*b"khar");
    pub const KHOJ: Tag = Tag::new(*b"khoj");
    pub const KTHI: Tag = Tag::new(*b"kthi");
    pub const LANA: Tag = Tag::new(*b"lana");
    pub const LEPC: Tag = Tag::new(*b"lepc");
    pub const LIMB: Tag = Tag::new(*b"limb");
    pub const MAHJ: Tag = Tag::new(*b"mahj");
    pub const MAKA: Tag = Tag::new(*b"maka");
    pub const MAND: Tag = Tag::new(*b"mand");
    pub const MODI: Tag = Tag::new(*b"modi");
    pub const MONG: Tag = Tag::new(*b"mong");
    pub const MTEI: Tag = Tag::new(*b"mtei");
    pub const MULT: Tag = Tag::new(*b"mult");
    pub const NEWA: Tag = Tag::new(*b"newa");
    pub const NKO: Tag = Tag::new(*b"nko ");
    pub const PHAG: Tag = Tag::new(*b"phag");
    pub const PLRD: Tag = Tag::new(*b"plrd");
    pub const RJNG: Tag = Tag::new(*b"rjng");
    pub const SAUR: Tag = Tag::new(*b"saur");
    pub const SHRD: Tag = Tag::new(*b"shrd");
    pub const SIDD: Tag = Tag::new(*b"sidd");
    pub const SIND: Tag = Tag::new(*b"sind");
    pub const SUND: Tag = Tag::new(*b"sund");
    pub const SYLO: Tag = Tag::new(*b"sylo");
    pub const TAGB: Tag = Tag::new(*b"tagb");
    pub const TAKR: Tag = Tag::new(*b"takr");
    pub const TALE: Tag = Tag::new(*b"tale");
    pub const TAVT: Tag = Tag::new(*b"tavt");
    pub const TFNG: Tag = Tag::new(*b"tfng");
    pub const TGLG: Tag = Tag::new(*b"tglg");
    pub const TIRH: Tag = Tag::new(*b"tirh");
    pub const CCMP: Tag = Tag::new(*b"ccmp");
    pub const LOCL: Tag = Tag::new(*b"locl");
    pub const LIGA: Tag = Tag::new(*b"liga");
    pub const CLIG: Tag = Tag::new(*b"clig");
    pub const CALT: Tag = Tag::new(*b"calt");
    pub const MARK: Tag = Tag::new(*b"mark");
    pub const MKMK: Tag = Tag::new(*b"mkmk");
    pub const RCLT: Tag = Tag::new(*b"rclt");
    pub const RLIG: Tag = Tag::new(*b"rlig");
    pub const RTLA: Tag = Tag::new(*b"rtla");
    pub const RTLM: Tag = Tag::new(*b"rtlm");
    pub const ISOL: Tag = Tag::new(*b"isol");
    pub const FINA: Tag = Tag::new(*b"fina");
    pub const FIN2: Tag = Tag::new(*b"fin2");
    pub const FIN3: Tag = Tag::new(*b"fin3");
    pub const MEDI: Tag = Tag::new(*b"medi");
    pub const MED2: Tag = Tag::new(*b"med2");
    pub const INIT: Tag = Tag::new(*b"init");
    pub const STCH: Tag = Tag::new(*b"stch");
    pub const MSET: Tag = Tag::new(*b"mset");
    pub const CURS: Tag = Tag::new(*b"curs");
    pub const LJMO: Tag = Tag::new(*b"ljmo");
    pub const VJMO: Tag = Tag::new(*b"vjmo");
    pub const TJMO: Tag = Tag::new(*b"tjmo");
    pub const NUKT: Tag = Tag::new(*b"nukt");
    pub const AKHN: Tag = Tag::new(*b"akhn");
    pub const RPHF: Tag = Tag::new(*b"rphf");
    pub const RKRF: Tag = Tag::new(*b"rkrf");
    pub const PREF: Tag = Tag::new(*b"pref");
    pub const BLWF: Tag = Tag::new(*b"blwf");
    pub const ABVF: Tag = Tag::new(*b"abvf");
    pub const HALF: Tag = Tag::new(*b"half");
    pub const PSTF: Tag = Tag::new(*b"pstf");
    pub const CFAR: Tag = Tag::new(*b"cfar");
    pub const VATU: Tag = Tag::new(*b"vatu");
    pub const CJCT: Tag = Tag::new(*b"cjct");
    pub const PRES: Tag = Tag::new(*b"pres");
    pub const ABVS: Tag = Tag::new(*b"abvs");
    pub const BLWS: Tag = Tag::new(*b"blws");
    pub const PSTS: Tag = Tag::new(*b"psts");
    pub const HALN: Tag = Tag::new(*b"haln");
    pub const DIST: Tag = Tag::new(*b"dist");
    pub const ABVM: Tag = Tag::new(*b"abvm");
    pub const BLWM: Tag = Tag::new(*b"blwm");
    pub const DLIG: Tag = Tag::new(*b"dlig");
    pub const SMCP: Tag = Tag::new(*b"smcp");
    pub const TNUM: Tag = Tag::new(*b"tnum");
    pub const PNUM: Tag = Tag::new(*b"pnum");
    pub const ZERO: Tag = Tag::new(*b"zero");
    pub const WGHT: Tag = Tag::new(*b"wght");
    pub const WDTH: Tag = Tag::new(*b"wdth");
    pub const OPSZ: Tag = Tag::new(*b"opsz");
    pub const SLNT: Tag = Tag::new(*b"slnt");
    pub const ITAL: Tag = Tag::new(*b"ital");
    pub const HASC: Tag = Tag::new(*b"hasc");
    pub const HDSC: Tag = Tag::new(*b"hdsc");
    pub const HLGP: Tag = Tag::new(*b"hlgp");
    pub const XHGT: Tag = Tag::new(*b"xhgt");
    pub const CPHT: Tag = Tag::new(*b"cpht");
    pub const STRS: Tag = Tag::new(*b"strs");
    pub const STRO: Tag = Tag::new(*b"stro");
    pub const UNDO: Tag = Tag::new(*b"undo");
    pub const UNDS: Tag = Tag::new(*b"unds");
    pub const VASC: Tag = Tag::new(*b"vasc");
    pub const VDSC: Tag = Tag::new(*b"vdsc");
    pub const VLGP: Tag = Tag::new(*b"vlgp");
}

/// Sixteen-bit OpenType glyph identifier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GlyphId(pub u16);

impl GlyphId {
    /// The missing-glyph (`.notdef`) identifier.
    pub const NOTDEF: Self = Self(0);

    /// Creates a glyph identifier from its raw `u16` value.
    #[inline]
    pub const fn new(id: u16) -> Self {
        Self(id)
    }

    /// Returns the raw `u16` value.
    #[inline]
    pub const fn to_u16(self) -> u16 {
        self.0
    }

    /// Returns the glyph identifier widened to `usize`.
    #[inline]
    pub const fn to_usize(self) -> usize {
        self.0 as usize
    }
}

/// Signed 2.14 fixed-point number used for normalized variation coordinates and transforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct F2Dot14(pub i16);

impl F2Dot14 {
    /// `-1.0` in 2.14 fixed-point.
    pub const MINUS_ONE: Self = Self(-16384);
    /// `0.0` in 2.14 fixed-point.
    pub const ZERO: Self = Self(0);
    /// `1.0` in 2.14 fixed-point.
    pub const ONE: Self = Self(16384);

    /// Creates an `F2Dot14` from its raw signed integer representation.
    #[inline]
    pub const fn from_raw(raw: i16) -> Self {
        Self(raw)
    }

    /// Returns the raw signed integer representation.
    #[inline]
    pub const fn to_raw(self) -> i16 {
        self.0
    }

    /// Converts an `f32` to the nearest representable `F2Dot14` value (clamped to `[-2.0, 2.0)`).
    #[inline]
    pub const fn from_f32(value: f32) -> Self {
        if !value.is_finite() {
            return Self::ZERO;
        }
        let clamped = if value < -2.0 {
            -2.0
        } else if value > 1.999_939 {
            1.999_939
        } else {
            value
        };
        let scaled = round_f32_to_i32(clamped * 16384.0);
        if scaled < i16::MIN as i32 {
            Self(i16::MIN)
        } else if scaled > i16::MAX as i32 {
            Self(i16::MAX)
        } else {
            Self(scaled as i16)
        }
    }

    /// Converts to `f32` without loss of precision.
    #[inline]
    pub const fn to_f32(self) -> f32 {
        self.0 as f32 * (1.0 / 16384.0)
    }
}

/// Signed 16.16 fixed-point number.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Fixed(pub i32);

impl Fixed {
    /// `0.0` in 16.16 fixed-point.
    pub const ZERO: Self = Self(0);
    /// `1.0` in 16.16 fixed-point.
    pub const ONE: Self = Self(0x0001_0000);

    /// Creates a `Fixed` value from its raw 16.16 representation.
    #[inline]
    pub const fn from_raw(raw: i32) -> Self {
        Self(raw)
    }

    /// Returns the raw 16.16 representation.
    #[inline]
    pub const fn to_raw(self) -> i32 {
        self.0
    }

    /// Converts to `f32`.
    #[inline]
    pub const fn to_f32(self) -> f32 {
        self.0 as f32 * (1.0 / 65536.0)
    }
}

/// Zero-copy checked big-endian byte reader.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cursor<'a> {
    data: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    #[inline]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }

    #[inline]
    pub fn at(data: &'a [u8], offset: usize) -> Result<Self, FontError> {
        if offset > data.len() {
            return Err(FontError::UnexpectedEof);
        }
        Ok(Self { data, offset })
    }

    #[inline]
    pub const fn remaining(&self) -> usize {
        self.data.len() - self.offset
    }

    #[inline]
    pub const fn offset(&self) -> usize {
        self.offset
    }

    #[inline]
    pub fn skip(&mut self, count: usize) -> Result<(), FontError> {
        let next = self.offset.checked_add(count).ok_or(FontError::Overflow)?;
        if next > self.data.len() {
            return Err(FontError::UnexpectedEof);
        }
        self.offset = next;
        Ok(())
    }

    #[inline]
    pub fn read_bytes(&mut self, count: usize) -> Result<&'a [u8], FontError> {
        let next = self.offset.checked_add(count).ok_or(FontError::Overflow)?;
        let slice = self
            .data
            .get(self.offset..next)
            .ok_or(FontError::UnexpectedEof)?;
        self.offset = next;
        Ok(slice)
    }

    #[inline]
    pub fn read_array<const N: usize>(&mut self) -> Result<[u8; N], FontError> {
        let slice = self.read_bytes(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, FontError> {
        Ok(self.read_array::<1>()?[0])
    }

    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, FontError> {
        Ok(self.read_u8()? as i8)
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, FontError> {
        Ok(u16::from_be_bytes(self.read_array::<2>()?))
    }

    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, FontError> {
        Ok(i16::from_be_bytes(self.read_array::<2>()?))
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, FontError> {
        Ok(i32::from_be_bytes(self.read_array::<4>()?))
    }

    #[inline]
    pub fn read_f2dot14(&mut self) -> Result<F2Dot14, FontError> {
        Ok(F2Dot14(self.read_i16()?))
    }
}

/// Checked big-endian reads at arbitrary offsets inside a slice.
#[inline]
pub(crate) fn u8_at(data: &[u8], offset: usize) -> Option<u8> {
    data.get(offset).copied()
}

#[inline]
pub(crate) fn u16_at(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    let bytes = data.get(offset..end)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

#[inline]
pub(crate) fn i16_at(data: &[u8], offset: usize) -> Option<i16> {
    u16_at(data, offset).map(|v| v as i16)
}

#[inline]
pub(crate) fn u24_at(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(3)?;
    let b = data.get(offset..end)?;
    Some(((b[0] as u32) << 16) | ((b[1] as u32) << 8) | (b[2] as u32))
}

#[inline]
pub(crate) fn u32_at(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let b = data.get(offset..end)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
pub(crate) fn i32_at(data: &[u8], offset: usize) -> Option<i32> {
    u32_at(data, offset).map(|v| v as i32)
}

#[inline]
pub(crate) fn f2dot14_at(data: &[u8], offset: usize) -> Option<F2Dot14> {
    i16_at(data, offset).map(F2Dot14)
}

#[inline]
pub(crate) fn fixed_at(data: &[u8], offset: usize) -> Option<Fixed> {
    i32_at(data, offset).map(Fixed)
}

#[inline]
pub(crate) fn slice_at(data: &[u8], offset: usize, len: usize) -> Option<&[u8]> {
    let end = offset.checked_add(len)?;
    data.get(offset..end)
}

#[inline]
pub(crate) fn tail_at(data: &[u8], offset: usize) -> Option<&[u8]> {
    data.get(offset..)
}

/// Rounds an `f32` to the nearest integer (ties away from zero) without `std`.
#[inline]
pub(crate) const fn round_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return 0.0;
    }
    if x >= 8_388_608.0 || x <= -8_388_608.0 {
        return x;
    }
    let trunc = (x as i32) as f32;
    let frac = x - trunc;
    if frac >= 0.5 {
        trunc + 1.0
    } else if frac <= -0.5 {
        trunc - 1.0
    } else {
        trunc
    }
}

/// Rounds an `f32` to `i32` (ties away from zero, saturating on overflow) without `std`.
#[inline]
pub(crate) const fn round_f32_to_i32(x: f32) -> i32 {
    if !x.is_finite() {
        return 0;
    }
    if x >= 2_147_483_520.0 {
        return i32::MAX;
    }
    if x <= -2_147_483_648.0 {
        return i32::MIN;
    }
    round_f32(x) as i32
}

/// Computes `sqrt(x * x + y * y)` in `#![no_std]` without intermediate overflow or underflow.
#[inline]
pub(crate) fn hypot_f32(x: f32, y: f32) -> f32 {
    let ax = x.abs();
    let ay = y.abs();
    let (hi, lo) = if ax >= ay { (ax, ay) } else { (ay, ax) };
    if hi == 0.0 {
        return 0.0;
    }
    let r = lo / hi;
    let s = 1.0 + r * r;
    let mut g = 0.5 * (1.0 + s);
    g = 0.5 * (g + s / g);
    g = 0.5 * (g + s / g);
    g = 0.5 * (g + s / g);
    hi * g
}

/// Reserves capacity for `additional` items fallibly, converting OOM into `FontError::OutOfMemory`.
#[inline]
pub(crate) fn try_reserve<T>(vec: &mut Vec<T>, additional: usize) -> Result<(), FontError> {
    if vec.capacity().saturating_sub(vec.len()) < additional {
        vec.try_reserve_exact(additional)
            .map_err(|_| FontError::OutOfMemory)?;
    }
    Ok(())
}

/// Clears `vec` and resizes it to `len` filled with `value`, using fallible reservation.
#[inline]
pub(crate) fn try_resize_fill<T: Copy>(
    vec: &mut Vec<T>,
    len: usize,
    value: T,
) -> Result<(), FontError> {
    vec.clear();
    try_reserve(vec, len)?;
    vec.resize(len, value);
    Ok(())
}

/// Returns the heap capacity of `vec` in bytes, saturating on overflow.
#[inline]
pub(crate) fn vec_bytes<T>(vec: &Vec<T>) -> usize {
    vec.capacity().saturating_mul(core::mem::size_of::<T>())
}
