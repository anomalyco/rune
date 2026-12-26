//! Error types and hard parser limits for `rune-hunspell`.

use core::fmt;

/// Maximum UTF-8 byte length accepted for a single flat string arena (128 MiB).
pub(crate) const MAX_ARENA_BYTES: usize = 128 * 1024 * 1024;
/// Maximum number of `.dic` stem entries accepted when loading a dictionary.
pub(crate) const MAX_DIC_WORDS: usize = 4_000_000;
/// Maximum number of `PFX` or `SFX` rules stored in a single affix table.
pub(crate) const MAX_AFFIX_RULES: usize = 262_144;
/// Maximum number of `ICONV` or `OCONV` rules stored in a single table.
pub(crate) const MAX_CONV_RULES: usize = 16_384;
/// Maximum number of `REP` replacement rules.
pub(crate) const MAX_REP_RULES: usize = 65_536;
/// Maximum number of `MAP` equivalence groups.
pub(crate) const MAX_MAP_GROUPS: usize = 4_096;
/// Maximum number of distinct entries in a single `MAP` equivalence group.
pub(crate) const MAX_MAP_ITEMS_PER_GROUP: usize = 256;
/// Maximum total number of entries across all `MAP` equivalence groups.
pub(crate) const MAX_MAP_ITEMS: usize = 65_536;
/// Maximum number of distinct characters in a `TRY` directive.
pub(crate) const MAX_TRY_CHARS: usize = 1_024;
/// Maximum number of distinct characters in an `IGNORE` directive.
pub(crate) const MAX_IGNORE_CHARS: usize = 256;
/// Maximum number of `BREAK` rules.
pub(crate) const MAX_BREAK_RULES: usize = 1_024;
/// Maximum number of `COMPOUNDRULE` patterns.
pub(crate) const MAX_COMPOUND_RULES: usize = 4_096;
/// Maximum total number of compiled atoms across all `COMPOUNDRULE` patterns.
pub(crate) const MAX_COMPOUND_RULE_ATOMS: usize = 65_536;
/// Maximum number of atoms in a single `COMPOUNDRULE` pattern.
pub(crate) const MAX_COMPOUND_ATOMS_PER_RULE: usize = 256;
/// Maximum UTF-8 byte length of an expanded `ICONV`/`OCONV` output or checked word.
pub(crate) const MAX_WORD_BYTES: usize = 4_096;
/// Maximum number of distinct deduplicated flag sets (fits in `u16`).
pub(crate) const MAX_FLAG_SETS: usize = u16::MAX as usize;
/// Maximum number of `AF` flag-alias table entries (1-based `u16` index).
pub(crate) const MAX_FLAG_ALIASES: usize = u16::MAX as usize;
/// Maximum number of unique flags in a single flag set.
pub(crate) const MAX_FLAGS_PER_SET: usize = 1_024;
/// Maximum number of condition atoms in a single affix rule.
pub(crate) const MAX_CONDITION_OPS: usize = 256;
/// Maximum number of characters in a single `[...]` / `[^...]` condition class.
pub(crate) const MAX_CLASS_CHARS: usize = 1_024;
/// Maximum total number of `CondOp` entries in the affix condition pool.
pub(crate) const MAX_CONDITION_POOL: usize = 1_048_576;

/// Error returned when parsing a Hunspell `.aff`/`.dic` pair or adding a word entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HunspellError {
    /// The `.dic` input had no header line declaring a word count.
    MissingWordCount,
    /// The `.dic` header line did not start with an unsigned integer word count.
    InvalidWordCount,
    /// The `.aff` `FLAG` directive named an unrecognized flag encoding mode.
    InvalidFlagMode {
        /// One-based line number in the `.aff` source.
        line: usize,
    },
    /// A flag token or flag list could not be decoded in the active `FLAG` mode.
    InvalidFlag {
        /// One-based line number in the source input.
        line: usize,
    },
    /// A `.aff` directive was missing required arguments or had an invalid keyword field.
    InvalidDirective {
        /// One-based line number in the `.aff` source.
        line: usize,
    },
    /// A numeric argument in a `.aff` directive could not be parsed.
    InvalidNumber {
        /// One-based line number in the `.aff` source.
        line: usize,
    },
    /// A `PFX`/`SFX` condition contained an empty or unclosed character class.
    InvalidCondition {
        /// One-based line number in the `.aff` source.
        line: usize,
    },
    /// A `MAP` entry contained an unclosed parenthesized multi-character group.
    InvalidMap {
        /// One-based line number in the `.aff` source.
        line: usize,
    },
    /// A word entry passed to [`crate::Dictionary::add`] was empty.
    EmptyWord,
    /// A word entry passed to [`crate::Dictionary::add`] contained a line break.
    InvalidWord,
    /// A single stem or affix string exceeded the 65,535-byte table limit.
    WordTooLong,
    /// The dictionary exceeded 65,535 distinct deduplicated flag sets.
    TooManyFlagSets,
    /// A dictionary table or string arena exceeded its bounded safety ceiling.
    LimitExceeded,
}

impl fmt::Display for HunspellError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::MissingWordCount => f.write_str("missing word count on first line of .dic"),
            Self::InvalidWordCount => f.write_str("invalid word count on first line of .dic"),
            Self::InvalidFlagMode { line } => {
                write!(f, "unsupported FLAG mode in .aff at line {line}")
            }
            Self::InvalidFlag { line } => write!(f, "invalid Hunspell flag at line {line}"),
            Self::InvalidDirective { line } => {
                write!(f, "malformed .aff directive at line {line}")
            }
            Self::InvalidNumber { line } => {
                write!(f, "invalid integer in .aff directive at line {line}")
            }
            Self::InvalidCondition { line } => {
                write!(f, "invalid affix condition in .aff at line {line}")
            }
            Self::InvalidMap { line } => write!(f, "invalid MAP entry in .aff at line {line}"),
            Self::EmptyWord => f.write_str("dictionary word entry must not be empty"),
            Self::InvalidWord => f.write_str("dictionary word entry must not contain line breaks"),
            Self::WordTooLong => f.write_str("dictionary stem or affix exceeds 65,535 bytes"),
            Self::TooManyFlagSets => {
                f.write_str("dictionary exceeds 65,535 distinct flag sets")
            }
            Self::LimitExceeded => f.write_str("dictionary exceeds bounded parser capacity limit"),
        }
    }
}

impl core::error::Error for HunspellError {}
