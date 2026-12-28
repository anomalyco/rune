//! Accessibility sub-table (`EDIT_A11Y_HOOK`) and flatten text-preparation hook dispatchers
//! paired with `EDIT_HOOK`.

use std::borrow::Cow;
#[cfg(feature = "text-edit")]
use std::sync::OnceLock;

use super::edit;
use crate::el::{Flow, InputSpec, TextSpec, Tx};
use crate::runtime::AppDriver;
use crate::runtime::semantic::hooks::{Line, TextEditAct};
use crate::runtime::semantic::{SemanticHost, SemanticView};

/// Accessibility dispatch sub-table registered alongside `EDIT_HOOK` before the primary slot is
/// published.
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub struct EditA11yHooks {
    #[doc(hidden)]
    pub a11y_edit_set_value: fn(
        &mut SemanticHost<'_>,
        &mut dyn AppDriver,
        String,
        rune_core::zeroize::Zeroizing<String>,
        &mut Tx,
    ) -> bool,
    #[doc(hidden)]
    pub a11y_edit_replace: fn(
        &mut SemanticHost<'_>,
        &mut dyn AppDriver,
        String,
        rune_core::zeroize::Zeroizing<String>,
        &mut Tx,
    ) -> bool,
    #[doc(hidden)]
    pub a11y_edit_select:
        fn(&mut SemanticHost<'_>, &mut dyn AppDriver, String, usize, usize, &mut Tx) -> bool,
    #[doc(hidden)]
    pub a11y_edit_op:
        fn(&mut SemanticHost<'_>, &mut dyn AppDriver, String, TextEditAct, &mut Tx) -> bool,
    #[doc(hidden)]
    pub a11y_field_display_misspelled: fn(SemanticView<'_>, usize, &str) -> Vec<(usize, usize)>,
    #[doc(hidden)]
    pub a11y_field_display_misspelled_in_bands:
        fn(SemanticView<'_>, usize, &str, &[(usize, usize)]) -> Vec<(usize, usize)>,
    #[doc(hidden)]
    pub a11y_split_lines_for_spelling:
        fn(&str, Vec<Line>, &[(usize, usize)], usize) -> Vec<Line>,
    #[doc(hidden)]
    pub a11y_split_lines_for_spelling_with:
        fn(Option<&str>, Vec<Line>, &[(usize, usize)], usize, bool) -> Vec<Line>,
    #[doc(hidden)]
    pub a11y_field_select_bytes: fn(&InputSpec, usize, usize) -> (usize, usize),
    #[doc(hidden)]
    pub a11y_hash_input_node_print: fn(
        SemanticView<'_>,
        usize,
        &InputSpec,
        bool,
        bool,
        bool,
        &mut rune_core::fx::FxHasher,
        &mut u64,
    ),
    #[doc(hidden)]
    pub a11y_hash_input_text: fn(&InputSpec, &mut rune_core::fx::FxHasher),
    #[doc(hidden)]
    pub a11y_field_selection:
        fn(SemanticView<'_>, usize, &str, &[Line]) -> Option<crate::a11y::TextSelection>,
    #[doc(hidden)]
    pub a11y_field_display_selection: fn(&InputSpec, bool) -> Option<(usize, usize)>,
    #[doc(hidden)]
    pub a11y_input_drawn_text: for<'a> fn(&'a InputSpec) -> Cow<'a, str>,
    #[doc(hidden)]
    pub a11y_input_drawn_len: fn(Option<&TextSpec>, &InputSpec) -> Option<usize>,
    #[doc(hidden)]
    pub a11y_input_props: fn(SemanticView<'_>, usize, &InputSpec, &mut crate::a11y::Node),
    #[doc(hidden)]
    pub a11y_uses_long_field: fn(SemanticView<'_>, usize) -> bool,
    #[doc(hidden)]
    pub a11y_long_field_lines_box_print:
        fn(SemanticView<'_>, usize, &crate::a11y::tree::Walk) -> u64,
    #[doc(hidden)]
    pub a11y_long_field_build_lines_box: fn(
        SemanticView<'_>,
        usize,
        &crate::a11y::tree::Walk,
    ) -> Vec<(crate::a11y::NodeId, crate::a11y::Node)>,
    #[doc(hidden)]
    pub a11y_hash_input_line_cache:
        fn(SemanticView<'_>, usize, &InputSpec, &mut rune_core::fx::FxHasher),
    #[doc(hidden)]
    pub a11y_focused_input_hash: fn(SemanticView<'_>) -> u64,
    #[doc(hidden)]
    pub a11y_input_focus_hash: fn(SemanticView<'_>, &crate::runtime::types::Node) -> u64,
}

fn noop_input_drawn_text(_: &InputSpec) -> Cow<'_, str> {
    Cow::Borrowed("")
}

/// No-op defaults for [`EditA11yHooks`], used by lean `wasm32` builds that omit native
/// AccessKit-style text-field indexing while keeping browser-mirror `SetValue` actions active.
#[doc(hidden)]
pub const DEFAULT_EDIT_A11Y: EditA11yHooks = EditA11yHooks {
    a11y_edit_set_value: |_, _, _, _, _| false,
    a11y_edit_replace: |_, _, _, _, _| false,
    a11y_edit_select: |_, _, _, _, _, _| false,
    a11y_edit_op: |_, _, _, _, _| false,
    a11y_field_display_misspelled: |_, _, _| Vec::new(),
    a11y_field_display_misspelled_in_bands: |_, _, _, _| Vec::new(),
    a11y_split_lines_for_spelling: |_, lines, _, _| lines,
    a11y_split_lines_for_spelling_with: |_, lines, _, _, _| lines,
    a11y_field_select_bytes: |_, anchor, focus| (anchor, focus),
    a11y_hash_input_node_print: |_, _, _, _, _, _, _, _| {},
    a11y_hash_input_text: |_, _| {},
    a11y_field_selection: |_, _, _, _| None,
    a11y_field_display_selection: |_, _| None,
    a11y_input_drawn_text: noop_input_drawn_text,
    a11y_input_drawn_len: |_, _| None,
    a11y_input_props: |_, _, _, _| {},
    a11y_uses_long_field: |_, _| false,
    a11y_long_field_lines_box_print: |_, _, _| 0,
    a11y_long_field_build_lines_box: |_, _, _| Vec::new(),
    a11y_hash_input_line_cache: |_, _, _, _| {},
    a11y_focused_input_hash: |_| 0,
    a11y_input_focus_hash: |_, _| 0,
};

#[cfg(feature = "text-edit")]
static EDIT_A11Y_HOOK: OnceLock<EditA11yHooks> = OnceLock::new();
#[cfg(feature = "text-edit")]
static EDIT_A11Y_BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the text-field accessibility sub-table; the first registration wins.
#[inline]
#[doc(hidden)]
pub fn register_edit_a11y(hooks: EditA11yHooks) {
    #[cfg(feature = "text-edit")]
    {
        EDIT_A11Y_HOOK.set(hooks).ok();
    }
    #[cfg(not(feature = "text-edit"))]
    let _ = hooks;
}

/// Registers the lazy bootstrap populating `EDIT_A11Y_HOOK` when editing initializes; the first
/// registration wins.
#[inline]
#[doc(hidden)]
pub fn register_edit_a11y_bootstrap(boot: fn()) {
    #[cfg(feature = "text-edit")]
    {
        EDIT_A11Y_BOOTSTRAP.set(boot).ok();
    }
    #[cfg(not(feature = "text-edit"))]
    let _ = boot;
}

#[cfg(feature = "text-edit")]
#[cold]
#[inline(never)]
pub(super) fn ensure_edit_a11y() {
    if EDIT_A11Y_HOOK.get().is_some() {
        return;
    }
    if EDIT_A11Y_BOOTSTRAP.get().is_none() {
        crate::runtime::host_hooks::ensure_el_hooks();
        if EDIT_A11Y_HOOK.get().is_some() {
            return;
        }
    }
    if let Some(boot) = EDIT_A11Y_BOOTSTRAP.get() {
        boot();
    }
}

#[cfg(feature = "text-edit")]
#[cold]
#[inline(never)]
fn edit_a11y_cold() -> Option<&'static EditA11yHooks> {
    ensure_edit_a11y();
    EDIT_A11Y_HOOK.get()
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn edit_a11y() -> Option<&'static EditA11yHooks> {
    #[cfg(feature = "text-edit")]
    {
        // Guard strictly behind `edit()?` first so Thin LTO strips the companion lookup when no
        // editable widget is used; once active, retry a missing companion slot without poisoning
        // it and preserve `None` if still unset.
        edit()?;
        if let Some(h) = EDIT_A11Y_HOOK.get() {
            return Some(h);
        }
        edit_a11y_cold()
    }
    #[cfg(not(feature = "text-edit"))]
    {
        None
    }
}

/// Compact `TextEdit` flags needed by `flatten::text_prep` without referencing `rune-edit` methods.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct InputPrepFlags {
    #[doc(hidden)] pub is_masked: bool,
    #[doc(hidden)] pub is_hidden_multiline: bool,
    #[doc(hidden)] pub is_revealed: bool,
    #[doc(hidden)] pub forced_dir: Option<Flow>,
}

#[doc(hidden)] pub fn input_prep_flags_impl(inp: &InputSpec) -> InputPrepFlags {
    InputPrepFlags {
        is_masked: inp.edit.is_masked(),
        is_hidden_multiline: inp.edit.is_hidden_multiline(),
        is_revealed: inp.edit.is_revealed(),
        forced_dir: inp.edit.forced_dir(),
    }
}

#[doc(hidden)] pub fn prepare_secure_input_text_impl(t: &mut TextSpec, inp: &InputSpec) {
    crate::text::ParagraphLayout::evict_model_edit_hints(inp.edit.model_id());
    if t.is_input_plain_content() {
        t.replace_content(inp.edit.display().0.into());
    } else {
        t.content.materialize_owned();
    }
}

#[doc(hidden)] pub fn placeholder_measure_key_impl(inp: &InputSpec, spec: &TextSpec, scale: f32) -> u64 {
    crate::runtime::commit::text_layout::placeholder_measure_key(Some(inp), spec, scale)
}

#[inline]
#[doc(hidden)] pub fn input_prep_flags(inp: &InputSpec) -> InputPrepFlags {
    let Some(h) = edit() else {
        return InputPrepFlags::default();
    };
    (h.input_prep_flags)(inp)
}

#[inline]
#[doc(hidden)] pub fn prepare_secure_input_text(t: &mut TextSpec, inp: &InputSpec) {
    if let Some(h) = edit() {
        (h.prepare_secure_input_text)(t, inp);
    }
}

#[inline]
#[doc(hidden)] pub fn placeholder_measure_key(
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
#[doc(hidden)] pub fn a11y_field_select_bytes(
    input: &InputSpec,
    anchor: usize,
    focus: usize,
) -> Option<(usize, usize)> {
    let h = edit_a11y()?;
    Some((h.a11y_field_select_bytes)(input, anchor, focus))
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn a11y_hash_input_node_print(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    secure: bool,
    long_field: bool,
    has_long_key: bool,
    h: &mut rune_core::fx::FxHasher,
    text_content_hash: &mut u64,
) {
    if let Some(hooks) = edit_a11y() {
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
#[doc(hidden)] pub fn a11y_hash_input_text(input: &InputSpec, h: &mut rune_core::fx::FxHasher) {
    if let Some(hooks) = edit_a11y() {
        (hooks.a11y_hash_input_text)(input, h);
    }
}

#[inline]
#[doc(hidden)] pub fn a11y_field_selection(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
    lines: &[Line],
) -> Option<crate::a11y::TextSelection> {
    let h = edit_a11y()?;
    (h.a11y_field_selection)(view, i, content, lines)
}

#[inline]
#[doc(hidden)] pub fn a11y_field_display_selection(
    input: &InputSpec,
    check_secure: bool,
) -> Option<(usize, usize)> {
    let h = edit_a11y()?;
    (h.a11y_field_display_selection)(input, check_secure)
}

#[inline]
#[doc(hidden)] pub fn a11y_input_drawn_text<'a>(input: &'a InputSpec) -> Option<Cow<'a, str>> {
    let h = edit_a11y()?;
    Some((h.a11y_input_drawn_text)(input))
}

#[inline]
#[doc(hidden)] pub fn a11y_input_drawn_len(spec: Option<&TextSpec>, input: &InputSpec) -> Option<usize> {
    let h = edit_a11y()?;
    (h.a11y_input_drawn_len)(spec, input)
}

#[inline]
#[doc(hidden)] pub fn a11y_input_props(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    node: &mut crate::a11y::Node,
) {
    if let Some(h) = edit_a11y() {
        (h.a11y_input_props)(view, i, input, node);
    }
}

#[inline]
#[doc(hidden)] pub fn a11y_uses_long_field(view: SemanticView<'_>, i: usize) -> bool {
    let Some(h) = edit_a11y() else {
        return false;
    };
    (h.a11y_uses_long_field)(view, i)
}

#[inline]
#[doc(hidden)] pub fn a11y_long_field_lines_box_print(
    view: SemanticView<'_>,
    i: usize,
    w: &crate::a11y::tree::Walk,
) -> u64 {
    let Some(h) = edit_a11y() else {
        return 0;
    };
    (h.a11y_long_field_lines_box_print)(view, i, w)
}

#[inline]
#[doc(hidden)] pub fn a11y_long_field_build_lines_box(
    view: SemanticView<'_>,
    i: usize,
    w: &crate::a11y::tree::Walk,
) -> Vec<(crate::a11y::NodeId, crate::a11y::Node)> {
    let Some(h) = edit_a11y() else {
        return Vec::new();
    };
    (h.a11y_long_field_build_lines_box)(view, i, w)
}

#[inline]
#[doc(hidden)] pub fn a11y_hash_input_line_cache(
    view: SemanticView<'_>,
    i: usize,
    input: &InputSpec,
    h: &mut rune_core::fx::FxHasher,
) {
    if let Some(hooks) = edit_a11y() {
        (hooks.a11y_hash_input_line_cache)(view, i, input, h);
    }
}

#[inline]
#[doc(hidden)] pub fn a11y_focused_input_hash(view: SemanticView<'_>) -> u64 {
    let Some(h) = edit_a11y() else {
        return 0;
    };
    (h.a11y_focused_input_hash)(view)
}

#[inline]
#[doc(hidden)] pub fn a11y_input_focus_hash(
    view: SemanticView<'_>,
    n: &crate::runtime::types::Node,
) -> u64 {
    let Some(h) = edit_a11y() else {
        return 0;
    };
    (h.a11y_input_focus_hash)(view, n)
}
