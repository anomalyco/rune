//! Strict TOML v1.0.0 iterative parser.

use alloc::borrow::Cow;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arena::{Arena, TableKind};
use crate::error::{Span, TomlError, TomlErrorKind};
use crate::lex::Lexer;
use crate::span::{EntrySpan, InlineTableSpan, SectionSpan, SpanIndex, line_span_of};
use crate::value::Value;

/// Default maximum nesting depth for arrays, inline tables, and table key paths.
pub const DEFAULT_MAX_DEPTH: usize = 128;

/// Options controlling TOML v1.0 parsing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ParseOptions {
    /// Maximum nesting depth permitted across arrays, inline tables, and key paths.
    pub max_depth: usize,
}

impl Default for ParseOptions {
    #[inline]
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
        }
    }
}

/// Parses a complete TOML v1.0 document using [`ParseOptions::default`].
pub fn parse(input: &str) -> Result<Value, TomlError> {
    parse_with(input, ParseOptions::default())
}

/// Parses a complete TOML v1.0 document with explicit [`ParseOptions`].
pub fn parse_with(input: &str, options: ParseOptions) -> Result<Value, TomlError> {
    let mut parser = Parser::new(input, options.max_depth, false);
    parser.parse_document()?;
    Ok(parser.arena.into_value())
}

/// Parses a TOML v1.0 document and returns both the root [`Value`] and its [`SpanIndex`].
pub(crate) fn parse_indexed(
    input: &str,
    options: ParseOptions,
) -> Result<(Value, SpanIndex), TomlError> {
    let mut parser = Parser::new(input, options.max_depth, true);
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

fn build_full_path(prefix: &[String], suffix: &[Cow<'_, str>]) -> Vec<String> {
    let mut path = Vec::with_capacity(prefix.len() + suffix.len());
    path.extend(prefix.iter().cloned());
    for seg in suffix {
        let key: &str = seg.as_ref();
        path.push(String::from(key));
    }
    path
}

struct Parser<'a> {
    lex: Lexer<'a>,
    arena: Arena,
    current_table: usize,
    spans: Option<SpanIndex>,
    current_path: Vec<String>,
    active_section: Option<usize>,
    keys_scratch: Vec<Cow<'a, str>>,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str, max_depth: usize, track_spans: bool) -> Self {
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
            lex: Lexer::new(input),
            arena: Arena::new(max_depth),
            current_table: 0,
            spans,
            current_path: Vec::new(),
            active_section,
            keys_scratch: Vec::new(),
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
        self.lex.scan_key_into(&mut self.keys_scratch)?;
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
            .open_header(&self.keys_scratch, is_aot)
            .map_err(|kind| self.lex.err(kind, open))?;
        self.current_table = table_idx;
        self.active_section = None;

        if let Some(spans) = &mut self.spans {
            self.current_path.clear();
            self.current_path.reserve(self.keys_scratch.len());
            for seg in &self.keys_scratch {
                let key: &str = seg.as_ref();
                self.current_path.push(String::from(key));
            }
            let path = self.keys_scratch.drain(..).map(Cow::into_owned).collect();
            let header_line = line_span_of(self.lex.input(), Span::new(open, close_end));
            let idx = spans.sections.len();
            spans.sections.push(SectionSpan {
                path,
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
        self.lex.scan_key_into(&mut self.keys_scratch)?;
        self.lex.skip_ws();
        if self.lex.peek() != Some(b'=') {
            return Err(self.lex.err(TomlErrorKind::ExpectedEquals, self.lex.pos()));
        }
        self.lex.advance(1);
        self.lex.skip_ws();

        let (target_table, target_depth) = self
            .arena
            .resolve_dotted_target(self.current_table, &self.keys_scratch)
            .map_err(|kind| self.lex.err(kind, stmt_start))?;
        let in_aot = self.arena.table_in_aot(target_table);
        let full_path = if self.spans.is_some() && !in_aot {
            Some(build_full_path(&self.current_path, &self.keys_scratch))
        } else {
            None
        };
        let value_path = if self.spans.is_some() && self.lex.peek() == Some(b'{') {
            full_path.clone()
        } else {
            None
        };
        let Some(leaf_key) = self.keys_scratch.pop() else {
            return Err(self.lex.err(TomlErrorKind::ExpectedKey, stmt_start));
        };

        let (val_node, val_span) = self.parse_value(target_depth, value_path, in_aot)?;
        self.lex.expect_eol_or_eof()?;

        self.arena
            .table_insert(target_table, leaf_key.into_owned(), val_node);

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
        self.lex.scan_key_into(&mut self.keys_scratch)?;
        self.lex.skip_ws();
        if self.lex.peek() != Some(b'=') {
            return Err(self.lex.err(TomlErrorKind::ExpectedEquals, self.lex.pos()));
        }
        self.lex.advance(1);
        self.lex.skip_ws();
        if matches!(self.lex.peek(), Some(b'\n' | b'\r' | b'#')) {
            return Err(self.lex.err(TomlErrorKind::NewlineInInlineTable, self.lex.pos()));
        }
        let (target_table, _) = self
            .arena
            .resolve_dotted_target(tbl_node, &self.keys_scratch)
            .map_err(|kind| self.lex.err(kind, stmt_start))?;
        let full_path = if span_idx.is_some() {
            build_full_path(table_path, &self.keys_scratch)
        } else {
            Vec::new()
        };
        let Some(leaf_key) = self.keys_scratch.pop() else {
            return Err(self.lex.err(TomlErrorKind::ExpectedKey, stmt_start));
        };
        Ok(PendingInlineEntry {
            target_table,
            leaf_key: leaf_key.into_owned(),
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
                    self.lex.skip_ws_comment_newlines()?;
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
                            next_path = if span_idx.is_some() && self.lex.peek() == Some(b'{') {
                                Some(entry.full_path.clone())
                            } else {
                                None
                            };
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

                        self.lex.skip_ws_comment_newlines()?;
                        match self.lex.peek() {
                            Some(b',') => {
                                self.lex.advance(1);
                                self.lex.skip_ws_comment_newlines()?;
                                if self.lex.peek() == Some(b'}') {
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
                                next_path = if s_idx.is_some() && self.lex.peek() == Some(b'{') {
                                    Some(new_entry.full_path.clone())
                                } else {
                                    None
                                };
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

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec::Vec;

    use crate::error::TomlErrorKind;
    use crate::value::Value;

    use super::{ParseOptions, parse, parse_indexed};

    fn assert_path(actual: &[String], expected: &[&str]) {
        let borrowed: Vec<&str> = actual.iter().map(String::as_str).collect();
        assert_eq!(borrowed.as_slice(), expected);
    }

    #[test]
    fn repeated_dotted_keys_and_parse_indexed_parity() {
        let doc = concat!(
            "# leading comment spanning multiple 8-byte SWAR chunks\twith café\r\n",
            "alpha_beta_gamma_delta = \"unquoted-style-long-value-0123456789\"\n",
            "'literal_key_0123456789' = 'literal_val_0123456789\\n'\n",
            "\"escaped\\\"key\\nline\" = 7\n",
            "a.b.c = 1\n",
            "a.b.d = 2\n",
            "a.e = [10, { inside_arr = true }]\n",
            "empty_inline = {}\n",
            "cfg = { x = 1, p.q = 2, p.r = 3, nested = { deep = 'ok' } }\n",
            "[pkg.meta.one]\n",
            "k = 11\n",
            "[pkg.meta.two]\n",
            "k = 22\n",
            "[[items]]\n",
            "name = \"first\"\n",
            "[[items]]\n",
            "name = \"second\"\n",
        );

        let plain = parse(doc);
        let indexed = parse_indexed(doc, ParseOptions::default());
        assert!(plain.is_ok(), "parse failed: {plain:?}");
        assert!(indexed.is_ok(), "parse_indexed failed: {indexed:?}");
        if let (Ok(root), Ok((idx_root, spans))) = (plain, indexed) {
            assert_eq!(root, idx_root);
            assert_eq!(
                root.get_path(&["a", "b", "c"]).and_then(Value::as_integer),
                Some(1)
            );
            assert_eq!(
                root.get_path(&["a", "b", "d"]).and_then(Value::as_integer),
                Some(2)
            );
            assert_eq!(
                root.get("escaped\"key\nline").and_then(Value::as_integer),
                Some(7)
            );
            assert_eq!(
                root.get_path(&["cfg", "nested", "deep"])
                    .and_then(Value::as_str),
                Some("ok")
            );
            assert_eq!(
                root.get_path(&["pkg", "meta", "two", "k"])
                    .and_then(Value::as_integer),
                Some(22)
            );

            assert_eq!(spans.sections.len(), 5);
            assert_path(&spans.sections[0].path, &[]);
            assert_path(&spans.sections[1].path, &["pkg", "meta", "one"]);
            assert_path(&spans.sections[2].path, &["pkg", "meta", "two"]);
            assert_path(&spans.sections[3].path, &["items"]);
            assert!(spans.sections[3].in_aot);
            assert_path(&spans.sections[4].path, &["items"]);
            assert!(spans.sections[4].in_aot);

            assert_eq!(spans.inline_tables.len(), 3);
            assert_path(&spans.inline_tables[0].path, &["empty_inline"]);
            assert!(spans.inline_tables[0].entries.is_empty());
            assert_path(&spans.inline_tables[1].path, &["cfg"]);
            assert_eq!(spans.inline_tables[1].entries.len(), 4);
            assert_path(&spans.inline_tables[2].path, &["cfg", "nested"]);
            assert_eq!(spans.inline_tables[2].entries.len(), 1);

            let bytes = doc.as_bytes();
            for it in &spans.inline_tables {
                assert_eq!(bytes[it.open_brace], b'{');
                assert_eq!(bytes[it.close_brace], b'}');
            }

            let entry_paths: Vec<Vec<&str>> = spans
                .entries
                .iter()
                .map(|e| e.path.iter().map(String::as_str).collect())
                .collect();
            assert!(entry_paths.iter().any(|p| p.as_slice() == ["a", "b", "d"]));
            assert!(
                entry_paths
                    .iter()
                    .any(|p| p.as_slice() == ["cfg", "nested", "deep"])
            );
            assert!(
                !entry_paths
                    .iter()
                    .any(|p| p.as_slice() == ["items", "name"])
            );
        }
    }

    #[test]
    fn dotted_key_and_header_error_parity() {
        let cases = [
            ("a.b = 1\na.b = 2\n", TomlErrorKind::DuplicateKey, 8),
            ("[a.b]\n[a.b]\n", TomlErrorKind::DuplicateTable, 6),
            (
                "a = { b = 1 }\na.c = 2\n",
                TomlErrorKind::ImmutableInlineTable,
                14,
            ),
            ("a = 1\n[a.b]\n", TomlErrorKind::RedefinedTable, 6),
            ("\"\"\"a\"\"\" = 1\n", TomlErrorKind::MultilineKey, 0),
        ];
        for (input, kind, offset) in cases {
            let err = parse(input).err();
            assert!(err.is_some(), "expected error for {input:?}");
            if let Some(found) = err {
                assert_eq!(found.kind, kind, "input: {input:?}");
                assert_eq!(found.offset, offset, "input: {input:?}");
            }
            assert_eq!(parse_indexed(input, ParseOptions::default()).err(), err);
        }
    }
}
