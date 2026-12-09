//! What a diff is: files of hunks of lines, parsed from a patch or computed from two texts.
//!
//! All types in this module are pure data (`Send + Sync + 'static`), backed by shared immutable
//! `Arc<Source>` buffers so diffs can be prepared on background workers, cloned cheaply, and
//! dropped off the UI thread.

use std::ops::Range;
use std::sync::Arc;

use super::{compute, pairs};

/// The two sides of a diff: the text before the change (`Old`) and after it (`New`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Side {
    Old,
    #[default]
    New,
}

/// What a line of a hunk is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LineKind {
    /// Unchanged, on both sides.
    Context,
    /// Only on the new side.
    Added,
    /// Only on the old side.
    Removed,
}

/// A line of one side of a file: what annotations, selections, and [`FileDiff::line_text`]
/// point at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct LineRef {
    pub side: Side,
    /// 1-based line number.
    pub line: u32,
}

impl LineRef {
    /// Creates a 1-based reference to `line` on `side`.
    pub const fn new(side: Side, line: u32) -> LineRef {
        LineRef { side, line }
    }
}

/// One line of a hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Line {
    pub kind: LineKind,
    /// Its 1-based number on the old side, unless it was added.
    pub old: Option<u32>,
    /// Its 1-based number on the new side, unless it was removed.
    pub new: Option<u32>,
    /// The line without its line break.
    pub text: String,
    /// Byte ranges of `text` that differ from the line it replaced or was replaced by (word
    /// changes), when it pairs with one: one range from the first changed word to the last.
    pub changes: Vec<Range<usize>>,
    /// The index in its hunk's `lines` of the line this changed line pairs with: the added line
    /// a removed one sits beside in split view, or the removed line an added one does. Its word
    /// changes are against that line.
    pub pair: Option<usize>,
    /// The file ends here without a line break (`\ No newline at end of file`).
    pub no_newline: bool,
}

impl Line {
    pub(super) fn new(kind: LineKind, old: Option<u32>, new: Option<u32>, text: &str) -> Line {
        Line {
            kind,
            old,
            new,
            text: text.to_owned(),
            changes: Vec::new(),
            pair: None,
            no_newline: false,
        }
    }

    /// Its 1-based line number on `side`.
    pub const fn number(&self, side: Side) -> Option<u32> {
        match side {
            Side::Old => self.old,
            Side::New => self.new,
        }
    }
}

/// A run of changed lines with the unchanged lines around them.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct Hunk {
    /// Where the hunk starts on the old side, as its `@@` header says: the line after which
    /// lines are inserted when `old_count` is 0.
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    /// The text after the header's closing `@@`, often the enclosing function.
    pub section: String,
    pub lines: Vec<Line>,
}

impl Hunk {
    /// The first line number the hunk covers on `side` (its start, or the line after it when
    /// it covers none there).
    pub const fn first(&self, side: Side) -> u32 {
        let (start, count) = match side {
            Side::Old => (self.old_start, self.old_count),
            Side::New => (self.new_start, self.new_count),
        };
        if count == 0 {
            start.saturating_add(1)
        } else if start == 0 {
            1
        } else {
            start
        }
    }

    /// The first line number the hunk covers on `side`, in `u64` so a hunk at `u32::MAX`
    /// never saturates before range checks.
    pub const fn first_u64(&self, side: Side) -> u64 {
        let (start, count) = match side {
            Side::Old => (self.old_start, self.old_count),
            Side::New => (self.new_start, self.new_count),
        };
        if count == 0 {
            start as u64 + 1
        } else if start == 0 {
            1
        } else {
            start as u64
        }
    }

    /// One past the last line number the hunk covers on `side`, in `u64` so a hunk at
    /// `u32::MAX` still covers line `u32::MAX`.
    pub const fn end_u64(&self, side: Side) -> u64 {
        let count = match side {
            Side::Old => self.old_count,
            Side::New => self.new_count,
        };
        self.first_u64(side) + count as u64
    }

    /// The header line as a patch writes it, `@@ -1,4 +1,5 @@ section`.
    pub fn header(&self) -> String {
        let range = |start: u32, count: u32| {
            if count == 1 {
                format!("{start}")
            } else {
                format!("{start},{count}")
            }
        };
        let mut h = format!(
            "@@ -{} +{} @@",
            range(self.old_start, self.old_count),
            range(self.new_start, self.new_count)
        );
        if !self.section.is_empty() {
            h.push(' ');
            h.push_str(&self.section);
        }
        h
    }
}

/// What happened to a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FileStatus {
    #[default]
    Modified,
    Added,
    Deleted,
    Renamed,
    Copied,
}

/// Whether a [`FileDiff`] carries only patch hunks or both immutable whole-file texts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DiffBacking {
    /// Parsed from a unified patch, marked binary, or stripped via [`FileDiff::strip_sources`] /
    /// [`FileDiff::into_patch_only`]: whole texts are absent, so context gaps cannot unfold and
    /// the new side is read-only.
    #[default]
    PatchOnly,
    /// Built from whole texts ([`FileDiff::from_texts`], [`FileDiff::between`], or
    /// [`FileDiff::fold`]): both sides are backed by shared immutable source buffers.
    SourceBacked,
}

/// One file's changes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct FileDiff {
    /// The path before the change; `None` for an added file.
    pub old_path: Option<String>,
    /// The path after the change; `None` for a deleted file.
    pub new_path: Option<String>,
    pub status: FileStatus,
    /// A rename's or copy's similarity, in percent.
    pub similarity: Option<u8>,
    /// File modes, as `100644`, when the patch gives them.
    pub old_mode: Option<String>,
    pub new_mode: Option<String>,
    /// The patch says the file is binary (or an input contained a NUL byte), so it has no lines.
    pub binary: bool,
    pub hunks: Vec<Hunk>,
    #[cfg_attr(
        feature = "serde",
        serde(
            default,
            skip_serializing_if = "Sources::is_patch_only",
            with = "serde_sources"
        )
    )]
    pub(super) sources: Sources,
}

/// Explicit source-backing state: either both sides are absent (`PatchOnly`) or both are
/// present as shared immutable [`Source`] buffers (`Both`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Sources {
    #[default]
    PatchOnly,
    Both {
        old: Arc<Source>,
        new: Arc<Source>,
    },
}

// `Arc` carries a non-null niche, so `Sources` stays two pointers wide with zero tag overhead.
const _: () = assert!(std::mem::size_of::<Sources>() == 2 * std::mem::size_of::<usize>());

#[cfg(feature = "serde")]
impl Sources {
    fn is_patch_only(&self) -> bool {
        matches!(self, Self::PatchOnly)
    }
}

#[cfg(feature = "serde")]
mod serde_sources {
    use std::sync::Arc;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::{Source, Sources};

    pub(super) fn serialize<S: Serializer>(
        sources: &Sources,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match sources {
            Sources::PatchOnly => Option::<(&str, &str)>::None.serialize(serializer),
            Sources::Both { old, new } => {
                Some((old.text.as_str(), new.text.as_str())).serialize(serializer)
            }
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Sources, D::Error> {
        Ok(
            match Option::<(String, String)>::deserialize(deserializer)? {
                None => Sources::PatchOnly,
                Some((old, new)) => Sources::Both {
                    old: Arc::new(Source::from_string(old)),
                    new: Arc::new(Source::from_string(new)),
                },
            },
        )
    }
}

/// A whole text stored once, indexed by compact `(start, end)` byte offsets per line.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Source {
    text: String,
    /// Each line's byte range, without its line break.
    lines: Vec<(u32, u32)>,
}

impl Source {
    pub(super) fn new(text: &str) -> Source {
        Source::from_string(text.to_owned())
    }

    pub(super) fn from_string(text: String) -> Source {
        let mut lines = Vec::new();
        let mut start = 0;
        for (i, _) in text.match_indices('\n') {
            let end = if text[..i].ends_with('\r') { i - 1 } else { i };
            lines.push((start as u32, end as u32));
            start = i + 1;
        }
        if start < text.len() {
            let end = if text.ends_with('\r') {
                text.len() - 1
            } else {
                text.len()
            };
            lines.push((start as u32, end as u32));
        }
        Source { text, lines }
    }

    /// Line `n` (1-based).
    pub(super) fn line(&self, n: u32) -> Option<&str> {
        let &(a, b) = self.lines.get((n as usize).checked_sub(1)?)?;
        Some(&self.text[a as usize..b as usize])
    }

    pub(super) fn len(&self) -> u32 {
        self.lines.len() as u32
    }

    pub(super) fn ends_without_newline(&self) -> bool {
        !self.text.is_empty() && !self.text.ends_with('\n')
    }

    pub(super) fn heap_bytes(&self) -> usize {
        self.text.capacity() + self.lines.capacity() * std::mem::size_of::<(u32, u32)>()
    }
}

/// Lines of context around each change in a diff computed from texts, as `git diff` keeps.
const CONTEXT: u32 = 3;

/// Options for diffing two texts with [`FileDiff::from_texts_with`] or [`FileDiff::between_with`].
///
/// Defaults to three lines of context around each change and exact line comparison.
///
/// ```
/// use rune_headless::diff::{DiffOptions, FileDiff};
///
/// let options = DiffOptions::new().context(4).ignore_edge_whitespace(true);
/// let file = FileDiff::from_texts_with("a.txt", "   keep\n  old\n", "\tkeep\n  new\n", options);
/// assert_eq!((file.additions(), file.deletions()), (1, 1));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DiffOptions {
    context: u32,
    ignore_edge_whitespace: bool,
}

impl Default for DiffOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl DiffOptions {
    /// Default diff options: three lines of context and exact whitespace comparison.
    pub const fn new() -> Self {
        Self {
            context: CONTEXT,
            ignore_edge_whitespace: false,
        }
    }

    /// Unchanged lines to keep around each change (default `3`).
    pub const fn context(mut self, context: u32) -> Self {
        self.context = context;
        self
    }

    /// Ignore leading and trailing ASCII spaces (`' '`) and tabs (`'\t'`) when comparing lines
    /// (default `false`).
    ///
    /// Interior whitespace changes and missing trailing newlines still count as changes, and
    /// each side keeps its original text for rendering, selection and copying.
    pub const fn ignore_edge_whitespace(mut self, ignore: bool) -> Self {
        self.ignore_edge_whitespace = ignore;
        self
    }

    /// Configured unchanged context lines around each change.
    pub const fn context_lines(self) -> u32 {
        self.context
    }

    /// Whether leading and trailing ASCII spaces and tabs are ignored when comparing lines.
    pub const fn ignores_edge_whitespace(self) -> bool {
        self.ignore_edge_whitespace
    }
}

impl FileDiff {
    pub(super) fn empty(old_path: Option<String>, new_path: Option<String>) -> FileDiff {
        FileDiff {
            old_path,
            new_path,
            status: FileStatus::Modified,
            similarity: None,
            old_mode: None,
            new_mode: None,
            binary: false,
            hunks: Vec::new(),
            sources: Sources::PatchOnly,
        }
    }

    /// The diff of `old` to `new`, a file at `path`, with three lines of context around each
    /// change and word changes on paired lines. Both texts stay with it, so every unchanged
    /// range between hunks can be expanded.
    pub fn from_texts(path: impl Into<String>, old: &str, new: &str) -> FileDiff {
        FileDiff::from_texts_with(path, old, new, DiffOptions::new())
    }

    /// [`FileDiff::from_texts`] with `context` unchanged lines around each change instead of
    /// three: four is what jsdiff keeps.
    pub fn from_texts_with_context(
        path: impl Into<String>,
        old: &str,
        new: &str,
        context: u32,
    ) -> FileDiff {
        FileDiff::from_texts_with(path, old, new, DiffOptions::new().context(context))
    }

    /// [`FileDiff::from_texts`] configured with `options`.
    ///
    /// ```
    /// use rune_headless::diff::{DiffOptions, FileDiff};
    ///
    /// let file = FileDiff::from_texts_with(
    ///     "a.txt",
    ///     "   keep\n  old\n",
    ///     "\tkeep\n  new\n",
    ///     DiffOptions::new().ignore_edge_whitespace(true),
    /// );
    /// assert_eq!((file.additions(), file.deletions()), (1, 1));
    /// ```
    pub fn from_texts_with(
        path: impl Into<String>,
        old: &str,
        new: &str,
        options: DiffOptions,
    ) -> FileDiff {
        let path = path.into();
        FileDiff::between_with(Some(path.clone()), Some(path), old, new, options)
    }

    /// [`FileDiff::from_texts`] for a file whose path changed (a rename), was added (`old_path`
    /// `None`, `old` empty) or deleted (`new_path` `None`, `new` empty).
    pub fn between(
        old_path: Option<String>,
        new_path: Option<String>,
        old: &str,
        new: &str,
    ) -> FileDiff {
        FileDiff::between_with(old_path, new_path, old, new, DiffOptions::new())
    }

    /// [`FileDiff::between`] with `context` unchanged lines around each change.
    pub fn between_with_context(
        old_path: Option<String>,
        new_path: Option<String>,
        old: &str,
        new: &str,
        context: u32,
    ) -> FileDiff {
        FileDiff::between_with(
            old_path,
            new_path,
            old,
            new,
            DiffOptions::new().context(context),
        )
    }

    /// [`FileDiff::between`] configured with `options`.
    ///
    /// ```
    /// use rune_headless::diff::{DiffOptions, FileDiff, Side};
    ///
    /// let file = FileDiff::between_with(
    ///     Some("old.txt".into()),
    ///     Some("new.txt".into()),
    ///     "   keep\nold\n",
    ///     "\tkeep\nnew\n",
    ///     DiffOptions::new().ignore_edge_whitespace(true),
    /// );
    /// assert_eq!(file.side_text_line(Side::Old, 1), Some("   keep"));
    /// assert_eq!(file.side_text_line(Side::New, 1), Some("\tkeep"));
    /// ```
    pub fn between_with(
        old_path: Option<String>,
        new_path: Option<String>,
        old: &str,
        new: &str,
        options: DiffOptions,
    ) -> FileDiff {
        let mut f = FileDiff::empty(old_path, new_path);
        f.status = match (&f.old_path, &f.new_path) {
            (None, _) => FileStatus::Added,
            (_, None) => FileStatus::Deleted,
            (Some(a), Some(b)) if a != b => FileStatus::Renamed,
            _ => FileStatus::Modified,
        };
        if old.contains('\0') || new.contains('\0') {
            f.binary = true;
            return f;
        }
        let (old, new) = (Arc::new(Source::new(old)), Arc::new(Source::new(new)));
        f.hunks = compute::hunks(&old, &new, options);
        f.sources = Sources::Both { old, new };
        pairs::pair_lines(&mut f.hunks);
        f
    }

    /// The path to show: the new one, or the old one for a deleted file.
    pub fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    /// Lines added across all hunks.
    pub fn additions(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == LineKind::Added)
            .count()
    }

    /// Lines removed across all hunks.
    pub fn deletions(&self) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == LineKind::Removed)
            .count()
    }

    /// Whether this diff carries full whole-file texts or only patch hunks.
    pub const fn backing(&self) -> DiffBacking {
        match self.sources {
            Sources::PatchOnly => DiffBacking::PatchOnly,
            Sources::Both { .. } => DiffBacking::SourceBacked,
        }
    }

    /// Whether the unchanged lines between hunks can be shown.
    pub const fn expandable(&self) -> bool {
        matches!(self.sources, Sources::Both { .. })
    }

    /// Heap capacity in bytes of the stored old and new whole-file source buffers (each side's
    /// text capacity plus its line-offset table capacity), or `0` when [`DiffBacking::PatchOnly`].
    ///
    /// Cloned [`FileDiff`] values share the same underlying `Arc` buffers.
    pub fn source_bytes(&self) -> usize {
        match &self.sources {
            Sources::PatchOnly => 0,
            Sources::Both { old, new } => old.heap_bytes() + new.heap_bytes(),
        }
    }

    /// Drops both stored whole-file `Arc` source buffers without allocating, transitioning
    /// [`Self::backing`] to [`DiffBacking::PatchOnly`] while preserving all parsed/folded hunks,
    /// lines, paths, status, modes, similarity, and [`Self::binary`].
    ///
    /// Once stripped, [`Self::expandable`], in-place editing (`can_edit`), whole-text accessors,
    /// and [`Self::sole_side`] reflect [`DiffBacking::PatchOnly`] semantics: read
    /// [`Self::sole_side`] beforehand if you need empty-side detection on a
    /// [`FileStatus::Modified`] diff.
    pub fn strip_sources(&mut self) {
        self.sources = Sources::PatchOnly;
    }

    /// Consumes this diff and releases both stored whole-file `Arc` source buffers via
    /// [`Self::strip_sources`], returning a [`DiffBacking::PatchOnly`] diff.
    pub fn into_patch_only(mut self) -> Self {
        self.strip_sources();
        self
    }

    /// The only side the file has: `New` for an added file, `Old` for a deleted one, `None`
    /// when it has both. A source-backed [`FileStatus::Modified`] diff counts as added when its
    /// old text is empty and its new one isn't (and the other way round as deleted), unless it
    /// moved. Once sources are stripped via [`Self::strip_sources`] / [`Self::into_patch_only`],
    /// a `Modified` diff is [`DiffBacking::PatchOnly`] and returns `None`; read `sole_side`
    /// first if you need that distinction across stripping.
    pub fn sole_side(&self) -> Option<Side> {
        match self.status {
            FileStatus::Added => Some(Side::New),
            FileStatus::Deleted => Some(Side::Old),
            FileStatus::Modified => match &self.sources {
                Sources::Both { old, new } => match (old.text.is_empty(), new.text.is_empty()) {
                    (true, false) => Some(Side::New),
                    (false, true) => Some(Side::Old),
                    _ => None,
                },
                Sources::PatchOnly => None,
            },
            FileStatus::Renamed | FileStatus::Copied => None,
        }
    }

    /// The whole text of `side`, when the diff is [`DiffBacking::SourceBacked`]
    /// ([`FileDiff::from_texts`], [`FileDiff::between`], [`FileDiff::fold`]).
    pub fn text(&self, side: Side) -> Option<&str> {
        match (&self.sources, side) {
            (Sources::Both { old, .. }, Side::Old) => Some(old.text.as_str()),
            (Sources::Both { new, .. }, Side::New) => Some(new.text.as_str()),
            (Sources::PatchOnly, _) => None,
        }
    }

    /// Line `n` (1-based) of `side` from its stored whole text.
    ///
    /// Returns `None` when the diff is [`DiffBacking::PatchOnly`] or `n` is out of bounds.
    ///
    /// ```
    /// use rune_headless::diff::{DiffOptions, FileDiff, Side};
    ///
    /// let file = FileDiff::from_texts_with(
    ///     "a.txt",
    ///     "   keep\n",
    ///     "\tkeep\n",
    ///     DiffOptions::new().ignore_edge_whitespace(true),
    /// );
    /// assert_eq!(file.side_text_line(Side::Old, 1), Some("   keep"));
    /// assert_eq!(file.side_text_line(Side::New, 1), Some("\tkeep"));
    /// ```
    pub fn side_text_line(&self, side: Side, n: u32) -> Option<&str> {
        match (&self.sources, side) {
            (Sources::Both { old, .. }, Side::Old) => old.line(n),
            (Sources::Both { new, .. }, Side::New) => new.line(n),
            (Sources::PatchOnly, _) => None,
        }
    }

    /// The raw (unexpanded) text of line `at` (`1`-based), read from the stored whole texts
    /// when available ([`FileDiff::from_texts`], [`FileDiff::fold`]) or from [`Self::hunks`]
    /// for parsed patches ([`parse`](super::parse)).
    ///
    /// Returns `None` when the line is not present in this diff (or `at.line == 0`).
    ///
    /// ```
    /// use rune_headless::diff::{FileDiff, LineRef, Side, parse};
    ///
    /// let file = FileDiff::from_texts("a.txt", "old\n", "new\n");
    /// assert_eq!(file.line_text(LineRef::new(Side::Old, 1)), Some("old"));
    /// assert_eq!(file.line_text(LineRef::new(Side::New, 1)), Some("new"));
    ///
    /// let patch = "--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
    /// let parsed = parse(patch);
    /// assert_eq!(parsed[0].line_text(LineRef::new(Side::New, 1)), Some("new"));
    /// ```
    pub fn line_text(&self, at: LineRef) -> Option<&str> {
        if at.line == 0 {
            return None;
        }
        if let Some(line) = self.side_text_line(at.side, at.line) {
            return Some(line);
        }
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .find(|l| l.number(at.side) == Some(at.line))
            .map(|l| l.text.as_str())
    }

    /// Unchanged line `old` of the old side (falling back to `new` on the new side), when
    /// whole texts are stored.
    pub fn context_line(&self, old: u32, new: u32) -> Option<&str> {
        match &self.sources {
            Sources::Both { old: o, new: n } => o.line(old).or_else(|| n.line(new)),
            Sources::PatchOnly => None,
        }
    }

    /// Number of lines on the old side, when whole texts are stored.
    pub fn old_len(&self) -> Option<u32> {
        match &self.sources {
            Sources::Both { old, .. } => Some(old.len()),
            Sources::PatchOnly => None,
        }
    }

    /// Number of lines on the new side, when whole texts are stored.
    pub fn new_len(&self) -> Option<u32> {
        match &self.sources {
            Sources::Both { new, .. } => Some(new.len()),
            Sources::PatchOnly => None,
        }
    }

    /// Calls `f` with every code line this file can display (its hunk lines and, when
    /// source-backed, its stored old and new texts). Files with no hunks emit nothing unless
    /// `include_zero_hunk` is set (such as while editing in place).
    pub fn for_each_line<'a>(&'a self, include_zero_hunk: bool, mut f: impl FnMut(&'a str)) {
        if self.hunks.is_empty() && !include_zero_hunk {
            return;
        }
        for h in &self.hunks {
            for l in &h.lines {
                f(&l.text);
            }
        }
        if let Sources::Both { old, new } = &self.sources {
            for t in [old.as_ref(), new.as_ref()] {
                for n in 1..=t.len() {
                    if let Some(line) = t.line(n) {
                        f(line);
                    }
                }
            }
        }
    }

    /// The largest 1-based line number either side shows.
    pub fn last_line(&self) -> u32 {
        let hunks = self
            .hunks
            .iter()
            .map(|h| {
                let end = h
                    .end_u64(Side::Old)
                    .max(h.end_u64(Side::New))
                    .saturating_sub(1)
                    .min(u64::from(u32::MAX)) as u32;
                let lines = h
                    .lines
                    .iter()
                    .filter_map(|l| l.old.max(l.new))
                    .max()
                    .unwrap_or(0);
                end.max(lines)
            })
            .max()
            .unwrap_or(0);
        let texts = match &self.sources {
            Sources::Both { old, new } => old.len().max(new.len()),
            Sources::PatchOnly => 0,
        };
        hunks.max(texts)
    }
}
