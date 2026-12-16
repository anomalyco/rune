//! Typed error reporting for JSON parsing and writing.

use core::fmt;

/// Category of a JSON parse or serialization failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum JsonErrorKind {
    /// Input ended before a value, string, literal, or container finished.
    UnexpectedEof,
    /// Trailing non-whitespace byte found after the root JSON value.
    TrailingCharacters,
    /// Expected `:` after an object key.
    ExpectedColon,
    /// Expected `,` or the closing `]`/`}` after an element or member.
    ExpectedCommaOrEnd,
    /// Expected a quoted string key inside an object.
    ExpectedObjectKey,
    /// Expected the start of a JSON value.
    ExpectedValue,
    /// String literal reached end of input before its closing `"`.
    UnterminatedString,
    /// Raw control character (`U+0000..=U+001F`) appeared inside a string.
    UnescapedControlChar,
    /// Backslash escape sequence is not permitted by RFC 8259.
    InvalidEscape,
    /// `\uXXXX` escape did not contain four ASCII hexadecimal digits.
    InvalidUnicodeEscape,
    /// Unpaired UTF-16 high (`D800..=DBFF`) or low (`DC00..=DFFF`) surrogate.
    LoneSurrogate,
    /// Number syntax violated RFC 8259 (for example leading zeros or missing digits).
    InvalidNumber,
    /// Number overflowed the finite IEEE-754 `f64` range.
    NumberOutOfRange,
    /// Literal token was not `null`, `true`, or `false`.
    InvalidLiteral,
    /// Container nesting exceeded [`crate::ParseOptions::max_depth`].
    MaxDepthExceeded,
    /// Total parsed JSON value count exceeded [`crate::ParseOptions::max_values`].
    MaxValuesExceeded,
    /// Object contained a duplicate decoded key when duplicate rejection is enabled.
    DuplicateKey,
    /// Attempted to serialize `NaN`, `+inf`, or `-inf`.
    NonFiniteFloat,
    /// Writer operation was called in an invalid container state (or `finish` while unclosed).
    InvalidWriterState,
}

/// Error returned when parsing or serializing JSON fails.
///
/// For parse errors, `offset` is the zero-based UTF-8 byte offset and `line` and
/// `col` are one-based (counting Unicode scalar values per line). For writer
/// errors, `offset` is `0` and `line` and `col` are `1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct JsonError {
    /// Failure classification.
    pub kind: JsonErrorKind,
    /// Zero-based byte offset in the input string (`0` for writer errors).
    pub offset: usize,
    /// One-based line number (`1` for writer errors).
    pub line: usize,
    /// One-based column number in Unicode scalar values (`1` for writer errors).
    pub col: usize,
}

impl JsonError {
    /// Builds a parse error at `offset`, computing 1-based `line` and `col` lazily.
    #[cold]
    #[inline(never)]
    pub(crate) fn at(kind: JsonErrorKind, input: &str, offset: usize) -> Self {
        let clamped = input.floor_char_boundary(offset.min(input.len()));
        let mut line = 1usize;
        let mut col = 1usize;
        for ch in input[..clamped].chars() {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        Self {
            kind,
            offset: clamped,
            line,
            col,
        }
    }

    /// Builds a writer error (no source byte offset).
    #[cold]
    #[inline(never)]
    pub(crate) fn writer(kind: JsonErrorKind) -> Self {
        Self {
            kind,
            offset: 0,
            line: 1,
            col: 1,
        }
    }
}

impl fmt::Display for JsonErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::UnexpectedEof => "unexpected end of input",
            Self::TrailingCharacters => "trailing characters after JSON value",
            Self::ExpectedColon => "expected ':' after object key",
            Self::ExpectedCommaOrEnd => "expected ',' or closing delimiter",
            Self::ExpectedObjectKey => "expected string key in object",
            Self::ExpectedValue => "expected JSON value",
            Self::UnterminatedString => "unterminated string literal",
            Self::UnescapedControlChar => "unescaped control character in string",
            Self::InvalidEscape => "invalid escape sequence in string",
            Self::InvalidUnicodeEscape => "invalid \\uXXXX escape sequence",
            Self::LoneSurrogate => "unpaired UTF-16 surrogate in string",
            Self::InvalidNumber => "invalid JSON number",
            Self::NumberOutOfRange => "number out of finite f64 range",
            Self::InvalidLiteral => "invalid JSON literal",
            Self::MaxDepthExceeded => "maximum nesting depth exceeded",
            Self::MaxValuesExceeded => "maximum JSON value count exceeded",
            Self::DuplicateKey => "duplicate key in JSON object",
            Self::NonFiniteFloat => "cannot serialize non-finite float (NaN or infinity)",
            Self::InvalidWriterState => "invalid JSON writer state",
        };
        f.write_str(msg)
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            JsonErrorKind::NonFiniteFloat | JsonErrorKind::InvalidWriterState => {
                write!(f, "{}", self.kind)
            }
            _ => write!(
                f,
                "{} at line {}, column {} (byte {})",
                self.kind, self.line, self.col, self.offset
            ),
        }
    }
}

impl core::error::Error for JsonError {}
