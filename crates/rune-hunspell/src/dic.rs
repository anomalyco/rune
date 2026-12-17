//! Compact flat-arena Hunspell `.dic` parser and sorted stem store.
//!
//! All base stems live in a single contiguous `Box<str>` ordered by stem bytes, indexed by
//! 8-byte `(offset: u32, len: u16, flag_idx: u16)` [`StemEntry`] records and a shared
//! deduplicated [`FlagSetPool`]. Runtime additions via [`crate::Dictionary::add`] append to a
//! small side arena so the base allocation stays immutable and tightly packed.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::HunspellError;
use crate::error::MAX_ARENA_BYTES;
use crate::error::MAX_DIC_WORDS;
use crate::flags::EMPTY_FLAG_SET;
use crate::flags::Flag;
use crate::flags::FlagMode;
use crate::flags::FlagSetPool;
use crate::flags::decode_flags_or_alias;

/// Compact 8-byte stem descriptor referencing a contiguous UTF-8 arena and [`FlagSetPool`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StemEntry {
    offset: u32,
    len: u16,
    flag_idx: u16,
}

/// Sorted flat-arena dictionary word store with a separate compact arena for runtime `add`.
#[derive(Clone, Debug)]
pub(crate) struct WordList {
    arena: Box<str>,
    entries: Box<[StemEntry]>,
    added_arena: String,
    added_entries: Vec<StemEntry>,
    flags: FlagSetPool,
}

impl WordList {
    /// Parses a UTF-8 Hunspell `.dic` document into a sorted, compacted flat-arena store.
    pub(crate) fn parse(
        dic: &str,
        flag_mode: FlagMode,
        flag_aliases: &[u16],
        ignore_chars: &[char],
        mut flags: FlagSetPool,
        mut flag_index: BTreeMap<Box<[Flag]>, u16>,
    ) -> Result<Self, HunspellError> {
        let dic = dic.strip_prefix('\u{FEFF}').unwrap_or(dic);
        let mut lines = dic.lines();
        let first = lines.next().ok_or(HunspellError::MissingWordCount)?;
        let count_tok = first
            .trim_ascii()
            .split_ascii_whitespace()
            .next()
            .ok_or(HunspellError::InvalidWordCount)?;
        let declared: usize = count_tok
            .parse()
            .map_err(|_| HunspellError::InvalidWordCount)?;

        let cap_hint = declared.min(dic.len() / 2 + 1).min(MAX_DIC_WORDS);
        let mut raw_arena = String::with_capacity(dic.len().min(MAX_ARENA_BYTES));
        let mut entries: Vec<StemEntry> = Vec::with_capacity(cap_hint);
        let mut stem_buf = String::new();
        let mut flag_buf: Vec<Flag> = Vec::new();
        let mut already_sorted = true;
        let mut has_dup = false;

        for (zero_idx, raw_line) in lines.enumerate() {
            let line_no = zero_idx + 2;
            let trimmed_end = raw_line.trim_end_matches(['\r', ' ', '\t']);
            if trimmed_end.is_empty()
                || trimmed_end.trim_start_matches([' ', '\t']).starts_with('#')
            {
                continue;
            }
            let alias_idx = parse_dic_line(
                trimmed_end,
                flag_mode,
                flag_aliases,
                ignore_chars,
                line_no,
                &mut stem_buf,
                &mut flag_buf,
            )?;
            if stem_buf.is_empty() {
                continue;
            }
            if entries.len() >= MAX_DIC_WORDS {
                return Err(HunspellError::LimitExceeded);
            }
            let flag_idx = if let Some(id) = alias_idx {
                id
            } else if flag_buf.is_empty() {
                EMPTY_FLAG_SET
            } else {
                flags.intern_indexed(&mut flag_buf, &mut flag_index)?
            };
            let (offset, len) = append_stem(&mut raw_arena, &stem_buf)?;
            if let Some(&prev) = entries.last() {
                let prev_stem = stem_of(&raw_arena, prev);
                match prev_stem.cmp(stem_buf.as_str()).then(prev.flag_idx.cmp(&flag_idx)) {
                    core::cmp::Ordering::Greater => already_sorted = false,
                    core::cmp::Ordering::Equal => has_dup = true,
                    core::cmp::Ordering::Less => {}
                }
            }
            entries.push(StemEntry {
                offset,
                len,
                flag_idx,
            });
        }

        // Drop the temporary interner map before compacting the sorted arena.
        drop(flag_index);

        let arena = if already_sorted && !has_dup {
            raw_arena.into_boxed_str()
        } else {
            entries.sort_unstable_by(|a, b| {
                stem_of(&raw_arena, *a)
                    .cmp(stem_of(&raw_arena, *b))
                    .then_with(|| a.flag_idx.cmp(&b.flag_idx))
            });
            entries.dedup_by(|a, b| {
                a.flag_idx == b.flag_idx && stem_of(&raw_arena, *a) == stem_of(&raw_arena, *b)
            });
            compact_sorted_arena(&raw_arena, &mut entries)
        };

        flags.shrink_to_fit();
        Ok(Self {
            arena,
            entries: entries.into_boxed_slice(),
            added_arena: String::new(),
            added_entries: Vec::new(),
            flags,
        })
    }

    /// Returns the shared deduplicated flag-set pool (also holds affix continuation flags).
    #[inline]
    pub(crate) fn flags(&self) -> &FlagSetPool {
        &self.flags
    }

    /// Returns the total number of stored stem entries (including runtime additions).
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len() + self.added_entries.len()
    }

    /// Calls `visit` for every homonym entry matching `word` across the base and runtime arenas,
    /// stopping early if `visit` returns `true`.
    #[inline]
    pub(crate) fn for_each_flags(&self, word: &str, mut visit: impl FnMut(&[Flag]) -> bool) {
        if self.scan_slice(&self.arena, &self.entries, word, &mut visit) {
            return;
        }
        self.for_each_added_flags(word, visit);
    }

    /// Calls `visit` for every runtime-added homonym entry matching `word`, stopping early if
    /// `visit` returns `true`.
    #[inline]
    pub(crate) fn for_each_added_flags(&self, word: &str, mut visit: impl FnMut(&[Flag]) -> bool) {
        if !self.added_entries.is_empty() {
            let _ = self.scan_slice(&self.added_arena, &self.added_entries, word, &mut visit);
        }
    }

    /// Calls `visit` with `(stem, flags)` for every runtime-added entry followed by every base
    /// `.dic` entry without allocating, stopping early if `visit` returns `true`.
    #[inline]
    pub(crate) fn for_each_entry<'a>(&'a self, mut visit: impl FnMut(&'a str, &'a [Flag]) -> bool) {
        for &entry in &self.added_entries {
            if visit(stem_of(&self.added_arena, entry), self.flags.get(entry.flag_idx)) {
                return;
            }
        }
        for &entry in self.entries.iter() {
            if visit(stem_of(&self.arena, entry), self.flags.get(entry.flag_idx)) {
                return;
            }
        }
    }

    /// Parses a single `.dic` line (supporting `\/` and `\\` escapes and optional `/flags`) and
    /// inserts it into the runtime side arena.
    pub(crate) fn add_line(
        &mut self,
        line: &str,
        flag_mode: FlagMode,
        flag_aliases: &[u16],
        ignore_chars: &[char],
    ) -> Result<(), HunspellError> {
        if line.contains(['\n', '\r']) {
            return Err(HunspellError::InvalidWord);
        }
        let trimmed = line.trim_end_matches([' ', '\t']);
        if trimmed.trim_ascii_start().is_empty() {
            return Err(HunspellError::EmptyWord);
        }
        let mut stem_buf = String::new();
        let mut flag_buf: Vec<Flag> = Vec::new();
        let alias_idx = parse_dic_line(
            trimmed,
            flag_mode,
            flag_aliases,
            ignore_chars,
            1,
            &mut stem_buf,
            &mut flag_buf,
        )?;
        if stem_buf.is_empty() {
            return Err(HunspellError::EmptyWord);
        }
        if self.added_entries.len() >= MAX_DIC_WORDS {
            return Err(HunspellError::LimitExceeded);
        }
        let flag_idx = if let Some(id) = alias_idx {
            id
        } else if flag_buf.is_empty() {
            EMPTY_FLAG_SET
        } else {
            self.flags.intern_linear(&mut flag_buf)?
        };
        let word = stem_buf.as_str();
        let pos = self.added_entries.partition_point(|e| {
            let s = stem_of(&self.added_arena, *e);
            s < word || (s == word && e.flag_idx < flag_idx)
        });
        if let Some(&existing) = self.added_entries.get(pos) {
            if stem_of(&self.added_arena, existing) == word && existing.flag_idx == flag_idx {
                return Ok(());
            }
        }
        // Reuse an adjacent identical stem slice in `added_arena` when inserting a homonym.
        let (offset, len) = if let Some(&same) = self
            .added_entries
            .get(pos)
            .filter(|e| stem_of(&self.added_arena, **e) == word)
            .or_else(|| {
                pos.checked_sub(1)
                    .and_then(|i| self.added_entries.get(i))
                    .filter(|e| stem_of(&self.added_arena, **e) == word)
            })
        {
            (same.offset, same.len)
        } else {
            append_stem(&mut self.added_arena, word)?
        };
        self.added_entries.insert(
            pos,
            StemEntry {
                offset,
                len,
                flag_idx,
            },
        );
        Ok(())
    }

    fn scan_slice(
        &self,
        arena: &str,
        entries: &[StemEntry],
        word: &str,
        visit: &mut impl FnMut(&[Flag]) -> bool,
    ) -> bool {
        let start = entries.partition_point(|e| stem_of(arena, *e) < word);
        for &entry in &entries[start..] {
            if stem_of(arena, entry) != word {
                break;
            }
            if visit(self.flags.get(entry.flag_idx)) {
                return true;
            }
        }
        false
    }
}

#[inline]
fn stem_of(arena: &str, entry: StemEntry) -> &str {
    let start = entry.offset as usize;
    let end = start + usize::from(entry.len);
    &arena[start..end]
}

fn append_stem(arena: &mut String, stem: &str) -> Result<(u32, u16), HunspellError> {
    let len = u16::try_from(stem.len()).map_err(|_| HunspellError::WordTooLong)?;
    let next_len = arena
        .len()
        .checked_add(stem.len())
        .ok_or(HunspellError::LimitExceeded)?;
    if next_len > MAX_ARENA_BYTES {
        return Err(HunspellError::LimitExceeded);
    }
    let offset = u32::try_from(arena.len()).map_err(|_| HunspellError::LimitExceeded)?;
    arena.push_str(stem);
    Ok((offset, len))
}

/// Rewrites stems into a single sorted arena and shares `(offset, len)` across adjacent homonyms.
fn compact_sorted_arena(raw_arena: &str, entries: &mut [StemEntry]) -> Box<str> {
    let mut sorted = String::with_capacity(raw_arena.len());
    let mut prev: Option<(u32, u16)> = None;
    for entry in entries.iter_mut() {
        let s = stem_of(raw_arena, *entry);
        if let Some((po, pl)) = prev {
            if &sorted[po as usize..po as usize + usize::from(pl)] == s {
                entry.offset = po;
                entry.len = pl;
                continue;
            }
        }
        let offset = sorted.len() as u32;
        let len = entry.len;
        sorted.push_str(s);
        entry.offset = offset;
        prev = Some((offset, len));
    }
    sorted.into_boxed_str()
}

/// Parses `stem[/flags][ morph...]` into `stem_buf` and `flag_buf`.
///
/// Honors `\/` -> `/` and `\\` -> `\` escapes inside the stem and strips trailing `\t...` or
/// space-delimited Hunspell morphological tags (e.g. ` po:noun`).
fn parse_dic_line(
    line: &str,
    flag_mode: FlagMode,
    flag_aliases: &[u16],
    ignore_chars: &[char],
    line_no: usize,
    stem_buf: &mut String,
    flag_buf: &mut Vec<Flag>,
) -> Result<Option<u16>, HunspellError> {
    stem_buf.clear();
    flag_buf.clear();
    let head = line.split_once('\t').map_or(line, |(h, _)| h);
    let mut escaped = false;
    let mut slash_pos: Option<usize> = None;

    for (idx, ch) in head.char_indices() {
        if escaped {
            if ch == '/' || ch == '\\' {
                stem_buf.push(ch);
            } else {
                stem_buf.push('\\');
                stem_buf.push(ch);
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '/' {
            slash_pos = Some(idx);
            break;
        }
        if ch == ' ' && starts_morph_tag(&head[idx + 1..]) {
            break;
        }
        stem_buf.push(ch);
    }
    if escaped {
        stem_buf.push('\\');
    }
    while stem_buf.ends_with(' ') {
        stem_buf.pop();
    }
    if !ignore_chars.is_empty() {
        stem_buf.retain(|ch| !ignore_chars.contains(&ch));
    }
    if stem_buf.is_empty() {
        return Ok(None);
    }
    if let Some(pos) = slash_pos {
        let after = &head[pos + 1..];
        let flag_tok = after.split_once(' ').map_or(after, |(f, _)| f);
        decode_flags_or_alias(flag_mode, flag_aliases, flag_tok, line_no, flag_buf)
    } else {
        Ok(None)
    }
}

/// Returns `true` if `s` starts with a two-letter lowercase Hunspell morph tag (`po:`, `st:`, ...).
#[inline]
fn starts_morph_tag(s: &str) -> bool {
    let trimmed = s.trim_ascii_start();
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_lowercase()
        && bytes[1].is_ascii_lowercase()
        && bytes[2] == b':'
}
