//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` RFC 8259
//! JSON parser and writer.
//!
//! # Architecture
//!
//! - [`Tape`] stores a parsed document as a flat `Vec<u64>` of tagged words
//!   plus a single contiguous string arena for escaped strings. Unescaped
//!   strings borrow directly from the input `&str` with zero arena copies or
//!   heap allocations.
//! - [`parse`] and [`parse_into`] run an iterative explicit-stack parser (no OS
//!   call-stack recursion) with configurable nesting depth (default `128`) and
//!   optional duplicate-key rejection.
//! - [`Node`] provides a `Copy` cursor over a parsed tape with `O(1)` subtree
//!   skipping via the matching close index stored in each container header.
//! - [`Value`] provides an owned, insertion-order-preserving representation
//!   backed by `Vec` with zero `HashMap` or `BTreeMap` overhead.
//! - [`JsonWriter`] streams compact or pretty-printed JSON into any
//!   [`JsonSink`] (`String` or `Vec<u8>`) with bulk-slice string escaping.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod cursor;
mod encode;
mod error;
mod lex;
mod macros;
mod object;
mod parser;
mod pointer;
mod tape;
mod value;
mod value_impls;
mod writer;

pub use cursor::ArrayIter;
pub use cursor::Node;
pub use cursor::ObjectIter;
pub use encode::JsonSink;
pub use encode::write_escaped_str;
pub use error::JsonError;
pub use error::JsonErrorKind;
pub use object::Object;
pub use object::ObjectIndex;
pub use parser::DEFAULT_MAX_DEPTH;
pub use parser::ParseOptions;
pub use parser::parse;
pub use parser::parse_into;
pub use parser::parse_into_with;
pub use parser::parse_owned;
pub use parser::parse_owned_with;
pub use parser::parse_with;
pub use tape::Document;
pub use tape::Kind;
pub use tape::Tape;
pub use value::Value;
pub use writer::JsonWriter;
pub use writer::node_to_string;
pub use writer::node_to_string_pretty;
pub use writer::to_string;
pub use writer::to_string_pretty;
pub use writer::to_vec;
pub use writer::to_vec_pretty;

#[doc(hidden)]
pub mod __private {
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::Value;

    #[inline]
    pub fn array<const N: usize>(items: [Value; N]) -> Value {
        Value::Array(Vec::from(items))
    }

    #[inline]
    pub fn object<const N: usize>(entries: [(String, Value); N]) -> Value {
        Value::Object(Vec::from(entries))
    }

    #[inline]
    pub fn key<K: Into<String>>(k: K) -> String {
        k.into()
    }

    #[inline]
    pub fn value<T: Into<Value>>(v: T) -> Value {
        v.into()
    }
}

#[cfg(test)]
mod object_tests;
#[cfg(test)]
mod tests;
