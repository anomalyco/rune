//! Accessible shortcut hints, composite container actions and custom actions (`El::shortcut_hint`, `El::on_a11y_action`, `El::a11y_action`).

use crate::a11y;

use super::*;

impl El {
    /// The keyboard shortcut that does what this control does, as the platform writes it
    /// (`"Ctrl+S"`, `"⌘S"`), for assistive technology to read.
    pub fn shortcut_hint(mut self, keys: impl Into<String>) -> Self {
        self.cold_mut().a11y.more().shortcut = Some(keys.into());
        self
    }
    /// Handle assistive-technology actions ([`a11y::Action`]) sent to descendants that do
    /// not handle them directly.
    ///
    /// Use this on a composite container (`"listbox"`, `"tree"`, `"grid"`, `"table"`, `"menu"`,
    /// `"tablist"`) that owns pointer and keyboard input instead of placing [`El::on_press`] on
    /// every row. While this container is enabled and reachable, actionable descendant items with
    /// composite-item roles (`"option"`, `"treeitem"`, `"row"`, `"cell"`, `"gridcell"`, `"tab"`,
    /// `"menuitem"`, `"menuitemcheckbox"`, `"menuitemradio"`) advertise `Action::Click` in the
    /// accessibility tree and web mirror; decorative and non-item descendants do not.
    ///
    /// When an unhandled element action arrives on an enabled descendant, Rune walks live,
    /// enabled ancestors innermost-first and calls `f` with the target element's key (or its path
    /// when unkeyed) and the requested action. Return `true` to consume the action, or `false` to
    /// let an enclosing `on_a11y_action` handle it.
    ///
    /// ```
    /// # use rune::{a11y::Action, col, el, text};
    /// # struct State { selected: String }
    /// col().key("list").role("listbox").label("Files")
    ///     .on_a11y_action(|s: &mut State, key, action, _| {
    ///         if action == Action::Click {
    ///             s.selected = key.to_owned();
    ///             return true;
    ///         }
    ///         false
    ///     })
    ///     .child(el().key("o1").role("option").label("README.md").child(text("README.md")));
    /// ```
    pub fn on_a11y_action<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &str, a11y::Action, &mut crate::el::Tx) -> bool + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_a11y_action = Some(std::rc::Rc::new(move |s, key, action, tx| {
            f(crate::states::downcast::<S>(s), key, action, tx)
        }));
        self
    }

    /// Handle delegated assistive-technology text actions ([`a11y::A11yTextAction`]) on this
    /// unbound [`text_input`](crate::text_input) without transferring keyboard/IME focus or
    /// mutating Rune's local `TextEdit`.
    ///
    /// Pair with [`El::a11y_text_actions`] to opt into `Action::SetTextSelection`,
    /// `Action::ReplaceSelectedText`, and/or `Action::SetValue` individually. Composes
    /// independently with [`El::a11y_actions`] and enclosing [`El::on_a11y_action`] handlers.
    /// Return `true` when the request was accepted (triggering a normal view commit so updated
    /// text or selection publishes on the next frame), or `false` to decline it without local
    /// changes. Stale, out-of-bounds, or non-UTF-8-boundary selection offsets and requests on
    /// disabled, inert, or modal-occluded elements are dropped before invoking `f`.
    ///
    /// ```
    /// # use rune::{A11yTextAction, TextEdit, TextStyle, a11y::Action, text_input};
    /// # struct State;
    /// # let edit = TextEdit::default();
    /// let _doc = text_input(&edit, TextStyle::new(14.0, 400.0))
    ///     .key("doc")
    ///     .a11y_text_actions(&[Action::SetTextSelection, Action::ReplaceSelectedText])
    ///     .on_a11y_text_action(|_s: &mut State, action, _tx| match action {
    ///         A11yTextAction::SetTextSelection { .. }
    ///         | A11yTextAction::ReplaceSelectedText { .. } => true,
    ///         A11yTextAction::SetValue { .. } => false,
    ///     });
    /// ```
    pub fn on_a11y_text_action<S: 'static>(
        mut self,
        f: impl Fn(&mut S, a11y::A11yTextAction, &mut crate::el::Tx) -> bool + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation();
        self.handlers.on_a11y_text_action = Some(std::rc::Rc::new(move |s, action, tx| {
            f(crate::states::downcast::<S>(s), action, tx)
        }));
        self
    }

    /// Add a named custom accessibility action on this element (VoiceOver's Actions rotor on
    /// macOS, AT-SPI's `Action` interface on Linux, and visually hidden action buttons in the
    /// web accessibility mirror).
    ///
    /// Use this on composite rows or cards whose secondary actions (such as "Open", "Pin", or
    /// "More") appear only on hover or focus, so screen reader users can discover and trigger
    /// them directly from the element without mounting extra Tab stops on every row.
    ///
    /// Repeatable: call once per action. Calling again with the same `id` updates that action's
    /// label and handler in place. An empty `id` or blank `label` is ignored. Custom actions are
    /// advertised only while the element is enabled, non-inert, and not occluded by a modal; they
    /// do not alter the element's role, focusability, or pointer hit testing.
    ///
    /// ```
    /// # use rune::{el, text};
    /// # struct State { opened: bool, more: bool }
    /// let _row = el()
    ///     .key("row-1")
    ///     .role("article")
    ///     .label("Row one")
    ///     .focusable(true)
    ///     .a11y_action("open", "Open", |s: &mut State, _| s.opened = true)
    ///     .a11y_action("more", "More", |s: &mut State, _| s.more = true)
    ///     .child(text("Row one"));
    /// ```
    #[inline]
    pub fn a11y_action<S: 'static>(
        self,
        id: impl Into<String>,
        label: impl Into<String>,
        f: impl Fn(&mut S, &mut crate::el::Tx) + 'static,
    ) -> Self {
        self.a11y_action_handler_inner(id.into(), label.into(), crate::el::TxHandler::new(f))
    }

    /// Handle iOS VoiceOver's Magic Tap gesture (two-finger double tap,
    /// `accessibilityPerformMagicTap`) when VoiceOver focus is on this element or any of its
    /// descendants.
    ///
    /// Use this on a screen or media-player container for its primary toggle action (such as
    /// playing or pausing playback, or starting and stopping a recording). When VoiceOver
    /// delivers a Magic Tap, Rune walks live, enabled, modal-allowed ancestors starting from the
    /// focused element innermost-first and calls `f`. Return `true` to consume the gesture and
    /// stop outer ancestors, [`App::on_magic_tap`](crate::App::on_magic_tap), and iOS's system
    /// default from running; return `false` to decline and continue bubbling.
    ///
    /// No-op on Android, desktop, and web (where hosts never send Magic Tap); headless tests may
    /// trigger it via [`Runtime::perform_magic_tap`](crate::Runtime::perform_magic_tap).
    ///
    /// ```
    /// # use rune::{col, el, text};
    /// # struct Player { playing: bool }
    /// let _player = col().key("player")
    ///     .on_magic_tap(|s: &mut Player, _| {
    ///         s.playing = !s.playing;
    ///         true
    ///     })
    ///     .child(el().key("title").child(text("Now Playing")));
    /// ```
    pub fn on_magic_tap<S: 'static>(
        mut self,
        f: impl Fn(&mut S, &mut crate::el::Tx) -> bool + 'static,
    ) -> Self {
        rune_core::render_used::mark_layer_isolation(); self.handlers.on_magic_tap = Some(std::rc::Rc::new(move |s, tx| {
            f(crate::states::downcast::<S>(s), tx)
        }));
        self
    }
}
