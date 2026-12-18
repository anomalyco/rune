//! Iterative, RFC 8259 strict JSON parser backed by [`Tape`].

use crate::cursor::Node;
use crate::error::{JsonError, JsonErrorKind};
use crate::lex::{parse_literal, parse_number, parse_string, skip_ws};
use crate::tape::{Document, Frame, KeyEntry, Tape, str_at_parts};
use crate::value::Value;

/// Default maximum container nesting depth matching `serde_json`.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// Threshold at which duplicate-key checks switch from inline linear scans to
/// an in-place `O(k log k)` sort on object close (immune to hash flooding).
const DUP_LINEAR_LIMIT: usize = 32;

const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Configuration for JSON parsing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseOptions {
    /// Maximum allowed nesting depth of arrays and objects (default: `128`).
    ///
    /// A depth of `0` allows only scalar root values; a depth of `128` accepts
    /// 128 nested containers and rejects the 129th.
    pub max_depth: usize,
    /// Maximum allowed total number of parsed JSON values, including the root
    /// value and every array, object, and scalar (default: `usize::MAX`,
    /// effectively unlimited).
    ///
    /// Object member keys are not counted separately from their values. A
    /// limit of `0` rejects every JSON value with
    /// [`JsonErrorKind::MaxValuesExceeded`].
    pub max_values: usize,
    /// When `true`, reject objects with duplicate decoded keys (matching
    /// `serde_derive` struct deserialization, including escaped equivalents
    /// such as `"a"` and `"\u0061"`).
    pub reject_duplicate_keys: bool,
}

impl ParseOptions {
    /// Creates default parse options (`max_depth = 128`,
    /// `max_values = usize::MAX`, `reject_duplicate_keys = false`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_values: usize::MAX,
            reject_duplicate_keys: false,
        }
    }

    /// Sets the maximum allowed container nesting depth.
    #[must_use]
    pub const fn max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the maximum allowed total number of parsed JSON values.
    ///
    /// Counts the root value and every nested container and scalar; object
    /// member keys are not counted separately.
    #[must_use]
    pub const fn max_values(mut self, max_values: usize) -> Self {
        self.max_values = max_values;
        self
    }

    /// Configures whether duplicate decoded object keys are rejected.
    #[must_use]
    pub const fn reject_duplicate_keys(mut self, reject: bool) -> Self {
        self.reject_duplicate_keys = reject;
        self
    }
}

impl Default for ParseOptions {
    fn default() -> Self {
        Self::new()
    }
}

/// Parses `input` into a new [`Document`] using default [`ParseOptions`].
pub fn parse(input: &str) -> Result<Document<'_>, JsonError> {
    parse_with(input, ParseOptions::new())
}

/// Parses `input` into a new [`Document`] using explicit [`ParseOptions`].
pub fn parse_with(input: &str, options: ParseOptions) -> Result<Document<'_>, JsonError> {
    let mut tape = Tape::new();
    run_parser(&mut tape, input, options, true)?;
    Ok(Document::new(tape, input))
}

/// Parses `input` into an existing [`Tape`] using default [`ParseOptions`],
/// reusing all internal heap allocations and returning the root [`Node`].
///
/// On error, `tape` is cleared so it is never left in a partial state.
pub fn parse_into<'a>(tape: &'a mut Tape, input: &'a str) -> Result<Node<'a>, JsonError> {
    parse_into_with(tape, input, ParseOptions::new())
}

/// Parses `input` into an existing [`Tape`] using explicit [`ParseOptions`].
///
/// On error, `tape` is cleared so it is never left in a partial state.
pub fn parse_into_with<'a>(
    tape: &'a mut Tape,
    input: &'a str,
    options: ParseOptions,
) -> Result<Node<'a>, JsonError> {
    parse_into_with_mode(tape, input, options, true)
}

pub(crate) fn parse_into_with_mode<'a>(
    tape: &'a mut Tape,
    input: &'a str,
    options: ParseOptions,
    clear_on_err: bool,
) -> Result<Node<'a>, JsonError> {
    run_parser(tape, input, options, clear_on_err)?;
    Ok(tape.root(input))
}

/// Parses `input` into an owned [`Value`] using default [`ParseOptions`].
pub fn parse_owned(input: &str) -> Result<Value, JsonError> {
    parse_owned_with(input, ParseOptions::new())
}

/// Parses `input` into an owned [`Value`] using explicit [`ParseOptions`].
pub fn parse_owned_with(input: &str, options: ParseOptions) -> Result<Value, JsonError> {
    let doc = parse_with(input, options)?;
    Ok(doc.root().to_value())
}

fn run_parser(
    tape: &mut Tape,
    input: &str,
    options: ParseOptions,
    clear_on_err: bool,
) -> Result<(), JsonError> {
    tape.clear();
    tape.unique_keys = options.reject_duplicate_keys;
    let mut parser = Parser {
        input,
        bytes: input.as_bytes(),
        pos: 0,
        values: 0,
        tape,
        options,
        state: Expect::Value,
    };
    if let Err(err) = parser.parse() {
        if clear_on_err {
            parser.tape.clear();
        }
        return Err(err);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Expect {
    Value,
    ArrayFirst,
    ArrayCommaOrEnd,
    ObjectFirst,
    ObjectCommaOrEnd,
    Eof,
}

struct Parser<'a, 't> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
    values: usize,
    tape: &'t mut Tape,
    options: ParseOptions,
    state: Expect,
}

impl Parser<'_, '_> {
    fn parse(&mut self) -> Result<(), JsonError> {
        loop {
            skip_ws(self.bytes, &mut self.pos);
            match self.state {
                Expect::Value => self.parse_value()?,
                Expect::ArrayFirst => match self.peek() {
                    None => return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos)),
                    Some(b']') => {
                        self.pos += 1;
                        self.close_array();
                        self.state = self.after_value();
                    }
                    Some(_) => self.parse_value()?,
                },
                Expect::ArrayCommaOrEnd => match self.peek() {
                    None => return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos)),
                    Some(b',') => {
                        self.pos += 1;
                        self.state = Expect::Value;
                    }
                    Some(b']') => {
                        self.pos += 1;
                        self.close_array();
                        self.state = self.after_value();
                    }
                    Some(_) => return Err(self.err(JsonErrorKind::ExpectedCommaOrEnd, self.pos)),
                },
                Expect::ObjectFirst => match self.peek() {
                    None => return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos)),
                    Some(b'}') => {
                        self.pos += 1;
                        self.close_object()?;
                        self.state = self.after_value();
                    }
                    Some(b'"') => {
                        self.parse_member_key()?;
                        self.state = Expect::Value;
                    }
                    Some(_) => return Err(self.err(JsonErrorKind::ExpectedObjectKey, self.pos)),
                },
                Expect::ObjectCommaOrEnd => match self.peek() {
                    None => return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos)),
                    Some(b',') => {
                        self.pos += 1;
                        skip_ws(self.bytes, &mut self.pos);
                        self.parse_member_key()?;
                        self.state = Expect::Value;
                    }
                    Some(b'}') => {
                        self.pos += 1;
                        self.close_object()?;
                        self.state = self.after_value();
                    }
                    Some(_) => return Err(self.err(JsonErrorKind::ExpectedCommaOrEnd, self.pos)),
                },
                Expect::Eof => {
                    if self.pos == self.bytes.len() {
                        return Ok(());
                    }
                    return Err(self.err(JsonErrorKind::TrailingCharacters, self.pos));
                }
            }
        }
    }

    fn parse_value(&mut self) -> Result<(), JsonError> {
        let Some(b) = self.peek() else {
            return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos));
        };
        match b {
            b'[' => {
                self.count_value()?;
                if self.tape.frames.len() >= self.options.max_depth {
                    return Err(self.err(JsonErrorKind::MaxDepthExceeded, self.pos));
                }
                self.pos += 1;
                self.bump_parent_count();
                let open_idx = self.tape.push_open_array();
                self.tape.frames.push(Frame::Array { open_idx, count: 0 });
                self.state = Expect::ArrayFirst;
            }
            b'{' => {
                self.count_value()?;
                if self.tape.frames.len() >= self.options.max_depth {
                    return Err(self.err(JsonErrorKind::MaxDepthExceeded, self.pos));
                }
                self.pos += 1;
                self.bump_parent_count();
                let open_idx = self.tape.push_open_object();
                let keys_start = self.tape.keys.len();
                self.tape.frames.push(Frame::Object {
                    open_idx,
                    count: 0,
                    keys_start,
                });
                self.state = Expect::ObjectFirst;
            }
            b'"' => {
                self.count_value()?;
                self.bump_parent_count();
                parse_string(self.input, self.bytes, &mut self.pos, self.tape)?;
                self.state = self.after_value();
            }
            b't' => {
                self.count_value()?;
                parse_literal(self.input, self.bytes, &mut self.pos, b"true")?;
                self.bump_parent_count();
                self.tape.push_bool(true);
                self.state = self.after_value();
            }
            b'f' => {
                self.count_value()?;
                parse_literal(self.input, self.bytes, &mut self.pos, b"false")?;
                self.bump_parent_count();
                self.tape.push_bool(false);
                self.state = self.after_value();
            }
            b'n' => {
                self.count_value()?;
                parse_literal(self.input, self.bytes, &mut self.pos, b"null")?;
                self.bump_parent_count();
                self.tape.push_null();
                self.state = self.after_value();
            }
            b'-' | b'0'..=b'9' => {
                self.count_value()?;
                self.bump_parent_count();
                parse_number(self.input, self.bytes, &mut self.pos, self.tape)?;
                self.state = self.after_value();
            }
            _ => return Err(self.err(JsonErrorKind::ExpectedValue, self.pos)),
        }
        Ok(())
    }

    fn parse_member_key(&mut self) -> Result<(), JsonError> {
        let Some(b) = self.peek() else {
            return Err(self.err(JsonErrorKind::UnexpectedEof, self.pos));
        };
        if b != b'"' {
            return Err(self.err(JsonErrorKind::ExpectedObjectKey, self.pos));
        }
        let src_offset = self.pos;
        let word_idx = self.tape.words.len();
        parse_string(self.input, self.bytes, &mut self.pos, self.tape)?;
        if self.options.reject_duplicate_keys {
            self.record_object_key(word_idx, src_offset)?;
        }
        skip_ws(self.bytes, &mut self.pos);
        match self.peek() {
            None => Err(self.err(JsonErrorKind::UnexpectedEof, self.pos)),
            Some(b':') => {
                self.pos += 1;
                Ok(())
            }
            Some(_) => Err(self.err(JsonErrorKind::ExpectedColon, self.pos)),
        }
    }

    fn record_object_key(&mut self, word_idx: usize, src_offset: usize) -> Result<(), JsonError> {
        let keys_start = match self.tape.frames.last().copied() {
            Some(Frame::Object { keys_start, .. }) => keys_start,
            _ => unreachable!("record_object_key called outside object frame"),
        };
        let key_str = str_at_parts(&self.tape.words, &self.tape.arena, self.input, word_idx);
        let hash = fnv1a_64(key_str.as_bytes());
        let existing = &self.tape.keys[keys_start..];
        if existing.len() < DUP_LINEAR_LIMIT {
            for entry in existing {
                if entry.hash == hash
                    && str_at_parts(
                        &self.tape.words,
                        &self.tape.arena,
                        self.input,
                        entry.word_idx,
                    ) == key_str
                {
                    return Err(self.err(JsonErrorKind::DuplicateKey, src_offset));
                }
            }
        }
        self.tape.keys.push(KeyEntry {
            hash,
            word_idx,
            src_offset,
        });
        Ok(())
    }

    fn close_array(&mut self) {
        match self.tape.frames.pop() {
            Some(Frame::Array { open_idx, count }) => self.tape.close_array(open_idx, count),
            _ => unreachable!("close_array called outside array frame"),
        }
    }

    fn close_object(&mut self) -> Result<(), JsonError> {
        let (open_idx, count, keys_start) = match self.tape.frames.pop() {
            Some(Frame::Object {
                open_idx,
                count,
                keys_start,
            }) => (open_idx, count, keys_start),
            _ => unreachable!("close_object called outside object frame"),
        };
        if self.options.reject_duplicate_keys {
            let dup_offset = find_duplicate_large(
                &mut self.tape.keys[keys_start..],
                &self.tape.words,
                &self.tape.arena,
                self.input,
            );
            self.tape.keys.truncate(keys_start);
            if let Some(offset) = dup_offset {
                return Err(self.err(JsonErrorKind::DuplicateKey, offset));
            }
        }
        self.tape.close_object(open_idx, count);
        Ok(())
    }

    #[inline]
    fn count_value(&mut self) -> Result<(), JsonError> {
        if self.values >= self.options.max_values {
            return Err(self.err(JsonErrorKind::MaxValuesExceeded, self.pos));
        }
        self.values += 1;
        Ok(())
    }

    #[inline]
    fn bump_parent_count(&mut self) {
        match self.tape.frames.last_mut() {
            Some(Frame::Array { count, .. } | Frame::Object { count, .. }) => *count += 1,
            None => {}
        }
    }

    #[inline]
    fn after_value(&self) -> Expect {
        match self.tape.frames.last() {
            None => Expect::Eof,
            Some(Frame::Array { .. }) => Expect::ArrayCommaOrEnd,
            Some(Frame::Object { .. }) => Expect::ObjectCommaOrEnd,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    #[cold]
    fn err(&self, kind: JsonErrorKind, offset: usize) -> JsonError {
        JsonError::at(kind, self.input, offset)
    }
}

#[cold]
fn find_duplicate_large(
    keys: &mut [KeyEntry],
    words: &[u64],
    arena: &str,
    input: &str,
) -> Option<usize> {
    if keys.len() <= DUP_LINEAR_LIMIT {
        return None;
    }
    keys.sort_unstable_by(|a, b| {
        a.hash
            .cmp(&b.hash)
            .then_with(|| {
                str_at_parts(words, arena, input, a.word_idx)
                    .cmp(str_at_parts(words, arena, input, b.word_idx))
            })
            .then_with(|| a.src_offset.cmp(&b.src_offset))
    });
    let mut earliest: Option<usize> = None;
    for pair in keys.windows(2) {
        if pair[0].hash == pair[1].hash
            && str_at_parts(words, arena, input, pair[0].word_idx)
                == str_at_parts(words, arena, input, pair[1].word_idx)
        {
            earliest = Some(earliest.map_or(pair[1].src_offset, |cur| cur.min(pair[1].src_offset)));
        }
    }
    earliest
}

#[inline]
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = FNV_OFFSET_BASIS;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}
