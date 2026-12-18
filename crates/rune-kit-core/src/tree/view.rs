use std::borrow::Cow;
use std::rc::Rc;

use rune::{DragItem, DragPayload, El, GrowthSpec, Key, KeyEvent, PointerPress, ScrollSpec, Tx, col, el};

use crate::containers::table::{ViewportScrollBar, scroll_bar_setters};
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
        let (get_key, get, get_mut, label) = (self.get.clone(), self.get.clone(), self.get_mut.clone(), self.label.clone());
        let (row_fn, row_el, sel, sel_with, open, toggle, menu) = (
            self.row.clone(),
            self.row_el.clone(),
            self.on_select.clone(),
            self.on_select_with.clone(),
            self.on_open.clone(),
            self.on_toggle.clone(),
            self.on_menu.clone(),
        );
        let (drag_payload, drag_out, checkboxes) = (
            self.on_drag_payload.clone(),
            self.drag_out.clone(),
            self.checkboxes.clone(),
        );
        let open_on_click = self.open_on_click;
        let has_bg_menu = self.on_background_menu.is_some();
        let edit_hooks = EditHooks {
            tree_key: tree_key.to_owned(),
            get_mut: self.get_mut.clone(),
            on_rename: self.on_rename.clone(),
            on_rename_cancel: self.on_rename_cancel.clone(),
        };
        let build_row = move |s: &S, i: usize| -> El {
            let m = get(s);
            let Some((data, r)) = m.row(i) else { return el() };
            let mut item = match &row_fn {
                Some(f) => f(data, &r),
                None => TreeItem::new(label(data)),
            };
            let id = r.id.to_owned();
            let openable = r.expanded.is_some();
            let is_branch = m.is_branch(&id);
            let is_disabled = r.is_disabled();
            let check_state = if let Some((get_chk, set_chk)) = &checkboxes {
                let state = get_chk(s, &id);
                let mut cb_builder = Checkbox::new(state == Some(true))
                    .indeterminate(state.is_none())
                    .disabled(is_disabled);
                if !is_disabled {
                    let (pick, get_chk, set_chk) = (id.clone(), get_chk.clone(), set_chk.clone());
                    cb_builder = cb_builder.on_toggle_tx(move |s: &mut S, tx: &mut Tx| {
                        let next = get_chk(s, &pick) != Some(true);
                        set_chk(s, &pick, next, tx);
                    });
                }
                let checkbox = cb_builder
                    .build_with_tokens(checkbox_tokens)
                    .key("checkbox")
                    .focusable(false)
                    .preserve_focus_on_press(true)
                    .a11y_hidden();
                item = item.prepend_leading(checkbox, style.gap);
                Some(state)
            } else {
                None
            };
            let editing_editor = if r.is_editing() { m.editor() } else { None };
            let mut e = if let (Some(edit_snapshot), Some(kit)) = (editing_editor, edit_kit.as_deref()) {
                let editor_el = build_inline_editor(&id, edit_snapshot, item.label_str(), &style, kit, edit_hooks.clone());
                item.build_editing_with_tokens(row_tokens, &r, &style, editor_el).key(r.id)
            } else {
                item.build_with_tokens(row_tokens, &r, &style).key(r.id)
            };
            if let Some(state) = check_state {
                e = match state {
                    Some(on) => e.checked(on),
                    None => e.checked_mixed(),
                };
            }
            if is_disabled {
                e = e.disabled(true);
            } else if editing_editor.is_some() {
                // Outer editing row skips click/double-press/drag/row-menu, preserves editor focus
                // if the user clicks the row's own indent/icon margin, and swallows secondary
                // presses so they never leak through to `on_background_menu`.
                e = e.preserve_focus_on_press(true);
                if has_bg_menu {
                    e = e.on_secondary_press(|_: &mut S, _, tx: &mut Tx| tx.live_only());
                }
            } else {
                // A click selects the row (Shift extends and Cmd toggles, in a multi-select tree);
                // on a folder it also opens or closes it, and with `open_on_click` a plain leaf
                // click invokes `on_open` once.
                let (pick, sel, sel_with, toggle, open_cb, get_mut) = (
                    id.clone(),
                    sel.clone(),
                    sel_with.clone(),
                    toggle.clone(),
                    open.clone(),
                    get_mut.clone(),
                );
                e = e.on_press(move |s: &mut S, tx: &mut Tx| {
                    let (plain, toggled) = get_mut(s).meta.click_row_outcome(&pick, openable, tx.mods());
                    if let Some(f) = &sel { f(s, &pick, tx); }
                    if let Some(f) = &sel_with { f(s, &pick, TreeSelectCause::Pointer, tx); }
                    if let (Some(f), Some(open)) = (&toggle, toggled) { f(s, &pick, open, tx); }
                    if open_on_click && plain && !is_branch
                        && let Some(f) = &open_cb
                    {
                        f(s, &pick, tx);
                    }
                });
                if !is_branch && !open_on_click && let Some(f) = open.clone() {
                    let target = id.clone();
                    e = e.on_double_press(move |s: &mut S, tx: &mut Tx| f(s, &target, tx));
                }
                if let Some(f) = drag_payload.clone() {
                    let drag_id = id.clone();
                    e = e.on_drag_payload(move |s: &S| f(s, &drag_id));
                }
                if let Some(f) = drag_out.clone() {
                    let drag_id = id.clone();
                    e = e.drag_out(move |s: &S| f(s, &drag_id));
                }
                if let Some(f) = menu.clone() {
                    e = e.on_secondary_press(move |s: &mut S, p: PointerPress, tx: &mut Tx| f(s, &id, p, tx));
                } else if has_bg_menu {
                    e = e.on_secondary_press(|_: &mut S, _, tx: &mut Tx| tx.live_only());
                }
            }
            if let Some(decorate) = &row_el {
                e = decorate(s, data, &r, e);
            }
            e
        };
        rows.virtual_rows(
            count,
            style.row_height,
            move |s: &S, i| Cow::Borrowed(get_key(s).visible_id(i).unwrap_or_default()),
            build_row,
        )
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
        let (get, get_mut, label) = (self.get.clone(), self.get_mut.clone(), self.label.clone());
        let (on_select, on_select_with, on_open, on_toggle, on_rename_cancel, checkboxes) = (
            self.on_select.clone(),
            self.on_select_with.clone(),
            self.on_open.clone(),
            self.on_toggle.clone(),
            self.on_rename_cancel.clone(),
            self.checkboxes.clone(),
        );
        root.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
            let editing_visible = {
                let m = get(s);
                m.editing().is_some_and(|id| m.visible_row(id).is_some())
            };
            if editing_visible {
                if !tx.text_focused()
                    && ev.key == Key::Escape
                    && ev.mods == rune::Mods::NONE
                    && let Some(id) = get_mut(s).cancel_edit()
                {
                    if let Some(f) = &on_rename_cancel {
                        f(s, &id, tx);
                    }
                    return true;
                }
                return false;
            }
            if let Some((get_chk, set_chk)) = &checkboxes
                && matches!(&ev.key, Key::Text(t) if t == " ")
                && allows_list_mods(ev.mods)
                && !ev.mods.cmd
            {
                let cursor = {
                    let m = get_mut(s);
                    m.cursor().filter(|id| m.visible_row(id).is_some()).map(str::to_owned)
                };
                let Some(id) = cursor else { return false };
                if get(s).is_disabled(&id) || tx.key_repeat() {
                    return true;
                }
                let next = get_chk(s, &id) != Some(true);
                set_chk(s, &id, next, tx);
                return true;
            }
            let m = get_mut(s);
            m.set_right_to_left(rtl);
            let before = m.meta.cursor_index();
            let before_open = before.map(|c| m.meta.open(c));
            let out = m.handle_key(ev, |t| label(t), tx);
            let moved = (before != m.meta.cursor_index()).then(|| m.cursor().map(str::to_owned)).flatten();
            let toggled = before.and_then(|c| {
                let now = m.meta.open(c);
                (before_open != Some(now)).then(|| (m.meta.id_of(c).to_owned(), now))
            });
            match out {
                TreeKey::Ignored => false,
                TreeKey::Handled => {
                    if let Some(id) = moved.as_deref() {
                        if let Some(f) = &on_select { f(s, id, tx); }
                        if let Some(f) = &on_select_with { f(s, id, TreeSelectCause::Keyboard, tx); }
                    }
                    if let (Some(f), Some((id, open))) = (&on_toggle, toggled) { f(s, &id, open, tx); }
                    true
                }
                TreeKey::Open(id) => {
                    if let Some(f) = &on_open { f(s, &id, tx); }
                    true
                }
            }
        })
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
/// Inside a [`crate::Sidebar`], pass the built tree to [`crate::Sidebar::body`] (or mount it
/// directly in [`crate::shell::SplitView::sidebar`]) instead of [`crate::Sidebar::child`], whose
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
                checkboxes: None,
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
        /// points; store it with the id and build a [`crate::context_menu`] there.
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
    /// or [`crate::Sidebar::body`]).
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