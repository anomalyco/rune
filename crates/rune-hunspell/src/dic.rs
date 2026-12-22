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
use crate::check::push_upper_key;
use crate::check::to_upper_key;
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

/// Compact 12-byte mapping from a canonical uppercase-folded lookup key to its original stem slice.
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
    /// Start index in `entries` for each leading UTF-8 byte `b`; empty stems (if any) occupy
    /// `0..first_byte_starts[0]` and byte `b` occupies `first_byte_starts[b]..first_byte_starts[b + 1]`.
    first_byte_starts: [u32; 257],
    onlyupcase_arena: Box<str>,
    onlyupcase: Box<[OnlyUpcaseEntry]>,
    added_arena: String,
    added_entries: Vec<StemEntry>,
    added_onlyupcase_arena: String,
    added_onlyupcase: Vec<OnlyUpcaseEntry>,
    has_flagged_allcap: bool,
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

        let first_byte_starts = build_first_byte_starts(&arena, &entries)?;
        let (onlyupcase_arena, onlyupcase, has_flagged_allcap) =
            build_onlyupcase(&arena, &entries)?;
        flags.shrink_to_fit();
        Ok(Self {
            arena,
            entries: entries.into_boxed_slice(),
            first_byte_starts,
            onlyupcase_arena,
            onlyupcase,
            added_arena: String::new(),
            added_entries: Vec::new(),
            added_onlyupcase_arena: String::new(),
            added_onlyupcase: Vec::new(),
            has_flagged_allcap,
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
        let bucket = self.base_bucket(word);
        if !bucket.is_empty() && self.scan_slice(&self.arena, bucket, word, &mut visit) {
            return;
        }
        self.for_each_added_flags(word, visit);
    }

    /// Returns the contiguous slice of base `entries` sharing `word`'s leading UTF-8 byte (or
    /// `0..first_byte_starts[0]` when `word` is empty) without reading `arena`.
    #[inline]
    pub(crate) fn base_bucket(&self, word: &str) -> &[StemEntry] {
        let (start, end) = match word.as_bytes().first() {
            Some(&first) => {
                let b = usize::from(first);
                (
                    self.first_byte_starts[b] as usize,
                    self.first_byte_starts[b + 1] as usize,
                )
            }
            None => (0, self.first_byte_starts[0] as usize),
        };
        &self.entries[start..end]
    }

    /// Calls `visit` for every runtime-added homonym entry matching `word`, stopping early if
    /// `visit` returns `true`.
    #[inline]
    pub(crate) fn for_each_added_flags(&self, word: &str, mut visit: impl FnMut(&[Flag]) -> bool) {
        if !self.added_entries.is_empty() {
            let _ = self.scan_slice(&self.added_arena, &self.added_entries, word, &mut visit);
        }
    }

    /// Returns `true` if the `onlyupcase` table holds any indexed mixed-case or flagged
    /// fold-expanding all-caps stems.
    #[inline]
    pub(crate) fn has_onlyupcase_stems(&self) -> bool {
        !self.onlyupcase.is_empty() || !self.added_onlyupcase.is_empty()
    }

    /// Returns `true` if an `ALLCAPS` fallback pass can match any stem via the `onlyupcase` index
    /// or direct uppercase lookup (including flagged all-caps stems such as `OD/S`).
    #[inline]
    pub(crate) fn has_onlyupcase(&self) -> bool {
        self.has_flagged_allcap || self.has_onlyupcase_stems()
    }

    /// Calls `visit` for every original mixed-case or flagged fold-expanding all-caps stem whose canonical
    /// uppercase fold equals `upper_key` (runtime additions first), stopping early if `visit`
    /// returns `true`.
    #[inline]
    pub(crate) fn for_each_onlyupcase_stem<'a>(
        &'a self,
        upper_key: &str,
        mut visit: impl FnMut(&'a str) -> bool,
    ) {
        if !self.added_onlyupcase.is_empty()
            && scan_onlyupcase(
                &self.added_onlyupcase_arena,
                &self.added_arena,
                &self.added_onlyupcase,
                upper_key,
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
                upper_key,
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
        let case_kind = classify_case(word);
        let flagged_allcap = case_kind == CaseKind::AllCap && flag_idx != EMPTY_FLAG_SET;
        if case_kind == CaseKind::Mixed || flagged_allcap {
            let key = to_upper_key(word);
            if key.as_str() != word && key.len() <= u16::MAX as usize {
                self.insert_added_onlyupcase(&key, word, offset, len)?;
            }
        }
        if flagged_allcap {
            self.has_flagged_allcap = true;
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
        upper_key: &str,
        stem: &str,
        stem_offset: u32,
        stem_len: u16,
    ) -> Result<(), HunspellError> {
        let pos = self.added_onlyupcase.partition_point(|e| {
            let k = slice_of(&self.added_onlyupcase_arena, e.offset, e.len);
            k < upper_key
                || (k == upper_key && slice_of(&self.added_arena, e.stem_offset, e.stem_len) < stem)
        });
        if let Some(&existing) = self.added_onlyupcase.get(pos) {
            if slice_of(&self.added_onlyupcase_arena, existing.offset, existing.len) == upper_key
                && slice_of(&self.added_arena, existing.stem_offset, existing.stem_len) == stem
            {
                return Ok(());
            }
        }
        let (offset, len) = if let Some(&same) = self
            .added_onlyupcase
            .get(pos)
            .filter(|e| slice_of(&self.added_onlyupcase_arena, e.offset, e.len) == upper_key)
            .or_else(|| {
                pos.checked_sub(1)
                    .and_then(|i| self.added_onlyupcase.get(i))
                    .filter(|e| slice_of(&self.added_onlyupcase_arena, e.offset, e.len) == upper_key)
            })
        {
            (same.offset, same.len)
        } else {
            append_stem(&mut self.added_onlyupcase_arena, upper_key)?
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
        if entries.is_empty() {
            return false;
        }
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

/// Builds a 257-entry prefix table partitioning sorted `entries` by their first UTF-8 byte.
///
/// Any empty stems sit at `0..starts[0]`; stems starting with byte `b` sit at
/// `starts[b]..starts[b + 1]`, with `starts[256] == entries.len()`.
fn build_first_byte_starts(
    arena: &str,
    entries: &[StemEntry],
) -> Result<[u32; 257], HunspellError> {
    let total = u32::try_from(entries.len()).map_err(|_| HunspellError::LimitExceeded)?;
    let mut starts = [total; 257];
    let mut next_byte = 0usize;
    for (idx, &entry) in entries.iter().enumerate() {
        let Some(&first) = stem_of(arena, entry).as_bytes().first() else {
            continue;
        };
        let b = usize::from(first);
        if next_byte <= b {
            starts[next_byte..=b].fill(idx as u32);
            next_byte = b + 1;
        }
    }
    Ok(starts)
}

/// Builds the sorted canonical-uppercase-key -> original-stem index for mixed-case and flagged
/// fold-expanding all-caps stems, and reports whether any base all-caps stem carries flags.
fn build_onlyupcase(
    arena: &str,
    entries: &[StemEntry],
) -> Result<(Box<str>, Box<[OnlyUpcaseEntry]>, bool), HunspellError> {
    let mut key_arena = String::new();
    let mut out: Vec<OnlyUpcaseEntry> = Vec::new();
    let mut key_buf = String::new();
    let mut has_flagged_allcap = false;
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
        match classify_case(stem) {
            CaseKind::Mixed => {}
            CaseKind::AllCap => {
                if !has_flags {
                    continue;
                }
                has_flagged_allcap = true;
            }
            CaseKind::Lower | CaseKind::InitCap => continue,
        }
        key_buf.clear();
        push_upper_key(stem, &mut key_buf);
        if key_buf.as_str() == stem || key_buf.len() > u16::MAX as usize {
            continue;
        }
        let (offset, len) = append_stem(&mut key_arena, &key_buf)?;
        out.push(OnlyUpcaseEntry {
            offset,
            len,
            stem_len: first.len,
            stem_offset: first.offset,
        });
    }
    if out.len() > 1 {
        out.sort_unstable_by(|a, b| {
            slice_of(&key_arena, a.offset, a.len)
                .cmp(slice_of(&key_arena, b.offset, b.len))
                .then_with(|| {
                    slice_of(arena, a.stem_offset, a.stem_len)
                        .cmp(slice_of(arena, b.stem_offset, b.stem_len))
                })
        });
    }
    Ok((key_arena.into_boxed_str(), out.into_boxed_slice(), has_flagged_allcap))
}

fn scan_onlyupcase<'a>(
    key_arena: &str,
    stem_arena: &'a str,
    entries: &[OnlyUpcaseEntry],
    upper_key: &str,
    visit: &mut impl FnMut(&'a str) -> bool,
) -> bool {
    let start = entries.partition_point(|e| slice_of(key_arena, e.offset, e.len) < upper_key);
    for &entry in &entries[start..] {
        if slice_of(key_arena, entry.offset, entry.len) != upper_key {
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
pub(crate) fn parse_dic_line(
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
    let bytes = head.as_bytes();
    let mut slash_pos: Option<usize> = None;
    let mut clean_end = bytes.len();
    let mut has_escape = false;
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\\' {
            has_escape = true;
            break;
        } else if b == b'/' {
            slash_pos = Some(idx);
            clean_end = idx;
            break;
        } else if b == b' ' && starts_morph_tag(&head[idx + 1..]) {
            clean_end = idx;
            break;
        }
    }

    if !has_escape {
        stem_buf.push_str(head[..clean_end].trim_end_matches(' '));
    } else {
        let mut escaped = false;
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
