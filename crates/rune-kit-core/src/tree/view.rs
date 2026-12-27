use std::borrow::Cow;
use std::rc::Rc;

use rune::{
    DragItem, DragPayload, DragPayloadHandler, El, GrowthSpec, Key, KeyEvent, KeyHandler, PointerHandler,
    PointerPress, ScrollSpec, StateAccess, StateRef, TextEdit, Tx, TxHandler, col, el,
};
use rune_headless::tree::TreeState;

use crate::containers::{ViewportScrollBar, scroll_bar_setters};
use crate::list_nav::allows_list_mods;
use crate::overlays::combobox::builder_setters;
use crate::{Checkbox, Kit};

use super::editing::{EditHooks, build_inline_editor};
use super::item::{TreeItem, TreeRowTokens, TreeStyle};
use super::{TreeKey, TreeModel, TreeRow};

/// How a tree selection change was triggered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TreeSelectCause {
    /// A pointer click on a row.
    Pointer,
    /// Keyboard navigation (arrow keys, Home/End, PageUp/PageDown, or type-ahead).
    Keyboard,
}

pub(super) type GetFn<S, T> = Rc<dyn for<'a> Fn(&'a S) -> &'a TreeModel<T>>;
pub(super) type GetMutFn<S, T> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut TreeModel<T>>;
type LabelFn<T> = Rc<dyn for<'a> Fn(&'a T) -> &'a str>;
type RowFn<T> = Rc<dyn for<'a> Fn(&T, &TreeRow<'a>) -> TreeItem>;
type RowElFn<S, T> = Rc<dyn for<'a> Fn(&S, &T, &TreeRow<'a>, El) -> El>;
pub(super) type IdFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type SelectWithFn<S> = Rc<dyn Fn(&mut S, &str, TreeSelectCause, &mut Tx)>;
type ToggleFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;
type MenuFn<S> = Rc<dyn Fn(&mut S, &str, PointerPress, &mut Tx)>;
type BackgroundMenuFn<S> = Rc<dyn Fn(&mut S, PointerPress, &mut Tx)>;
type DragPayloadFn<S> = Rc<dyn Fn(&S, &str) -> Option<DragPayload>>;
type DragOutFn<S> = Rc<dyn Fn(&S, &str) -> Option<DragItem>>;
pub(super) type RenameFn<S> = Rc<dyn Fn(&mut S, &str, &str, &mut Tx)>;
pub(super) type RenameLabelFn = Rc<dyn Fn(&str) -> String>;
type CheckGetFn<S> = Rc<dyn Fn(&S, &str) -> Option<bool>>;
type CheckSetFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;

trait TreeBind {
    #[allow(clippy::too_many_arguments)]
    fn bind_virtual_rows(
        &self,
        tree_key: &str,
        rows: El,
        count: usize,
        style: TreeStyle,
        row_tokens: TreeRowTokens,
        checkbox_tokens: crate::controls::checkbox::CheckboxTokens,
        edit_kit: Option<Rc<Kit>>,
    ) -> El;
    fn bind_viewport_layout(&self, viewport: El, row_height: f32) -> El;
    fn bind_background_menu(&self, target: El) -> El;
    fn bind_root_key(&self, root: El, rtl: bool) -> El;
    fn bind_edit_focus(&self, sentinel: El, tree_key: String, id: String) -> El;
}

struct TreeHandlers<S, T> {
    get: GetFn<S, T>,
    get_mut: GetMutFn<S, T>,
    label: LabelFn<T>,
    row: Option<RowFn<T>>,
    row_el: Option<RowElFn<S, T>>,
    on_select: Option<IdFn<S>>,
    on_select_with: Option<SelectWithFn<S>>,
    on_open: Option<IdFn<S>>,
    open_on_click: bool,
    on_toggle: Option<ToggleFn<S>>,
    on_menu: Option<MenuFn<S>>,
    on_background_menu: Option<BackgroundMenuFn<S>>,
    on_drag_payload: Option<DragPayloadFn<S>>,
    drag_out: Option<DragOutFn<S>>,
    on_rename: Option<RenameFn<S>>,
    on_rename_cancel: Option<IdFn<S>>,
    rename_label: Option<RenameLabelFn>,
    checkboxes: Option<(CheckGetFn<S>, CheckSetFn<S>)>,
}

impl<S: 'static, T: 'static> TreeBind for TreeHandlers<S, T> {
    fn bind_virtual_rows(
        &self,
        tree_key: &str,
        rows: El,
        count: usize,
        style: TreeStyle,
        row_tokens: TreeRowTokens,
        checkbox_tokens: crate::controls::checkbox::CheckboxTokens,
        edit_kit: Option<Rc<Kit>>,
    ) -> El {
        let edit_hooks = EditHooks {
            tree_key: tree_key.to_owned(),
            get_mut: self.get_mut.clone(),
            on_rename: self.on_rename.clone(),
            on_rename_cancel: self.on_rename_cancel.clone(),
            rename_label: self.rename_label.clone(),
        };
        let ops: Rc<dyn TreeRowOps> = Rc::new(TypedTreeRows {
            get: self.get.clone(), get_mut: self.get_mut.clone(), label: self.label.clone(),
            row: self.row.clone(), row_el: self.row_el.clone(), on_select: self.on_select.clone(),
            on_select_with: self.on_select_with.clone(), on_open: self.on_open.clone(),
            open_on_click: self.open_on_click, on_toggle: self.on_toggle.clone(), on_menu: self.on_menu.clone(),
            has_bg_menu: self.on_background_menu.is_some(), on_drag_payload: self.on_drag_payload.clone(),
            drag_out: self.drag_out.clone(), checkboxes: self.checkboxes.clone(), edit_hooks,
        });
        bind_virtual_rows_inner(rows, count, TreeRowConfig { style, row_tokens, checkbox_tokens, edit_kit }, ops)
    }

    fn bind_viewport_layout(&self, viewport: El, row_height: f32) -> El {
        let get_mut = self.get_mut.clone();
        // Inside a scrolling page this reports every frame of the scroll; only a new height
        // changes what the view reads.
        viewport.on_layout_tx(move |s: &mut S, r: [f32; 4], tx: &mut Tx| {
            get_mut(s).meta.update_viewport(r[3], row_height, tx);
        })
    }

    fn bind_background_menu(&self, target: El) -> El {
        let Some(f) = self.on_background_menu.clone() else {
            return target;
        };
        target.on_secondary_press(move |s: &mut S, p: PointerPress, tx: &mut Tx| f(s, p, tx))
    }

    fn bind_root_key(&self, root: El, rtl: bool) -> El {
        let ops: Rc<dyn TreeKeyOps> = Rc::new(TypedTreeKey {
            get: self.get.clone(), get_mut: self.get_mut.clone(), label: self.label.clone(),
            on_select: self.on_select.clone(), on_select_with: self.on_select_with.clone(),
            on_open: self.on_open.clone(), on_toggle: self.on_toggle.clone(),
            on_rename_cancel: self.on_rename_cancel.clone(), checkboxes: self.checkboxes.clone(),
        });
        bind_root_key_inner(root, rtl, ops)
    }

    fn bind_edit_focus(&self, sentinel: El, tree_key: String, id: String) -> El {
        let get_mut = self.get_mut.clone();
        sentinel.on_mount(move |s: &mut S, tx: &mut Tx| {
            let m = get_mut(s);
            if m.is_editing(&id) && m.visible_row(&id).is_some() && m.take_edit_focus_request() {
                let ed_key = super::editing::editor_key(&tree_key);
                tx.scroll_into_view_in(tree_key.clone(), id.clone());
                tx.focus_when_shown_in(tree_key.clone(), ed_key, false);
            } else {
                tx.live_only();
            }
        })
    }
}

struct TreeRowConfig {
    style: TreeStyle,
    row_tokens: TreeRowTokens,
    checkbox_tokens: crate::controls::checkbox::CheckboxTokens,
    edit_kit: Option<Rc<Kit>>,
}

trait TreeRowOps: 'static {
    fn assert_state(&self, s: StateAccess<'_>);
    fn meta_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut TreeState;
    fn row_key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str>;
    fn with_row(&self, s: StateRef<'_>, i: usize, finish: &dyn Fn(&TreeState, &TreeRow<'_>, TreeItem) -> El) -> El;
    fn has_checkboxes(&self) -> bool;
    fn checkbox_get(&self, s: StateRef<'_>, id: &str) -> Option<bool>;
    fn bind_checkbox_toggle(&self, cb: Checkbox, id: Rc<str>) -> Checkbox;
    fn build_editor(&self, row_id: &str, edit_snapshot: &TextEdit, item_label: &str, style: &TreeStyle, kit: &Kit) -> El;
    fn open_on_click(&self) -> bool;
    fn has_bg_menu(&self) -> bool;
    fn has_on_open(&self) -> bool;
    fn has_drag_payload(&self) -> bool;
    fn has_drag_out(&self) -> bool;
    fn has_menu(&self) -> bool;
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_select_with(&self, s: StateAccess<'_>, id: &str, cause: TreeSelectCause, tx: &mut Tx);
    fn on_toggle(&self, s: StateAccess<'_>, id: &str, open: bool, tx: &mut Tx);
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn drag_payload(&self, s: StateRef<'_>, id: &str) -> Option<DragPayload>;
    fn drag_out(&self, s: StateRef<'_>, id: &str) -> Option<DragItem>;
    fn on_menu(&self, s: StateAccess<'_>, id: &str, press: PointerPress, tx: &mut Tx);
}

const _: Option<&dyn TreeRowOps> = None;

struct TypedTreeRows<S, T> {
    get: GetFn<S, T>, get_mut: GetMutFn<S, T>, label: LabelFn<T>, row: Option<RowFn<T>>, row_el: Option<RowElFn<S, T>>,
    on_select: Option<IdFn<S>>, on_select_with: Option<SelectWithFn<S>>, on_open: Option<IdFn<S>>, open_on_click: bool,
    on_toggle: Option<ToggleFn<S>>, on_menu: Option<MenuFn<S>>, has_bg_menu: bool,
    on_drag_payload: Option<DragPayloadFn<S>>, drag_out: Option<DragOutFn<S>>,
    checkboxes: Option<(CheckGetFn<S>, CheckSetFn<S>)>, edit_hooks: EditHooks<S, T>,
}

impl<S: 'static, T: 'static> TreeRowOps for TypedTreeRows<S, T> {
    fn assert_state(&self, s: StateAccess<'_>) { s.downcast::<S>(); }
    fn meta_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut TreeState { &mut (self.get_mut)(s.downcast::<S>()).meta }
    fn row_key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str> {
        Cow::Borrowed((self.get)(s.downcast::<S>()).meta.visible_id(i).unwrap_or_default())
    }
    fn with_row(&self, s: StateRef<'_>, i: usize, finish: &dyn Fn(&TreeState, &TreeRow<'_>, TreeItem) -> El) -> El {
        let st = s.downcast::<S>();
        let m = (self.get)(st);
        let Some((data, r)) = m.row(i) else { return el() };
        let item = match &self.row { Some(f) => f(data, &r), None => TreeItem::new((self.label)(data)) };
        let e = finish(&m.meta, &r, item);
        match &self.row_el { Some(f) => f(st, data, &r, e), None => e }
    }
    fn has_checkboxes(&self) -> bool { self.checkboxes.is_some() }
    fn checkbox_get(&self, s: StateRef<'_>, id: &str) -> Option<bool> {
        self.checkboxes.as_ref().and_then(|(get_chk, _)| get_chk(s.downcast::<S>(), id))
    }
    fn bind_checkbox_toggle(&self, cb: Checkbox, id: Rc<str>) -> Checkbox {
        let Some((get_chk, set_chk)) = self.checkboxes.clone() else { return cb };
        cb.on_toggle_tx(move |s: &mut S, tx: &mut Tx| {
            let next = get_chk(s, &id) != Some(true);
            set_chk(s, &id, next, tx);
        })
    }
    fn build_editor(&self, row_id: &str, edit_snapshot: &TextEdit, item_label: &str, style: &TreeStyle, kit: &Kit) -> El {
        build_inline_editor(row_id, edit_snapshot, item_label, style, kit, self.edit_hooks.clone())
    }
    fn open_on_click(&self) -> bool { self.open_on_click }
    fn has_bg_menu(&self) -> bool { self.has_bg_menu }
    fn has_on_open(&self) -> bool { self.on_open.is_some() }
    fn has_drag_payload(&self) -> bool { self.on_drag_payload.is_some() }
    fn has_drag_out(&self) -> bool { self.drag_out.is_some() }
    fn has_menu(&self) -> bool { self.on_menu.is_some() }
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.on_select { f(s.downcast::<S>(), id, tx); }
    }
    fn on_select_with(&self, s: StateAccess<'_>, id: &str, cause: TreeSelectCause, tx: &mut Tx) {
        if let Some(f) = &self.on_select_with { f(s.downcast::<S>(), id, cause, tx); }
    }
    fn on_toggle(&self, s: StateAccess<'_>, id: &str, open: bool, tx: &mut Tx) {
        if let Some(f) = &self.on_toggle { f(s.downcast::<S>(), id, open, tx); }
    }
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.on_open { f(s.downcast::<S>(), id, tx); }
    }
    fn drag_payload(&self, s: StateRef<'_>, id: &str) -> Option<DragPayload> {
        self.on_drag_payload.as_ref().and_then(|f| f(s.downcast::<S>(), id))
    }
    fn drag_out(&self, s: StateRef<'_>, id: &str) -> Option<DragItem> {
        self.drag_out.as_ref().and_then(|f| f(s.downcast::<S>(), id))
    }
    fn on_menu(&self, s: StateAccess<'_>, id: &str, press: PointerPress, tx: &mut Tx) {
        if let Some(f) = &self.on_menu { f(s.downcast::<S>(), id, press, tx); }
    }
}

fn pin_row_key<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F { f }

fn swallow_secondary(e: El, ops: &Rc<dyn TreeRowOps>) -> El {
    let ops = Rc::clone(ops);
    e.on_secondary_press_local_handler(PointerHandler::from_erased(move |s, _, tx| {
        ops.assert_state(s);
        tx.live_only();
    }))
}

#[inline(never)]
fn handle_tree_row_press(
    ops: &dyn TreeRowOps,
    mut s: StateAccess<'_>,
    id: &str,
    openable: bool,
    is_branch: bool,
    tx: &mut Tx,
) {
    let (plain, toggled) = ops.meta_mut(s.reborrow()).click_row_outcome(id, openable, tx.mods());
    ops.on_select(s.reborrow(), id, tx);
    ops.on_select_with(s.reborrow(), id, TreeSelectCause::Pointer, tx);
    if let Some(open) = toggled { ops.on_toggle(s.reborrow(), id, open, tx); }
    if ops.open_on_click() && plain && !is_branch { ops.on_open(s, id, tx); }
}

#[inline(never)]
fn finish_tree_row(
    ops: &Rc<dyn TreeRowOps>,
    s: StateRef<'_>,
    cfg: &TreeRowConfig,
    m: &TreeState,
    r: &TreeRow<'_>,
    mut item: TreeItem,
) -> El {
    let id: Rc<str> = Rc::from(r.id);
    let (openable, is_disabled, is_branch) = (r.expanded.is_some(), r.is_disabled(), r.is_branch());
    let check_state = if ops.has_checkboxes() {
        let state = ops.checkbox_get(s, &id);
        let mut cb = Checkbox::new(state == Some(true)).indeterminate(state.is_none()).disabled(is_disabled);
        if !is_disabled { cb = ops.bind_checkbox_toggle(cb, Rc::clone(&id)); }
        let checkbox = cb
            .build_with_tokens(cfg.checkbox_tokens)
            .key("checkbox")
            .focusable(false)
            .preserve_focus_on_press(true)
            .a11y_hidden();
        item = item.prepend_leading(checkbox, cfg.style.gap);
        Some(state)
    } else {
        None
    };
    let editing_editor = if r.is_editing() { m.editor() } else { None };
    let mut e = if let (Some(edit_snapshot), Some(kit)) = (editing_editor, cfg.edit_kit.as_deref()) {
        let editor_el = ops.build_editor(&id, edit_snapshot, item.label_str(), &cfg.style, kit);
        item.build_editing_with_tokens(cfg.row_tokens, r, &cfg.style, editor_el).key(r.id)
    } else {
        item.build_with_tokens(cfg.row_tokens, r, &cfg.style).key(r.id)
    };
    if let Some(state) = check_state {
        e = match state { Some(on) => e.checked(on), None => e.checked_mixed() };
    }
    if is_disabled {
        e = e.disabled(true);
    } else if editing_editor.is_some() {
        // Outer editing row skips click/double-press/drag/row-menu, preserves editor focus
        // if the user clicks the row's own indent/icon margin, and swallows secondary
        // presses so they never leak through to `on_background_menu`.
        e = e.preserve_focus_on_press(true);
        if ops.has_bg_menu() { e = swallow_secondary(e, ops); }
    } else {
        // A click selects the row (Shift extends and Cmd toggles, in a multi-select tree);
        // on a folder it also opens or closes it, and with `open_on_click` a plain leaf
        // click invokes `on_open` once.
        let (press_ops, pick) = (Rc::clone(ops), Rc::clone(&id));
        e = e.on_press(TxHandler::from_erased(move |s, tx| {
            handle_tree_row_press(press_ops.as_ref(), s, &pick, openable, is_branch, tx);
        }));
        if !is_branch && !ops.open_on_click() && ops.has_on_open() {
            let (open_ops, target) = (Rc::clone(ops), Rc::clone(&id));
            e = e.on_double_press(TxHandler::from_erased(move |s, tx| open_ops.on_open(s, &target, tx)));
        }
        if ops.has_drag_payload() {
            let (drag_ops, drag_id) = (Rc::clone(ops), Rc::clone(&id));
            e = e.on_drag_payload_handler(DragPayloadHandler::from_erased(move |s| drag_ops.drag_payload(s, &drag_id)));
        }
        if ops.has_drag_out() {
            let (drag_ops, drag_id) = (Rc::clone(ops), Rc::clone(&id));
            e = e.drag_out_handler(move |s| drag_ops.drag_out(s, &drag_id));
        }
        if ops.has_menu() {
            let menu_ops = Rc::clone(ops);
            e = e.on_secondary_press_local_handler(PointerHandler::from_erased(move |s, p, tx| {
                menu_ops.on_menu(s, &id, p.window(), tx);
            }));
        } else if ops.has_bg_menu() {
            e = swallow_secondary(e, ops);
        }
    }
    e
}

#[inline(never)]
fn bind_virtual_rows_inner(rows: El, count: usize, cfg: TreeRowConfig, ops: Rc<dyn TreeRowOps>) -> El {
    let row_height = cfg.style.row_height;
    let key_ops = Rc::clone(&ops);
    rows.virtual_rows_erased(
        count,
        row_height,
        pin_row_key(move |s, i| key_ops.row_key(s, i)),
        move |s, i| ops.with_row(s, i, &|m, r, item| finish_tree_row(&ops, s, &cfg, m, r, item)),
    )
}

struct KeyNavResult {
    outcome: TreeKey,
    moved: Option<String>,
    toggled: Option<(String, bool)>,
}

trait TreeKeyOps: 'static {
    fn meta<'a>(&self, s: StateRef<'a>) -> &'a TreeState;
    fn meta_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut TreeState;
    fn handle_model_key(&self, s: StateAccess<'_>, rtl: bool, ev: &KeyEvent, tx: &mut Tx) -> KeyNavResult;
    fn has_checkboxes(&self) -> bool;
    fn toggle_checkbox(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_rename_cancel(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
    fn on_select_with(&self, s: StateAccess<'_>, id: &str, cause: TreeSelectCause, tx: &mut Tx);
    fn on_toggle(&self, s: StateAccess<'_>, id: &str, open: bool, tx: &mut Tx);
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx);
}

const _: Option<&dyn TreeKeyOps> = None;

struct TypedTreeKey<S, T> {
    get: GetFn<S, T>, get_mut: GetMutFn<S, T>, label: LabelFn<T>,
    on_select: Option<IdFn<S>>, on_select_with: Option<SelectWithFn<S>>, on_open: Option<IdFn<S>>,
    on_toggle: Option<ToggleFn<S>>, on_rename_cancel: Option<IdFn<S>>,
    checkboxes: Option<(CheckGetFn<S>, CheckSetFn<S>)>,
}

impl<S: 'static, T: 'static> TreeKeyOps for TypedTreeKey<S, T> {
    fn meta<'a>(&self, s: StateRef<'a>) -> &'a TreeState { &(self.get)(s.downcast::<S>()).meta }
    fn meta_mut<'a>(&self, s: StateAccess<'a>) -> &'a mut TreeState { &mut (self.get_mut)(s.downcast::<S>()).meta }
    fn handle_model_key(&self, s: StateAccess<'_>, rtl: bool, ev: &KeyEvent, tx: &mut Tx) -> KeyNavResult {
        let m = (self.get_mut)(s.downcast::<S>());
        let (data, label) = (&m.data, &self.label);
        apply_model_key(&mut m.meta, rtl, ev, &|i| label(&data[i]), tx)
    }
    fn has_checkboxes(&self) -> bool { self.checkboxes.is_some() }
    fn toggle_checkbox(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some((get_chk, set_chk)) = &self.checkboxes {
            let st = s.downcast::<S>();
            let next = get_chk(st, id) != Some(true);
            set_chk(st, id, next, tx);
        }
    }
    fn on_rename_cancel(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.on_rename_cancel { f(s.downcast::<S>(), id, tx); }
    }
    fn on_select(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.on_select { f(s.downcast::<S>(), id, tx); }
    }
    fn on_select_with(&self, s: StateAccess<'_>, id: &str, cause: TreeSelectCause, tx: &mut Tx) {
        if let Some(f) = &self.on_select_with { f(s.downcast::<S>(), id, cause, tx); }
    }
    fn on_toggle(&self, s: StateAccess<'_>, id: &str, open: bool, tx: &mut Tx) {
        if let Some(f) = &self.on_toggle { f(s.downcast::<S>(), id, open, tx); }
    }
    fn on_open(&self, s: StateAccess<'_>, id: &str, tx: &mut Tx) {
        if let Some(f) = &self.on_open { f(s.downcast::<S>(), id, tx); }
    }
}

#[inline(never)]
fn apply_model_key<'a>(
    meta: &mut TreeState,
    rtl: bool,
    ev: &KeyEvent,
    label: &dyn Fn(usize) -> &'a str,
    tx: &mut Tx,
) -> KeyNavResult {
    meta.set_right_to_left(rtl);
    let before = meta.cursor_index();
    let before_open = before.map(|c| meta.open(c));
    let outcome = meta.handle_key(ev, label, tx);
    let moved = (before != meta.cursor_index()).then(|| meta.cursor().map(str::to_owned)).flatten();
    let toggled = before.and_then(|c| {
        let now = meta.open(c);
        (before_open != Some(now)).then(|| (meta.id_of(c).to_owned(), now))
    });
    KeyNavResult { outcome, moved, toggled }
}

#[inline(never)]
fn handle_tree_root_key(ops: &dyn TreeKeyOps, mut s: StateAccess<'_>, rtl: bool, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let editing_visible = {
        let m = ops.meta(s.as_state_ref());
        m.editing().is_some_and(|id| m.visible_row(id).is_some())
    };
    if editing_visible {
        if !tx.text_focused()
            && ev.key == Key::Escape
            && ev.mods == rune::Mods::NONE
            && let Some(id) = ops.meta_mut(s.reborrow()).cancel_edit()
        {
            ops.on_rename_cancel(s, &id, tx);
            return true;
        }
        return false;
    }
    if ops.has_checkboxes()
        && matches!(&ev.key, Key::Text(t) if t == " ")
        && allows_list_mods(ev.mods)
        && !ev.mods.cmd
    {
        let cursor = {
            let m = ops.meta_mut(s.reborrow());
            m.cursor().filter(|id| m.visible_row(id).is_some()).map(str::to_owned)
        };
        let Some(id) = cursor else { return false };
        if ops.meta(s.as_state_ref()).is_disabled(&id) || tx.key_repeat() { return true; }
        ops.toggle_checkbox(s, &id, tx);
        return true;
    }
    let nav = ops.handle_model_key(s.reborrow(), rtl, ev, tx);
    match nav.outcome {
        TreeKey::Ignored => false,
        TreeKey::Handled => {
            if let Some(id) = nav.moved.as_deref() {
                ops.on_select(s.reborrow(), id, tx);
                ops.on_select_with(s.reborrow(), id, TreeSelectCause::Keyboard, tx);
            }
            if let Some((id, open)) = nav.toggled { ops.on_toggle(s, &id, open, tx); }
            true
        }
        TreeKey::Open(id) => { ops.on_open(s, &id, tx); true }
    }
}

#[inline(never)]
fn bind_root_key_inner(root: El, rtl: bool, ops: Rc<dyn TreeKeyOps>) -> El {
    root.on_key_handler(KeyHandler::from_erased(move |s, ev, tx| handle_tree_root_key(ops.as_ref(), s, rtl, ev, tx)))
}

#[derive(Default)]
struct TreeCore {
    style: Option<TreeStyle>,
    name: Option<String>,
    rtl: bool,
    scroll_bar: ViewportScrollBar,
}

impl TreeCore {
    fn build(
        self,
        tree_key: String,
        count: usize,
        visible_version: u64,
        cursor: Option<String>,
        editing_id: Option<String>,
        k: &Kit,
        bind: &dyn TreeBind,
    ) -> El {
        let style = self.style.unwrap_or_else(|| TreeStyle::from_kit(k));
        let edit_kit = editing_id.is_some().then(|| Rc::new(k.clone()));
        let rows = bind
            .bind_virtual_rows(
                &tree_key,
                col().key("rows").w_full().growth(GrowthSpec::default()),
                count,
                style,
                TreeRowTokens::from_kit(k),
                crate::controls::checkbox::CheckboxTokens::from_kit(k),
                edit_kit,
            )
            .virtual_rows_version(visible_version);
        let mut viewport = bind
            .bind_viewport_layout(
                col().key("viewport").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }),
                style.row_height,
            )
            .child(rows);
        if count > 0 {
            // Attach before `ScrollBar::scroll_bar_styled` so `"scroll-bar"` sits outside.
            viewport = bind.bind_background_menu(viewport);
        }
        let viewport = match self.scroll_bar.resolve(k) {
            Some(bar) => crate::ScrollBar::scroll_bar_styled(viewport, bar),
            None => viewport,
        };
        let edit_focus = editing_id.map(|id| {
            let sentinel = el()
                .key(format!("{tree_key}-edit-focus-{id}"))
                .absolute(0.0, 0.0)
                .size(0.0, 0.0)
                .a11y_hidden()
                .inert();
            bind.bind_edit_focus(sentinel, tree_key.clone(), id)
        });
        // Focus stays on the tree; the row under the cursor is what a screen reader follows.
        let mut root = rune_headless::tree::aria_tree(
            col().key(tree_key),
            self.name.as_deref(),
            false,
            cursor.as_deref(),
        )
        .w_full();
        if count == 0 {
            root = bind.bind_background_menu(root);
        }
        if style.guides_hover.is_some() {
            root = k.apply_hover_motion(root.hover_group());
        }
        let mut root = bind.bind_root_key(root, self.rtl).child(viewport);
        if let Some(sentinel) = edit_focus {
            root = root.child(sentinel);
        }
        root
    }
}

/// A virtualised tree over a [`TreeModel`] in the app's state `S`.
///
/// Inside a `Sidebar`, pass the built tree to `Sidebar::body` (or mount it
/// directly in `shell::SplitView::sidebar`) instead of `Sidebar::child`, whose
/// outer scroll column collapses the tree's viewport.
pub struct Tree<S, T> {
    core: TreeCore,
    handlers: TreeHandlers<S, T>,
}

impl<S: 'static, T: 'static> Tree<S, T> {
    /// `get` and `get_mut` find the model in the state; `label` names a node (rows show it, and
    /// typing jumps by it).
    pub fn new(
        get: impl for<'a> Fn(&'a S) -> &'a TreeModel<T> + 'static,
        get_mut: impl for<'a> Fn(&'a mut S) -> &'a mut TreeModel<T> + 'static,
        label: impl for<'a> Fn(&'a T) -> &'a str + 'static,
    ) -> Self {
        Tree {
            core: TreeCore::default(),
            handlers: TreeHandlers {
                get: Rc::new(get), get_mut: Rc::new(get_mut), label: Rc::new(label),
                row: None, row_el: None, on_select: None, on_select_with: None, on_open: None,
                open_on_click: false, on_toggle: None, on_menu: None, on_background_menu: None,
                on_drag_payload: None, drag_out: None, on_rename: None, on_rename_cancel: None,
                rename_label: None, checkboxes: None,
            },
        }
    }
    scroll_bar_setters!(core.scroll_bar);
    builder_setters! {
        /// What each row shows; by default its label alone.
        [rc] row(f: impl for<'a> Fn(&T, &TreeRow<'a>) -> TreeItem + 'static) => handlers.row;
        /// Decorates each built row [`El`] after the tree wires its key and standard handlers
        /// (for example to attach drop targets, drag previews, tooltips, or drop outlines).
        /// Inspect [`TreeRow::is_editing`] to vary decorations while a row is being renamed.
        [rc] row_el(f: impl for<'a> Fn(&S, &T, &TreeRow<'a>, El) -> El + 'static) => handlers.row_el;
        /// The cursor moved to `id`, by click or key: a diff view can follow it.
        [rc] on_select(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_select;
        /// Like [`Self::on_select`], also reporting whether the selection came from a pointer
        /// click or keyboard navigation ([`TreeSelectCause`]).
        [rc] on_select_with(f: impl Fn(&mut S, &str, TreeSelectCause, &mut Tx) + 'static) => handlers.on_select_with;
        /// A leaf row was opened: double-clicked (or single-clicked with [`Self::open_on_click`]),
        /// or Return or Space pressed on it.
        [rc] on_open(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_open;
        /// Single-clicking a leaf row invokes [`Self::on_open`] once (and disables double-click
        /// opening on leaves so a double-click does not triple-fire). Folder clicks still toggle
        /// expansion and `Shift`/`Cmd` multi-select clicks never invoke `on_open`.
        [set] open_on_click(on: bool) => handlers.open_on_click;
        /// A branch was opened (`open == true`) or closed (`open == false`) by click, keyboard, or an
        /// assistive `Expand` / `Collapse` action, after the model's expanded state has updated. Use
        /// this to lazily insert children under a branch added with [`TreeModel::insert_branch`].
        ///
        /// ```
        /// # use rune_kit_core::{Kit, Tree, TreeModel};
        /// # struct FileNode(String);
        /// # impl FileNode { fn label(&self) -> &str { &self.0 } }
        /// # struct App { files: TreeModel<FileNode> }
        /// # impl App { fn load_dir(&mut self, _: &str) {} }
        /// # let s = &App { files: TreeModel::new() };
        /// # let kit = Kit::neutral(true);
        /// # let _ =
        /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
        ///     .on_toggle(|s: &mut App, id, open, _| {
        ///         if open && !s.files.has_children(id) {
        ///             s.load_dir(id);
        ///         }
        ///     })
        ///     .build(s, &kit)
        /// # ;
        /// ```
        [rc] on_toggle(f: impl Fn(&mut S, &str, bool, &mut Tx) + 'static) => handlers.on_toggle;
        /// A row's context menu was asked for: a secondary press on it, the Menu key or Shift+F10
        /// on the cursor row, or an assistive `ShowContextMenu` action on it. `point` is in window
        /// points; store it with the id and build a `context_menu` there.
        ///
        /// ```
        /// # use rune::PointerPress;
        /// # use rune_kit_core::{FileNode, Kit, Tree, TreeModel};
        /// # struct App { files: TreeModel<FileNode<()>>, menu: Option<(String, PointerPress)> }
        /// # let s = &App { files: TreeModel::new(), menu: None };
        /// # let kit = Kit::neutral(true);
        /// # let _ =
        /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
        ///     .on_menu(|s: &mut App, id, point, _| s.menu = Some((id.to_owned(), point)))
        ///     .build(s, &kit)
        /// # ;
        /// ```
        [rc] on_menu(f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) => handlers.on_menu;
        /// The tree's empty-space context menu was asked for: a secondary press inside the
        /// viewport below the last row (never on a row or on the scroll bar), or anywhere inside
        /// an empty tree (including Menu / Shift+F10 when focused).
        [rc] on_background_menu(f: impl Fn(&mut S, PointerPress, &mut Tx) + 'static) => handlers.on_background_menu;
        /// Makes non-editing rows in-app drag sources ([`El::on_drag_payload`]). Return
        /// `Some(payload)` to start dragging row `id`, or `None` to leave the press as a click.
        [rc] on_drag_payload(f: impl Fn(&S, &str) -> Option<DragPayload> + 'static) => handlers.on_drag_payload;
        /// Makes non-editing rows OS drag-out sources ([`El::drag_out`]). Return `Some(item)` to
        /// drag row `id` out of the window into another app.
        [rc] drag_out(f: impl Fn(&S, &str) -> Option<DragItem> + 'static) => handlers.drag_out;
        /// An inline rename started with [`TreeModel::begin_edit`] or
        /// [`TreeModel::begin_edit_stem`] was committed via `Enter` or focus loss. Receives
        /// `(state, id, new_name, tx)`. Call `begin_edit` again inside the callback to keep the
        /// row in edit mode on validation failure.
        [rc] on_rename(f: impl Fn(&mut S, &str, &str, &mut Tx) + 'static) => handlers.on_rename;
        /// An inline rename was cancelled via plain `Escape`. Receives `(state, id, tx)` and never
        /// invokes [`Self::on_rename`].
        [rc] on_rename_cancel(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_rename_cancel;
        /// Formats the accessible name of the inline-rename text field from the row's label.
        /// Defaults to `"Rename {label}"`.
        [rc] rename_label(f: impl Fn(&str) -> String + 'static) => handlers.rename_label;
        [some] style(s: TreeStyle) => core.style;
        /// The tree's accessibility label ("Files").
        [some_into] name(n: impl Into<String>) => core.name;
        /// It lies in a right-to-left window: Left opens a folder and Right closes it
        /// ([`TreeModel::set_right_to_left`]).
        [set] right_to_left(on: bool) => core.rtl;
    }
    /// Draws a [`Checkbox`] as each row's leading element, reports its checked state (`checked`,
    /// `unchecked` or `mixed`) on each `treeitem` in the accessibility tree, and makes Space
    /// toggle the focused row's checkbox while Return keeps opening or toggling the row.
    ///
    /// `get` returns `Some(true)` when checked, `Some(false)` when unchecked, and `None` when
    /// indeterminate (partly checked). `set` receives the row id and the next boolean value
    /// (`false` from `Some(true)`, `true` from `Some(false)` or `None`); propagating a parent's
    /// state to its children stays the app's decision.
    ///
    /// ```
    /// # use std::collections::HashSet;
    /// # use rune_kit_core::{FileNode, Kit, Tree, TreeModel};
    /// # struct App { files: TreeModel<FileNode<()>>, checked: HashSet<String> }
    /// # let s = &App { files: TreeModel::new(), checked: HashSet::new() };
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
    ///     .checkboxes(
    ///         |s: &App, id: &str| Some(s.checked.contains(id)),
    ///         |s: &mut App, id: &str, on: bool, _| {
    ///             if on { s.checked.insert(id.to_owned()); } else { s.checked.remove(id); }
    ///         },
    ///     )
    ///     .build(s, &kit)
    /// # ;
    /// ```
    pub fn checkboxes(
        mut self,
        get: impl Fn(&S, &str) -> Option<bool> + 'static,
        set: impl Fn(&mut S, &str, bool, &mut Tx) + 'static,
    ) -> Self {
        self.handlers.checkboxes = Some((Rc::new(get), Rc::new(set)));
        self
    }

    /// The tree, filling the height its parent gives it (set one with `.h(..)`, `.grow(..)`,
    /// or `Sidebar::body`).
    pub fn build(self, s: &S, k: &Kit) -> El {
        let model = (self.handlers.get)(s);
        let (key, count, visible_version, cursor, editing_id) = (
            model.meta.key_str().to_owned(),
            model.visible_len(),
            model.meta.visible_version(),
            model.cursor().map(str::to_owned),
            model.editing().map(str::to_owned),
        );
        self.core.build(key, count, visible_version, cursor, editing_id, k, &self.handlers)
    }
}