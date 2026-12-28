//! UI-thread execution of `ActionData::Edit(TextEdit)` requests for bound text fields.

use rune_a11y::TextEdit as A11yTextEdit;
use rune_core::zeroize::Zeroizing;

use crate::el::Tx;
use crate::runtime::AppDriver;
use crate::runtime::semantic::SemanticHost;
use crate::runtime::semantic::hooks::{A11yAct, TextEditAct};

use super::super::semantic::{QueuedActionFence, SemanticActionRejection};

pub(super) fn queue(
    host: &mut SemanticHost<'_>,
    path: &str,
    op: &A11yTextEdit,
    has_access: bool,
    editable: bool,
    secure: bool,
    fence: QueuedActionFence,
) -> Result<(), SemanticActionRejection> {
    let act = match op {
        A11yTextEdit::Replace(v) if editable => {
            A11yAct::Replace(Zeroizing::new(v.to_string()))
        }
        A11yTextEdit::Copy(from, to) if has_access && !secure && from <= to => {
            A11yAct::Edit(Box::new(TextEditAct::Copy(*from, *to)))
        }
        A11yTextEdit::Insert(at, v) if editable && !secure => {
            A11yAct::Edit(Box::new(TextEditAct::Insert(*at, Zeroizing::new(v.to_string()))))
        }
        A11yTextEdit::Delete(from, to) if editable && !secure && from <= to => {
            A11yAct::Edit(Box::new(TextEditAct::Delete(*from, *to)))
        }
        A11yTextEdit::Cut(from, to) if editable && !secure && from <= to => {
            A11yAct::Edit(Box::new(TextEditAct::Cut(*from, *to)))
        }
        A11yTextEdit::Paste(at) if editable && !secure => {
            A11yAct::Edit(Box::new(TextEditAct::Paste(*at)))
        }
        _ => return Err(SemanticActionRejection::Unsupported),
    };
    host.queue_a11y(path.to_string(), act, fence);
    Ok(())
}

fn usv_to_byte(s: &str, usv: usize) -> usize {
    if s.is_ascii() {
        return usv.min(s.len());
    }
    s.char_indices().nth(usv).map_or(s.len(), |(idx, _)| idx)
}

fn usv_to_model(e: &crate::edit::TextEdit, usv: usize) -> usize {
    if e.has_display_transforms() {
        let disp = e.display_plain();
        e.model_index(usv_to_byte(&disp, usv))
    } else {
        usv_to_byte(&e.text, usv)
    }
}

#[doc(hidden)]
pub fn edit_op(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    op: TextEditAct,
    tx: &mut Tx,
) -> bool {
    let (read_only, secure) = {
        let view = host.view();
        let Some(i) = view.node_index(&path) else {
            return false;
        };
        if view.node_disabled(i) {
            return false;
        }
        (view.is_node_read_only(i), view.node(i).is_secure())
    };
    if secure {
        return false;
    }
    if read_only && !matches!(op, TextEditAct::Copy(_, _)) {
        return false;
    }
    match op {
        TextEditAct::Insert(at, value) => {
            super::edit(host, app, path, tx, crate::InputCause::Replace, move |e| {
                let pos = usv_to_model(e, at);
                e.set_selection(pos, pos);
                e.paste(&value)
            })
        }
        TextEditAct::Delete(from, to) => {
            super::edit(host, app, path, tx, crate::InputCause::Replace, move |e| {
                let (a, b) = (usv_to_model(e, from), usv_to_model(e, to));
                e.set_selection(a, b);
                e.paste("")
            })
        }
        TextEditAct::Copy(from, to) => {
            let selected = super::edit(host, app, path, tx, crate::InputCause::Other, move |e| {
                let (a, b) = (usv_to_model(e, from), usv_to_model(e, to));
                e.set_selection(a, b);
                crate::edit::EditOutcome::default()
            });
            host.copy_or_cut_focused(app, false, tx) || selected
        }
        TextEditAct::Cut(from, to) => {
            let selected = super::edit(host, app, path, tx, crate::InputCause::Other, move |e| {
                let (a, b) = (usv_to_model(e, from), usv_to_model(e, to));
                e.set_selection(a, b);
                crate::edit::EditOutcome::default()
            });
            host.copy_or_cut_focused(app, true, tx) || selected
        }
        TextEditAct::Paste(at) => {
            let target = path.clone();
            let _ = super::edit(host, app, path, tx, crate::InputCause::Other, move |e| {
                let pos = usv_to_model(e, at);
                e.set_selection(pos, pos);
                crate::edit::EditOutcome::default()
            });
            if host.view().focus_path() != Some(target.as_str()) {
                return false;
            }
            tx.request_paste();
            true
        }
    }
}
