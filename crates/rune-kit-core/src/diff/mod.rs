//! A diff view for reviewing changes: files of hunks, unified or split, with word changes,
//! syntax colours, expandable unchanged ranges, line annotations and line selection, on a
//! virtual list that keeps a fifty-thousand-line diff at frame rate.
//!
//! [`parse`] reads a patch (`git diff`) and [`FileDiff::from_texts`] diffs two texts. Both come
//! directly from the `Send + Sync + 'static` diff core in `rune_headless::diff`. The app keeps a
//! [`DiffState`] of the files in its state and draws it with [`DiffView`]. A source-backed file
//! diffed from its texts can be edited right in the diff ([`DiffState::start_edit`]).

mod copy;
mod edit;
mod state;
mod view;

pub use rune_headless::diff::{
    DiffBacking, DiffMode, DiffOptions, FileDiff, FileStatus, Hunk, Line, LineKind, LineRef, Side, SplitRow,
    pair_lines, parse, parse_folded, strip_ansi, word_diff,
};
pub use state::{
    Annotation, DiffAction, DiffHighlightProvider, DiffLine, DiffRowKind, DiffRowMeta, DiffState, EXPAND_STEP, Expand,
    LineRange, OpenedRanges, PreparedDiff, ProvidedHighlights, SharedFileDiffs,
};
pub use view::{DiffEdit, DiffLabel, DiffLook, DiffNumbers, DiffSelectEvent, DiffSelectPhase, DiffView, FoldRow, Mark};
