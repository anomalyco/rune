//! Searchable select: Popover + TextInput + virtual rows. Keyboard contract follows
//! `@opencode/ui`'s `use-filtered-list`: looping arrows, Ctrl-N/P, composition-safe Enter,
//! and editor modifiers left to the text field. Fuzzy scores are Rune's own ordering.
//!
//! State machine, option types, filtering, keyboard navigation, and toggle transitions delegate
//! directly to [`crate::headless`] (`rune-headless`). Pointer hover paints via GPU [`El::hover`]
//! independently of keyboard [`ComboboxState::active`].

use std::borrow::Cow;
use std::rc::Rc;

use rune::{Color, El, Icon, Tx, col, el, icon, row};
pub use rune_headless::{
    ComboboxEffect, ComboboxEvent, ComboboxOption, ComboboxPhase, ComboboxState,
};
use rune_headless::{
    ComboboxFilter, ComboboxKeyOutcome, combobox_option_key, combobox_search_label,
    handle_combobox_search_key, on_combobox_search_change, resolve_combobox_trigger_label,
    toggle_combobox,
};

use super::overlay::{anchor_trigger, trigger_key};
use super::popover::{MenuWidth, PopupSurface};
use super::popup_list::{PopupHandlers, PopupListCore, PopupRows};
use crate::list_nav::page_size;
use crate::{Kit, Placement, Popover, PopupItem, Select, SelectAppearance, TextInput};

/// Generates repetitive builder setters forwarding to fields on `self` (such as `self.core.*`,
/// `self.handlers.*`, `self.headless`, or direct fields), preserving doc comments and signatures.
macro_rules! builder_setters {
    (@one $(#[$m:meta])* [set] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p; self }
    };
    (@one $(#[$m:meta])* [some] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p); self }
    };
    (@one $(#[$m:meta])* [into] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.into(); self }
    };
    (@one $(#[$m:meta])* [some_into] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p.into()); self }
    };
    (@one $(#[$m:meta])* [rc] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some(::std::rc::Rc::new($p)); self }
    };
    (@one $(#[$m:meta])* [push] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+.push($p); self }
    };
    (@one $(#[$m:meta])* [flag] $f:ident() => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self) -> Self { self.$($path).+ = true; self }
    };
    (@one $(#[$m:meta])* [opt_owned] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.map(str::to_owned); self }
    };
    (@one $(#[$m:meta])* [max0] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = $p.max(0.0); self }
    };
    (@one $(#[$m:meta])* [some_max0] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = Some($p.max(0.0)); self }
    };
    (@one $(#[$m:meta])* [non_empty] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self {
            let v: String = $p.into();
            self.$($path).+ = (!v.is_empty()).then_some(v);
            self
        }
    };
    (@one $(#[$m:meta])* [call] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f(mut self, $p: $T) -> Self { self.$($path).+ = self.$($path).+.$f($p); self }
    };
    (@one $(#[$m:meta])* [call_s($S:ident)] $f:ident($p:ident: $T:ty) => $($path:ident).+) => {
        $(#[$m])* pub fn $f<$S: 'static>(mut self, $p: $T) -> Self { self.$($path).+ = self.$($path).+.$f($p); self }
    };
    ($($(#[$meta:meta])* [$($kind:tt)+] $name:ident ($($args:tt)*) => $($path:ident).+;)*) => {
        $(crate::overlays::combobox::builder_setters!(@one $(#[$meta])* [$($kind)+] $name ($($args)*) => $($path).+);)*
    };
}
pub(crate) use builder_setters;

/// Generates `backdrop_blur` and `surface_fill` setters forwarding to a [`PopupSurface`] field.
macro_rules! popup_surface_setters {
    ($($path:ident).+) => {
        /// Blurs what the window draws behind the popup surface ([`rune::El::backdrop_blur`]),
        /// overriding [`crate::Kit::metrics`]'s `popup_backdrop`. `0.0` turns blur off; negative or
        /// non-finite values clamp to `0.0`.
        pub fn backdrop_blur(mut self, sigma: f32) -> Self { self.$($path).+ = self.$($path).+.backdrop_blur(sigma); self }
        /// Replaces the popup's surface fill colour (for example a translucent tint over
        /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
        pub fn surface_fill(mut self, fill: rune::Color) -> Self { self.$($path).+ = self.$($path).+.surface_fill(fill); self }
    };
}
pub(crate) use popup_surface_setters;

/// Generates `menu_width`, `match_trigger_width`, and `menu_min_width` setters forwarding to a
/// [`MenuWidth`] field.
macro_rules! menu_width_setters {
    ($($path:ident).+) => {
        /// Explicit width in points for the open popup (clamped to `>= 0.0`; non-finite values
        /// clear it), overriding [`Self::match_trigger_width`] and [`Self::menu_min_width`]
        /// regardless of call order while leaving the trigger's own width unchanged.
        pub fn menu_width(mut self, width: f32) -> Self { self.$($path).+ = self.$($path).+.fixed(width); self }
        /// Matches the open popup's width to the trigger's laid-out width (floored at
        /// [`Self::menu_min_width`] when set and clamped to the viewport bounds), updating when the
        /// trigger resizes. Works with both [`Self::build`] and split [`Self::build_trigger`] /
        /// [`Self::build_overlay`]; overridden by explicit [`Self::menu_width`] regardless of order.
        pub fn match_trigger_width(mut self) -> Self { self.$($path).+ = self.$($path).+.match_trigger(); self }
        /// Minimum width floor in points for the open popup (clamped to `>= 0.0`; non-finite values
        /// clear it). Floors [`Self::match_trigger_width`] (`trigger_w.max(min_w)`); overridden by
        /// explicit [`Self::menu_width`].
        pub fn menu_min_width(mut self, width: f32) -> Self { self.$($path).+ = self.$($path).+.min(width); self }
    };
}
pub(crate) use menu_width_setters;

type RowContentFn = Rc<dyn Fn(&ComboboxOption, bool) -> El>;
type RowLeadingFn = Rc<dyn Fn(&ComboboxOption) -> Option<El>>;
type RowTrailingFn = Rc<dyn Fn(&ComboboxOption, bool) -> Option<El>>;

type Access<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut ComboboxState>;
type Choose<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;
type SearchChange<S> = Rc<dyn Fn(&mut S, &str, &mut Tx)>;

trait ComboboxBind {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El;
    fn bind_popover(&self, popover: Popover) -> Popover;
    fn bind_field(
        &self,
        field: TextInput,
        options: Rc<Vec<ComboboxOption>>,
        filter: ComboboxFilter,
        key: String,
        page: usize,
    ) -> TextInput;
    fn build_list(&self, list: PopupListCore, k: &Kit) -> El;
}

/// The options a query lists, each made a row only when it mounts.
struct ComboRows {
    options: Rc<Vec<ComboboxOption>>,
    choices: Rc<[usize]>,
    current: Option<String>,
    check: &'static Icon,
    check_size: f32,
    ink: Color,
    show_check: bool,
    leading: Option<RowLeadingFn>,
    trailing: Option<RowTrailingFn>,
    render_option: Option<RowContentFn>,
}

impl PopupRows for ComboRows {
    fn len(&self) -> usize { self.choices.len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self.options[self.choices[i]].id) }
    fn disabled(&self, i: usize) -> bool { self.options[self.choices[i]].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> {
        let option = &self.options[self.choices[i]];
        let chosen = self.current.as_deref() == Some(option.id.as_str());
        let mut item = PopupItem::new(&option.id, &option.label).disabled(option.disabled);
        if let Some(leading) = self.leading.as_ref().and_then(|f| f(option)) {
            item = item.leading(leading);
        }
        if let Some(render) = &self.render_option {
            item = item.label_with(render(option, chosen));
        } else {
            item = item.description(&option.detail);
        }
        let check = self.show_check.then(|| {
            icon(self.check, self.check_size).color(self.ink).opacity(if chosen { 1.0 } else { 0.0 })
        });
        let extra_trailing = self.trailing.as_ref().and_then(|f| f(option, chosen));
        let trailing = match (extra_trailing, check) {
            (Some(extra), Some(check)) => Some(row().gap(6.0).center_y().child(extra).child(check)),
            (Some(extra), None) => Some(extra),
            (None, Some(check)) => Some(check),
            (None, None) => None,
        };
        if let Some(trailing) = trailing {
            item = item.trailing(trailing);
        }
        Cow::Owned(item)
    }
}

struct ComboboxHandlers<S> {
    access: Access<S>,
    choose: Option<Choose<S>>,
    search_change: Option<SearchChange<S>>,
}

impl<S: 'static> ComboboxBind for ComboboxHandlers<S> {
    fn bind_trigger(&self, trigger: El, current: Option<String>, key: String) -> El {
        let access = self.access.clone();
        let search_change = self.search_change.clone();
        trigger.on_press(move |s: &mut S, tx: &mut Tx| {
            let cleared = toggle_combobox(access(s), current.as_deref(), &key, tx);
            if cleared && let Some(cb) = &search_change {
                cb(s, "", tx);
            }
        })
    }

    fn bind_popover(&self, popover: Popover) -> Popover {
        let access = self.access.clone();
        popover.on_close(move |s: &mut S| access(s).close())
    }

    fn bind_field(
        &self,
        field: TextInput,
        options: Rc<Vec<ComboboxOption>>,
        filter: ComboboxFilter,
        key: String,
        page: usize,
    ) -> TextInput {
        let (edit_access, change_access, key_access) =
            (self.access.clone(), self.access.clone(), self.access.clone());
        let (change_options, change_filter, change_key) =
            (options.clone(), filter.clone(), key.clone());
        let (choose, search_change) = (self.choose.clone(), self.search_change.clone());
        field
            .on_edit(move |s: &mut S| edit_access(s).search_mut())
            .on_change(move |s: &mut S, tx| {
                let query = {
                    let state = change_access(s);
                    on_combobox_search_change(state, &change_options, &change_filter, &change_key, tx);
                    search_change.as_ref().map(|_| state.search().text.clone())
                };
                if let (Some(cb), Some(query)) = (&search_change, query) {
                    cb(s, &query, tx);
                }
            })
            .on_key(move |s: &mut S, ev, tx| {
                match handle_combobox_search_key(key_access(s), &options, &filter, &key, page, ev, tx) {
                    ComboboxKeyOutcome::Ignored => false,
                    ComboboxKeyOutcome::Handled => true,
                    ComboboxKeyOutcome::Choose(selected) => {
                        if let Some(choose) = &choose {
                            choose(s, &selected, tx);
                        }
                        true
                    }
                }
            })
    }

    fn build_list(&self, list: PopupListCore, k: &Kit) -> El {
        let (choose_access, choose) = (self.access.clone(), self.choose.clone());
        let mut handlers = PopupHandlers::<S>::default();
        handlers.on_choose = Some(Rc::new(move |s: &mut S, id: &str, tx: &mut Tx| {
            choose_access(s).close();
            if let Some(choose) = &choose {
                choose(s, id, tx);
            }
        }));
        list.build_list(k, &handlers)
    }
}

struct ComboboxCore {
    key: String,
    state: ComboboxState,
    options: Rc<Vec<ComboboxOption>>,
    filter: ComboboxFilter,
    current: Option<String>,
    current_label: Option<String>,
    placeholder: String,
    search_placeholder: Option<String>,
    search_label: Option<String>,
    empty: String,
    width: f32,
    fill: bool,
    menu_width: MenuWidth,
    max_height: f32,
    placement: Placement,
    trigger: Option<El>,
    footer: Option<El>,
    show_check: bool,
    leading: Option<RowLeadingFn>,
    trailing: Option<RowTrailingFn>,
    render_option: Option<RowContentFn>,
    disabled: bool,
    animate_filtering: bool,
    label: Option<String>,
    surface: PopupSurface,
    modal_wheel_outside: bool,
}

impl ComboboxCore {
    fn new(key: String, state: &ComboboxState, options: &[ComboboxOption]) -> Self {
        Self {
            key, state: state.clone(), options: Rc::new(options.to_vec()), filter: ComboboxFilter::BuiltIn,
            current: None, current_label: None, placeholder: String::new(), search_placeholder: None,
            search_label: None, empty: "No results".into(), width: 280.0, fill: false,
            menu_width: MenuWidth::default(), max_height: 192.0, placement: Placement::BottomStart,
            trigger: None, footer: None, show_check: true, leading: None, trailing: None,
            render_option: None, disabled: false, animate_filtering: false, label: None,
            surface: PopupSurface::default(), modal_wheel_outside: false,
        }
    }

    fn name(&self) -> String {
        self.label.clone().unwrap_or_else(|| self.placeholder.clone())
    }

    fn make_trigger(&mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let name = self.name();
        let trigger_label = resolve_combobox_trigger_label(
            &self.options,
            self.current.as_deref(),
            self.current_label.as_deref(),
        );
        let mut trigger = match self.trigger.take() {
            Some(trigger) => trigger,
            None => {
                let s = Select::new::<&str>(format!("{}-value", self.key), &[])
                    .current(trigger_label)
                    .placeholder(self.placeholder.clone())
                    .label(name)
                    .appearance(SelectAppearance::Field)
                    .width(self.width)
                    .disabled(self.disabled);
                (if self.fill { s.fill() } else { s }).trigger(k)
            }
        };
        if !self.disabled {
            trigger = bind.bind_trigger(trigger, self.current.clone(), self.key.clone());
        }
        trigger
    }

    fn build_open_popover(self, k: &Kit, trigger: Option<El>, bind: &dyn ComboboxBind) -> Popover {
        let name = self.name();
        let menu_w = if self.menu_width.fixed.is_none() && self.menu_width.match_trigger {
            let value_key = trigger_key(&format!("{}-value", self.key));
            let anchor_key = trigger_key(&self.key);
            self.menu_width.resolve_fixed(Some((&value_key, &anchor_key)), self.width, 280.0)
        } else {
            self.menu_width.resolve_fixed(None, self.width, 280.0)
        };
        let mut popover = Popover::new(&self.key)
            .label(name.clone())
            .placement(self.placement)
            .padding(0.0)
            .width(menu_w)
            .open(true);
        if let Some(trigger) = trigger { popover = popover.trigger(trigger); }
        if let Some(sigma) = self.surface.backdrop_blur { popover = popover.backdrop_blur(sigma); }
        if let Some(fill) = self.surface.surface_fill { popover = popover.surface_fill(fill); }
        if self.modal_wheel_outside { popover = popover.modal_wheel_outside(true); }
        let popover = bind.bind_popover(popover);
        let choices: Rc<[usize]> = self.filter.apply(&self.options, &self.state.search().text).into();
        let active = self.state.active_index(&self.options, &choices);
        let page = page_size(self.max_height, k.popup_row_metrics().height);
        // The search field sits borderless over a divider: the open popover is its frame, and the
        // caret shows its focus.
        let search_placeholder = self
            .search_placeholder
            .unwrap_or_else(|| rune::labels::label(rune::Label::Search(None)));
        let search_label = combobox_search_label(&name, self.search_label.as_deref());
        let mut field = TextInput::new(self.state.search())
            .plain()
            .leading_icon(k.glyph.search)
            .height(k.text_size(36.0))
            .width(None)
            .placeholder(search_placeholder)
            .label(search_label)
            .auto_complete(rune::AutoComplete::List)
            .active_descendant(active.map(|i| combobox_option_key(&self.key, &self.options[i].id)));
        // Without it, an edit's commit is instant: the filtered rows and the height land with the text.
        if self.animate_filtering { field = field.animate_edit_layout(); }
        let field = bind
            .bind_field(field, self.options.clone(), self.filter, self.key.clone(), page)
            .build(k)
            .key("search");
        let active_pos = active.and_then(|orig| choices.iter().position(|&c| c == orig));
        let rows = ComboRows {
            options: self.options.clone(),
            choices: choices.clone(),
            current: self.current,
            check: k.glyph.check_small,
            check_size: k.text_size(14.0),
            ink: k.c.icon_base,
            show_check: self.show_check,
            leading: self.leading,
            trailing: self.trailing,
            render_option: self.render_option,
        };
        let mut list = PopupListCore::new(self.key, String::new());
        list.label = Some(name);
        list.max_height = self.max_height;
        list.rows = Some(Rc::new(rows));
        list.active = active_pos;
        list.empty = self.empty;
        let list = bind.build_list(list, k);
        let results = col().key("results").w_full().padding(4.0).shrink().min_h(0.0).child(list);
        let mut body = col()
            .w_full()
            .shrink()
            .min_h(0.0)
            .child(row().key("header").w_full().px(4.0).child(field))
            .child(el().key("divider").w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
            .child(results);
        if let Some(footer) = self.footer {
            body = body
                .child(el().key("footer-divider").w_full().h(1.0).fill(k.c.border_weak).a11y_hidden())
                .child(col().key("footer").w_full().child(footer));
        }
        popover.child(body)
    }

    fn build_trigger(mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let open = self.state.is_open() && !self.disabled;
        let trigger = self.make_trigger(k, bind);
        let anchor = anchor_trigger(trigger_key(&self.key), Some(trigger.expanded(open)));
        if self.fill { anchor.w_full().shrink() } else { anchor }
    }

    fn build_overlay(self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) {
        if !self.state.is_open() || self.disabled {
            return;
        }
        let _anchor = self.build_open_popover(k, None, bind).build(k, layer);
    }

    fn build(mut self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) -> El {
        let fill = self.fill;
        let trigger = self.make_trigger(k, bind);
        let anchor = if !self.state.is_open() || self.disabled {
            anchor_trigger(trigger_key(&self.key), Some(trigger.expanded(false)))
        } else {
            self.build_open_popover(k, Some(trigger), bind).build(k, layer)
        };
        if fill { anchor.w_full().shrink() } else { anchor }
    }
}

/// `Combobox::new("models", &s.combo, &options, |s: &mut App| &mut s.combo)`.
/// Selection is app-controlled through `current` and `on_choose`; search/open/highlight
/// state belongs to the supplied ComboboxState. Only mounted rows are laid out/shaped.
pub struct Combobox<S> {
    core: ComboboxCore,
    handlers: ComboboxHandlers<S>,
}

impl<S: 'static> Combobox<S> {
    pub fn new(
        key: impl Into<String>,
        state: &ComboboxState,
        options: &[ComboboxOption],
        access: impl for<'a> Fn(&'a mut S) -> &'a mut ComboboxState + 'static,
    ) -> Self {
        Self {
            core: ComboboxCore::new(key.into(), state, options),
            handlers: ComboboxHandlers { access: Rc::new(access), choose: None, search_change: None },
        }
    }
    menu_width_setters!(core.menu_width);
    popup_surface_setters!(core.surface);
    builder_setters! {
        /// The accessible name: what the choice is for ("Model"). The chosen option is read as its
        /// value; without it the placeholder names the field.
        [some_into] label(text: impl Into<String>) => core.label;
        [opt_owned] current(id: Option<&str>) => core.current;
        /// Explicit label shown on the default field trigger instead of looking up [`Self::current`]
        /// inside `options`. Useful with [`Self::external_filter`] (when a query hides the chosen
        /// option) or [`Self::build_trigger`] inside a `rune::memo` subtree passed an empty slice.
        [opt_owned] current_label(label: Option<&str>) => core.current_label;
        [into] placeholder(text: impl Into<String>) => core.placeholder;
        [some_into] search_placeholder(text: impl Into<String>) => core.search_placeholder;
        /// The accessible name for the popover's search input (the web's `aria-label`), for
        /// localisation or a more specific prompt than the default `"Search"` / `"Search <label>"`.
        /// Accessibility-only (not drawn); blank values fall back to the default.
        ///
        /// ```
        /// # use rune_kit_core::{Combobox, ComboboxOption, ComboboxState, Kit};
        /// # struct App { combo: ComboboxState }
        /// # let s = App { combo: ComboboxState::default() };
        /// # let options: [ComboboxOption; 0] = [];
        /// # let kit = Kit::neutral(true);
        /// # let mut layer = Vec::new();
        /// Combobox::new("models", &s.combo, &options, |s: &mut App| &mut s.combo)
        ///     .label("Modèle")
        ///     .search_placeholder("Rechercher des modèles…")
        ///     .search_label("Rechercher des modèles")
        ///     .build(&kit, &mut layer);
        /// ```
        [some_into] search_label(text: impl Into<String>) => core.search_label;
        [into] empty_message(text: impl Into<String>) => core.empty;
        /// Notified with the updated search query whenever the user edits the search field, and with
        /// `""` when toggling the combobox open clears a prior non-empty query.
        [rc] on_search_change(f: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.search_change;
        /// Lazy per-row custom content replacing the default `label` and `detail` text inside each
        /// mounted virtual row (`(&ComboboxOption, selected)`). `option.label` remains the option's
        /// accessible name while the returned element fills the row width and is hidden from the
        /// accessibility tree. Composes with [`Self::option_leading`], [`Self::option_trailing`], and
        /// [`Self::show_check`].
        [rc] render_option(render: impl Fn(&ComboboxOption, bool) -> El + 'static) => core.render_option;
        /// Lazy leading element (icon, colour swatch, or visual preview) placed before each mounted
        /// row's label.
        [rc] option_leading(render: impl Fn(&ComboboxOption) -> Option<El> + 'static) => core.leading;
        /// Lazy trailing element (badge, preview, or code hint) placed before each mounted row's
        /// selection checkmark (`(&ComboboxOption, selected)`).
        [rc] option_trailing(render: impl Fn(&ComboboxOption, bool) -> Option<El> + 'static) => core.trailing;
        /// Whether each row shows the default trailing selection checkmark column (default `true`).
        [set] show_check(show: bool) => core.show_check;
        /// Optional status or warning footer pinned below a hairline divider beneath the scrolling
        /// result list inside the open popover.
        [some] footer(footer: El) => core.footer;
        /// The popover's width, 280 by default; a custom trigger keeps its own.
        [set] width(width: f32) => core.width;
        /// Makes the trigger anchor (and default field trigger) fill its parent's width instead of
        /// using [`Self::width`] (taking precedence regardless of call order), shrinking inside a
        /// horizontal row beside a label (matching [`Select::fill`]).
        [flag] fill() => core.fill;
        /// The tallest the result list grows, 192 by default. A window with less room below (or
        /// above) the trigger shortens it further, and it scrolls.
        [set] max_height(height: f32) => core.max_height;
        [set] placement(placement: Placement) => core.placement;
        /// Replaces the default field trigger (the chosen label and a chevron) with any element;
        /// pressing it opens and closes the popover.
        [some] trigger(trigger: El) => core.trigger;
        [set] disabled(disabled: bool) => core.disabled;
        /// Animate each keystroke's filtering: the popover springs to its new height and the
        /// rows crossfade, as [`crate::PopupList::animate_filtering`]. Off by default.
        [set] animate_filtering(animate: bool) => core.animate_filtering;
        /// Dismisses the open combobox popover on a non-momentum wheel event outside its surface and
        /// forwards that wheel to what lies beneath (matching [`Popover::modal_wheel_outside`]).
        [set] modal_wheel_outside(enabled: bool) => core.modal_wheel_outside;
        [rc] on_choose(choose: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.choose;
    }
    /// Skips the built-in subsequence filter when `true` and renders `options` in slice order as
    /// supplied by the caller (for pre-filtered, locale-folded, domain-ranked, or pinned results).
    /// Passing `false` restores the built-in filter; last call among `external_filter`,
    /// [`Self::filter`], and [`Self::filter_with`] wins.
    ///
    /// ```
    /// # use rune_kit_core::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let prefiltered = [ComboboxOption::new("epsg:4326", "WGS 84")];
    /// let _combo = Combobox::new("crs", &s.combo, &prefiltered, |s: &mut App| &mut s.combo)
    ///     .external_filter(true);
    /// ```
    pub fn external_filter(mut self, enabled: bool) -> Self {
        self.core.filter = if enabled { ComboboxFilter::External } else { ComboboxFilter::BuiltIn };
        self
    }
    /// Filters `options` with a caller predicate receiving each option and the raw (unfolded)
    /// search query, preserving original slice order. Also invoked when the query is empty.
    /// Last call among [`Self::external_filter`], `filter`, and [`Self::filter_with`] wins.
    ///
    /// ```
    /// # use rune_kit_core::{Combobox, ComboboxOption, ComboboxState};
    /// # struct App { combo: ComboboxState }
    /// # let s = App { combo: ComboboxState::default() };
    /// # let options = [ComboboxOption::new("ist", "İstanbul")];
    /// let _combo = Combobox::new("city", &s.combo, &options, |s: &mut App| &mut s.combo)
    ///     .filter(|opt, query| query.is_empty() || opt.label.contains(query));
    /// ```
    pub fn filter(mut self, predicate: impl Fn(&ComboboxOption, &str) -> bool + 'static) -> Self {
        self.core.filter = ComboboxFilter::predicate(predicate);
        self
    }
    /// Filters and ranks `options` with a caller function receiving the full option slice and the
    /// raw search query, returning indices into `options` in display order (such as pinned rows
    /// above domain-ranked matches). Out-of-bounds and duplicate indices are ignored.
    /// Last call among [`Self::external_filter`], [`Self::filter`], and `filter_with` wins.
    pub fn filter_with(mut self, rank: impl Fn(&[ComboboxOption], &str) -> Vec<usize> + 'static) -> Self {
        self.core.filter = ComboboxFilter::custom(rank);
        self
    }
    /// Builds only the keyed trigger anchor (`{key}-trigger`) without mounting any overlay, for
    /// pairing with [`Self::build_overlay`] using the same `key` when the trigger sits inside a
    /// `rune::memo` subtree and overlays mount at the window root.
    pub fn build_trigger(self, k: &Kit) -> El { self.core.build_trigger(k, &self.handlers) }
    /// Pushes only the open popover's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled. Pair with [`Self::build_trigger`] using the same `key`.
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) { self.core.build_overlay(k, layer, &self.handlers); }
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El { self.core.build(k, layer, &self.handlers) }
}

#[cfg(test)]
#[path = "combobox_tests.rs"]
mod tests;