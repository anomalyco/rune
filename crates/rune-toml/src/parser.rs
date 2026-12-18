//! Iterative TOML v1.0 / v1.1 parser.

use alloc::string::String;
use alloc::vec::Vec;

use crate::arena::{Arena, TableKind};
use crate::error::{Span, TomlError, TomlErrorKind};
use crate::lex::Lexer;
use crate::span::{EntrySpan, InlineTableSpan, SectionSpan, SpanIndex, line_span_of};
use crate::value::Value;

/// Default maximum nesting depth for arrays, inline tables, and table key paths.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// TOML specification version enforced during parsing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TomlVersion {
    /// Strict TOML v1.0.0 grammar.
    V1_0,
    /// TOML v1.1.0 grammar (default): extends v1.0.0 with `\e` and `\xHH`
    /// basic-string escapes, omitted seconds in time values, and multiline
    /// inline tables with comments and optional trailing commas.
    #[default]
    V1_1,
}

impl TomlVersion {
    /// Returns `true` when TOML v1.1.0 grammar extensions are enabled.
    #[inline]
    pub(crate) const fn is_v1_1(self) -> bool {
        matches!(self, Self::V1_1)
    }
}

/// Options controlling TOML parsing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseOptions {
    /// Maximum nesting depth permitted across arrays, inline tables, and key paths.
    pub max_depth: usize,
    /// TOML specification version enforced during parsing (default: [`TomlVersion::V1_1`]).
    pub version: TomlVersion,
}

impl ParseOptions {
    /// Creates default parse options (`max_depth = DEFAULT_MAX_DEPTH`,
    /// `version = TomlVersion::V1_1`).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            version: TomlVersion::V1_1,
        }
    }

    /// Creates strict TOML v1.0.0 parse options (`max_depth = DEFAULT_MAX_DEPTH`,
    /// `version = TomlVersion::V1_0`).
    #[inline]
    #[must_use]
    pub const fn strict_v1_0() -> Self {
        Self::new().version(TomlVersion::V1_0)
    }

    /// Sets the maximum allowed nesting depth.
    #[inline]
    #[must_use]
    pub const fn max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Sets the TOML specification version enforced during parsing.
    #[inline]
    #[must_use]
    pub const fn version(mut self, version: TomlVersion) -> Self {
        self.version = version;
        self
    }
}

impl Default for ParseOptions {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Parses a complete TOML document using [`ParseOptions::default`] ([`TomlVersion::V1_1`]).
///
/// A leading UTF-8 byte-order mark (`U+FEFF`) is rejected; callers that accept
/// BOM-prefixed inputs should strip it before calling this function
/// (`input.strip_prefix('\u{FEFF}').unwrap_or(input)`).
pub fn parse(input: &str) -> Result<Value, TomlError> {
    parse_with(input, ParseOptions::default())
}

/// Parses a complete TOML document with explicit [`ParseOptions`].
///
/// Use [`ParseOptions::strict_v1_0`] to enforce strict TOML v1.0.0 grammar.
/// A leading UTF-8 byte-order mark (`U+FEFF`) is rejected regardless of
/// [`ParseOptions::version`]; strip it before calling if desired.
pub fn parse_with(input: &str, options: ParseOptions) -> Result<Value, TomlError> {
    let mut parser = Parser::new(input, options, false);
    parser.parse_document()?;
    Ok(parser.arena.into_value())
}

/// Parses a TOML document and returns both the root [`Value`] and its [`SpanIndex`].
pub(crate) fn parse_indexed(
    input: &str,
    options: ParseOptions,
) -> Result<(Value, SpanIndex), TomlError> {
    let mut parser = Parser::new(input, options, true);
    parser.parse_document()?;
    let spans = parser.spans.expect("indexed parser initializes SpanIndex");
    Ok((parser.arena.into_value(), spans))
}

struct PendingInlineEntry {
    target_table: usize,
    leaf_key: String,
    full_path: Vec<String>,
    stmt_start: usize,
}

enum ValFrame {
    Array {
        node_idx: usize,
        depth: usize,
        start: usize,
    },
    InlineTable {
        node_idx: usize,
        start: usize,
        pending_base: usize,
        span_idx: Option<usize>,
        path: Vec<String>,
        in_aot: bool,
        entry: PendingInlineEntry,
    },
}

struct Parser<'a> {
    lex: Lexer<'a>,
    arena: Arena,
    current_table: usize,
    spans: Option<SpanIndex>,
    current_path: Vec<String>,
    active_section: Option<usize>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str, options: ParseOptions, track_spans: bool) -> Self {
        let (spans, active_section) = if track_spans {
            let mut index = SpanIndex::default();
            index.sections.push(SectionSpan {
                path: Vec::new(),
                header_line: None,
                last_entry_end: 0,
                in_aot: false,
            });
            (Some(index), Some(0))
        } else {
            (None, None)
        };
        Self {
            lex: Lexer::new(input, options.version),
            arena: Arena::new(options.max_depth),
            current_table: 0,
            spans,
            current_path: Vec::new(),
            active_section,
        }
    }

    fn skip_inline_ws(&mut self) -> Result<(), TomlError> {
        if self.lex.version().is_v1_1() {
            self.lex.skip_ws_comment_newlines()
        } else {
            self.lex.skip_ws();
            self.reject_inline_newline()
        }
    }

    fn reject_inline_newline(&self) -> Result<(), TomlError> {
        match self.lex.peek() {
            Some(b'\r') if self.lex.peek_at(1) != Some(b'\n') => {
                Err(self.lex.err(TomlErrorKind::BareCarriageReturn, self.lex.pos()))
            }
            Some(b'\n' | b'\r' | b'#') => {
                Err(self.lex.err(TomlErrorKind::NewlineInInlineTable, self.lex.pos()))
            }
            _ => Ok(()),
        }
    }

    fn parse_document(&mut self) -> Result<(), TomlError> {
        loop {
            self.lex.skip_ws_comment_newlines()?;
            match self.lex.peek() {
                None => break,
                Some(b'[') => self.parse_header(self.lex.peek_at(1) == Some(b'['))?,
                Some(_) => self.parse_top_keyval()?,
            }
        }
        self.arena.seal_pending(0, TableKind::Explicit);
        Ok(())
    }

    fn parse_header(&mut self, is_aot: bool) -> Result<(), TomlError> {
        self.arena.seal_pending(0, TableKind::Explicit);
        let open = self.lex.pos();
        let brackets = if is_aot { 2 } else { 1 };
        self.lex.advance(brackets);
        self.lex.skip_ws();
        let (keys, _) = self.lex.scan_key()?;
        self.lex.skip_ws();
        let close_ok = if is_aot {
            self.lex.peek() == Some(b']') && self.lex.peek_at(1) == Some(b']')
        } else {
            self.lex.peek() == Some(b']')
        };
        if !close_ok {
            return Err(self.lex.err(TomlErrorKind::ExpectedTableClose, self.lex.pos()));
        }
        self.lex.advance(brackets);
        let close_end = self.lex.pos();
        self.lex.expect_eol_or_eof()?;

        let (table_idx, in_aot) = self
            .arena
            .open_header(&keys, is_aot)
            .map_err(|kind| self.lex.err(kind, open))?;
        self.current_table = table_idx;
        self.current_path.clear();
        self.current_path.extend(keys.iter().cloned());
        self.active_section = None;

        if let Some(spans) = &mut self.spans {
            let header_line = line_span_of(self.lex.input(), Span::new(open, close_end));
            let idx = spans.sections.len();
            spans.sections.push(SectionSpan {
                path: keys,
                header_line: Some(header_line),
                last_entry_end: header_line.end,
                in_aot: is_aot || in_aot,
            });
            self.active_section = Some(idx);
        }
        Ok(())
    }

    fn parse_top_keyval(&mut self) -> Result<(), TomlError> {
        let stmt_start = self.lex.pos();
        let (mut keys, _) = self.lex.scan_key()?;
        self.lex.skip_ws();
        if self.lex.peek() != Some(b'=') {
            return Err(self.lex.err(TomlErrorKind::ExpectedEquals, self.lex.pos()));
        }
        self.lex.advance(1);
        self.lex.skip_ws();

        let (target_table, target_depth) = self
            .arena
            .resolve_dotted_target(self.current_table, &keys)
            .map_err(|kind| self.lex.err(kind, stmt_start))?;
        let in_aot = self.arena.table_in_aot(target_table);
        let full_path = if self.spans.is_some() && !in_aot {
            let mut path = Vec::with_capacity(self.current_path.len() + keys.len());
            path.extend(self.current_path.iter().cloned());
            path.extend(keys.iter().cloned());
            Some(path)
        } else {
            None
        };

        let (val_node, val_span) = self.parse_value(target_depth, full_path.clone(), in_aot)?;
        self.lex.expect_eol_or_eof()?;

        let leaf_key = keys.pop().expect("scan_key returns non-empty keys");
        self.arena.table_insert(target_table, leaf_key, val_node);

        if let Some(spans) = &mut self.spans {
            let line_span = line_span_of(self.lex.input(), Span::new(stmt_start, val_span.end));
            if let Some(sec_idx) = self.active_section {
                spans.sections[sec_idx].last_entry_end = line_span.end;
            }
            if let Some(path) = full_path {
                spans.entries.push(EntrySpan {
                    path,
                    val_span,
                    line_span: Some(line_span),
                    section_idx: self.active_section,
                    parent_inline: None,
                });
            }
        }
        Ok(())
    }

    fn start_inline_entry(
        &mut self,
        tbl_node: usize,
        span_idx: Option<usize>,
        table_path: &[String],
    ) -> Result<PendingInlineEntry, TomlError> {
        let stmt_start = self.lex.pos();
        let (mut keys, _) = self.lex.scan_key()?;
        self.lex.skip_ws();
        if self.lex.peek() != Some(b'=') {
            return Err(self.lex.err(TomlErrorKind::ExpectedEquals, self.lex.pos()));
        }
        self.lex.advance(1);
        self.lex.skip_ws();
        self.reject_inline_newline()?;
        let (target_table, _) = self
            .arena
            .resolve_dotted_target(tbl_node, &keys)
            .map_err(|kind| self.lex.err(kind, stmt_start))?;
        let full_path = if span_idx.is_some() {
            let mut path = Vec::with_capacity(table_path.len() + keys.len());
            path.extend(table_path.iter().cloned());
            path.extend(keys.iter().cloned());
            path
        } else {
            Vec::new()
        };
        let leaf_key = keys.pop().expect("scan_key returns non-empty keys");
        Ok(PendingInlineEntry {
            target_table,
            leaf_key,
            full_path,
            stmt_start,
        })
    }

    fn parse_value(
        &mut self,
        base_depth: usize,
        record_path: Option<Vec<String>>,
        in_aot: bool,
    ) -> Result<(usize, Span), TomlError> {
        let mut frames: Vec<ValFrame> = Vec::new();
        let mut next_path = record_path;
        let mut next_depth = base_depth;
        let mut next_in_aot = in_aot;
        let mut array_depth = 0usize;

        'value: loop {
            let val_start = self.lex.pos();
            let (mut val_node, mut val_span) = match self.lex.peek() {
                Some(b'[') => {
                    let depth = self
                        .arena
                        .check_child_depth(next_depth)
                        .map_err(|kind| self.lex.err(kind, val_start))?;
                    self.lex.advance(1);
                    let node_idx = self.arena.push_static_array();
                    self.lex.skip_ws_comment_newlines()?;
                    if self.lex.peek() == Some(b']') {
                        self.lex.advance(1);
                        (node_idx, Span::new(val_start, self.lex.pos()))
                    } else {
                        next_path = None;
                        next_depth = depth;
                        array_depth += 1;
                        next_in_aot = true;
                        frames.push(ValFrame::Array {
                            node_idx,
                            depth,
                            start: val_start,
                        });
                        continue 'value;
                    }
                }
                Some(b'{') => {
                    let depth = self
                        .arena
                        .check_child_depth(next_depth)
                        .map_err(|kind| self.lex.err(kind, val_start))?;
                    self.lex.advance(1);
                    let node_idx = self.arena.push_table(TableKind::Inline, depth, next_in_aot);
                    let pending_base = self.arena.pending_mark();
                    let table_path = next_path.take().unwrap_or_default();
                    let span_idx = if array_depth == 0 && !next_in_aot && !table_path.is_empty() {
                        self.spans.as_mut().map(|spans| {
                            let idx = spans.inline_tables.len();
                            spans.inline_tables.push(InlineTableSpan {
                                path: table_path.clone(),
                                open_brace: val_start,
                                close_brace: val_start,
                                entries: Vec::new(),
                            });
                            idx
                        })
                    } else {
                        None
                    };
                    self.skip_inline_ws()?;
                    match self.lex.peek() {
                        Some(b'}') => {
                            let close_pos = self.lex.pos();
                            self.lex.advance(1);
                            if let (Some(spans), Some(si)) = (&mut self.spans, span_idx) {
                                spans.inline_tables[si].close_brace = close_pos;
                            }
                            self.arena.seal_pending(pending_base, TableKind::Inline);
                            (node_idx, Span::new(val_start, close_pos + 1))
                        }
                        _ => {
                            let entry = self.start_inline_entry(node_idx, span_idx, &table_path)?;
                            next_depth = self.arena.table_depth(entry.target_table);
                            next_path = span_idx.map(|_| entry.full_path.clone());
                            frames.push(ValFrame::InlineTable {
                                node_idx,
                                start: val_start,
                                pending_base,
                                span_idx,
                                path: table_path,
                                in_aot: next_in_aot,
                                entry,
                            });
                            continue 'value;
                        }
                    }
                }
                _ => {
                    let (scalar, span) = self.lex.scan_scalar_value()?;
                    (self.arena.push_scalar(scalar), span)
                }
            };

            loop {
                let Some(top) = frames.last_mut() else {
                    return Ok((val_node, val_span));
                };
                match top {
                    ValFrame::Array {
                        node_idx,
                        depth,
                        start,
                    } => {
                        let (arr_node, arr_depth, arr_start) = (*node_idx, *depth, *start);
                        self.arena.array_push(arr_node, val_node);
                        self.lex.skip_ws_comment_newlines()?;
                        match self.lex.peek() {
                            Some(b',') => {
                                self.lex.advance(1);
                                self.lex.skip_ws_comment_newlines()?;
                                if self.lex.peek() == Some(b']') {
                                    self.lex.advance(1);
                                    frames.pop();
                                    array_depth -= 1;
                                    val_node = arr_node;
                                    val_span = Span::new(arr_start, self.lex.pos());
                                    continue;
                                }
                                next_depth = arr_depth;
                                next_path = None;
                                next_in_aot = true;
                                continue 'value;
                            }
                            Some(b']') => {
                                self.lex.advance(1);
                                frames.pop();
                                array_depth -= 1;
                                val_node = arr_node;
                                val_span = Span::new(arr_start, self.lex.pos());
                                continue;
                            }
                            None => return Err(self.lex.err(TomlErrorKind::UnexpectedEof, self.lex.pos())),
                            Some(_) => return Err(self.lex.err(TomlErrorKind::ExpectedCommaOrEnd, self.lex.pos())),
                        }
                    }
                    ValFrame::InlineTable {
                        node_idx,
                        start,
                        pending_base,
                        span_idx,
                        path,
                        in_aot: tbl_in_aot,
                        entry,
                    } => {
                        let (tbl_node, tbl_start, p_base, s_idx, parent_in_aot) =
                            (*node_idx, *start, *pending_base, *span_idx, *tbl_in_aot);
                        let stmt_span = Span::new(entry.stmt_start, val_span.end);
                        let leaf_key = core::mem::take(&mut entry.leaf_key);
                        let full_path = core::mem::take(&mut entry.full_path);

                        self.arena.table_insert(entry.target_table, leaf_key, val_node);
                        if let (Some(spans), Some(si)) = (&mut self.spans, s_idx) {
                            let entry_pos = spans.inline_tables[si].entries.len();
                            spans.inline_tables[si].entries.push(stmt_span);
                            spans.entries.push(EntrySpan {
                                path: full_path,
                                val_span,
                                line_span: None,
                                section_idx: None,
                                parent_inline: Some((si, entry_pos)),
                            });
                        }

                        self.skip_inline_ws()?;
                        match self.lex.peek() {
                            Some(b',') => {
                                self.lex.advance(1);
                                self.skip_inline_ws()?;
                                if self.lex.peek() == Some(b'}') {
                                    if !self.lex.version().is_v1_1() {
                                        return Err(self.lex.err(
                                            TomlErrorKind::TrailingCommaInInlineTable,
                                            self.lex.pos(),
                                        ));
                                    }
                                    let close_pos = self.lex.pos();
                                    self.lex.advance(1);
                                    if let (Some(spans), Some(si)) = (&mut self.spans, s_idx) {
                                        spans.inline_tables[si].close_brace = close_pos;
                                    }
                                    self.arena.seal_pending(p_base, TableKind::Inline);
                                    frames.pop();
                                    val_node = tbl_node;
                                    val_span = Span::new(tbl_start, close_pos + 1);
                                    continue;
                                }
                                let new_entry = self.start_inline_entry(tbl_node, s_idx, path)?;
                                next_depth = self.arena.table_depth(new_entry.target_table);
                                next_in_aot = parent_in_aot;
                                next_path = s_idx.map(|_| new_entry.full_path.clone());
                                *entry = new_entry;
                                continue 'value;
                            }
                            Some(b'}') => {
                                let close_pos = self.lex.pos();
                                self.lex.advance(1);
                                if let (Some(spans), Some(si)) = (&mut self.spans, s_idx) {
                                    spans.inline_tables[si].close_brace = close_pos;
                                }
                                self.arena.seal_pending(p_base, TableKind::Inline);
                                frames.pop();
                                val_node = tbl_node;
                                val_span = Span::new(tbl_start, close_pos + 1);
                                continue;
                            }
                            None => return Err(self.lex.err(TomlErrorKind::UnexpectedEof, self.lex.pos())),
                            Some(_) => return Err(self.lex.err(TomlErrorKind::ExpectedCommaOrEnd, self.lex.pos())),
                        }
                    }
                }
            }
        }
    }
}
