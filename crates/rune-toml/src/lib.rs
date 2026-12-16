//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` TOML v1.0
//! parser, writer, and span-preserving document editor.
//!
//! # Architecture
//!
//! - [`parse`] and [`parse_with`] implement a TOML v1.0.0 parser (with TOML v1.1
//!   multiline inline tables, inline comments/newlines, and trailing commas) with an
//!   iterative explicit-stack value parser, arena-backed table state tracking,
//!   and configurable maximum nesting depth ([`DEFAULT_MAX_DEPTH`] = `128`).
//! - [`Value`] is an owned, insertion-order-preserving representation backed by
//!   `Vec` with iterative `Drop`, `Clone`, `PartialEq`, and `Debug` so deeply
//!   nested values never overflow the call stack.
//! - [`Datetime`], [`Date`], [`Time`], and [`Offset`] model RFC 3339 offset
//!   date-times, local date-times, local dates, and local times.
//! - [`to_string`] and [`format_value`] emit clean, valid TOML v1.0 text.
//! - [`DocumentMut`] tracks source byte spans for surgical `get`, `set`,
//!   `insert`, and `remove` edits that preserve untouched comments, whitespace,
//!   line endings, and formatting.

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
pub use parser::parse;
pub use parser::parse_with;
pub use value::Value;
pub use writer::format_value;
pub use writer::to_string;
pub use writer::try_to_string;
