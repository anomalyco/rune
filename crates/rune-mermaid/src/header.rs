//! Fast Mermaid diagram header sniffing (blank lines, comments, `%%{...}%%` directives, and
//! `--- ... ---` front matter) shared between the native parser, the thin browser `wasm32` host,
//! and the `mermaid.wasm` guest.

use crate::error::SourceLine;

/// Every diagram type this crate parses, by its header's first word.
pub(crate) const KINDS: &[&str] = &[
    "graph",
    "flowchart",
    "sequenceDiagram",
    "stateDiagram",
    "stateDiagram-v2",
    "classDiagram",
    "erDiagram",
    "gantt",
    "pie",
    "mindmap",
    "timeline",
    "journey",
    "gitGraph",
    "gitGraph:",
    "quadrantChart",
    "xychart-beta",
    "xychart",
    "sankey-beta",
    "sankey",
    "block-beta",
    "block",
    "requirementDiagram",
    "C4Context",
    "C4Container",
    "C4Component",
    "C4Dynamic",
    "C4Deployment",
];

/// Fast classification of a Mermaid source's leading header line without running any diagram
/// parser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderKind<'a> {
    /// Only whitespace, comments, directives, or front matter.
    Empty,
    /// Leading header names a diagram type supported by this crate.
    Supported(&'a str),
    /// Leading header names an unrecognized diagram type.
    Unsupported(&'a str),
}

/// Yields non-empty, non-comment lines with their original 1-based line numbers and leading
/// indentation, stripping `%%{...}%%` directives (including multi-line directives).
pub(crate) fn strip_directives_and_comments(src: &str) -> impl Iterator<Item = SourceLine<'_>> {
    let mut in_directive = false;
    src.lines().enumerate().filter_map(move |(idx, raw)| {
        let line = raw.trim();
        let (indent, text) = if in_directive || line.starts_with("%%{") {
            let Some((_, rest)) = line.split_once("}%%") else {
                in_directive = true;
                return None;
            };
            in_directive = false;
            (0, rest.trim())
        } else {
            // Mindmaps nest by indentation.
            (raw.len() - raw.trim_start().len(), line)
        };
        (!text.is_empty() && !text.starts_with("%%")).then_some(SourceLine {
            line: idx + 1,
            indent,
            text,
        })
    })
}

/// Classifies `src`'s leading diagram header after skipping comments, directives, and front
/// matter.
pub(crate) fn classify_header(src: &str) -> HeaderKind<'_> {
    let mut lines = strip_directives_and_comments(src).peekable();
    if lines.peek().map(|l| l.text) == Some("---") {
        lines.next();
        for l in lines.by_ref() {
            if l.text == "---" {
                break;
            }
        }
    }
    let Some(header) = lines.next() else {
        return HeaderKind::Empty;
    };
    let kind = header
        .text
        .split_once(|c: char| c.is_whitespace() || c == ';')
        .map_or(header.text, |h| h.0);
    if KINDS.contains(&kind) {
        HeaderKind::Supported(kind)
    } else {
        HeaderKind::Unsupported(kind)
    }
}

/// Whether `src`, the complete lines of a diagram still arriving, may draw once more arrive: it
/// has no header yet (only blank lines, comments or front matter), or its header names a type
/// this crate draws.
pub fn may_draw(src: &str) -> bool {
    !matches!(classify_header(src), HeaderKind::Unsupported(_))
}
