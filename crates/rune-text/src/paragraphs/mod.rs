//! A text field laid out one paragraph at a time ([`El::dir_by_paragraph`](crate::El::dir_by_paragraph)):
//! each line a newline ends gets its own layout in the direction of its own first strong
//! character, as CSS's `unicode-bidi: plaintext` lays out a `contenteditable`. Parley gives a
//! layout one base direction, so an Arabic line under an English one needs a layout of its own.
//! The paragraphs stack in one field: one editor, one caret, one selection. An edit shapes only
//! the paragraphs it changed; the others keep their layouts from the field's last one.
//!
//! A mention pill's label is shaped between U+2068 FIRST STRONG ISOLATE and U+2069 POP
//! DIRECTIONAL ISOLATE, as a `dir="auto"` span with `unicode-bidi: isolate` is: `@src/app.ts`
//! stays left to right on an Arabic line, and the line's direction skips it. Positions outside
//! this module are the field's content bytes; [`Piece::shaped`] and [`Piece::content`] map them
//! onto a paragraph's shaped text and back.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};

use super::*;
use crate::Block;
use crate::{Direction, Flow, TextInput};

#[cfg(test)]
mod blank_tests;
#[cfg(test)]
mod certified_tests;
#[cfg(test)]
mod classified_splice_tests;
mod fallback_retain;
#[cfg(test)]
mod fallback_retain_tests;
#[cfg(test)]
mod fill_idle_spin_tests;
#[cfg(test)]
mod fill_reuse_tests;
#[cfg(test)]
mod fill_reuse_wrap_tests;
#[cfg(test)]
mod fixed_wrap_evict_tests;
#[cfg(test)]
mod fresh_reuse_tests;
#[cfg(test)]
mod hanging_wrap_tests;
mod flow;
pub(crate) mod keying;
mod layout;
mod lazy;
#[cfg(test)]
mod latin1_defer_tests;
#[cfg(test)]
mod lazy_burst_tests;
#[cfg(test)]
mod lazy_compact_tests;
#[cfg(test)]
mod lazy_splice_tests;
#[cfg(test)]
mod nowrap_tests;
#[cfg(test)]
mod piece_tests;
#[cfg(test)]
mod prop_wrap_evict_tests;
#[cfg(test)]
mod range_bounds_tests;
#[cfg(test)]
mod rebreak_defer_extra_tests;
#[cfg(test)]
mod rebreak_defer_tests;
#[cfg(test)]
mod rebreak_transfer_tests;
#[cfg(test)]
mod rebreak_waiting_tests;
#[cfg(test)]
mod reflow_keys_tests;
#[cfg(test)]
mod settled_cost_tests;
#[cfg(test)]
mod settled_ime_tests;
mod splice;
#[cfg(test)]
mod splice_tests;
#[cfg(test)]
mod switch_reuse_tests;
#[cfg(test)]
mod tests;
mod types;
#[cfg(test)]
mod two_splice_guard_tests;
#[cfg(test)]
mod two_splice_tests;
#[cfg(test)]
mod waiting_flow_tests;

use keying::{EditHint, Found, Keyed, ReuseBounds, Runs, count_newlines, flow_of, key_paragraphs, lookup_edit_hint, next_line_start, with_isolates};
#[cfg(test)]
use keying::reuse_bounds;
pub(crate) use keying::LineScan;
pub use keying::{common_end, common_start};
pub use lazy::AsciiLine;
pub(crate) use lazy::{
    AsciiFastBreak, FixedWrapCfg, Lazy, scan_printable_or_tab, scan_printable_or_tab_mask,
};
#[doc(hidden)] pub use flow::{RangeBoundsCache, RangeEdgeBounds};
pub(crate) use types::Top2Width;
pub use types::*;
use types::{inside, move_line_columns, no_wrap_ranges_in, pills_in, span_boxes_in, spans_in};

/// The bytes U+2068 and U+2069 each take.
const ISOLATE: usize = 3;
/// Keeps a by-paragraph layout's cache key apart from a one-layout one of the same text.
const PARAGRAPHS: u64 = 0x3c6e_f372_fe94_f82b;
/// More new paragraphs than this in one layout (a long paste) shape only those near the edit;
/// the others wait (`Lazy`).
const LAZY_MIN: usize = 8;
/// How many paragraphs before an edit's end a long paste shapes at once (a field's lines above
/// its caret, which follows the paste's end), and after its start.
const EAGER_END: usize = 24;
const EAGER_START: usize = 4;
/// The most lines one run holds: a keystroke inside a long paste keys its run's lines again,
/// and the other runs keep theirs.
const RUN_LINES: usize = 512;

