//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` TOML v1.0/v1.1
//! parser, writer, and span-preserving document editor.
//!
//! # Architecture
//!
//! - [`parse`] and [`parse_with`] implement an iterative explicit-stack TOML parser
//!   with arena-backed table state tracking and configurable maximum nesting depth
//!   ([`DEFAULT_MAX_DEPTH`] = `128`). By default ([`TomlVersion::V1_1`]), parsing
//!   accepts full TOML v1.1.0 syntax (`\e` and `\xHH` basic-string escapes, omitted
//!   seconds in time values, and multiline inline tables with comments and optional
//!   trailing commas); pass [`ParseOptions::strict_v1_0`] for strict TOML v1.0.0.
//! - [`Value`] is an owned, insertion-order-preserving representation backed by
//!   `Vec` with iterative `Drop`, `Clone`, `PartialEq`, and `Debug` so deeply
//!   nested values never overflow the call stack.
//! - [`Datetime`], [`Date`], [`Time`], and [`Offset`] model RFC 3339 offset
//!   date-times, local date-times, local dates, and local times.
//! - [`to_string`] and [`format_value`] emit clean, valid TOML v1.0 text (also
//!   valid TOML v1.1).
//! - [`DocumentMut`] tracks source byte spans for surgical `get`, `set`,
//!   `insert`, and `remove` edits that preserve untouched comments, whitespace,
//!   line endings, and formatting.
//!
//! # Byte-Order Mark (BOM)
//!
//! Neither TOML v1.0.0 nor TOML v1.1.0 permits a leading UTF-8 byte-order mark
//! (`U+FEFF`), so `rune-toml` rejects a leading BOM in both [`TomlVersion::V1_0`]
//! and [`TomlVersion::V1_1`] modes. Callers that accept BOM-prefixed inputs should
//! strip it before parsing independently of the grammar version:
//!
//! ```
//! let raw = "\u{FEFF}name = \"demo\"\n";
//! let body = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
//! let doc = rune_toml::parse(body).unwrap();
//! assert_eq!(doc.get("name").and_then(rune_toml::Value::as_str), Some("demo"));
//! ```

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod arena;
mod datetime;
mod edit;
mod error;
mod lex;
mod parser;
mod scalar;
mod span;
mod value;
mod writer;

pub use datetime::Date;
pub use datetime::Datetime;
pub use datetime::Offset;
pub use datetime::Time;
pub use edit::DocumentMut;
pub use error::Span;
pub use error::TomlError;
pub use error::TomlErrorKind;
pub use parser::DEFAULT_MAX_DEPTH;
pub use parser::ParseOptions;
pub use parser::TomlVersion;
pub use parser::parse;
pub use parser::parse_with;
pub use value::Value;
pub use writer::format_value;
pub use writer::to_string;
pub use writer::try_to_string;
