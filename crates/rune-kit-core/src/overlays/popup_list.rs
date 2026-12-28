//! Anchored popup listbox (`PopupList` / `PopupItem`) for popovers filtered by an outside
//! field, such as a chat composer's `@`-mention and `/`-command popovers, and the shared list
//! inside [`crate::Combobox`].

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[cfg(test)]
use std::borrow::Cow;
#[cfg(test)]
use rune::row;
use rune::{Align, El, GrowthSpec, PointerButton, PointerEvent, ScrollPos, Side, Transition, Tx, col, el, text};

mod handlers;
mod row;

pub(super) use self::handlers::PopupHandlers;
use self::handlers::{OutsidePressFn, PopupBind, RowBuild, RowKey, outside_press_observer};
pub use self::row::PopupItem;
pub(super) use self::row::{PopupItemKind, PopupRowRef, PopupRows, SlotEl};
use self::row::{IndexedRows, PopupRowTokens, build_row, default_item_height, resolve_row_height};
use super::combobox::{builder_setters, popup_surface_setters};
use super::overlay::{Placement, anchor_origin, content_key, scrim_key};
use super::popover::{PopupSurface, fit_scroll, raised_with, scroll_area_key};
use crate::{Kit, headless};

fn panel_divider(k: &Kit, key: &'static str) -> El {
    el().key(key)
        .w_full()
        .h(k.divider_thickness())
        .fill(k.c.border_weak)
        .a11y_hidden()
}

pub(super) struct PopupListCore {
    pub(super) key: String,
    pub(super) anchor: String,
    pub(super) anchor_rect: Option<[f32; 4]>,
    pub(super) open: bool,
    pub(super) side: Side,
    pub(super) align: Align,
    pub(super) gutter: f32,
    pub(super) boundary: Option<String>,
    pub(super) width: f32,
    pub(super) max_height: f32,
    pub(super) padding: f32,
    pub(super) row_radius: Option<f32>,
    pub(super) auto_row_height: bool,
    pub(super) items: Vec<PopupItem>,
    /// Rows to show instead of `items`, built as they mount.
    pub(super) rows: Option<Rc<dyn PopupRows>>,
    pub(super) row_is_option: Option<Rc<dyn Fn(usize) -> bool>>,
    pub(super) row_is_composite: Option<Rc<dyn Fn(usize) -> bool>>,
    pub(super) header: Option<El>,
    pub(super) footer: Option<El>,
    pub(super) header_divider: bool,
    pub(super) footer_divider: bool,
    pub(super) animate_filtering: bool,
    pub(super) active: Option<usize>,
    pub(super) reveal_selected: bool,
    pub(super) viewport_key: Option<String>,
    pub(super) empty: String,
    pub(super) label: Option<String>,
    pub(super) surface: PopupSurface,
    pub(super) modal_wheel_outside: bool,
    pub(super) non_blocking_dismiss: bool,
    pub(super) exclude_anchor_press: bool,
    pub(super) exclude_dismiss_keys: Vec<String>,
    pub(super) multiselectable: bool,
}

impl PopupListCore {
    pub(super) fn new(key: String, anchor: String) -> Self {
        Self {
            key, anchor, anchor_rect: None, open: true, side: Side::Top, align: Align::Start, gutter: 4.0,
            boundary: None, width: 260.0, max_height: 240.0, padding: 4.0, row_radius: None,
            auto_row_height: false, items: Vec::new(), rows: None, row_is_option: None,
            row_is_composite: None, header: None, footer: None,
            header_divider: true, footer_divider: true, animate_filtering: false,
            active: None, reveal_selected: true, viewport_key: None, empty: "No results".into(),
            label: None, surface: PopupSurface::default(), modal_wheel_outside: false,
            non_blocking_dismiss: false, exclude_anchor_press: false,
            exclude_dismiss_keys: Vec::new(), multiselectable: false,
        }
    }

    fn build_list_inner(&mut self, k: &Kit, bind: &dyn PopupBind) -> El {
        let row_m = k.popup_row_metrics();
        let row_h = row_m.height;
        let row_r = self.row_radius.map(crate::tokens::metrics::non_neg).unwrap_or(row_m.radius);
        let items: Rc<dyn PopupRows> = match self.rows.take() {
            Some(rows) => rows,
            None => Rc::new(std::mem::take(&mut self.items)),
        };
        let count = items.len();
        let lazy_items = items.lazy_items();
        let row_is_option = lazy_items.then(|| self.row_is_option.take()).flatten();
        let row_is_composite = lazy_items.then(|| self.row_is_composite.take()).flatten();
        let active = headless::Listbox::clamp_active(self.active, count, |i| {
            row_is_option.as_ref().is_some_and(|f| !f(i)) || items.disabled(i)
        });
        let list_key: Rc<str> = self.key.as_str().into();
        let key: RowKey = {
            let (items, list_key, is_composite) =
                (items.clone(), list_key.clone(), row_is_composite.clone());
            Rc::new(move |i| {
                let id = items.id(i);
                if items.has_trailing_actions(i) || is_composite.as_ref().is_some_and(|f| f(i)) {
                    format!("{list_key}-row-{id}")
                } else {
                    match items.kind(i) {
                        PopupItemKind::Option => format!("{list_key}-option-{id}"),
                        PopupItemKind::SectionHeader => format!("{list_key}-header-{id}"),
                        PopupItemKind::Divider => format!("{list_key}-divider-{id}"),
                    }
                }
            })
        };
        let option_map: Option<(Rc<[Option<usize>]>, usize)> = if !lazy_items && items.has_non_options() {
            let mut next_opt = 0usize;
            let mut map = Vec::with_capacity(count);
            for i in 0..count {
                if items.kind(i) == PopupItemKind::Option {
                    map.push(Some(next_opt));
                    next_opt += 1;
                } else {
                    map.push(None);
                }
            }
            Some((map.into(), next_opt))
        } else if let Some(is_opt) = &row_is_option {
            let mut has_non_opt = false;
            let mut next_opt = 0usize;
            let mut map = Vec::with_capacity(count);
            for i in 0..count {
                if is_opt(i) {
                    map.push(Some(next_opt));
                    next_opt += 1;
                } else {
                    has_non_opt = true;
                    map.push(None);
                }
            }
            has_non_opt.then(|| (map.into(), next_opt))
        } else {
            None
        };
        let multiselectable = self.multiselectable;
        let auto_row_height = self.auto_row_height;
        let selected = active.map(|i| key(i));
        let row_tokens = PopupRowTokens::from_kit(k);
        let build: RowBuild = {
            let (items, list_key, is_composite) =
                (items.clone(), list_key.clone(), row_is_composite.clone());
            Rc::new(move |i, callback_h, bind| {
                let mut callback_h = Some(callback_h);
                let row_id = items.id(i);
                let outer_is_row =
                    items.has_trailing_actions(i) || is_composite.as_ref().is_some_and(|f| f(i));
                let option_pos = match &option_map {
                    Some((map, total)) => map[i].map(|pos| (pos, *total)),
                    None => Some((i, count)),
                };
                items.with_row(i, &mut |option| {
                    let default_h = default_item_height(option.kind, row_h);
                    let override_h = match option.height {
                        Some(h) => Some(Some(h)),
                        None => match callback_h.take().and_then(|f| f()) {
                            Some(Some(h)) => Some(Some(h)),
                            Some(None) if option.is_option() => Some(None),
                            Some(None) | None => None,
                        },
                    };
                    let row_height = resolve_row_height(override_h, auto_row_height, default_h);
                    build_row(
                        row_tokens,
                        &list_key,
                        &row_id,
                        outer_is_row,
                        option,
                        i,
                        option_pos,
                        active == Some(i),
                        multiselectable,
                        row_height,
                        row_r,
                        bind,
                    )
                })
            })
        };
        let mut rows = bind
            .virtual_rows(
                col().key("rows").w_full().growth(GrowthSpec::default()),
                count,
                row_h,
                &items,
                key,
                build,
            )
            .reveal_selected(self.reveal_selected)
            .virtual_selected_row(selected.as_deref());
        if items.index_keyed() && row_is_composite.is_none() {
            rows = rows.virtual_rows_version((self.key.as_str(), count));
        }
        // The viewport and the empty state both stay mounted, so the popover's height springs
        // between them as the search edits it instead of swapping one box for the other.
        let empty = count == 0;
        let has_explicit_heights = bind.has_row_heights() || items.has_known_heights();
        let variable_heights = auto_row_height || has_explicit_heights || lazy_items;
        let scroll = fit_scroll(rows);
        let scroll = if !variable_heights {
            scroll
                .h((count as f32 * row_h).min(self.max_height))
                // A window too short for the list still shows one row to scroll.
                .min_h(if empty { 0.0 } else { row_h })
        } else if empty {
            scroll.h(0.0).min_h(0.0)
        } else {
            let min_floor = if has_explicit_heights || lazy_items { 0.0 } else { row_h.min(self.max_height) };
            scroll.max_h(self.max_height).min_h(min_floor)
        };
        let vp_key = self.viewport_key.as_deref().unwrap_or("viewport");
        let mut listbox = headless::Listbox::new(vp_key)
            .container(scroll.clip_soft(0.0))
            .focus_group(false)
            .emit_orientation(false);
        if multiselectable {
            listbox = listbox.multiselectable(true);
        }
        if let Some(label) = self.label.as_deref() {
            listbox = listbox.label(label);
        }
        let viewport = bind.bind_viewport(listbox.build());
        col()
            .key("list")
            .hit().preserve_focus_on_press(true)
            .w_full()
            .shrink()
            .min_h(0.0)
            .child(crate::scroll_bar(k, &scroll_area_key(&self.key), vp_key, viewport).w_full().shrink().min_h(0.0))
            .child(
                el().key("empty")
                    .h(if empty { row_h } else { 0.0 })
                    .px(8.0)
                    .center_y()
                    .clip_soft(0.0)
                    .pixel_snap(empty)
                    .opacity(if empty { 1.0 } else { 0.0 })
                    .child(text(std::mem::take(&mut self.empty)).font(k.ty.ui_compact).color(k.c.text_weak)),
            )
    }

    pub(super) fn build_list(mut self, k: &Kit, bind: &dyn PopupBind) -> El {
        let header = self.header.take();
        let footer = self.footer.take();
        let has_chrome = header.is_some() || footer.is_some();
        let list = self.build_list_inner(k, bind);
        if !has_chrome {
            return list;
        }
        let mut panel = col().key("panel").w_full().shrink().min_h(0.0);
        if let Some(header) = header {
            panel = panel.child(col().key("header").w_full().child(header));
            if self.header_divider {
                panel = panel.child(panel_divider(k, "header-divider"));
            }
        }
        let list = if self.padding > 0.0 { list.padding(self.padding) } else { list };
        panel = panel.child(list);
        if let Some(footer) = footer {
            if self.footer_divider {
                panel = panel.child(panel_divider(k, "footer-divider"));
            }
            panel = panel.child(col().key("footer").w_full().child(footer));
        }
        panel
    }

    fn build(mut self, k: &Kit, layer: &mut Vec<El>, bind: &dyn PopupBind, outside_observer: Option<El>) {
        if !self.open {
            return;
        }
        let dismiss = (!self.non_blocking_dismiss)
            .then(|| bind.scrim(scrim_key(&self.key)))
            .flatten()
            .map(|s| if self.modal_wheel_outside { s.wheel_dismiss_below(true) } else { s });
        let key = content_key(&self.key);
        let (anchor, anchor_rect, side, align, gutter, boundary) = (
            self.anchor.clone(),
            self.anchor_rect,
            self.side,
            self.align,
            self.gutter,
            self.boundary.clone(),
        );
        let (width, padding, instant, surface_cfg) =
            (self.width, self.padding, !self.animate_filtering, self.surface);
        let header = self.header.take();
        let footer = self.footer.take();
        let header_divider = self.header_divider;
        let footer_divider = self.footer_divider;
        let has_chrome = header.is_some() || footer.is_some();
        let list = self.build_list_inner(k, bind);

        let mut content = col()
            .key(key)
            .preserve_focus_on_press(true)
            .w(width)
            .child(crate::headless::dialog_focus_shield());
        if !has_chrome {
            content = content.padding(padding);
        }
        if let Some(observer) = outside_observer {
            content = content.child(observer);
        }
        if let Some(header) = header {
            content = content.child(col().key("header").w_full().child(header));
            if header_divider {
                content = content.child(panel_divider(k, "header-divider"));
            }
        }
        let list = if has_chrome && padding > 0.0 { list.padding(padding) } else { list };
        content = content.child(list);
        if let Some(footer) = footer {
            if footer_divider {
                content = content.child(panel_divider(k, "footer-divider"));
            }
            content = content.child(col().key("footer").w_full().child(footer));
        }
        if instant {
            content = content.instant_changes();
        }
        if let Some(s) = dismiss {
            let s = if !anchor.is_empty() { s.anchored_backdrop(anchor.clone()) } else { s };
            layer.push(s);
        }
        let surface = raised_with(k, content, k.radius.md, surface_cfg);
        let mut placement = crate::FloatingPlacement::new(Placement::from_parts(side, align)).gap(gutter);
        if let Some(boundary) = boundary {
            placement = placement.boundary(boundary);
        }
        let positioned = match anchor_rect {
            Some(rect) => {
                let el = placement.apply_rect(surface, rect);
                if !anchor.is_empty() { el.anchored_scope(anchor) } else { el }
            }
            None => placement.apply(surface, &anchor),
        };
        layer.push(
            positioned
                .transition(Transition::scale_anchor(0.96, anchor_origin(side, align)))
                .token_motion(k.motion.overlay),
        );
    }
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
    /// Anchor to the element keyed `anchor`, clearing any prior [`Self::anchor_rect`].
    pub fn anchor(mut self, anchor: impl Into<String>) -> Self {
        self.core.anchor = anchor.into();
        self.core.anchor_rect = None;
        self
    }
    /// Anchor to `anchor` with explicit side, alignment and offset, as [`El::anchored`], clearing
    /// any prior [`Self::anchor_rect`].
    pub fn anchored(mut self, anchor: impl Into<String>, side: Side, align: Align, gap: f32) -> Self {
        self.core.anchor = anchor.into();
        self.core.anchor_rect = None;
        (self.core.side, self.core.align, self.core.gutter) = (side, align, gap);
        self
    }
    /// Anchor to an explicit window-point rect `[x, y, w, h]` (such as a text caret from
    /// `Cx::caret`) via [`El::anchored_rect_fit`](rune::El::anchored_rect_fit). Any non-empty
    /// anchor key passed to [`Self::new`] is preserved as [`El::anchored_scope`](rune::El::anchored_scope)
    /// so the list stays live inside enclosing modals.
    pub fn anchor_rect(mut self, rect: [f32; 4]) -> Self {
        self.core.anchor_rect = Some(rect);
        self
    }
    /// Anchor to an explicit window-point rect `[x, y, w, h]` with explicit side, alignment, and
    /// gap, preserving any non-empty anchor key as [`El::anchored_scope`](rune::El::anchored_scope).
    pub fn anchored_rect(mut self, rect: [f32; 4], side: Side, align: Align, gap: f32) -> Self {
        self.core.anchor_rect = Some(rect);
        (self.core.side, self.core.align, self.core.gutter) = (side, align, gap);
        self
    }
    pub fn placement(mut self, placement: Placement) -> Self {
        (self.core.side, self.core.align) = placement.split();
        self
    }
    popup_surface_setters!(core.surface);
    builder_setters! {
        [set] side(side: Side) => core.side;
        [set] align(align: Align) => core.align;
        [set] offset(gap: f32) => core.gutter;
        [set] gutter(gap: f32) => core.gutter;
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
        /// # extern crate rune_kit_core as rune_kit;
        /// use rune_kit::PopupList;
        ///
        /// struct App;
        /// let _list = PopupList::<App>::new("entities", "click").boundary("viewport-pane");
        /// ```
        [non_empty] boundary(boundary_key: impl Into<String>) => core.boundary;
        [set] open(open: bool) => core.open;
        [set] width(width: f32) => core.width;
        [set] max_height(max_height: f32) => core.max_height;
        /// Space between the popover's edge and its rows, in points (default 4). When
        /// [`Self::header`] or [`Self::footer`] is set, this padding moves onto the list wrapper
        /// so header/footer dividers span edge-to-edge.
        [set] padding(padding: f32) => core.padding;
        /// Corner radius of each row's highlight, in points (overrides `Kit::metrics.popup_row`).
        [some] row_radius(radius: f32) => core.row_radius;
        /// Optional header slot mounted above the list (such as a search bar or filter tabs).
        /// Separated by an edge-to-edge divider unless [`Self::header_divider`]`(false)` is set.
        [some] header(header: El) => core.header;
        /// Optional footer slot mounted below the list (such as a keyboard hint bar or action).
        /// Separated by an edge-to-edge divider unless [`Self::footer_divider`]`(false)` is set.
        [some] footer(footer: El) => core.footer;
        /// Shows or hides the hairline divider below [`Self::header`] (default `true`).
        [set] header_divider(show: bool) => core.header_divider;
        /// Shows or hides the hairline divider above [`Self::footer`] (default `true`).
        [set] footer_divider(show: bool) => core.footer_divider;
        /// Animate a change to the rows: the popover springs to its new height, and the rows it
        /// drops fade out where they stood (a 0.24 s spring) as the new ones fade in (0.3 s).
        /// Off by default, so a list that follows each keystroke swaps at once. Opening, closing
        /// and the hover highlight animate either way.
        [set] animate_filtering(animate: bool) => core.animate_filtering;
        [set] active(active: Option<usize>) => core.active;
        /// Automatically scrolls the active row into view when [`Self::active`] changes (default
        /// `true`). Set `false` when managing scroll position manually.
        [set] reveal_selected(reveal: bool) => core.reveal_selected;
        /// Overrides the element key of the scrollable listbox viewport (default `"viewport"`),
        /// allowing callers to target it with `Tx::scroll_to` or `Tx::read_scroll_offset`.
        /// Passing an empty string restores `"viewport"`.
        [non_empty] viewport_key(key: impl Into<String>) => core.viewport_key;
        [into] empty_message(text: impl Into<String>) => core.empty;
        [some_into] label(label: impl Into<String>) => core.label;
        /// Like [`Self::on_active`], also passing [`Tx`] so live-preview callers can call
        /// [`Tx::live_only`] and avoid full-view commits.
        [rc] on_active_tx(f: impl Fn(&mut S, usize, &mut Tx) + 'static) => handlers.on_active;
        /// Like [`Self::on_hover_change`], also passing [`Tx`] so live-preview callers can update
        /// [`rune::Live`] state and call [`Tx::live_only`] without committing the view.
        [rc] on_hover_change_tx(f: impl Fn(&mut S, Option<usize>, &mut Tx) + 'static) => handlers.on_hover_change;
        [rc] on_choose(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.on_choose;
        [rc] on_close(f: impl Fn(&mut S) + 'static) => handlers.on_close;
        /// Observes scroll offset updates on the list's scroll viewport, chained via
        /// [`El::chain_scroll_offset`](rune::El::chain_scroll_offset) so built-in hover gating
        /// continues working alongside it.
        [rc] on_scroll_offset(f: impl Fn(ScrollPos) + 'static) => handlers.on_scroll_offset;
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
        /// # extern crate rune_kit_core as rune_kit;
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
        [rc] on_outside_press(f: impl Fn(&mut S, PointerButton, PointerEvent, &mut Tx) + 'static) => on_outside_press;
        /// Dismisses the popup list on a non-momentum wheel event outside its surface and forwards
        /// that wheel to what lies beneath (matching [`El::modal_wheel_outside`](rune::El::modal_wheel_outside))
        /// without stealing keyboard focus from the outside field.
        ///
        /// Off by default (`false`). Requires [`Self::on_close`] (in any order) and applies when the
        /// blocking scrim is active (`non_blocking_dismiss(false)`).
        [set] modal_wheel_outside(enabled: bool) => core.modal_wheel_outside;
        /// Dismisses on outside pointer presses without mounting a blocking scrim (`false` by default).
        ///
        /// When `true` (and [`Self::on_close`] or [`Self::on_outside_press`] is set, in any order),
        /// no full-window scrim is pushed to `layer`; instead, a hidden pinned child covering the
        /// popup surface passively observes window presses via
        /// [`El::on_any_press`](rune::El::on_any_press), leaving the returned surface element's own
        /// `on_any_press` slot untouched if a caller attaches one. When a press lands outside the
        /// popup's bounds, [`Self::on_outside_press`] (if set) runs first, then [`Self::on_close`]
        /// (if set, for primary, secondary, and middle presses; `Back`, `Forward`, and `Other` are
        /// ignored), letting underlying clicks (such as toolbar or dock buttons), hover, and wheel
        /// events pass straight through.
        ///
        /// ```
        /// # extern crate rune_kit_core as rune_kit;
        /// use rune_kit::PopupList;
        ///
        /// struct App { open: bool }
        /// let _list = PopupList::<App>::new("entities", "click")
        ///     .on_close(|s: &mut App| s.open = false)
        ///     .non_blocking_dismiss(true);
        /// ```
        [set] non_blocking_dismiss(enabled: bool) => core.non_blocking_dismiss;
        /// When `true` and [`Self::non_blocking_dismiss`] is active, ignores outside presses
        /// landing on the popup's `anchor` element (or any descendant inside it) so toggle buttons
        /// never double-toggle. Off (`false`) by default on [`PopupList`] so synchronous
        /// [`Self::on_outside_press`] ordering is preserved unless explicitly opted in.
        [set] exclude_anchor_press(exclude: bool) => core.exclude_anchor_press;
    }

    /// Excludes presses landing on the element keyed `key` (or any descendant inside it) from
    /// triggering [`Self::non_blocking_dismiss`] (`on_outside_press` and `on_close`). Empty
    /// strings are ignored.
    pub fn exclude_dismiss_key(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() && !self.core.exclude_dismiss_keys.iter().any(|k| k == &key) {
            self.core.exclude_dismiss_keys.push(key);
        }
        self
    }

    /// Excludes presses landing on any element keyed in `keys` (or any descendant inside them)
    /// from triggering [`Self::non_blocking_dismiss`]. Empty strings are ignored.
    pub fn exclude_dismiss_keys(
        mut self,
        keys: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        for key in keys {
            self = self.exclude_dismiss_key(key);
        }
        self
    }

    /// Lets mounted rows grow past the default popup row height to fit wrapped or multi-line
    /// custom labels ([`PopupItem::label_with`]) without requiring explicit heights (default
    /// `false`).
    ///
    /// When `true`, rows without an explicit height use `.min_h(row_height)` instead of fixed
    /// `.h(row_height)`, rows with an explicit height from [`PopupItem::height`] or
    /// [`Self::virtual_row_heights`] use `.min_h(h)` as a minimum floor, and the scroll viewport
    /// sizes to its measured rows up to [`Self::max_height`]. Unvisited virtual rows use the
    /// default popup row height (or any known height) as their initial estimate until mounted.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune::text;
    /// use rune_kit::{PopupItem, PopupList};
    ///
    /// struct App;
    /// let _list = PopupList::<App>::new("mentions", "composer")
    ///     .width(340.0)
    ///     .auto_row_height(true)
    ///     .items([PopupItem::new("a", "Long wrapped label")
    ///         .label_with(text("A long custom label that wraps cleanly").wrap())]);
    /// ```
    pub fn auto_row_height(mut self, on: bool) -> Self {
        self.core.auto_row_height = on;
        self
    }

    /// Supplies per-row known heights in points, forwarding to [`El::virtual_row_heights`] so
    /// scroll extents, visible-row windows, and active-row scrolling stay accurate before
    /// offscreen rows mount.
    ///
    /// Return either an `f32` or an `Option<f32>`:
    /// - `Some(h)` (finite, clamped to `>= 0.0`) fixes the mounted row to `.h(h)` by default, or
    ///   sets `.min_h(h)` when [`Self::auto_row_height`]`(true)` is also enabled.
    /// - `None` (or non-finite values) lets the mounted row auto-measure from its content with
    ///   `.min_h(row_height)` while using `row_height` as the unvisited estimate.
    ///
    /// Explicit per-item heights from [`PopupItem::height`] take precedence over this callback.
    /// Pair with [`Self::virtual_row_heights_version`] on large lists so steady frames skip
    /// rescanning offscreen rows.
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{PopupItem, PopupList};
    ///
    /// struct App { heights: Vec<Option<f32>> }
    /// let _list = PopupList::<App>::new("results", "composer")
    ///     .from_count(100, |i| PopupItem::new(format!("r-{i}"), format!("Result {i}")))
    ///     .virtual_row_heights(|s: &App, i| s.heights[i])
    ///     .virtual_row_heights_version(1u64);
    /// ```
    pub fn virtual_row_heights<H: Into<Option<f32>>>(
        mut self,
        height: impl Fn(&S, usize) -> H + 'static,
    ) -> Self {
        self.handlers.row_heights = Some(Rc::new(move |s, i| height(s, i).into()));
        self
    }

    /// Forwards a version hash to [`El::virtual_row_heights_version`] so steady frames skip the
    /// `0..count` height scan when `version` (along with row count, keys, scale, cross-axis size,
    /// and any tracked reads inside the callback) is unchanged. Bump `version` whenever any
    /// existing row's known height changes.
    pub fn virtual_row_heights_version(mut self, version: impl Hash) -> Self {
        let mut h = DefaultHasher::new();
        version.hash(&mut h);
        self.handlers.row_heights_version = Some(h.finish());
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
    fn set_indexed(mut self, count: usize, id: Option<RowKey>, row_fn: impl Fn(usize) -> PopupItem + 'static) -> Self {
        self.core.items.clear();
        self.core.rows = Some(Rc::new(IndexedRows { count, id, build: Rc::new(row_fn) }));
        self
    }
    /// Supplies `count` lazy rows built on demand by `row_fn` as `virtual_rows` mounts them,
    /// avoiding eager materialization of a full `Vec<PopupItem>` for large lists.
    ///
    /// Row elements are keyed by index (`{key}-option-{i}`), so `row_fn` is never called for
    /// unmounted rows when reconciling keys or clamping [`Self::active`]. Pair with
    /// [`Self::row_is_option`] and
    /// [`Self::row_is_composite`] when lazy rows include section headers, dividers, or trailing
    /// actions. [`Self::on_choose`] still receives the [`PopupItem::id`] returned by `row_fn(i)`.
    /// Replaces any rows set by [`Self::items`], [`Self::item`], or [`Self::from_count_keyed`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
    /// use rune_kit::{PopupItem, PopupList};
    ///
    /// struct App;
    /// let _list = PopupList::<App>::new("entities", "click")
    ///     .from_count(10_000, |i| PopupItem::new(format!("e-{i}"), format!("Entity {i}")));
    /// ```
    pub fn from_count(self, count: usize, row_fn: impl Fn(usize) -> PopupItem + 'static) -> Self {
        self.set_indexed(count, None, row_fn)
    }
    /// Like [`Self::from_count`], using a cheap `id_fn` to derive stable row element keys
    /// (`{key}-option-{id}`) without invoking `row_fn` for unmounted rows — useful with
    /// [`Self::animate_filtering`] or `aria-activedescendant`. Replaces any rows set by
    /// [`Self::items`], [`Self::item`], or [`Self::from_count`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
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
        self,
        count: usize,
        id_fn: impl Fn(usize) -> String + 'static,
        row_fn: impl Fn(usize) -> PopupItem + 'static,
    ) -> Self {
        self.set_indexed(count, Some(Rc::new(id_fn)), row_fn)
    }
    /// Supplies a lightweight predicate for lazy [`Self::from_count`] / [`Self::from_count_keyed`]
    /// lists telling which indices are options (`true`) versus section headers or dividers
    /// (`false`), keeping offscreen rows unbuilt while computing exact option-only `position` /
    /// `setSize` and active-row clamping. Ignored for eager [`Self::items`] lists.
    pub fn row_is_option(mut self, f: impl Fn(usize) -> bool + 'static) -> Self {
        self.core.row_is_option = Some(Rc::new(f));
        self
    }
    /// Supplies a lightweight predicate for lazy [`Self::from_count`] / [`Self::from_count_keyed`]
    /// lists telling which indices carry [`PopupItem::trailing_action`]s without building offscreen
    /// rows, keying their outer virtual row `{key}-row-{id}` and inner `role="option"`
    /// `{key}-option-{id}`. Ignored for eager [`Self::items`] lists.
    pub fn row_is_composite(mut self, f: impl Fn(usize) -> bool + 'static) -> Self {
        self.core.row_is_composite = Some(Rc::new(f));
        self
    }
    pub fn item(mut self, item: impl Into<PopupItem>) -> Self {
        self.core.rows = None;
        self.core.items.push(item.into());
        self
    }
    /// Called when a moving pointer enters an enabled row; suppressed during stationary-pointer
    /// scroll frames so scrolling does not commit the view. Pointer hover paints via GPU
    /// [`El::hover`] by default without setting this callback.
    pub fn on_active(self, f: impl Fn(&mut S, usize) + 'static) -> Self {
        self.on_active_tx(move |s: &mut S, index: usize, _: &mut Tx| f(s, index))
    }
    /// Called with `Some(index)` when a moving pointer enters an enabled row and `None` when it
    /// moves onto a disabled row, leaves the list viewport, or the list unmounts while hovered.
    /// Row-crossing calls are suppressed during stationary-pointer scroll frames. Moving directly
    /// between enabled rows reports `Some(next)` without an intervening `None`.
    /// Works in [`Self::build`] and [`Self::build_list`], and composes with [`Self::on_active`].
    pub fn on_hover_change(self, f: impl Fn(&mut S, Option<usize>) + 'static) -> Self {
        self.on_hover_change_tx(move |s: &mut S, hovered: Option<usize>, _: &mut Tx| f(s, hovered))
    }

    /// Builds the scrollable listbox element without anchoring it into an overlay layer, so an
    /// app can embed the list inside its own popover or panel (pass `""` for `anchor` when
    /// unused). Respects [`Self::animate_filtering`] and does not check [`Self::open`].
    ///
    /// ```
    /// # extern crate rune_kit_core as rune_kit;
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
        let mut handlers = self.handlers;
        handlers.attach_hover_slot(&self.core.key);
        let instant = !self.core.animate_filtering;
        let list = self.core.build_list(k, &handlers);
        if instant { list.instant_changes() } else { list }
    }

    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) {
        if !self.core.open {
            return;
        }
        self.handlers.attach_hover_slot(&self.core.key);
        let outside_observer = if self.core.non_blocking_dismiss {
            let mut excluded = std::mem::take(&mut self.core.exclude_dismiss_keys);
            if self.core.exclude_anchor_press
                && !self.core.anchor.is_empty()
                && !excluded.iter().any(|k| k == &self.core.anchor)
            {
                excluded.push(self.core.anchor.clone());
            }
            outside_press_observer(self.on_outside_press, self.handlers.on_close.clone(), excluded)
        } else {
            None
        };
        self.core.build(k, layer, &self.handlers, outside_observer);
    }
}

#[cfg(test)]
#[path = "popup_list_height_tests.rs"]
mod height_tests;
#[cfg(test)]
#[path = "popup_list_hover_tests.rs"]
mod hover_tests;
#[cfg(test)]
#[path = "popup_list_sections_tests.rs"]
mod sections_tests;
#[cfg(test)]
#[path = "popup_list_tests.rs"]
mod tests;
