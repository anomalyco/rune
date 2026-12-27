use rune::{El, Key, KeyEvent, Mods, TextEdit, Tx};
use rune_headless::tree::TreeState;

use crate::{Kit, TextInput};

use super::item::TreeStyle;
use super::view::{GetMutFn, IdFn, RenameFn, RenameLabelFn};

pub(super) struct EditHooks<S, T> {
    pub(super) tree_key: String,
    pub(super) get_mut: GetMutFn<S, T>,
    pub(super) on_rename: Option<RenameFn<S>>,
    pub(super) on_rename_cancel: Option<IdFn<S>>,
    pub(super) rename_label: Option<RenameLabelFn>,
}

impl<S, T> Clone for EditHooks<S, T> {
    fn clone(&self) -> Self {
        Self {
            tree_key: self.tree_key.clone(),
            get_mut: self.get_mut.clone(),
            on_rename: self.on_rename.clone(),
            on_rename_cancel: self.on_rename_cancel.clone(),
            rename_label: self.rename_label.clone(),
        }
    }
}

/// Element key assigned to a tree's single mounted inline-rename [`TextInput`].
pub(super) fn editor_key(tree_key: &str) -> String {
    format!("{tree_key}-edit")
}

trait TreeEditOps {
    fn meta_mut(&mut self) -> &mut TreeState;
    fn on_rename(&mut self, id: &str, draft: &str, tx: &mut Tx);
    fn on_rename_cancel(&mut self, id: &str, tx: &mut Tx);
}

const _: Option<&dyn TreeEditOps> = None;

struct DirectEdit<'a, S, T> {
    hooks: &'a EditHooks<S, T>,
    state: &'a mut S,
}

impl<S, T> TreeEditOps for DirectEdit<'_, S, T> {
    fn meta_mut(&mut self) -> &mut TreeState {
        &mut (self.hooks.get_mut)(self.state).meta
    }
    fn on_rename(&mut self, id: &str, draft: &str, tx: &mut Tx) {
        if let Some(f) = &self.hooks.on_rename {
            f(self.state, id, draft, tx);
        }
    }
    fn on_rename_cancel(&mut self, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.hooks.on_rename_cancel {
            f(self.state, id, tx);
        }
    }
}

/// Restores focus to the tree when editing ends (if requested), or scrolls to and focuses a newly
/// reopened or chained inline-rename row (including an offscreen virtualized row).
fn sync_post_edit_focus(meta: &mut TreeState, tree_key: &str, ed_key: &str, return_to_tree: bool, tx: &mut Tx) {
    let active_id = meta.editing().map(str::to_owned);
    match active_id {
        None if return_to_tree => tx.focus(tree_key, true),
        Some(active_id) if meta.take_edit_focus_request() => {
            tx.scroll_into_view_in(tree_key, active_id);
            tx.focus_when_shown_in(tree_key, ed_key, false);
        }
        _ => {}
    }
}

#[inline(never)]
fn new_inline_input(edit_snapshot: &TextEdit, accessible_label: String, style: &TreeStyle) -> TextInput {
    TextInput::new(edit_snapshot)
        .plain()
        .width(None)
        .height((style.row_height - 2.0).max(1.0))
        .text_style(style.label)
        .label(accessible_label)
}

#[inline(never)]
fn finish_inline_input(input: TextInput, ed_key: String, style: &TreeStyle, kit: &Kit) -> El {
    input
        .build(kit)
        .key(ed_key)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .radius(style.radius)
        .outline(1.0, -1.0, kit.c.border_focus)
}

#[inline(never)]
fn active_editor_mut<'a>(meta: &'a mut TreeState, row_id: &str) -> Option<&'a mut TextEdit> {
    if meta.is_editing(row_id) { meta.editor_mut() } else { None }
}

// Plain Escape cancels (never firing on_rename) and returns focus to the tree;
// plain Enter commits once via on_rename and returns focus only when the app did not re-open
// editing (for example after rejecting an invalid draft or chaining to another row).
#[inline(never)]
fn handle_editor_key(
    ops: &mut dyn TreeEditOps,
    row_id: &str,
    tree_key: &str,
    ed_key: &str,
    ev: &KeyEvent,
    tx: &mut Tx,
) -> bool {
    if ev.mods != Mods::NONE {
        return false;
    }
    let meta = ops.meta_mut();
    if !meta.is_editing(row_id) || meta.editor().is_some_and(|e| e.preedit().is_some()) {
        return false;
    }
    match ev.key {
        Key::Escape => {
            let Some(id) = meta.cancel_edit() else { return false };
            ops.on_rename_cancel(&id, tx);
            sync_post_edit_focus(ops.meta_mut(), tree_key, ed_key, true, tx);
            true
        }
        Key::Enter => {
            let Some((id, draft)) = meta.take_edit() else { return false };
            ops.on_rename(&id, &draft, tx);
            sync_post_edit_focus(ops.meta_mut(), tree_key, ed_key, true, tx);
            true
        }
        _ => false,
    }
}

// Losing focus commits once if still editing without stealing focus from the new target.
#[inline(never)]
fn handle_editor_blur(ops: &mut dyn TreeEditOps, row_id: &str, tree_key: &str, ed_key: &str, tx: &mut Tx) {
    let meta = ops.meta_mut();
    if !meta.is_editing(row_id) {
        tx.live_only();
        return;
    }
    let Some((id, draft)) = meta.take_edit() else {
        tx.live_only();
        return;
    };
    ops.on_rename(&id, &draft, tx);
    sync_post_edit_focus(ops.meta_mut(), tree_key, ed_key, false, tx);
}

#[inline(never)]
fn handle_editor_mount(meta: &mut TreeState, row_id: &str, tree_key: &str, ed_key: &str, tx: &mut Tx) {
    if meta.is_editing(row_id) && meta.take_edit_focus_request() {
        tx.focus_in(tree_key.to_owned(), ed_key.to_owned(), false);
    } else {
        tx.live_only();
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
    let (get_mut_edit, edit_id) = (hooks.get_mut.clone(), row_id.to_owned());
    let (kp_hooks, kp_row_id, kp_ed_key) = (hooks.clone(), row_id.to_owned(), ed_key.clone());
    let (blur_hooks, blur_row_id, blur_ed_key) = (hooks.clone(), row_id.to_owned(), ed_key.clone());
    let accessible_label = match &hooks.rename_label {
        Some(f) => f(item_label),
        None => format!("Rename {item_label}"),
    };
    let input = new_inline_input(edit_snapshot, accessible_label, style)
        .on_edit_opt(move |s: &mut S| active_editor_mut(&mut get_mut_edit(s).meta, &edit_id))
        .on_key_preview(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            handle_editor_key(&mut DirectEdit { hooks: &kp_hooks, state: s }, &kp_row_id, &kp_hooks.tree_key, &kp_ed_key, ev, tx)
        })
        .on_blur(move |s: &mut S, tx: &mut Tx| {
            handle_editor_blur(&mut DirectEdit { hooks: &blur_hooks, state: s }, &blur_row_id, &blur_hooks.tree_key, &blur_ed_key, tx);
        });
    let (mount_get_mut, mount_row_id, mount_tree_key, mount_ed_key) =
        (hooks.get_mut, row_id.to_owned(), hooks.tree_key, ed_key.clone());
    finish_inline_input(input, ed_key, style, kit).on_mount(move |s: &mut S, tx: &mut Tx| {
        handle_editor_mount(&mut mount_get_mut(s).meta, &mount_row_id, &mount_tree_key, &mount_ed_key, tx);
    })
}
