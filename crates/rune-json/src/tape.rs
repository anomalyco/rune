//! Flat `u64`-tagged tape storage and reusable parser scratch buffers.
//!
//! Each word stores a 4-bit tag in bits `60..64` and a 60-bit payload in bits
//! `0..60`:
//!
//! - `Null`, `False`, `True`: 1 word.
//! - `I64`, `U64`, `F64`: 2 words (header + raw `u64` / `f64::to_bits()`).
//! - `StrBorrowedInline`, `StrEscapedInline`: 1 word when `off < 2^30` and
//!   `len < 2^30` (`off` in bits `30..60`, `len` in bits `0..30`).
//! - `StrBorrowedWide`, `StrEscapedWide`: 3 words (header + `off` + `len`) for
//!   offsets or lengths `>= 2^30`.
//! - `OpenArray`, `OpenObject`: 2 words (header carrying `close_idx`, followed
//!   by element/member `count`), allowing `O(1)` subtree skipping via
//!   `close_idx + 1`.
//! - `CloseArray`, `CloseObject`: 1 word (header carrying `open_idx`).

use alloc::string::String;
use alloc::vec::Vec;

use crate::cursor::Node;
use crate::error::JsonError;
use crate::parser::ParseOptions;

const TAG_SHIFT: u32 = 60;
const PAYLOAD_MASK: u64 = (1u64 << TAG_SHIFT) - 1;

const INLINE_BITS: u32 = 30;
const INLINE_MAX: usize = (1usize << INLINE_BITS) - 1;
const INLINE_MASK: u64 = (1u64 << INLINE_BITS) - 1;

pub(crate) const TAG_NULL: u64 = 0;
pub(crate) const TAG_FALSE: u64 = 1;
pub(crate) const TAG_TRUE: u64 = 2;
pub(crate) const TAG_I64: u64 = 3;
pub(crate) const TAG_U64: u64 = 4;
pub(crate) const TAG_F64: u64 = 5;
pub(crate) const TAG_STR_BORROWED_INLINE: u64 = 6;
pub(crate) const TAG_STR_BORROWED_WIDE: u64 = 7;
pub(crate) const TAG_STR_ESCAPED_INLINE: u64 = 8;
pub(crate) const TAG_STR_ESCAPED_WIDE: u64 = 9;
pub(crate) const TAG_OPEN_ARRAY: u64 = 10;
pub(crate) const TAG_CLOSE_ARRAY: u64 = 11;
pub(crate) const TAG_OPEN_OBJECT: u64 = 12;
pub(crate) const TAG_CLOSE_OBJECT: u64 = 13;

/// Value kind discriminant shared by [`Node`] and [`crate::Value`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// JSON `null`.
    Null,
    /// JSON `true` or `false`.
    Bool,
    /// Signed 64-bit integer (`i64::MIN..=i64::MAX`).
    Int,
    /// Unsigned 64-bit integer (`> i64::MAX` when produced by parsing).
    Uint,
    /// Finite IEEE-754 `f64` (including `-0`, decimals, exponents, and wide integers).
    Float,
    /// JSON string.
    String,
    /// JSON array.
    Array,
    /// JSON object.
    Object,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Frame {
    Array {
        open_idx: usize,
        count: u64,
    },
    Object {
        open_idx: usize,
        count: u64,
        keys_start: usize,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyEntry {
    pub(crate) hash: u64,
    pub(crate) word_idx: usize,
    pub(crate) src_offset: usize,
}

/// Reusable flat-tape buffer holding a parsed JSON document.
///
/// Unescaped strings reference slices of the original input `&str` with zero
/// arena copies or heap allocations. Only strings containing `\` escape
/// sequences are appended into the single contiguous `arena`.
///
/// Internal parser scratch stacks (`frames` and duplicate-key entries) live on
/// `Tape` as well, so calling [`Tape::parse`] or [`crate::parse_into`]
/// repeatedly performs zero heap allocations once warmed up. Returned
/// [`Node`] cursors are lifetime-bound to the exact input slice passed to
/// `parse` / `parse_with`, so a tape can never be reattached to a different
/// input string.
#[derive(Clone, Debug, Default)]
pub struct Tape {
    pub(crate) words: Vec<u64>,
    pub(crate) arena: String,
    pub(crate) frames: Vec<Frame>,
    pub(crate) keys: Vec<KeyEntry>,
    pub(crate) unique_keys: bool,
}

impl Tape {
    /// Creates an empty tape with no allocated buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            words: Vec::new(),
            arena: String::new(),
            frames: Vec::new(),
            keys: Vec::new(),
            unique_keys: false,
        }
    }

    /// Creates an empty tape pre-sized for `words` tape slots and `arena_bytes`
    /// of unescaped string storage.
    #[must_use]
    pub fn with_capacity(words: usize, arena_bytes: usize) -> Self {
        Self {
            words: Vec::with_capacity(words),
            arena: String::with_capacity(arena_bytes),
            frames: Vec::new(),
            keys: Vec::new(),
            unique_keys: false,
        }
    }

    /// Clears the parsed tape and scratch buffers while retaining heap capacity.
    pub fn clear(&mut self) {
        self.words.clear();
        self.arena.clear();
        self.frames.clear();
        self.keys.clear();
        self.unique_keys = false;
    }

    /// Clears scratch state and returns `(words, arena)` with both heap
    /// allocations intact (for example, so a caller can volatile-zeroize
    /// numeric tape words and escaped strings across their full capacity before
    /// freeing them, including after a parse error cleared their lengths).
    #[must_use]
    pub fn clear_and_take_buffers(&mut self) -> (Vec<u64>, String) {
        self.frames.clear();
        self.keys.clear();
        self.unique_keys = false;
        (
            core::mem::take(&mut self.words),
            core::mem::take(&mut self.arena),
        )
    }

    /// Shrinks internal buffers to fit their current contents.
    pub fn shrink_to_fit(&mut self) {
        self.words.shrink_to_fit();
        self.arena.shrink_to_fit();
        self.frames.shrink_to_fit();
        self.keys.shrink_to_fit();
    }

    /// Returns `true` when the tape holds no parsed document.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Returns the number of `u64` words currently stored in the tape.
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Returns the allocated capacity of the `u64` tape buffer in words.
    #[must_use]
    pub fn word_capacity(&self) -> usize {
        self.words.capacity()
    }

    /// Returns the number of bytes stored in the escaped-string arena.
    #[must_use]
    pub fn arena_len(&self) -> usize {
        self.arena.len()
    }

    /// Returns the allocated capacity of the escaped-string arena in bytes.
    #[must_use]
    pub fn arena_capacity(&self) -> usize {
        self.arena.capacity()
    }

    /// Parses `input` into this tape using default [`ParseOptions`], reusing
    /// allocated buffers and returning the lifetime-bound root [`Node`].
    ///
    /// On error, the tape is cleared so it is never left in a partial state.
    pub fn parse<'a>(&'a mut self, input: &'a str) -> Result<Node<'a>, JsonError> {
        crate::parser::parse_into(self, input)
    }

    /// Parses `input` into this tape using explicit [`ParseOptions`], reusing
    /// allocated buffers and returning the lifetime-bound root [`Node`].
    ///
    /// On error, the tape is cleared so it is never left in a partial state.
    pub fn parse_with<'a>(
        &'a mut self,
        input: &'a str,
        options: ParseOptions,
    ) -> Result<Node<'a>, JsonError> {
        crate::parser::parse_into_with(self, input, options)
    }

    /// Parses `input` like [`Self::parse_with`], leaving partially written `words` and `arena`
    /// lengths intact on error instead of calling [`Self::clear`] so callers can wipe live
    /// entries and full spare capacity via [`Self::clear_and_take_buffers`] before returning.
    #[doc(hidden)]
    pub fn parse_with_retain_on_error<'a>(
        &'a mut self,
        input: &'a str,
        options: ParseOptions,
    ) -> Result<Node<'a>, JsonError> {
        crate::parser::parse_into_with_mode(self, input, options, false)
    }

    #[inline]
    pub(crate) fn root<'a>(&'a self, input: &'a str) -> Node<'a> {
        debug_assert!(!self.words.is_empty());
        Node::new(self, input, 0)
    }

    #[inline]
    pub(crate) fn push_null(&mut self) {
        self.words.push(pack(TAG_NULL, 0));
    }

    #[inline]
    pub(crate) fn push_bool(&mut self, value: bool) {
        self.words
            .push(pack(if value { TAG_TRUE } else { TAG_FALSE }, 0));
    }

    #[inline]
    pub(crate) fn push_i64(&mut self, value: i64) {
        self.words.push(pack(TAG_I64, 0));
        self.words.push(value.cast_unsigned());
    }

    #[inline]
    pub(crate) fn push_u64(&mut self, value: u64) {
        self.words.push(pack(TAG_U64, 0));
        self.words.push(value);
    }

    #[inline]
    pub(crate) fn push_f64(&mut self, value: f64) {
        self.words.push(pack(TAG_F64, 0));
        self.words.push(value.to_bits());
    }

    #[inline]
    pub(crate) fn push_str_borrowed(&mut self, off: usize, len: usize) {
        if off <= INLINE_MAX && len <= INLINE_MAX {
            let payload = ((off as u64) << INLINE_BITS) | (len as u64);
            self.words.push(pack(TAG_STR_BORROWED_INLINE, payload));
        } else {
            self.words.push(pack(TAG_STR_BORROWED_WIDE, 0));
            self.words.push(off as u64);
            self.words.push(len as u64);
        }
    }

    #[inline]
    pub(crate) fn push_str_escaped(&mut self, off: usize, len: usize) {
        if off <= INLINE_MAX && len <= INLINE_MAX {
            let payload = ((off as u64) << INLINE_BITS) | (len as u64);
            self.words.push(pack(TAG_STR_ESCAPED_INLINE, payload));
        } else {
            self.words.push(pack(TAG_STR_ESCAPED_WIDE, 0));
            self.words.push(off as u64);
            self.words.push(len as u64);
        }
    }

    #[inline]
    pub(crate) fn push_open_array(&mut self) -> usize {
        let open_idx = self.words.len();
        self.words.push(pack(TAG_OPEN_ARRAY, 0));
        self.words.push(0);
        open_idx
    }

    #[inline]
    pub(crate) fn close_array(&mut self, open_idx: usize, count: u64) {
        let close_idx = self.words.len();
        debug_assert!((close_idx as u64) <= PAYLOAD_MASK);
        debug_assert!((open_idx as u64) <= PAYLOAD_MASK);
        self.words[open_idx] = pack(TAG_OPEN_ARRAY, close_idx as u64);
        self.words[open_idx + 1] = count;
        self.words.push(pack(TAG_CLOSE_ARRAY, open_idx as u64));
    }

    #[inline]
    pub(crate) fn push_open_object(&mut self) -> usize {
        let open_idx = self.words.len();
        self.words.push(pack(TAG_OPEN_OBJECT, 0));
        self.words.push(0);
        open_idx
    }

    #[inline]
    pub(crate) fn close_object(&mut self, open_idx: usize, count: u64) {
        let close_idx = self.words.len();
        debug_assert!((close_idx as u64) <= PAYLOAD_MASK);
        debug_assert!((open_idx as u64) <= PAYLOAD_MASK);
        self.words[open_idx] = pack(TAG_OPEN_OBJECT, close_idx as u64);
        self.words[open_idx + 1] = count;
        self.words.push(pack(TAG_CLOSE_OBJECT, open_idx as u64));
    }

    #[inline]
    pub(crate) fn tag(&self, idx: usize) -> u64 {
        tag_of(self.words[idx])
    }

    #[inline]
    pub(crate) fn container_count(&self, open_idx: usize) -> usize {
        self.words[open_idx + 1] as usize
    }

    #[inline]
    pub(crate) fn next_index(&self, idx: usize) -> usize {
        let word = self.words[idx];
        match tag_of(word) {
            TAG_NULL
            | TAG_FALSE
            | TAG_TRUE
            | TAG_STR_BORROWED_INLINE
            | TAG_STR_ESCAPED_INLINE
            | TAG_CLOSE_ARRAY
            | TAG_CLOSE_OBJECT => idx + 1,
            TAG_I64 | TAG_U64 | TAG_F64 => idx + 2,
            TAG_STR_BORROWED_WIDE | TAG_STR_ESCAPED_WIDE => idx + 3,
            TAG_OPEN_ARRAY | TAG_OPEN_OBJECT => payload_of(word) as usize + 1,
            _ => unreachable!("invalid tape tag"),
        }
    }

    #[inline]
    pub(crate) fn str_at<'a>(&'a self, input: &'a str, idx: usize) -> &'a str {
        str_at_parts(&self.words, &self.arena, input, idx)
    }
}

/// Owned parsed tape paired with the input slice it borrows unescaped strings from.
#[derive(Clone, Debug)]
pub struct Document<'a> {
    tape: Tape,
    input: &'a str,
}

impl<'a> Document<'a> {
    #[inline]
    pub(crate) const fn new(tape: Tape, input: &'a str) -> Self {
        Self { tape, input }
    }

    /// Returns the root [`Node`] of this document.
    #[inline]
    #[must_use]
    pub fn root(&self) -> Node<'_> {
        self.tape.root(self.input)
    }

    /// Looks up a node in the document using an RFC 6901 JSON Pointer.
    #[inline]
    #[must_use]
    pub fn pointer(&self, pointer: &str) -> Option<Node<'_>> {
        self.root().pointer(pointer)
    }

    /// Returns the underlying [`Tape`].
    #[inline]
    #[must_use]
    pub const fn tape(&self) -> &Tape {
        &self.tape
    }

    /// Consumes the document and returns its underlying [`Tape`] for reuse.
    #[inline]
    #[must_use]
    pub fn into_tape(self) -> Tape {
        self.tape
    }
}

#[inline]
const fn pack(tag: u64, payload: u64) -> u64 {
    (tag << TAG_SHIFT) | (payload & PAYLOAD_MASK)
}

#[inline]
pub(crate) const fn tag_of(word: u64) -> u64 {
    word >> TAG_SHIFT
}

#[inline]
pub(crate) const fn payload_of(word: u64) -> u64 {
    word & PAYLOAD_MASK
}

#[inline]
pub(crate) fn str_at_parts<'a>(
    words: &[u64],
    arena: &'a str,
    input: &'a str,
    idx: usize,
) -> &'a str {
    let word = words[idx];
    let tag = tag_of(word);
    let (source, off, len) = match tag {
        TAG_STR_BORROWED_INLINE => {
            let p = payload_of(word);
            (
                input,
                (p >> INLINE_BITS) as usize,
                (p & INLINE_MASK) as usize,
            )
        }
        TAG_STR_ESCAPED_INLINE => {
            let p = payload_of(word);
            (
                arena,
                (p >> INLINE_BITS) as usize,
                (p & INLINE_MASK) as usize,
            )
        }
        TAG_STR_BORROWED_WIDE => (input, words[idx + 1] as usize, words[idx + 2] as usize),
        TAG_STR_ESCAPED_WIDE => (arena, words[idx + 1] as usize, words[idx + 2] as usize),
        _ => unreachable!("expected string tape tag"),
    };
    source
        .get(off..off + len)
        .expect("tape string span is within its paired input or arena")
}
