//! Accessible gutter fold disclosure buttons ([`FoldLabel`], [`FOLD_LANE_WIDTH`]) shared by
//! [`CodeView`](crate::code_editor::CodeView), [`CodeEditor`](crate::code_editor::CodeEditor),
//! and [`LineNumberGutter`](crate::code_editor::LineNumberGutter).

use std::rc::Rc;

use rune::{Cursor, El, MotionIntent, Spring, StateAccess, TextStyle, Tx, TxHandler, el, icon};

use crate::Kit;

/// Width in points reserved on the right edge of the line-number gutter for fold disclosure
/// controls whenever at least one valid [`FoldRange`](super::FoldRange) is supplied without an
/// explicit `gutter_width` override.
///
/// Chunked virtualized views that share one explicit `gutter_width` across chunks can add this
/// constant to [`gutter_width_for_lines`](crate::code_editor::gutter_width_for_lines) or
/// [`gutter_width_for_digits`](crate::code_editor::gutter_width_for_digits).
pub const FOLD_LANE_WIDTH: f32 = 16.0;

/// Type-erased callback invoked with the 0-based source `start_line` of a toggled fold header.
pub(in crate::code_editor) type FoldToggleFn = Rc<dyn Fn(StateAccess<'_>, usize, &mut Tx)>;

/// Accessible label requested for a gutter fold disclosure button in
/// [`CodeEditor`](crate::code_editor::CodeEditor),
/// [`CodeView`](crate::code_editor::CodeView), or
/// [`LineNumberGutter`](crate::code_editor::LineNumberGutter).
///
/// Pass a closure to `fold_labels` to localize or customize fold button names per line. Returning
/// `None` (or an empty or whitespace-only string) falls back to [`rune::Label::ExpandFold`] /
/// [`rune::Label::CollapseFold`] and then English (`"Expand fold at line {line}"` /
/// `"Collapse fold at line {line}"`) so buttons never lose their accessible name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FoldLabel {
    /// Collapsed fold header at 1-based `line` (activating expands it).
    Expand(usize),
    /// Expanded fold header at 1-based `line` (activating collapses it).
    Collapse(usize),
}

/// Type-erased callback formatting accessible labels for gutter fold disclosure buttons.
pub(in crate::code_editor) type FoldLabelsFn = Rc<dyn Fn(FoldLabel) -> Option<String>>;

/// Resolves a gutter fold disclosure button's accessible label through `namer`, falling back to
/// `rune::labels` and then English when absent or blank.
fn resolve_fold_label(namer: Option<&FoldLabelsFn>, label: FoldLabel) -> String {
    if let Some(s) = namer.and_then(|f| f(label)).filter(|s| !s.trim().is_empty()) {
        return s;
    }
    let global = match label {
        FoldLabel::Expand(line) => rune::Label::ExpandFold(line),
        FoldLabel::Collapse(line) => rune::Label::CollapseFold(line),
    };
    let s = rune::labels::label(global);
    if !s.trim().is_empty() {
        return s;
    }
    match label {
        FoldLabel::Expand(line) => format!("Expand fold at line {line}"),
        FoldLabel::Collapse(line) => format!("Collapse fold at line {line}"),
    }
}

/// One visible fold header positioned in the line-number gutter.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::code_editor) struct FoldMarker {
    pub(in crate::code_editor) start_line: usize,
    pub(in crate::code_editor) line_number: usize,
    pub(in crate::code_editor) collapsed: bool,
    pub(in crate::code_editor) y: f32,
    pub(in crate::code_editor) height: f32,
}

/// Builds accessible pinned fold disclosure controls aligned to each visible fold header's
/// settled visual row `y` coordinate.
#[allow(clippy::too_many_arguments)]
pub(in crate::code_editor) fn build_fold_controls(
    k: &Kit,
    markers: &[FoldMarker],
    style: TextStyle,
    pad_y: f32,
    on_toggle: Option<&FoldToggleFn>,
    fold_labels: Option<&FoldLabelsFn>,
    block_pointer: bool,
    disabled: bool,
) -> Vec<El> {
    let glyph_size = (style.size * 0.65).clamp(8.0, 12.0);
    let interactive = !disabled && on_toggle.is_some();
    let mut out = Vec::with_capacity(markers.len());
    for &m in markers {
        let (glyph, tint, label_req) = if m.collapsed {
            (k.glyph.triangle_right, k.c.text_base, FoldLabel::Expand(m.line_number))
        } else {
            (k.glyph.triangle_down, k.c.icon_weaker, FoldLabel::Collapse(m.line_number))
        };
        let mut btn = el()
            .key(format!("fold-{}", m.start_line))
            .role("button")
            .label(resolve_fold_label(fold_labels, label_req))
            .expanded(!m.collapsed)
            .focusable(interactive)
            .disabled(disabled)
            .pin(None, Some(pad_y + m.y), Some(4.0), None)
            .size(FOLD_LANE_WIDTH, m.height)
            .center()
            .radius(k.radius_xs().min(2.0))
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP)
            .transition(rune::Transition::none())
            .child(icon(glyph, glyph_size).color(tint).a11y_hidden());
        if !disabled && let Some(cb) = on_toggle {
            let cb = cb.clone();
            let start_line = m.start_line;
            btn = k
                .focus_ring(btn, 2.0, -2.0)
                .press_on_return()
                .cursor(Cursor::Pointer)
                .hover_fill(k.c.hover)
                .on_press(TxHandler::from_erased(move |s, tx| {
                    // Step fold layout atomically with `MotionIntent::STEP`; `cb` can opt in via `tx.animated()`.
                    tx.instant();
                    cb(s, start_line, tx);
                }));
        } else if !disabled && block_pointer {
            btn = btn.hit().preserve_focus_on_press(true).cursor(Cursor::Default);
        }
        out.push(btn);
    }
    out
}

/// Wraps a typed fold toggle handler into a type-erased [`FoldToggleFn`].
pub(in crate::code_editor) fn erase_fold_toggle<S: 'static>(
    f: impl Fn(&mut S, usize, &mut Tx) + 'static,
) -> FoldToggleFn {
    Rc::new(move |s: StateAccess<'_>, line, tx| {
        if let Some(state) = s.cast::<S>() {
            f(state, line, tx);
        }
    })
}
