//! ARIA state and relation resolution for mirrored web items.
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

use super::super::super::MirrorAria;
use super::{IdKeyCounts, WebA11yTreeMirrorCoreExt, WebA11yTreeMirrorHelpers, normalize_aria_keyshortcuts};
use crate::a11y::actions as a11y_actions;
use crate::runtime::RuntimeCore;
#[allow(unused_imports)]
use crate::runtime::web::ext::*;

pub(super) fn mirror_aria_with(core: &RuntimeCore, i: usize, id_counts: Option<&IdKeyCounts>) -> MirrorAria {
    let n = core.tree.node(i);
    let secure = core.mirror_in_secure_subtree(i);
    let mut aria = MirrorAria::default();
    // Match `a11y/node.rs`: only unscoped modal `dialog` / `alertdialog` containers (or an
    // explicit `El::a11y_modal`) emit `aria-modal="true"`; popup widgets (`menu`, `listbox`, ...) do not.
    let has_modal = n.handlers.get().is_some_and(|h| h.modal.is_some());
    let proxy_modal = n.a11y.more.as_deref().is_some_and(|m| m.proxy.modal);
    if proxy_modal
        || (has_modal
            && !core.is_scoped_modal(i)
            && matches!(core.a11y_role(i), Some(crate::a11y::Role::Dialog | crate::a11y::Role::AlertDialog)))
    {
        aria.set_modal(true);
    }
    if let Some(m) = n.a11y.more.as_deref() {
        aria.set_multiselectable(m.multiselectable());
        aria.set_required(m.required());
        aria.set_read_only(m.read_only());
        aria.set_invalid(m.invalid());
        aria.sorted = m.sorted;
        aria.role_description = core.a11y_role_description(i).map(str::to_owned);
        aria.shortcut = m.shortcut.as_deref().and_then(normalize_aria_keyshortcuts);
        aria.current = m.current;
        // Password inputs are exposed strictly as secure textboxes, never as comboboxes with
        // popup/autocomplete/controls relations (matching HTML <input type="password">).
        if !secure {
            aria.has_popup = m.has_popup;
            aria.orientation = m.orientation;
            aria.auto_complete = m.auto_complete;
            aria.controls = core.mirror_related_id(i, m.controls.as_deref(), id_counts);
            aria.owns = core.mirror_related_id(i, m.owns.as_deref(), id_counts);
        }
        aria.row_count = n.a11y.row_count();
        aria.column_count = n.a11y.column_count();
        aria.row_index = n.a11y.row_index();
        aria.column_index = n.a11y.column_index();
        aria.row_span = n.a11y.row_span().filter(|r| r.get() > 1);
        aria.column_span = n.a11y.column_span().filter(|c| c.get() > 1);
        if n.role() == "list" { aria.list_start = m.list_start.filter(|&s| s != 1); }
    }
    // Use non-reparenting `aria-controls` (space-separated unique IDs) in the HTML mirror so
    // browsers do not reparent mirrored DOM nodes or collide duplicate portal keys.
    if !secure && n.owns_portal() {
        let mut tokens: Vec<String> = aria.controls.take()
            .map(|s| s.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default();
        for j in core.a11y_portal_owned(i) {
            if let Some(id) = core.mirror_node_id_with(j, id_counts) && !tokens.iter().any(|t| t == &id) {
                tokens.push(id);
            }
        }
        if !tokens.is_empty() { aria.controls = Some(tokens.join(" ")); }
    }
    if let Some(inp) = n.input.as_deref() {
        // ARIA 1.2 supports aria-multiline and aria-placeholder only on
        // role=textbox/searchbox, not on role=combobox (or spinbutton).
        let textbox_role = matches!(
            core.a11y_role(i),
            Some(
                crate::a11y::Role::TextInput
                    | crate::a11y::Role::MultilineTextInput
                    | crate::a11y::Role::SearchInput
                    | crate::a11y::Role::PasswordInput
            )
        );
        if textbox_role {
            if !inp.single_line && !secure {
                aria.set_multiline(true);
            }
            if !inp.placeholder.is_empty() {
                aria.placeholder = Some(inp.placeholder.clone());
            }
        } else if core.host.web_automation && !inp.placeholder.is_empty() {
            // Automation mirrors real <input>/<textarea> elements whose HTML placeholder
            // attribute is still useful even when aria-placeholder is not permitted.
            aria.placeholder = Some(inp.placeholder.clone());
            aria.set_placeholder_html_only(true);
        }
        if (inp.access.is_none() && !a11y_actions::delegates_text_edit(core.semantic_view(), i)) || core.is_node_read_only(i) {
            aria.set_read_only(true);
        }
    }
    aria
}
