//! Typed error reporting and source spans for TOML parsing, writing, and editing.

use core::fmt;

/// Half-open UTF-8 byte range `[start, end)` within a TOML source string.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Span {
    /// Inclusive start byte offset.
    pub start: usize,
    /// Exclusive end byte offset.
    pub end: usize,
}

impl Span {
    /// Creates a new byte span `[start, end)`.
    #[inline]
    #[must_use]
    pub const fn new(start: usize, end: usize) -> Self {
        Self { start, end }
    }

    /// Returns the length of this span in bytes.
    #[inline]
    #[must_use]
    pub const fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if `start >= end`.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// Category of a TOML parse, serialization, or edit failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TomlErrorKind {
    /// Input ended before a key, value, string, or container finished.
    UnexpectedEof,
    /// Expected a bare or quoted key.
    ExpectedKey,
    /// Expected `=` after a key.
    ExpectedEquals,
    /// Expected the start of a TOML value.
    ExpectedValue,
    /// Expected a newline, comment, or end of input after an expression.
    ExpectedNewline,
    /// Expected `,` or the closing delimiter (`]` or `}`).
    ExpectedCommaOrEnd,
    /// Expected `]` (or `]]`) to close a table header.
    ExpectedTableClose,
    /// String literal ended before its closing quote delimiter.
    UnterminatedString,
    /// Raw disallowed control character (`U+0000..=U+0008`, `U+000B..=U+001F`, or `U+007F`).
    InvalidControlChar,
    /// Bare carriage return (`\r`) not immediately followed by `\n`.
    BareCarriageReturn,
    /// Backslash escape sequence is not allowed by the selected TOML version.
    InvalidEscape,
    /// `\xHH`, `\uXXXX`, or `\UXXXXXXXX` escape had invalid hex digits or a non-scalar code point.
    InvalidUnicodeEscape,
    /// Six or more consecutive quotes appeared at the end of a multiline string.
    InvalidMultilineQuote,
    /// Multiline strings (`"""` or `'''`) are not permitted as keys.
    MultilineKey,
    /// Integer or floating-point literal violated TOML syntax.
    InvalidNumber,
    /// Integer literal overflowed the signed 64-bit (`i64`) range.
    NumberOutOfRange,
    /// Date, time, or offset date-time violated RFC 3339 / TOML syntax or range.
    InvalidDatetime,
    /// Unquoted token was not a valid boolean, number, or datetime.
    InvalidLiteral,
    /// Key was defined more than once in the same table.
    DuplicateKey,
    /// Table header redefined an already-defined table.
    DuplicateTable,
    /// Table or array-of-tables header conflicted with an existing incompatible value.
    RedefinedTable,
    /// Attempted to extend or reopen a closed inline table.
    ImmutableInlineTable,
    /// Nesting exceeded [`crate::ParseOptions::max_depth`].
    MaxDepthExceeded,
    /// Inline tables may not contain a trailing comma in TOML v1.0.
    TrailingCommaInInlineTable,
    /// Inline tables may not contain unquoted newlines or comments in TOML v1.0.
    NewlineInInlineTable,
    /// Attempted to serialize a non-table [`crate::Value`] as a TOML document root.
    InvalidRootValue,
    /// Provided an empty key path to a document edit method.
    InvalidPath,
    /// An intermediate path segment exists and is not a table.
    NotATable,
    /// Requested surgical edit targets a construct not indexed for in-place editing.
    UnsupportedEdit,
}

/// Error returned when parsing, formatting, or editing TOML fails.
///
/// For parse errors, `offset` is a zero-based UTF-8 byte offset and `line` and
/// `col` are one-based counts in Unicode scalar values. For non-parse errors,
/// `offset` is `0` and `line` and `col` are `1`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TomlError {
    /// Failure classification.
    pub kind: TomlErrorKind,
    /// Zero-based byte offset in the input (`0` for non-parse errors).
    pub offset: usize,
    /// One-based line number (`1` for non-parse errors).
    pub line: usize,
    /// One-based column number (`1` for non-parse errors).
    pub col: usize,
}

impl TomlError {
    /// Builds a parse error at `offset`, computing one-based `line` and `col` lazily.
    #[cold]
    #[inline(never)]
    pub(crate) fn at(kind: TomlErrorKind, input: &str, offset: usize) -> Self {
        let mut clamped = offset.min(input.len());
        while clamped > 0 && !input.is_char_boundary(clamped) {
            clamped -= 1;
        }
        let mut line = 1usize;
        let mut col = 1usize;
        for ch in input[..clamped].chars() {
            if ch == '\n' {
                line += 1;
                col = 1;
            } else if ch != '\r' {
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

    /// Builds a non-parse error with no source offset.
    #[cold]
    #[inline(never)]
    pub(crate) const fn synthetic(kind: TomlErrorKind) -> Self {
        Self {
            kind,
            offset: 0,
            line: 1,
            col: 1,
        }
    }
}

impl fmt::Display for TomlErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::UnexpectedEof => "unexpected end of input",
            Self::ExpectedKey => "expected a TOML key",
            Self::ExpectedEquals => "expected '=' after key",
            Self::ExpectedValue => "expected a TOML value",
            Self::ExpectedNewline => "expected newline or end of input",
            Self::ExpectedCommaOrEnd => "expected ',' or closing delimiter",
            Self::ExpectedTableClose => "expected closing ']' in table header",
            Self::UnterminatedString => "unterminated string literal",
            Self::InvalidControlChar => "disallowed control character",
            Self::BareCarriageReturn => "bare carriage return ('\\r') without '\\n'",
            Self::InvalidEscape => "invalid escape sequence in string",
            Self::InvalidUnicodeEscape => "invalid Unicode escape sequence",
            Self::InvalidMultilineQuote => "too many consecutive quotes in multiline string",
            Self::MultilineKey => "multiline strings cannot be used as keys",
            Self::InvalidNumber => "invalid TOML number",
            Self::NumberOutOfRange => "integer out of signed 64-bit range",
            Self::InvalidDatetime => "invalid RFC 3339 date or time",
            Self::InvalidLiteral => "invalid unquoted literal",
            Self::DuplicateKey => "duplicate key in table",
            Self::DuplicateTable => "duplicate table definition",
            Self::RedefinedTable => "table header conflicts with existing value",
            Self::ImmutableInlineTable => "cannot extend or reopen an inline table",
            Self::MaxDepthExceeded => "maximum nesting depth exceeded",
            Self::TrailingCommaInInlineTable => "trailing comma is not allowed in inline table",
            Self::NewlineInInlineTable => "newlines and comments are not allowed in inline table",
            Self::InvalidRootValue => "TOML document root must be a table",
            Self::InvalidPath => "key path must not be empty",
            Self::NotATable => "intermediate path segment is not a table",
            Self::UnsupportedEdit => "cannot surgically edit inside an array of tables",
        };
        f.write_str(msg)
    }
}

impl fmt::Display for TomlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            TomlErrorKind::InvalidRootValue
            | TomlErrorKind::InvalidPath
            | TomlErrorKind::NotATable
            | TomlErrorKind::UnsupportedEdit => write!(f, "{}", self.kind),
            _ => write!(
                f,
                "{} at line {}, column {} (byte {})",
                self.kind, self.line, self.col, self.offset
            ),
        }
    }
}

impl core::error::Error for TomlError {}
