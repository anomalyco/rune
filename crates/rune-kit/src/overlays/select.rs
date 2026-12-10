//! Select (`@opencode/ui` forms/select): an inline trigger and a listbox of menu items with a
//! check on the selected option, optionally grouped.
//!
//! Whether it's open is the app's (either via `open_state` + [`SelectState`] or manually via
//! `open`, `on_toggle`, and `on_close`); how it opens and closes is Rune's
//! modal stack (`runtime/input/modal_focus.rs`): it takes focus, Escape and a press outside
//! close it, and focus goes back to the trigger, without a ring when the pointer opened it, as
//! Desktop's menu machine has it (`ui/src/navigation/menu/machine.ts`).
//!
//! All WAI-ARIA semantics, closed arrow stepping, modal dismissal, focus return, and floating
//! placement delegate directly to [`crate::headless::Select`].

use rune::{Color, El, Icon, TextStyle, Transition, Tx, col, el, icon, row, spacer, text};
use rune_motion::{Effect, Spring, SpringPair, tokens};

pub use rune_headless::{SelectEvent, SelectOption, SelectPhase, SelectState};
#[cfg(test)]
use rune_headless::step_select_option as step_option;

use super::overlay::{Placement, trigger_key};
use super::popover::{MenuWidth, PopupSurface, fit_scroll_bar};
use crate::{ControlSize, Kit, State, headless, over};

/// The listbox's tallest: its 4-point padding, six rows (2 points apart), and most of the
/// seventh, whose label shows fading under the edge (206 points at the default 28-point row).
fn listbox_max_height(row_height: f32) -> f32 {
    4.0 + 6.0 * (row_height + 2.0) + (row_height - 6.0).max(0.0)
}

/// Default size of a leading [`Select::icon`] glyph in points (matches [`crate::MenuItem::icon`]).
const TRIGGER_ICON: f32 = 14.0;

struct TriggerMetrics {
    height: f32,
    pl: f32,
    pr: f32,
    py: f32,
    gap: f32,
    radius: f32,
    font: TextStyle,
    icon: f32,
    chevron: f32,
    chevron_box: f32,
}

fn trigger_metrics(k: &Kit, appearance: SelectAppearance, size: Option<ControlSize>) -> TriggerMetrics {
    let sm = k.select_metrics();
    let (resolved, height) = match size {
        Some(c) => (c, crate::tokens::metrics::non_neg(k.button_metrics(c).height)),
        None => match appearance {
            SelectAppearance::Inline => (ControlSize::Regular, k.text_size(24.0)),
            SelectAppearance::Field => (ControlSize::Large, k.text_size(28.0)),
        },
    };
    let (icon, chevron, chevron_box) = match resolved {
        ControlSize::Mini => (
            k.text_size(10.0),
            sm.chevron.min(k.text_size(12.0)),
            sm.chevron_box.min(k.text_size(14.0)),
        ),
        ControlSize::Small => (
            k.text_size(12.0),
            sm.chevron.min(k.text_size(14.0)),
            sm.chevron_box.min(k.text_size(16.0)),
        ),
        ControlSize::Regular | ControlSize::Large => (k.text_size(TRIGGER_ICON), sm.chevron, sm.chevron_box),
        ControlSize::ExtraLarge => (k.text_size(16.0), sm.chevron, sm.chevron_box),
    };
    let (pl, pr, py, gap, radius, font) = match (appearance, resolved) {
        (SelectAppearance::Inline, ControlSize::Mini) => (
            4.0, 2.0, 0.0, 2.0, k.radius.sm,
            TextStyle { size: k.text_size(9.0), line_height: k.text_size(12.0), ..k.ty.small_medium },
        ),
        (SelectAppearance::Inline, ControlSize::Small) => (6.0, 3.0, 2.0, 3.0, k.radius.sm, k.ty.small_medium),
        (SelectAppearance::Inline, ControlSize::Regular) => (
            8.0, 4.0, 4.0, 4.0, k.radius.sm,
            TextStyle { line_height: k.text_size(16.0), ..k.ty.ui_medium },
        ),
        (SelectAppearance::Inline, ControlSize::Large) => (10.0, 6.0, 4.0, 6.0, k.radius.md, k.ty.ui_medium),
        (SelectAppearance::Inline, ControlSize::ExtraLarge) => (12.0, 8.0, 6.0, 6.0, k.radius.lg, k.ty.body_medium),
        (SelectAppearance::Field, ControlSize::Mini) => (
            5.0, 3.0, 0.0, 4.0, k.radius.sm,
            TextStyle { size: k.text_size(9.0), line_height: k.text_size(12.0), ..k.ty.small },
        ),
        (SelectAppearance::Field, ControlSize::Small) => (6.0, 4.0, 0.0, 6.0, k.radius.sm, k.ty.small),
        (SelectAppearance::Field, ControlSize::Regular) => (8.0, 5.0, 0.0, 6.0, k.radius.md, k.ty.ui_compact),
        (SelectAppearance::Field, ControlSize::Large) => (8.0, 6.0, 0.0, 8.0, k.radius.md, k.ty.ui_compact),
        (SelectAppearance::Field, ControlSize::ExtraLarge) => (12.0, 8.0, 0.0, 10.0, k.radius.lg, k.ty.body),
    };
    TriggerMetrics { height, pl, pr, py, gap, radius, font, icon, chevron, chevron_box }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SelectAppearance {
    /// The trigger the kit renders today: borderless, 24 points tall.
    #[default]
    Inline,
    /// The 280 point field look (`data-appearance` unset).
    Field,
}

/// `Select::new("fruit", &FRUITS).current(s.fruit.as_deref()).open(..).on_choose(|s, v, _| ..)`.
///
/// Use [`Select::options`] with [`SelectOption`] when labels can repeat or values have stable IDs.
pub struct Select {
    headless: headless::Select,
    width: f32,
    fill: bool,
    menu_width: MenuWidth,
    icon: Option<&'static Icon>,
    leading: Option<El>,
    trailing: Option<El>,
    invalid: bool,
    state: State,
    appearance: SelectAppearance,
    size: Option<ControlSize>,
    surface: PopupSurface,
}

impl Select {
    fn base(key: impl Into<String>, keyed_options: bool) -> Select {
        Select {
            headless: headless::Select::new(key)
                .placement(Placement::BottomEnd)
                .gap(2.0)
                .key_options_by_index(!keyed_options)
                .match_current_by_id(keyed_options)
                .emit_active_descendant(false),
            width: 280.0,
            fill: false,
            menu_width: MenuWidth::default(),
            icon: None,
            leading: None,
            trailing: None,
            invalid: false,
            state: State::Rest,
            appearance: SelectAppearance::Inline,
            size: None,
            surface: PopupSurface::default(),
        }
    }

    pub fn new<S: AsRef<str>>(key: impl Into<String>, options: &[S]) -> Select {
        let mut s = Self::base(key, false);
        s.headless = s.headless.options(options.iter().map(|o| {
            let label = o.as_ref().to_owned();
            SelectOption::new(label.clone(), label)
        }));
        s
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
        let mut s = Self::base(key, true);
        s.headless = s.headless.options(options);
        s
    }

    /// Options under section headers: `(group, option)` pairs, in order.
    pub fn grouped(key: impl Into<String>, options: &[(&str, &str)]) -> Select {
        let mut s = Self::base(key, false);
        s.headless = s.headless.options(options.iter().map(|(g, o)| {
            let label = (*o).to_owned();
            SelectOption::new(label.clone(), label).group(*g)
        }));
        s
    }

    /// Secondary text after each option (in option order; `None` for none).
    pub fn details<S: AsRef<str>>(mut self, d: &[Option<S>]) -> Self {
        self.headless = self.headless.details(d);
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
        self.headless = self.headless.current(c);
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
        self.headless = self.headless.current_label(label);
        self
    }

    pub fn placeholder(mut self, p: impl Into<String>) -> Self {
        self.headless = self.headless.placeholder(p);
        self
    }

    /// The accessible name: what the choice is for ("Model"). Assistive technology reads the
    /// chosen option as its value. Without it the placeholder names the select.
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.headless = self.headless.label(l);
        self
    }

    /// An icon placed before the trigger label (14 pt by default, scaled with
    /// [`Self::control_size`] and [`Kit::with_text_scale`]; after [`Self::leading`] when both are
    /// set), hidden from assistive technology. Matches [`crate::MenuItem::icon`].
    pub fn icon(mut self, i: &'static Icon) -> Self {
        self.icon = Some(i);
        self
    }

    /// A custom element (such as a colour swatch, logo, or glyph) placed before the trigger label,
    /// vertically centred and hidden from assistive technology.
    pub fn leading(mut self, e: El) -> Self {
        self.leading = Some(e);
        self
    }

    /// An optional compact element (such as a status badge or chip) placed between the trigger
    /// label and the disclosure chevron, vertically centred and hidden from assistive technology.
    pub fn trailing(mut self, e: El) -> Self {
        self.trailing = Some(e);
        self
    }

    /// Controls whether the listbox overlay is mounted manually (clears any prior
    /// [`Self::open_state`] binding; last call wins).
    pub fn open(mut self, o: bool) -> Self {
        self.headless = self.headless.open(o);
        self
    }

    /// Binds this select's open state to an app-owned [`SelectState`] reached through `access`
    /// (following [`crate::Combobox`] and [`crate::ComboboxState`]).
    ///
    /// Automatically toggles on trigger press, closes on `Escape` and outside press, and closes
    /// before invoking [`Self::on_choose`] when an enabled option is picked. Works with
    /// [`Self::new`], [`Self::options`], and [`Self::grouped`], as well as split
    /// [`Self::build_trigger`] / [`Self::build_overlay`] and standalone [`Self::trigger`]. Any
    /// explicit [`Self::on_toggle`] or [`Self::on_close`] callback still runs afterwards as an
    /// observer hook regardless of call order.
    ///
    /// ```
    /// # use rune_kit::{Kit, Select, SelectOption, SelectState};
    /// # struct App { theme: String, theme_picker: SelectState }
    /// # let s = App { theme: "system".into(), theme_picker: SelectState::default() };
    /// # let k = Kit::neutral(true);
    /// # let mut layer = Vec::new();
    /// let themes = [SelectOption::new("system", "System"), SelectOption::new("dark", "Dark")];
    /// let _trigger = Select::options("theme", &themes)
    ///     .current(Some(&s.theme))
    ///     .open_state(&s.theme_picker, |s: &mut App| &mut s.theme_picker)
    ///     .on_choose(|s: &mut App, id, _| s.theme = id.into())
    ///     .build(&k, &mut layer);
    /// ```
    pub fn open_state<S: 'static>(
        mut self,
        state: &SelectState,
        access: impl for<'a> Fn(&'a mut S) -> &'a mut SelectState + 'static,
    ) -> Self {
        self.headless = self.headless.open_state(state, access);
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
    pub fn step_closed(mut self, enabled: bool) -> Self {
        self.headless = self.headless.step_closed(enabled);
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

    /// Scales the trigger to a [`ControlSize`], taking its height from `Kit::metrics.button`
    /// (`Mini` 16 pt, `Small` 20 pt, `Regular` 24 pt, `Large` 28 pt, `ExtraLarge` 36 pt by
    /// default, following [`Kit::with_text_scale`]) so selects line up with neighbouring buttons
    /// and icon buttons at the same size. Compact sizes also tighten padding, gap, typography,
    /// leading icon, and default chevron metrics. Without this call, [`SelectAppearance::Inline`]
    /// stays at 24 pt (`Regular`) and [`SelectAppearance::Field`] stays at 28 pt (`Large`).
    pub fn control_size(mut self, size: ControlSize) -> Self {
        self.size = Some(size);
        self
    }

    /// The keyboard-highlighted option while open (its display label for
    /// [`Self::new`]/[`Self::grouped`], or its [`SelectOption::id`] for [`Self::options`]).
    pub fn highlighted(mut self, o: Option<&str>) -> Self {
        self.headless = self.headless.highlighted(o);
        self
    }

    pub fn placement(mut self, p: Placement) -> Self {
        self.headless = self.headless.placement(p);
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
        self.headless = self.headless.on_toggle(f);
        self
    }

    /// [`Self::on_toggle`] whose callback receives the change's [`Tx`], so opening or closing
    /// can focus, scroll, or announce in the same commit.
    pub fn on_toggle_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.headless = self.headless.on_toggle_tx(f);
        self
    }

    /// Presses outside and Escape close the listbox. While open it holds keyboard focus.
    pub fn on_close<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.headless = self.headless.on_close(f);
        self
    }

    /// [`Self::on_close`] whose callback receives the change's [`Tx`], so closing on an outside
    /// press or Escape can focus, scroll, or announce in the same commit.
    pub fn on_close_tx<S: 'static>(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.headless = self.headless.on_close_tx(f);
        self
    }

    /// Dismisses the open listbox on a non-momentum wheel event outside its surface and forwards
    /// that wheel to what lies beneath ([`El::modal_wheel_outside`](rune::El::modal_wheel_outside)).
    ///
    /// Off by default (`false`). Requires [`Self::open_state`], [`Self::on_close`], or
    /// [`Self::on_close_tx`] (in any order).
    pub fn modal_wheel_outside(mut self, enabled: bool) -> Self {
        self.headless = self.headless.modal_wheel_outside(enabled);
        self
    }

    /// Choosing an option: `f(state, value, tx)`, where `value` is the option label for
    /// [`Self::new`]/[`Self::grouped`] or [`SelectOption::id`] for [`Self::options`].
    pub fn on_choose<S: 'static>(mut self, f: impl Fn(&mut S, &str, &mut Tx) + Clone + 'static) -> Self {
        self.headless = self.headless.on_choose(f);
        self
    }

    /// The field alone, for an app that opens its own menu or picker on press (`on_toggle`):
    /// `open` still turns the chevron and highlights the field, but no listbox is built.
    pub fn trigger(mut self, k: &Kit) -> El {
        let visual = self.field_visual(k);
        self.headless
            .disabled(self.state == State::Disabled)
            .has_popup(false)
            .trigger(visual)
            .build_trigger()
    }

    /// Builds only the keyed trigger element (`{key}-trigger`) with listbox popup semantics
    /// without mounting any overlay, for pairing with [`Self::build_overlay`] using the same
    /// `key` when the trigger sits inside a clipped or `rune::memo` subtree and overlays mount
    /// at the window root (matching [`crate::Combobox::build_trigger`]).
    pub fn build_trigger(mut self, k: &Kit) -> El {
        let visual = self.field_visual(k);
        self.headless
            .disabled(self.state == State::Disabled)
            .trigger(visual)
            .build_trigger()
    }

    fn configure_overlay(self, k: &Kit) -> headless::Select {
        let disabled = self.state == State::Disabled;
        if disabled || !self.headless.is_open() {
            return self.headless.disabled(disabled);
        }
        let c = &k.c;
        let row_m = k.popup_row_metrics();
        let anchor_key = trigger_key(self.headless.key());
        let (small_medium, ui_compact) = (k.ty.small_medium, k.ty.ui_compact);
        let (text_faint, text_base, icon_base, hover) = (c.text_faint, c.text_base, c.icon_base, c.hover);
        let check_small = k.glyph.check_small;
        let ind_side = k.text_size(16.0);
        let check_side = k.text_size(14.0);
        let overlay_motion = k.motion.overlay;

        // About six and three-quarter rows tall at most, so a longer list shows its next row's
        // label fading under the edge and reads as one that scrolls (hex#840); consecutive
        // options sit 2 points apart, headers flush.
        let listbox = self.menu_width.apply_listbox(
            col().max_h(listbox_max_height(row_m.height)).min_h(0.0).shrink(),
            &anchor_key,
            160.0,
            368.0,
        );
        let surface = k.elevate(
            k.apply_popup_surface(
                listbox.radius(k.radius_md()),
                c.layer_01,
                self.surface.backdrop_blur,
                self.surface.surface_fill,
            ),
            &k.elevation.floating,
        );

        self.headless
            .disabled(false)
            .surface(surface)
            .rows_container(col().key("rows").padding(4.0).items_stretch())
            .render_group(move |i, g| {
                row()
                    .key(format!("group{i}"))
                    .h(row_m.height)
                    .px(12.0)
                    .center_y()
                    .child(text(g).font(small_medium).color(text_faint))
            })
            .render_option(move |opt| {
                let after_item = opt.index > 0 && !opt.after_group_header;
                let mut item = row()
                    .h(row_m.height)
                    .pl(12.0)
                    .pr(6.0)
                    .gap(8.0)
                    .center_y()
                    .radius(row_m.radius)
                    .mt(if after_item { 2.0 } else { 0.0 })
                    // Keep the label's intrinsic width (no `grow(1.0)`, whose zero flex-basis
                    // would leave the listbox at its 160 pt minimum) while still shrinking and
                    // truncating when capped; the spacer keeps the check at the trailing edge.
                    .child(
                        text(opt.label)
                            .key("label")
                            .font(ui_compact)
                            .color(text_base)
                            .shrink()
                            .truncate()
                            .a11y_hidden(),
                    )
                    .child(spacer().a11y_hidden())
                    .child(
                        el().key("indicator").size(ind_side, ind_side).center().a11y_hidden().child(
                            icon(check_small, check_side)
                                .color(icon_base)
                                .opacity(if opt.selected { 1.0 } else { 0.0 }),
                        ),
                    );
                if !opt.disabled {
                    item = if opt.highlighted {
                        item.fill(hover)
                    } else {
                        item.focus_highlight(hover)
                    };
                } else {
                    item = item.layer_opacity(0.5);
                }
                item
            })
            .wrap_anchored(move |anchored| {
                let fade = Transition {
                    insertion: Effect::IDENTITY,
                    removal: Effect::opacity(0.0),
                    springs: SpringPair::new(tokens::INSTANT, Spring::new(0.25, 0.0)),
                    ..Transition::identity()
                };
                anchored
                    .transition(fade)
                    .instant_changes()
                    .motion_intent(rune::MotionIntent::CUT)
                    .token_motion(overlay_motion)
            })
    }

    /// Pushes only the open listbox's dismiss scrim and anchored surface (`{key}-content`,
    /// anchored to `{key}-trigger` with focus return) into `layer`. Does nothing while closed or
    /// disabled. Pair with [`Self::build_trigger`] using the same `key` (matching
    /// [`crate::Combobox::build_overlay`]).
    pub fn build_overlay(self, k: &Kit, layer: &mut Vec<El>) {
        let key = self.headless.key().to_owned();
        self.configure_overlay(k)
            .build_overlay_with(layer, |rows| fit_scroll_bar(k, &key, rows));
    }

    pub fn build(mut self, k: &Kit, layer: &mut Vec<El>) -> El {
        let key = self.headless.key().to_owned();
        let visual = self.field_visual(k);
        self.configure_overlay(k)
            .trigger(visual)
            .build_with(layer, |rows| fit_scroll_bar(k, &key, rows))
    }

    /// Visual chrome for the closed or open trigger; ARIA roles, states, and handlers attach in
    /// [`headless::Select`].
    fn field_visual(&mut self, k: &Kit) -> El {
        let c = &k.c;
        let disabled = self.state == State::Disabled;
        let open = self.headless.is_open();
        let red = self.invalid && !disabled && k.invalid_text;
        let current_label = self.headless.resolve_current_label();
        let (label, ink) = match &current_label {
            Some(v) => (v.clone(), if red { c.danger.fg } else { c.text_base }),
            None => (
                self.headless.placeholder_text().to_owned(),
                if red { c.danger.fg } else { k.field_placeholder_color() },
            ),
        };
        let icon_ink = if red {
            c.danger.fg
        } else if current_label.is_some() {
            c.icon_base
        } else {
            c.icon_muted
        };
        let m = trigger_metrics(k, self.appearance, self.size);
        let chevron: &'static Icon = if open { k.glyph.chevron_up } else { k.glyph.chevron_down };
        let base = row().center_y();
        let trigger = match self.appearance {
            SelectAppearance::Inline => {
                let hover = self.state == State::Hover || open;
                // select.css: the inline trigger takes the default ring, 2 out, while closed
                // (opencode#64909).
                let t = if open {
                    base.no_focus_ring()
                } else {
                    k.focus_ring_state(base, 2.0, 2.0, self.state == State::Focus)
                };
                let mut t = t.h(m.height).pl(m.pl).pr(m.pr).py(m.py).gap(m.gap).radius(m.radius);
                if let Some(leading) = self.leading.take() {
                    t = t.child(row().key("leading").center_y().a11y_hidden().child(leading));
                }
                if let Some(ic) = self.icon {
                    t = t.child(icon(ic, m.icon).key("icon").color(icon_ink).a11y_hidden());
                }
                t = t.child(text(label).key("value").font(m.font).color(ink).truncate().a11y_hidden());
                if let Some(trailing) = self.trailing.take() {
                    t = t.child(row().key("trailing").center_y().a11y_hidden().child(trailing));
                }
                t = t.child(icon(chevron, m.chevron).key("chevron").color(c.icon_muted).a11y_hidden());
                k.overlay_state(t, self.state, hover, !disabled)
            }
            SelectAppearance::Field => {
                let t = if self.fill { base.w_full().shrink() } else { base.w(self.width) };
                let mut t = t
                    .h(m.height)
                    .pl(m.pl)
                    .pr(m.pr)
                    .gap(m.gap)
                    .radius(m.radius)
                    .fill(if open || self.state == State::Hover {
                        over(c.hover, c.bg_base)
                    } else {
                        c.bg_base
                    });
                if let Some(leading) = self.leading.take() {
                    t = t.child(row().key("leading").center_y().a11y_hidden().child(leading));
                }
                if let Some(ic) = self.icon {
                    t = t.child(icon(ic, m.icon).key("icon").color(icon_ink).a11y_hidden());
                }
                t = t.child(
                    row()
                        .key("value")
                        .grow(1.0)
                        .shrink()
                        .child(text(label).font(m.font).color(ink).truncate())
                        .a11y_hidden(),
                );
                if let Some(trailing) = self.trailing.take() {
                    t = t.child(row().key("trailing").center_y().a11y_hidden().child(trailing));
                }
                t = t.child(
                    el().size(m.chevron_box, m.chevron_box)
                        .center()
                        .child(icon(chevron, m.chevron).key("chevron").color(c.icon_muted))
                        .a11y_hidden(),
                );
                // select.css:34-35, 100-108: a 1 point ring just inside the box, in place of the
                // shadow, while focus is in the closed field (`:focus-within`) or it's invalid.
                if self.invalid && !disabled {
                    t = t.outline(1.0, -1.0, c.danger.fg).no_focus_ring();
                } else if self.state == State::Focus && !open {
                    t = t.outline(1.0, -1.0, c.border_focus).no_focus_ring();
                } else {
                    t = k.elevate(t, k.elevation.input());
                    // select.css:73,100-103: focus inside drops the shadow and the hover tint.
                    t = if open {
                        t.no_focus_ring()
                    } else {
                        t.focus_within_ring(1.0, -1.0, c.border_focus).focus_within_flat()
                    };
                    if self.state == State::Rest && !open {
                        t = k.apply_hover_motion(t.hover(c.hover));
                    }
                }
                t
            }
        };
        k.disabled_dim(trigger, disabled)
    }
}

#[cfg(test)]
#[path = "select_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "select_state_tests.rs"]
mod state_tests;

#[cfg(test)]
#[path = "select_size_tests.rs"]
mod size_tests;
