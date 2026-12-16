//! Zero-dependency, `#![no_std]` + `alloc`, `#![forbid(unsafe_code)]` Hunspell spellchecking and
//! suggestion engine.
//!
//! # Layout
//!
//! - Base `.dic` stems are stored in one contiguous, sorted `Box<str>` arena indexed by compact
//!   8-byte `(offset: u32, len: u16, flag_idx: u16)` entries and a flat deduplicated flag-set
//!   pool, avoiding per-word heap allocations and hash maps.
//! - Affix rules (`PFX`/`SFX`) share one flat string arena and a compiled condition pool, indexed
//!   by their first (`PFX`) or last (`SFX`) UTF-8 byte for fast stripping.
//! - Checking supports `ICONV`, capitalization folding (honoring `KEEPCASE`), `FORBIDDENWORD`,
//!   `NEEDAFFIX`, 1- and 2-fold `PFX`/`SFX` stripping with cross-product, continuation flags, and
//!   `CIRCUMFIX`, `BREAK` splitting, and bounded `COMPOUND` / `COMPOUNDRULE` checking.
//! - Suggestions support `REP`, `MAP`, `KEY`, `TRY` 1-edit operations (delete, adjacent/long
//!   transpose, character move, doubled-pair collapse, replace, insert), two-word space splits
//!   (honoring `NOSPLITSUGS`), bounded n-gram fallback (honoring `MAXNGRAMSUGS`, `MAXDIFF`, and
//!   `ONLYMAXDIFF`), `OCONV`, deduplication, and `NOSUGGEST` / `FORBIDDENWORD` filtering.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

mod aff;
mod check;
mod condition;
mod dic;
mod error;
mod flags;
mod suggest;

pub use error::HunspellError;
pub use flags::FlagMode;
pub use suggest::MAX_SUGGESTIONS;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use aff::AffixData;
use aff::parse_aff;
use dic::WordList;
use flags::Flag;
use flags::FlagSetPool;

/// Compiled Hunspell dictionary parsed from a UTF-8 `.aff` / `.dic` pair.
#[derive(Clone, Debug)]
pub struct Dictionary {
    pub(crate) aff: AffixData,
    pub(crate) words: WordList,
}

impl Dictionary {
    /// Parses a UTF-8 Hunspell `.aff` and `.dic` pair (stripping any leading UTF-8 BOM).
    ///
    /// The first line of `dic` must begin with an unsigned integer word count (treated as a
    /// bounded capacity hint). Unrecognized `.aff` directives are skipped.
    pub fn new(aff: &str, dic: &str) -> Result<Self, HunspellError> {
        let mut flags = FlagSetPool::new();
        let mut flag_index: BTreeMap<Box<[Flag]>, u16> = BTreeMap::new();
        let aff_data = parse_aff(aff, &mut flags, &mut flag_index)?;
        let words = WordList::parse(
            dic,
            aff_data.flag_mode,
            &aff_data.flag_aliases,
            &aff_data.ignore_chars,
            flags,
            flag_index,
        )?;
        Ok(Self {
            aff: aff_data,
            words,
        })
    }

    /// Returns `true` if `word` is accepted by the dictionary.
    #[inline]
    pub fn check(&self, word: &str) -> bool {
        self.check_word(word)
    }

    /// Clears `out` and writes up to [`MAX_SUGGESTIONS`] deduplicated suggestions for `word`.
    #[inline]
    pub fn suggest(&self, word: &str, out: &mut Vec<String>) {
        self.suggest_word(word, out);
    }

    /// Parses and adds a single `.dic` line (honoring `\/` and `\\` escapes and optional `/flags`)
    /// to the dictionary's runtime word table.
    pub fn add(&mut self, word: &str) -> Result<(), HunspellError> {
        self.words.add_line(
            word,
            self.aff.flag_mode,
            &self.aff.flag_aliases,
            &self.aff.ignore_chars,
        )
    }

    /// Returns the total number of stored stem entries, including runtime additions.
    #[inline]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Returns `true` if the dictionary contains no stem entries.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.words.len() == 0
    }

    /// Returns the active flag encoding mode declared in `.aff`.
    #[inline]
    pub fn flag_mode(&self) -> FlagMode {
        self.aff.flag_mode
    }

    /// Returns the characters declared by the `.aff` `WORDCHARS` directive (empty if omitted).
    #[inline]
    pub fn wordchars(&self) -> &str {
        &self.aff.wordchars
    }
}
