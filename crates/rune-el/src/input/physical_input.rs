//! Physical input is queued with its logical fallback, so a preceding click can claim it.
use rune_core::wipe::wipe;

use crate::{Mods, PhysicalKeyCode};

/// A pending platform menu or window fallback action that Rune will run if no handler consumes
/// the current key press.
///
/// Returned by [`Tx::key_fallback`](crate::Tx::key_fallback) inside
/// [`El::on_physical_input`](crate::El::on_physical_input) and key handlers
/// (`App::on_key_capture`, `El::on_key_preview`, `El::on_key`, `El::on_input_key`, `App::on_key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyFallback {
    /// Standard window close (macOS `Window › Close` / `⌘W` under
    /// [`App::standard_menus`](crate::App::standard_menus), including clicks on the menu item
    /// and System Settings shortcut remaps; Windows `Alt+F4` when the close button is enabled).
    /// Only fires on the initial press, not repeats.
    Close,
    /// Standard window minimize (`Window › Minimize`, macOS `⌘M` under
    /// [`App::standard_menus`](crate::App::standard_menus)), including clicks on the menu item
    /// and System Settings shortcut remaps. Only fires on the initial press, not repeats.
    Minimize,
    /// An app menu item marked [`MenuItem::keys_first`](crate::MenuItem::keys_first) (macOS and
    /// Windows). Fires on repeats too when the host repeats the menu item.
    Menu,
    /// The platform window system menu (`Alt+Space` on Windows and Linux when supported). Only
    /// fires on the initial press, not repeats.
    WindowMenu,
}

/// A hardware key, a modifier change, or the window losing focus.
#[derive(Clone, Debug)]
pub enum PhysicalInput {
    Key {
        key: PhysicalKeyCode,
        mods: Mods,
        pressed: bool,
        repeat: bool,
        /// The text the platform produced for this key under the current layout and
        /// modifiers (`å` for ⌥A on a US Mac layout, `A` for ⇧A, the composition on the key
        /// after a dead key). `None` when the key produces no text, such as a dead key that
        /// has not composed yet, an arrow, or a release. A key queued with a logical
        /// `Key::Text` and no `text` gets that text. Zeroized on drop, like `Key::Text`.
        text: Option<String>,
        /// The modifiers the platform spent producing `text`: Alt when the text differs from
        /// the unmodified key, Shift when it does and Ctrl is not held, and Ctrl with Alt for a
        /// Windows AltGr. `logo` is never consumed, nor anything for control text (Enter's `"\r"`,
        /// Tab's `"\t"`). Empty when the host can't tell.
        consumed_mods: Mods,
    },
    Modifiers(Mods),
    FocusLost,
}

impl Drop for PhysicalInput {
    fn drop(&mut self) {
        if let Self::Key { text: Some(text), .. } = self { wipe(text); }
    }
}

#[doc(hidden)] pub type Handler = std::rc::Rc<dyn Fn(crate::states::States<'_>, &PhysicalInput, &mut crate::Tx) -> bool>;
pub type FocusLostFn = std::rc::Rc<dyn Fn(crate::states::States<'_>, &mut crate::Tx)>;

impl crate::El {
    /// Receives physical keys before logical editing, app shortcuts and focus navigation.
    /// Return true to consume the event. FocusLost also arrives on window deactivation.
    ///
    /// Returning `true` also intercepts keys Rune is handing over for a pending window or menu
    /// fallback action (macOS `App::standard_menus` Close/Minimize including menu clicks and
    /// System Settings remaps, Windows `Alt+F4` Close, `MenuItem::keys_first` shortcuts, and
    /// `Alt+Space` window menu).
    /// Check [`Tx::key_fallback`](crate::Tx::key_fallback) and return `false` to let those
    /// actions fall through while still consuming ordinary keys.
    pub fn on_physical_input<S: 'static>(mut self,
        f: impl Fn(&mut S, &PhysicalInput, &mut crate::Tx) -> bool + 'static) -> Self {
        self.cold_mut().focus.physical = Some(std::rc::Rc::new(move |state, event, tx| {
            state.cast::<S>().is_some_and(|s| f(s, event, tx))
        }));
        self
    }
    /// Called when this element has focus and loses it: the window deactivating (another app,
    /// a hidden window) or focus moving off it inside the window. Use
    /// [`El::on_focus_change`](Self::on_focus_change) for in-window focus gain and loss that
    /// stays silent on window deactivation and return. It only observes: the element's
    /// `on_physical_input` and held modifier keys still hear `FocusLost` as if it weren't there,
    /// and the view builds again with what `f` changed.
    ///
    /// ```
    /// use rune::{El, el};
    ///
    /// struct App { left: u32 }
    /// let _field: El = el().focusable(true).on_focus_lost(|s: &mut App, _| s.left += 1);
    /// ```
    pub fn on_focus_lost<S: 'static>(mut self, f: impl Fn(&mut S, &mut crate::Tx) + 'static) -> Self {
        self.cold_mut().focus.focus_lost = Some(std::rc::Rc::new(move |state, tx| {
            if let Some(s) = state.cast::<S>() { f(s, tx); }
        }));
        self
    }
}
