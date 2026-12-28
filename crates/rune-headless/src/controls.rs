//! Headless single controls ([`Button`], [`Toggle`], [`Switch`], [`Checkbox`]) that attach
//! WAI-ARIA roles, states, keyboard activation, and disabled-safe handlers to caller-supplied
//! [`El`] visuals without prescribing any visual chrome.

use rune::{El, HasPopup, IntoPressHandler, Key, KeyHandler, Mods, Tx, TxHandler};

use crate::{Acts, format_shortcut, nonblank};

pub(crate) fn swallow_aria_disabled_activate(e: El, return_activates: bool) -> El {
    e.chain_on_key_handler(KeyHandler::from_erased(move |_, ev, tx| {
        if ev.mods == Mods::default()
            && (matches!(&ev.key, Key::Text(t) if t == " ")
                || (return_activates && ev.key == Key::Enter))
        {
            tx.live_only();
            true
        } else {
            false
        }
    }))
}

struct ControlCore {
    content: El,
    label: Option<String>,
    description: Option<String>,
    disabled: bool,
    aria_disabled: bool,
    return_activates: bool,
    acts: Acts,
}

impl ControlCore {
    fn new(content: El, return_activates: bool) -> Self {
        Self {
            content,
            label: None,
            description: None,
            disabled: false,
            aria_disabled: false,
            return_activates,
            acts: Acts::default(),
        }
    }

    fn finish(
        mut e: El,
        label: Option<String>,
        description: Option<String>,
        acts: Acts,
        interactive: bool,
    ) -> El {
        if let Some(label) = label {
            e = e.label(label);
        }
        if let Some(desc) = description {
            e = e.description(desc);
        }
        acts.apply(e, interactive)
    }

    fn build_toggle(self, role: &'static str, checked: bool, mixed: bool) -> El {
        let interactive = !self.disabled && !self.aria_disabled;
        let mut e = self.content.role(role);
        if self.disabled {
            e = e.focusable(false).disabled(true);
        } else if self.aria_disabled {
            e = swallow_aria_disabled_activate(
                e.focusable(true).aria_disabled(true),
                self.return_activates,
            );
        } else {
            e = e.focusable(true).disabled(false);
        }
        e = if mixed {
            e.checked_mixed()
        } else {
            e.checked(checked)
        };
        if interactive && self.return_activates {
            e = e.press_on_return();
        }
        Self::finish(e, self.label, self.description, self.acts, interactive)
    }
}

macro_rules! impl_control_setters {
    ($ty:ty, $noun:literal $(, $press_on_return:ident)?) => {
        impl $ty {
            /// Accessible name (`aria-label`).
            pub fn label(mut self, label: impl Into<String>) -> Self {
                self.core.label = nonblank(label);
                self
            }

            /// Accessible description (`aria-description`).
            pub fn description(mut self, desc: impl Into<String>) -> Self {
                self.core.description = Some(desc.into());
                self
            }

            #[doc = concat!("Disables the ", $noun, " and drops activation handlers.")]
            pub fn disabled(mut self, disabled: bool) -> Self {
                self.core.disabled = disabled;
                self
            }

            #[doc = concat!(
                "Marks the ",
                $noun,
                " `aria-disabled` while keeping it focusable (WAI-ARIA focusable disabled pattern) and dropping activation handlers. Hard `disabled(true)` takes precedence."
            )]
            pub fn aria_disabled(mut self, disabled: bool) -> Self {
                self.core.aria_disabled = disabled;
                self
            }

            $(
                #[doc = concat!("Whether `Enter` activates this ", $noun, " while focused in addition to `Space` (default `true`).")]
                pub fn $press_on_return(mut self, enabled: bool) -> Self {
                    self.core.return_activates = enabled;
                    self
                }
            )?

            /// Replaces any queued activation handlers with those collected in `acts`.
            pub fn with_acts(mut self, acts: Acts) -> Self {
                self.core.acts = acts;
                self
            }
        }
    };
}

macro_rules! impl_toggle_handlers {
    ($ty:ty, $keys:literal) => {
        impl $ty {
            #[doc = concat!("Called on ", $keys, " when enabled.")]
            pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
                self.core.acts.press(f);
                self
            }

            /// [`Self::on_toggle`] with [`Tx`].
            pub fn on_toggle_tx<S: 'static>(
                mut self,
                f: impl Fn(&mut S, &mut Tx) + 'static,
            ) -> Self {
                self.core.acts.press_tx(f);
                self
            }

            /// State-independent toggle handler.
            pub fn on_toggle_tx_any(mut self, f: impl Fn(&mut Tx) + 'static) -> Self {
                self.core.acts.press_tx_any(f);
                self
            }

            /// Installs a pre-erased [`TxHandler`] for toggle events (dropped when disabled).
            pub fn on_toggle_handler(mut self, handler: TxHandler) -> Self {
                self.core.acts.press_handler(handler);
                self
            }
        }
    };
}

/// Headless button wrapping an arbitrary visual [`El`] with `role="button"`, focusability,
/// keyboard activation (`Space` and optional `Enter`), ARIA states (`aria-expanded`,
/// `aria-pressed`, `aria-controls`, `aria-haspopup`), and disabled-safe press handling.
pub struct Button {
    core: ControlCore,
    shortcut: Option<String>,
    expanded: Option<bool>,
    pressed: Option<bool>,
    controls: Option<String>,
    has_popup: Option<HasPopup>,
    aria_disabled_pressable: bool,
    focusable: bool,
    preserve_focus_on_press: Option<bool>,
}

impl_control_setters!(Button, "button", press_on_return);

impl Button {
    /// Wraps `content` with headless button behaviour and ARIA semantics.
    pub fn new(content: El) -> Self {
        Self {
            core: ControlCore::new(content, true),
            shortcut: None,
            expanded: None,
            pressed: None,
            controls: None,
            has_popup: None,
            aria_disabled_pressable: false,
            focusable: true,
            preserve_focus_on_press: None,
        }
    }

    /// Shortcut hint exposed to assistive technology (accepts display text or accelerator syntax).
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = nonblank(shortcut);
        self
    }

    /// Disclosure / popup open state (`aria-expanded`).
    pub fn expanded(mut self, open: bool) -> Self {
        self.expanded = Some(open);
        self
    }

    /// Toggle button pressed state (`aria-pressed`).
    pub fn pressed(mut self, pressed: bool) -> Self {
        self.pressed = Some(pressed);
        self
    }

    /// Key of the element controlled by this button (`aria-controls`).
    pub fn controls(mut self, key: impl Into<String>) -> Self {
        self.controls = nonblank(key);
        self
    }

    /// Kind of popup triggered by this button (`aria-haspopup`).
    pub fn has_popup(mut self, kind: HasPopup) -> Self {
        self.has_popup = Some(kind);
        self
    }

    /// Opts an [`Self::aria_disabled`] button into delivering [`Self::on_press`] events while
    /// preserving `aria-disabled="true"` semantics. Has no effect when hard-disabled via
    /// [`Self::disabled`].
    pub fn aria_disabled_pressable(mut self, pressable: bool) -> Self {
        self.aria_disabled_pressable = pressable;
        self
    }

    /// Whether the button can receive keyboard and pointer focus when not hard-disabled
    /// (default `true`). Hard [`Self::disabled`] always forces `focusable(false)`.
    pub fn focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Whether pressing this button leaves the currently focused element focused instead of
    /// moving or clearing focus (default `false`, forwarding to [`El::preserve_focus_on_press`]).
    ///
    /// When omitted, any `preserve_focus_on_press` setting already placed on `content` is kept.
    pub fn preserve_focus_on_press(mut self, preserve: bool) -> Self {
        self.preserve_focus_on_press = Some(preserve);
        self
    }

    /// Press handler (invoked on click, `Space`, and `Enter` when enabled; dropped when disabled
    /// or `aria_disabled`).
    ///
    /// Accepts any [`IntoPressHandler`]: a state-only closure (`|s: &mut S| ...`), a state and
    /// transaction closure (`|s: &mut S, tx: &mut Tx| ...`), a function item/pointer, or a
    /// pre-erased [`TxHandler`] (forwarded with zero extra `Rc` allocation). For
    /// state-independent callbacks, pass [`TxHandler::any`].
    pub fn on_press<M>(mut self, handler: impl IntoPressHandler<M>) -> Self {
        self.core.acts.press_handler(handler.into_tx_handler());
        self
    }

    /// Returns the caller's [`El`] decorated with headless button behaviour and ARIA attributes.
    pub fn build(self) -> El {
        let core = self.core;
        let interactive = !core.disabled && (!core.aria_disabled || self.aria_disabled_pressable);
        let mut e = core.content.role("button");
        if let Some(sc) = self
            .shortcut
            .as_deref()
            .map(format_shortcut)
            .filter(|s| !s.is_empty())
        {
            e = e.shortcut_hint(sc);
        }
        if let Some(open) = self.expanded {
            e = e.expanded(open);
        }
        if let Some(pressed) = self.pressed {
            e = e.checked(pressed);
        }
        if let Some(controls) = self.controls {
            e = e.controls(controls);
        }
        if let Some(popup) = self.has_popup {
            e = e.has_popup(popup);
        }
        if let Some(preserve) = self.preserve_focus_on_press {
            e = e.preserve_focus_on_press(preserve);
        }
        if core.disabled {
            e = e.focusable(false).disabled(true);
        } else if core.aria_disabled {
            e = e.focusable(self.focusable).aria_disabled(true);
            if self.aria_disabled_pressable {
                e = e.aria_disabled_pressable(true);
                if core.return_activates {
                    e = e.press_on_return();
                }
            }
        } else {
            e = e.focusable(self.focusable).disabled(false);
            if core.return_activates {
                e = e.press_on_return();
            }
        }
        ControlCore::finish(e, core.label, core.description, core.acts, interactive)
    }
}

macro_rules! define_toggle_control {
    (
        $(#[$meta:meta])*
        $name:ident,
        role: $role:literal,
        noun: $noun:literal,
        param: $param:ident,
        build_doc: $build_doc:literal
    ) => {
        $(#[$meta])*
        pub struct $name {
            checked: bool,
            core: ControlCore,
        }

        impl $name {
            #[doc = concat!("Creates a headless ", $noun, " in state `", stringify!($param), "` around `content`.")]
            pub fn new($param: bool, content: El) -> Self {
                Self { checked: $param, core: ControlCore::new(content, true) }
            }

            #[doc = $build_doc]
            pub fn build(self) -> El {
                self.core.build_toggle($role, self.checked, false)
            }
        }

        impl_control_setters!($name, $noun, press_on_return);
        impl_toggle_handlers!($name, "click, `Space`, or `Enter`");
    };
}

define_toggle_control! {
    /// Headless toggle button (`role="button"`, `aria-pressed`) wrapping a caller-supplied visual [`El`].
    Toggle,
    role: "button",
    noun: "toggle button",
    param: pressed,
    build_doc: "Returns `content` decorated as an accessible toggle button."
}

define_toggle_control! {
    /// Headless switch (`role="switch"`, `aria-checked`) wrapping a caller-supplied visual [`El`].
    Switch,
    role: "switch",
    noun: "switch",
    param: checked,
    build_doc: "Returns `content` decorated with `role=\"switch\"` and `aria-checked`."
}

/// Headless checkbox (`role="checkbox"`, `aria-checked="true"|"false"|"mixed"`) wrapping a
/// caller-supplied visual [`El`].
pub struct Checkbox {
    checked: bool,
    indeterminate: bool,
    core: ControlCore,
}

impl Checkbox {
    /// Creates a headless checkbox in state `checked` around `content`.
    pub fn new(checked: bool, content: El) -> Self {
        Self {
            checked,
            indeterminate: false,
            core: ControlCore::new(content, false),
        }
    }

    /// Sets the mixed / indeterminate state (`aria-checked="mixed"`, taking precedence over
    /// `checked`).
    pub fn indeterminate(mut self, indeterminate: bool) -> Self {
        self.indeterminate = indeterminate;
        self
    }

    /// Whether `Enter` activates this checkbox while focused in addition to `Space` (default
    /// `false`, matching the WAI-ARIA APG checkbox pattern).
    pub fn press_on_return(mut self, enabled: bool) -> Self {
        self.core.return_activates = enabled;
        self
    }

    /// Returns `content` decorated with `role="checkbox"` and its checked/mixed state.
    pub fn build(self) -> El {
        self.core
            .build_toggle("checkbox", self.checked, self.indeterminate)
    }
}

impl_control_setters!(Checkbox, "checkbox");
impl_toggle_handlers!(Checkbox, "click or `Space` (and `Enter` when `press_on_return(true)`)");

#[cfg(test)]
#[path = "controls_tests.rs"]
mod tests;
