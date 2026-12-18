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

use crate::check::CaseKind;
use crate::check::classify_case;
use crate::check::push_title_case;
use crate::check::to_title_case;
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

/// Compact 12-byte mapping from a title-cased `ALLCAPS`-only lookup key to its original stem slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OnlyUpcaseEntry {
    offset: u32,
    len: u16,
    stem_len: u16,
    stem_offset: u32,
}

/// Sorted flat-arena dictionary word store with a separate compact arena for runtime `add`.
#[derive(Clone, Debug)]
pub(crate) struct WordList {
    arena: Box<str>,
    entries: Box<[StemEntry]>,
    onlyupcase_arena: Box<str>,
    onlyupcase: Box<[OnlyUpcaseEntry]>,
    added_arena: String,
    added_entries: Vec<StemEntry>,
    added_onlyupcase_arena: String,
    added_onlyupcase: Vec<OnlyUpcaseEntry>,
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

        let (onlyupcase_arena, onlyupcase) = build_onlyupcase(&arena, &entries)?;
        flags.shrink_to_fit();
        Ok(Self {
            arena,
            entries: entries.into_boxed_slice(),
            onlyupcase_arena,
            onlyupcase,
            added_arena: String::new(),
            added_entries: Vec::new(),
            added_onlyupcase_arena: String::new(),
            added_onlyupcase: Vec::new(),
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

    /// Calls `visit` for every original mixed-case or flagged all-caps stem whose title-cased form
    /// equals `title` (runtime additions first), stopping early if `visit` returns `true`.
    #[inline]
    pub(crate) fn for_each_onlyupcase_stem<'a>(
        &'a self,
        title: &str,
        mut visit: impl FnMut(&'a str) -> bool,
    ) {
        if !self.added_onlyupcase.is_empty()
            && scan_onlyupcase(
                &self.added_onlyupcase_arena,
                &self.added_arena,
                &self.added_onlyupcase,
                title,
                &mut visit,
            )
        {
            return;
        }
        if !self.onlyupcase.is_empty() {
            let _ = scan_onlyupcase(
                &self.onlyupcase_arena,
                &self.arena,
                &self.onlyupcase,
                title,
                &mut visit,
            );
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
        if needs_onlyupcase(word, flag_idx != EMPTY_FLAG_SET) {
            let title = to_title_case(word);
            if title.as_str() != word && title.len() <= u16::MAX as usize {
                self.insert_added_onlyupcase(&title, word, offset, len)?;
            }
        }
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

    fn insert_added_onlyupcase(
        &mut self,
        title: &str,
        stem: &str,
        stem_offset: u32,
        stem_len: u16,
    ) -> Result<(), HunspellError> {
        let pos = self.added_onlyupcase.partition_point(|e| {
            let t = slice_of(&self.added_onlyupcase_arena, e.offset, e.len);
            t < title
                || (t == title && slice_of(&self.added_arena, e.stem_offset, e.stem_len) < stem)
        });
        if let Some(&existing) = self.added_onlyupcase.get(pos) {
            if slice_of(&self.added_onlyupcase_arena, existing.offset, existing.len) == title
                && slice_of(&self.added_arena, existing.stem_offset, existing.stem_len) == stem
            {
                return Ok(());
            }
        }
        let (offset, len) = if let Some(&same) = self
            .added_onlyupcase
            .get(pos)
            .filter(|e| slice_of(&self.added_onlyupcase_arena, e.offset, e.len) == title)
            .or_else(|| {
                pos.checked_sub(1)
                    .and_then(|i| self.added_onlyupcase.get(i))
                    .filter(|e| slice_of(&self.added_onlyupcase_arena, e.offset, e.len) == title)
            })
        {
            (same.offset, same.len)
        } else {
            append_stem(&mut self.added_onlyupcase_arena, title)?
        };
        self.added_onlyupcase.insert(
            pos,
            OnlyUpcaseEntry {
                offset,
                len,
                stem_len,
                stem_offset,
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
fn needs_onlyupcase(stem: &str, has_flags: bool) -> bool {
    match classify_case(stem) {
        CaseKind::Mixed => true,
        CaseKind::AllCap => has_flags,
        CaseKind::Lower | CaseKind::InitCap => false,
    }
}

/// Builds the sorted title-case -> original-stem index for `ALLCAPS` lookups on mixed-case stems
/// and flagged all-caps stems (for affixed uppercase forms such as `OD/S` -> `ODS`).
fn build_onlyupcase(
    arena: &str,
    entries: &[StemEntry],
) -> Result<(Box<str>, Box<[OnlyUpcaseEntry]>), HunspellError> {
    let mut title_arena = String::new();
    let mut out: Vec<OnlyUpcaseEntry> = Vec::new();
    let mut title_buf = String::new();
    let mut i = 0usize;
    while i < entries.len() {
        let first = entries[i];
        let stem = stem_of(arena, first);
        let mut has_flags = first.flag_idx != EMPTY_FLAG_SET;
        let mut j = i + 1;
        while j < entries.len() && stem_of(arena, entries[j]) == stem {
            has_flags |= entries[j].flag_idx != EMPTY_FLAG_SET;
            j += 1;
        }
        i = j;
        if !needs_onlyupcase(stem, has_flags) {
            continue;
        }
        title_buf.clear();
        push_title_case(stem, &mut title_buf);
        if title_buf.as_str() == stem || title_buf.len() > u16::MAX as usize {
            continue;
        }
        let (offset, len) = append_stem(&mut title_arena, &title_buf)?;
        out.push(OnlyUpcaseEntry {
            offset,
            len,
            stem_len: first.len,
            stem_offset: first.offset,
        });
    }
    if out.len() > 1 {
        out.sort_unstable_by(|a, b| {
            slice_of(&title_arena, a.offset, a.len)
                .cmp(slice_of(&title_arena, b.offset, b.len))
                .then_with(|| {
                    slice_of(arena, a.stem_offset, a.stem_len)
                        .cmp(slice_of(arena, b.stem_offset, b.stem_len))
                })
        });
    }
    Ok((title_arena.into_boxed_str(), out.into_boxed_slice()))
}

fn scan_onlyupcase<'a>(
    title_arena: &str,
    stem_arena: &'a str,
    entries: &[OnlyUpcaseEntry],
    title: &str,
    visit: &mut impl FnMut(&'a str) -> bool,
) -> bool {
    let start = entries.partition_point(|e| slice_of(title_arena, e.offset, e.len) < title);
    for &entry in &entries[start..] {
        if slice_of(title_arena, entry.offset, entry.len) != title {
            break;
        }
        if visit(slice_of(stem_arena, entry.stem_offset, entry.stem_len)) {
            return true;
        }
    }
    false
}

#[inline]
fn slice_of(arena: &str, offset: u32, len: u16) -> &str {
    let start = offset as usize;
    &arena[start..start + usize::from(len)]
}

#[inline]
fn stem_of(arena: &str, entry: StemEntry) -> &str {
    slice_of(arena, entry.offset, entry.len)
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
