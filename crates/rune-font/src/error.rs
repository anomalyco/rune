use core::fmt;

use crate::be::Tag;

/// Error returned when parsing or reading an OpenType/TrueType font or glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FontError {
    /// Input ended before a required header, record, or table completed.
    UnexpectedEof,
    /// Font header did not start with a recognized SFNT or `ttcf` signature.
    InvalidSignature,
    /// Requested face index was out of range for the font or collection.
    InvalidFaceIndex,
    /// A required OpenType table was missing from the font directory.
    MissingTable(Tag),
    /// An OpenType table had a malformed header, version, length, or offset.
    InvalidTable(Tag),
    /// Glyph identifier was outside `0..maxp.num_glyphs`.
    InvalidGlyphId,
    /// Composite glyph recursion exceeded the safety depth or component cap.
    CompositeDepthExceeded,
    /// A CFF/CFF2 CharString subroutine call exceeded the specification depth limit.
    SubroutineDepthExceeded,
    /// A CFF/CFF2 CharString exceeded the safety operation limit.
    CharStringLimitExceeded,
    /// A CFF/CFF2 CharString contained malformed bytecode or stack underflow/overflow.
    InvalidCharString,
    /// A `GSUB` lookup expanded the glyph buffer beyond the safety cap.
    ExpansionLimitExceeded,
    /// A table or subtable used an unsupported format or version.
    UnsupportedFormat,
    /// An offset or count calculation overflowed integer bounds.
    Overflow,
    /// Allocator could not reserve the memory required for a scratch or cache buffer.
    OutOfMemory,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEof => f.write_str("unexpected end of font data"),
            Self::InvalidSignature => f.write_str("invalid SFNT or TTC signature"),
            Self::InvalidFaceIndex => f.write_str("font face index out of range"),
            Self::MissingTable(tag) => write!(f, "missing required font table '{tag}'"),
            Self::InvalidTable(tag) => write!(f, "invalid or truncated font table '{tag}'"),
            Self::InvalidGlyphId => f.write_str("glyph identifier out of range"),
            Self::CompositeDepthExceeded => {
                f.write_str("composite glyph exceeded recursion or component limit")
            }
            Self::SubroutineDepthExceeded => {
                f.write_str("charstring subroutine call depth exceeded limit")
            }
            Self::CharStringLimitExceeded => {
                f.write_str("charstring exceeded maximum operator limit")
            }
            Self::InvalidCharString => f.write_str("invalid CFF/CFF2 charstring bytecode"),
            Self::ExpansionLimitExceeded => {
                f.write_str("GSUB lookup expanded glyph buffer beyond safety limit")
            }
            Self::UnsupportedFormat => f.write_str("unsupported font table format"),
            Self::Overflow => f.write_str("integer overflow while decoding font data"),
            Self::OutOfMemory => f.write_str("out of memory while growing font buffer"),
        }
    }
}

impl core::error::Error for FontError {}