//! Hunspell `.aff` data model and indexed affix, conversion, replacement, and break tables.

mod parse;

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::condition::Condition;
use crate::condition::ConditionPool;
use crate::error::HunspellError;
use crate::error::MAX_ARENA_BYTES;
use crate::error::MAX_IGNORE_CHARS;
use crate::error::MAX_TRY_CHARS;
use crate::error::MAX_WORD_BYTES;
use crate::flags::Flag;
use crate::flags::FlagMode;
use crate::flags::contains_flag;
use crate::flags::has_opt_flag;

pub(crate) use parse::parse_aff;

/// Default minimum compound-part length in Unicode scalar values (per Hunspell spec).
pub(super) const DEFAULT_COMPOUND_MIN: usize = 3;
/// Default maximum number of n-gram suggestions emitted per word (per Hunspell spec).
pub(super) const DEFAULT_MAX_NGRAM_SUGS: usize = 4;
/// Default `MAXDIFF` similarity threshold factor (`0..=10`; higher allows looser matches).
pub(super) const DEFAULT_MAX_DIFF: u8 = 5;

/// Position of a word piece during compound validation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompoundPos {
    /// Complete word outside a compound; rejects `ONLYINCOMPOUND`.
    Standalone,
    /// Leading part of a compound word.
    Begin,
    /// Interior part of a compound word (3+ parts).
    Middle,
    /// Trailing part of a compound word.
    End,
    /// Any word part (including `ONLYINCOMPOUND`), used as a single-probe `COMPOUNDRULE` pre-check.
    Any,
    /// Part of a `COMPOUNDRULE` compound matching a specific flag (including `ONLYINCOMPOUND`).
    Rule(Flag),
}

/// Repetition quantifier attached to a [`CompoundAtom`] in a `COMPOUNDRULE` pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompoundQuant {
    /// Exactly once (no trailing quantifier).
    One,
    /// Zero or one time (`?`).
    ZeroOrOne,
    /// Zero or more times (`*`).
    ZeroOrMore,
}

/// Single quantified flag atom inside a compiled `COMPOUNDRULE` pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompoundAtom {
    pub(crate) flag: Flag,
    pub(crate) quant: CompoundQuant,
}

/// Flat storage for compiled `COMPOUNDRULE` patterns (`rules[i] = (atom_offset, atom_len)`).
#[derive(Clone, Debug, Default)]
pub(crate) struct CompoundRuleTable {
    atoms: Box<[CompoundAtom]>,
    rules: Box<[(u32, u16)]>,
}

impl CompoundRuleTable {
    pub(super) fn from_parts(atoms: Vec<CompoundAtom>, rules: Vec<(u32, u16)>) -> Self {
        Self {
            atoms: atoms.into_boxed_slice(),
            rules: rules.into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.rules.len()
    }

    #[inline]
    pub(crate) fn rule(&self, idx: usize) -> &[CompoundAtom] {
        let (offset, len) = self.rules[idx];
        let start = offset as usize;
        &self.atoms[start..start + usize::from(len)]
    }
}

/// Anchor for a `BREAK` pattern (`pattern`, `^pattern`, or `pattern$`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BreakAnchor {
    Anywhere,
    Start,
    End,
}

/// Single `BREAK` splitting rule.
#[derive(Clone, Debug)]
pub(crate) struct BreakRule {
    pub(crate) anchor: BreakAnchor,
    pub(crate) pattern: Box<str>,
}

/// Single `ICONV` or `OCONV` substitution pair.
///
/// A trailing `_` in the `.aff` pattern is stripped and recorded as `anchor_end = true`
/// (matching Hunspell and `spellbook` end-of-word anchoring).
#[derive(Clone, Debug)]
pub(super) struct ConvRule {
    pub(super) from: Box<str>,
    pub(super) to: Box<str>,
    pub(super) anchor_end: bool,
}

/// Computes a 64-bit byte-presence mask mapping each byte `b` to bit `b & 63`.
#[inline]
pub(crate) fn byte_mask_64(bytes: &[u8]) -> u64 {
    let mut mask = 0u64;
    for &b in bytes {
        mask |= 1u64 << (b & 63);
    }
    mask
}

#[inline]
fn set_byte_bit(bits: &mut [u64; 4], b: u8) {
    bits[usize::from(b >> 6)] |= 1u64 << (b & 63);
}

#[inline]
pub(crate) fn has_byte_bit(bits: &[u64; 4], b: u8) -> bool {
    (bits[usize::from(b >> 6)] & (1u64 << (b & 63))) != 0
}

/// Longest-match `ICONV` / `OCONV` substitution table with a 256-bit first-byte filter.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConvTable {
    rules: Box<[ConvRule]>,
    first_byte: [u64; 4],
}

impl ConvTable {
    pub(super) fn from_rules(rules: Vec<ConvRule>) -> Self {
        let mut first_byte = [0u64; 4];
        for rule in &rules {
            if let Some(&b) = rule.from.as_bytes().first() {
                set_byte_bit(&mut first_byte, b);
            }
        }
        Self {
            rules: rules.into_boxed_slice(),
            first_byte,
        }
    }

    #[inline]
    fn has_first_byte(&self, b: u8) -> bool {
        has_byte_bit(&self.first_byte, b)
    }

    /// Applies greedy longest-match conversion to `input`.
    ///
    /// Returns `None` if expanding rules would exceed [`MAX_WORD_BYTES`].
    pub(crate) fn apply<'a>(&self, input: &'a str) -> Option<Cow<'a, str>> {
        if self.rules.is_empty() || !input.bytes().any(|b| self.has_first_byte(b)) {
            return Some(Cow::Borrowed(input));
        }
        let bytes = input.as_bytes();
        let mut out: Option<String> = None;
        let mut i = 0usize;
        while i < input.len() {
            let tail = &input[i..];
            if self.has_first_byte(bytes[i]) {
                let mut best: Option<&ConvRule> = None;
                for rule in self.rules.iter() {
                    let matched = if rule.anchor_end {
                        tail == &*rule.from
                    } else {
                        tail.starts_with(&*rule.from)
                    };
                    if matched
                        && best.is_none_or(|b| {
                            rule.from.len() > b.from.len()
                                || (rule.from.len() == b.from.len() && rule.anchor_end && !b.anchor_end)
                        })
                    {
                        best = Some(rule);
                    }
                }
                if let Some(rule) = best {
                    let buf = out.get_or_insert_with(|| {
                        let mut s = String::with_capacity(input.len());
                        s.push_str(&input[..i]);
                        s
                    });
                    if buf.len().saturating_add(rule.to.len()) > MAX_WORD_BYTES {
                        return None;
                    }
                    buf.push_str(&rule.to);
                    i += rule.from.len();
                    continue;
                }
            }
            let Some(ch) = tail.chars().next() else {
                break;
            };
            if let Some(buf) = out.as_mut() {
                if buf.len().saturating_add(ch.len_utf8()) > MAX_WORD_BYTES {
                    return None;
                }
                buf.push(ch);
            }
            i += ch.len_utf8();
        }
        Some(match out {
            Some(s) => Cow::Owned(s),
            None => Cow::Borrowed(input),
        })
    }
}

/// Single `REP` suggestion replacement rule (`_` already expanded to `' '`).
#[derive(Clone, Debug)]
pub(crate) struct RepRule {
    pub(crate) from: Box<str>,
    pub(crate) to: Box<str>,
    pub(crate) anchor_start: bool,
    pub(crate) anchor_end: bool,
}

/// `REP` suggestion replacement table paired with a dense 64-bit byte-presence mask per rule.
///
/// Each mask maps byte `b` in `rule.from` to bit `b & 63`, so `(word_mask & mask) != mask`
/// rejects non-matching rules without dereferencing the rule entry or scanning `word`.
#[derive(Clone, Debug, Default)]
pub(crate) struct RepTable {
    masks: Box<[u64]>,
    rules: Box<[RepRule]>,
}

impl RepTable {
    pub(super) fn from_rules(rules: Vec<RepRule>) -> Self {
        let masks: Box<[u64]> = rules
            .iter()
            .map(|rule| byte_mask_64(rule.from.as_bytes()))
            .collect();
        Self {
            masks,
            rules: rules.into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    #[inline]
    pub(crate) fn masks(&self) -> &[u64] {
        &self.masks
    }

    #[inline]
    pub(crate) fn rules(&self) -> &[RepRule] {
        &self.rules
    }
}

/// `MAP` equivalence groups paired with global and per-group 256-bit first-byte filters.
#[derive(Clone, Debug, Default)]
pub(crate) struct MapTable {
    first_byte: [u64; 4],
    group_first_byte: Box<[[u64; 4]]>,
    groups: Box<[Box<[Box<str>]>]>,
}

impl MapTable {
    pub(super) fn from_groups(groups: Vec<Box<[Box<str>]>>) -> Self {
        let mut first_byte = [0u64; 4];
        let mut group_first_byte = Vec::with_capacity(groups.len());
        for group in &groups {
            let mut mask = [0u64; 4];
            for member in group.iter() {
                if let Some(&b) = member.as_bytes().first() {
                    set_byte_bit(&mut mask, b);
                    set_byte_bit(&mut first_byte, b);
                }
            }
            group_first_byte.push(mask);
        }
        Self {
            first_byte,
            group_first_byte: group_first_byte.into_boxed_slice(),
            groups: groups.into_boxed_slice(),
        }
    }

    #[inline]
    pub(crate) fn has_first_byte(&self, b: u8) -> bool {
        has_byte_bit(&self.first_byte, b)
    }

    #[inline]
    pub(crate) fn may_match(&self, word: &str) -> bool {
        !self.groups.is_empty() && word.bytes().any(|b| self.has_first_byte(b))
    }

    #[inline]
    pub(crate) fn group_first_byte(&self) -> &[[u64; 4]] {
        &self.group_first_byte
    }

    #[inline]
    pub(crate) fn groups(&self) -> &[Box<[Box<str>]>] {
        &self.groups
    }
}

/// Indexed `KEY` keyboard-neighbor table preserving exact per-key neighbor order and multiplicity.
///
/// Duplicate neighbors are retained verbatim because suggestion probing decrements the shared
/// probe budget on every emitted candidate, including repeated keys.
#[derive(Clone, Debug, Default)]
pub(crate) struct KeyTable {
    neighbors: Box<[char]>,
    ascii: Box<[(u32, u32)]>,
    non_ascii: Box<[(char, u32, u32)]>,
}

impl KeyTable {
    pub(super) fn from_layout(layout: &str) -> Result<Self, HunspellError> {
        let mut pairs: Vec<(char, char)> = Vec::new();
        for row in layout.split('|') {
            let mut prev: Option<char> = None;
            let mut iter = row.chars().peekable();
            while let Some(cur) = iter.next() {
                let next = iter.peek().copied();
                for neighbor in [prev, next].into_iter().flatten() {
                    if neighbor != cur {
                        pairs.push((cur, neighbor));
                    }
                }
                prev = Some(cur);
            }
        }
        if pairs.is_empty() {
            return Ok(Self::default());
        }
        if u32::try_from(pairs.len()).is_err() {
            return Err(HunspellError::LimitExceeded);
        }
        // Stable sort keeps each key's neighbors in their exact row-by-row, left-to-right order.
        pairs.sort_by_key(|&(cur, _)| cur);
        let neighbors: Box<[char]> = pairs.iter().map(|&(_, n)| n).collect();
        let mut ascii: Vec<(u32, u32)> = Vec::new();
        let mut non_ascii: Vec<(char, u32, u32)> = Vec::new();
        let mut start = 0usize;
        while start < pairs.len() {
            let key = pairs[start].0;
            let mut end = start + 1;
            while end < pairs.len() && pairs[end].0 == key {
                end += 1;
            }
            let span = (start as u32, end as u32);
            if key.is_ascii() {
                if ascii.is_empty() {
                    ascii.resize(128, (0, 0));
                }
                ascii[usize::from(key as u8)] = span;
            } else {
                non_ascii.push((key, span.0, span.1));
            }
            start = end;
        }
        Ok(Self {
            neighbors,
            ascii: ascii.into_boxed_slice(),
            non_ascii: non_ascii.into_boxed_slice(),
        })
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.neighbors.is_empty()
    }

    #[inline]
    pub(crate) fn neighbors(&self, ch: char) -> &[char] {
        let (start, end) = if ch.is_ascii() {
            if self.ascii.is_empty() {
                return &[];
            }
            self.ascii[usize::from(ch as u8)]
        } else {
            let Ok(idx) = self.non_ascii.binary_search_by_key(&ch, |&(k, _, _)| k) else {
                return &[];
            };
            let (_, s, e) = self.non_ascii[idx];
            (s, e)
        };
        &self.neighbors[start as usize..end as usize]
    }
}

/// Compact `PFX` or `SFX` rule referencing `AffixData`'s string arena and `FlagSetPool`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AffixRule {
    pub(crate) flag: Flag,
    pub(crate) strip_off: u32,
    pub(crate) strip_len: u16,
    pub(crate) add_off: u32,
    pub(crate) add_len: u16,
    pub(crate) cont_flags: u16,
    pub(crate) cross: bool,
    pub(crate) cond: Condition,
}

/// Affix rules indexed by the first (`PFX`) or last (`SFX`) UTF-8 byte of `add`.
///
/// Bucket `256` holds rules with an empty `add` string.
#[derive(Clone, Debug)]
pub(crate) struct AffixTable {
    rules: Box<[AffixRule]>,
    buckets: Box<[(u32, u32)]>,
}

impl AffixTable {
    pub(super) fn build(mut rules: Vec<AffixRule>, strings: &str, is_prefix: bool) -> Self {
        if rules.is_empty() {
            return Self {
                rules: Box::new([]),
                buckets: Box::new([]),
            };
        }
        rules.sort_unstable_by_key(|r| bucket_of(*r, strings, is_prefix));
        let mut buckets = vec![(0u32, 0u32); 257];
        let mut start = 0usize;
        while start < rules.len() {
            let b = bucket_of(rules[start], strings, is_prefix);
            let mut end = start + 1;
            while end < rules.len() && bucket_of(rules[end], strings, is_prefix) == b {
                end += 1;
            }
            buckets[b] = (start as u32, end as u32);
            start = end;
        }
        Self {
            rules: rules.into_boxed_slice(),
            buckets: buckets.into_boxed_slice(),
        }
    }

    /// Returns all stored affix rules across all edge-byte buckets.
    #[inline]
    pub(crate) fn all_rules(&self) -> &[AffixRule] {
        &self.rules
    }

    /// Returns `(matching_edge_byte_rules, empty_add_rules)`.
    #[inline]
    pub(crate) fn candidates(&self, edge_byte: Option<u8>) -> (&[AffixRule], &[AffixRule]) {
        if self.rules.is_empty() {
            return (&[], &[]);
        }
        let primary = match edge_byte {
            Some(b) => self.bucket(usize::from(b)),
            None => &[],
        };
        (primary, self.bucket(256))
    }

    #[inline]
    fn bucket(&self, idx: usize) -> &[AffixRule] {
        let (start, end) = self.buckets[idx];
        &self.rules[start as usize..end as usize]
    }
}

#[inline]
fn bucket_of(rule: AffixRule, strings: &str, is_prefix: bool) -> usize {
    if rule.add_len == 0 {
        return 256;
    }
    let start = rule.add_off as usize;
    let end = start + usize::from(rule.add_len);
    let bytes = &strings.as_bytes()[start..end];
    let b = if is_prefix {
        bytes[0]
    } else {
        bytes[bytes.len() - 1]
    };
    usize::from(b)
}

/// Optional semantic flag IDs declared by single-flag `.aff` directives.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SpecialFlags {
    pub(crate) nosuggest: Option<Flag>,
    pub(crate) forbidden: Option<Flag>,
    pub(crate) keepcase: Option<Flag>,
    pub(crate) needaffix: Option<Flag>,
    pub(crate) circumfix: Option<Flag>,
    pub(crate) onlyincompound: Option<Flag>,
    pub(crate) compound_flag: Option<Flag>,
    pub(crate) compound_begin: Option<Flag>,
    pub(crate) compound_middle: Option<Flag>,
    pub(crate) compound_end: Option<Flag>,
}

/// Strips any character in `ignore` from `word`, borrowing `word` without allocating when
/// `ignore` is empty or matches no character in `word`.
#[inline]
pub(crate) fn strip_ignored<'a>(word: &'a str, ignore: &[char]) -> Cow<'a, str> {
    if ignore.is_empty() || !word.chars().any(|ch| ignore.contains(&ch)) {
        return Cow::Borrowed(word);
    }
    Cow::Owned(word.chars().filter(|ch| !ignore.contains(ch)).collect())
}

/// Deduplicates Unicode scalars from `raw` in first-seen order into `push`, returning
/// [`HunspellError::LimitExceeded`] when more than `max_chars` distinct scalars appear.
///
/// ASCII scalars use an inline 128-bit bitmask (`O(1)`, zero heap allocation); non-ASCII scalars
/// fall back to a temporary [`BTreeSet`] for worst-case `O(log K)` lookups.
fn dedup_chars(
    raw: &str,
    max_chars: usize,
    mut push: impl FnMut(char),
) -> Result<(), HunspellError> {
    let mut ascii_seen = [0u64; 2];
    let mut non_ascii_seen: BTreeSet<char> = BTreeSet::new();
    let mut count = 0usize;
    for ch in raw.chars() {
        let is_new = if ch.is_ascii() {
            let b = ch as u8;
            let word = &mut ascii_seen[(b >> 6) as usize];
            let bit = 1u64 << (b & 63);
            if (*word & bit) != 0 {
                false
            } else {
                *word |= bit;
                true
            }
        } else {
            non_ascii_seen.insert(ch)
        };
        if is_new {
            if count >= max_chars {
                return Err(HunspellError::LimitExceeded);
            }
            count += 1;
            push(ch);
        }
    }
    Ok(())
}

/// Appends up to [`MAX_TRY_CHARS`] deduplicated Unicode scalars from a `TRY` directive token in
/// first-seen order into `out`.
pub(super) fn parse_try_chars(raw: &str, out: &mut String) -> Result<(), HunspellError> {
    out.clear();
    dedup_chars(raw, MAX_TRY_CHARS, |ch| out.push(ch))
}

/// Collects up to [`MAX_IGNORE_CHARS`] deduplicated Unicode scalars from an `IGNORE` directive
/// token in first-seen order.
pub(super) fn parse_ignore_chars(raw: &str) -> Result<Box<[char]>, HunspellError> {
    let mut out = Vec::new();
    dedup_chars(raw, MAX_IGNORE_CHARS, |ch| out.push(ch))?;
    Ok(out.into_boxed_slice())
}

fn clean_span(
    off: &mut u32,
    len: &mut u16,
    strings: &mut String,
    ignore: &[char],
) -> Result<(), HunspellError> {
    let start = *off as usize;
    let end = start + usize::from(*len);
    let raw = &strings[start..end];
    if !raw.chars().any(|ch| ignore.contains(&ch)) {
        return Ok(());
    }
    let cleaned: String = raw.chars().filter(|ch| !ignore.contains(ch)).collect();
    if cleaned.is_empty() {
        *off = 0;
        *len = 0;
        return Ok(());
    }
    let next_len = strings
        .len()
        .checked_add(cleaned.len())
        .ok_or(HunspellError::LimitExceeded)?;
    if next_len > MAX_ARENA_BYTES {
        return Err(HunspellError::LimitExceeded);
    }
    let new_off = u32::try_from(strings.len()).map_err(|_| HunspellError::LimitExceeded)?;
    let new_len = u16::try_from(cleaned.len()).map_err(|_| HunspellError::WordTooLong)?;
    strings.push_str(&cleaned);
    *off = new_off;
    *len = new_len;
    Ok(())
}

/// Strips `ignore` characters from every affix rule's `add` and `strip` strings before bucketing,
/// re-appending only modified strings into `strings`.
pub(super) fn strip_affix_ignores(
    rules: &mut [AffixRule],
    strings: &mut String,
    ignore: &[char],
) -> Result<(), HunspellError> {
    for rule in rules.iter_mut() {
        clean_span(&mut rule.add_off, &mut rule.add_len, strings, ignore)?;
        clean_span(&mut rule.strip_off, &mut rule.strip_len, strings, ignore)?;
    }
    Ok(())
}

/// Populates Hunspell's default hyphen `BREAK` rules when no `BREAK` directive was declared.
pub(super) fn push_default_breaks(breaks: &mut Vec<BreakRule>) {
    for anchor in [BreakAnchor::Start, BreakAnchor::End, BreakAnchor::Anywhere] {
        breaks.push(BreakRule {
            anchor,
            pattern: Box::from("-"),
        });
    }
}

/// Parsed, immutable Hunspell affix configuration.
#[derive(Clone, Debug)]
pub(crate) struct AffixData {
    pub(crate) flag_mode: FlagMode,
    pub(crate) flag_aliases: Box<[u16]>,
    pub(crate) ignore_chars: Box<[char]>,
    pub(crate) try_chars: Box<str>,
    pub(crate) key_neighbors: KeyTable,
    pub(crate) wordchars: Box<str>,
    pub(crate) special: SpecialFlags,
    pub(crate) compound_min: usize,
    pub(crate) compound_rules: CompoundRuleTable,
    pub(crate) max_ngram_sugs: usize,
    pub(crate) max_diff: u8,
    pub(crate) only_max_diff: bool,
    pub(crate) no_split_sugs: bool,
    pub(crate) fullstrip: bool,
    pub(crate) has_pfx_cont: bool,
    pub(crate) has_sfx_cont: bool,
    pub(crate) breaks: Box<[BreakRule]>,
    pub(crate) iconv: ConvTable,
    pub(crate) oconv: ConvTable,
    pub(crate) rep: RepTable,
    pub(crate) map_groups: MapTable,
    strings: Box<str>,
    pub(crate) conditions: ConditionPool,
    pub(crate) prefixes: AffixTable,
    pub(crate) suffixes: AffixTable,
}

impl AffixData {
    #[inline]
    pub(crate) fn table(&self, is_prefix: bool) -> &AffixTable {
        if is_prefix {
            &self.prefixes
        } else {
            &self.suffixes
        }
    }

    #[inline]
    pub(crate) fn rule_strip(&self, rule: AffixRule) -> &str {
        let start = rule.strip_off as usize;
        &self.strings[start..start + usize::from(rule.strip_len)]
    }

    #[inline]
    pub(crate) fn rule_add(&self, rule: AffixRule) -> &str {
        let start = rule.add_off as usize;
        &self.strings[start..start + usize::from(rule.add_len)]
    }

    #[inline]
    pub(crate) fn is_forbidden(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.forbidden)
    }

    #[inline]
    pub(crate) fn is_nosuggest(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.nosuggest)
    }

    #[inline]
    pub(crate) fn is_keepcase(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.keepcase)
    }

    #[inline]
    pub(crate) fn is_needaffix(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.needaffix)
    }

    #[inline]
    pub(crate) fn is_circumfix(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.circumfix)
    }

    #[inline]
    pub(crate) fn is_onlyincompound(&self, flags: &[Flag]) -> bool {
        has_opt_flag(flags, self.special.onlyincompound)
    }

    #[inline]
    pub(crate) const fn has_compound(&self) -> bool {
        self.special.compound_flag.is_some()
            || self.special.compound_begin.is_some()
            || self.special.compound_middle.is_some()
            || self.special.compound_end.is_some()
    }

    #[inline]
    fn has_compound_role(&self, flags: &[Flag], pos: CompoundPos) -> bool {
        let role = match pos {
            CompoundPos::Begin => self.special.compound_begin,
            CompoundPos::Middle => self.special.compound_middle,
            CompoundPos::End => self.special.compound_end,
            CompoundPos::Standalone | CompoundPos::Any | CompoundPos::Rule(_) => return false,
        };
        has_opt_flag(flags, self.special.compound_flag) || has_opt_flag(flags, role)
    }

    #[inline]
    pub(crate) fn compound_ok_multi(
        &self,
        a: &[Flag],
        b: &[Flag],
        c: &[Flag],
        pos: CompoundPos,
    ) -> bool {
        match pos {
            CompoundPos::Standalone => {
                !self.is_onlyincompound(a)
                    && !self.is_onlyincompound(b)
                    && !self.is_onlyincompound(c)
            }
            CompoundPos::Begin | CompoundPos::Middle | CompoundPos::End => {
                self.has_compound_role(a, pos)
                    || self.has_compound_role(b, pos)
                    || self.has_compound_role(c, pos)
            }
            CompoundPos::Any => true,
            CompoundPos::Rule(flag) => {
                contains_flag(a, flag) || contains_flag(b, flag) || contains_flag(c, flag)
            }
        }
    }
}
