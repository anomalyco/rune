//! Accessibility and flatten text-preparation hook dispatchers backed by `EDIT_HOOK`.

use std::borrow::Cow;

use super::edit;
use crate::a11y::text::runs::Line;
use crate::el::{Flow, InputSpec, TextSpec};
use crate::runtime::semantic::SemanticView;

/// Compact `TextEdit` flags needed by `flatten::text_prep` without referencing `rune-edit` methods.
#[derive(Clone, Copy, Default)]
pub(in crate::runtime) struct InputPrepFlags {
    pub(in crate::runtime) is_masked: bool,
    pub(in crate::runtime) is_hidden_multiline: bool,
    pub(in crate::runtime) is_revealed: bool,
    pub(in crate::runtime) forced_dir: Option<Flow>,
}

pub(super) fn input_prep_flags_impl(inp: &InputSpec) -> InputPrepFlags {
    InputPrepFlags {
        is_masked: inp.edit.is_masked(),
        is_hidden_multiline: inp.edit.is_hidden_multiline(),
        is_revealed: inp.edit.is_revealed(),
        forced_dir: inp.edit.forced_dir(),
    }
}

pub(super) fn prepare_secure_input_text_impl(t: &mut TextSpec, inp: &InputSpec) {
    crate::text::ParagraphLayout::evict_model_edit_hints(inp.edit.model_id());
    if t.is_input_plain_content() {
        t.replace_content(inp.edit.display().0.into());
    } else {
        t.content.materialize_owned();
    }
}

pub(super) fn placeholder_measure_key_impl(inp: &InputSpec, spec: &TextSpec, scale: f32) -> u64 {
    crate::runtime::commit::text_layout::placeholder_measure_key(Some(inp), spec, scale)
}

#[inline]
pub(in crate::runtime) fn input_prep_flags(inp: &InputSpec) -> InputPrepFlags {
    let Some(h) = edit() else {
        return InputPrepFlags::default();
    };
    (h.input_prep_flags)(inp)
}

#[inline]
pub(in crate::runtime) fn prepare_secure_input_text(t: &mut TextSpec, inp: &InputSpec) {
    if let Some(h) = edit() {
        (h.prepare_secure_input_text)(t, inp);
    }
}

#[inline]
pub(in crate::runtime) fn placeholder_measure_key(
    inp: &InputSpec,
    spec: &TextSpec,
    scale: f32,
) -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.placeholder_measure_key)(inp, spec, scale)
}

#[inline]
pub(crate) fn a11y_field_select_bytes(
    input: &InputSpec,
    anchor: usize,
    focus: usize,
) -> Option<(usize, usize)> {
    let h = edit()?;
    Some((h.a11y_field_select_bytes)(input, anchor, focus))
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn a11y_hash_input_node_print(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    secure: bool,
    long_field: bool,
    has_long_key: bool,
    h: &mut rune_core::fx::FxHasher,
    text_content_hash: &mut u64,
) {
    if let Some(hooks) = edit() {
        (hooks.a11y_hash_input_node_print)(
            view,
            i,
            input,
            secure,
            long_field,
            has_long_key,
            h,
            text_content_hash,
        );
    }
}

#[inline]
pub(crate) fn a11y_hash_input_text(input: &InputSpec, h: &mut rune_core::fx::FxHasher) {
    if let Some(hooks) = edit() {
        (hooks.a11y_hash_input_text)(input, h);
    }
}

#[inline]
pub(crate) fn a11y_field_selection(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
    lines: &[Line],
) -> Option<crate::a11y::TextSelection> {
    let h = edit()?;
    (h.a11y_field_selection)(view, i, content, lines)
}

#[inline]
pub(crate) fn a11y_field_display_selection(
    input: &InputSpec,
    check_secure: bool,
) -> Option<(usize, usize)> {
    let h = edit()?;
    (h.a11y_field_display_selection)(input, check_secure)
}

#[inline]
pub(crate) fn a11y_input_drawn_text<'a>(input: &'a InputSpec) -> Option<Cow<'a, str>> {
    let h = edit()?;
    Some((h.a11y_input_drawn_text)(input))
}

#[inline]
pub(crate) fn a11y_input_drawn_len(spec: Option<&TextSpec>, input: &InputSpec) -> Option<usize> {
    let h = edit()?;
    (h.a11y_input_drawn_len)(spec, input)
}

#[inline]
pub(crate) fn a11y_input_props(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    node: &mut crate::a11y::Node,
) {
    if let Some(h) = edit() {
        (h.a11y_input_props)(view, i, input, node);
    }
}

#[inline]
pub(crate) fn a11y_uses_long_field(view: SemanticView<'_>, i: usize) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.a11y_uses_long_field)(view, i)
}

#[inline]
pub(crate) fn a11y_long_field_lines_box_print(
    view: SemanticView<'_>,
    i: usize,
    w: &crate::a11y::tree::Walk,
) -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.a11y_long_field_lines_box_print)(view, i, w)
}

#[inline]
pub(crate) fn a11y_long_field_build_lines_box(
    view: SemanticView<'_>,
    i: usize,
    w: &crate::a11y::tree::Walk,
) -> Vec<(crate::a11y::NodeId, crate::a11y::Node)> {
    let Some(h) = edit() else {
        return Vec::new();
    };
    (h.a11y_long_field_build_lines_box)(view, i, w)
}

#[inline]
pub(crate) fn a11y_hash_input_line_cache(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    h: &mut rune_core::fx::FxHasher,
) {
    if let Some(hooks) = edit() {
        (hooks.a11y_hash_input_line_cache)(view, i, input, h);
    }
}

#[inline]
pub(crate) fn a11y_focused_input_hash(view: SemanticView<'_>) -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.a11y_focused_input_hash)(view)
}

#[inline]
pub(crate) fn a11y_input_focus_hash(
    view: SemanticView<'_>,
    n: &crate::runtime::types::Node,
) -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.a11y_input_focus_hash)(view, n)
}
