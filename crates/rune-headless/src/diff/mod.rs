//! Pure-data, `Send + Sync + 'static` unified and split diff core plus the zero-chrome
//! [`HeadlessDiff`] virtualized UI builder.
//!
//! The data model, parser, differ, line pairing, word-range diffing, and caller-owned
//! [`DiffState`] contain zero `Rc` handles or UI callbacks, so background workers can parse,
//! diff, fold, and drop [`FileDiff`] documents off the UI thread. [`HeadlessDiff`] and its
//! `Rc` callback typedefs live separately in [`builder`].

mod builder;
mod compute;
mod model;
mod myers;
mod pairs;
mod parse;
mod rows;
mod scratch;
mod state;
mod words;

pub use builder::{
    DiffActionHandler, DiffRowRender, DiffStateRef, HeadlessDiff, aria_diff_file, aria_diff_line,
    aria_diff_region,
};
pub use model::{
    DiffBacking, DiffOptions, FileDiff, FileStatus, Hunk, Line, LineKind, LineRef, Side,
};
pub use pairs::{SplitRow, pair_lines};
pub use parse::{parse, parse_folded, strip_ansi};
pub use rows::{
    DiffHighlight, DiffKeyAction, DiffLineRange, DiffLineRef, DiffMode, DiffVisibleRow,
};
pub use state::DiffState;
pub use words::{word_diff, word_diff_ranges};

#[cfg(test)]
mod fast_diff_tests;
#[cfg(test)]
mod fold_tests;
#[cfg(test)]
mod model_tests;
#[cfg(test)]
mod tests;
