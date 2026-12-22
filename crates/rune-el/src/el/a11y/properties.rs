//! Element builders for accessible roles, relationships, state, and values.

use std::borrow::Cow;

use super::{A11yMore, AutoComplete, Checked, Current, HasPopup, LiveRegion, Orientation, Range, presets::PresetId};
use crate::El;
use crate::el::layout::{el_cold_setters, el_setter_pairs};

impl El {
    el_setter_pairs! {
        /// The element's accessible role. `"textbox"` on a container also makes a press anywhere
        /// on it (padding, a leading icon, a trailing label) focus its one reachable text editor and
        /// place the caret at the nearer end, without blurring a focused field or dragging the
        /// window; buttons and other controls inside keep their own presses. With zero or more
        /// than one reachable editor inside, the container does nothing special.
        [fn(e)] role / set_role(role: &'static str) => {
            // Pack explicit "group" into RoleTag so .role("group") never allocates ElCold.
            if role == "group" {
                e.role = crate::el::RoleTag::EXPLICIT_GROUP;
            } else {
                e.set_role_name(role);
            }
        };
        [fn(e)] label / set_label(label: impl Into<String>) => {
            e.cold_mut().label = Some(Cow::Owned(label.into()));
        };
    }

    /// The explicit accessible label set by [`El::label`], [`El::set_label`], or
    /// [`El::label_static`], or `None` if none was set.
    #[inline]
    pub fn label_ref(&self) -> Option<&str> {
        self.cold.label.as_deref()
    }

    el_cold_setters! {
        /// A longer explanation than the label, read after it (ARIA `aria-description`): what a
        /// setting does, or the shortcut a button has. The label stays short. Without one, an
        /// [`El::help`] tooltip describes the element; `description("")` turns that off.
        [a11y_more(description)] description(text: impl Into<String>) => Some(Cow::Owned(text.into()));
        /// [`El::description`] from a string that lives for the program (a translated message, a
        /// literal): kept as it is, with nothing copied, so a view that runs every frame pays
        /// nothing for it.
        [a11y_more(description)] description_static(text: &'static str) => Some(Cow::Borrowed(text));
        /// The element whose text names this one (ARIA `aria-labelledby`): a setting's title for
        /// its switch, a dialog's heading for the dialog. `key` names it as `Cx::layout` does, and the
        /// nearest element with that key counts: the first inside this one's parent, else inside its
        /// grandparent, and so on, so a component's controls can all name their own `"title"`. A label
        /// set with [`El::label`] wins.
        [a11y_more(labelled_by)] labelled_by(key: impl Into<String>) => Some(Cow::Owned(key.into()));
        /// The element whose text describes this one (ARIA `aria-describedby`): a setting's
        /// explanation for its switch, a dialog's message for the dialog.
        [a11y_more(described_by)] described_by(key: impl Into<String>) => Some(Cow::Owned(key.into()));
        /// The element is still changing and a reader should wait for it to settle (ARIA
        /// `aria-busy`): a turn while the reply streams, a tool call while it runs.
        [el(e)] busy(busy: bool) => e.set_a11y_flag(
            busy, PresetId::Busy, A11yMore::busy, A11yMore::set_busy,
        );
        /// Whether the value entered here fails validation (ARIA `aria-invalid`).
        [el(e)] invalid(invalid: bool) => e.set_a11y_flag(
            invalid, PresetId::Invalid, A11yMore::invalid, A11yMore::set_invalid,
        );
        /// How a column header sorts its table: `Some(true)` ascending, `Some(false)` descending
        /// (ARIA `aria-sort`).
        [el(e)] sorted(ascending: Option<bool>) => e.set_a11y_opt(ascending, ascending.map(PresetId::sorted), |m| m.sorted, |m, v| m.sorted = v);
        /// The value assistive technology reads for a control whose value isn't its text: a
        /// picker's chosen item, a colour well's colour, a step counter's "3 of 5". Text fields
        /// report their text and range controls their number without it.
        [a11y_more(value)] a11y_value(text: impl Into<String>) => Some(text.into());
        /// Whether a toggleable or selectable control is on across native accessibility and the web
        /// accessibility mirror:
        ///
        /// - `checkbox`, `switch`, `radio`, `menuitem`, `menuitemcheckbox`, `menuitemradio`, and
        ///   `treeitem`: checked state (AccessKit `toggled`, ARIA `aria-checked`).
        /// - `button`: pressed state (AccessKit `toggled`, ARIA `aria-pressed`).
        /// - `option` and `tab`: selected state (AccessKit `selected`, ARIA `aria-selected`),
        ///   taking precedence over [`El::focus_selected`] so a multi-select listbox can mark
        ///   several options selected independently of the active Tab stop.
        ///
        /// Leave it unset on controls that carry none of these states.
        [a11y(checked)] checked(on: bool) => Some(if on { Checked::True } else { Checked::False });
        /// A checkbox that is partly on: some of what it controls is (ARIA `aria-checked="mixed"`).
        [a11y(checked)] checked_mixed() => Some(Checked::Mixed);
        /// Mark this element unavailable to assistive technology (ARIA `aria-disabled`) without
        /// altering its keyboard focusability.
        ///
        /// Unlike [`El::disabled`], calling `aria_disabled(true)` leaves [`El::focusable`],
        /// `Cx::web_focus`, and an earlier [`El::disabled`] untouched, so a pending or unavailable
        /// control can remain in the Tab order and accept assistive focus while activation actions
        /// stay suppressed (WAI-ARIA Authoring Practices: *Focusability of Disabled Controls*).
        /// Leave its press handler off as well, or call [`El::aria_disabled_pressable`] with
        /// `true` to opt into press delivery while remaining `aria-disabled`.
        ///
        /// ```
        /// # use rune::{el, text};
        /// let pending = el()
        ///     .key("save")
        ///     .role("button")
        ///     .focusable(true)
        ///     .aria_disabled(true)
        ///     .child(text("Saving…"));
        /// ```
        [el(e)] aria_disabled(disabled: bool) => if e.cold.a11y.disabled != disabled {
            e.cold_mut().a11y.disabled = disabled;
        };
        /// Opt an [`El::aria_disabled`] control into delivering [`El::on_press`] events (pointer
        /// clicks, touch taps, `Space`/`Enter`, and assistive `Click`) while still announcing
        /// unavailable state (`aria-disabled="true"`), keeping the default cursor, and suppressing
        /// hover/press visual feedback, drags, and secondary/double/middle presses.
        ///
        /// Has no effect when the control (or an ancestor) is hard-disabled via [`El::disabled`]
        /// or sits inside a non-pressable [`El::aria_disabled`] ancestor.
        [el(e)] aria_disabled_pressable(pressable: bool) => e.set_a11y_flag(
            pressable, PresetId::DisabledPressable, A11yMore::disabled_pressable, A11yMore::set_disabled_pressable,
        );
        /// Whether users may select more than one item in a `listbox`, `tree`, `grid`, or
        /// `tablist` (ARIA `aria-multiselectable`).
        ///
        /// ```
        /// # use rune::{col, el, text};
        /// let list = col()
        ///     .key("fruits")
        ///     .role("listbox")
        ///     .multiselectable(true)
        ///     .child(el().key("apple").role("option").child(text("Apple")));
        /// ```
        [el(e)] multiselectable(on: bool) => e.set_a11y_flag(
            on, PresetId::Multiselectable, A11yMore::multiselectable, A11yMore::set_multiselectable,
        );
        /// Whether user input or selection is required on this control before submitting (ARIA
        /// `aria-required`).
        ///
        /// ```
        /// # use rune::{el, text};
        /// let picker = el().key("country").role("combobox").required(true).child(text("Country"));
        /// ```
        [el(e)] required(on: bool) => e.set_a11y_flag(
            on, PresetId::Required, A11yMore::required, A11yMore::set_required,
        );
        /// The kind of interactive popup this element triggers (ARIA `aria-haspopup`).
        ///
        /// ```
        /// # use rune::{HasPopup, el, text};
        /// let trigger = el()
        ///     .key("actions")
        ///     .role("button")
        ///     .has_popup(HasPopup::Menu)
        ///     .child(text("Actions"));
        /// ```
        [el(e)] has_popup(kind: HasPopup) => e.set_a11y_opt(Some(kind), Some(PresetId::has_popup(kind)), |m| m.has_popup, |m, v| m.has_popup = v);
        /// The layout orientation of a composite control, toolbar, scrollbar, or separator (ARIA
        /// `aria-orientation`).
        ///
        /// ```
        /// # use rune::{Orientation, row};
        /// let bar = row().key("tabs").role("tablist").orientation(Orientation::Horizontal);
        /// ```
        [el(e)] orientation(orientation: Orientation) => e.set_a11y_opt(Some(orientation), Some(PresetId::orientation(orientation)), |m| m.orientation, |m, v| m.orientation = v);
        /// How typing in this control suggests or completes values (ARIA `aria-autocomplete`), on
        /// an editable `combobox`, `textbox`, or `searchbox`. Leave unset for ARIA's implicit
        /// `none` default.
        ///
        /// ```
        /// # use rune::{AutoComplete, HasPopup, TextEdit, TextStyle, text_input};
        /// # let edit = TextEdit::default();
        /// let field = text_input(&edit, TextStyle::new(14.0, 400.0))
        ///     .single_line()
        ///     .key("fruit")
        ///     .role("combobox")
        ///     .label("Fruit")
        ///     .has_popup(HasPopup::Listbox)
        ///     .auto_complete(AutoComplete::List);
        /// ```
        [el(e)] auto_complete(mode: AutoComplete) => e.set_a11y_opt(Some(mode), Some(PresetId::auto_complete(mode)), |m| m.auto_complete, |m, v| m.auto_complete = v);
        /// Marks this element as the current item within a set (ARIA `aria-current`), such as the
        /// active page in a navigation landmark, the active step in a wizard, or today's cell in a
        /// calendar. Leave unset when the element is not current.
        ///
        /// ```
        /// # use rune::{Current, col, el, text};
        /// let nav = col()
        ///     .role("navigation")
        ///     .label("Sections")
        ///     .child(el().key("home").href("/").current(Current::Page).child(text("Home")))
        ///     .child(el().key("settings").href("/settings").child(text("Settings")));
        /// ```
        [el(e)] current(current: Current) => e.set_a11y_opt(Some(current), Some(PresetId::current(current)), |m| m.current, |m, v| m.current = v);
        /// The element whose contents or presence this element controls (ARIA `aria-controls`),
        /// such as a tab naming its panel or a popup trigger naming its menu or listbox. `key`
        /// resolves nearest-scope-first (own subtree, then enclosing ancestors) with fallback to
        /// root-attached overlays and keyed paths; an empty key names none and costs nothing.
        ///
        /// ```
        /// # use rune::{HasPopup, el, text};
        /// let trigger = el()
        ///     .key("trigger")
        ///     .role("button")
        ///     .has_popup(HasPopup::Listbox)
        ///     .controls("fruit-list")
        ///     .child(text("Fruit"));
        /// ```
        [a11y_more_str(controls)] controls(key: impl Into<String>);
        /// An element logically owned by this element even when not a tree descendant (ARIA
        /// `aria-owns`), such as a listbox or combobox whose popup options sit in a root-attached
        /// overlay. `key` resolves nearest-scope-first with fallback to root-attached overlays and
        /// keyed paths; an empty key names none and costs nothing.
        ///
        /// ```
        /// # use rune::{col, el};
        /// let combo = col().key("combo").role("combobox").owns("combo-popup").child(el());
        /// ```
        [a11y_more_str(owns)] owns(key: impl Into<String>);
        /// Leave this element and everything inside it out of the accessibility tree: decoration,
        /// or a duplicate of what another element already says. It still draws and takes input.
        [a11y(hidden)] a11y_hidden() => true;
        /// Keep the text in this element and everything inside it out of a web page's selection
        /// (CSS `user-select: none`). A page ([`App::web_document`](crate::App::web_document)) lets
        /// people select and copy its text as any web page does, except text inside something that
        /// takes the pointer: a press, drag or gesture handler, a button, link or field. Use this
        /// for other text that shouldn't select, such as a wordmark drawn as text.
        /// [`El::selectable`] text inside still selects. Outside a web page it changes nothing.
        [a11y(unselectable)] unselectable() => true;
        /// How changes to this element's text are announced (ARIA `aria-live`), for status text
        /// that updates while the user does something else.
        [a11y(live)] live_region(live: LiveRegion) => Some(live);
        /// This element's place in its set, 1-based, and the set's size (ARIA `aria-posinset` and
        /// `aria-setsize`): a row of a list that builds only some of its rows says where it is.
        /// Item rows of `virtual_rows` and `virtualize` lists get it without this; non-item rows
        /// such as headings do not. On `virtual_rows` lists with non-item rows or unknown totals,
        /// prefer [`El::virtual_row_set_pos`] on the container so `memo` rows stay cached on prepend.
        [el(e)] position_in_set(position: usize, size: usize) => if e.cold.a11y.set() != Some((position, size)) {
            e.cold_mut().a11y.set_position_in_set(position, size);
        };
        /// Marks a `"list"` element as an ordered list starting at `start` (HTML `<ol start="…">`).
        ///
        /// On web, the accessibility mirror and static HTML export emit `<ol>` (with `start` when
        /// `start != 1`) instead of `<ul>`. Natively, `"listitem"` children receive
        /// `rune_a11y::ListStyle::Numeric` and `"list-marker"` children expose their number.
        ///
        /// ```
        /// # use rune::{col, row, text};
        /// let _ = col()
        ///     .role("list")
        ///     .list_start(3)
        ///     .child(row().role("listitem").child(text("Third")));
        /// ```
        [a11y_more(list_start)] list_start(start: u64) => Some(start);
        /// Test selector identifier for automated tests: emitted on web accessibility mirror nodes,
        /// `--html` exports, and active focused text-input proxies under
        /// [`App::test_id_attribute`](crate::App::test_id_attribute) (default `"data-testid"`), and
        /// reported on [`ElementInfo::test_id`](crate::ElementInfo::test_id) and `--tree` JSON
        /// (`"testId"`).
        ///
        /// Duplicates are allowed (for repeated list rows or menu items). Unmirrored containers
        /// carrying a test id emit a plain `<div>` with no ARIA role in the web mirror, and text
        /// elements with a test id do not merge into neighbouring text runs. Passing an empty string
        /// clears any previous test id without allocating.
        [a11y_more_str(test_id)] test_id(id: impl Into<String>);
        /// [`El::label`] from a string that lives for the program (a translated message, a
        /// literal): kept as it is, with nothing copied, so a view that runs every frame pays
        /// nothing for its names.
        [cold(label)] label_static(label: &'static str) => Some(Cow::Borrowed(label));
        /// An outline row's depth for accessibility, 1 at the top (ARIA `aria-level`), as a
        /// `treeitem` carries it. The element tree reports it as `level`.
        [a11y(level)] level(level: u32) => Some(level);
        /// Whether a disclosure (a tree row with children, a collapsible header) is open, for
        /// accessibility (ARIA `aria-expanded`). Leave it unset on an element that can't open.
        /// The element tree reports it as `expanded`.
        [a11y(expanded)] expanded(open: bool) => Some(open);
    }

    /// Make this element a link to `url`, as an HTML `<a href>` is: its role is `"link"`, a
    /// press opens absolute URLs with [`Tx::open_url`](crate::Tx::open_url) and relative URLs
    /// (`/docs`, `#install`) with [`Tx::open_url_same_tab`](crate::Tx::open_url_same_tab) (so
    /// [`App::same_tab_router`](crate::App::same_tab_router) can route them on web; natively
    /// relative URLs don't open). On web the semantic mirror puts a real `<a href>` over it, so
    /// middle-click, ⌘-click, "Copy Link", the keyboard and crawlers treat it as one. A static
    /// page export (`--html`) writes it as one too. Its label is its text unless [`El::label`]
    /// sets one.
    pub fn href(mut self, url: impl Into<String>) -> Self {
        crate::el::used::mark_selection();
        let url = url.into();
        self.cold_mut().a11y.more().href = Some(url.clone());
        self.set_role_name("link");
        self.handlers.on_press = Some(std::rc::Rc::new(move |_, tx: &mut crate::Tx| {
            if crate::open_url::has_scheme(&url) {
                tx.open_url(&url).ok();
            } else {
                tx.open_url_same_tab(&url).ok();
            }
        }));
        self
    }

    /// The URL [`El::href`] set.
    pub fn link_url(&self) -> Option<&str> {
        self.cold.a11y.more.as_ref()?.href.as_deref()
    }

    fn set_role_description(&mut self, text: Cow<'static, str>) {
        if text.trim().is_empty() {
            if let Some(more) = self.cold.a11y.more.as_ref()
                && more.role_description.is_some()
            {
                self.cold_mut().a11y.more().role_description = None;
            }
        } else {
            self.cold_mut().a11y.more().role_description = Some(text);
        }
    }

    /// A human-readable description of the element's role (ARIA `aria-roledescription`), such as
    /// `"card"` on an `"article"` or `"divider"` on a `"button"`. The element keeps its real role
    /// so navigation and actions still work while assistive technology names it in the app's
    /// words. Ignored on elements with no accessible role (a plain container without
    /// [`El::role`], or `"none"`/`"presentation"`) and when empty or whitespace-only.
    ///
    /// ```
    /// # use rune::{el, text};
    /// let row = el()
    ///     .key("row-1")
    ///     .role("article")
    ///     .role_description("card")
    ///     .label("Row one")
    ///     .child(text("Row one"));
    /// ```
    pub fn role_description(mut self, text: impl Into<String>) -> Self {
        self.set_role_description(Cow::Owned(text.into()));
        self
    }

    /// [`El::role_description`] from a string that lives for the program (a translated message,
    /// a literal): kept as it is, with nothing copied, so a view that runs every frame pays
    /// nothing for it.
    pub fn role_description_static(mut self, text: &'static str) -> Self {
        self.set_role_description(Cow::Borrowed(text));
        self
    }

    /// The element whose content is active while this one keeps keyboard focus (ARIA
    /// `aria-activedescendant`): the highlighted row of a tree, table or suggestion list whose
    /// container or search field holds focus. `key` names it as `Cx::layout` does; an empty
    /// one names none, and costs nothing.
    pub fn active_descendant(mut self, key: impl Into<String>) -> Self {
        let key = key.into();
        if !key.is_empty() {
            self.cold_mut().a11y.more().active = Some(key);
        }
        self
    }

    /// A control whose value can be read but not changed now (ARIA `aria-readonly`): a
    /// checklist shown in a finished document, or a read-only [`text_input`](crate::text_input).
    ///
    /// On a bound [`text_input`](crate::text_input) (with [`El::on_edit`]), `read_only(true)`
    /// matches HTML's `<input readonly>` / `<textarea readonly>`: the field stays focusable with
    /// a visible caret, pointer and keyboard navigation, `Shift` selection, `Cmd/Ctrl+A`,
    /// `Cmd/Ctrl+C`, and assistive `Focus`/`Click`/`SetTextSelection`, while refusing typing,
    /// `Backspace`/`Delete`, `Enter`, `Cut`, `Paste`, `Undo`/`Redo`, rich formatting chords,
    /// IME composition, spellcheck suggestions, and assistive `SetValue`/`ReplaceSelectedText`.
    ///
    /// ```no_run
    /// # use rune::{TextEdit, TextStyle, text_input};
    /// # struct App { preview: TextEdit }
    /// # let s = App { preview: TextEdit::new("Read-only text") };
    /// let _ = text_input(&s.preview, TextStyle::new(14.0, 400.0))
    ///     .read_only(true)
    ///     .on_edit(|s: &mut App| &mut s.preview);
    /// ```
    pub fn read_only(mut self, read_only: bool) -> Self {
        let a11y_diff = self
            .cold
            .a11y
            .more
            .as_deref()
            .is_some_and(A11yMore::read_only)
            != read_only;
        let input_diff = self
            .cold
            .input
            .as_deref()
            .is_some_and(|i| i.read_only != read_only);
        if a11y_diff || input_diff {
            let cold = self.cold_mut();
            if a11y_diff {
                cold.a11y.set_preset_or_mutate(read_only.then_some(PresetId::ReadOnly), |m| m.set_read_only(read_only));
            }
            if input_diff && let Some(input) = cold.input.as_deref_mut() {
                input.read_only = read_only;
            }
        }
        self
    }

    /// A slider's or progress bar's number, between `min` and `max` (ARIA `aria-valuenow`,
    /// `aria-valuemin` and `aria-valuemax`). A non-finite `value` (such as `f64::NAN`) omits the
    /// numeric value while keeping `min`, `max`, `step`, and [`El::a11y_value`] for mixed or
    /// indeterminate ranges. Assistive technology sets it through [`El::on_set_value`] and
    /// increments or decrements it through [`El::on_step`].
    pub fn range_value(mut self, value: f64, min: f64, max: f64) -> Self {
        let step = self
            .cold
            .a11y
            .more
            .as_ref()
            .and_then(|m| m.range)
            .and_then(|r| r.step);
        self.cold_mut().a11y.more().range = Some(Range {
            value,
            min,
            max,
            step,
        });
        self
    }

    /// Bind a [`range_value`](Self::range_value)'s number to a live value, so a progress bar or
    /// meter tells assistive technology where it is without a view commit. The bounds stay those
    /// of `range_value` (0 to 1 without one). A smoothed binding reports the value it moves to,
    /// not each step of its spring; a [`Tween`](crate::Tween) reports each frame's sample.
    ///
    /// ```no_run
    /// # use rune::{Live, el};
    /// let done = Live::new(0.0_f32);
    /// let bar = el().role("progressbar").range_value(0.0, 0.0, 1.0).live_range_value(&done);
    /// done.set(0.4);
    /// ```
    pub fn live_range_value(mut self, value: impl Into<crate::live::Binding<f32>>) -> Self {
        let more = self.cold_mut().a11y.more();
        more.range.get_or_insert(Range {
            value: 0.0,
            min: 0.0,
            max: 1.0,
            step: None,
        });
        self.bind_live(crate::live::Bound::new(
            value,
            crate::live::Property::RangeValue,
        ));
        self
    }

    /// The amount one step of [`El::on_step`] moves a [`range_value`](Self::range_value).
    /// [`El::on_set_value`] takes absolute numeric values with or without a step.
    pub fn range_step(mut self, step: f64) -> Self {
        let more = self.cold_mut().a11y.more();
        let range = more.range.get_or_insert(Range {
            value: 0.0,
            min: 0.0,
            max: 0.0,
            step: None,
        });
        range.step = Some(step);
        self
    }

    /// A control that can't be used now: assistive technology reads it as dimmed. It also
    /// stops it taking focus; leave its press handler off as well. Use [`El::aria_disabled`]
    /// when the element should announce unavailable state while keeping its focusability intact.
    pub fn disabled(mut self, disabled: bool) -> Self {
        let a11y_diff = self.cold.a11y.disabled != disabled;
        let focus = &*self.cold.focus;
        let focus_diff =
            focus.disabled != disabled || (disabled && (focus.enabled || !focus.opt_out));
        if a11y_diff || focus_diff {
            let cold = self.cold_mut();
            if a11y_diff {
                cold.a11y.disabled = disabled;
            }
            if focus_diff {
                let f = &mut *cold.focus;
                f.disabled = disabled;
                if disabled {
                    f.enabled = false;
                    f.opt_out = true;
                }
            }
        }
        self
    }
}
