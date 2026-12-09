use std::borrow::Cow;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;

use rune::{Color, El, GrowthSpec, Icon, Key, KeyEvent, PointerPress, ScrollSpec, Span, TextStyle, Tx, TxHandler, col, el, icon, rich, row, text};

use crate::list_nav::allows_list_mods;
use crate::{Checkbox, Kit, ScrollBarStyle};

use super::{FileNode, TreeKey, TreeModel, TreeRow};

/// What a standard tree row shows after its indent and chevron: an optional leading element
/// (such as a checkbox), an icon, a label and trailing content (change counts, a status dot, a
/// badge, or any element).
pub struct TreeItem {
    label: String,
    leading: Option<El>,
    icon: Option<&'static Icon>,
    icon_color: Option<Color>,
    label_color: Option<Color>,
    highlight: Option<String>,
    changes: Option<(u32, u32)>,
    dot: Option<Color>,
    badge: Option<String>,
    trailing: Vec<El>,
}

impl TreeItem {
    pub fn new(label: impl Into<String>) -> TreeItem {
        TreeItem {
            label: label.into(),
            leading: None,
            icon: None,
            icon_color: None,
            label_color: None,
            highlight: None,
            changes: None,
            dot: None,
            badge: None,
            trailing: Vec::new(),
        }
    }
    /// A file tree's row: the node's name and its folder or file icon ([`super::file_icon`]). A
    /// tree styled [`TreeStyle::chevron_only_folders`] leaves the folder icon out.
    pub fn file<D>(node: &FileNode<D>, row: &TreeRow) -> TreeItem {
        TreeItem::new(node.name.clone()).icon(node.icon(row.expanded == Some(true)))
    }
    /// An element placed between the disclosure chevron and the icon (or label when there is no
    /// icon), vertically centred and indented with the row. Presses on it go to the leading
    /// element only and never select, open or toggle the row.
    ///
    /// ```
    /// # use rune_kit::{Checkbox, Kit, TreeItem};
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// TreeItem::new("src")
    ///     .leading(Checkbox::new(true).build(&kit))
    /// # ;
    /// ```
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Some(e);
        self
    }
    fn prepend_leading(mut self, e: El, gap: f32) -> Self {
        self.leading = Some(match self.leading.take() {
            Some(rest) => row().role("none").gap(gap).center_y().child(e).child(rest),
            None => e,
        });
        self
    }
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }
    pub fn icon_color(mut self, c: Color) -> Self {
        self.icon_color = Some(c);
        self
    }
    /// The label's colour (the theme's text colour by default): dimmed for an ignored file, say.
    pub fn label_color(mut self, c: Color) -> Self {
        self.label_color = Some(c);
        self
    }
    /// Marks the first case-insensitive occurrence of `query` in the label, as a search does.
    pub fn highlight(mut self, query: impl Into<String>) -> Self {
        let q = query.into();
        self.highlight = (!q.is_empty()).then_some(q);
        self
    }
    /// Lines added and removed, as `+12 −3` (a zero side is left out; both zero shows nothing).
    pub fn changes(mut self, added: u32, removed: u32) -> Self {
        self.changes = (added > 0 || removed > 0).then_some((added, removed));
        self
    }
    /// A small status dot at the end of the row.
    pub fn dot(mut self, c: Color) -> Self {
        self.dot = Some(c);
        self
    }
    /// A short status letter or count at the end of the row (`M`, `3`).
    pub fn badge(mut self, b: impl Into<String>) -> Self {
        self.badge = Some(b.into());
        self
    }
    /// Any element at the end of the row.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing.push(e);
        self
    }

    /// The row as [`Tree`] draws it, without handlers: indent guides, chevron, icon, label and
    /// trailing content, `style.row_height` tall. A sidebar can draw its rows with this.
    pub fn build(self, k: &Kit, r: &TreeRow, style: &TreeStyle) -> El {
        let c = &k.c;
        let pad = style.padding;
        let chevron_w = k.text_size(16.0);
        let mut e = rune_headless::tree::TreeItemAria::from_row(r)
            .label(&self.label)
            .apply(row())
            .w_full()
            .h(style.row_height)
            .pl(pad + r.depth as f32 * style.indent)
            .pr(pad)
            .gap(style.gap)
            .center_y()
            .radius(style.radius)
            .motion(k.motion.control);
        // What the trailing counts and badge show, said in words; the glyphs and dot stay out.
        let mut said = Vec::new();
        if let Some((add, del)) = self.changes {
            if add > 0 { said.push(format!("{add} added")); }
            if del > 0 { said.push(format!("{del} removed")); }
        }
        said.extend(self.badge.clone());
        e = e.description(said.join(", "));
        e = if r.selected { e.fill(style.selected) } else { k.apply_hover_motion(e.hover(style.hover)) };
        if r.cursor && r.is_multi() {
            e = e.outline(1.0, -1.0, c.border_focus);
        }
        if style.guides {
            for level in 0..r.depth {
                let x = pad + level as f32 * style.indent + chevron_w * 0.5 - 0.5;
                let mut guide = el().key(format!("guide{level}")).pin(Some(x), Some(0.0), None, Some(0.0)).w(1.0).fill(style.guide).a11y_hidden();
                if let Some(o) = style.guides_hover {
                    guide = guide.group_opacity(0.0, o);
                }
                e = e.child(guide);
            }
        }
        let folder = r.expanded.is_some();
        // A file's icon takes the chevron's lane in a chevron-only tree, unless a leading
        // element sits after the chevron and needs every sibling at the same depth to line up.
        let icon_in_lane = style.chevron_only && !folder && self.icon.is_some() && self.leading.is_none();
        let chevron = el().key("chevron").size(chevron_w, chevron_w).center().a11y_hidden();
        if let Some(open) = r.expanded {
            e = e.child(
                chevron.child(
                    icon(style.chevron.unwrap_or(k.glyph.chevron_down), chevron_w)
                        .key("glyph")
                        .color(if r.selected { style.chevron_selected } else { style.chevron_rest })
                        .icon_rotation(if open { 0.0 } else { -FRAC_PI_2 })
                        // A closed folder's chevron points along the line: left, right to left.
                        .mirror_in_rtl()
                        .motion(k.motion.control)
                        .offset(0.0, style.chevron_nudge),
                ),
            );
        } else if !icon_in_lane {
            e = e.child(chevron);
        }
        if let Some(leading) = self.leading {
            e = e.child(leading_slot(leading));
        }
        if let Some(i) = self.icon.filter(|_| !(style.chevron_only && folder)) {
            e = e.child(icon(i, k.text_size(16.0)).key("icon").color(self.icon_color.unwrap_or(c.icon_muted)).a11y_hidden());
        }
        let color = self.label_color.unwrap_or(if r.selected { style.label_selected } else { style.label_rest });
        let font = style.label;
        let spans = self
            .highlight
            .as_deref()
            .and_then(|q| find_ci(&self.label, q))
            .map(|(a, b)| vec![Span { color: Some(c.text_base), weight: Some(650.0), bg: Some(k.alpha(c.text_accent, 0.22)), bg_pad: 1.0, ..Span::new(a, b) }])
            .unwrap_or_default();
        let full = self.label.clone();
        let label = if spans.is_empty() { text(self.label) } else { rich(self.label, spans) };
        let label = label.key("label").font(font).color(color).grow(1.0).shrink().min_w(0.0);
        let label = match style.label_fade {
            Some(w) => label.truncate_fade_width(w / font.size.max(1.0)),
            None => label.truncate(),
        };
        e = e.child(label.help_when_truncated(full).a11y_hidden());
        if let Some((add, del)) = self.changes {
            let mut counts = row().key("changes").gap(4.0).center_y().a11y_hidden();
            let f = k.ty.text_xsmall.features("'tnum' 1");
            if add > 0 {
                counts = counts.child(text(format!("+{add}")).key("added").font(f).color(c.success.icon));
            }
            if del > 0 {
                counts = counts.child(text(format!("\u{2212}{del}")).key("removed").font(f).color(c.danger.icon));
            }
            e = e.child(counts);
        }
        if let Some(b) = self.badge {
            e = e.child(text(b).key("badge").font(k.ty.text_xsmall_medium).color(c.text_muted).a11y_hidden());
        }
        if let Some(d) = self.dot {
            e = e.child(el().key("dot").size(6.0, 6.0).radius(3.0).fill(d).ml(5.0).mr(5.0).a11y_hidden());
        }
        e.children(self.trailing)
    }
}

/// Wraps a row's leading element so presses anywhere inside it go to that element only (never
/// falling through to the row's selection, open or toggle handlers), while keeping the wrapper
/// transparent in the accessibility tree so the leading element keeps its own role and label.
fn leading_slot(leading: El) -> El {
    row()
        .key("leading")
        .role("none")
        .center_y()
        .on_press(TxHandler::any(|tx| tx.live_only()))
        .focusable(false)
        .preserve_focus_on_press(true)
        .child(leading)
}

/// The byte range of `q` in `s`, ignoring ASCII case.
fn find_ci(s: &str, q: &str) -> Option<(usize, usize)> {
    if q.is_empty() {
        return Some((0, 0));
    }
    // ASCII folds byte for byte, so a search never has to lower a whole row: every mounted row
    // runs this on every build.
    if s.is_ascii() && q.is_ascii() {
        return s.as_bytes().windows(q.len()).position(|w| w.eq_ignore_ascii_case(q.as_bytes())).map(|a| (a, a + q.len()));
    }
    let (sl, ql) = (s.to_lowercase(), q.to_lowercase());
    // Lowercasing can change byte lengths outside ASCII; only trust a same-length mapping.
    if sl.len() != s.len() {
        return s.find(q).map(|a| (a, a + q.len()));
    }
    sl.find(&ql).map(|a| (a, a + ql.len()))
}

/// A tree's metrics and colours. [`TreeStyle::from_kit`] takes them from the theme; the builder
/// methods set the rest (an editor's file tree, say, with folders that show only a chevron).
#[derive(Clone, Copy, Debug)]
pub struct TreeStyle {
    pub row_height: f32,
    /// Points each level steps in.
    pub indent: f32,
    /// Space at the row's ends.
    pub padding: f32,
    /// Hairlines down each level's indent.
    pub guides: bool,
    pub guide: Color,
    pub selected: Color,
    hover: Color,
    gap: f32,
    radius: f32,
    label: TextStyle,
    label_rest: Color,
    label_selected: Color,
    label_fade: Option<f32>,
    chevron_only: bool,
    chevron: Option<&'static Icon>,
    chevron_nudge: f32,
    chevron_rest: Color,
    chevron_selected: Color,
    guides_hover: Option<f32>,
}

impl TreeStyle {
    pub fn from_kit(k: &Kit) -> TreeStyle {
        TreeStyle {
            row_height: k.text_size(24.0),
            indent: k.text_size(14.0),
            padding: 6.0,
            guides: true,
            guide: k.c.border_muted,
            selected: k.alpha(k.c.text_accent, if k.dark { 0.24 } else { 0.2 }),
            hover: k.c.hover,
            gap: 4.0,
            radius: k.radius.sm,
            label: k.ty.ui,
            label_rest: k.c.text_base,
            label_selected: k.c.text_base,
            label_fade: None,
            chevron_only: false,
            chevron: None,
            chevron_nudge: 0.0,
            chevron_rest: k.c.icon_muted,
            chevron_selected: k.c.icon_muted,
            guides_hover: None,
        }
    }
    /// The overlay a row shows under the pointer (the theme's hover colour by default). A
    /// selected row keeps its selected fill instead.
    pub fn hover(mut self, c: Color) -> Self {
        self.hover = c;
        self
    }
    /// Space between the chevron, the icon and the label (4 points by default).
    pub fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }
    /// The rows' corner radius (the theme's small radius by default).
    pub fn radius(mut self, r: f32) -> Self {
        self.radius = r;
        self
    }
    /// The labels' font, and their colour at rest and on a selected row (the theme's UI font in
    /// its text colour by default). A [`TreeItem::label_color`] still wins.
    pub fn label(mut self, font: TextStyle, rest: Color, selected: Color) -> Self {
        (self.label, self.label_rest, self.label_selected) = (font, rest, selected);
        self
    }
    /// A label too long for its row fades out over its last `width` points instead of ending in
    /// an ellipsis.
    pub fn fade_long_labels(mut self, width: f32) -> Self {
        self.label_fade = Some(width.max(0.0));
        self
    }
    /// Folders show only their chevron, and a file's icon takes the chevron's place, as a file
    /// tree whose folders need no glyph of their own does. Off, every row keeps a chevron lane
    /// and folders show their folder icon ([`TreeItem::file`]).
    pub fn chevron_only_folders(mut self, on: bool) -> Self {
        self.chevron_only = on;
        self
    }
    /// The disclosure glyph, drawn as it is on an open folder and turned a quarter
    /// anticlockwise on a closed one (the theme's `chevron_down` by default).
    pub fn chevron(mut self, glyph: &'static Icon) -> Self {
        self.chevron = Some(glyph);
        self
    }
    /// The chevron's colour at rest and on a selected row (the theme's muted icon colour for both
    /// by default).
    pub fn chevron_colors(mut self, rest: Color, selected: Color) -> Self {
        (self.chevron_rest, self.chevron_selected) = (rest, selected);
        self
    }
    /// Moves the chevron down `dy` points, open or closed, to sit on the label's baseline.
    pub fn chevron_nudge(mut self, dy: f32) -> Self {
        self.chevron_nudge = dy;
        self
    }
    /// The indent guides hide until the pointer is over the tree, then show at `opacity`.
    pub fn guides_on_hover(mut self, opacity: f32) -> Self {
        self.guides_hover = Some(opacity.clamp(0.0, 1.0));
        self
    }
}


type RowFn<T> = Rc<dyn for<'a> Fn(&T, &TreeRow<'a>) -> TreeItem>;
type IdFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type ToggleFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;
type MenuFn<S> = Rc<dyn Fn(&mut S, &str, PointerPress, &mut Tx)>;
type CheckGetFn<S> = Rc<dyn Fn(&S, &str) -> Option<bool>>;
type CheckSetFn<S> = Rc<dyn Fn(&mut S, &str, bool, &mut Tx)>;

trait TreeBind {
    fn bind_virtual_rows(&self, rows: El, count: usize, style: TreeStyle, kit: Rc<Kit>) -> El;
    fn bind_viewport_layout(&self, viewport: El, row_height: f32) -> El;
    fn bind_root_key(&self, root: El, rtl: bool) -> El;
}

type GetFn<S, T> = Rc<dyn for<'a> Fn(&'a S) -> &'a TreeModel<T>>;
type GetMutFn<S, T> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut TreeModel<T>>;
type LabelFn<T> = Rc<dyn for<'a> Fn(&'a T) -> &'a str>;

struct TreeHandlers<S, T> {
    get: GetFn<S, T>,
    get_mut: GetMutFn<S, T>,
    label: LabelFn<T>,
    row: Option<RowFn<T>>,
    on_select: Option<IdFn<S>>,
    on_open: Option<IdFn<S>>,
    on_toggle: Option<ToggleFn<S>>,
    on_menu: Option<MenuFn<S>>,
    checkboxes: Option<(CheckGetFn<S>, CheckSetFn<S>)>,
}

impl<S: 'static, T: 'static> TreeBind for TreeHandlers<S, T> {
    fn bind_virtual_rows(&self, rows: El, count: usize, style: TreeStyle, kit: Rc<Kit>) -> El {
        let (get_key, get, get_mut, label) = (self.get.clone(), self.get.clone(), self.get_mut.clone(), self.label.clone());
        let (row_fn, sel, open, toggle, menu, checkboxes) = (
            self.row.clone(),
            self.on_select.clone(),
            self.on_open.clone(),
            self.on_toggle.clone(),
            self.on_menu.clone(),
            self.checkboxes.clone(),
        );
        let build_row = move |s: &S, i: usize| -> El {
            let m = get(s);
            let Some((data, r)) = m.row(i) else { return el() };
            let mut item = match &row_fn {
                Some(f) => f(data, &r),
                None => TreeItem::new(label(data)),
            };
            let id = r.id.to_owned();
            let openable = r.expanded.is_some();
            let check_state = if let Some((get_chk, set_chk)) = &checkboxes {
                let state = get_chk(s, &id);
                let (pick, get_chk, set_chk) = (id.clone(), get_chk.clone(), set_chk.clone());
                let checkbox = Checkbox::new(state == Some(true))
                    .indeterminate(state.is_none())
                    .on_toggle_tx(move |s: &mut S, tx: &mut Tx| {
                        let next = get_chk(s, &pick) != Some(true);
                        set_chk(s, &pick, next, tx);
                    })
                    .build(&kit)
                    .key("checkbox")
                    .focusable(false)
                    .preserve_focus_on_press(true)
                    .a11y_hidden();
                item = item.prepend_leading(checkbox, style.gap);
                Some(state)
            } else {
                None
            };
            let mut e = item.build(&kit, &r, &style).key(r.id);
            if let Some(state) = check_state {
                e = match state {
                    Some(on) => e.checked(on),
                    None => e.checked_mixed(),
                };
            }
            // A click selects the row (Shift extends and Cmd toggles, in a multi-select tree);
            // on a folder it also opens or closes it, as a file tree's does.
            let (pick, sel, toggle, get_mut) = (id.clone(), sel.clone(), toggle.clone(), get_mut.clone());
            e = e.on_press_tx(move |s: &mut S, tx: &mut Tx| {
                let toggled = get_mut(s).meta.click_row(&pick, openable, tx.mods());
                if let Some(f) = &sel { f(s, &pick, tx); }
                if let (Some(f), Some(open)) = (&toggle, toggled) { f(s, &pick, open, tx); }
            });
            if !openable && let Some(f) = open.clone() {
                let target = id.clone();
                e = e.on_double_press(move |s: &mut S, tx: &mut Tx| f(s, &target, tx));
            }
            if let Some(f) = menu.clone() {
                e = e.on_secondary_press(move |s: &mut S, p: PointerPress, tx: &mut Tx| f(s, &id, p, tx));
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

    fn bind_root_key(&self, root: El, rtl: bool) -> El {
        let (get_mut, label) = (self.get_mut.clone(), self.label.clone());
        let (on_select, on_open, on_toggle, checkboxes) = (
            self.on_select.clone(),
            self.on_open.clone(),
            self.on_toggle.clone(),
            self.checkboxes.clone(),
        );
        root.on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| {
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
                if tx.key_repeat() {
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
                    if let (Some(f), Some(id)) = (&on_select, moved) { f(s, &id, tx); }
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
}

// `Copy` per-view builder value; boxing would heap-allocate on every view build.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy)]
enum TreeScrollBar {
    None,
    Kit,
    Styled(ScrollBarStyle),
}

struct TreeCore {
    style: Option<TreeStyle>,
    name: Option<String>,
    rtl: bool,
    scroll_bar: TreeScrollBar,
}

impl TreeCore {
    fn build(self, tree_key: String, count: usize, cursor: Option<String>, k: &Kit, bind: &dyn TreeBind) -> El {
        let style = self.style.unwrap_or_else(|| TreeStyle::from_kit(k));
        let kit = Rc::new(k.clone());
        let rows = bind.bind_virtual_rows(
            col().key("rows").w_full().growth(GrowthSpec::default()),
            count,
            style,
            kit,
        );
        let viewport = bind
            .bind_viewport_layout(
                col().key("viewport").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }),
                style.row_height,
            )
            .child(rows);
        let viewport = match self.scroll_bar {
            TreeScrollBar::None => viewport,
            TreeScrollBar::Kit => crate::ScrollBar::scroll_bar_styled(viewport, ScrollBarStyle::from_kit(k)),
            TreeScrollBar::Styled(bar) => crate::ScrollBar::scroll_bar_styled(viewport, bar),
        };
        // Focus stays on the tree; the row under the cursor is what a screen reader follows.
        let mut root = rune_headless::tree::aria_tree(
            col().key(tree_key),
            self.name.as_deref(),
            false,
            cursor.as_deref(),
        )
        .w_full();
        if style.guides_hover.is_some() {
            root = k.apply_hover_motion(root.hover_group());
        }
        bind.bind_root_key(root, self.rtl).child(viewport)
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
            core: TreeCore { style: None, name: None, rtl: false, scroll_bar: TreeScrollBar::None },
            handlers: TreeHandlers {
                get: Rc::new(get),
                get_mut: Rc::new(get_mut),
                label: Rc::new(label),
                row: None,
                on_select: None,
                on_open: None,
                on_toggle: None,
                on_menu: None,
                checkboxes: None,
            },
        }
    }
    /// What each row shows; by default its label alone.
    pub fn row(mut self, f: impl for<'a> Fn(&T, &TreeRow<'a>) -> TreeItem + 'static) -> Self {
        self.handlers.row = Some(Rc::new(f));
        self
    }
    /// The cursor moved to `id`, by click or key: a diff view can follow it.
    pub fn on_select(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.handlers.on_select = Some(Rc::new(f));
        self
    }
    /// A leaf row was double-clicked, or Return or Space pressed on it.
    pub fn on_open(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self {
        self.handlers.on_open = Some(Rc::new(f));
        self
    }
    /// A branch was opened (`open == true`) or closed (`open == false`) by click, keyboard, or an
    /// assistive `Expand` / `Collapse` action, after the model's expanded state has updated. Use
    /// this to lazily insert children under a branch added with [`TreeModel::insert_branch`].
    ///
    /// ```
    /// # use rune_kit::{Kit, Tree, TreeModel};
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
    pub fn on_toggle(mut self, f: impl Fn(&mut S, &str, bool, &mut Tx) + 'static) -> Self {
        self.handlers.on_toggle = Some(Rc::new(f));
        self
    }
    /// A row's context menu was asked for: a secondary press on it, the Menu key or Shift+F10
    /// on the cursor row, or an assistive `ShowContextMenu` action on it. `point` is in window
    /// points; store it with the id and build a [`crate::context_menu`] there.
    ///
    /// ```
    /// # use rune::PointerPress;
    /// # use rune_kit::{FileNode, Kit, Tree, TreeModel};
    /// # struct App { files: TreeModel<FileNode<()>>, menu: Option<(String, PointerPress)> }
    /// # let s = &App { files: TreeModel::new(), menu: None };
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
    ///     .on_menu(|s: &mut App, id, point, _| s.menu = Some((id.to_owned(), point)))
    ///     .build(s, &kit)
    /// # ;
    /// ```
    pub fn on_menu(mut self, f: impl Fn(&mut S, &str, PointerPress, &mut Tx) + 'static) -> Self {
        self.handlers.on_menu = Some(Rc::new(f));
        self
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
    /// # use rune_kit::{FileNode, Kit, Tree, TreeModel};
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
    /// Draws a kit scroll bar on the tree's viewport using [`ScrollBarStyle::from_kit`] when
    /// `on` is true, following [`rune::system_scroll_bars`]. Off by default.
    ///
    /// ```
    /// # use rune_kit::{FileNode, Kit, Tree, TreeModel};
    /// # struct App { files: TreeModel<FileNode<()>> }
    /// # let s = &App { files: TreeModel::new() };
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
    ///     .scroll_bar(true)
    ///     .build(s, &kit)
    /// # ;
    /// ```
    pub fn scroll_bar(mut self, on: bool) -> Self {
        self.core.scroll_bar = if on { TreeScrollBar::Kit } else { TreeScrollBar::None };
        self
    }
    /// Draws a scroll bar on the tree's viewport in `style`, following
    /// [`rune::system_scroll_bars`].
    ///
    /// ```
    /// # use rune_kit::{FileNode, Kit, ScrollBarStyle, Tree, TreeModel};
    /// # struct App { files: TreeModel<FileNode<()>> }
    /// # let s = &App { files: TreeModel::new() };
    /// # let kit = Kit::neutral(true);
    /// # let _ =
    /// Tree::new(|s: &App| &s.files, |s: &mut App| &mut s.files, FileNode::label)
    ///     .scroll_bar_styled(ScrollBarStyle::scroll_view(&kit))
    ///     .build(s, &kit)
    /// # ;
    /// ```
    pub fn scroll_bar_styled(mut self, style: ScrollBarStyle) -> Self {
        self.core.scroll_bar = TreeScrollBar::Styled(style);
        self
    }
    pub fn style(mut self, s: TreeStyle) -> Self { self.core.style = Some(s); self }
    /// The tree's accessibility label ("Files").
    pub fn name(mut self, n: impl Into<String>) -> Self { self.core.name = Some(n.into()); self }
    /// It lies in a right-to-left window: Left opens a folder and Right closes it
    /// ([`TreeModel::set_right_to_left`]).
    pub fn right_to_left(mut self, on: bool) -> Self { self.core.rtl = on; self }

    /// The tree, filling the height its parent gives it (set one with `.h(..)`, `.grow(..)`,
    /// or [`crate::Sidebar::body`]).
    pub fn build(self, s: &S, k: &Kit) -> El {
        let model = (self.handlers.get)(s);
        let (key, count, cursor) = (model.meta.key_str().to_owned(), model.visible_len(), model.cursor().map(str::to_owned));
        self.core.build(key, count, cursor, k, &self.handlers)
    }
}

#[cfg(test)]
mod tests {
    use super::find_ci;

    #[test]
    fn a_highlight_finds_ascii_case_insensitively() {
        assert_eq!(find_ci("Hello", "ell"), Some((1, 4)));
        assert_eq!(find_ci("Hello", "ELL"), Some((1, 4)));
        assert_eq!(find_ci("Hello", ""), Some((0, 0)));
        assert_eq!(find_ci("Hello", "zzz"), None);
        assert_eq!(find_ci("Hi", "hello"), None, "a label shorter than the query never matches");
    }

    #[test]
    fn a_highlight_maps_a_non_ascii_match_to_its_source_bytes() {
        assert_eq!(find_ci("Ärger", "ger"), Some((3, 6)));
        assert_eq!(find_ci("Ärger", "ÄR"), Some((0, 3)), "Ä and r are three bytes together");
    }
}
