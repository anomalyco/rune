//! Streaming `.aff` directive parser backed by an explicit multi-line block state machine.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::str::SplitAsciiWhitespace;

use super::AffixData;
use super::AffixRule;
use super::AffixTable;
use super::BreakAnchor;
use super::BreakRule;
use super::CompoundAtom;
use super::CompoundQuant;
use super::CompoundRuleTable;
use super::ConvRule;
use super::ConvTable;
use super::DEFAULT_COMPOUND_MIN;
use super::DEFAULT_MAX_DIFF;
use super::DEFAULT_MAX_NGRAM_SUGS;
use super::KeyTable;
use super::MapTable;
use super::RepRule;
use super::RepTable;
use super::SpecialFlags;
use super::parse_ignore_chars;
use super::parse_try_chars;
use super::push_default_breaks;
use super::strip_affix_ignores;
use crate::condition::ConditionPool;
use crate::error::HunspellError;
use crate::error::MAX_AFFIX_RULES;
use crate::error::MAX_ARENA_BYTES;
use crate::error::MAX_BREAK_RULES;
use crate::error::MAX_COMPOUND_ATOMS_PER_RULE;
use crate::error::MAX_COMPOUND_RULE_ATOMS;
use crate::error::MAX_COMPOUND_RULES;
use crate::error::MAX_CONV_RULES;
use crate::error::MAX_MAP_GROUPS;
use crate::error::MAX_MAP_ITEMS;
use crate::error::MAX_MAP_ITEMS_PER_GROUP;
use crate::error::MAX_REP_RULES;
use crate::flags::EMPTY_FLAG_SET;
use crate::flags::Flag;
use crate::flags::FlagMode;
use crate::flags::FlagSetPool;
use crate::flags::decode_raw_single_flag;
use crate::flags::decode_single_flag;
use crate::flags::push_flag_alias;
use crate::flags::resolve_flag_set;

/// Explicit parser state for multi-line `.aff` table blocks.
#[derive(Clone, Copy, Debug)]
enum BlockState {
    None,
    Affix { is_prefix: bool, flag: Flag, cross: bool, remaining: usize },
    Table { kind: TableKind, remaining: usize },
}

#[derive(Clone, Copy, Debug)]
enum TableKind {
    Af,
    Break,
    CompoundRule,
    Iconv,
    Oconv,
    Rep,
    Map,
}

impl TableKind {
    const fn keyword(self) -> &'static str {
        match self {
            Self::Af => "AF",
            Self::Break => "BREAK",
            Self::CompoundRule => "COMPOUNDRULE",
            Self::Iconv => "ICONV",
            Self::Oconv => "OCONV",
            Self::Rep => "REP",
            Self::Map => "MAP",
        }
    }
}

struct AffBuilder {
    flag_mode: FlagMode,
    flag_aliases: Vec<u16>,
    ignore_chars: Box<[char]>,
    try_chars: String,
    key_layout: Box<str>,
    wordchars: Box<str>,
    special: SpecialFlags,
    compound_min: usize,
    compound_rule_atoms: Vec<CompoundAtom>,
    compound_rules: Vec<(u32, u16)>,
    max_ngram_sugs: usize,
    max_diff: u8,
    only_max_diff: bool,
    no_split_sugs: bool,
    fullstrip: bool,
    has_pfx_cont: bool,
    has_sfx_cont: bool,
    has_break: bool,
    breaks: Vec<BreakRule>,
    iconv: Vec<ConvRule>,
    oconv: Vec<ConvRule>,
    rep: Vec<RepRule>,
    map_groups: Vec<Box<[Box<str>]>>,
    map_items: usize,
    strings: String,
    conditions: ConditionPool,
    prefixes: Vec<AffixRule>,
    suffixes: Vec<AffixRule>,
    flag_buf: Vec<Flag>,
}

impl AffBuilder {
    fn new(flag_mode: FlagMode) -> Self {
        Self {
            flag_mode,
            flag_aliases: Vec::new(),
            ignore_chars: Box::new([]),
            try_chars: String::new(),
            key_layout: Box::from(""),
            wordchars: Box::from(""),
            special: SpecialFlags::default(),
            compound_min: DEFAULT_COMPOUND_MIN,
            compound_rule_atoms: Vec::new(),
            compound_rules: Vec::new(),
            max_ngram_sugs: DEFAULT_MAX_NGRAM_SUGS,
            max_diff: DEFAULT_MAX_DIFF,
            only_max_diff: false,
            no_split_sugs: false,
            fullstrip: false,
            has_pfx_cont: false,
            has_sfx_cont: false,
            has_break: false,
            breaks: Vec::new(),
            iconv: Vec::new(),
            oconv: Vec::new(),
            rep: Vec::new(),
            map_groups: Vec::new(),
            map_items: 0,
            strings: String::new(),
            conditions: ConditionPool::new(),
            prefixes: Vec::new(),
            suffixes: Vec::new(),
            flag_buf: Vec::new(),
        }
    }

    fn push_str(&mut self, s: &str) -> Result<(u32, u16), HunspellError> {
        if s.is_empty() {
            return Ok((0, 0));
        }
        let len = u16::try_from(s.len()).map_err(|_| HunspellError::WordTooLong)?;
        let next_len = self
            .strings
            .len()
            .checked_add(s.len())
            .ok_or(HunspellError::LimitExceeded)?;
        if next_len > MAX_ARENA_BYTES {
            return Err(HunspellError::LimitExceeded);
        }
        let off = u32::try_from(self.strings.len()).map_err(|_| HunspellError::LimitExceeded)?;
        self.strings.push_str(s);
        Ok((off, len))
    }

    fn single_flag(&mut self, token: Option<&str>, line: usize) -> Result<Flag, HunspellError> {
        let tok = token.ok_or(HunspellError::InvalidDirective { line })?;
        decode_single_flag(self.flag_mode, tok, line, &mut self.flag_buf)
    }

    fn finish(mut self) -> Result<AffixData, HunspellError> {
        if !self.has_break {
            push_default_breaks(&mut self.breaks);
        }
        if !self.ignore_chars.is_empty() {
            strip_affix_ignores(&mut self.prefixes, &mut self.strings, &self.ignore_chars)?;
            strip_affix_ignores(&mut self.suffixes, &mut self.strings, &self.ignore_chars)?;
            self.conditions.strip_ignores(&mut self.prefixes, &self.ignore_chars);
            self.conditions.strip_ignores(&mut self.suffixes, &self.ignore_chars);
        }
        self.conditions.shrink_to_fit();
        let key_neighbors = KeyTable::from_layout(&self.key_layout)?;
        let prefixes = AffixTable::build(self.prefixes, &self.strings, true);
        let suffixes = AffixTable::build(self.suffixes, &self.strings, false);
        Ok(AffixData {
            flag_mode: self.flag_mode,
            flag_aliases: self.flag_aliases.into_boxed_slice(),
            ignore_chars: self.ignore_chars,
            try_chars: self.try_chars.into_boxed_str(),
            key_neighbors,
            wordchars: self.wordchars,
            special: self.special,
            compound_min: self.compound_min,
            compound_rules: CompoundRuleTable::from_parts(
                self.compound_rule_atoms,
                self.compound_rules,
            ),
            max_ngram_sugs: self.max_ngram_sugs,
            max_diff: self.max_diff,
            only_max_diff: self.only_max_diff,
            no_split_sugs: self.no_split_sugs,
            fullstrip: self.fullstrip,
            has_pfx_cont: self.has_pfx_cont,
            has_sfx_cont: self.has_sfx_cont,
            breaks: self.breaks.into_boxed_slice(),
            iconv: ConvTable::from_rules(self.iconv),
            oconv: ConvTable::from_rules(self.oconv),
            rep: RepTable::from_rules(self.rep),
            map_groups: MapTable::from_groups(self.map_groups),
            strings: self.strings.into_boxed_str(),
            conditions: self.conditions,
            prefixes,
            suffixes,
        })
    }
}

/// Parses a UTF-8 Hunspell `.aff` document, interning affix continuation flags into `pool`.
pub(crate) fn parse_aff(
    aff: &str,
    pool: &mut FlagSetPool,
    flag_index: &mut BTreeMap<Box<[Flag]>, u16>,
) -> Result<AffixData, HunspellError> {
    let aff = aff.strip_prefix('\u{FEFF}').unwrap_or(aff);
    let flag_mode = scan_flag_mode(aff)?;
    let mut b = AffBuilder::new(flag_mode);
    let mut state = BlockState::None;

    for (zero_idx, raw_line) in aff.lines().enumerate() {
        let line = zero_idx + 1;
        let trimmed = raw_line.trim_ascii();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        let Some(kw) = parts.next() else {
            continue;
        };

        // Pass a cloned iterator so returning `Ok(None)` leaves `parts` unconsumed for
        // `parse_directive` when a declared block ends early.
        if let Some(next_state) =
            try_consume_block(state, kw, parts.clone(), line, &mut b, pool, flag_index)?
        {
            state = next_state;
            continue;
        }
        state = parse_directive(kw, &mut parts, line, &mut b)?;
    }

    b.finish()
}

fn scan_flag_mode(aff: &str) -> Result<FlagMode, HunspellError> {
    let mut mode = FlagMode::Short;
    for (zero_idx, raw_line) in aff.lines().enumerate() {
        let trimmed = raw_line.trim_ascii();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_ascii_whitespace();
        if parts.next() == Some("FLAG") {
            let line = zero_idx + 1;
            let tok = parts
                .next()
                .ok_or(HunspellError::InvalidFlagMode { line })?;
            mode = FlagMode::parse(tok, line)?;
        }
    }
    Ok(mode)
}

fn try_consume_block(
    state: BlockState,
    kw: &str,
    mut parts: SplitAsciiWhitespace<'_>,
    line: usize,
    b: &mut AffBuilder,
    pool: &mut FlagSetPool,
    flag_index: &mut BTreeMap<Box<[Flag]>, u16>,
) -> Result<Option<BlockState>, HunspellError> {
    match state {
        BlockState::None => Ok(None),
        BlockState::Affix {
            is_prefix,
            flag,
            cross,
            remaining,
        } => {
            let expected = if is_prefix { "PFX" } else { "SFX" };
            if kw != expected {
                return Ok(None);
            }
            let tok_flag = parts
                .next()
                .ok_or(HunspellError::InvalidDirective { line })?;
            let entry_flag = decode_single_flag(b.flag_mode, tok_flag, line, &mut b.flag_buf)?;
            if entry_flag != flag {
                return Ok(None);
            }
            let mut peek = parts.clone();
            if matches!(peek.next(), Some("Y" | "y" | "N" | "n"))
                && peek.next().is_some_and(is_ascii_usize)
                && peek.next().is_none_or(|tok| tok.starts_with('#'))
            {
                return Ok(None);
            }
            parse_affix_entry(is_prefix, flag, cross, &mut parts, line, b, pool, flag_index)?;
            Ok(Some(step_remaining(remaining, |r| BlockState::Affix {
                is_prefix,
                flag,
                cross,
                remaining: r,
            })))
        }
        BlockState::Table { kind, remaining } => {
            if kw != kind.keyword() {
                return Ok(None);
            }
            if matches!(kind, TableKind::Iconv | TableKind::Oconv | TableKind::Rep) {
                let mut peek = parts.clone();
                if peek.next().is_some_and(is_ascii_usize) && peek.next().is_none() {
                    return Ok(None);
                }
            }
            match kind {
                TableKind::Af => {
                    let raw = parts.next().ok_or(HunspellError::InvalidDirective { line })?;
                    push_flag_alias(&mut b.flag_aliases, b.flag_mode, raw, line, &mut b.flag_buf, pool, flag_index)?;
                }
                TableKind::Break => {
                    let pat = parts.next().ok_or(HunspellError::InvalidDirective { line })?;
                    if let Some(rule) = parse_break_rule(pat) {
                        if b.breaks.len() >= MAX_BREAK_RULES {
                            return Err(HunspellError::LimitExceeded);
                        }
                        b.breaks.push(rule);
                    }
                }
                TableKind::CompoundRule => {
                    let raw = parts.next().ok_or(HunspellError::InvalidDirective { line })?;
                    push_compound_rule(
                        &mut b.compound_rule_atoms,
                        &mut b.compound_rules,
                        b.flag_mode,
                        raw,
                        line,
                        &mut b.flag_buf,
                    )?;
                }
                TableKind::Iconv => push_conv(&mut b.iconv, &mut parts, line)?,
                TableKind::Oconv => push_conv(&mut b.oconv, &mut parts, line)?,
                TableKind::Rep => push_rep(&mut b.rep, &mut parts, line)?,
                TableKind::Map => {
                    let raw = parts.next().ok_or(HunspellError::InvalidDirective { line })?;
                    let group = parse_map_group(raw, line)?;
                    if group.len() >= 2 {
                        if b.map_groups.len() >= MAX_MAP_GROUPS
                            || b.map_items.saturating_add(group.len()) > MAX_MAP_ITEMS
                        {
                            return Err(HunspellError::LimitExceeded);
                        }
                        b.map_items += group.len();
                        b.map_groups.push(group);
                    }
                }
            }
            Ok(Some(step_remaining(remaining, |r| BlockState::Table { kind, remaining: r })))
        }
    }
}

fn parse_affix_entry(
    is_prefix: bool,
    flag: Flag,
    cross: bool,
    parts: &mut SplitAsciiWhitespace<'_>,
    line: usize,
    b: &mut AffBuilder,
    pool: &mut FlagSetPool,
    flag_index: &mut BTreeMap<Box<[Flag]>, u16>,
) -> Result<(), HunspellError> {
    let strip_tok = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let add_tok = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let cond_tok = parts.next().unwrap_or(".");
    let strip = if strip_tok == "0" { "" } else { strip_tok };
    let (add_raw, cont_raw) = match add_tok.split_once('/') {
        Some((a, c)) => (a, Some(c)),
        None => (add_tok, None),
    };
    let add = if add_raw == "0" { "" } else { add_raw };
    let cont_flags = if let Some(raw) = cont_raw {
        resolve_flag_set(b.flag_mode, &b.flag_aliases, raw, line, &mut b.flag_buf, pool, flag_index)?
    } else {
        EMPTY_FLAG_SET
    };
    let (strip_off, strip_len) = b.push_str(strip)?;
    let (add_off, add_len) = b.push_str(add)?;
    let cond = b.conditions.parse(cond_tok, line)?;
    let rule = AffixRule {
        flag,
        strip_off,
        strip_len,
        add_off,
        add_len,
        cont_flags,
        cross,
        cond,
    };
    if is_prefix {
        if b.prefixes.len() >= MAX_AFFIX_RULES {
            return Err(HunspellError::LimitExceeded);
        }
        if cont_flags != EMPTY_FLAG_SET {
            b.has_pfx_cont = true;
        }
        b.prefixes.push(rule);
    } else {
        if b.suffixes.len() >= MAX_AFFIX_RULES {
            return Err(HunspellError::LimitExceeded);
        }
        if cont_flags != EMPTY_FLAG_SET {
            b.has_sfx_cont = true;
        }
        b.suffixes.push(rule);
    }
    Ok(())
}

fn parse_directive(
    kw: &str,
    parts: &mut SplitAsciiWhitespace<'_>,
    line: usize,
    b: &mut AffBuilder,
) -> Result<BlockState, HunspellError> {
    match kw {
        "SET" | "FLAG" => {}
        "TRY" => {
            if let Some(raw) = parts.next() {
                parse_try_chars(raw, &mut b.try_chars)?;
            } else {
                b.try_chars.clear();
            }
        }
        "IGNORE" => b.ignore_chars = parse_ignore_chars(parts.next().unwrap_or(""))?,
        "KEY" => b.key_layout = Box::from(parts.next().unwrap_or("")),
        "WORDCHARS" => b.wordchars = Box::from(parts.next().unwrap_or("")),
        "NOSUGGEST" => b.special.nosuggest = Some(b.single_flag(parts.next(), line)?),
        "FORBIDDENWORD" => b.special.forbidden = Some(b.single_flag(parts.next(), line)?),
        "KEEPCASE" => b.special.keepcase = Some(b.single_flag(parts.next(), line)?),
        "NEEDAFFIX" | "PSEUDOROOT" => {
            b.special.needaffix = Some(b.single_flag(parts.next(), line)?);
        }
        "CIRCUMFIX" => b.special.circumfix = Some(b.single_flag(parts.next(), line)?),
        "ONLYINCOMPOUND" => b.special.onlyincompound = Some(b.single_flag(parts.next(), line)?),
        "COMPOUNDFLAG" => b.special.compound_flag = Some(b.single_flag(parts.next(), line)?),
        "COMPOUNDBEGIN" => b.special.compound_begin = Some(b.single_flag(parts.next(), line)?),
        "COMPOUNDMIDDLE" => b.special.compound_middle = Some(b.single_flag(parts.next(), line)?),
        "COMPOUNDEND" => b.special.compound_end = Some(b.single_flag(parts.next(), line)?),
        "COMPOUNDMIN" => b.compound_min = parse_usize(parts.next(), line)?.max(1),
        "MAXNGRAMSUGS" => b.max_ngram_sugs = parse_usize(parts.next(), line)?,
        "MAXDIFF" => b.max_diff = parse_usize(parts.next(), line)?.min(10) as u8,
        "ONLYMAXDIFF" => b.only_max_diff = true,
        "NOSPLITSUGS" => b.no_split_sugs = true,
        "FULLSTRIP" => b.fullstrip = true,
        "AF" | "BREAK" | "COMPOUNDRULE" | "ICONV" | "OCONV" | "REP" | "MAP" => {
            let kind = match kw {
                "AF" => TableKind::Af,
                "BREAK" => {
                    b.has_break = true;
                    b.breaks.clear();
                    TableKind::Break
                }
                "COMPOUNDRULE" => TableKind::CompoundRule,
                "ICONV" => TableKind::Iconv,
                "OCONV" => TableKind::Oconv,
                "REP" => TableKind::Rep,
                _ => TableKind::Map,
            };
            let count = parse_usize(parts.next(), line)?;
            return Ok(start_block(count, |r| BlockState::Table { kind, remaining: r }));
        }
        "PFX" | "SFX" => {
            let is_prefix = kw == "PFX";
            let flag = b.single_flag(parts.next(), line)?;
            let cross = match parts.next() {
                Some("Y" | "y") => true,
                Some("N" | "n") => false,
                _ => return Err(HunspellError::InvalidDirective { line }),
            };
            let count = parse_usize(parts.next(), line)?;
            return Ok(start_block(count, |r| BlockState::Affix {
                is_prefix,
                flag,
                cross,
                remaining: r,
            }));
        }
        _ => {}
    }
    Ok(BlockState::None)
}

#[inline]
fn start_block(count: usize, make: impl FnOnce(usize) -> BlockState) -> BlockState {
    if count == 0 {
        BlockState::None
    } else {
        make(count)
    }
}

#[inline]
fn step_remaining(remaining: usize, make: impl FnOnce(usize) -> BlockState) -> BlockState {
    if remaining <= 1 {
        BlockState::None
    } else {
        make(remaining - 1)
    }
}

#[inline]
fn is_ascii_usize(tok: &str) -> bool {
    !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_digit()) && tok.parse::<usize>().is_ok()
}

fn parse_usize(token: Option<&str>, line: usize) -> Result<usize, HunspellError> {
    let tok = token.ok_or(HunspellError::InvalidNumber { line })?;
    tok.parse()
        .map_err(|_| HunspellError::InvalidNumber { line })
}

fn push_conv(
    out: &mut Vec<ConvRule>,
    parts: &mut SplitAsciiWhitespace<'_>,
    line: usize,
) -> Result<(), HunspellError> {
    let from_raw = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let to = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let (from, anchor_end) = match from_raw.strip_suffix('_') {
        Some(stripped) => (stripped, true),
        None => (from_raw, false),
    };
    if !from.is_empty() {
        if out.len() >= MAX_CONV_RULES {
            return Err(HunspellError::LimitExceeded);
        }
        out.push(ConvRule {
            from: Box::from(from),
            to: Box::from(to),
            anchor_end,
        });
    }
    Ok(())
}

fn push_rep(
    out: &mut Vec<RepRule>,
    parts: &mut SplitAsciiWhitespace<'_>,
    line: usize,
) -> Result<(), HunspellError> {
    let from_raw = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let to_raw = parts
        .next()
        .ok_or(HunspellError::InvalidDirective { line })?;
    let (anchor_start, rest) = match from_raw.strip_prefix('^') {
        Some(r) => (true, r),
        None => (false, from_raw),
    };
    let (anchor_end, core) = match rest.strip_suffix('$') {
        Some(r) => (true, r),
        None => (false, rest),
    };
    if !core.is_empty() {
        if out.len() >= MAX_REP_RULES {
            return Err(HunspellError::LimitExceeded);
        }
        out.push(RepRule {
            from: replace_underscore(core),
            to: replace_underscore(to_raw),
            anchor_start,
            anchor_end,
        });
    }
    Ok(())
}

fn parse_break_rule(pat: &str) -> Option<BreakRule> {
    let (anchor, body) = if let Some(rest) = pat.strip_prefix('^') {
        if rest.ends_with('$') {
            return None;
        }
        (BreakAnchor::Start, rest)
    } else if let Some(rest) = pat.strip_suffix('$') {
        (BreakAnchor::End, rest)
    } else {
        (BreakAnchor::Anywhere, pat)
    };
    if body.is_empty() {
        return None;
    }
    Some(BreakRule {
        anchor,
        pattern: Box::from(body),
    })
}

fn replace_underscore(s: &str) -> Box<str> {
    if !s.contains('_') {
        return Box::from(s);
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(if ch == '_' { ' ' } else { ch });
    }
    out.into_boxed_str()
}

fn parse_map_group(raw: &str, line: usize) -> Result<Box<[Box<str>]>, HunspellError> {
    let mut items: Vec<Box<str>> = Vec::new();
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut rest = raw;
    while let Some(ch) = rest.chars().next() {
        let (entry, next_rest) = if ch == '(' {
            let after_open = &rest[1..];
            let (inner, after_close) = after_open
                .split_once(')')
                .ok_or(HunspellError::InvalidMap { line })?;
            (inner, after_close)
        } else {
            rest.split_at(ch.len_utf8())
        };
        rest = next_rest;
        if entry.is_empty() {
            continue;
        }
        if seen.insert(entry) {
            if items.len() >= MAX_MAP_ITEMS_PER_GROUP {
                return Err(HunspellError::LimitExceeded);
            }
            items.push(Box::from(entry));
        }
    }
    Ok(items.into_boxed_slice())
}

#[inline]
fn is_compound_meta(ch: char, grouped: bool) -> bool {
    matches!(ch, '*' | '?') || (grouped && matches!(ch, '(' | ')'))
}

fn push_compound_rule(
    atoms: &mut Vec<CompoundAtom>,
    rules: &mut Vec<(u32, u16)>,
    mode: FlagMode,
    raw: &str,
    line: usize,
    scratch: &mut Vec<Flag>,
) -> Result<(), HunspellError> {
    if rules.len() >= MAX_COMPOUND_RULES {
        return Err(HunspellError::LimitExceeded);
    }
    // Match Hunspell's `parse_defcpdtable`: parentheses are grouping syntax only when `(` appears.
    let grouped = raw.contains('(');
    let start = atoms.len();
    let mut rest = raw;
    let mut count = 0usize;
    while !rest.is_empty() {
        if count >= MAX_COMPOUND_ATOMS_PER_RULE || atoms.len() >= MAX_COMPOUND_RULE_ATOMS {
            return Err(HunspellError::LimitExceeded);
        }
        let (flag, after_flag) = if let Some(inner_and_rest) = rest.strip_prefix('(') {
            let (inner, after) = inner_and_rest
                .split_once(')')
                .ok_or(HunspellError::InvalidDirective { line })?;
            let flag = decode_raw_single_flag(mode, inner, line, scratch)?;
            (flag, after)
        } else {
            let mut chars = rest.chars();
            let first = chars.next().ok_or(HunspellError::InvalidDirective { line })?;
            if is_compound_meta(first, grouped) {
                return Err(HunspellError::InvalidDirective { line });
            }
            match mode {
                FlagMode::Short | FlagMode::Utf8 => {
                    let (tok, after) = rest.split_at(first.len_utf8());
                    let flag = decode_raw_single_flag(mode, tok, line, scratch)?;
                    (flag, after)
                }
                FlagMode::Long => {
                    let second = chars.next().ok_or(HunspellError::InvalidFlag { line })?;
                    if is_compound_meta(second, grouped) {
                        return Err(HunspellError::InvalidDirective { line });
                    }
                    let (tok, after) = rest.split_at(first.len_utf8() + second.len_utf8());
                    let flag = decode_raw_single_flag(mode, tok, line, scratch)?;
                    (flag, after)
                }
                FlagMode::Num => return Err(HunspellError::InvalidFlag { line }),
            }
        };
        let (quant, next_rest) = if let Some(after) = after_flag.strip_prefix('*') {
            (CompoundQuant::ZeroOrMore, after)
        } else if let Some(after) = after_flag.strip_prefix('?') {
            (CompoundQuant::ZeroOrOne, after)
        } else {
            (CompoundQuant::One, after_flag)
        };
        atoms.push(CompoundAtom { flag, quant });
        count += 1;
        rest = next_rest;
    }
    if count > 0 {
        let offset = u32::try_from(start).map_err(|_| HunspellError::LimitExceeded)?;
        let len = u16::try_from(count).map_err(|_| HunspellError::LimitExceeded)?;
        rules.push((offset, len));
    }
    Ok(())
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
