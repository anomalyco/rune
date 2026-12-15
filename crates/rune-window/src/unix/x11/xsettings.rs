//! Binary `_XSETTINGS_SETTINGS` property parser for Xft DPI.

use std::num::NonZeroUsize;

const DPI_NAME: &[u8] = b"Xft/DPI";
const DPI_MULTIPLIER: f64 = 1024.0;
const LITTLE_ENDIAN: u8 = b'l';
const BIG_ENDIAN: u8 = b'B';

/// Parsed `_XSETTINGS_SETTINGS` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Setting<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) data: SettingData<'a>,
}

/// Typed XSettings payload value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SettingData<'a> {
    Integer(i32),
    String(&'a [u8]),
    Color([i16; 4]),
}

/// XSettings binary parser error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParserError {
    NoMoreBytes { expected: NonZeroUsize, found: usize },
    InvalidType(i8),
    BadType,
}

impl ParserError {
    fn ran_out(expected: usize, found: usize) -> Self {
        Self::NoMoreBytes {
            expected: NonZeroUsize::new(expected.max(1)).unwrap(),
            found,
        }
    }
}

/// Parses an `_XSETTINGS_SETTINGS` byte buffer into all settings entries.
pub(crate) fn read_settings(data: &[u8]) -> Result<Vec<Setting<'_>>, ParserError> {
    let mut parser = Parser::new(data)?;
    let total = parser.i32()?;
    if total < 0 {
        return Ok(Vec::new());
    }
    let count = (total as usize).min(4096);
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(Setting::parse(&mut parser)?);
    }
    Ok(out)
}

/// Extracts `Xft/DPI` (divided by 1024.0) from a raw `_XSETTINGS_SETTINGS` property buffer.
pub(crate) fn parse_xft_dpi(data: &[u8]) -> Result<Option<f64>, ParserError> {
    for setting in read_settings(data)? {
        if setting.name == DPI_NAME {
            return match setting.data {
                SettingData::Integer(dpi) if dpi > 0 => Ok(Some(f64::from(dpi) / DPI_MULTIPLIER)),
                SettingData::Integer(_) => Ok(None),
                SettingData::String(_) | SettingData::Color(_) => Err(ParserError::BadType),
            };
        }
    }
    Ok(None)
}

impl<'a> Setting<'a> {
    fn parse(parser: &mut Parser<'a>) -> Result<Self, ParserError> {
        let ty = parser.i8()?;
        parser.advance(1)?; // padding
        let name_len = parser.u16()? as usize;
        let name = parser.advance(name_len)?;
        parser.pad(name_len, 4)?;
        parser.advance(4)?; // last-change-serial

        let data = match ty {
            0 => SettingData::Integer(parser.i32()?),
            1 => {
                let len = parser.u32()? as usize;
                let bytes = parser.advance(len)?;
                parser.pad(len, 4)?;
                SettingData::String(bytes)
            }
            2 => {
                let r = parser.i16()?;
                let g = parser.i16()?;
                let b = parser.i16()?;
                let a = parser.i16()?;
                SettingData::Color([r, g, b, a])
            }
            other => return Err(ParserError::InvalidType(other)),
        };
        Ok(Self { name, data })
    }
}

#[derive(Clone, Copy)]
enum Endianness {
    Little,
    Big,
}

impl Endianness {
    #[cfg(target_endian = "little")]
    const fn native() -> Self {
        Self::Little
    }

    #[cfg(target_endian = "big")]
    const fn native() -> Self {
        Self::Big
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    endianness: Endianness,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8]) -> Result<Self, ParserError> {
        let (&byte_order, rest) = bytes.split_first().ok_or_else(|| ParserError::ran_out(1, 0))?;
        let endianness = match byte_order {
            BIG_ENDIAN => Endianness::Big,
            LITTLE_ENDIAN => Endianness::Little,
            _ => Endianness::native(),
        };
        // Skip 3 padding bytes + 4-byte serial.
        let body = rest.get(7..).ok_or_else(|| ParserError::ran_out(7, rest.len()))?;
        Ok(Self { bytes: body, endianness })
    }

    fn advance(&mut self, n: usize) -> Result<&'a [u8], ParserError> {
        if n == 0 {
            return Ok(&[]);
        }
        if n > self.bytes.len() {
            return Err(ParserError::ran_out(n, self.bytes.len()));
        }
        let (part, rem) = self.bytes.split_at(n);
        self.bytes = rem;
        Ok(part)
    }

    fn pad(&mut self, size: usize, align: usize) -> Result<(), ParserError> {
        let skip = (align - (size % align)) % align;
        self.advance(skip)?;
        Ok(())
    }

    fn i8(&mut self) -> Result<i8, ParserError> {
        self.advance(1).map(|s| s[0] as i8)
    }

    fn i16(&mut self) -> Result<i16, ParserError> {
        self.advance(2).map(|s| {
            let b: [u8; 2] = s.try_into().unwrap();
            match self.endianness {
                Endianness::Big => i16::from_be_bytes(b),
                Endianness::Little => i16::from_le_bytes(b),
            }
        })
    }

    fn u16(&mut self) -> Result<u16, ParserError> {
        self.advance(2).map(|s| {
            let b: [u8; 2] = s.try_into().unwrap();
            match self.endianness {
                Endianness::Big => u16::from_be_bytes(b),
                Endianness::Little => u16::from_le_bytes(b),
            }
        })
    }

    fn i32(&mut self) -> Result<i32, ParserError> {
        self.advance(4).map(|s| {
            let b: [u8; 4] = s.try_into().unwrap();
            match self.endianness {
                Endianness::Big => i32::from_be_bytes(b),
                Endianness::Little => i32::from_le_bytes(b),
            }
        })
    }

    fn u32(&mut self) -> Result<u32, ParserError> {
        self.advance(4).map(|s| {
            let b: [u8; 4] = s.try_into().unwrap();
            match self.endianness {
                Endianness::Big => u32::from_be_bytes(b),
                Endianness::Little => u32::from_le_bytes(b),
            }
        })
    }
}