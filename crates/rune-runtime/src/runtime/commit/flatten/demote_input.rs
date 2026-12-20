//! Demotes eligible read-only [`El::selectable`](crate::El::selectable) [`text_input`](crate::text_input)
//! elements to ordinary selectable [`TextSpec`] leaves during flatten and offscreen virtual row
//! walks so they participate natively in [`El::selection_group`](crate::El::selection_group)
//! selection, caret browsing, and plain/HTML copy without retaining closures at rest.

use crate::cold::Cold;
use crate::el::{A11yMore, InputSpec, RichCopySpec, RoleTag, TextFlags, TextSpec, TextStr};
use crate::runtime::types::NodeCold;

/// Whether a [`text_input`](crate::text_input) qualifies for demotion into a read-only selectable
/// text leaf. Secure fields (direct or inherited), redacted text, curved text paths, and
/// custom-geometry inputs are never demoted.
#[inline]
#[doc(hidden)] pub fn should_demote_input(
    inp: &InputSpec,
    t: &TextSpec,
    in_secure: bool,
) -> bool {
    inp.read_only
        && inp.selectable
        && !in_secure
        && !inp.secure
        && !inp.edit.is_secure()
        && !t.redacted
        && !t.has_text_path()
        && inp.geometry.is_none()
}

/// Pre-evaluates [`InputSpec::pill_copy_text`] over `inp.edit.pills()` into plain owned strings so
/// demoted [`TextSpec`] nodes retain zero closures at rest.
fn build_rich_copy_spec(inp: &InputSpec) -> RichCopySpec {
    let mut pill_replacements = Vec::new();
    if let Some(pill_copy_text) = &inp.pill_copy_text {
        for (range, id) in inp.edit.pills() {
            if let Some(replacement) = pill_copy_text(id) {
                pill_replacements.push((range.start, range.end, replacement));
            }
        }
    }
    RichCopySpec {
        edit: (*inp.edit).clone(),
        pill_replacements,
        isolate_marks: Vec::new(),
    }
}

/// Applies read-only selectable text demotion to `t` using `inp`.
///
/// Materializes `INPUT_PLAIN_CONTENT` from `inp.edit.text` (never copying `inp.placeholder`),
/// enables `t.selectable` and `SELECTABLE_CURSOR` when no explicit cursor is set, and attaches
/// `t.cold.copy_edit` whenever the field carries rich marks/blocks, display transforms, or custom
/// pill copy text.
#[doc(hidden)] pub fn demote_text_spec(inp: &InputSpec, t: &mut TextSpec, no_cursor: bool) {
    if t.is_input_plain_content() {
        t.replace_content(TextStr::from(inp.edit.text.as_str()));
    }
    t.selectable = true;
    if !inp.drag_selection {
        t.cold.no_drag_selection = true;
    } else if let Some(cold) = t.cold.get_mut_if_some() {
        cold.no_drag_selection = false;
    }
    if no_cursor {
        t.flags.set(TextFlags::SELECTABLE_CURSOR, true);
    }
    if !inp.edit.is_plain() || inp.edit.has_display_transforms() || inp.pill_copy_text.is_some() {
        t.cold.copy_edit = Some(Box::new(build_rich_copy_spec(inp)));
    }
}

/// Demotes an eligible read-only selectable input during `flatten_node`, recycling `Box<InputSpec>`
/// back into the input pool and clearing `input` to `None`. Returns `true` when demoted.
#[inline]
#[doc(hidden)] pub fn try_demote(
    input: &mut Option<Box<InputSpec>>,
    text: &mut Option<crate::cold::SharedBox<TextSpec>>,
    no_cursor: bool,
    in_secure: bool,
) -> bool {
    let (Some(inp_ref), Some(t_ref)) = (input.as_deref(), text.as_deref()) else {
        return false;
    };
    if !should_demote_input(inp_ref, t_ref, in_secure) {
        return false;
    }
    let Some(t) = text.as_deref_mut() else {
        return false;
    };
    let Some(inp_box) = input.take() else {
        return false;
    };
    demote_text_spec(&inp_box, t, no_cursor);
    let model_id = inp_box.edit.model_id();
    InputSpec::recycle_box(model_id, inp_box);
    true
}

/// Resets the default `RoleTag::TEXTBOX` to `RoleTag::TEXT` when a field was demoted, preserving
/// any explicit non-textbox author role. Returns `(role_tag, clear_a11y_read_only)`.
#[inline]
#[doc(hidden)] pub fn demoted_role(role: RoleTag, demoted: bool) -> (RoleTag, bool) {
    if demoted && role == RoleTag::TEXTBOX {
        (RoleTag::TEXT, true)
    } else {
        (role, false)
    }
}

/// Clears `a11y.more.read_only` on a demoted node's freshly packed [`NodeCold`] when its default
/// textbox role was reset to `RoleTag::TEXT`.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn clear_cold_read_only(cold: &mut Cold<NodeCold>) {
    if cold
        .get()
        .is_some_and(|nc| nc.a11y.more.as_deref().is_some_and(A11yMore::read_only))
        && let Some(nc) = cold.get_mut_if_some()
        && let Some(more) = nc.a11y.more.as_deref_mut()
    {
        more.set_read_only(false);
        if *more == A11yMore::default() {
            nc.a11y.more = None;
        }
    }
}
