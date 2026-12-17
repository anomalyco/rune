use rune::{El, Key, KeyEvent, Mods, TextEdit, Tx};

use crate::{Kit, TextInput};

use super::item::TreeStyle;
use super::view::{GetMutFn, IdFn, RenameFn};

pub(super) struct EditHooks<S, T> {
    pub(super) tree_key: String,
    pub(super) get_mut: GetMutFn<S, T>,
    pub(super) on_rename: Option<RenameFn<S>>,
    pub(super) on_rename_cancel: Option<IdFn<S>>,
}

impl<S, T> Clone for EditHooks<S, T> {
    fn clone(&self) -> Self {
        Self {
            tree_key: self.tree_key.clone(),
            get_mut: self.get_mut.clone(),
            on_rename: self.on_rename.clone(),
            on_rename_cancel: self.on_rename_cancel.clone(),
        }
    }
}

/// Element key assigned to a tree's single mounted inline-rename [`TextInput`].
pub(super) fn editor_key(tree_key: &str) -> String {
    format!("{tree_key}-edit")
}

/// Restores focus to the tree when editing ends (if requested), or scrolls to and focuses a newly
/// reopened or chained inline-rename row (including an offscreen virtualized row).
fn sync_post_edit_focus<S: 'static, T: 'static>(
    get_mut: &GetMutFn<S, T>,
    s: &mut S,
    tree_key: &str,
    ed_key: &str,
    return_to_tree: bool,
    tx: &mut Tx,
) {
    let m = get_mut(s);
    let active_id = m.editing().map(str::to_owned);
    match active_id {
        None if return_to_tree => tx.focus(tree_key, true),
        Some(active_id) if m.take_edit_focus_request() => {
            tx.scroll_into_view_in(tree_key, active_id);
            tx.focus_when_shown_in(tree_key, ed_key, false);
        }
        _ => {}
    }
}

/// Builds the inline-rename [`TextInput`] that replaces a row's label lane while keeping the
/// row's indent, chevron, leading, and icon lanes untouched.
pub(super) fn build_inline_editor<S: 'static, T: 'static>(
    row_id: &str,
    edit_snapshot: &TextEdit,
    item_label: &str,
    style: &TreeStyle,
    kit: &Kit,
    hooks: EditHooks<S, T>,
) -> El {
    let ed_key = editor_key(&hooks.tree_key);
    let mut input = TextInput::new(edit_snapshot)
        .plain()
        .width(None)
        .height((style.row_height - 2.0).max(1.0))
        .text_style(style.label)
        .label(format!("Rename {item_label}"));

    let get_mut_edit = hooks.get_mut.clone();
    let edit_id = row_id.to_owned();
    input = input.on_edit_opt(move |s: &mut S| {
        let m = get_mut_edit(s);
        if m.is_editing(&edit_id) { m.editor_mut() } else { None }
    });

    // Plain Escape cancels (never firing on_rename) and returns focus to the tree;
    // plain Enter commits once via on_rename and returns focus only when the app did not re-open
    // editing (for example after rejecting an invalid draft or chaining to another row).
    let kp_get_mut = hooks.get_mut.clone();
    let kp_rename = hooks.on_rename.clone();
    let kp_cancel = hooks.on_rename_cancel.clone();
    let kp_row_id = row_id.to_owned();
    let kp_tree_key = hooks.tree_key.clone();
    let kp_ed_key = ed_key.clone();
    input = input.on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        if ev.mods != Mods::NONE {
            return false;
        }
        let m = kp_get_mut(s);
        if !m.is_editing(&kp_row_id) || m.editor().is_some_and(|e| e.preedit().is_some()) {
            return false;
        }
        match ev.key {
            Key::Escape => {
                let Some(id) = m.cancel_edit() else {
                    return false;
                };
                if let Some(f) = &kp_cancel {
                    f(s, &id, tx);
                }
                sync_post_edit_focus(&kp_get_mut, s, &kp_tree_key, &kp_ed_key, true, tx);
                true
            }
            Key::Enter => {
                let Some((id, draft)) = m.take_edit() else {
                    return false;
                };
                if let Some(f) = &kp_rename {
                    f(s, &id, &draft, tx);
                }
                sync_post_edit_focus(&kp_get_mut, s, &kp_tree_key, &kp_ed_key, true, tx);
                true
            }
            _ => false,
        }
    });

    // Losing focus commits once if still editing without stealing focus from the new target.
    let blur_get_mut = hooks.get_mut.clone();
    let blur_rename = hooks.on_rename.clone();
    let blur_row_id = row_id.to_owned();
    let blur_tree_key = hooks.tree_key.clone();
    let blur_ed_key = ed_key.clone();
    input = input.on_blur(move |s: &mut S, tx: &mut Tx| {
        let m = blur_get_mut(s);
        if !m.is_editing(&blur_row_id) {
            tx.live_only();
            return;
        }
        let Some((id, draft)) = m.take_edit() else {
            tx.live_only();
            return;
        };
        if let Some(f) = &blur_rename {
            f(s, &id, &draft, tx);
        }
        sync_post_edit_focus(&blur_get_mut, s, &blur_tree_key, &blur_ed_key, false, tx);
    });

    let mount_get_mut = hooks.get_mut;
    let mount_row_id = row_id.to_owned();
    let mount_tree_key = hooks.tree_key;
    let mount_ed_key = ed_key.clone();
    input
        .build(kit)
        .key(ed_key)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .radius(style.radius)
        .outline(1.0, -1.0, kit.c.border_focus)
        .on_mount(move |s: &mut S, tx: &mut Tx| {
            let m = mount_get_mut(s);
            if m.is_editing(&mount_row_id) && m.take_edit_focus_request() {
                tx.focus_in(mount_tree_key.clone(), mount_ed_key.clone(), false);
            } else {
                tx.live_only();
            }
        })
}
