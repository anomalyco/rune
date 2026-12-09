//! Anchored popup listbox (`PopupList` / `PopupItem`) for popovers filtered by an outside
//! field, such as a chat composer's `@`-mention and `/`-command popovers, and the shared list
//! inside [`crate::Combobox`].

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use rune::{Align, Color, El, GrowthSpec, PointerButton, PointerEvent, Side, Transition, Tx, TxHandler, col, el, row, text};

use super::overlay::{Placement, anchor_origin, content_key, scrim, scrim_key};
use super::popover::{PopupSurface, fit_scroll, raised_with, scroll_area_key};
use crate::{ComboboxOption, Kit, headless};

/// One row in a [`PopupList`]: `PopupItem::new("review", "/review").description("Review changes")`.
#[derive(Clone)]
pub struct PopupItem {
    id: String,
    label: String,
    label_el: Option<El>,
    description: Option<String>,
    leading: Option<El>,
    trailing: Option<El>,
    disabled: bool,
}

impl PopupItem {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            label_el: None,
            description: None,
            leading: None,
            trailing: None,
            disabled: false,
        }
    }
    /// Custom element drawn in place of the plain label text (such as highlighted match spans).
    /// The plain `label` passed to [`Self::new`] remains the option's accessible name, and the
    /// custom element is hidden from the accessibility tree so it is not read twice.
    ///
    /// ```
    /// use rune::{row, text};
    /// use rune_kit::PopupItem;
    ///
    /// let _item = PopupItem::new("review", "/review")
    ///     .label_with(row().child(text("/rev")).child(text("iew")));
    /// ```
    pub fn label_with(mut self, el: El) -> Self {
        self.label_el = Some(el);
        self
    }
    /// Secondary muted text shown after the label on the same row.
    pub fn description(mut self, text: impl Into<String>) -> Self {
        let text = text.into();
        self.description = (!text.is_empty()).then_some(text);
        self
    }
    /// Leading element before the label (an icon, avatar, or swatch).
    pub fn leading(mut self, el: El) -> Self {
        self.leading = Some(el);
        self
    }
    /// Trailing element at the right edge of the row (a keybind hint, badge, or check icon).
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing = Some(el);
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn label(&self) -> &str {
        &self.label
    }
}

impl From<&PopupItem> for PopupItem {
    fn from(item: &PopupItem) -> Self {
        item.clone()
    }
}

impl From<&ComboboxOption> for PopupItem {
    fn from(o: &ComboboxOption) -> Self {
        Self::new(&o.id, &o.label).description(&o.detail).disabled(o.disabled)
    }
}

impl From<ComboboxOption> for PopupItem {
    fn from(o: ComboboxOption) -> Self {
        Self::new(o.id, o.label).description(o.detail).disabled(o.disabled)
    }
}

/// The rows a popup list shows. It builds only those in its mounted window, asking each for its
/// item then.
pub(super) trait PopupRows {
    fn len(&self) -> usize;
    fn id(&self, i: usize) -> Cow<'_, str>;
    fn disabled(&self, i: usize) -> bool;
    fn item(&self, i: usize) -> Cow<'_, PopupItem>;
    /// True when row element keys are purely index-based (`0..len`), so `virtual_rows_version`
    /// can skip O(n) key comparison across commits with the same list key and count.
    fn index_keyed(&self) -> bool { false }
}

impl PopupRows for Vec<PopupItem> {
    fn len(&self) -> usize { self.as_slice().len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self[i].id) }
    fn disabled(&self, i: usize) -> bool { self[i].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> { Cow::Borrowed(&self[i]) }
}

struct IndexedRows {
    count: usize,
    id: Option<RowKey>,
    build: Rc<dyn Fn(usize) -> PopupItem>,
}

impl PopupRows for IndexedRows {
    fn len(&self) -> usize { self.count }
    fn id(&self, i: usize) -> Cow<'_, str> {
        match &self.id {
            Some(id) => Cow::Owned(id(i)),
            None => Cow::Owned(i.to_string()),
        }
    }
    fn disabled(&self, i: usize) -> bool { (self.build)(i).disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> { Cow::Owned((self.build)(i)) }
    fn index_keyed(&self) -> bool { self.id.is_none() }
}

type RowKey = Rc<dyn Fn(usize) -> String>;
type RowBuild = Rc<dyn Fn(usize, &dyn PopupBind) -> El>;

type ActiveFn<S> = Rc<dyn Fn(&mut S, usize, &mut Tx)>;
type HoverChangeFn<S> = Rc<dyn Fn(&mut S, Option<usize>, &mut Tx)>;
type ChooseFn<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type CloseFn<S> = Rc<dyn Fn(&mut S)>;
type OutsidePressFn<S> = Rc<dyn Fn(&mut S, PointerButton, PointerEvent, &mut Tx)>;

/// Suppresses row hover callbacks when scroll or layout moves rows under a stationary pointer.
#[derive(Clone, Default)]
struct HoverGate {
    moved: Rc<Cell<bool>>,
    last_pos: Rc<Cell<Option<(f32, f32)>>>,
}

impl HoverGate {
    fn record_move(&self, p: PointerEvent) {
        let pos = (p.window_x, p.window_y);
        if self.last_pos.replace(Some(pos)) != Some(pos) { self.moved.set(true); }
    }
    fn on_scroll(&self) { self.moved.set(false); }
    fn clear(&self) { self.moved.set(false); self.last_pos.set(None); }
    fn take(&self) -> bool { self.moved.replace(false) }
}

pub(super) trait PopupBind {
    fn bind_disabled_item(&self, item: El) -> El;
    fn bind_item(&self, item: El, index: usize, id: String) -> El;
    fn bind_viewport(&self, viewport: El) -> El;
    fn scrim(&self, key: String) -> Option<El>;
    fn bind_content(&self, content: El) -> El;
    /// `list` as a virtual list of `count` rows keyed by `key` and built by `build` with these
    /// handlers, as each mounts.
    fn virtual_rows(&self, list: El, count: usize, row_h: f32, key: RowKey, build: RowBuild) -> El;
}

pub(super) struct PopupHandlers<S> {
    pub(super) on_active: Option<ActiveFn<S>>,
    pub(super) on_hover_change: Option<HoverChangeFn<S>>,
    pub(super) on_choose: Option<ChooseFn<S>>,
    pub(super) on_close: Option<CloseFn<S>>,
    gate: HoverGate,
}

impl<S> Default for PopupHandlers<S> {
    fn default() -> Self {
        Self { on_active: None, on_hover_change: None, on_choose: None, on_close: None, gate: HoverGate::default() }
    }
}

impl<S: 'static> PopupBind for PopupHandlers<S> {
    fn bind_disabled_item(&self, mut item: El) -> El {
        if let Some(on_hover_change) = &self.on_hover_change {
            let (on_hover_change, gate) = (on_hover_change.clone(), self.gate.clone());
            item = item.on_hover_handler(TxHandler::new(move |s: &mut S, tx: &mut Tx| {
                if !gate.take() { tx.live_only(); return; }
                on_hover_change(s, None, tx);
            }));
        }
        item.on_press(|_: &mut S| {})
    }

    fn bind_item(&self, mut item: El, index: usize, id: String) -> El {
        if self.on_active.is_some() || self.on_hover_change.is_some() {
            let (on_active, on_hover_change, gate) =
                (self.on_active.clone(), self.on_hover_change.clone(), self.gate.clone());
            item = item.on_hover_handler(TxHandler::new(move |s: &mut S, tx: &mut Tx| {
                if !gate.take() { tx.live_only(); return; }
                if let Some(f) = &on_active { f(s, index, tx); }
                if let Some(f) = &on_hover_change { f(s, Some(index), tx); }
            }));
        }
        if let Some(on_choose) = &self.on_choose {
            let on_choose = on_choose.clone();
            item.on_press(move |s: &mut S, tx: &mut Tx| on_choose(s, &id, tx))
        } else {
            item.on_press(|_: &mut S| {})
        }
    }

    fn bind_viewport(&self, viewport: El) -> El {
        if self.on_active.is_none() && self.on_hover_change.is_none() {
            return viewport;
        }
        let (move_gate, scroll_gate, leave_gate) = (self.gate.clone(), self.gate.clone(), self.gate.clone());
        let on_hover_change = self.on_hover_change.clone();
        viewport
            .on_pointer_move_any(move |p, tx| { move_gate.record_move(p); tx.live_only(); })
            .chain_scroll_offset(move |_| scroll_gate.on_scroll())
            .on_hover_change(move |s: &mut S, inside: bool, tx: &mut Tx| {
                if inside { tx.live_only(); return; }
                leave_gate.clear();
                match &on_hover_change {
                    Some(f) => f(s, None, tx),
                    None => tx.live_only(),
                }
            })
    }

    fn scrim(&self, key: String) -> Option<El> {
        self.on_close.as_ref().map(|close| {
            let close = close.clone();
            scrim(key, move |s: &mut S| close(s))
        })
    }

    fn bind_content(&self, content: El) -> El {
        content.on_press(|_: &mut S| {})
    }

    fn virtual_rows(&self, list: El, count: usize, row_h: f32, key: RowKey, build: RowBuild) -> El {
        let bind = PopupHandlers::<S> {
            on_active: self.on_active.clone(),
            on_hover_change: self.on_hover_change.clone(),
            on_choose: self.on_choose.clone(),
            on_close: None,
            gate: self.gate.clone(),
        };
        list.virtual_rows(count, row_h, move |_: &S, i| Cow::Owned(key(i)), move |_: &S, i| build(i, &bind))
    }
}

pub(super) struct PopupListCore {
    pub(super) key: String,
    pub(super) anchor: String,
    pub(super) open: bool,
    pub(super) side: Side,
    pub(super) align: Align,
    pub(super) gutter: f32,
    pub(super) boundary: Option<String>,
    pub(super) width: f32,
    pub(super) max_height: f32,
    pub(super) padding: f32,
    pub(super) row_radius: Option<f32>,
    pub(super) items: Vec<PopupItem>,
    /// Rows to show instead of `items`, built as they mount.
    pub(super) rows: Option<Rc<dyn PopupRows>>,
    pub(super) animate_filtering: bool,
    pub(super) active: Option<usize>,
    pub(super) empty: String,
    pub(super) label: Option<String>,
    pub(super) surface: PopupSurface,
    pub(super) modal_wheel_outside: bool,
    pub(super) non_blocking_dismiss: bool,
}

impl PopupListCore {
    pub(super) fn new(key: String, anchor: String) -> Self {
        Self {
            key,
            anchor,
            open: true,
            side: Side::Top,
            align: Align::Start,
            gutter: 4.0,
            boundary: None,
            width: 260.0,
            max_height: 240.0,
            padding: 4.0,
            row_radius: None,
            items: Vec::new(),
            rows: None,
            animate_filtering: false,
            active: None,
            empty: "No results".into(),
            label: None,
            surface: PopupSurface::default(),
            modal_wheel_outside: false,
            non_blocking_dismiss: false,
        }
    }

    pub(super) fn build_list(mut self, k: &Kit, bind: &dyn PopupBind) -> El {
        let row_m = k.popup_row_metrics();
        let row_h = row_m.height;
        let row_r = self.row_radius.map(crate::tokens::metrics::non_neg).unwrap_or(row_m.radius);
        let items: Rc<dyn PopupRows> = match self.rows.take() {
            Some(rows) => rows,
            None => Rc::new(std::mem::take(&mut self.items)),
        };
        let count = items.len();
        let active = headless::Listbox::clamp_active(self.active, count, |i| items.disabled(i));
        let prefix: Rc<str> = format!("{}-option-", self.key).into();
        let key: RowKey = {
            let (items, prefix) = (items.clone(), prefix.clone());
            Rc::new(move |i| format!("{prefix}{}", items.id(i)))
        };
        let selected = active.map(|i| key(i));
        let build: RowBuild = {
            let (items, k) = (items.clone(), Rc::new(k.clone()));
            Rc::new(move |i, bind| build_row(&k, &items.item(i), i, count, active == Some(i), row_h, row_r, bind))
        };
        let mut rows = bind
            .virtual_rows(col().key("rows").w_full().growth(GrowthSpec::default()), count, row_h, key, build)
            .reveal_selected(true)
            .virtual_selected_row(selected.as_deref());
        if items.index_keyed() {
            rows = rows.virtual_rows_version((self.key.as_str(), count));
        }
        // The viewport and the empty state both stay mounted, so the popover's height springs
        // between them as the search edits it instead of swapping one box for the other.
        let empty = count == 0;
        let mut listbox = headless::Listbox::new("viewport")
            .container(
                fit_scroll(rows)
                    .h((count as f32 * row_h).min(self.max_height))
                    // A window too short for the list still shows one row to scroll.
                    .min_h(if empty { 0.0 } else { row_h })
                    .clip_soft(0.0),
            )
            .focus_group(false)
            .emit_orientation(false);
        if let Some(label) = self.label.as_deref() {
            listbox = listbox.label(label);
        }
        let viewport = bind.bind_viewport(listbox.build());
        col()
            .key("list")
            .preserve_focus_on_press(true)
            .w_full()
            .shrink()
            .min_h(0.0)
            .child(crate::scroll_bar(k, &scroll_area_key(&self.key), "viewport", viewport).w_full().shrink().min_h(0.0))
            .child(
                el().key("empty")
                    .h(if empty { row_h } else { 0.0 })
                    .px(8.0)
                    .center_y()
                    .clip_soft(0.0)
                    .opacity(if empty { 1.0 } else { 0.0 })
                    .child(text(self.empty).font(k.ty.ui_compact).color(k.c.text_weak)),
            )
    }

    fn build(self, k: &Kit, layer: &mut Vec<El>, bind: &dyn PopupBind, outside_observer: Option<El>) {
        if !self.open {
            return;
        }
        let non_blocking = self.non_blocking_dismiss;
        let dismiss = (!non_blocking)
            .then(|| bind.scrim(scrim_key(&self.key)))
            .flatten()
            .map(|s| if self.modal_wheel_outside { s.wheel_dismiss_below(true) } else { s });
        let key = content_key(&self.key);
        let anchor = self.anchor.clone();
        let side = self.side;
        let align = self.align;
        let gutter = self.gutter;
        let boundary = self.boundary.clone();
        let width = self.width;
        let padding = self.padding;
        let instant = !self.animate_filtering;
        let surface_cfg = self.surface;
        let list = self.build_list(k, bind);
        let mut content = bind.bind_content(
            col()
                .key(key)
                .preserve_focus_on_press(true)
                .w(width)
                .padding(padding),
        );
        if let Some(observer) = outside_observer {
            content = content.child(observer);
        }
        content = content.child(list);
        if instant {
            content = content.instant_changes();
        }
        if let Some(s) = dismiss {
            layer.push(s);
        }
        let surface = raised_with(k, content, k.radius.md, surface_cfg);
        let mut placement = crate::FloatingPlacement::new(Placement::from_parts(side, align)).gap(gutter);
        if let Some(boundary) = boundary {
            placement = placement.boundary(boundary);
        }
        layer.push(
            placement
                .apply(surface, &anchor)
                .transition(Transition::scale_anchor(0.96, anchor_origin(side, align)))
                .token_motion(k.motion.overlay),
        );
    }
}

/// Option row `i` of `count`, highlighted when `active`.
#[allow(clippy::too_many_arguments)]
fn build_row(k: &Kit, option: &PopupItem, i: usize, count: usize, active: bool, row_h: f32, row_r: f32, bind: &dyn PopupBind) -> El {
    let mut item = row()
        .w_full()
        .h(row_h)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(row_r)
        .transition(Transition::opacity())
        .fill(if active { k.c.hover } else { Color::TRANSPARENT });
    if !active && !option.disabled {
        item = k.apply_hover_motion(item.hover(k.c.hover));
    }
    if let Some(leading) = &option.leading {
        item = item.child(leading.clone());
    }
    if let Some(desc) = option.description.as_deref().filter(|d| !d.is_empty()) {
        let label = match &option.label_el {
            Some(el) => el.clone().shrink().a11y_hidden(),
            None => text(&option.label).font(k.ty.ui_compact).color(k.c.text_base).shrink().truncate().a11y_hidden(),
        };
        item = item
            .child(label)
            .child(text(desc).key("description").font(k.ty.ui_compact).color(k.c.text_weak).grow(1.0).shrink().truncate().a11y_hidden());
    } else {
        let label = match &option.label_el {
            Some(el) => el.clone().grow(1.0).shrink().a11y_hidden(),
            None => text(&option.label).font(k.ty.ui_compact).color(k.c.text_base).grow(1.0).shrink().truncate().a11y_hidden(),
        };
        item = item.child(label);
    }
    if let Some(trailing) = &option.trailing {
        item = item.child(trailing.clone());
    }
    let mut h_item = headless::ListboxItem::new(&option.id, &option.label)
        .disabled(option.disabled)
        .visual(item);
    if let Some(desc) = option.description.as_deref() {
        h_item = h_item.description(desc);
    }
    let item = h_item.build_virtual_option(i, count, active);
    if option.disabled {
        bind.bind_disabled_item(k.disabled_dim(item, true))
    } else {
        bind.bind_item(item, i, option.id.clone())
    }
}

/// Passive outside-press observer mounted on a hidden pinned child covering `{key}-content`'s
/// full layout box (Rune borders take no layout space), leaving the returned surface element's
/// own `on_any_press` slot free for callers.
fn outside_press_observer<S: 'static>(
    on_outside_press: Option<OutsidePressFn<S>>,
    on_close: Option<CloseFn<S>>,
) -> Option<El> {
    if on_outside_press.is_none() && on_close.is_none() {
        return None;
    }
    Some(
        el().key("dismiss-observer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .a11y_hidden()
            .on_any_press(move |s: &mut S, btn, p, tx| {
                if p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h {
                    if let Some(outside) = &on_outside_press {
                        outside(s, btn, p, tx);
                    }
                    if let Some(close) = &on_close {
                        close(s);
                    }
                }
            }),
    )
}

/// An anchored popup listbox driven by an outside field:
/// `PopupList::new("mentions", "composer").open(s.open).items(items).active(s.active).build(&k, &mut layer)`.
///
/// The popup takes no keyboard focus, so focus and typing stay in the app's field while it is
/// open. Moving `active` in app state scrolls the active option into view.
pub struct PopupList<S> {
    core: PopupListCore,
    handlers: PopupHandlers<S>,
    on_outside_press: Option<OutsidePressFn<S>>,
}

impl<S: 'static> PopupList<S> {
    pub fn new(key: impl Into<String>, anchor: impl Into<String>) -> Self {
        Self {
            core: PopupListCore::new(key.into(), anchor.into()),
            handlers: PopupHandlers::default(),
            on_outside_press: None,
        }
    }
    pub fn anchor(mut self, anchor: impl Into<String>) -> Self { self.core.anchor = anchor.into(); self }
    /// Anchor to `anchor` with explicit side, alignment and offset, as [`El::anchored`].
    pub fn anchored(mut self, anchor: impl Into<String>, side: Side, align: Align, gap: f32) -> Self {
        self.core.anchor = anchor.into();
        self.core.side = side;
        self.core.align = align;
        self.core.gutter = gap;
        self
    }
    pub fn placement(mut self, placement: Placement) -> Self {
        (self.core.side, self.core.align) = placement.split();
        self
    }
    pub fn side(mut self, side: Side) -> Self { self.core.side = side; self }
    pub fn align(mut self, align: Align) -> Self { self.core.align = align; self }
    pub fn offset(mut self, gap: f32) -> Self { self.core.gutter = gap; self }
    pub fn gutter(mut self, gap: f32) -> Self { self.core.gutter = gap; self }
    /// Confines flipping, alignment flipping, clamping, and shrinking to the element keyed
    /// `boundary_key` (intersected with the window), forwarding to
    /// [`FloatingPlacement::boundary`](crate::FloatingPlacement::boundary) and
    /// [`El::anchored_in`](rune::El::anchored_in).
    ///
    /// Passing an empty string clears any previously configured boundary and returns to clamping
    /// against the full window. Falls back to the window when no element with `boundary_key` is
    /// mounted.
    ///
    /// ```
    /// use rune_kit::PopupList;
    ///
    /// struct App;
    /// let _list = PopupList::<App>::new("entities", "click").boundary("viewport-pane");
    /// ```
    pub fn boundary(mut self, boundary_key: impl Into<String>) -> Self {
        let key = boundary_key.into();
        self.core.boundary = (!key.is_empty()).then_some(key);
        self
    }
    pub fn open(mut self, open: bool) -> Self { self.core.open = open; self }
    pub fn width(mut self, width: f32) -> Self { self.core.width = width; self }
    pub fn max_height(mut self, max_height: f32) -> Self { self.core.max_height = max_height; self }
    /// Space between the popover's edge and its rows, in points (default 4).
    pub fn padding(mut self, padding: f32) -> Self { self.core.padding = padding; self }
    /// Corner radius of each row's highlight, in points (overrides `Kit::metrics.popup_row`).
    pub fn row_radius(mut self, radius: f32) -> Self { self.core.row_radius = Some(radius); self }
    /// Blurs what the window draws behind the anchored popup surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop` when mounted with
    /// [`Self::build`]. `0.0` turns blur off; negative or non-finite values clamp to `0.0`.
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.core.surface = self.core.surface.backdrop_blur(sigma);
        self
    }
    /// Replaces the anchored popup's surface fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop` when
    /// mounted with [`Self::build`].
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.core.surface = self.core.surface.surface_fill(fill);
        self
    }
    /// The rows. A change lands at once: the popover takes its new height and rows appear and
    /// go in the same frame, even in a commit that animates the field the list follows (one
    /// with `animate_edit_layout`). [`Self::animate_filtering`] animates it instead.
    /// Replaces any lazy row source set by [`Self::from_count`] or [`Self::from_count_keyed`].
    pub fn items(mut self, items: impl IntoIterator<Item = impl Into<PopupItem>>) -> Self {
        self.core.rows = None;
        self.core.items = items.into_iter().map(Into::into).collect();
        self
    }
    /// Supplies `count` lazy rows built on demand by `row_fn` as `virtual_rows` mounts them,
    /// avoiding eager materialization of a full `Vec<PopupItem>` for large lists.
    ///
    /// Row elements are keyed by index (`{key}-option-{i}`), so `row_fn` is never called for
    /// unmounted rows when reconciling keys (at most one extra call checks `disabled` on the
    /// current [`Self::active`] index). [`Self::on_choose`] still receives the
    /// [`PopupItem::id`] returned by `row_fn(i)`. Replaces any rows set by [`Self::items`],
    /// [`Self::item`], or [`Self::from_count_keyed`].
    ///
    /// ```
    /// use rune_kit::{PopupItem, PopupList};
    ///
    /// struct App;
    /// let _list = PopupList::<App>::new("entities", "click")
    ///     .from_count(10_000, |i| PopupItem::new(format!("e-{i}"), format!("Entity {i}")));
    /// ```
    pub fn from_count(
        mut self,
        count: usize,
        row_fn: impl Fn(usize) -> PopupItem + 'static,
    ) -> Self {
        self.core.items.clear();
        self.core.rows = Some(Rc::new(IndexedRows {
            count,
            id: None,
            build: Rc::new(row_fn),
        }));
        self
    }
    /// Like [`Self::from_count`], using a cheap `id_fn` to derive stable row element keys
    /// (`{key}-option-{id}`) without invoking `row_fn` for unmounted rows — useful with
    /// [`Self::animate_filtering`] or `aria-activedescendant`. Replaces any rows set by
    /// [`Self::items`], [`Self::item`], or [`Self::from_count`].
    ///
    /// ```
    /// use rune_kit::{PopupItem, PopupList};
    ///
    /// struct App;
    /// let _list = PopupList::<App>::new("entities", "click").from_count_keyed(
    ///     10_000,
    ///     |i| format!("e-{i}"),
    ///     |i| PopupItem::new(format!("e-{i}"), format!("Entity {i}")),
    /// );
    /// ```
    pub fn from_count_keyed(
        mut self,
        count: usize,
        id_fn: impl Fn(usize) -> String + 'static,
        row_fn: impl Fn(usize) -> PopupItem + 'static,
    ) -> Self {
        self.core.items.clear();
        self.core.rows = Some(Rc::new(IndexedRows {
            count,
            id: Some(Rc::new(id_fn)),
            build: Rc::new(row_fn),
        }));
        self
    }
    /// Animate a change to the rows: the popover springs to its new height, and the rows it
    /// drops fade out where they stood (a 0.24 s spring) as the new ones fade in (0.3 s).
    /// Off by default, so a list that follows each keystroke swaps at once. Opening, closing
    /// and the hover highlight animate either way.
    pub fn animate_filtering(mut self, animate: bool) -> Self { self.core.animate_filtering = animate; self }
    pub fn item(mut self, item: impl Into<PopupItem>) -> Self {
        self.core.rows = None;
        self.core.items.push(item.into());
        self
    }
    pub fn active(mut self, active: Option<usize>) -> Self { self.core.active = active; self }
    pub fn empty_message(mut self, text: impl Into<String>) -> Self { self.core.empty = text.into(); self }
    pub fn label(mut self, label: impl Into<String>) -> Self { self.core.label = Some(label.into()); self }
    /// Called when a moving pointer enters an enabled row; suppressed during stationary-pointer
    /// scroll frames so scrolling does not commit the view. Pointer hover paints via GPU
    /// [`El::hover`] by default without setting this callback.
    pub fn on_active(self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.on_active_tx(move |s: &mut S, index: usize, _: &mut Tx| f(s, index))
    }
    /// Like [`Self::on_active`], also passing [`Tx`] so live-preview callers can call
    /// [`Tx::live_only`] and avoid full-view commits.
    pub fn on_active_tx(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.handlers.on_active = Some(Rc::new(f));
        self
    }
    /// Called with `Some(index)` when a moving pointer enters an enabled row and `None` when it
    /// moves onto a disabled row, leaves the list viewport, or the list unmounts while hovered.
    /// Row-crossing calls are suppressed during stationary-pointer scroll frames. Moving directly
    /// between enabled rows reports `Some(next)` without an intervening `None`.
    /// Works in [`Self::build`] and [`Self::build_list`], and composes with [`Self::on_active`].
    pub fn on_hover_change(self, f: impl Fn(&mut S, Option<usize>) + 'static) -> Self {
        self.on_hover_change_tx(move |s: &mut S, hovered: Option<usize>, _: &mut Tx| f(s, hovered))
    }
    /// Like [`Self::on_hover_change`], also passing [`Tx`] so live-preview callers can update
    /// [`rune::Live`] state and call [`Tx::live_only`] without committing the view.
    pub fn on_hover_change_tx(mut self, f: impl Fn(&mut S, Option<usize>, &mut Tx) + 'static) -> Self {
        self.handlers.on_hover_change = Some(Rc::new(f));
        self
    }
    pub fn on_choose(mut self, f: impl Fn(&mut S, &str, &mut Tx) + 'static) -> Self { self.handlers.on_choose = Some(Rc::new(f)); self }
    pub fn on_close(mut self, f: impl Fn(&mut S) + 'static) -> Self { self.handlers.on_close = Some(Rc::new(f)); self }
    /// Called on pointer button-down outside the popup surface when [`Self::non_blocking_dismiss`]
    /// is `true` (in any builder call order), receiving the pressed [`PointerButton`], a
    /// [`PointerEvent`] relative to the popup surface's layout box (plus window coordinates), and
    /// the action's [`Tx`].
    ///
    /// Runs before [`Self::on_close`] (so popup state is still intact when inspecting or recording
    /// dismissal context, such as flagging an underlying canvas to swallow the dismissing click)
    /// and before the underlying target's press handler. Also works without [`Self::on_close`] for
    /// conditional dismissal by button or coordinates. Applies only to [`Self::build`]; when
    /// `non_blocking_dismiss` is `false`, the blocking scrim intercepts outside presses instead
    /// and this callback is not invoked.
    ///
    /// ```
    /// use rune::{PointerButton, PointerEvent, Tx};
    /// use rune_kit::PopupList;
    ///
    /// struct App { open: bool, swallow_canvas: bool }
    /// let _list = PopupList::<App>::new("entities", "click")
    ///     .non_blocking_dismiss(true)
    ///     .on_outside_press(|s: &mut App, btn: PointerButton, _p: PointerEvent, _tx: &mut Tx| {
    ///         s.swallow_canvas = btn == PointerButton::Primary;
    ///     })
    ///     .on_close(|s: &mut App| s.open = false);
    /// ```
    pub fn on_outside_press(
        mut self,
        f: impl Fn(&mut S, PointerButton, PointerEvent, &mut Tx) + 'static,
    ) -> Self {
        self.on_outside_press = Some(Rc::new(f));
        self
    }
    /// Dismisses the popup list on a non-momentum wheel event outside its surface and forwards
    /// that wheel to what lies beneath (matching [`El::modal_wheel_outside`](rune::El::modal_wheel_outside))
    /// without stealing keyboard focus from the outside field.
    ///
    /// Off by default (`false`). Requires [`Self::on_close`] (in any order) and applies when the
    /// blocking scrim is active (`non_blocking_dismiss(false)`).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.core.modal_wheel_outside = enabled;
        self
    }
    /// Dismisses on outside pointer presses without mounting a blocking scrim (`false` by default).
    ///
    /// When `true` (and [`Self::on_close`] or [`Self::on_outside_press`] is set, in any order),
    /// no full-window scrim is pushed to `layer`; instead, a hidden pinned child covering the
    /// popup surface passively observes window presses via
    /// [`El::on_any_press`](rune::El::on_any_press), leaving the returned surface element's own
    /// `on_any_press` slot untouched if a caller attaches one. When a press lands outside the
    /// popup's bounds, [`Self::on_outside_press`] (if set) runs first, then [`Self::on_close`]
    /// (if set), letting underlying clicks (such as toolbar or dock buttons), hover, and wheel
    /// events pass straight through.
    ///
    /// ```
    /// use rune_kit::PopupList;
    ///
    /// struct App { open: bool }
    /// let _list = PopupList::<App>::new("entities", "click")
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .non_blocking_dismiss(true);
    /// ```
    pub fn non_blocking_dismiss(mut self, enabled: bool) -> Self {
        self.core.non_blocking_dismiss = enabled;
        self
    }

    /// Builds the scrollable listbox element without anchoring it into an overlay layer, so an
    /// app can embed the list inside its own popover or panel (pass `""` for `anchor` when
    /// unused). Respects [`Self::animate_filtering`] and does not check [`Self::open`].
    ///
    /// ```
    /// use rune_kit::{Kit, PopupItem, PopupList};
    ///
    /// struct App;
    /// let k = Kit::neutral(true);
    /// let _el = PopupList::<App>::new("completions", "")
    ///     .label("Completions")
    ///     .items([PopupItem::new("open", "Open")])
    ///     .build_list(&k);
    /// ```
    pub fn build_list(self, k: &Kit) -> El {
        let instant = !self.core.animate_filtering;
        let list = self.core.build_list(k, &self.handlers);
        if instant { list.instant_changes() } else { list }
    }

    pub fn build(self, k: &Kit, layer: &mut Vec<El>) {
        if !self.core.open {
            return;
        }
        let outside_observer = if self.core.non_blocking_dismiss {
            outside_press_observer(self.on_outside_press, self.handlers.on_close.clone())
        } else {
            None
        };
        self.core.build(k, layer, &self.handlers, outside_observer);
    }
}

#[cfg(test)]
#[path = "popup_list_hover_tests.rs"]
mod hover_tests;
#[cfg(test)]
#[path = "popup_list_tests.rs"]
mod tests;
