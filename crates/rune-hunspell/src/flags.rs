//! Hunspell flag encoding modes, decoding, and compact deduplicated flag-set storage.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;

use crate::error::HunspellError;
use crate::error::MAX_FLAG_ALIASES;
use crate::error::MAX_FLAG_SETS;
use crate::error::MAX_FLAGS_PER_SET;

/// Numeric representation of a single decoded Hunspell flag.
///
/// - [`FlagMode::Short`]: `0..=0xFF` (one byte).
/// - [`FlagMode::Long`]: `0..=0xFFFF` (two bytes packed big-endian).
/// - [`FlagMode::Num`]: `0..=0xFFFF` (parsed decimal `u16`).
/// - [`FlagMode::Utf8`]: `0..=0x10_FFFF` (Unicode scalar value).
pub(crate) type Flag = u32;

/// Index of the canonical empty flag set inside [`FlagSetPool`].
pub(crate) const EMPTY_FLAG_SET: u16 = 0;

/// Encoding of flag lists specified by the `.aff` `FLAG` directive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlagMode {
    /// Default single-byte ASCII/ISO flag mode (`FLAG` omitted or `default`).
    #[default]
    Short,
    /// Two-byte flag pairs (`FLAG long`).
    Long,
    /// Comma-separated unsigned 16-bit decimal numbers (`FLAG num`).
    Num,
    /// Single Unicode scalar value per flag (`FLAG UTF-8`).
    ///
    /// Single-flag `.aff` fields (such as `PFX`, `SFX`, and `FORBIDDENWORD`) accept a base scalar
    /// followed by trailing Unicode variation selectors and store the base scalar, while flag
    /// lists and `COMPOUNDRULE` patterns preserve every scalar (matching Hunspell v1.7.6).
    Utf8,
}

impl FlagMode {
    /// Parses the argument of a `.aff` `FLAG` directive.
    pub(crate) fn parse(token: &str, line: usize) -> Result<Self, HunspellError> {
        if token.eq_ignore_ascii_case("default") || token.eq_ignore_ascii_case("short") {
            Ok(Self::Short)
        } else if token.eq_ignore_ascii_case("long") {
            Ok(Self::Long)
        } else if token.eq_ignore_ascii_case("num") {
            Ok(Self::Num)
        } else if token.eq_ignore_ascii_case("utf-8") || token.eq_ignore_ascii_case("utf8") {
            Ok(Self::Utf8)
        } else {
            Err(HunspellError::InvalidFlagMode { line })
        }
    }
}

/// Maps a Unicode scalar decoded from ASCII, ISO-8859-1, or ISO-8859-15 back to its single byte.
#[inline]
const fn single_byte_flag(ch: char) -> Option<u8> {
    match ch {
        '\u{0000}'..='\u{00FF}' => Some(ch as u8),
        '\u{20AC}' => Some(0xA4),
        '\u{0160}' => Some(0xA6),
        '\u{0161}' => Some(0xA8),
        '\u{017D}' => Some(0xB4),
        '\u{017E}' => Some(0xB8),
        '\u{0152}' => Some(0xBC),
        '\u{0153}' => Some(0xBD),
        '\u{0178}' => Some(0xBE),
        _ => None,
    }
}

/// Returns `true` if `ch` is a Unicode variation selector (`U+FE00..=U+FE0F` or
/// `U+E0100..=U+E01EF`), which only modifies the preceding scalar's presentation.
#[inline]
const fn is_variation_selector(ch: char) -> bool {
    matches!(ch, '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

/// Decodes a flag string into `out` (clearing it first), without sorting or deduplicating.
pub(crate) fn decode_flags(
    mode: FlagMode,
    raw: &str,
    line: usize,
    out: &mut Vec<Flag>,
) -> Result<(), HunspellError> {
    out.clear();
    if raw.is_empty() {
        return Ok(());
    }
    match mode {
        FlagMode::Short => {
            for ch in raw.chars() {
                if out.len() >= MAX_FLAGS_PER_SET * 2 {
                    // Still allow harmless duplicates before dedup up to a generous cap.
                    return Err(HunspellError::LimitExceeded);
                }
                let byte = single_byte_flag(ch).ok_or(HunspellError::InvalidFlag { line })?;
                out.push(Flag::from(byte));
            }
        }
        FlagMode::Long => {
            let mut chars = raw.chars();
            while let Some(hi_ch) = chars.next() {
                let hi = single_byte_flag(hi_ch).ok_or(HunspellError::InvalidFlag { line })?;
                let lo_ch = chars.next().ok_or(HunspellError::InvalidFlag { line })?;
                let lo = single_byte_flag(lo_ch).ok_or(HunspellError::InvalidFlag { line })?;
                if out.len() >= MAX_FLAGS_PER_SET * 2 {
                    return Err(HunspellError::LimitExceeded);
                }
                out.push((Flag::from(hi) << 8) | Flag::from(lo));
            }
        }
        FlagMode::Num => {
            for part in raw.split(',') {
                if part.is_empty() {
                    return Err(HunspellError::InvalidFlag { line });
                }
                let val: u16 = part
                    .parse()
                    .map_err(|_| HunspellError::InvalidFlag { line })?;
                if out.len() >= MAX_FLAGS_PER_SET * 2 {
                    return Err(HunspellError::LimitExceeded);
                }
                out.push(Flag::from(val));
            }
        }
        FlagMode::Utf8 => {
            for ch in raw.chars() {
                if out.len() >= MAX_FLAGS_PER_SET * 2 {
                    return Err(HunspellError::LimitExceeded);
                }
                out.push(Flag::from(ch));
            }
        }
    }
    Ok(())
}

/// Resolves a flag-list token: when `aliases` is non-empty and `raw` is a non-empty ASCII
/// decimal integer, returns `Ok(Some(aliases[id - 1]))` (1-based) or `Err(InvalidFlag)` when
/// `id` is `0` or out of range; otherwise decodes literal flags into `out` and returns `Ok(None)`.
pub(crate) fn decode_flags_or_alias(
    mode: FlagMode,
    aliases: &[u16],
    raw: &str,
    line: usize,
    out: &mut Vec<Flag>,
) -> Result<Option<u16>, HunspellError> {
    out.clear();
    if !aliases.is_empty() && !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        let id = raw
            .parse::<usize>()
            .ok()
            .filter(|&n| (1..=aliases.len()).contains(&n))
            .ok_or(HunspellError::InvalidFlag { line })?;
        return Ok(Some(aliases[id - 1]));
    }
    decode_flags(mode, raw, line, out)?;
    Ok(None)
}

/// Resolves an `AF` alias or literal flag token and interns it into `pool` using `index`.
pub(crate) fn resolve_flag_set(
    mode: FlagMode,
    aliases: &[u16],
    raw: &str,
    line: usize,
    scratch: &mut Vec<Flag>,
    pool: &mut FlagSetPool,
    index: &mut BTreeMap<Box<[Flag]>, u16>,
) -> Result<u16, HunspellError> {
    match decode_flags_or_alias(mode, aliases, raw, line, scratch)? {
        Some(id) => Ok(id),
        None => pool.intern_indexed(scratch, index),
    }
}

/// Decodes a literal `AF` entry (never referencing prior aliases) and appends its flag-set ID.
pub(crate) fn push_flag_alias(
    aliases: &mut Vec<u16>,
    mode: FlagMode,
    raw: &str,
    line: usize,
    scratch: &mut Vec<Flag>,
    pool: &mut FlagSetPool,
    index: &mut BTreeMap<Box<[Flag]>, u16>,
) -> Result<(), HunspellError> {
    if aliases.len() >= MAX_FLAG_ALIASES {
        return Err(HunspellError::LimitExceeded);
    }
    let id = resolve_flag_set(mode, &[], raw, line, scratch, pool, index)?;
    aliases.push(id);
    Ok(())
}

/// Decodes a token that must represent exactly one Hunspell flag.
///
/// In [`FlagMode::Utf8`], a single base scalar followed by trailing Unicode variation selectors
/// (such as `☎️` = `U+260E U+FE0F`) returns the base scalar, matching Hunspell v1.7.6's
/// `decode_flag` `w[0]` semantics, while still rejecting multi-flag tokens and bare variation
/// selectors.
pub(crate) fn decode_single_flag(
    mode: FlagMode,
    raw: &str,
    line: usize,
    scratch: &mut Vec<Flag>,
) -> Result<Flag, HunspellError> {
    if mode == FlagMode::Utf8 {
        scratch.clear();
        let mut chars = raw.chars();
        let first = chars.next().ok_or(HunspellError::InvalidFlag { line })?;
        if is_variation_selector(first) || !chars.all(is_variation_selector) {
            return Err(HunspellError::InvalidFlag { line });
        }
        return Ok(Flag::from(first));
    }
    decode_raw_single_flag(mode, raw, line, scratch)
}

/// Decodes a token that must represent exactly one literal flag without stripping variation
/// selectors, used by `COMPOUNDRULE` atoms where every UTF-8 scalar remains its own flag.
pub(crate) fn decode_raw_single_flag(
    mode: FlagMode,
    raw: &str,
    line: usize,
    scratch: &mut Vec<Flag>,
) -> Result<Flag, HunspellError> {
    decode_flags(mode, raw, line, scratch)?;
    if scratch.len() != 1 {
        return Err(HunspellError::InvalidFlag { line });
    }
    Ok(scratch[0])
}

/// Flat, deduplicated store of sorted Hunspell flag sets.
///
/// Set index `0` is always the empty set. Every stored set occupies a contiguous sorted slice
/// `values[offsets[i]..offsets[i + 1]]`, eliminating per-word `Vec` headers and heap allocations.
#[derive(Clone, Debug)]
pub(crate) struct FlagSetPool {
    values: Vec<Flag>,
    /// Length is `num_sets + 1`; `offsets[0] == 0` and `offsets[1] == 0`.
    offsets: Vec<u32>,
}

impl FlagSetPool {
    /// Creates a pool pre-populated with only [`EMPTY_FLAG_SET`].
    pub(crate) fn new() -> Self {
        Self {
            values: Vec::new(),
            offsets: vec![0, 0],
        }
    }

    /// Returns the sorted, deduplicated flags for `idx`.
    #[inline]
    pub(crate) fn get(&self, idx: u16) -> &[Flag] {
        let i = usize::from(idx);
        let start = self.offsets[i] as usize;
        let end = self.offsets[i + 1] as usize;
        &self.values[start..end]
    }

    /// Interns `flags` (sorting and deduplicating in place) using a temporary `BTreeMap` index
    /// for worst-case `O(log U)` lookup during bulk dictionary loading.
    pub(crate) fn intern_indexed(
        &mut self,
        flags: &mut Vec<Flag>,
        index: &mut BTreeMap<Box<[Flag]>, u16>,
    ) -> Result<u16, HunspellError> {
        normalize_flags(flags)?;
        if flags.is_empty() {
            return Ok(EMPTY_FLAG_SET);
        }
        if let Some(&existing) = index.get(flags.as_slice()) {
            return Ok(existing);
        }
        let id = self.push_unique(flags)?;
        index.insert(flags.as_slice().into(), id);
        Ok(id)
    }

    /// Interns `flags` (sorting and deduplicating in place) by scanning existing sets.
    ///
    /// Used on the cold [`crate::Dictionary::add`] path so the runtime dictionary retains no
    /// lookup map.
    pub(crate) fn intern_linear(&mut self, flags: &mut Vec<Flag>) -> Result<u16, HunspellError> {
        normalize_flags(flags)?;
        if flags.is_empty() {
            return Ok(EMPTY_FLAG_SET);
        }
        let count = self.offsets.len() - 1;
        for i in 1..count {
            let start = self.offsets[i] as usize;
            let end = self.offsets[i + 1] as usize;
            if &self.values[start..end] == flags.as_slice() {
                return Ok(i as u16);
            }
        }
        self.push_unique(flags)
    }

    /// Trims excess vector capacity after loading finishes.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.values.shrink_to_fit();
        self.offsets.shrink_to_fit();
    }

    fn push_unique(&mut self, flags: &[Flag]) -> Result<u16, HunspellError> {
        let next_idx = self.offsets.len() - 1;
        if next_idx > MAX_FLAG_SETS {
            return Err(HunspellError::TooManyFlagSets);
        }
        let new_len = self
            .values
            .len()
            .checked_add(flags.len())
            .ok_or(HunspellError::LimitExceeded)?;
        let end_u32 = u32::try_from(new_len).map_err(|_| HunspellError::LimitExceeded)?;
        self.values.extend_from_slice(flags);
        self.offsets.push(end_u32);
        Ok(next_idx as u16)
    }
}

fn normalize_flags(flags: &mut Vec<Flag>) -> Result<(), HunspellError> {
    if flags.len() > 1 {
        flags.sort_unstable();
        flags.dedup();
    }
    if flags.len() > MAX_FLAGS_PER_SET {
        return Err(HunspellError::LimitExceeded);
    }
    Ok(())
}

/// Returns `true` if `sorted_flags` contains `flag`.
#[inline]
pub(crate) fn contains_flag(sorted_flags: &[Flag], flag: Flag) -> bool {
    if sorted_flags.len() <= 8 {
        sorted_flags.contains(&flag)
    } else {
        sorted_flags.binary_search(&flag).is_ok()
    }
}

/// Returns `true` if `target` is `Some(f)` and `sorted_flags` contains `f`.
#[inline]
pub(crate) fn has_opt_flag(sorted_flags: &[Flag], target: Option<Flag>) -> bool {
    match target {
        Some(flag) => contains_flag(sorted_flags, flag),
        None => false,
    }
}
