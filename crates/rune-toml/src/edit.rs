//! Span-tracking TOML document supporting surgical, format-preserving edits.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::str::FromStr;

use crate::error::{TomlError, TomlErrorKind};
use crate::parser::{ParseOptions, parse_indexed};
use crate::span::{InlineTableSpan, SpanIndex};
use crate::value::{Value, values_identical};
use crate::writer::{
    format_kv_line, format_table_section, format_value, validate_value, write_dotted_key,
};

/// Editable TOML v1.0 document that preserves untouched comments, whitespace,
/// line endings, and formatting.
///
/// Unmodified documents (and no-op `set` calls whose value matches the existing
/// entry bit-for-bit) round-trip verbatim through [`DocumentMut::as_str`] and
/// [`fmt::Display`].
///
/// Each mutation splices only the targeted source span and re-parses the
/// updated text atomically so spans and parsed values remain strictly in sync
/// across consecutive edits (for example updating `git`, inserting `rev`, and
/// removing `branch`/`tag` inside the same inline table).
#[derive(Clone, Debug)]
pub struct DocumentMut {
    source: String,
    root: Value,
    index: SpanIndex,
}

impl Default for DocumentMut {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for DocumentMut {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for DocumentMut {}

impl fmt::Display for DocumentMut {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

impl FromStr for DocumentMut {
    type Err = TomlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl DocumentMut {
    /// Creates an empty editable TOML document.
    #[must_use]
    pub fn new() -> Self {
        let (root, index) =
            parse_indexed("", ParseOptions::default()).expect("empty TOML document is valid");
        Self {
            source: String::new(),
            root,
            index,
        }
    }

    /// Parses `input` into a span-tracked [`DocumentMut`].
    pub fn parse(input: &str) -> Result<Self, TomlError> {
        let (root, index) = parse_indexed(input, ParseOptions::default())?;
        Ok(Self {
            source: String::from(input),
            root,
            index,
        })
    }

    /// Returns the current TOML source text.
    #[inline]
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.source.as_str()
    }

    /// Consumes the document and returns its TOML source text.
    #[inline]
    #[must_use]
    pub fn into_string(self) -> String {
        self.source
    }

    /// Returns the parsed root [`Value::Table`].
    #[inline]
    #[must_use]
    pub fn as_value(&self) -> &Value {
        &self.root
    }

    /// Consumes the document and returns its parsed root [`Value::Table`].
    #[inline]
    #[must_use]
    pub fn into_value(self) -> Value {
        self.root
    }

    /// Looks up a nested value by decoded key segments.
    #[must_use]
    pub fn get(&self, path: &[&str]) -> Option<&Value> {
        self.root.get_path(path)
    }

    /// Looks up a top-level value by decoded key.
    #[must_use]
    pub fn get_key(&self, key: &str) -> Option<&Value> {
        self.root.get(key)
    }

    /// Returns `true` if `path` resolves to an existing value in the document.
    #[must_use]
    pub fn contains(&self, path: &[&str]) -> bool {
        self.root.get_path(path).is_some()
    }

    /// Sets `path` to `value`, returning `Ok(true)` if the source text changed
    /// or `Ok(false)` if an identical value was already stored at `path`.
    ///
    /// Newly inserted [`Value::Table`] values outside an inline table are
    /// emitted as `[section]` headers; use [`DocumentMut::set_inline`] to emit
    /// `{ k = v }` inline tables instead.
    pub fn set(&mut self, path: &[&str], value: Value) -> Result<bool, TomlError> {
        let (changed, _) = self.set_inner(path, value, false)?;
        Ok(changed)
    }

    /// Like [`DocumentMut::set`], formatting [`Value::Table`] values as inline
    /// tables `{ k = v }` rather than `[section]` headers.
    pub fn set_inline(&mut self, path: &[&str], value: Value) -> Result<bool, TomlError> {
        let (changed, _) = self.set_inner(path, value, true)?;
        Ok(changed)
    }

    /// Inserts or replaces `path` with `value`, returning the previous value if any.
    pub fn insert(&mut self, path: &[&str], value: Value) -> Result<Option<Value>, TomlError> {
        let (_, prev) = self.set_inner(path, value, false)?;
        Ok(prev)
    }

    /// Like [`DocumentMut::insert`], formatting [`Value::Table`] values inline.
    pub fn insert_inline(
        &mut self,
        path: &[&str],
        value: Value,
    ) -> Result<Option<Value>, TomlError> {
        let (_, prev) = self.set_inner(path, value, true)?;
        Ok(prev)
    }

    /// Removes the entry, inline-table field, dotted-key group, or `[table]`
    /// section at `path`, returning its previous value if present.
    pub fn remove(&mut self, path: &[&str]) -> Result<Option<Value>, TomlError> {
        if path.is_empty() {
            return Err(TomlError::synthetic(TomlErrorKind::InvalidPath));
        }
        let Some(prev) = self.root.get_path(path).cloned() else {
            return Ok(None);
        };

        if let Some(entry_idx) = self.find_entry(path) {
            let parent_inline = self.index.entries[entry_idx].parent_inline;
            let line_span = self.index.entries[entry_idx].line_span;
            if let Some((it_idx, pos)) = parent_inline {
                let it = &self.index.inline_tables[it_idx];
                if it.entries.len() == 1 {
                    let open = it.open_brace;
                    let close = it.close_brace;
                    self.apply_replace(open, close + 1, "{}")?;
                } else if pos + 1 < it.entries.len() {
                    let start = it.entries[pos].start;
                    let end = it.entries[pos + 1].start;
                    self.apply_replace(start, end, "")?;
                } else {
                    let (start, end) = inline_last_removal_range(&self.source, it, pos);
                    self.apply_replace(start, end, "")?;
                }
                return Ok(Some(prev));
            }
            if let Some(span) = line_span {
                self.apply_replace(span.start, span.end, "")?;
                return Ok(Some(prev));
            }
        }

        // Only strip individual entries inside an enclosing inline table when `path`
        // itself lies strictly inside that inline table (never when removing an outer section).
        let parent = &path[..path.len() - 1];
        if let Some(it_idx) = self.find_enclosing_inline(parent) {
            let inline_leaves: Vec<Vec<String>> = self
                .index
                .entries
                .iter()
                .filter(|e| {
                    e.parent_inline.is_some_and(|(idx, _)| idx == it_idx)
                        && path_starts_with(&e.path, path)
                })
                .map(|e| e.path.clone())
                .collect();
            if !inline_leaves.is_empty() {
                let mut staged = self.clone();
                for leaf in inline_leaves.into_iter().rev() {
                    let refs: Vec<&str> = leaf.iter().map(String::as_str).collect();
                    let _removed = staged.remove(&refs)?;
                }
                *self = staged;
                return Ok(Some(prev));
            }
        }

        // Collect all descendant `[section]` and `[[array_of_tables]]` spans, merging
        // directly abutting sections before expanding adjacent blank lines.
        let mut removed_sections = Vec::new();
        let mut raw_sections: Vec<(usize, usize)> = Vec::new();
        for (idx, sec) in self.index.sections.iter().enumerate() {
            if let Some(header_line) = sec.header_line
                && path_starts_with(&sec.path, path)
            {
                removed_sections.push(idx);
                raw_sections.push((header_line.start, sec.last_entry_end));
            }
        }
        let mut ranges: Vec<(usize, usize)> = merge_adjacent(raw_sections)
            .into_iter()
            .map(|(start, end)| expand_section_removal(&self.source, start, end))
            .collect();
        for entry in &self.index.entries {
            if let Some(span) = entry.line_span
                && path_starts_with(&entry.path, path)
                && !entry
                    .section_idx
                    .is_some_and(|si| removed_sections.contains(&si))
            {
                ranges.push((span.start, span.end));
            }
        }
        if ranges.is_empty() {
            return Err(TomlError::synthetic(TomlErrorKind::UnsupportedEdit));
        }
        let next = remove_ranges(&self.source, ranges);
        let (root, index) = parse_indexed(&next, ParseOptions::default())
            .map_err(|_| TomlError::synthetic(TomlErrorKind::UnsupportedEdit))?;
        if root.get_path(path).is_some() {
            return Err(TomlError::synthetic(TomlErrorKind::UnsupportedEdit));
        }
        self.source = next;
        self.root = root;
        self.index = index;
        Ok(Some(prev))
    }

    fn set_inner(
        &mut self,
        path: &[&str],
        value: Value,
        inline: bool,
    ) -> Result<(bool, Option<Value>), TomlError> {
        if path.is_empty() {
            return Err(TomlError::synthetic(TomlErrorKind::InvalidPath));
        }
        validate_value(&value)?;
        if let Some(existing) = self.root.get_path(path) {
            if values_identical(existing, &value) {
                return Ok((false, Some(existing.clone())));
            }
            let prev = existing.clone();
            if let Some(entry_idx) = self.find_entry(path) {
                let in_inline = self.index.entries[entry_idx].parent_inline.is_some();
                let val_span = self.index.entries[entry_idx].val_span;
                let keep_inline = inline
                    || in_inline
                    || !value.is_table()
                    || self.find_inline_table(path).is_some();
                if keep_inline {
                    let formatted = format_value(&value);
                    self.apply_replace(val_span.start, val_span.end, &formatted)?;
                    return Ok((true, Some(prev)));
                }
            }
            let mut staged = self.clone();
            let _removed = staged.remove(path)?;
            staged.insert_new(path, value, inline)?;
            *self = staged;
            return Ok((true, Some(prev)));
        }

        self.insert_new(path, value, inline)?;
        Ok((true, None))
    }

    fn insert_new(&mut self, path: &[&str], value: Value, inline: bool) -> Result<(), TomlError> {
        for depth in 1..path.len() {
            if let Some(ancestor) = self.root.get_path(&path[..depth])
                && !ancestor.is_table()
            {
                return Err(TomlError::synthetic(TomlErrorKind::NotATable));
            }
        }
        let eol = detect_eol(&self.source);
        let parent = &path[..path.len() - 1];
        let leaf = path[path.len() - 1];

        // Case A: parent lies inside an existing inline table (pick deepest matching prefix).
        if let Some(it_idx) = self.find_enclosing_inline(parent) {
            let it = &self.index.inline_tables[it_idx];
            let rel = &path[it.path.len()..];
            let mut pair = String::new();
            write_dotted_key(&mut pair, rel).expect("writing to String is infallible");
            pair.push_str(" = ");
            pair.push_str(&format_value(&value));
            if it.entries.is_empty() {
                let open = it.open_brace;
                let close = it.close_brace;
                let repl = format!("{{ {pair} }}");
                return self.apply_replace(open, close + 1, &repl);
            }
            let (start, end, repl) = inline_append_edit(&self.source, it, &pair, eol);
            return self.apply_replace(start, end, &repl);
        }

        // Case B: inserting a new table as a `[section]` block.
        if !inline
            && let Some(entries) = value.as_table()
        {
            let section_text = format_table_section(path, entries, eol);
            let mut block = String::new();
            push_section_sep(&mut block, &self.source, eol);
            block.push_str(&section_text);
            let end = self.source.len();
            return self.apply_replace(end, end, &block);
        }

        // Case C: parent is an existing `[section]` (including the root headerless section).
        if let Some(sec_idx) = self.find_section(parent) {
            let (insert_at, append_blank) = if sec_idx == 0
                && self.index.sections[0].last_entry_end == 0
                && !self.source.is_empty()
            {
                root_insert_pos(&self.source, &self.index)
            } else {
                (self.index.sections[sec_idx].last_entry_end, false)
            };
            let line = format_kv_line(&[leaf], &value, eol);
            let mut text = prepend_eol_if_needed(&self.source, insert_at, eol, &line);
            if append_blank {
                text.push_str(eol);
            }
            return self.apply_replace(insert_at, insert_at, &text);
        }

        // Case D: parent was defined via dotted keys in an enclosing section.
        if self.root.get_path(parent).is_some()
            && let Some((insert_at, sec_path_len)) = self.find_last_dotted_sibling(parent)
        {
            let rel = &path[sec_path_len..];
            let line = format_kv_line(rel, &value, eol);
            let text = prepend_eol_if_needed(&self.source, insert_at, eol, &line);
            return self.apply_replace(insert_at, insert_at, &text);
        }

        // Case E: create a new `[parent]` header at EOF (without emitting empty ancestors).
        let mut block = String::new();
        push_section_sep(&mut block, &self.source, eol);
        block.push('[');
        write_dotted_key(&mut block, parent).expect("writing to String is infallible");
        block.push(']');
        block.push_str(eol);
        block.push_str(&format_kv_line(&[leaf], &value, eol));
        let end = self.source.len();
        self.apply_replace(end, end, &block)
    }

    fn find_entry(&self, path: &[&str]) -> Option<usize> {
        self.index
            .entries
            .iter()
            .position(|e| path_eq(&e.path, path))
    }

    fn find_inline_table(&self, path: &[&str]) -> Option<usize> {
        self.index
            .inline_tables
            .iter()
            .position(|it| path_eq(&it.path, path))
    }

    fn find_enclosing_inline(&self, parent: &[&str]) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (idx, it) in self.index.inline_tables.iter().enumerate() {
            if !it.path.is_empty() && path_is_prefix(&it.path, parent) {
                if best.is_none_or(|(_, len)| it.path.len() > len) {
                    best = Some((idx, it.path.len()));
                }
            }
        }
        best.map(|(idx, _)| idx)
    }

    fn find_section(&self, path: &[&str]) -> Option<usize> {
        self.index
            .sections
            .iter()
            .position(|s| !s.in_aot && path_eq(&s.path, path))
    }

    fn find_last_dotted_sibling(&self, parent: &[&str]) -> Option<(usize, usize)> {
        let mut best: Option<(usize, usize)> = None;
        for entry in &self.index.entries {
            let (Some(span), Some(sec_idx)) = (entry.line_span, entry.section_idx) else {
                continue;
            };
            let sec_len = self.index.sections[sec_idx].path.len();
            if sec_len < parent.len() && path_starts_with(&entry.path, parent) {
                best = Some((span.end, sec_len));
            }
        }
        best
    }

    fn apply_replace(
        &mut self,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> Result<(), TomlError> {
        let mut next = String::with_capacity(self.source.len() - (end - start) + replacement.len());
        next.push_str(&self.source[..start]);
        next.push_str(replacement);
        next.push_str(&self.source[end..]);
        self.commit(next)
    }

    fn commit(&mut self, next_source: String) -> Result<(), TomlError> {
        let (root, index) = parse_indexed(&next_source, ParseOptions::default())?;
        self.source = next_source;
        self.root = root;
        self.index = index;
        Ok(())
    }
}

fn path_eq(a: &[String], b: &[&str]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.as_str() == *y)
}

fn path_starts_with(a: &[String], prefix: &[&str]) -> bool {
    a.len() >= prefix.len()
        && a.iter()
            .zip(prefix.iter())
            .all(|(x, y)| x.as_str() == *y)
}

fn path_is_prefix(prefix: &[String], full: &[&str]) -> bool {
    prefix.len() <= full.len()
        && prefix
            .iter()
            .zip(full.iter())
            .all(|(x, y)| x.as_str() == *y)
}

/// Computes the byte range to delete when removing the final entry (`pos > 0`)
/// of an inline table while preserving the preceding entry's comma and comment.
fn inline_last_removal_range(source: &str, it: &InlineTableSpan, pos: usize) -> (usize, usize) {
    let bytes = source.as_bytes();
    let prev_end = it.entries[pos - 1].end;
    let curr = it.entries[pos];
    let close = it.close_brace;
    let comma = find_comma_uncommented(bytes, prev_end, curr.start);
    let last_nl = bytes[prev_end..curr.start]
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|rel| prev_end + rel);
    if let (Some(comma_pos), Some(nl_pos)) = (comma, last_nl)
        && comma_pos < nl_pos
    {
        return (nl_pos + 1, consume_same_line_entry_tail(bytes, curr.end, close));
    }
    if let Some(trailing_comma) = find_same_line_comma(bytes, curr.end, close) {
        let mut end = trailing_comma + 1;
        while end < close && is_ws(bytes[end]) {
            end += 1;
        }
        return (curr.start, end);
    }
    (comma.unwrap_or(prev_end), curr.end)
}

/// Advances past optional same-line `[ws][,][ws][# comment](\r\n|\n)` without crossing `limit`.
fn consume_same_line_entry_tail(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start;
    while i < limit && is_ws(bytes[i]) {
        i += 1;
    }
    if i < limit && bytes[i] == b',' {
        i += 1;
        while i < limit && is_ws(bytes[i]) {
            i += 1;
        }
    }
    if i < limit && bytes[i] == b'#' {
        while i < limit && bytes[i] != b'\r' && bytes[i] != b'\n' {
            i += 1;
        }
    }
    if bytes[i..limit].starts_with(b"\r\n") {
        i + 2
    } else if bytes[i..limit].starts_with(b"\n") {
        i + 1
    } else {
        i
    }
}

/// Computes `(start, end, replacement)` to append `pair` to a non-empty inline table,
/// keeping single-line tables compact and multiline tables aligned with comments intact.
fn inline_append_edit(
    source: &str,
    it: &InlineTableSpan,
    pair: &str,
    eol: &str,
) -> (usize, usize, String) {
    let bytes = source.as_bytes();
    let last = it.entries[it.entries.len() - 1];
    let trailing_comma = find_same_line_comma(bytes, last.end, it.close_brace);
    if !source[it.open_brace..=it.close_brace].contains('\n') {
        if let Some(comma_pos) = trailing_comma {
            return (comma_pos + 1, comma_pos + 1, format!(" {pair},"));
        }
        return (last.end, last.end, format!(", {pair}"));
    }
    let indent = inline_entry_indent(source, it.open_brace, last.start);
    if let Some(comma_pos) = trailing_comma {
        let line_end = line_end_before(bytes, comma_pos + 1, it.close_brace);
        return (line_end, line_end, format!("{eol}{indent}{pair},"));
    }
    let line_end = line_end_before(bytes, last.end, it.close_brace);
    let tail = &source[last.end..line_end];
    (last.end, line_end, format!(",{tail}{eol}{indent}{pair}"))
}

fn inline_entry_indent(source: &str, open_brace: usize, entry_start: usize) -> &str {
    let Some(nl_rel) = source[open_brace..entry_start].rfind('\n') else {
        return "    ";
    };
    let line_start = open_brace + nl_rel + 1;
    let bytes = source.as_bytes();
    let mut end = line_start;
    while end < entry_start && is_ws(bytes[end]) {
        end += 1;
    }
    &source[line_start..end]
}

fn find_comma_uncommented(bytes: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut i = start;
    while i < end {
        match bytes[i] {
            b',' => return Some(i),
            b'#' => {
                i += 1;
                while i < end && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn find_same_line_comma(bytes: &[u8], start: usize, limit: usize) -> Option<usize> {
    let mut i = start;
    while i < limit && is_ws(bytes[i]) {
        i += 1;
    }
    (i < limit && bytes[i] == b',').then_some(i)
}

fn line_end_before(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start;
    while i < limit && bytes[i] != b'\r' && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

/// Returns `(insert_at, append_blank)` for inserting the first root-level entry
/// below any top-of-file comment block while keeping section comments attached.
fn root_insert_pos(source: &str, index: &SpanIndex) -> (usize, bool) {
    let limit = index
        .sections
        .get(1)
        .and_then(|s| s.header_line)
        .map_or(source.len(), |h| h.start);
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    let mut saw_comment = false;
    while pos < limit {
        let end = next_line_end(bytes, pos, limit);
        if is_blank_line(bytes, pos, end) {
            if saw_comment {
                let next_is_blank =
                    end < limit && is_blank_line(bytes, end, next_line_end(bytes, end, limit));
                return (end, end < source.len() && !next_is_blank);
            }
        } else {
            saw_comment = true;
        }
        pos = end;
    }
    if saw_comment { (limit, false) } else { (0, false) }
}

#[inline]
const fn is_ws(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn is_blank_line(bytes: &[u8], start: usize, end: usize) -> bool {
    bytes[start..end]
        .iter()
        .all(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn next_line_end(bytes: &[u8], start: usize, limit: usize) -> usize {
    bytes[start..limit]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(limit, |rel| start + rel + 1)
}

fn detect_eol(source: &str) -> &'static str {
    if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

fn prepend_eol_if_needed(source: &str, insert_at: usize, eol: &str, line: &str) -> String {
    if insert_at > 0 && source.as_bytes()[insert_at - 1] != b'\n' {
        format!("{eol}{line}")
    } else {
        String::from(line)
    }
}

fn push_section_sep(out: &mut String, source: &str, eol: &str) {
    if source.is_empty() || source.ends_with("\r\n\r\n") || source.ends_with("\n\n") {
        return;
    }
    if source.ends_with('\n') {
        out.push_str(eol);
    } else {
        out.push_str(eol);
        out.push_str(eol);
    }
}

fn expand_section_removal(source: &str, mut start: usize, mut end: usize) -> (usize, usize) {
    let bytes = source.as_bytes();
    let preceded_by_blank = start == 0
        || source[..start].ends_with("\r\n\r\n")
        || source[..start].ends_with("\n\n");
    if preceded_by_blank {
        if bytes[end..].starts_with(b"\r\n") {
            end += 2;
        } else if bytes[end..].starts_with(b"\n") {
            end += 1;
        }
    }
    if end == bytes.len() {
        if source[..start].ends_with("\r\n\r\n") {
            start -= 2;
        } else if source[..start].ends_with("\n\n") {
            start -= 1;
        }
    }
    (start, end)
}

fn merge_adjacent(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable_by_key(|&(start, _)| start);
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn remove_ranges(source: &str, mut ranges: Vec<(usize, usize)>) -> String {
    ranges.sort_unstable_by_key(|&(start, _)| start);
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0usize;
    for (start, end) in ranges {
        if start > cursor {
            out.push_str(&source[cursor..start]);
        }
        if end > cursor {
            cursor = end;
        }
    }
    if cursor < source.len() {
        out.push_str(&source[cursor..]);
    }
    out
}
