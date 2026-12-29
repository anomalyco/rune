//! Searchable select: Popover + TextInput + virtual rows. Keyboard contract follows
//! `@opencode/ui`'s `use-filtered-list`: looping arrows, Ctrl-N/P, composition-safe Enter,
//! and editor modifiers left to the text field. Fuzzy scores are Rune's own ordering.
//!
//! State machine, option types, filtering, keyboard navigation, and toggle transitions delegate
//! directly to [`crate::headless`] (`rune-headless`). Pointer hover paints via GPU [`El::hover`]
//! independently of keyboard [`ComboboxState::active`].

use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use rune::{Color, Direction, El, HasPopup, Icon, Tx, col, el, icon, row};
pub use rune_headless::{
    ComboboxChipRemove, ComboboxChipState, ComboboxEffect, ComboboxEvent, ComboboxLabels,
    ComboboxOption, ComboboxPhase, ComboboxState,
};
use rune_headless::{
    ComboboxFilter, combobox_dir_probe, combobox_option_key, combobox_search_label,
    resolve_combobox_selected_labels, resolve_combobox_trigger_label,
};

mod bind;
mod chips;
mod macros;

use self::bind::{ComboboxBind, ComboboxHandlers};
use self::chips::{MultiTriggerSpec, build_multi_trigger};
pub(crate) use self::macros::{builder_setters, menu_width_setters, popup_surface_setters};
use super::overlay::{anchor_trigger, content_key, trigger_key};
use super::popover::{MenuWidth, PopupSurface};
use super::popup_list::{PopupListCore, PopupRowRef, PopupRows, SlotEl};
use crate::list_nav::page_size;
use crate::{Kit, Placement, Popover, PopupItem, Select, SelectAppearance, TextInput};

type RowContentFn = Rc<dyn Fn(&ComboboxOption, bool) -> El>;
type RowLeadingFn = Rc<dyn Fn(&ComboboxOption) -> Option<El>>;
type RowTrailingFn = Rc<dyn Fn(&ComboboxOption, bool) -> Option<El>>;
pub(super) type ChipContentFn = Rc<dyn Fn(ComboboxChipState<'_>) -> El>;
pub(super) type ChipWithFn = Rc<dyn Fn(ComboboxChipState<'_>, ComboboxChipRemove) -> El>;

const LINEAR_LIMIT: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
enum ComboSelection {
    Single(Option<String>),
    Multiple {
        selected: Rc<[String]>,
        index: Option<Rc<HashSet<String>>>,
    },
}

impl ComboSelection {
    fn multiple(selected: Rc<[String]>) -> Self {
        let index = if selected.len() > LINEAR_LIMIT {
            let set: HashSet<String> = selected.iter().cloned().collect();
            Some(Rc::new(set))
        } else {
            None
        };
        Self::Multiple { selected, index }
    }

    fn contains(&self, id: &str) -> bool {
        match self {
            Self::Single(current) => current.as_deref() == Some(id),
            Self::Multiple { index: Some(index), .. } => index.contains(id),
            Self::Multiple { selected, index: None } => selected.iter().any(|s| s == id),
        }
    }
}

/// The options a query lists, each made a row only when it mounts.
struct ComboRows {
    options: Rc<[ComboboxOption]>,
    choices: Rc<[usize]>,
    selection: ComboSelection,
    check: &'static Icon,
    check_size: f32,
    ink: Color,
    show_check: bool,
    leading: Option<RowLeadingFn>,
    trailing: Option<RowTrailingFn>,
    render_option: Option<RowContentFn>,
}

impl ComboRows {
    fn build_trailing(&self, option: &ComboboxOption, chosen: bool) -> Option<El> {
        let check = self.show_check.then(|| {
            icon(self.check, self.check_size).color(self.ink).opacity(if chosen { 1.0 } else { 0.0 })
        });
        let extra_trailing = self.trailing.as_ref().and_then(|f| f(option, chosen));
        match (extra_trailing, check) {
            (Some(extra), Some(check)) => Some(row().gap(6.0).center_y().child(extra).child(check)),
            (Some(extra), None) => Some(extra),
            (None, Some(check)) => Some(check),
            (None, None) => None,
        }
    }
}

impl PopupRows for ComboRows {
    fn len(&self) -> usize { self.choices.len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self.options[self.choices[i]].id) }
    fn disabled(&self, i: usize) -> bool { self.options[self.choices[i]].disabled }
    fn with_row(&self, i: usize, f: &mut dyn FnMut(PopupRowRef<'_>) -> El) -> El {
        let option = &self.options[self.choices[i]];
        let chosen = self.selection.contains(&option.id);
        let leading = self.leading.as_ref().and_then(|g| g(option)).map(SlotEl::Owned);
        let (label_el, description) = match &self.render_option {
            Some(render) => (Some(SlotEl::Owned(render(option, chosen))), None),
            None => (None, (!option.detail.is_empty()).then_some(option.detail.as_str())),
        };
        let trailing = self.build_trailing(option, chosen).map(SlotEl::Owned);
        f(PopupRowRef {
            id: &option.id,
            kind: super::popup_list::PopupItemKind::Option,
            label: &option.label,
            label_el,
            description,
            leading,
            trailing,
            trailing_actions: &[],
            selected: chosen,
            disabled: option.disabled,
            height: None,
        })
    }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> {
        let option = &self.options[self.choices[i]];
        let chosen = self.selection.contains(&option.id);
        let mut item = PopupItem::new(&option.id, &option.label)
            .disabled(option.disabled)
            .selected(chosen);
        if let Some(leading) = self.leading.as_ref().and_then(|f| f(option)) {
            item = item.leading(leading);
        }
        if let Some(render) = &self.render_option {
            item = item.label_with(render(option, chosen));
        } else {
            item = item.description(&option.detail);
        }
        if let Some(trailing) = self.build_trailing(option, chosen) {
            item = item.trailing(trailing);
        }
        Cow::Owned(item)
    }
}

struct ComboboxCore {
    key: String,
    state: ComboboxState,
    options: Rc<[ComboboxOption]>,
    filter: ComboboxFilter,
    current: Option<String>,
    current_label: Option<String>,
    multiple: bool,
    close_on_choose: Option<bool>,
    backspace_focuses_chip: bool,
    labels: ComboboxLabels,
    selected: Vec<String>,
    selected_labels: Option<Vec<String>>,
    render_chip: Option<ChipContentFn>,
    render_chip_with: Option<ChipWithFn>,
    placeholder: String,
    search_placeholder: Option<String>,
    search_label: Option<String>,
    empty: String,
    width: Option<f32>,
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
    invalid: bool,
    read_only: bool,
    plain: bool,
    chip_tab_stops: bool,
    chip_hit_slop: Option<f32>,
    animate_filtering: bool,
    label: Option<String>,
    surface: PopupSurface,
    modal_wheel_outside: bool,
}

impl ComboboxCore {
    fn new(key: String, state: &ComboboxState, options: &[ComboboxOption]) -> Self {
        Self {
            key, state: state.clone(), options: Rc::from(options), filter: ComboboxFilter::BuiltIn,
            current: None, current_label: None, multiple: false, close_on_choose: None,
            backspace_focuses_chip: false, labels: ComboboxLabels::default(),
            selected: Vec::new(), selected_labels: None, render_chip: None,
            render_chip_with: None, placeholder: String::new(),
            search_placeholder: None, search_label: None, empty: "No results".into(), width: None,
            fill: false, menu_width: MenuWidth::default(), max_height: 192.0,
            placement: Placement::BottomStart, trigger: None, footer: None, show_check: true,
            leading: None, trailing: None, render_option: None, disabled: false, invalid: false,
            read_only: false, plain: false, chip_tab_stops: false, chip_hit_slop: None, animate_filtering: false, label: None, surface: PopupSurface::default(),
            modal_wheel_outside: false,
        }
    }

    fn should_close_on_choose(&self) -> bool {
        self.close_on_choose.unwrap_or(!self.multiple)
    }

    fn set_selected(&mut self, mut ids: Vec<String>) {
        if ids.len() <= LINEAR_LIMIT {
            self.selected.clear();
            for id in ids {
                if !self.selected.contains(&id) {
                    self.selected.push(id);
                }
            }
            return;
        }
        let keep: Vec<bool> = {
            let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
            ids.iter().map(|id| seen.insert(id.as_str())).collect()
        };
        let mut keep_iter = keep.into_iter();
        ids.retain(|_| keep_iter.next() == Some(true));
        self.selected = ids;
    }

    fn fills_trigger(&self, k: &Kit) -> bool {
        self.fill || (self.trigger.is_none() && self.width.is_none() && k.fill_fields())
    }

    fn resolved_width(&self) -> f32 {
        self.width.unwrap_or(280.0)
    }

    fn multi_trigger(&self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        build_multi_trigger(
            MultiTriggerSpec {
                key: &self.key,
                open: self.state.is_open(),
                disabled: self.disabled,
                invalid: self.invalid,
                read_only: self.read_only,
                plain: self.plain,
                chip_tab_stops: self.chip_tab_stops,
                chip_hit_slop: self.chip_hit_slop,
                fill: self.fills_trigger(k),
                width: self.resolved_width(),
                label: self.label.as_deref(),
                placeholder: &self.placeholder,
                current_label: self.current_label.as_deref(),
                focused_chip: self.state.focused_chip(),
                labels: &self.labels,
                options: &self.options,
                selected: &self.selected,
                selected_labels: self.selected_labels.as_deref(),
                render_chip: self.render_chip.as_ref(),
                render_chip_with: self.render_chip_with.as_ref(),
            },
            k,
            bind,
        )
    }

    fn make_trigger(&mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let mut trigger = match self.trigger.take() {
            Some(mut trigger) => {
                if self.disabled {
                    trigger = trigger.disabled(true).focusable(false).tab_always(false);
                } else {
                    if self.invalid {
                        trigger = trigger.invalid(true);
                    }
                    if self.read_only {
                        trigger = trigger.read_only(true);
                    }
                }
                trigger
            }
            None if self.multiple => self.multi_trigger(k, bind),
            None => {
                let name = self.label.as_deref().unwrap_or(&self.placeholder);
                let trigger_label = resolve_combobox_trigger_label(
                    &self.options,
                    self.current.as_deref(),
                    self.current_label.as_deref(),
                );
                let mut s = Select::new::<&str>(format!("{}-value", self.key), &[])
                    .current(trigger_label)
                    .placeholder(self.placeholder.clone())
                    .label(name)
                    .appearance(SelectAppearance::Field)
                    .disabled(self.disabled)
                    .invalid(self.invalid);
                if let Some(w) = self.width {
                    s = s.width(w);
                }
                if self.fills_trigger(k) {
                    s = s.fill();
                }
                let mut trigger = s.trigger(k);
                if self.invalid && !self.disabled {
                    trigger = trigger.invalid(true);
                }
                if self.read_only && !self.disabled {
                    trigger = trigger.read_only(true);
                }
                trigger
            }
        };
        if !self.disabled && !self.read_only {
            let initial = if self.multiple {
                self.selected.first().cloned()
            } else {
                self.current.clone()
            };
            trigger = bind.bind_trigger(trigger, initial, self.key.clone());
        }
        trigger
    }

    fn build_open_popover(
        self,
        k: &Kit,
        trigger: Option<El>,
        has_custom_trigger: bool,
        bind: &dyn ComboboxBind,
    ) -> Popover {
        let close_on_choose = self.should_close_on_choose();
        let fallback_width = self.resolved_width();
        let name = self.label.unwrap_or(self.placeholder);
        let menu_width = if !has_custom_trigger && self.width.is_none() && k.fill_fields() {
            self.menu_width.match_trigger()
        } else {
            self.menu_width
        };
        let menu_w = if menu_width.fixed.is_none() && menu_width.match_trigger {
            let value_key = trigger_key(&[self.key.as_str(), "-value"].concat());
            let anchor_key = trigger_key(&self.key);
            menu_width.resolve_fixed(Some((&value_key, &anchor_key)), fallback_width, 280.0)
        } else {
            menu_width.resolve_fixed(None, fallback_width, 280.0)
        };
        let mut popover = Popover::new(&self.key)
            .label(name.clone())
            .has_popup(Some(HasPopup::Dialog))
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
            .height(k.touch_floor(k.text_size(36.0)))
            .width(None)
            .placeholder(search_placeholder)
            .label(search_label)
            .auto_complete(rune::AutoComplete::List)
            .active_descendant(active.map(|i| combobox_option_key(&self.key, &self.options[i].id)))
            .combobox_popup(true, "viewport".into());
        // Without it, an edit's commit is instant: the filtered rows and the height land with the text.
        let multiple = self.multiple;
        let has_chips = multiple && !has_custom_trigger && !self.selected.is_empty();
        let backspace_focuses_chip = self.backspace_focuses_chip && !has_custom_trigger;
        let backspace_remove =
            (multiple && !backspace_focuses_chip).then(|| self.selected.last().cloned()).flatten();
        let last_remove_announcement = backspace_remove.as_deref().and_then(|_| {
            resolve_combobox_selected_labels(
                &self.options,
                &self.selected,
                self.selected_labels.as_deref(),
            )
            .last()
            .and_then(|&(_, label)| self.labels.removed_announcement(label))
        });
        let dir_probe =
            (multiple && !has_custom_trigger).then(|| Rc::new(Cell::new(Direction::Ltr)));
        let (preview_selected, selection) = if multiple {
            let selected: Rc<[String]> = Rc::from(self.selected);
            let preview = if has_chips { Some(Rc::clone(&selected)) } else { None };
            (preview, ComboSelection::multiple(selected))
        } else {
            (None, ComboSelection::Single(self.current))
        };
        if self.animate_filtering { field = field.animate_edit_layout(); }
        let mut field = bind
            .bind_field(
                field,
                self.options.clone(),
                self.filter,
                self.key.clone(),
                page,
                close_on_choose,
                backspace_remove,
                last_remove_announcement,
            )
            .build(k)
            .key("search");
        if let (Some(selected_rc), Some(dir)) = (preview_selected, dir_probe.as_ref())
            && !selected_rc.is_empty()
        {
            field = bind.bind_field_preview(
                field,
                self.key.clone(),
                selected_rc,
                backspace_focuses_chip,
                Rc::clone(dir),
            );
        }
        let active_pos = active.and_then(|orig| choices.iter().position(|&c| c == orig));
        let rows = ComboRows {
            options: self.options,
            choices,
            selection,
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
        list.multiselectable = multiple;
        let list = bind.build_list(list, k, close_on_choose);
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
        if let Some(dir) = dir_probe {
            body = body.child(combobox_dir_probe(dir));
        }
        popover.child(body)
    }

    fn build_trigger(mut self, k: &Kit, bind: &dyn ComboboxBind) -> El {
        let open = self.state.is_open() && !self.disabled && !self.read_only;
        let fill = self.fills_trigger(k);
        let mut trigger = self.make_trigger(k, bind).expanded(open).has_popup(HasPopup::Dialog);
        if open {
            trigger = trigger.controls(content_key(&self.key));
        }
        let anchor = anchor_trigger(trigger_key(&self.key), Some(trigger));
        if fill { anchor.w_full().shrink() } else { anchor }
    }

    fn build_overlay(self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) {
        if !self.state.is_open() || self.disabled || self.read_only {
            return;
        }
        let has_custom_trigger = self.trigger.is_some();
        let _anchor = self.build_open_popover(k, None, has_custom_trigger, bind).build(k, layer);
    }

    fn build(mut self, k: &Kit, layer: &mut Vec<El>, bind: &dyn ComboboxBind) -> El {
        let has_custom_trigger = self.trigger.is_some();
        let fill = self.fills_trigger(k);
        let trigger = self.make_trigger(k, bind);
        let anchor = if !self.state.is_open() || self.disabled || self.read_only {
            anchor_trigger(
                trigger_key(&self.key),
                Some(trigger.expanded(false).has_popup(HasPopup::Dialog)),
            )
        } else {
            self.build_open_popover(k, Some(trigger), has_custom_trigger, bind).build(k, layer)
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
            handlers: ComboboxHandlers {
                access: Rc::new(access),
                choose: None,
                remove: None,
                search_change: None,
            },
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
        /// The popover and default trigger width in points (default 280, or full parent width
        /// when [`Kit::fill_fields`] is `true`); a custom trigger keeps its own.
        [some] width(width: f32) => core.width;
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
        /// Marks the combobox invalid (`aria-invalid` on the trigger, and the kit's danger outline
        /// or forced-colours dashed border on default triggers). Overridden by [`Self::disabled`].
        [set] invalid(invalid: bool) => core.invalid;
        /// Marks the combobox read-only (`aria-readonly` on the trigger): keeps it undimmed and
        /// focusable for reading (including roving chip navigation in multi-select mode), hides
        /// default chip remove buttons, suppresses chip deletion, and prevents opening the
        /// popover. Overridden by [`Self::disabled`].
        [set] read_only(read_only: bool) => core.read_only;
        /// Removes the default multi-select trigger's field shell (fill, hover tint, elevation,
        /// border, and danger/focus outline) so an app can draw its own field edge, while keeping
        /// disabled dimming, the forced-colours focus ring, and `aria-invalid` / `aria-readonly`
        /// semantics (default `false`; ignored when a custom [`Self::trigger`] is set).
        [set] plain(plain: bool) => core.plain;
        /// When `true`, each non-disabled multi-select chip participates in `Tab` order
        /// (`tab_index(0)` + `tab_always(true)`) instead of using roving arrow-key navigation
        /// alone (`tab_index(-1)`). Default `false`.
        [set] chip_tab_stops(enabled: bool) => core.chip_tab_stops;
        /// Overrides the pointer hit-area outset (in points) applied to each multi-select chip and
        /// its default remove button via [`El::hit_slop`](rune::El::hit_slop) without changing
        /// layout or visuals (negative and non-finite values clamp to `0.0`). When unset, default
        /// desktop chips and remove buttons expand to a `24.0` pt minimum hit-target floor
        /// (vertical-only on the chip, all four sides on the remove button); pass `0.0` to opt out.
        [some] chip_hit_slop(points: f32) => core.chip_hit_slop;
        /// Animate each keystroke's filtering: the popover springs to its new height and the
        /// rows crossfade, as [`crate::PopupList::animate_filtering`]. Off by default.
        [set] animate_filtering(animate: bool) => core.animate_filtering;
        /// Dismisses the open combobox popover on a non-momentum wheel event outside its surface and
        /// forwards that wheel to what lies beneath (matching [`Popover::modal_wheel_outside`]).
        [set] modal_wheel_outside(enabled: bool) => core.modal_wheel_outside;
        /// Enables multi-select mode: choosing an option keeps the popover open (unless overridden
        /// via [`Self::close_on_choose`]), marks the listbox `multiselectable` with per-option
        /// selected semantics, renders chosen items as wrapping removable chips in the default
        /// trigger, and removes the last chip on `Backspace` when the search field is empty.
        [set] multiple(enabled: bool) => core.multiple;
        /// Overrides whether selecting an option closes the popover (defaults to `true` in
        /// single-select mode and `false` when [`Self::multiple`] is enabled).
        [some] close_on_choose(close: bool) => core.close_on_choose;
        /// When `true`, pressing `Backspace` at the start of the search field focuses the trailing
        /// chip (two-step deletion) instead of removing it immediately (default `false`).
        [set] backspace_focuses_chip(enabled: bool) => core.backspace_focuses_chip;
        /// Localizable accessible labels and polite live-region announcements for multi-select
        /// chip removal (`"Remove {label}"` / `"Removed {label}"` by default).
        [set] labels(labels: ComboboxLabels) => core.labels;
        [rc] on_choose(choose: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.choose;
        /// Called when a selected chip is removed via its chip button or by pressing `Backspace`
        /// on an empty search field. Falls back to [`Self::on_choose`] when unset.
        [rc] on_remove(remove: impl Fn(&mut S, &str, &mut Tx) + 'static) => handlers.remove;
    }
    /// Custom inner content for each selected multi-select chip inside the kit pill container.
    /// The pill uses `min_h` so tall custom content expands naturally while keeping the kit remove
    /// button and chip keyboard navigation. Overrides any prior [`Self::render_chip_with`].
    pub fn render_chip(
        mut self,
        render: impl Fn(ComboboxChipState<'_>) -> El + 'static,
    ) -> Self {
        self.core.render_chip = Some(Rc::new(render));
        self.core.render_chip_with = None;
        self
    }
    /// Full per-chip override receiving [`ComboboxChipState`] and a pre-wired
    /// [`ComboboxChipRemove`] handle to bind onto a custom remove button. Overrides any prior
    /// [`Self::render_chip`].
    pub fn render_chip_with(
        mut self,
        render: impl Fn(ComboboxChipState<'_>, ComboboxChipRemove) -> El + 'static,
    ) -> Self {
        self.core.render_chip_with = Some(Rc::new(render));
        self.core.render_chip = None;
        self
    }
    /// Sets the ordered selected option IDs for multi-select mode (deduplicating repeated IDs
    /// while preserving first-seen order).
    #[inline]
    pub fn selected<T: AsRef<str>>(mut self, ids: impl IntoIterator<Item = T>) -> Self {
        self.core.set_selected(ids.into_iter().map(|id| id.as_ref().to_owned()).collect());
        self
    }
    /// Sets optional display labels matching [`Self::selected`] by index, for
    /// [`Self::external_filter`] or split [`Self::build_trigger`] when `options` omits a chosen ID.
    #[inline]
    pub fn selected_labels<T: AsRef<str>>(mut self, labels: impl IntoIterator<Item = T>) -> Self {
        self.core.selected_labels =
            Some(labels.into_iter().map(|l| l.as_ref().to_owned()).collect());
        self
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
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed,
    /// disabled, or read-only. Pair with [`Self::build_trigger`] using the same `key`.
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) { self.core.build_overlay(k, layer, &self.handlers); }
    pub fn build(self, k: &Kit, layer: &mut Vec<El>) -> El { self.core.build(k, layer, &self.handlers) }
}

#[cfg(test)]
#[path = "combobox/chips_tests.rs"]
mod chips_tests;

#[cfg(test)]
#[path = "combobox_tests.rs"]
mod tests;

#[cfg(test)]
mod selection_index_tests {
    use std::ops::Range;
    use std::rc::Rc;

    use super::{ComboSelection, ComboboxCore, ComboboxOption, ComboboxState, LINEAR_LIMIT};

    fn ids(range: Range<usize>) -> Vec<String> {
        range.map(|i| format!("id-{i}")).collect()
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().copied().map(str::to_owned).collect()
    }

    #[test]
    fn set_selected_and_contains_across_linear_limit() {
        assert_eq!(LINEAR_LIMIT, 8);
        let state = ComboboxState::default();
        let options: [ComboboxOption; 0] = [];
        for k in [0, 1, 8, 9, 25] {
            let mut core = ComboboxCore::new("k".into(), &state, &options);
            let expected = ids(0..k);
            let mut with_dups = expected.clone();
            for id in expected.iter().rev() {
                with_dups.push(id.clone());
            }
            if let Some(first) = expected.first() {
                with_dups.push(first.clone());
            }
            core.set_selected(with_dups);
            assert_eq!(core.selected, expected, "k={k}");

            let selected: Rc<[String]> = Rc::from(core.selected);
            let sel = ComboSelection::multiple(Rc::clone(&selected));
            let sel_same = ComboSelection::multiple(selected);
            assert_eq!(sel, sel_same, "k={k}");
            match &sel {
                ComboSelection::Multiple { index, .. } => {
                    assert_eq!(index.is_some(), k > LINEAR_LIMIT, "k={k}");
                }
                ComboSelection::Single(_) => panic!("expected Multiple for k={k}"),
            }
            for id in &expected {
                assert!(sel.contains(id), "k={k} missing {id}");
            }
            assert!(!sel.contains("missing"), "k={k}");
            assert!(!sel.contains(""), "k={k}");
        }
    }

    #[test]
    fn set_selected_preserves_order_and_collapses_below_threshold() {
        let state = ComboboxState::default();
        let mut core = ComboboxCore::new("k".into(), &state, &[]);
        // 12 inputs (> LINEAR_LIMIT) collapsing to 3 unique IDs (<= LINEAR_LIMIT).
        core.set_selected(owned(&["c", "a", "b", "a", "c", "b", "c", "a", "b", "c", "a", "b"]));
        assert_eq!(core.selected, owned(&["c", "a", "b"]));
        let sel = ComboSelection::multiple(Rc::from(core.selected.as_slice()));
        assert_eq!(sel, ComboSelection::multiple(Rc::from(owned(&["c", "a", "b"]))));
        assert!(matches!(sel, ComboSelection::Multiple { index: None, .. }));

        let twenty_five = ids(0..25);
        core.set_selected(twenty_five.clone());
        assert_eq!(core.selected, twenty_five);
        let sel_big = ComboSelection::multiple(Rc::from(core.selected.as_slice()));
        let mut reordered = twenty_five;
        reordered.swap(0, 24);
        assert_ne!(sel_big, ComboSelection::multiple(Rc::from(reordered)));
        core.set_selected(owned(&["only"]));
        assert_eq!(core.selected, owned(&["only"]));
        core.set_selected(Vec::new());
        assert!(core.selected.is_empty());
    }

    #[test]
    fn single_selection_contains_and_eq() {
        let none = ComboSelection::Single(None);
        let some = ComboSelection::Single(Some("a".into()));
        assert!(!none.contains("a"));
        assert!(!none.contains(""));
        assert!(some.contains("a"));
        assert!(!some.contains("b"));
        assert_ne!(none, some);
        assert_ne!(some, ComboSelection::multiple(Rc::from(owned(&["a"]))));
    }
}
