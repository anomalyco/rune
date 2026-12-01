//! Accessible shortcut hints, composite container actions and custom actions (`El::shortcut_hint`, `El::on_a11y_action`, `El::a11y_action`).

use super::*;

impl El {
    /// The keyboard shortcut that does what this control does, as the platform writes it
    /// (`"Ctrl+S"`, `"⌘S"`), for assistive technology to read.
    pub fn shortcut_hint(mut self, keys: impl Into<String>) -> Self {
        self.cold_mut().a11y.more().shortcut = Some(keys.into());
        self
    }
    /// Handle assistive-technology actions ([`accesskit::Action`]) sent to descendants that do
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
    /// # use rune::{accesskit::Action, col, el, text};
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
        f: impl Fn(&mut S, &str, accesskit::Action, &mut crate::el::Tx) -> bool + 'static,
    ) -> Self {
        self.handlers.on_a11y_action = Some(std::rc::Rc::new(move |s, key, action, tx| {
            f(crate::states::downcast::<S>(s), key, action, tx)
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
    pub fn a11y_action<S: 'static>(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        f: impl Fn(&mut S, &mut crate::el::Tx) + 'static,
    ) -> Self {
        let id = id.into();
        let label = label.into();
        if id.is_empty() || label.trim().is_empty() {
            return self;
        }
        let handler: crate::el::PressFn = std::rc::Rc::new(move |s, tx| {
            f(crate::states::downcast::<S>(s), tx)
        });
        let actions = self.handlers.custom_a11y_actions.get_or_insert_with(Default::default);
        if let Some(existing) = actions.iter_mut().find(|a| a.id == id) {
            existing.label = label;
            existing.handler = handler;
        } else {
            actions.push(crate::el::CustomA11yAction { id, label, handler });
        }
        self
    }
}
