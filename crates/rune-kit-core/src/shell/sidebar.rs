//! A source-list sidebar: collapsible sections of selectable rows, with header and footer
//! slots, keyboard navigation, an optional virtualised list and an explicit bounded custom body.

use std::borrow::Cow;
use std::marker::PhantomData;
use std::rc::Rc;

use rune::{
    Anim, Color, Drag, DragHandler, EditLens, El, GrowthSpec, Icon, Key, KeyHandler, Phase, PointerEvent,
    PointerHandler, ScrollFade, ScrollSpec, StateAccess, StateRef, TextEdit, TextStyle, Tx, TxHandler, col, el,
    icon, row, text, text_input,
};
use rune_headless::Lens;

use super::reorder::Reorder;
use crate::containers::{ViewportScrollBar, scroll_bar_setters};
use crate::overlays::combobox::builder_setters;
use crate::{ControlSize, IconButton, IconButtonVariant, Kit, ScrollBarStyle, Spinner};

type Themed = Box<dyn FnOnce(&Kit) -> El>;
type ReorderDropFn = Rc<dyn Fn(StateAccess<'_>, usize, usize, &mut Tx)>;
type Rename = (TextEdit, EditLens, TxHandler, TxHandler);
enum RowAct { Press(TxHandler), DoublePress(TxHandler) }
trait VirtualRows: 'static {
    fn key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str>;
    fn build(&self, s: StateRef<'_>, i: usize) -> El;
}
const _: Option<&dyn VirtualRows> = None;
struct TypedVirtualRows<S, K, B> { key: K, build: B, state: PhantomData<fn(&S)> }
impl<S: 'static, K: for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static, B: Fn(&S, usize) -> El + 'static> VirtualRows for TypedVirtualRows<S, K, B> {
    fn key<'a>(&self, s: StateRef<'a>, i: usize) -> Cow<'a, str> { (self.key)(s.downcast::<S>(), i) }
    fn build(&self, s: StateRef<'_>, i: usize) -> El { (self.build)(s.downcast::<S>(), i) }
}
fn pin_row_key<F: for<'a> Fn(StateRef<'a>, usize) -> Cow<'a, str> + 'static>(f: F) -> F { f }
fn pin_reorder<F: for<'a> Fn(StateAccess<'a>) -> &'a mut Reorder + 'static>(f: F) -> F { f }

/// A sidebar row's height (AppKit's medium source-list row).
pub const ROW_HEIGHT: f32 = 28.0;
/// A two-line sidebar row's default height when [`SidebarRow::subtitle`] is set without
/// [`SidebarRow::height`].
pub const TWO_LINE_ROW_HEIGHT: f32 = 40.0;
/// Each level of [`SidebarRow::depth`] indents this far.
pub const INDENT: f32 = 16.0;
/// Rows sit this far in from the sidebar's sides.
const INSET: f32 = 8.0;

enum Body {
    Items(Vec<Themed>),
    Virtual(usize, Rc<dyn VirtualRows>),
    Custom(El),
}

/// A sidebar's content: header, a scrolling list of sections and rows (or a custom bounded
/// [`Self::body`]), and footer. `Sidebar::new().header(..).section(..).footer(..).build(&kit)`.
/// The list is one Tab stop that lands on the selected row. Up and Down move the selection (it
/// follows focus, as in a source list), Home and End go to the ends, typing a row's first letters
/// jumps to it, and Return presses the focused row.
///
/// For self-scrolling or virtualised widgets such as [`crate::Tree`] or [`crate::Table`], use
/// [`Self::body`] (or mount the widget directly inside [`super::SplitView::sidebar`]) instead of
/// [`Self::child`].
pub struct Sidebar {
    label: String,
    header: Vec<El>,
    body: Body,
    footer: Vec<El>,
    inset: f32,
    header_gap: f32,
    header_pad: [f32; 2],
    row_gap: f32,
    row_height: Option<f32>,
    scroll_bar: ViewportScrollBar,
}

impl Sidebar {
    pub fn new() -> Sidebar {
        Sidebar {
            label: "Sidebar".into(),
            header: Vec::new(),
            body: Body::Items(Vec::new()),
            footer: Vec::new(),
            inset: INSET,
            header_gap: 2.0,
            header_pad: [0.0, INSET],
            row_gap: 0.0,
            row_height: None,
            scroll_bar: ViewportScrollBar::None,
        }
    }
    scroll_bar_setters!(scroll_bar);
    builder_setters! {
        /// Points between the sidebar's sides and its rows, header and footer (default 8). A custom
        /// [`Self::body`] stays flush; pass `el.px(inset)` to align it with the header and footer.
        [max0] inset(points: f32) => inset;
        /// Points between the header's items (default 2).
        [max0] header_gap(points: f32) => header_gap;
        /// Points between the list's items (default 0). Virtualised rows don't take it: give them
        /// the space in their height.
        [max0] row_gap(points: f32) => row_gap;
        /// The list's accessible name (ignored when [`Self::body`] replaces the list).
        [into] label(l: impl Into<String>) => label;
        /// Above the list, outside its scrolling: a "New" row or button, a search field.
        [push] header(e: El) => header;
        /// Below the list: an account or settings row, a version line.
        [push] footer(e: El) => footer;
    }
    /// Points above the header and between it and the list (default 0 and 8).
    pub fn header_padding(mut self, top: f32, bottom: f32) -> Self {
        self.header_pad = [top.max(0.0), bottom.max(0.0)];
        self
    }
    /// The height of [`Self::virtual_rows`]' rows (default [`ROW_HEIGHT`]). Give the rows the
    /// same height with [`SidebarRow::height`].
    pub fn row_height(mut self, points: f32) -> Self {
        self.row_height = Some(points.max(1.0));
        self
    }
    /// Adds a collapsible [`SidebarSection`] to the list. Replaces any prior [`Self::virtual_rows`]
    /// or [`Self::body`].
    pub fn section(self, s: SidebarSection) -> Self {
        self.item(Box::new(move |k: &Kit| s.build(k)))
    }
    /// Any element in the list: a built [`SidebarRow`] or [`SidebarHeader`], a divider. Replaces
    /// any prior [`Self::virtual_rows`] or [`Self::body`].
    ///
    /// For self-scrolling or virtualised widgets such as [`crate::Tree`] or [`crate::Table`], use
    /// [`Self::body`] instead: `child` wraps items in `sidebar-scroll` and `sidebar-list`, which
    /// collapses nested `.grow(1.0)` scroll viewports and adds `role("list")` focus semantics.
    pub fn child(self, e: El) -> Self {
        self.item(Box::new(move |_: &Kit| e))
    }
    /// A virtualised list of `count` rows for long histories: only the rows near the viewport
    /// are built. `key(s, i)` names row `i` and `build(s, i)` builds it, typically a
    /// [`SidebarRow`], or a [`SidebarHeader`] in a flattened list of sections (flattened headers
    /// scroll with their rows rather than sticking). `El::virtual_rows` has the rules. Replaces
    /// any sections, children or [`Self::body`].
    #[inline]
    pub fn virtual_rows<S: 'static>(
        self,
        count: usize,
        key: impl for<'a> Fn(&'a S, usize) -> Cow<'a, str> + 'static,
        build: impl Fn(&S, usize) -> El + 'static,
    ) -> Self {
        let rows: Rc<dyn VirtualRows> = Rc::new(TypedVirtualRows::<S, _, _> { key, build, state: PhantomData });
        self.set_virtual_rows(count, rows)
    }
    #[inline(never)]
    fn set_virtual_rows(mut self, count: usize, rows: Rc<dyn VirtualRows>) -> Self { self.body = Body::Virtual(count, rows); self }
    /// An explicit bounded body slot in place of the source list, for self-scrolling or virtualised
    /// widgets such as [`crate::Tree`], [`crate::Table`], or a column holding a filter and a tree.
    ///
    /// Builds a flush `sidebar-body` slot (`.w_full().grow(1.0).min_h(0.0)`) and gives `e`
    /// `.w_full().grow(1.0).min_h(0.0)` so its viewport receives a bounded height without extra
    /// sizing calls. Omits `sidebar-scroll`, scroll edge fade, horizontal `inset`, `role("list")`,
    /// `focus_group` and `focus_follows` so the child owns scrolling, padding, scroll bars and
    /// keyboard/ARIA semantics; `sidebar-header` and `sidebar-footer` keep their `inset`,
    /// `header_gap` and `header_padding`. To inset custom content, pass `e.px(inset)`.
    ///
    /// Mutually exclusive with [`Self::child`], [`Self::section`] and [`Self::virtual_rows`]
    /// (last call wins).
    pub fn body(mut self, e: El) -> Self {
        self.body = Body::Custom(e);
        self
    }

    fn item(mut self, e: Themed) -> Self {
        match &mut self.body {
            Body::Items(v) => v.push(e),
            Body::Virtual(..) | Body::Custom(_) => self.body = Body::Items(vec![e]),
        }
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let inset = self.inset;
        let row_height = self.row_height.unwrap_or_else(|| k.text_size(ROW_HEIGHT));
        let scroll_bar = self.scroll_bar.resolve(k);
        let middle = match self.body {
            Body::Custom(body) => {
                col().key("sidebar-body").w_full().grow(1.0).min_h(0.0).child(body.w_full().grow(1.0).min_h(0.0))
            }
            Body::Items(items) => sidebar_scroll_list(self.label, inset, row_height, scroll_bar, |list| {
                list.pb(INSET).gap(self.row_gap).children(items.into_iter().map(|f| f(k)))
            }),
            Body::Virtual(count, rows) => sidebar_scroll_list(self.label, inset, row_height, scroll_bar, |list| {
                bind_virtual_rows(list, count, row_height, rows)
            }),
        };
        let mut root = col().key("sidebar").w_full().h_full().min_h(0.0);
        if !self.header.is_empty() {
            let [top, bottom] = self.header_pad;
            root = root.child(col().key("sidebar-header").w_full().px(inset).pt(top).pb(bottom).gap(self.header_gap).children(self.header));
        }
        root = root.child(middle);
        if !self.footer.is_empty() {
            root = root.child(col().key("sidebar-footer").w_full().px(inset).py(INSET).gap(self.header_gap).children(self.footer));
        }
        root
    }
}

impl Default for Sidebar {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(never)]
fn bind_virtual_rows(list: El, count: usize, height: f32, rows: Rc<dyn VirtualRows>) -> El {
    let key_rows = Rc::clone(&rows);
    list.growth(GrowthSpec::default()).virtual_rows_erased(count, height, pin_row_key(move |s, i| key_rows.key(s, i)), move |s, i| rows.build(s, i))
}

fn sidebar_scroll_list(label: String, inset: f32, row_height: f32, scroll_bar: Option<ScrollBarStyle>, populate: impl FnOnce(El) -> El) -> El {
    let list = populate(col().key("sidebar-list").role("list").label(label).focus_group().focus_follows().w_full().px(inset));
    let viewport = col()
        .key("sidebar-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .scroll_fade(ScrollFade::strength(row_height).below_sticky().with_end(ScrollFade::strength(16.0)))
        .child(list);
    match scroll_bar {
        Some(style) => crate::ScrollBar::scroll_bar_styled(viewport, style),
        None => viewport,
    }
}

/// A section's header row: its title, an optional count, a disclosure triangle and a trailing
/// action (a small "+" button, say). Pressing it calls `on_toggle`; whether the section is
/// collapsed is the app's state. [`SidebarSection`] pairs it with its rows; use it on its own
/// in a virtualised list.
pub struct SidebarHeader {
    title: String,
    count: Option<String>,
    collapsed: Option<bool>,
    action: Option<El>,
    toggle: Option<TxHandler>,
}

impl SidebarHeader {
    pub fn new(title: impl Into<String>) -> SidebarHeader {
        SidebarHeader { title: title.into(), count: None, collapsed: None, action: None, toggle: None }
    }
    builder_setters! {
        /// Shows a disclosure triangle for this state. Without it, or `on_toggle`, the header is
        /// a plain label.
        [some] collapsed(c: bool) => collapsed;
        /// A trailing element, such as a small "+" icon button.
        [some] action(e: El) => action;
    }
    pub fn count(mut self, n: usize) -> Self {
        self.count = Some(n.to_string());
        self
    }
    #[inline]
    pub fn on_toggle<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.set_toggle(TxHandler::new(f)) }
    #[inline(never)]
    fn set_toggle(mut self, toggle: TxHandler) -> Self { self.toggle = Some(toggle); self.collapsed.get_or_insert(false); self }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let mut title = row()
            .key("section-title")
            .gap(4.0)
            .center_y()
            .shrink()
            .child(text(self.title.clone()).font(k.ty.text_xsmall_medium).color(c.text_muted).truncate().shrink());
        let counted = self.count.as_ref().map(|n| format!("{n} items")).unwrap_or_default();
        if let Some(n) = self.count {
            title = title.child(text(n).key("count").font(k.ty.text_xsmall_medium).color(c.text_faint));
        }
        if let Some(collapsed) = self.collapsed {
            let glyph = if collapsed { k.glyph.triangle_right } else { k.glyph.triangle_down };
            title = title.child(icon(glyph, k.text_size(12.0)).key("disclosure").color(c.icon_faint));
        }
        // Its title names it, the count describes it, and a reader hears it expanded or collapsed.
        let mut header = row()
            .key("section-header")
            .label(self.title)
            .description(counted)
            .w_full()
            .h(k.text_size(ROW_HEIGHT))
            .px(INSET)
            .center_y()
            .radius(k.radius.md)
            .child(title.a11y_hidden())
            .child(el().key("spacer").grow(1.0).a11y_hidden());
        if let Some(a) = self.action {
            header = header.child(a);
        }
        match self.toggle {
            // Pointer only: in the list's focus group the arrows step through rows, and with
            // selection following focus they would toggle the section as they passed.
            Some(toggle) => k.interactive(header.on_press(toggle)).role("button").expanded(!self.collapsed.unwrap_or(false))
                .hover_motion(Anim::INSTANT, Anim::INSTANT).focusable(false),
            None => header.role("heading"),
        }
    }
}

/// A titled group of rows that collapses: `SidebarSection::new("Today").collapsed(..)
/// .on_toggle(..).row(..)`. Its header stays pinned at the list's top while its rows scroll
/// past, and rows below it move on the kit's disclosure spring as it opens.
pub struct SidebarSection {
    key: String,
    header: SidebarHeader,
    collapsed: bool,
    rows: Vec<El>,
}

impl SidebarSection {
    pub fn new(title: impl Into<String>) -> SidebarSection {
        let title = title.into();
        SidebarSection { key: title.clone(), header: SidebarHeader::new(title), collapsed: false, rows: Vec::new() }
    }
    builder_setters! {
        /// Its key among the list's children (default: the title).
        [into] key(k: impl Into<String>) => key;
        /// A row: a built [`SidebarRow`], keyed by the app.
        [push] row(e: El) => rows;
    }
    pub fn collapsed(mut self, c: bool) -> Self {
        self.collapsed = c;
        self.header = self.header.collapsed(c);
        self
    }
    pub fn count(mut self, n: usize) -> Self {
        self.header = self.header.count(n);
        self
    }
    pub fn action(mut self, e: El) -> Self {
        self.header = self.header.action(e);
        self
    }
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.header = self.header.on_toggle(f);
        self
    }
    pub fn rows(mut self, rows: impl IntoIterator<Item = El>) -> Self {
        self.rows.extend(rows);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let title = self.header.title.clone();
        let mut s = col()
            .key(self.key)
            .role("group")
            .label(title)
            .w_full()
            .gap(2.0)
            .motion(k.motion.disclosure)
            .child(self.header.build(k).sticky_top(0.0));
        if !self.collapsed {
            s = s.children(self.rows);
        }
        s
    }
}

/// What a [`SidebarRow`]'s status slot shows.
pub enum RowStatus {
    /// Working: a small spinner ([`SidebarRow::busy_essential`] keeps it sweeping under reduced motion).
    Busy,
    /// Waiting on the user: a dot in the warning colour.
    Attention,
    /// Something new: a 7 point dot in the accent colour.
    Unread,
    /// Any element, centred in the slot.
    Other(El),
}

/// A row that drags to a new place in its list: the list's drag, the row's index, and the
/// handlers that update the drag and make the move on a drop.
struct Reordering {
    state: Reorder,
    index: usize,
    count: usize,
    access: Lens<Reorder>,
    drop: ReorderDropFn,
}

/// A selectable sidebar row: icon, label, then a trailing detail (a time), badge or element.
/// `SidebarRow::new("Inbox").icon(&INBOX).badge("3").selected(sel).on_select(..).build(&kit)`.
/// Key the built row by its item's id.
///
/// A taller row takes a second, muted line, an avatar and a status slot that turns into a
/// close button under the pointer: `SidebarRow::new(title).height(45.0).avatar(..)
/// .subtitle(project).status(RowStatus::Busy).on_close(..)`.
pub struct SidebarRow {
    label: String,
    icon: Option<&'static Icon>,
    avatar: Option<El>,
    subtitle: Option<String>,
    detail: Option<String>,
    badge: Option<String>,
    trailing: Option<El>,
    status: Option<RowStatus>,
    busy_essential: bool,
    close: Option<TxHandler>,
    selected: bool,
    depth: u8,
    height: Option<f32>,
    title_style: Option<TextStyle>,
    subtitle_style: Option<TextStyle>,
    subtitle_color: Option<Color>,
    select_only: bool,
    rename: Option<Rename>,
    reorder: Option<Reordering>,
    acts: Vec<RowAct>,
}

impl SidebarRow {
    pub fn new(label: impl Into<String>) -> SidebarRow {
        SidebarRow::with_label(label.into())
    }
    /// Non-generic body of [`SidebarRow::new`].
    fn with_label(label: String) -> SidebarRow {
        SidebarRow {
            label,
            icon: None,
            avatar: None,
            subtitle: None,
            detail: None,
            badge: None,
            trailing: None,
            status: None,
            busy_essential: false,
            close: None,
            selected: false,
            depth: 0,
            height: None,
            title_style: None,
            subtitle_style: None,
            subtitle_color: None,
            select_only: false,
            rename: None,
            reorder: None,
            acts: Vec::new(),
        }
    }
    builder_setters! {
        [some] icon(i: &'static Icon) => icon;
        /// A 16 point leading element in place of the icon: a project's avatar, an initial.
        [some] avatar(e: El) => avatar;
        /// A second line under the label, smaller and fainter than it (11 point `caption` in
        /// `text_faint`, under a medium-weight 13 point label). The row's accessible name is then
        /// "Label, Subtitle". Give the row the height for it (default `TWO_LINE_ROW_HEIGHT`).
        [some_into] subtitle(s: impl Into<String>) => subtitle;
        /// The label's type, in place of the default (13 point; medium weight with a subtitle).
        /// It also sets the inline rename field's type.
        [some] title_style(style: TextStyle) => title_style;
        /// The subtitle's type, in place of the default (the kit's `caption`).
        [some] subtitle_style(style: TextStyle) => subtitle_style;
        /// The subtitle's colour, in place of the default (`text_faint`).
        [some] subtitle_color(color: Color) => subtitle_color;
        /// A row that shows the selection but never takes focus: for a list driven from outside,
        /// such as one a search field filters and steers with its own keys. The row is out of the
        /// Tab order, Tab and Space don't act on it, and pressing it selects it (`on_select`)
        /// while a focused field stays focused (`El::preserve_focus_on_press`). Keyboard navigation
        /// of a select-only list (Up/Down and Return from the field) is the app's job. The selected
        /// row is still exposed as selected to assistive tech (`ElementInfo::item_selected`), and
        /// changing the selection never pulls focus to the row. Equivalent to
        /// `.focusable(false).focus_selected(..)` on the built row, plus the focus-preserving press.
        [flag] select_only() => select_only;
        /// Faint trailing text: a time ("2m"), a count, a shortcut.
        [some_into] detail(d: impl Into<String>) => detail;
        /// A trailing pill (an unread count).
        [some_into] badge(b: impl Into<String>) => badge;
        /// Any trailing element (a status dot, a menu button), after the detail and badge.
        [some] trailing(e: El) => trailing;
        /// A 20 point slot at the row's end, after everything else.
        [some] status(s: RowStatus) => status;
        /// Whether a [`RowStatus::Busy`] spinner keeps sweeping while the window reduces motion
        /// ([`Spinner::essential`]); off by default.
        [set] busy_essential(on: bool) => busy_essential;
        [set] selected(s: bool) => selected;
        /// Nesting level: each indents the row by [`INDENT`].
        [set] depth(d: u8) => depth;
    }
    /// The row's height (default [`ROW_HEIGHT`], or `TWO_LINE_ROW_HEIGHT` with a subtitle).
    pub fn height(mut self, points: f32) -> Self {
        self.height = Some(points.max(1.0));
        self
    }
    /// A close button in the status slot, in place of the status while the pointer is on the
    /// row. It swaps at once, with no fade.
    #[inline]
    pub fn on_close<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.set_close(TxHandler::new(f)) }
    /// Called when the row is pressed, or reached with the arrow keys.
    #[inline]
    pub fn on_select<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.push_act(RowAct::Press(TxHandler::new(f))) }
    /// Called on a double click (rename, open in a new window).
    #[inline]
    pub fn on_double_click<S: 'static>(self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self { self.push_act(RowAct::DoublePress(TxHandler::new(f))) }
    #[inline(never)]
    fn set_close(mut self, close: TxHandler) -> Self { self.close = Some(close); self }
    #[inline(never)]
    fn push_act(mut self, act: RowAct) -> Self { self.acts.push(act); self }
    /// Drags the row to a new place among the list's `count` rows, of which it is row `index`.
    /// It lifts above its neighbours and follows the pointer, and they step aside on springs.
    /// A drop calls `drop(s, from, to)` to move the item; Escape, the window losing focus, or
    /// releasing outside [`Reorder::cancel_outside_x`] puts it back, and so does the pointer
    /// moving on when the row never hears its release (it unmounted mid-drag). `access` finds
    /// the [`Reorder`] in the app's state. A press that doesn't move is still a select.
    ///
    /// `count` is captured when the row is built. Shrinks observed via a view commit or via an
    /// earlier `Reorder` update during the drag clamp or cancel the release even without an
    /// intervening pointer move. Same-tick pre-commit mutations to `S` are not visible here, so
    /// guard `drop` if the backing list can shrink ahead of a queued release (and rows kept alive
    /// while scrolled outside a virtualised window retain the handler from their last mounted
    /// build).
    ///
    /// Use [`Self::reorder_tx`] when the drop callback also needs [`Tx`].
    pub fn reorder<S: 'static>(
        self,
        state: &Reorder,
        index: usize,
        count: usize,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut Reorder + 'static,
        drop: impl Fn(&mut S, usize, usize) + 'static,
    ) -> Self {
        self.reorder_tx(state, index, count, access, move |s, from, to, _| drop(s, from, to))
    }
    /// Like [`Self::reorder`], but passes the commit's [`Tx`] to `drop` so the handler can
    /// control motion (`tx.instant()`), announce the move (`tx.announce(..)`), or schedule
    /// follow-up work.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::Tx;
    /// use rune_kit::shell::{Reorder, ReorderLanding, SidebarRow};
    ///
    /// struct App {
    ///     items: Vec<String>,
    ///     reorder: Reorder,
    /// }
    ///
    /// fn row_builder(s: &App, i: usize) -> SidebarRow {
    ///     SidebarRow::new(&s.items[i]).reorder_tx(
    ///         &s.reorder,
    ///         i,
    ///         s.items.len(),
    ///         |s: &mut App| &mut s.reorder,
    ///         |s: &mut App, from, to, tx: &mut Tx| {
    ///             let item = s.items.remove(from);
    ///             s.items.insert(to, item);
    ///             tx.instant();
    ///         },
    ///     )
    /// }
    /// # let app = App { items: vec!["A".into()], reorder: Reorder::new().landing(ReorderLanding::HalfRow) };
    /// # let _ = row_builder(&app, 0);
    /// ```
    pub fn reorder_tx<S: 'static>(
        self,
        state: &Reorder,
        index: usize,
        count: usize,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut Reorder + 'static,
        drop: impl Fn(&mut S, usize, usize, &mut Tx) + 'static,
    ) -> Self {
        let access: Lens<Reorder> = Rc::new(pin_reorder(move |s: StateAccess<'_>| access(s.downcast::<S>())));
        let drop: ReorderDropFn = Rc::new(move |s: StateAccess<'_>, from, to, tx| drop(s.downcast::<S>(), from, to, tx));
        self.set_reorder(*state, index, count, access, drop)
    }
    /// Edits the label in place, in the field bound to `edit` (`access` finds it in the app's
    /// state). Set `edit.focused` and its text when renaming starts. Return calls `commit`,
    /// Escape calls `cancel`; both should end the rename.
    pub fn renaming<S: 'static>(
        self,
        edit: &TextEdit,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut TextEdit + 'static,
        commit: impl Fn(&mut S, &mut Tx) + 'static,
        cancel: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> Self {
        self.set_rename(edit, EditLens::new(access), TxHandler::new(commit), TxHandler::new(cancel))
    }

    #[inline(never)]
    fn set_reorder(mut self, state: Reorder, index: usize, count: usize, access: Lens<Reorder>, drop: ReorderDropFn) -> Self {
        self.reorder = Some(Reordering { state, index, count, access, drop });
        self
    }

    #[inline(never)]
    fn set_rename(mut self, edit: &TextEdit, access: EditLens, commit: TxHandler, cancel: TxHandler) -> Self {
        self.rename = Some((edit.clone(), access, commit, cancel));
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let c = &k.c;
        let renaming = self.rename.is_some();
        let (ink, glyph) = if self.selected { (c.text_base, c.icon_base) } else { (c.text_muted, c.icon_muted) };
        let two_lines = self.subtitle.is_some();
        let height = self.height.unwrap_or_else(|| k.text_size(if two_lines { TWO_LINE_ROW_HEIGHT } else { ROW_HEIGHT }));
        let lead_side = k.text_size(16.0);
        let font = self.title_style.unwrap_or(if two_lines {
            TextStyle { weight: 500.0, ..k.ty.ui_compact }
        } else {
            k.ty.ui
        });
        let sub_font = self.subtitle_style.unwrap_or_else(|| k.caption());
        let name = match &self.subtitle {
            Some(sub) if !sub.is_empty() => format!("{}, {sub}", self.label),
            _ => self.label.clone(),
        };
        let focusable = !renaming && !self.select_only;
        // The row's name and description say what its texts, badge and status mark show.
        let status_words = match &self.status {
            Some(RowStatus::Busy) => Some(rune::labels::label(rune::Label::Working)),
            Some(RowStatus::Attention) => Some(rune::labels::label(rune::Label::NeedsAttention)),
            Some(RowStatus::Unread) => Some(rune::labels::label(rune::Label::Unread)),
            _ => None,
        };
        let mut desc = String::new();
        for (i, part) in [self.detail.as_deref(), self.badge.as_deref(), status_words.as_deref()]
            .into_iter()
            .flatten()
            .enumerate()
        {
            if i > 0 { desc.push_str(", "); }
            desc.push_str(part);
        }
        let mut r = row()
            .label(name)
            .description(desc)
            .w_full()
            .h(height)
            .pl(INSET + self.depth as f32 * INDENT)
            .pr(INSET)
            .gap(6.0)
            .center_y()
            .radius(k.radius.md)
            .motion(k.motion.control)
            .hover_group()
            .hover_motion(Anim::INSTANT, Anim::INSTANT)
            .focusable(focusable)
            .focus_selected(self.selected && !renaming);
        if self.select_only {
            r = r.preserve_focus_on_press(true);
        }
        r = k.interactive(r);
        if self.selected {
            r = r.fill(c.pressed);
        }
        let lead = match (self.avatar, self.icon) {
            (Some(a), _) => Some(row().key("avatar").size(lead_side, lead_side).center().child(a).a11y_hidden()),
            (None, Some(i)) => Some(icon(i, lead_side).key("icon").color(glyph).a11y_hidden()),
            _ => None,
        };
        let has_lead = lead.is_some();
        let label = match self.rename {
            Some((edit, access, commit, cancel)) => text_input(&edit, font)
                .single_line()
                .key("rename")
                .label(self.label.clone())
                .focus_selected(true)
                .focus_return("sidebar-list")
                .grow(1.0)
                .shrink()
                .color(c.text_base)
                .caret(c.text_base, k.selection())
                .on_edit_handler(access)
                .on_submit_handler(commit)
                .on_input_key_handler(KeyHandler::from_erased(move |s, ev, tx| {
                    let esc = ev.key == Key::Escape;
                    if esc { cancel.call(s, tx); }
                    esc
                })),
            None => text(self.label).key("label").font(font).color(ink).truncate().grow(1.0).shrink().a11y_hidden(),
        };
        r = match self.subtitle {
            // Two lines: the lead and the label, then the subtitle under the label.
            Some(sub) => {
                let first = row().key("line1").w_full().gap(6.0).center_y().children(lead).child(label);
                let second = text(sub).key("subtitle").font(sub_font).color(self.subtitle_color.unwrap_or(c.text_faint)).truncate().w_full().a11y_hidden();
                let second = row().key("line2").w_full().pl(if has_lead { lead_side + 6.0 } else { 0.0 }).child(second);
                r.child(col().key("lines").grow(1.0).shrink().min_w(0.0).child(first).child(second))
            }
            None => r.children(lead).child(label),
        };
        if let Some(d) = self.detail {
            r = r.child(text(d).key("detail").font(k.ty.small).color(c.text_faint).a11y_hidden());
        }
        if let Some(b) = self.badge {
            r = r.child(
                row()
                    .a11y_hidden()
                    .key("badge")
                    .h(k.text_size(16.0))
                    .px(5.0)
                    .center()
                    .radius(k.text_size(8.0))
                    .fill(c.layer_03)
                    .child(text(b).font(k.ty.small_medium).color(c.text_muted)),
            );
        }
        if let Some(t) = self.trailing {
            r = r.child(t);
        }
        if self.status.is_some() || self.close.is_some() {
            let d = k.text_size(7.0);
            let dot = |color| el().size(d, d).radius(d / 2.0).fill(color);
            let status = self.status.map(|s| match s {
                RowStatus::Busy => Spinner::new().size(k.text_size(12.0)).color(c.icon_muted).essential(self.busy_essential).build(k),
                RowStatus::Attention => dot(c.warning.icon),
                RowStatus::Unread => dot(c.bg_accent),
                RowStatus::Other(e) => e,
            });
            let side = k.icon_slot(ControlSize::Small, 20.0);
            let mut slot = row().key("status").size(side, side).center();
            if let Some(st) = status {
                let st = row().key("status-mark").size(side, side).center().child(st).a11y_hidden();
                slot = slot.child(if self.close.is_some() { st.group_opacity(1.0, 0.0) } else { st });
            }
            if let Some(on_close) = self.close {
                let close = IconButton::new(k.glyph.close).control_size(ControlSize::Small).variant(IconButtonVariant::GhostMuted).label(rune::labels::label(rune::Label::Close)).build(k);
                // Pointer only, like the row's other hover controls: the list's arrows step rows.
                slot = slot.child(close.on_press(on_close).key("close").absolute(0.0, 0.0).group_opacity(0.0, 1.0).focusable(false));
            }
            r = r.child(slot);
        }
        for a in self.acts {
            r = match a { RowAct::Press(h) => r.on_press(h), RowAct::DoublePress(h) => r.on_double_press(h) };
        }
        if let Some(re) = self.reorder {
            let lifted = re.state.dragging() == Some(re.index);
            r = r.position_in_set(re.index + 1, re.count).offset(0.0, re.state.shift(re.index));
            if lifted {
                // Follows the pointer exactly; the rest of the list springs around it.
                // Opaque, on the window's deep background, so the rows it passes don't show through.
                r = k.elevate(r.raise().offset_motion(Anim::INSTANT).fill(crate::over(c.pressed, c.bg_deep)), &k.elevation.raised);
            }
            if let Some(slop) = re.state.click_slop() {
                r = r.click_slop(slop);
            }
            r = bind_reorder(r, re.state.held(), re.index, re.count, re.access, re.drop);
        }
        // After the handlers, which would make it a button.
        r.role("listitem")
    }
}

#[inline(never)]
fn bind_reorder(mut e: El, held: bool, index: usize, count: usize, access: Lens<Reorder>, drop: ReorderDropFn) -> El {
    // While a row is held, every row hears where the pointer goes: a move its drag never
    // hears means the release was lost (the row unmounted, or a modal took the pointer).
    if held {
        let pointer_access = Rc::clone(&access);
        e = e.on_pointer_move_local_handler(PointerHandler::from_erased(move |s, p, tx| reorder_pointer(pointer_access(s), p, tx)));
    }
    e.on_drag_handler(DragHandler::from_erased(move |mut s, d, tx| {
        let moved = reorder_drag(access(s.reborrow()), index, count, d, tx);
        if let Some((from, to)) = moved { drop(s, from, to, tx); }
    }))
}

fn reorder_pointer(r: &mut Reorder, p: PointerEvent, tx: &mut Tx) {
    if r.pointer([p.window_x, p.window_y]) {
        tx.animated();
    } else {
        tx.live_only();
    }
}

fn reorder_drag(r: &mut Reorder, index: usize, count: usize, d: &Drag, tx: &mut Tx) -> Option<(usize, usize)> {
    match d.phase {
        Phase::Down => { r.press(index, d.window_point()); None }
        Phase::Move => {
            let before = (r.held(), r.dragging(), r.target(), r.offset().map(f32::to_bits));
            r.drag(index, count, d.window_point(), d.dx, d.dy, d.h);
            if (r.held(), r.dragging(), r.target(), r.offset().map(f32::to_bits)) != before {
                // The rows it passes spring aside; it follows the pointer exactly.
                tx.animated();
            } else {
                tx.live_only();
            }
            None
        }
        Phase::Up => {
            let limit = r.last_count().map_or(count, |last| count.min(last));
            if !d.cancelled() && r.dragging().is_some() {
                r.drag(index, limit, d.window_point(), d.dx, d.dy, d.h);
            }
            r.end(d.cancelled()).filter(|&(from, to)| from < limit && to < limit)
        }
    }
}

#[cfg(test)]
#[path = "sidebar_tests.rs"]
mod tests;
