//! Rendering helper for collapsible HTML `<details>` / `<summary>` Markdown blocks.

use crate::markdown::frames::DetailsWire;
use crate::markdown::parser::DetailsMeta;
use crate::markdown::{MarkdownStyle, bidi};
use rune::{El, col, row};

pub(super) fn build_details(
    s: &MarkdownStyle,
    wire: Option<&DetailsWire>,
    meta: &DetailsMeta,
    is_open: bool,
    body: Option<El>,
    dir: Option<rune::Direction>,
    word_break: rune::WordBreak,
) -> El {
    let label = if meta.summary.is_empty() { "Details" } else { meta.summary.as_str() };
    let mark = if is_open { "▾" } else { "▸" };
    let title_style = rune::TextStyle { weight: s.strong_weight, ..s.body };
    let summary = row()
        .key("details-summary")
        .w_full()
        .gap(6.0)
        .center_y()
        .child(rune::text(mark).key("details-mark").font(s.body).color(s.muted).a11y_hidden())
        .child(rune::text(label).key("details-title").font(title_style).color(s.text).wrap().word_break(word_break).shrink().a11y_hidden());
    let summary = match wire {
        Some(w) => (w.toggle)(
            summary
                .role("button")
                .label(label)
                .expanded(is_open)
                .focusable(true)
                .cursor(rune::Cursor::Pointer),
            meta.index,
            !is_open,
        ),
        None => summary.role("heading").label(label).focusable(false),
    };
    let mut root = col().role("group").label(label).w_full().gap(4.0).child(summary);
    if let Some(drawn) = body {
        root = root.child(drawn.key("details-body"));
    }
    bidi::directed(root, dir)
}