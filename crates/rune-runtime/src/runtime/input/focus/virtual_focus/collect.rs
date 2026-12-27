//! Harvesting of an offscreen focused non-input control, its row-internal handlers/keymaps, and
//! any same-row roving `focus_group` sibling paths.

use super::super::{PRESSABLE_ROLES, path_holds};
use super::{CollectVirtualFocusCtx, RowGroupSiblings, VirtualFocus, VirtualKeymapEntry};
use crate::el::virtual_list::RowKey;
use crate::el::{El, ElFlags, Flow};
use crate::runtime::commit::measure::virtuals::resize_proportion::exact_size;
use crate::runtime::commit::path::node_path;

#[derive(Clone, Copy)]
struct WalkState {
    local_only: Option<bool>,
    press_disabled: bool,
    aria_disabled: bool,
    in_secure: bool,
    flow: Flow,
    blocks_group: (bool, bool),
}

#[inline]
fn el_is_unfocusable_subtree(el: &El) -> bool {
    el.style.is_hidden()
        || el.flags.has(ElFlags::INERT)
        || el.cold.focus.disabled
        || el.vis.opacity <= 0.0
}

#[inline]
fn el_focus_caps(el: &El) -> (bool, bool, bool) {
    let role = el.role_name();
    let enabled = el.cold.focus.enabled;
    let native_tab_focus = el
        .cold
        .native_view
        .as_ref()
        .is_some_and(crate::el::HostedNativeView::takes_tab_focus);
    let web_pressable =
        el.handlers.on_press.is_some() && PRESSABLE_ROLES.binary_search(&role).is_ok();
    (enabled, native_tab_focus, web_pressable)
}

#[inline]
fn el_has_nonzero_exact_size(el: &El) -> bool {
    let (ew, eh) = exact_size(&el.style);
    !ew.is_some_and(|w| w <= 0.0) && !eh.is_some_and(|h| h <= 0.0)
}

/// Walks culled `row` (including unexpanded `El::memo` shared children) down to `ctx.focused_path`
/// and returns a fresh [`VirtualFocus`] if the target is a live, focusable non-input control.
#[doc(hidden)]
pub fn collect_virtual_focus(
    row: &El,
    row_key: &RowKey,
    ctx: &CollectVirtualFocusCtx<'_>,
) -> Option<VirtualFocus> {
    if ctx.inert || ctx.disabled {
        return None;
    }
    let st = WalkState {
        local_only: None,
        press_disabled: false,
        aria_disabled: false,
        in_secure: ctx.in_secure,
        flow: ctx.flow,
        blocks_group: (false, false),
    };
    let mut vf = collect_in(row, ctx.list_path, ctx.row_index, row_key, ctx, st)?;
    vf.key_previews.reverse();
    let row_path = node_path(ctx.list_path, row.key.as_deref(), ctx.row_index);
    if vf.path != row_path
        && !vf.group_opt_out
        && !(vf.has_row_focusable_ancestor.0 && vf.has_row_focusable_ancestor.1)
    {
        vf.group_siblings = collect_row_group_siblings(row, ctx, vf.has_row_focusable_ancestor);
    }
    Some(vf)
}

fn collect_in(
    root: &El,
    parent: &str,
    index: usize,
    row_key: &RowKey,
    ctx: &CollectVirtualFocusCtx<'_>,
    st: WalkState,
) -> Option<VirtualFocus> {
    struct Ancestor<'a> {
        el: &'a El,
        path: String,
        local_only: Option<bool>,
        aria_disabled: bool,
        flow: Flow,
        is_target: bool,
    }
    enum Step<'a> {
        Enter(&'a El, String, WalkState),
        Exit,
    }

    let root_path = node_path(parent, root.key.as_deref(), index);
    let mut stack = vec![Step::Enter(root, root_path, st)];
    let mut ancestors: Vec<Ancestor<'_>> = Vec::new();
    let mut found = None;

    while let Some(step) = stack.pop() {
        let (el, path, st) = match step {
            Step::Enter(el, path, st) => (el, path, st),
            Step::Exit => {
                ancestors.pop();
                continue;
            }
        };
        let is_target = path == ctx.focused_path;
        if (!is_target && !path_holds(&path, ctx.focused_path)) || el_is_unfocusable_subtree(el) {
            continue;
        }
        let handlers = el.handlers.get();
        let local_only = handlers.and_then(|h| h.local_only).or(st.local_only);
        let a11y_disabled = el.cold.a11y.disabled;
        let press_disabled =
            st.press_disabled || (a11y_disabled && !el.cold.a11y.disabled_pressable());
        let aria_disabled = st.aria_disabled || a11y_disabled;
        let in_secure = st.in_secure || el.cold.a11y.secure;
        let (flow, _) = crate::el::step_direction(st.flow, crate::el::DirEvent::of(el));
        let (enabled, native_tab_focus, web_pressable) = el_focus_caps(el);

        if is_target {
            if el.cold.focus.opt_out
                || el.cold.input.is_some()
                || !el_has_nonzero_exact_size(el)
                || !(enabled || native_tab_focus || web_pressable)
            {
                continue;
            }
            found = Some(VirtualFocus {
                path: path.clone(),
                list_path: ctx.list_path.to_owned(),
                row_key: row_key.clone(),
                row_index: ctx.row_index,
                key: el.key.as_deref().map(str::to_owned),
                role: el.role_name(),
                order: el.cold.focus.order,
                flow,
                follows: el.cold.focus.follows,
                in_secure,
                local_only,
                enabled,
                native_tab_focus,
                web_pressable,
                group_opt_out: el.cold.focus.group_opt_out,
                has_row_focusable_ancestor: st.blocks_group,
                group_siblings: None,
                press_on_return: el.cold.focus.press_on_return,
                press_on_space_release: el.cold.focus.press_on_space_release,
                has_highlight: el.cold.focus.highlight.is_some(),
                selected: el.cold.focus.selected,
                press_disabled,
                aria_disabled,
                on_press: el.handlers.on_press.clone(),
                on_pressing_change: handlers
                    .and_then(|h| h.on_pressing_change.clone())
                    .map(|f| (f, local_only)),
                step: el.cold.focus.step.clone(),
                step_limit: el.cold.focus.step_limit.clone(),
                key_previews: Vec::new(),
                keys: Vec::new(),
                keymaps: Vec::new(),
                on_focus_change: handlers
                    .and_then(|h| h.on_focus_change.clone())
                    .map(|f| (f, local_only)),
                on_focus_within_change: Vec::new(),
            });
            ancestors.push(Ancestor { el, path, local_only, aria_disabled, flow, is_target: true });
            break;
        }

        let base_focus = !el.cold.focus.opt_out && (enabled || native_tab_focus);
        let web_focus = base_focus || (!el.cold.focus.opt_out && web_pressable);
        let next = WalkState {
            local_only,
            press_disabled,
            aria_disabled,
            in_secure,
            flow,
            blocks_group: (
                st.blocks_group.0 || el.cold.focus.group || base_focus,
                st.blocks_group.1 || el.cold.focus.group || web_focus,
            ),
        };
        stack.push(Step::Exit);
        let start = stack.len();
        for (i, child) in el.all_children().enumerate() {
            let child_path = node_path(&path, child.key.as_deref(), i);
            if child_path == ctx.focused_path || path_holds(&child_path, ctx.focused_path) {
                stack.push(Step::Enter(child, child_path, next));
            }
        }
        if stack.len() == start {
            stack.pop();
        } else {
            stack[start..].reverse();
            ancestors.push(Ancestor {
                el,
                path,
                local_only,
                aria_disabled,
                flow,
                is_target: false,
            });
        }
    }

    let mut vf = found?;
    for anc in ancestors.into_iter().rev() {
        let handlers = anc.el.handlers.get();
        if let Some(f) = anc.el.cold.focus.key_preview.clone() {
            vf.key_previews.push((f, anc.local_only, anc.is_target));
        }
        if let Some(f) = anc.el.cold.focus.key.clone() {
            vf.keys.push((f, anc.local_only, anc.is_target));
        }
        if let Some(km) = handlers
            .and_then(|h| h.keymap.as_deref())
            .filter(|k| k.is_active())
        {
            vf.keymaps.push(VirtualKeymapEntry {
                path: anc.path.clone(),
                spec: km.clone(),
                flow: anc.flow,
                local_only: anc.local_only,
                aria_disabled: anc.aria_disabled,
            });
        }
        if let Some(f) = handlers.and_then(|h| h.on_focus_within_change.clone()) {
            vf.on_focus_within_change.push((anc.path, f, anc.local_only));
        }
    }
    Some(vf)
}

fn collect_row_group_siblings(
    row: &El,
    ctx: &CollectVirtualFocusCtx<'_>,
    blocked: (bool, bool),
) -> Option<Box<RowGroupSiblings>> {
    let mut base = Vec::new();
    if !blocked.0 {
        collect_siblings_in(row, ctx.list_path, ctx.row_index, true, false, &mut base);
    }
    let mut web = Vec::new();
    if !blocked.1 {
        collect_siblings_in(row, ctx.list_path, ctx.row_index, true, true, &mut web);
    }
    if base == web {
        (base.len() > 1).then(|| Box::new(RowGroupSiblings::Shared(base.into_boxed_slice())))
    } else if base.len() > 1 || web.len() > 1 {
        Some(Box::new(RowGroupSiblings::Split {
            base: base.into_boxed_slice(),
            web: web.into_boxed_slice(),
        }))
    } else {
        None
    }
}

fn collect_siblings_in(
    root: &El,
    parent: &str,
    index: usize,
    is_row_root: bool,
    web_focus: bool,
    out: &mut Vec<String>,
) {
    let mut stack = vec![(root, node_path(parent, root.key.as_deref(), index), is_row_root)];
    while let Some((el, path, is_row_root)) = stack.pop() {
        if el_is_unfocusable_subtree(el) {
            continue;
        }
        if !is_row_root {
            let (enabled, native_tab_focus, web_pressable) = el_focus_caps(el);
            let takes = !el.cold.focus.opt_out
                && (enabled || native_tab_focus || (web_focus && web_pressable));
            let editable_input = !el.cold.focus.opt_out
                && el.cold.input.as_ref().is_some_and(|s| s.access.is_some());
            if takes || editable_input {
                if !el.cold.focus.group_opt_out
                    && (editable_input || el_has_nonzero_exact_size(el))
                {
                    out.push(path);
                }
                continue;
            }
            if el.cold.focus.group {
                continue;
            }
        }
        let start = stack.len();
        for (i, child) in el.all_children().enumerate() {
            let child_path = node_path(&path, child.key.as_deref(), i);
            stack.push((child, child_path, false));
        }
        stack[start..].reverse();
    }
}
