//! Select (`@opencode/ui` forms/select): an inline trigger and a listbox of menu items with a
//! check on the selected option, optionally grouped.
//!
//! Whether it's open is the app's (`open`, `on_close`); how it opens and closes is Rune's
//! modal stack (`runtime/input/modal_focus.rs`): it takes focus, Escape and a press outside
//! close it, and focus goes back to the trigger, without a ring when the pointer opened it, as
//! Desktop's menu machine has it (`ui/src/navigation/menu/machine.ts`).

use rune::{Color, El, Icon, TextStyle, Tx, col, el, icon, row, text};

use super::overlay::{Modal, Placement, content_key, dismissal, dismissal_tx, push_anchored_modal, scrim_key, trigger_key};
use super::popover::{MenuWidth, PopupSurface, fit_scroll_bar};
use crate::{Kit, State, over};

/// The listbox's tallest: its 4-point padding, six rows (2 points apart), and most of the
/// seventh, whose label shows fading under the edge (206 points at the default 28-point row).
fn listbox_max_height(row_height: f32) -> f32 {
    4.0 + 6.0 * (row_height + 2.0) + (row_height - 6.0).max(0.0)
}

/// Size of a leading [`Select::icon`] glyph in points (matches [`crate::MenuItem::icon`]).
const TRIGGER_ICON: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SelectAppearance {
    /// The trigger the kit renders today: borderless, 24 points tall.
    #[default]
    Inline,
    /// The 280 point field look (`data-appearance` unset).
    Field,
}

/// One option in a [`Select`] with a stable identifier distinct from its display label.
///
/// Use with [`Select::options`] when option labels can repeat or when application state stores
/// a stable value ID independently of the visible text.
///
/// ```
/// use rune_kit::{Select, SelectOption};
///
/// let options = [
///     SelectOption::new("pool-a", "Fast").detail("Pool A"),
///     SelectOption::new("pool-b", "Fast").detail("Pool B"),
/// ];
/// let _select = Select::options("storage", &options).current(Some("pool-b"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectOption {
    id: String,
    label: String,
    group: Option<String>,
    detail: Option<String>,
    disabled: bool,
}

impl SelectOption {
    /// Creates an option with a stable `id` and display `label`.
    ///
    /// `id` should be unique within a [`Select`]: each option row is keyed `{key}-option-{id}`,
    /// and [`Select::current`], [`Select::highlighted`], [`Select::step_closed`], and
    /// [`Select::on_choose`] match and report `id` while the trigger and listbox display `label`.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            group: None,
            detail: None,
            disabled: false,
        }
    }

    /// Optional section header this option appears under. Consecutive options with the same
    /// group share one header row; blank values are ignored.
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = crate::nonblank(group);
        self
    }

    /// Secondary description text exposed to assistive technology (matching [`Select::details`]).
    /// Blank values are ignored.
    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = crate::nonblank(detail);
        self
    }

    /// Marks this option as disabled: dimmed in the listbox, skipped by keyboard navigation and
    /// closed arrow stepping ([`Select::step_closed`]), exposed as disabled to assistive
    /// technology, and ignored on pointer press.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Returns this option's stable identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns this option's display label.
    pub fn label(&self) -> &str {
        &self.label
    }
}

impl From<&SelectOption> for SelectOption {
    fn from(option: &SelectOption) -> Self {
        option.clone()
    }
}

type Choose = Box<dyn Fn(&str) -> Box<dyn FnOnce(El) -> El>>;
type StepClosed = Box<dyn FnOnce(El, Vec<(String, bool)>, Option<String>) -> El>;

/// Previous or next enabled option in `options` (`(id, disabled)` pairs) while a select is
/// closed, clamping at the first and last enabled option. When `current` is absent (or no longer
/// in `options`), Down picks the first enabled option and Up picks the last enabled option.
fn step_option<'a>(options: &'a [(String, bool)], current: Option<&str>, down: bool) -> Option<&'a str> {
    let next = match current.and_then(|c| options.iter().position(|(id, _)| id == c)) {
        Some(i) if down => ((i + 1)..options.len()).find(|&j| !options[j].1)?,
        Some(i) => (0..i).rev().find(|&j| !options[j].1)?,
        None if down => options.iter().position(|(_, disabled)| !disabled)?,
        None => options.iter().rposition(|(_, disabled)| !disabled)?,
    };
    Some(options[next].0.as_str())
}

/// `Select::new("fruit", &FRUITS).current(s.fruit.as_deref()).open(..).on_choose(|s, v, _| ..)`.
///
/// Use [`Select::options`] with [`SelectOption`] when labels can repeat or values have stable IDs.
pub struct Select {
    key: String,
    options: Vec<SelectOption>,
    keyed_options: bool,
    details: Vec<Option<String>>,
    width: f32,
    fill: bool,
    menu_width: MenuWidth,
    current: Option<String>,
    current_label: Option<String>,
    placeholder: String,
    name: Option<String>,
    icon: Option<&'static Icon>,
    leading: Option<El>,
    trailing: Option<El>,
    open: bool,
    step_closed: bool,
    invalid: bool,
    state: State,
    appearance: SelectAppearance,
    highlighted: Option<String>,
    placement: Placement,
    surface: PopupSurface,
    choose: Option<Choose>,
    step_key: Option<StepClosed>,
    modal_wheel_outside: bool,
    toggle: Option<Box<dyn FnOnce(El) -> El>>,
    dismiss: Option<(El, Modal)>,
}

impl Select {
    pub fn new<S: AsRef<str>>(key: impl Into<String>, options: &[S]) -> Select {
        Select {
            key: key.into(),
            options: options
                .iter()
                .map(|o| {
                    let label = o.as_ref().to_owned();
                    SelectOption { id: label.clone(), label, group: None, detail: None, disabled: false }
                })
                .collect(),
            keyed_options: false,
            details: Vec::new(),
            width: 280.0,
            fill: false,
            menu_width: MenuWidth::default(),
            current: None,
            current_label: None,
            placeholder: String::new(),
            name: None,
            icon: None,
            leading: None,
            trailing: None,
            open: false,
            step_closed: false,
            invalid: false,
            state: State::Rest,
            appearance: SelectAppearance::Inline,
            highlighted: None,
            placement: Placement::BottomEnd,
            surface: PopupSurface::default(),
            choose: None,
            step_key: None,
            modal_wheel_outside: false,
            toggle: None,
            dismiss: None,
        }
    }
    /// Options with stable IDs distinct from their display labels (following
    /// [`crate::ComboboxOption`]).
    ///
    /// Selection ([`Self::current`]), highlighting ([`Self::highlighted`]), row element keys
    /// (`{key}-option-{id}`), closed arrow stepping ([`Self::step_closed`]), and
    /// [`Self::on_choose`] operate on each option's ID, while the trigger and listbox display
    /// its label. When [`Self::current`] matches no option, the trigger shows
    /// [`Self::placeholder`] with no accessibility value (matching [`crate::Combobox`]).
    ///
    /// ```
    /// # use rune_kit::{Kit, Select, SelectOption};
    /// # struct App { storage: String }
    /// # let kit = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// let options = [
    ///     SelectOption::new("pool-a", "Fast").detail("Pool A"),
    ///     SelectOption::new("pool-b", "Fast").detail("Pool B"),
    /// ];
    /// let _trigger = Select::options("storage", &options)
    ///     .current(Some("pool-b"))
    ///     .on_choose(|s: &mut App, id, _| s.storage = id.to_owned())
    ///     .build(&kit, &mut layer);
    /// ```
    pub fn options(
        key: impl Into<String>,
        options: impl IntoIterator<Item = impl Into<SelectOption>>,
    ) -> Select {
        let mut s = Select::new::<&str>(key, &[]);
        s.options = options.into_iter().map(Into::into).collect();
        s.keyed_options = true;
        s
    }
    /// Options under section headers: `(group, option)` pairs, in order.
    pub fn grouped(key: impl Into<String>, options: &[(&str, &str)]) -> Select {
        let mut s = Select::new::<&str>(key, &[]);
        s.options = options
            .iter()
            .map(|(g, o)| {
                let label = (*o).to_owned();
                SelectOption { id: label.clone(), label, group: Some((*g).to_owned()), detail: None, disabled: false }
            })
            .collect();
        s
    }
    /// Secondary text after each option (in option order; `None` for none).
    pub fn details<S: AsRef<str>>(mut self, d: &[Option<S>]) -> Self {
        self.details = d.iter().map(|x| x.as_ref().map(|s| s.as_ref().to_owned())).collect();
        self
    }
    /// The field trigger's width in points (default 280). Ignored when [`Self::fill`] is set
    /// or when the appearance is [`SelectAppearance::Inline`].
    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }
    /// The [`SelectAppearance::Field`] trigger fills its parent's width instead of using
    /// [`Self::width`] (taking precedence regardless of call order), shrinking inside a
    /// horizontal row beside a label. Has no effect on [`SelectAppearance::Inline`].
    ///
    /// ```
    /// use rune_kit::{Select, SelectAppearance};
    ///
    /// let _select = Select::new("theme", &["System", "Light", "Dark"])
    ///     .appearance(SelectAppearance::Field)
    ///     .fill();
    /// ```
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    /// The open listbox's width in points for any [`SelectAppearance`], such as the trigger's
    /// measured width (clamped to the window bounds when wider than the viewport). Without it
    /// the listbox sizes itself to its labels, between 160 and 368 points.
    ///
    /// ```
    /// use rune_kit::{Select, SelectAppearance};
    ///
    /// let _select = Select::new("theme", &["System", "Light", "Dark"])
    ///     .appearance(SelectAppearance::Field)
    ///     .fill()
    ///     .menu_width(320.0);
    /// ```
    pub fn menu_width(mut self, w: f32) -> Self {
        self.menu_width = self.menu_width.fixed(w);
        self
    }
    /// Matches the open listbox's width to the trigger's laid-out width (floored at
    /// [`Self::menu_min_width`] when set and clamped to the viewport bounds), updating when the
    /// trigger resizes. Works with both [`Self::build`] and split [`Self::build_trigger`] /
    /// [`Self::build_overlay`]; overridden by explicit [`Self::menu_width`] regardless of order.
    pub fn match_trigger_width(mut self) -> Self {
        self.menu_width = self.menu_width.match_trigger();
        self
    }
    /// Minimum width floor in points for the open listbox (clamped to `>= 0.0`; non-finite values
    /// clear it). Floors [`Self::match_trigger_width`] (`trigger_w.max(min_w)`) or adjusts the
    /// default 160-point content floor; overridden by explicit [`Self::menu_width`].
    pub fn menu_min_width(mut self, w: f32) -> Self {
        self.menu_width = self.menu_width.min(w);
        self
    }
    /// The currently chosen option (its display label for [`Self::new`]/[`Self::grouped`], or its
    /// [`SelectOption::id`] for [`Self::options`]).
    pub fn current(mut self, c: Option<&str>) -> Self {
        self.current = c.map(str::to_owned);
        self
    }
    /// Explicit display label shown on the trigger (and exposed as its accessibility value)
    /// instead of looking up [`Self::current`] inside `options`.
    ///
    /// Useful with [`Self::options`] for custom or out-of-list values (such as `"1:750"` in a
    /// scale preset dropdown) or with [`Self::build_trigger`] inside a `rune::memo` subtree
    /// passed an empty option slice (matching [`crate::Combobox::current_label`]).
    ///
    /// ```
    /// # use rune_kit::{Kit, Select, SelectOption};
    /// # let kit = Kit::neutral(true);
    /// let presets = [SelectOption::new("100", "1:100"), SelectOption::new("500", "1:500")];
    /// let _trigger = Select::options("scale", &presets)
    ///     .current(Some("custom"))
    ///     .current_label(Some("1:750"))
    ///     .build_trigger(&kit);
    /// ```
    pub fn current_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.current_label = label.map(Into::into);
        self
    }
    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.placeholder = p.into();
        self
    }
    /// The accessible name: what the choice is for ("Model"). Assistive technology reads the
    /// chosen option as its value. Without it the placeholder names the select.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.name = Some(l.into());
        self
    }
    /// A 14 pt icon placed before the trigger label (after [`Self::leading`] when both are set),
    /// hidden from assistive technology. Matches [`crate::MenuItem::icon`].
    ///
    /// ```
    /// # use rune_kit::{Kit, Select};
    /// # let k = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// let _trigger = Select::new("filter", &["All", "Open"])
    ///     .current(Some("All"))
    ///     .icon(k.glyph.search)
    ///     .build(&k, &mut layer);
    /// ```
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }
    /// A custom element (such as a colour swatch, logo, or glyph) placed before the trigger label,
    /// vertically centred and hidden from assistive technology.
    ///
    /// ```
    /// # use rune::el;
    /// # use rune_kit::{Kit, Select};
    /// # let k = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// let swatch = el().size(10.0, 10.0).radius(5.0).fill(k.c.bg_accent);
    /// let _trigger = Select::new("color", &["Blue", "Red"])
    ///     .current(Some("Blue"))
    ///     .leading(swatch)
    ///     .build(&k, &mut layer);
    /// ```
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Some(e);
        self
    }
    /// An optional compact element (such as a status badge or chip) placed between the trigger
    /// label and the disclosure chevron, vertically centred and hidden from assistive technology.
    ///
    /// ```
    /// # use rune_kit::{Badge, Kit, Select};
    /// # let k = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// let _trigger = Select::new("origin", &["Default", "Custom"])
    ///     .current(Some("Default"))
    ///     .trailing(Badge::new("Layer").build(&k))
    ///     .build(&k, &mut layer);
    /// ```
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(e);
        self
    }
    pub fn open(mut self, o: bool) -> Self {
        self.open = o;
        self
    }
    /// Step through options with Up and Down while the select is closed, calling
    /// [`Self::on_choose`] without opening the popup (matching Chromium and Windows native
    /// `<select>` behaviour).
    ///
    /// Defaults to `false`, where Up and Down open the popup (AppKit `NSPopUpButton`). When
    /// enabled, Up and Down clamp at the first and last option, start from the first option on
    /// Down or last option on Up when [`Self::current`] is `None`, and leave `Alt+Down`, Space,
    /// and pointer press opening the popup as usual.
    ///
    /// ```
    /// use rune_kit::Select;
    ///
    /// struct App { theme: String, open: bool }
    /// let _select = Select::new("theme", &["System", "Light", "Dark"])
    ///     .current(Some("Light"))
    ///     .step_closed(true)
    ///     .on_choose(|s: &mut App, v: &str, _| s.theme = v.to_owned());
    /// ```
    pub fn step_closed(mut self, enabled: bool) -> Self {
        self.step_closed = enabled;
        self
    }
    pub fn invalid(mut self, i: bool) -> Self {
        self.invalid = i;
        self
    }
    pub fn appearance(mut self, a: SelectAppearance) -> Self {
        self.appearance = a;
        self
    }
    /// The keyboard-highlighted option while open (its display label for
    /// [`Self::new`]/[`Self::grouped`], or its [`SelectOption::id`] for [`Self::options`]).
    pub fn highlighted(mut self, o: Option<&str>) -> Self {
        self.highlighted = o.map(str::to_owned);
        self
    }
    pub fn placement(mut self, p: Placement) -> Self {
        self.placement = p;
        self
    }
    /// Blurs what the window draws behind the open listbox surface ([`El::backdrop_blur`](rune::El::backdrop_blur)),
    /// overriding [`Kit::metrics`](crate::Kit::metrics)'s `popup_backdrop`. `0.0` turns blur off;
    /// negative or non-finite values clamp to `0.0`.
    pub fn backdrop_blur(mut self, sigma: f32) -> Self {
        self.surface = self.surface.backdrop_blur(sigma);
        self
    }
    /// Replaces the open listbox's surface fill colour (for example a translucent tint over
    /// [`Self::backdrop_blur`]), overriding the theme fill and `Kit::metrics.popup_backdrop`.
    pub fn surface_fill(mut self, fill: Color) -> Self {
        self.surface = self.surface.surface_fill(fill);
        self
    }
    crate::controls::state_setters!();
    /// The trigger's press (open or close the listbox).
    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.toggle = Some(Box::new(move |e: El| e.on_press(f)));
        self
    }
    /// [`Self::on_toggle`] whose callback receives the change's [`Tx`], so opening or closing
    /// can focus, scroll, or announce in the same commit.
    ///
    /// ```
    /// use rune::Tx;
    /// use rune_kit::Select;
    ///
    /// struct App { open: bool }
    /// let _select = Select::new("fruit", &["Apple", "Pear"]).on_toggle_tx(|s: &mut App, tx: &mut Tx| {
    ///     s.open = !s.open;
    ///     tx.instant();
    /// });
    /// ```
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.toggle = Some(Box::new(move |e: El| e.on_press_tx(f)));
        self
    }
    /// Presses outside and Escape close the listbox. While open it holds keyboard focus.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.dismiss = Some(dismissal(scrim_key(&self.key), f));
        self
    }
    /// [`Self::on_close`] whose callback receives the change's [`Tx`], so closing on an outside
    /// press or Escape can focus, scroll, or announce in the same commit.
    ///
    /// ```
    /// use rune::Tx;
    /// use rune_kit::Select;
    ///
    /// struct App { open: bool }
    /// let _select = Select::new("fruit", &["Apple", "Pear"]).on_close_tx(|s: &mut App, tx: &mut Tx| {
    ///     s.open = false;
    ///     tx.focus("after", true);
    /// });
    /// ```
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.dismiss = Some(dismissal_tx(scrim_key(&self.key), f));
        self
    }
    /// Dismisses the open listbox on a non-momentum wheel event outside its surface and forwards
    /// that wheel to what lies beneath ([`El::modal_wheel_outside`](rune::El::modal_wheel_outside)).
    ///
    /// Off by default (`false`). Requires [`Self::on_close`] or [`Self::on_close_tx`] (in any order).
    ///
    /// ```
    /// # use rune_kit::Select;
    /// # struct App { open: bool }
    /// let _select = Select::new("fruit", &["Apple", "Pear"])
    ///     .on_close(|s: &mut App| s.open = false)
    ///     .modal_wheel_outside(true);
    /// ```
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.modal_wheel_outside = enabled;
        self
    }
    /// Choosing an option: `f(state, value, tx)`, where `value` is the option label for
    /// [`Self::new`]/[`Self::grouped`] or [`SelectOption::id`] for [`Self::options`].
    pub fn on_choose<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + Clone + 'static) -> Self {
        let step = f.clone();
        self.choose = Some(Box::new(move |v: &str| {
            let (f, v) = (f.clone(), v.to_owned());
            Box::new(move |e: El| e.on_press_tx(move |s: &mut S, tx: &mut Tx| f(s, &v, tx)))
        }));
        self.step_key = Some(Box::new(move |e: El, options: Vec<(String, bool)>, current: Option<String>| {
            e.on_key(move |s: &mut S, ev: &rune::KeyEvent, tx: &mut Tx| {
                if ev.mods != rune::Mods::default() || !matches!(ev.key, rune::Key::Up | rune::Key::Down) {
                    return false;
                }
                let Some(next) = step_option(&options, current.as_deref(), ev.key == rune::Key::Down) else {
                    return true;
                };
                if current.as_deref() != Some(next) {
                    step(s, next, tx);
                }
                true
            })
        }));
        self
    }

    /// The field alone, for an app that opens its own menu or picker on press (`on_toggle`):
    /// `open` still turns the chevron and highlights the field, but no listbox is built.
    pub fn trigger(mut self, k: &Kit) -> El {
        self.field(k)
    }

    fn trigger_el(&mut self, k: &Kit) -> El {
        self.field(k)
            .has_popup(rune::HasPopup::Listbox)
            .controls(content_key(&self.key))
    }

    /// Builds only the keyed trigger element (`{key}-trigger`) with listbox popup semantics
    /// without mounting any overlay, for pairing with [`Self::build_overlay`] using the same
    /// `key` when the trigger sits inside a clipped or `rune::memo` subtree and overlays mount
    /// at the window root (matching [`crate::Combobox::build_trigger`]).
    pub fn build_trigger(mut self, k: &Kit) -> El {
        self.trigger_el(k)
    }

    /// Pushes only the open listbox's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled. Pair with [`Self::build_trigger`] using the same `key` (matching
    /// [`crate::Combobox::build_overlay`]).
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        if self.state == State::Disabled || !self.open {
            return;
        }
        let c = &k.c;
        let row_m = k.popup_row_metrics();
        let anchor_key = trigger_key(&self.key);
        // About six and three-quarter rows tall at most, so a longer list shows its next row's label
        // fading under the edge and reads as one that scrolls (hex#840); consecutive options
        // sit 2 points apart, headers flush.
        let mut list = col().key("rows").padding(4.0).items_stretch();
        let mut group: Option<&str> = None;
        let mut after_item = false;
        let count = self.options.len();
        for (i, opt) in self.options.iter().enumerate() {
            if opt.group.as_deref() != group {
                group = opt.group.as_deref();
                if let Some(g) = group {
                    list = list.child(
                        row()
                            .key(format!("group{i}"))
                            .h(row_m.height)
                            .px(12.0)
                            .center_y()
                            .child(text(g).font(k.ty.small_medium).color(c.text_faint)),
                    );
                    after_item = false;
                }
            }
            let selected = self.current.as_deref() == Some(opt.id.as_str());
            let row_key = if self.keyed_options {
                format!("{}-option-{}", self.key, opt.id)
            } else {
                format!("option{i}")
            };
            let mut item = row()
                .key(row_key)
                .role("option")
                .focusable(!opt.disabled)
                .focus_selected(selected)
                .disabled(opt.disabled)
                .label(opt.label.clone())
                .position_in_set(i + 1, count)
                .h(row_m.height)
                .pl(12.0)
                .pr(6.0)
                .gap(8.0)
                .center_y()
                .radius(row_m.radius)
                .mt(if after_item { 2.0 } else { 0.0 })
                .child(
                    text(opt.label.clone()).key("label").font(k.ty.ui_compact).color(c.text_base).grow(1.0).shrink().truncate().a11y_hidden(),
                )
                .child(el().key("indicator").size(16.0, 16.0).center().a11y_hidden().child(
                    icon(k.glyph.check_small, 14.0).color(c.icon_base).opacity(if selected { 1.0 } else { 0.0 }),
                ));
            if let Some(d) = self.details.get(i).and_then(|d| d.as_deref()).or(opt.detail.as_deref()) {
                item = item.description(d);
            }
            if !opt.disabled {
                if self.highlighted.as_deref() == Some(opt.id.as_str()) {
                    item = item.fill(c.hover);
                } else {
                    item = item.focus_highlight(c.hover);
                }
                if let Some(f) = &self.choose {
                    item = f(&opt.id)(item);
                }
            }
            item = k.disabled_dim(item, opt.disabled);
            list = list.child(item);
            after_item = true;
        }
        let name = self.name.clone().unwrap_or_else(|| self.placeholder.clone());
        let listbox = col()
            .key(content_key(&self.key))
            .role("listbox")
            .label(name)
            .focus_group()
            .focus_return(&anchor_key)
            .max_h(listbox_max_height(row_m.height))
            .min_h(0.0)
            .shrink();
        let listbox = self.menu_width.apply_listbox(listbox, &anchor_key, 160.0, 368.0);
        let surface = k.apply_popup_surface(
            listbox.radius(k.radius_md()),
            c.layer_01,
            self.surface.backdrop_blur,
            self.surface.surface_fill,
        );
        let content = k.elevate(
            surface.child(fit_scroll_bar(k, &self.key, list)),
            &k.elevation.floating,
        );
        push_anchored_modal(k, layer, self.dismiss, content, &anchor_key, self.placement, 2.0, self.modal_wheel_outside);
    }

    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) -> El {
        let trigger = self.trigger_el(k);
        self.build_overlay(k, layer);
        trigger
    }

    /// The closed or open field: label, chevron, and the press that toggles the listbox.
    fn field(&mut self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let anchor_key = trigger_key(&self.key);
        let red = self.invalid && !disabled && k.invalid_text;
        let current_label = self.current_label.take().or_else(|| {
            self.current.as_deref().and_then(|id| {
                if self.keyed_options {
                    self.options.iter().find(|opt| opt.id == id).map(|opt| opt.label.clone())
                } else {
                    Some(id.to_owned())
                }
            })
        });
        let (label, ink) = match &current_label {
            Some(v) => (v.clone(), if red { c.danger.fg } else { c.text_base }),
            None => (self.placeholder.clone(), if red { c.danger.fg } else { c.text_faint }),
        };
        let icon_ink = if red {
            c.danger.fg
        } else if current_label.is_some() {
            c.icon_base
        } else {
            c.icon_muted
        };
        let sm = k.select_metrics();
        let chevron: &'static Icon = if self.open { k.glyph.chevron_up } else { k.glyph.chevron_down };
        // Named for what it chooses, its value the chosen option; the text and chevron inside
        // show the same.
        let name = self.name.clone().unwrap_or_else(|| self.placeholder.clone());
        let mut trigger = row().key(anchor_key.clone()).role("combobox").label(name)
            .expanded(self.open).disabled(disabled).center_y()
            .focusable(!disabled);
        if let Some(v) = &current_label {
            trigger = trigger.a11y_value(v.clone());
        }
        trigger = match self.appearance {
            SelectAppearance::Inline => {
                let font = TextStyle { line_height: 16.0, ..k.ty.ui_medium };
                let hover = self.state == State::Hover || self.open;
                // select.css: the inline trigger takes the default ring, 2 out, while closed
                // (opencode#64909).
                let t = if self.open { trigger.no_focus_ring() } else { k.focus_ring_state(trigger, 2.0, 2.0, self.state == State::Focus) };
                let mut t = t
                    .h(24.0)
                    .pl(8.0)
                    .pr(4.0)
                    .py(4.0)
                    .gap(4.0)
                    .radius(k.radius.sm);
                if let Some(leading) = self.leading.take() {
                    t = t.child(row().key("leading").center_y().a11y_hidden().child(leading));
                }
                if let Some(ic) = self.icon {
                    t = t.child(icon(ic, TRIGGER_ICON).key("icon").color(icon_ink).a11y_hidden());
                }
                t = t.child(text(label).key("value").font(font).color(ink).truncate().a11y_hidden());
                if let Some(trailing) = self.trailing.take() {
                    t = t.child(row().key("trailing").center_y().a11y_hidden().child(trailing));
                }
                t = t.child(icon(chevron, sm.chevron).key("chevron").color(c.icon_muted).a11y_hidden());
                k.overlay_state(t, self.state, hover, !disabled)
            }
            SelectAppearance::Field => {
                let t = if self.fill { trigger.w_full().shrink() } else { trigger.w(self.width) };
                let mut t = t
                    .h(28.0)
                    .pl(8.0)
                    .pr(6.0)
                    .gap(8.0)
                    .radius(k.radius.md)
                    .fill(if self.open || self.state == State::Hover { over(c.hover, c.bg_base) } else { c.bg_base });
                if let Some(leading) = self.leading.take() {
                    t = t.child(row().key("leading").center_y().a11y_hidden().child(leading));
                }
                if let Some(ic) = self.icon {
                    t = t.child(icon(ic, TRIGGER_ICON).key("icon").color(icon_ink).a11y_hidden());
                }
                t = t.child(
                    row()
                        .key("value")
                        .grow(1.0)
                        .shrink()
                        .child(text(label).font(k.ty.ui_compact).color(ink).truncate())
                        .a11y_hidden(),
                );
                if let Some(trailing) = self.trailing.take() {
                    t = t.child(row().key("trailing").center_y().a11y_hidden().child(trailing));
                }
                t = t.child(
                    el().size(sm.chevron_box, sm.chevron_box)
                        .center()
                        .child(icon(chevron, sm.chevron).key("chevron").color(c.icon_muted))
                        .a11y_hidden(),
                );
                // select.css:34-35, 100-108: a 1 point ring just inside the box, in place of the
                // shadow, while focus is in the closed field (`:focus-within`) or it's invalid.
                if self.invalid && !disabled {
                    t = t.outline(1.0, -1.0, c.danger.fg).no_focus_ring();
                } else if self.state == State::Focus && !self.open {
                    t = t.outline(1.0, -1.0, c.border_focus).no_focus_ring();
                } else {
                    t = k.elevate(t, k.elevation.input());
                    // select.css:73,100-103: focus inside drops the shadow and the hover tint.
                    t = if self.open { t.no_focus_ring() } else { t.focus_within_ring(1.0, -1.0, c.border_focus).focus_within_flat() };
                    if self.state == State::Rest && !self.open {
                        t = k.apply_hover_motion(t.hover(c.hover));
                    }
                }
                t
            }
        };
        if disabled {
            return k.disabled_dim(trigger, true);
        }
        if let Some(f) = self.toggle.take() {
            trigger = f(trigger);
        }
        if self.step_closed && !self.open && let Some(step) = self.step_key.take() {
            let options: Vec<(String, bool)> = self.options.iter().map(|opt| (opt.id.clone(), opt.disabled)).collect();
            trigger = step(trigger, options, self.current.clone());
        }
        trigger
    }
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;
