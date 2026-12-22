//! Parsing and exporting unified patches (`git diff`, `git show`, `git format-patch`,
//! `diff -u`) as [`FileDiff`] values, including symmetric git C-escape path unquoting/quoting.

use std::borrow::Cow;
use std::fmt::{self, Write};
use std::str::Split;

use super::model::{FileDiff, FileStatus, Hunk, Line, LineKind, Side};
use super::pairs;

const ESC: u8 = 0x1b;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;
const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_ONE: u64 = 0x0101_0101_0101_0101;
const MAX_HUNK_PREALLOC: u32 = 4096;

/// Returns the byte offset of the first `ESC` (`0x1b`) in `bytes`, scanning 8-byte little-endian
/// words with a carry-free zero-byte mask.
fn find_esc(bytes: &[u8]) -> Option<usize> {
    let needle = SWAR_ONE * u64::from(ESC);
    let (chunks, rem) = bytes.as_chunks::<8>();
    for (idx, chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(*chunk);
        let x = w ^ needle;
        let m = !((x & SWAR_LO7).wrapping_add(SWAR_LO7) | x) & SWAR_HI;
        if m != 0 {
            return Some(idx * 8 + (m.trailing_zeros() >> 3) as usize);
        }
    }
    let base = chunks.len() * 8;
    rem.iter().position(|&b| b == ESC).map(|off| base + off)
}

fn skip_string_terminated(bytes: &[u8], start: usize, allow_bel: bool) -> usize {
    let mut j = start;
    while j < bytes.len() {
        if allow_bel && bytes[j] == 0x07 {
            return j + 1;
        }
        if bytes[j] == 0x1b {
            return if bytes.get(j + 1) == Some(&b'\\') { j + 2 } else { j };
        }
        j += 1;
    }
    j
}

/// Strips 7-bit ANSI/ECMA-48 escape sequences from `patch`, returning [`Cow::Borrowed`] without
/// allocating when no `ESC` (`0x1b`) byte is present: CSI (`ESC [ ...`), OSC (`ESC ] ...`,
/// terminated by `BEL` or `ST` `ESC \`), `DCS`/`SOS`/`PM`/`APC` (`ESC P`/`X`/`^`/`_`, terminated
/// by `ST` `ESC \`), `nF` intermediate sequences (`ESC 0x20..=0x2f ... 0x30..=0x7e`), and
/// two-byte `Fp`/`Fe`/`Fs` sequences (`ESC 0x30..=0x7e`).
///
/// Truncated escapes (such as a trailing `ESC`, an unterminated CSI/`nF` sequence, or an
/// unterminated string sequence at EOF) are dropped without panicking; an unterminated string
/// sequence followed by another `ESC` (other than `ESC \`) stops before that `ESC` so the next
/// escape is handled normally. A bare `ESC` followed by a byte outside `0x20..=0x7e` (such as a
/// C0 control, `0x7f`, or a UTF-8 lead byte) is preserved verbatim. Every slice boundary falls on
/// or right after an ASCII byte (`< 0x80`) or at EOF, staying on valid UTF-8 character boundaries.
pub fn strip_ansi(patch: &str) -> Cow<'_, str> {
    let bytes = patch.as_bytes();
    let Some(first) = find_esc(bytes) else {
        return Cow::Borrowed(patch);
    };
    let mut out = String::with_capacity(patch.len());
    let mut seg_start = 0;
    let mut i = first;
    loop {
        let end = match bytes.get(i + 1).copied() {
            Some(b'[') => {
                let mut j = i + 2;
                while j < bytes.len() && (0x30..=0x3f).contains(&bytes[j]) {
                    j += 1;
                }
                while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() && (0x40..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                j
            }
            Some(b']') => skip_string_terminated(bytes, i + 2, true),
            Some(b'P' | b'X' | b'^' | b'_') => skip_string_terminated(bytes, i + 2, false),
            Some(0x20..=0x2f) => {
                let mut j = i + 2;
                while j < bytes.len() && (0x20..=0x2f).contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() && (0x30..=0x7e).contains(&bytes[j]) {
                    j += 1;
                }
                j
            }
            Some(0x30..=0x7e) => i + 2,
            None => i + 1,
            Some(_) => {
                let Some(rel) = find_esc(&bytes[i + 1..]) else {
                    break;
                };
                i += 1 + rel;
                continue;
            }
        };
        out.push_str(&patch[seg_start..i]);
        seg_start = end;
        let Some(rel) = find_esc(&bytes[end..]) else {
            break;
        };
        i = end + rel;
    }
    out.push_str(&patch[seg_start..]);
    Cow::Owned(out)
}

/// Every file in a unified diff, as `git diff`, `git show`, `git format-patch` or `diff -u`
/// write them: renames, copies, mode changes, added and deleted files, binary files and
/// `\ No newline at end of file` included. Text around the diffs (a commit message, a mail
/// header) is skipped, and ANSI escape sequences (such as `color.ui=always` output) are stripped
/// via [`strip_ansi`]. Word changes are paired as [`FileDiff::from_texts`] pairs them.
///
/// Returned entries have [`DiffBacking::PatchOnly`](super::DiffBacking::PatchOnly) because full
/// file texts are absent; call [`FileDiff::fold`] on a single full-context hunk to attach whole
/// texts, or [`parse_folded`] to parse and fold in a single pairing pass.
pub fn parse(patch: &str) -> Vec<FileDiff> {
    let mut files = parse_unpaired(patch);
    for f in &mut files {
        pairs::pair_lines(&mut f.hunks);
    }
    files
}

/// Parses a unified diff like [`parse`] and immediately folds every eligible single-hunk
/// whole-file entry with `context` unchanged lines around each change (matching
/// `parse(patch).into_iter().map(|f| f.fold(context)).collect()`), running
/// [`pair_lines`](super::pair_lines) only once on each file's final hunks.
///
/// Eligible entries become [`DiffBacking::SourceBacked`](super::DiffBacking::SourceBacked);
/// ineligible entries (multiple hunks, binary files, or a hunk starting past line 1) stay
/// [`DiffBacking::PatchOnly`](super::DiffBacking::PatchOnly) and are still paired once.
pub fn parse_folded(patch: &str, context: u32) -> Vec<FileDiff> {
    parse_unpaired(patch)
        .into_iter()
        .map(|f| {
            let mut f = f.fold_unpaired(context);
            pairs::pair_lines(&mut f.hunks);
            f
        })
        .collect()
}

/// Three-slot streaming line cursor over `\n`-delimited lines with one optional trailing `\r`
/// stripped, matching `text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))` without
/// collecting a `Vec<&str>`.
struct LineCursor<'a> {
    iter: Split<'a, char>,
    buf: [Option<&'a str>; 3],
}

impl<'a> LineCursor<'a> {
    fn new(text: &'a str) -> Self {
        let mut iter = text.split('\n');
        let b0 = Self::next_line(&mut iter);
        let b1 = Self::next_line(&mut iter);
        let b2 = Self::next_line(&mut iter);
        Self {
            iter,
            buf: [b0, b1, b2],
        }
    }

    fn next_line(iter: &mut Split<'a, char>) -> Option<&'a str> {
        iter.next().map(|l| l.strip_suffix('\r').unwrap_or(l))
    }

    fn peek(&self, offset: usize) -> Option<&'a str> {
        self.buf.get(offset).copied().flatten()
    }

    fn bump(&mut self) {
        self.buf[0] = self.buf[1];
        self.buf[1] = self.buf[2];
        self.buf[2] = Self::next_line(&mut self.iter);
    }
}

pub(super) fn parse_unpaired(patch: &str) -> Vec<FileDiff> {
    let clean = strip_ansi(patch);
    let mut files: Vec<FileDiff> = Vec::new();
    let mut cursor = LineCursor::new(&clean);
    let mut cur: Option<FileDiff> = None;
    // In a `diff --git` section, before its first hunk.
    let mut in_header = false;
    while let Some(l) = cursor.peek(0) {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            files.extend(cur.take());
            let (a, b) = git_paths(rest);
            cur = Some(FileDiff::empty(a, b));
            in_header = true;
            cursor.bump();
            continue;
        }
        if l.starts_with("--- ")
            && let Some(next) = cursor.peek(1)
            && next.starts_with("+++ ")
            && cursor.peek(2).is_some_and(|n| n.starts_with("@@ "))
        {
            let (a, b) = (path_of(&l[4..]), path_of(&next[4..]));
            match cur.as_mut() {
                Some(f) if in_header => {
                    // These name the paths unambiguously (and `/dev/null` for none).
                    f.old_path = a;
                    f.new_path = b;
                }
                _ => {
                    files.extend(cur.take());
                    cur = Some(FileDiff::empty(a, b));
                }
            }
            in_header = false;
            cursor.bump();
            cursor.bump();
            continue;
        }
        if let Some(f) = cur.as_mut() {
            if l.starts_with("@@ ") {
                in_header = false;
                if let Some(h) = hunk_header(l) {
                    cursor.bump();
                    f.hunks.push(hunk_body(h, &mut cursor));
                    continue;
                }
            } else if in_header {
                header_line(f, l);
            }
        }
        cursor.bump();
    }
    files.extend(cur);
    for f in &mut files {
        if f.status == FileStatus::Modified {
            f.status = match (&f.old_path, &f.new_path) {
                (None, Some(_)) => FileStatus::Added,
                (Some(_), None) => FileStatus::Deleted,
                (Some(a), Some(b)) if a != b => FileStatus::Renamed,
                _ => FileStatus::Modified,
            };
        }
    }
    files
}

impl FileDiff {
    /// The file's changes as a unified patch, as `git diff` writes one: the `diff --git` header,
    /// modes, rename/copy and binary lines when present, then each hunk. `git apply` takes it,
    /// and [`parse`] round-trips it cleanly (including paths requiring C-escape quoting).
    pub fn patch(&self) -> String {
        let cap: usize = 128
            + self
                .hunks
                .iter()
                .map(|h| 32 + h.lines.iter().map(|l| l.text.len() + 2).sum::<usize>())
                .sum::<usize>();
        let mut out = String::with_capacity(cap);
        if self.write_patch(&mut out).is_err() {
            return out;
        }
        out
    }

    fn write_patch(&self, out: &mut String) -> fmt::Result {
        let old = self
            .old_path
            .as_deref()
            .or(self.new_path.as_deref())
            .unwrap_or_default();
        let new = self
            .new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or_default();
        let force_quote_old = old != new && old.contains(" b/");
        out.push_str("diff --git ");
        push_quoted(out, "a/", old, force_quote_old);
        out.push(' ');
        push_quoted(out, "b/", new, false);
        out.push('\n');
        match self.status {
            FileStatus::Added => {
                writeln!(
                    out,
                    "new file mode {}",
                    self.new_mode.as_deref().unwrap_or("100644")
                )?;
            }
            FileStatus::Deleted => {
                writeln!(
                    out,
                    "deleted file mode {}",
                    self.old_mode.as_deref().unwrap_or("100644")
                )?;
            }
            FileStatus::Renamed | FileStatus::Copied => {
                if let (Some(a), Some(b)) = (&self.old_mode, &self.new_mode)
                    && a != b
                {
                    writeln!(out, "old mode {a}\nnew mode {b}")?;
                }
                let verb = if self.status == FileStatus::Renamed {
                    "rename"
                } else {
                    "copy"
                };
                if let Some(s) = self.similarity {
                    writeln!(out, "similarity index {s}%")?;
                }
                out.push_str(verb);
                out.push_str(" from ");
                push_quoted(out, "", old, false);
                out.push('\n');
                out.push_str(verb);
                out.push_str(" to ");
                push_quoted(out, "", new, false);
                out.push('\n');
            }
            FileStatus::Modified => {
                if let (Some(a), Some(b)) = (&self.old_mode, &self.new_mode)
                    && a != b
                {
                    writeln!(out, "old mode {a}\nnew mode {b}")?;
                }
            }
        }
        if self.binary {
            out.push_str("Binary files ");
            push_quoted(out, "a/", old, false);
            out.push_str(" and ");
            push_quoted(out, "b/", new, false);
            out.push_str(" differ\n");
            return Ok(());
        }
        if self.hunks.is_empty() {
            return Ok(());
        }
        out.push_str("--- ");
        if self.status == FileStatus::Added {
            out.push_str("/dev/null");
        } else {
            push_quoted(out, "a/", old, false);
        }
        out.push_str("\n+++ ");
        if self.status == FileStatus::Deleted {
            out.push_str("/dev/null");
        } else {
            push_quoted(out, "b/", new, false);
        }
        out.push('\n');
        for hunk in &self.hunks {
            hunk.push_header(out);
            out.push('\n');
            for line in &hunk.lines {
                out.push(match line.kind {
                    LineKind::Context => ' ',
                    LineKind::Added => '+',
                    LineKind::Removed => '-',
                });
                out.push_str(&line.text);
                out.push('\n');
                if line.no_newline {
                    out.push_str("\\ No newline at end of file\n");
                }
            }
        }
        Ok(())
    }
}

fn needs_quote(p: &str, force: bool) -> bool {
    force
        || p.starts_with(char::is_whitespace)
        || p.ends_with(char::is_whitespace)
        || p.bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\')
}

fn push_quoted(out: &mut String, prefix: &str, p: &str, force: bool) {
    if !needs_quote(p, force) {
        out.push_str(prefix);
        out.push_str(p);
        return;
    }
    out.push('"');
    for ch in prefix.chars().chain(p.chars()) {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let b = c as u8;
                out.push('\\');
                out.push((b'0' + (b >> 6)) as char);
                out.push((b'0' + ((b >> 3) & 7)) as char);
                out.push((b'0' + (b & 7)) as char);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn header_line(f: &mut FileDiff, l: &str) {
    let word = |p: &str| l.strip_prefix(p).map(str::trim);
    if let Some(m) = word("old mode ") {
        f.old_mode = Some(m.to_owned());
    } else if let Some(m) = word("new mode ") {
        f.new_mode = Some(m.to_owned());
    } else if let Some(m) = word("new file mode ") {
        f.new_mode = Some(m.to_owned());
        f.status = FileStatus::Added;
        f.old_path = None;
    } else if let Some(m) = word("deleted file mode ") {
        f.old_mode = Some(m.to_owned());
        f.status = FileStatus::Deleted;
        f.new_path = None;
    } else if let Some(p) = word("rename from ") {
        f.old_path = Some(unquote(p));
        f.status = FileStatus::Renamed;
    } else if let Some(p) = word("rename to ") {
        f.new_path = Some(unquote(p));
        f.status = FileStatus::Renamed;
    } else if let Some(p) = word("copy from ") {
        f.old_path = Some(unquote(p));
        f.status = FileStatus::Copied;
    } else if let Some(p) = word("copy to ") {
        f.new_path = Some(unquote(p));
        f.status = FileStatus::Copied;
    } else if let Some(s) = word("similarity index ") {
        f.similarity = s.trim_end_matches('%').parse().ok();
    } else if let Some(rest) = word("index ") {
        if let Some((_, mode)) = rest.split_once(' ') {
            f.old_mode.get_or_insert_with(|| mode.to_owned());
            f.new_mode.get_or_insert_with(|| mode.to_owned());
        }
    } else if l.starts_with("Binary files ") || l == "GIT binary patch" {
        f.binary = true;
    }
}

/// The two paths of a `diff --git a/x b/y` line. With unquoted paths containing spaces the
/// split is ambiguous; the `---`/`+++` or rename lines that follow correct it.
fn git_paths(rest: &str) -> (Option<String>, Option<String>) {
    if rest.starts_with('"')
        && let Some((a, b)) = split_quoted(rest)
    {
        return (Some(strip_ab_prefix(a)), Some(strip_ab_prefix(b)));
    }
    // Equal paths split in the middle; otherwise at the first `" b/"` or `" \"b/"`.
    let half = rest.len() / 2;
    if rest.len() % 2 == 1
        && rest.as_bytes().get(half) == Some(&b' ')
        && rest[..half]
            .strip_prefix("a/")
            .zip(rest[half + 1..].strip_prefix("b/"))
            .is_some_and(|(a, b)| a == b)
    {
        return (
            Some(strip_prefix(&rest[..half])),
            Some(strip_prefix(&rest[half + 1..])),
        );
    }
    match [rest.find(" b/"), rest.find(" \"b/")]
        .into_iter()
        .flatten()
        .min()
    {
        Some(at) => (
            Some(strip_prefix(&rest[..at])),
            Some(strip_prefix(&rest[at + 1..])),
        ),
        None => (None, None),
    }
}

fn split_quoted(rest: &str) -> Option<(String, String)> {
    let end = quoted_end(rest)?;
    let a = unquote(&rest[..end]);
    let tail = rest[end..].trim_start();
    Some((a, unquote(tail)))
}

/// The byte after the closing quote of the quoted string `s` starts with.
fn quoted_end(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return Some(i + 1),
            _ => {}
        }
    }
    None
}

/// A path as git writes it: bare, or in double quotes with C escapes (octal bytes for
/// non-ASCII).
fn unquote(p: &str) -> String {
    let Some(inner) = p.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return p.to_owned();
    };
    let mut bytes = Vec::with_capacity(inner.len());
    let mut it = inner.bytes().peekable();
    while let Some(c) = it.next() {
        if c != b'\\' {
            bytes.push(c);
            continue;
        }
        match it.next() {
            Some(b'a') => bytes.push(0x07),
            Some(b'b') => bytes.push(0x08),
            Some(b'f') => bytes.push(0x0c),
            Some(b'v') => bytes.push(0x0b),
            Some(b'n') => bytes.push(b'\n'),
            Some(b't') => bytes.push(b'\t'),
            Some(b'r') => bytes.push(b'\r'),
            Some(d @ b'0'..=b'7') => {
                let mut v = u32::from(d - b'0');
                for _ in 0..2 {
                    match it.peek() {
                        Some(&e @ b'0'..=b'7') => {
                            v = v * 8 + u32::from(e - b'0');
                            it.next();
                        }
                        _ => break,
                    }
                }
                bytes.push(v as u8);
            }
            Some(other) => bytes.push(other),
            None => bytes.push(b'\\'),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn strip_ab_prefix(mut p: String) -> String {
    if matches!(p.get(..2), Some("a/" | "b/")) {
        p.drain(..2);
    }
    p
}

fn strip_prefix(p: &str) -> String {
    strip_ab_prefix(unquote(p))
}

/// The path of a `---` or `+++` line: `None` for `/dev/null`, without a trailing timestamp.
fn path_of(s: &str) -> Option<String> {
    let s = if s.starts_with('"') {
        quoted_end(s).map_or(s, |end| &s[..end])
    } else {
        s.split('\t').next().unwrap_or(s)
    };
    let s = s.trim_end();
    if s == "/dev/null" {
        return None;
    }
    Some(strip_prefix(s))
}

fn hunk_header(l: &str) -> Option<Hunk> {
    let rest = l.strip_prefix("@@ -")?;
    let (ranges, section) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |r: &str| -> Option<(u32, u32)> {
        match r.split_once(',') {
            Some((s, c)) => Some((s.parse().ok()?, c.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let ((os, oc), (ns, nc)) = (range(old)?, range(new)?);
    Some(Hunk {
        old_start: os,
        old_count: oc,
        new_start: ns,
        new_count: nc,
        section: section.trim().to_owned(),
        lines: Vec::with_capacity(oc.max(nc).min(MAX_HUNK_PREALLOC) as usize),
    })
}

/// The lines of hunk `h` read from `cursor` until its counts are used up, leaving `cursor` on the
/// first line after the hunk.
fn hunk_body(mut h: Hunk, cursor: &mut LineCursor<'_>) -> Hunk {
    let (mut old, mut new) = (h.first(Side::Old), h.first(Side::New));
    let (mut old_left, mut new_left) = (h.old_count, h.new_count);
    while let Some(l) = cursor.peek(0) {
        if l.starts_with('\\') {
            if let Some(last) = h.lines.last_mut() {
                last.no_newline = true;
            }
            cursor.bump();
            continue;
        }
        if old_left == 0 && new_left == 0 {
            break;
        }
        let (kind, text) = match l.as_bytes().first() {
            Some(b' ') => (LineKind::Context, &l[1..]),
            // A context line whose space an editor trimmed.
            None if cursor.peek(1).is_some() => (LineKind::Context, ""),
            Some(b'-') if old_left > 0 => (LineKind::Removed, &l[1..]),
            Some(b'+') if new_left > 0 => (LineKind::Added, &l[1..]),
            _ => break,
        };
        let line = match kind {
            LineKind::Context if old_left > 0 && new_left > 0 => {
                old_left -= 1;
                new_left -= 1;
                let (o, n) = (old, new);
                old = old.saturating_add(1);
                new = new.saturating_add(1);
                Line::new(kind, Some(o), Some(n), text)
            }
            LineKind::Context => break,
            LineKind::Removed => {
                old_left -= 1;
                let o = old;
                old = old.saturating_add(1);
                Line::new(kind, Some(o), None, text)
            }
            LineKind::Added => {
                new_left -= 1;
                let n = new;
                new = new.saturating_add(1);
                Line::new(kind, None, Some(n), text)
            }
        };
        h.lines.push(line);
        cursor.bump();
    }
    if (old_left > 0 || new_left > 0) && h.lines.len() < h.lines.capacity() {
        h.lines.shrink_to_fit();
    }
    h.old_count -= old_left;
    h.new_count -= new_left;
    h
}
