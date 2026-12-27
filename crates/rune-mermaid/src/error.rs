//! Error reporting for Mermaid diagrams that produce no drawable scene.

use std::cell::RefCell;
use std::fmt;

/// Why a Mermaid diagram source could not be parsed or laid out.
///
/// `rune-mermaid` is intentionally lenient: a diagram that draws at least one valid item still
/// succeeds even if individual unrecognized statements were skipped. A `MermaidError` is returned
/// only when nothing could be rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MermaidError {
    /// The source contained no diagram content (only whitespace, comments, directives, or front
    /// matter).
    Empty,
    /// The diagram header names an unsupported or misspelled diagram type (for example `kanban`).
    UnsupportedDiagram {
        /// The unrecognized leading header keyword.
        header: String,
    },
    /// The diagram exceeded a configured item, participant, member, or attribute limit.
    ItemLimitExceeded {
        /// The recognized diagram header (for example `"flowchart"` or `"sequenceDiagram"`).
        diagram: String,
        /// The bound that was exceeded.
        limit: usize,
        /// Which bounded resource hit the limit (`"items"`, `"participants"`, `"members"`, or
        /// `"attributes"`).
        kind: &'static str,
    },
    /// Nested blocks (subgraphs, composite states, sequence frames, block groups, C4 boundaries,
    /// or mindmap indentation) exceeded the maximum nesting depth.
    DepthLimitExceeded {
        /// The recognized diagram header.
        diagram: String,
        /// The maximum supported nesting depth.
        limit: usize,
    },
    /// Layered graph layout exceeded its edge-routing complexity limit (too many long-span
    /// crossing edges).
    LayoutLimitExceeded {
        /// The recognized diagram header.
        diagram: String,
    },
    /// The diagram header was recognized, but no valid drawable items were parsed.
    NoItems {
        /// The recognized diagram header.
        diagram: String,
        /// 1-based line number of the first unrecognized statement in the source, if any.
        line: Option<usize>,
        /// The first unrecognized statement encountered, if any.
        statement: Option<String>,
    },
    /// An unexpected internal panic occurred while laying out the diagram.
    InternalError,
    /// On browser `wasm32`, the lazily-fetched `mermaid.wasm` engine is still loading or could
    /// not be loaded. Wait for [`crate::set_web_waker`] / [`crate::web_ready_generation`] and
    /// retry.
    ModuleUnavailable,
}

impl MermaidError {
    /// Whether a fence still arriving may keep the drawing it last painted instead of showing
    /// its source: the lines read as a diagram of a known kind but drew nothing yet, or passed a
    /// size or nesting bound the fence can still grow out of. A source freshly replaced is never
    /// held: the caller drops the drawing when the fence's text no longer extends it.
    ///
    /// An unknown header, an empty source, an internal panic or a browser module still loading is
    /// not recoverable: those say something about the fence itself, not about one line of it.
    #[cfg_attr(not(feature = "ui"), allow(dead_code))]
    pub(crate) fn recoverable(&self) -> bool {
        matches!(
            self,
            Self::NoItems { .. }
                | Self::ItemLimitExceeded { .. }
                | Self::DepthLimitExceeded { .. }
                | Self::LayoutLimitExceeded { .. }
        )
    }
}

impl fmt::Display for MermaidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "diagram source is empty"),
            Self::UnsupportedDiagram { header } => {
                write!(f, "unsupported diagram type `{header}`")
            }
            Self::ItemLimitExceeded {
                diagram,
                limit,
                kind,
            } => {
                write!(f, "{diagram} diagram exceeds maximum of {limit} {kind}")
            }
            Self::DepthLimitExceeded { diagram, limit } => {
                write!(
                    f,
                    "{diagram} diagram exceeds maximum nesting depth of {limit}"
                )
            }
            Self::LayoutLimitExceeded { diagram } => {
                write!(f, "{diagram} diagram exceeds layout complexity limit")
            }
            Self::NoItems {
                diagram,
                line: Some(line),
                statement: Some(stmt),
            } => {
                write!(
                    f,
                    "{diagram} diagram has no valid items (first unrecognized statement at line {line}: `{stmt}`)"
                )
            }
            Self::NoItems {
                diagram,
                line: None,
                statement: Some(stmt),
            } => {
                write!(
                    f,
                    "{diagram} diagram has no valid items (first unrecognized statement: `{stmt}`)"
                )
            }
            Self::NoItems { diagram, .. } => {
                write!(f, "{diagram} diagram has no valid items")
            }
            Self::InternalError => write!(f, "internal layout error"),
            Self::ModuleUnavailable => write!(f, "mermaid wasm module is not ready"),
        }
    }
}

impl std::error::Error for MermaidError {}

/// A cleaned line of diagram source together with its original 1-based line number and leading
/// indentation.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
#[derive(Clone, Copy, Debug)]
pub(crate) struct SourceLine<'a> {
    pub line: usize,
    pub indent: usize,
    pub text: &'a str,
}

/// Internal failure returned by an individual diagram parser before attaching the header keyword.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ParseFail {
    ItemLimit {
        limit: usize,
        kind: &'static str,
    },
    DepthLimit(usize),
    NoItems {
        first_unrecognized: Option<(usize, String)>,
    },
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
impl ParseFail {
    #[cold]
    #[inline(never)]
    pub(crate) fn into_error(self, diagram: &str) -> MermaidError {
        let diagram = diagram.to_owned();
        match self {
            Self::ItemLimit { limit, kind } => MermaidError::ItemLimitExceeded {
                diagram,
                limit,
                kind,
            },
            Self::DepthLimit(limit) => MermaidError::DepthLimitExceeded { diagram, limit },
            Self::NoItems { first_unrecognized } => {
                let (line, statement) = match first_unrecognized {
                    Some((l, s)) => (Some(l), Some(s)),
                    None => (None, None),
                };
                MermaidError::NoItems {
                    diagram,
                    line,
                    statement,
                }
            }
        }
    }
}

/// A statement that a lenient Mermaid parser could not read and left out of a drawn diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedStatement {
    /// 1-based line number of the statement in the original diagram source.
    pub line: usize,
    /// The trimmed statement text.
    pub statement: String,
}

crate::tls::thread_local! {
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    static SKIPPED_COLLECTOR: RefCell<Option<Vec<SkippedStatement>>> = const { RefCell::new(None) };
}

/// Runs `f` while collecting every unrecognized statement recorded via [`Skipped::record`] on the
/// current thread, in source order. Restores any enclosing collector on return or unwind.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) fn collect_skipped<T>(f: impl FnOnce() -> T) -> (T, Vec<SkippedStatement>) {
    struct Guard {
        prev: Option<Vec<SkippedStatement>>,
        active: bool,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            if self.active {
                let prev = self.prev.take();
                SKIPPED_COLLECTOR.with(|slot| {
                    *slot.borrow_mut() = prev;
                });
            }
        }
    }
    let prev = SKIPPED_COLLECTOR.with(|slot| slot.borrow_mut().replace(Vec::new()));
    let mut guard = Guard { prev, active: true };
    let out = f();
    guard.active = false;
    let prev = guard.prev.take();
    let collected = SKIPPED_COLLECTOR
        .with(|slot| std::mem::replace(&mut *slot.borrow_mut(), prev))
        .unwrap_or_default();
    (out, collected)
}

/// Records the first unrecognized statement encountered while leniently parsing a diagram, and
/// appends every unrecognized statement when [`collect_skipped`] is active.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
#[derive(Clone, Debug, Default)]
pub(crate) struct Skipped {
    first: Option<(usize, String)>,
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
impl Skipped {
    pub(crate) fn record(&mut self, line: usize, stmt: &str) {
        let trimmed = stmt.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.first.is_none() {
            self.first = Some((line, truncate_stmt(trimmed, 80)));
        }
        SKIPPED_COLLECTOR.with(|slot| {
            if let Some(list) = slot.borrow_mut().as_mut() {
                list.push(SkippedStatement {
                    line,
                    statement: trimmed.to_owned(),
                });
            }
        });
    }

    pub(crate) fn into_no_items(self) -> ParseFail {
        ParseFail::NoItems {
            first_unrecognized: self.first,
        }
    }
}

/// `s` cut to `max_chars` chars with an ellipsis: the cut is found in place and copied once,
/// never collected char by char into a prefix that is then copied again.
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
fn truncate_stmt(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((cut, _)) => {
            let mut out = String::with_capacity(cut + '…'.len_utf8());
            out.push_str(&s[..cut]);
            out.push('…');
            out
        }
        None => s.to_owned(),
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "error_tests.rs"]
mod tests;
