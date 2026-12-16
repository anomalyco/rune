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

/// Builds the inline-rename [`TextInput`] that replaces a row's label lane while keeping the
/// row's indent, chevron, leading, and icon lanes untouched.
pub(super) fn build_inline_editor<S: 'static, T: 'static>(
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
    input = input.on_edit_opt(move |s: &mut S| get_mut_edit(s).editor_mut());

    // Plain Escape cancels (never firing on_rename) and returns focus to the tree;
    // plain Enter commits once via on_rename and returns focus only when the app did not re-open
    // editing (for example after rejecting an invalid draft).
    let kp_get_mut = hooks.get_mut.clone();
    let kp_rename = hooks.on_rename.clone();
    let kp_cancel = hooks.on_rename_cancel.clone();
    let kp_tree_key = hooks.tree_key.clone();
    let kp_ed_key = ed_key.clone();
    input = input.on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
        if ev.mods != Mods::NONE {
            return false;
        }
        if kp_get_mut(s).editor().is_some_and(|e| e.preedit().is_some()) {
            return false;
        }
        match ev.key {
            Key::Escape => {
                let Some(id) = kp_get_mut(s).cancel_edit() else {
                    return false;
                };
                if let Some(f) = &kp_cancel {
                    f(s, &id, tx);
                }
                if kp_get_mut(s).editing().is_none() {
                    tx.focus(kp_tree_key.clone(), true);
                } else if kp_get_mut(s).is_editing(&id) && kp_get_mut(s).take_edit_focus_request() {
                    tx.focus_in(kp_tree_key.clone(), kp_ed_key.clone(), false);
                }
                true
            }
            Key::Enter => {
                let Some((id, draft)) = kp_get_mut(s).take_edit() else {
                    return false;
                };
                if let Some(f) = &kp_rename {
                    f(s, &id, &draft, tx);
                }
                if kp_get_mut(s).editing().is_none() {
                    tx.focus(kp_tree_key.clone(), true);
                } else if kp_get_mut(s).is_editing(&id) && kp_get_mut(s).take_edit_focus_request() {
                    tx.focus_in(kp_tree_key.clone(), kp_ed_key.clone(), false);
                }
                true
            }
            _ => false,
        }
    });

    // Losing focus commits once if still editing without stealing focus from the new target.
    let blur_get_mut = hooks.get_mut.clone();
    let blur_rename = hooks.on_rename.clone();
    let blur_tree_key = hooks.tree_key.clone();
    let blur_ed_key = ed_key.clone();
    input = input.on_blur(move |s: &mut S, tx: &mut Tx| {
        let Some((id, draft)) = blur_get_mut(s).take_edit() else {
            tx.live_only();
            return;
        };
        if let Some(f) = &blur_rename {
            f(s, &id, &draft, tx);
        }
        if blur_get_mut(s).is_editing(&id) && blur_get_mut(s).take_edit_focus_request() {
            tx.focus_in(blur_tree_key.clone(), blur_ed_key.clone(), false);
        }
    });

    let mount_get_mut = hooks.get_mut;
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
            if mount_get_mut(s).take_edit_focus_request() {
                tx.focus_in(mount_tree_key.clone(), mount_ed_key.clone(), false);
            } else {
                tx.live_only();
            }
        })
}