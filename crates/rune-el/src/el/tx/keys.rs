//! `Tx`'s reads about the key a key handler is seeing: repeat, physical key, unmodified
//! character, modifiers and the focused element.

use crate::Tx;

/// What user or system action caused a text field's
/// [`El::on_input_change`](crate::El::on_input_change) callback to run.
///
/// Read via [`Tx::input_cause`] inside `on_input_change`; returns `None` in every other handler
/// (including [`El::on_input_selection`](crate::El::on_input_selection),
/// [`El::on_input_key`](crate::El::on_input_key), [`El::on_key`](crate::El::on_key), and
/// [`El::on_press`](crate::El::on_press)).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InputCause {
    /// Ordinary character or text typing from keyboard input (including tab indentation in a
    /// code block or list).
    Typed,
    /// Inserting a newline or line break (`Enter`, `Shift+Enter`, or a newline editing command).
    LineBreak,
    /// Deleting text (`Backspace`, `Delete`, word/line/paragraph delete, or `Ctrl+D`/`H`/`K`).
    Delete,
    /// Cutting the selection to the clipboard (`Cmd/Ctrl+X`, context menu Cut, or host `cut:`).
    Cut,
    /// Pasting from the clipboard (`Cmd/Ctrl+V`, context menu Paste, host `paste:`, or kill-ring
    /// yank).
    Paste,
    /// Dropping dragged text into a field, or removing the moved source range after a drag move.
    Drop,
    /// Committing an IME composition (`Ime::Commit` or finalizing an active preedit).
    ImeCommit,
    /// Undoing an edit (`Cmd/Ctrl+Z` or host `undo:`).
    Undo,
    /// Redoing an edit (`Cmd/Ctrl+Shift+Z`, `Ctrl+Y`, or host `redo:`).
    Redo,
    /// Programmatic or system replacement (spellcheck suggestion, accessibility `SetValue` or
    /// `ReplaceSelectedText`, or browser autofill / password-manager fill).
    Replace,
    /// Any other edit source (such as browser DOM mirror edits or platform transpose).
    Other,
}

impl Tx {
    /// Whether the key a key handler is seeing is the OS auto-repeat of a held key: true for
    /// each repeat, false for the first press and outside key handlers. One-shot actions
    /// (start recording on Enter, say) can return early on a repeat; arrows and Tab usually
    /// want every repeat.
    pub fn key_repeat(&self) -> bool { self.key_repeat }

    /// Whether the [`Key::Modifier`](crate::Key::Modifier) release a key handler is seeing was
    /// inferred by Rune from a modifier-state change (`PhysicalInput::Modifiers`) or focus loss
    /// (`PhysicalInput::FocusLost`) rather than from a physical key-up. True for those
    /// synthesized releases (for example when Alt+Tab leaves the window without a key-up);
    /// false for physical presses and releases, direct [`Runtime::key`](crate::Runtime::key)
    /// events, non-modifier keys, and outside key handlers.
    ///
    /// Hold handlers still see the release so held state never sticks on focus loss; tap
    /// handlers (such as a lone Alt tap opening a menu) can ignore releases where this is true.
    pub fn key_inferred(&self) -> bool { self.key_inferred }

    /// Whether the key press being handled has a pending platform menu or window fallback action
    /// that Rune will run if no handler consumes the key:
    ///
    /// - [`KeyFallback::Close`](crate::KeyFallback::Close) /
    ///   [`KeyFallback::Minimize`](crate::KeyFallback::Minimize): macOS standard
    ///   `Window › Close` (`⌘W`) and `Window › Minimize` (`⌘M`) under
    ///   [`App::standard_menus`](crate::App::standard_menus), including clicks on those menu items
    ///   and System Settings shortcut remaps, and Windows `Alt+F4` (`Close`) when the window's
    ///   close button is enabled. Only set on the initial press (`!repeat`), matching when the
    ///   window action actually fires.
    /// - [`KeyFallback::Menu`](crate::KeyFallback::Menu): an app menu item marked
    ///   [`MenuItem::keys_first`](crate::MenuItem::keys_first) (macOS and Windows). Set on repeats
    ///   too when the host repeats the menu item (macOS).
    /// - [`KeyFallback::WindowMenu`](crate::KeyFallback::WindowMenu): the platform window system
    ///   menu (`Alt+Space` on Windows and Linux when supported). Only set on the initial press
    ///   (`!repeat`).
    ///
    /// Returns `None` for ordinary keys, key releases, repeats of non-repeating window actions
    /// (`Close`, `Minimize`, `WindowMenu`), `PhysicalInput::Modifiers`,
    /// `PhysicalInput::FocusLost`, and outside key handlers.
    ///
    /// Elements that forward raw hardware keys in
    /// [`El::on_physical_input`](crate::El::on_physical_input) (VM consoles, terminals, remote
    /// desktops) can return `false` when `tx.key_fallback().is_some()` so host window and menu
    /// actions still work:
    ///
    /// ```
    /// use rune::{El, PhysicalInput, el};
    ///
    /// struct App { sent: Vec<(rune::PhysicalKeyCode, bool)> }
    /// let _console: El = el().focusable(true).on_physical_input(|s: &mut App, ev, tx| {
    ///     if tx.key_fallback().is_some() { return false; }
    ///     if let PhysicalInput::Key { key, pressed, .. } = ev {
    ///         s.sent.push((*key, *pressed));
    ///         return true;
    ///     }
    ///     false
    /// });
    /// ```
    pub fn key_fallback(&self) -> Option<crate::KeyFallback> { self.key_fallback }

    /// In a focused [`El::on_physical_input`](crate::El::on_physical_input) or
    /// [`El::on_key`](crate::El::on_key) handler that returns `false`, release this key straight
    /// to the menu bar (in-window [`El::on_menu_shortcut`](crate::El::on_menu_shortcut) /
    /// [`El::on_menu_shortcut_fallback`](crate::El::on_menu_shortcut_fallback) or a pending native
    /// [`KeyFallback::Menu`](crate::KeyFallback::Menu) accelerator), skipping outer `El::on_key`
    /// and `App::on_key` handlers.
    pub fn defer_to_menu(&mut self) {
        self.cold_mut().defer_to_menu = true;
    }

    /// In an [`El::on_key`](crate::El::on_key) handler, the layout direction of the focused
    /// element the key arrived at ([`El::dir`](crate::El::dir), inherited), so a handler maps
    /// Left and Right to start and end as Rune's own focus navigation does: in `Rtl`, Right moves
    /// back. `Ltr` outside element key handlers.
    pub fn key_direction(&self) -> crate::Direction {
        if self.key_rtl { crate::Direction::Rtl } else { crate::Direction::Ltr }
    }

    /// In a key handler, in [`El::on_press`](crate::El::on_press) or
    /// [`El::on_link`](crate::El::on_link) when a key activates a control or link, or in
    /// [`El::on_submit`](crate::El::on_submit) when Return submits a text field, returns the
    /// physical key behind the logical key: where the key sits, whatever the keyboard layout and
    /// Shift make it type. `KeyEvent` carries the character, which moves between layouts once
    /// Shift is held (`⌘⇧7` arrives as `Key::Command('&')` on a US layout and `Key::Command('/')`
    /// on a German one), so a shifted shortcut matches this instead:
    /// `tx.physical_key() == Some(PhysicalKeyCode::Digit7)`. This also distinguishes keys that
    /// share a logical key on activation, such as `PhysicalKeyCode::Enter` and
    /// `PhysicalKeyCode::NumpadEnter`. Returns `None` when no physical code was supplied
    /// (`Runtime::key`, `Runtime::key_up`, or a script's `"key"` without a `"code"`), in
    /// non-keyboard activations (pointer, touch, or accessibility presses), and in ordinary edit
    /// or passive callbacks such as [`El::on_input_change`](crate::El::on_input_change),
    /// [`El::on_input_selection`](crate::El::on_input_selection),
    /// [`El::on_pressing_change`](crate::El::on_pressing_change), and
    /// [`El::on_focus_group_move`](crate::El::on_focus_group_move). Headless hosts and embedders
    /// can supply both with [`Runtime::key_with`](crate::Runtime::key_with) or
    /// [`Runtime::physical_key_input`](crate::Runtime::physical_key_input).
    pub fn physical_key(&self) -> Option<crate::PhysicalKeyCode> { self.physical_key }

    /// In a key handler, the character the key types under the current keyboard layout with
    /// no modifiers held: `'a'` for ⌥A (which arrives as `Key::Text("å")` on a US Mac layout)
    /// and ⇧A, and `'a'` for AZERTY's A key, which sits where QWERTY's Q does. A binding by
    /// letter, as macOS's `DefaultKeyBinding.dict` binds ⌥-letters, matches this rather than
    /// [`Tx::physical_key`], which names where the key sits (`KeyQ` there). On iOS with a hardware
    /// keyboard, derived from `UIKey.charactersIgnoringModifiers` (falling back to the US layout
    /// character when empty). On the web, derived from `KeyboardEvent.key` when unmodified (or
    /// lowercased for shifted letters, so non-ASCII chords like Ctrl+Ö report `Some('ö')`) and
    /// `None` for shifted punctuation, Alt/Option combinations and dead keys. `None` for the iOS
    /// software keyboard, on Android, for a key that types no
    /// single character (arrows, Return), for a key with no physical origin (`Runtime::key`, a
    /// script's `"key"` without a `"code"`) and outside key handlers.
    pub fn key_base(&self) -> Option<char> { self.key_base }

    /// The modifier keys held as this handler runs, so a click can tell Shift-click (extend a
    /// list's selection) and Cmd-click (toggle a row) from a plain one. A key handler reads
    /// the key's own [`KeyEvent::mods`](crate::KeyEvent) instead; a drag handler that needs the
    /// modifiers held when the press began reads [`Drag::press_mods`](crate::Drag::press_mods).
    pub fn mods(&self) -> crate::Mods { self.mods }

    /// Extended lock and modifier state as this handler runs: Caps Lock, Num Lock, Scroll Lock,
    /// AltGr (`ISO_Level3_Shift` / W3C `"AltGraph"`), Hyper (Linux XKB `Hyper` / DOM `"Hyper"`),
    /// and Linux XKB `Meta` when mapped separately from `Alt` and `Super`. Kept separate from
    /// [`Tx::mods`] and [`KeyEvent::mods`](crate::KeyEvent) so active lock keys never affect
    /// chord matching and `Mods` remains literal-constructible.
    pub fn key_modifier_state(&self) -> crate::KeyModifierState { self.key_modifier_state }

    /// The [`KeyPlatform`](crate::KeyPlatform) active on the runtime that created this
    /// transaction (set via [`Runtime::set_key_platform`](crate::Runtime::set_key_platform),
    /// defaulting to [`KeyPlatform::current()`](crate::KeyPlatform::current)).
    #[inline]
    pub fn key_platform(&self) -> crate::KeyPlatform {
        self.key_platform.unwrap_or_else(crate::KeyPlatform::current)
    }

    /// When the input this handler runs for arrived, to measure input-to-photon latency
    /// against [`FrameEncoded`](crate::FrameEncoded): on macOS the timestamp of the `NSEvent`
    /// AppKit dispatched it in, on Linux/BSD the Wayland/X11 stamp when on `CLOCK_MONOTONIC`, else receipt time. Input that piles
    /// up between frames keeps each event's own time; `--window-script` stamps each replayed user
    /// input step with its scheduled wall-clock instant (`first_frame + t`) so burst gaps stay
    /// accurate even across slow frames. `None` in handlers no input caused (timers, polls,
    /// updates, layout callbacks) and for input fed to a `Runtime` directly (`Runtime::key` and
    /// kin, headless scripts). For deterministic per-event timestamps in seconds across both live
    /// and headless runs (including coalesced moves in one frame), read
    /// [`Drag::time`](crate::Drag::time) or `WheelEvent::time`.
    pub fn input_time(&self) -> Option<crate::time::Instant> { self.input_time }

    /// In `poll`: whether the user's input (a key, a press, the pointer, the wheel, text) is
    /// waiting for—or was handled during—this frame. Work that can wait a frame (a background
    /// start, a cache warm-up) waits, so the input's frame (including any same-frame follow-up
    /// `poll` after handlers) comes without it. False everywhere else.
    pub fn input_waiting(&self) -> bool { self.input_waiting }

    /// Inside [`El::on_input_change`](crate::El::on_input_change), what user or system action
    /// caused the field's text to change (typing, line break, delete, cut, paste, drop, IME
    /// commit, undo/redo, or programmatic/system replacement).
    ///
    /// Returns `None` outside `on_input_change`—including inside
    /// [`El::on_input_selection`](crate::El::on_input_selection),
    /// [`El::on_input_key`](crate::El::on_input_key), [`El::on_key`](crate::El::on_key), and
    /// [`El::on_press`](crate::El::on_press).
    pub fn input_cause(&self) -> Option<InputCause> { self.input_cause }

    /// Runs `f` with [`Tx::input_cause`] set to `Some(cause)`, restoring the previous value on
    /// normal return or unwind.
    #[doc(hidden)] pub fn with_input_cause<R>(&mut self, cause: InputCause, f: impl FnOnce(&mut Self) -> R) -> R {
        struct Guard<'a> {
            tx: &'a mut Tx,
            prev: Option<InputCause>,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.tx.input_cause = self.prev;
            }
        }
        let prev = self.input_cause.replace(cause);
        let guard = Guard { tx: self, prev };
        f(guard.tx)
    }

    /// Runs `f` with [`Tx::physical_key`] set to `key`, restoring the previous value on normal
    /// return or unwind.
    #[doc(hidden)] pub fn with_physical_key<R>(&mut self, key: Option<crate::PhysicalKeyCode>, f: impl FnOnce(&mut Self) -> R) -> R {
        struct Guard<'a> {
            tx: &'a mut Tx,
            prev: Option<crate::PhysicalKeyCode>,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.tx.physical_key = self.prev;
            }
        }
        let prev = std::mem::replace(&mut self.physical_key, key);
        let guard = Guard { tx: self, prev };
        f(guard.tx)
    }

    /// The key of the element that had focus when the event arrived, `None` when nothing had:
    /// in a key handler, when the key arrived; in a press handler, after the press moved focus (a
    /// menu opened there remembers it to hand focus back). Timers, polls and updates read the focus
    /// as they run. An unkeyed element reads as `#n`, its
    /// index among its siblings, and a focused [`Link`](crate::Link) as its id. A window's `on_key` hears
    /// a key either before anything else (nothing focused) or after the focused control passed
    /// it on, so `tx.focused().is_none()` picks out the first case: plain arrows can drive the
    /// window (a settings pane) only while no control has focus, as in System Settings. The
    /// whole order is under "Key routing" in the rune README.
    pub fn focused(&self) -> Option<&str> {
        self.focused.as_deref()
    }

    /// The full `/`-separated tree path of the element that had focus when the event arrived
    /// (matching [`ElementInfo::path`](crate::ElementInfo::path) and the path resolved by
    /// [`Tx::focus_within`]), or `None` when nothing had focus.
    ///
    /// Follows the same lifecycle timing as [`Tx::focused`] and [`Tx::focus_within`]: in a key
    /// handler, when the key arrived; in a press handler, after the press moved focus; inside
    /// [`El::on_focus_change`](crate::El::on_focus_change) and
    /// [`El::on_focus_within_change`](crate::El::on_focus_within_change), after the transition;
    /// and in timers, polls, and updates, the focus as they run.
    ///
    /// Unkeyed segments use `#n` (sibling index), and keys containing `/` or colliding with `#n`
    /// or `#!` use Rune's canonical path encoding (for example `#!row%2F0`). When focus sits on
    /// an inline [`Link`](crate::Link) inside a text element, this returns the host text element's
    /// path while [`Tx::focused`] returns the link's id (and [`Tx::focus_within`] matches both).
    ///
    /// Use this when composite widgets share the same leaf key (such as `"input"` inside both
    /// `"editor"` and `"toolbar"`) and a global handler needs to distinguish them without
    /// maintaining parallel [`Tx::focus_within`] branches.
    pub fn focused_path(&self) -> Option<&str> {
        self.focused_path.as_deref()
    }

    /// Whether a text field that takes typing has focus (not a read-only or disabled one), at the
    /// same point in the event lifecycle as [`Tx::focused`]: in a key handler (including
    /// [`App::on_key_capture`](crate::App::on_key_capture), window `on_key`, lone modifiers under
    /// [`App::modifier_keys`](crate::App::modifier_keys), and key releases), when the key arrived;
    /// in a press handler, after the press moved focus; in
    /// [`App::on_modifiers`](crate::App::on_modifiers), pointer, drag, wheel, focus-change,
    /// `poll`, and `update` handlers, the focus as they run.
    ///
    /// Use this in window-wide keymaps, modifier observers, and canvas pointer handlers so typing
    /// keys, lone modifier taps, and modifier-held gestures leave a focused text field alone.
    pub fn text_focused(&self) -> bool {
        self.text_focused
    }

    /// Whether focus is on an element matching `key` or anywhere inside it (CSS `:focus-within`),
    /// as this event arrived (or after the transition inside [`El::on_focus_change`](crate::El::on_focus_change)
    /// and [`El::on_focus_within_change`](crate::El::on_focus_within_change)).
    ///
    /// `key` takes the same key or `/`-separated key path that [`Cx::layout`](crate::Cx::layout)
    /// resolves (skipping unkeyed `#n` ancestors): `"popover"` matches any focused control inside
    /// `"popover"` including unkeyed descendants, while `"popover/close"` distinguishes a `"close"`
    /// button inside `"popover"` from one inside `"page"`. Returns `false` when nothing has focus
    /// or `key` is empty.
    ///
    /// ```
    /// use rune::Tx;
    ///
    /// fn close_if_outside(tx: &Tx) -> bool {
    ///     !tx.focus_within("popover")
    /// }
    /// assert!(close_if_outside(&Tx::default()));
    /// ```
    pub fn focus_within(&self, key: &str) -> bool {
        if key.is_empty() { return false; }
        let Some(path) = self.focused_path.as_deref() else { return false };
        if let Some(link) = self.focused_link.as_deref()
            && crate::flight::selects_under(key, path, link)
        {
            return true;
        }
        super::hover::path_matches_within(path, key)
    }

    /// Whether the currently executing element key handler (`El::on_key`, `El::on_key_preview`,
    /// or `El::key_layer`) is attached directly to the focused non-input element itself (not
    /// bubbled from a descendant, not focused on an inline link, and not a window-level handler).
    #[doc(hidden)]
    pub fn key_on_focused(&self) -> bool {
        self.key_on_focused
    }

    /// Synchronous visual-line position `(line, total)` (0-based `line < total`, `total >= 1`) of
    /// the focused text field's caret when that field matches `key` (a key or `/`-separated key
    /// path, as [`Runtime::text_line`](crate::Runtime::text_line) resolves it).
    ///
    /// Uses the field's live shaped layout, current caret byte offset (or active IME preedit
    /// caret), and [`Affinity`](crate::text::Affinity) so callers inside
    /// [`El::on_input_key`](crate::El::on_input_key) can distinguish soft-wrap boundaries
    /// (`Affinity::Upstream` at the end of line `n` vs `Affinity::Downstream` at the start of line
    /// `n + 1`) before the editor consumes `Up` or `Down`. An empty or single-line field returns
    /// `Some((0, 1))`; after an explicit `\n`, both affinities report the new line. Also readable
    /// in capture, preview, layer, and window key handlers while the field holds focus.
    ///
    /// Returns `None` when `key` is empty, does not match the focused text field, the field is
    /// unmounted (including scrolled out of a virtual list), exiting, secure, not yet laid out, or
    /// outside key dispatch. See [`Tx::input_at_visual_edge`] for history navigation, and
    /// [`Runtime::input_visual_line`](crate::Runtime::input_visual_line) to query any mounted
    /// field outside a handler.
    pub fn input_visual_line(&self, key: &str) -> Option<(usize, usize)> {
        let snap = current_input_visual()?;
        snap.matches(key).then(|| snap.visual_line())
    }

    /// Whether the focused text field matching `key` currently has its caret on the first visual
    /// line (`top == true`) or the last visual line (`top == false`), respecting soft wrapping,
    /// explicit line breaks, and [`Affinity`](crate::text::Affinity).
    ///
    /// Equivalent to checking `line == 0` / `line + 1 >= total` on [`Tx::input_visual_line`],
    /// without scanning every paragraph of a multi-paragraph document. Returns `Some(true)` for
    /// both edges on an empty or single-line field, and `None` whenever [`Tx::input_visual_line`]
    /// returns `None`.
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text_input};
    /// # struct S { edit: TextEdit, history_up: usize }
    /// # fn view(s: &S, _: &mut Cx<S>) -> El {
    /// col().size(200.0, 120.0).child(
    ///     text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("prompt").w_full()
    ///         .on_edit(|s: &mut S| &mut s.edit)
    ///         .on_input_key(|s: &mut S, ev, tx| {
    ///             if ev.key == Key::Up && tx.input_at_visual_edge("prompt", true) == Some(true) {
    ///                 s.history_up += 1;
    ///                 return true;
    ///             }
    ///             false
    ///         }),
    /// )
    /// # }
    /// # let mut edit = TextEdit::new("first\nsecond");
    /// # edit.focused = true;
    /// # edit.set_caret(0);
    /// # let mut rt = Runtime::new(S { edit, history_up: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    /// # rt.frame(0.0);
    /// # rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    /// # rt.frame(0.0);
    /// # assert_eq!(rt.state.history_up, 1);
    /// ```
    pub fn input_at_visual_edge(&self, key: &str, top: bool) -> Option<bool> {
        let snap = current_input_visual()?;
        snap.matches(key).then(|| snap.at_visual_edge(top))
    }

    /// Caret line `[x, y, w, h]` in window points of the currently focused mounted non-secure
    /// text field when it matches `key` (bare key, full path, or keyed path suffix), read
    /// synchronously during key dispatch.
    ///
    /// Matches [`Cx::caret`](crate::Cx::caret) (accounting for scroll, single-line horizontal
    /// scroll, IME preedit, and [`El::text_geometry`](crate::El::text_geometry)), and stays
    /// available at the active focus byte even while a non-empty selection is active (such as
    /// `Shift+Up` / `Shift+Down`). Returns `None` when `key` is empty, does not match the
    /// focused field, is secure, is not yet laid out, or is read outside key dispatch. Pair with
    /// [`Tx::text_offset_on_edge_line`](crate::Tx::text_offset_on_edge_line) to preserve the
    /// caret column across sibling text fields in one commit.
    pub fn input_caret(&self, key: &str) -> Option<[f32; 4]> {
        let snap = current_input_visual()?;
        snap.matches(key).then_some(snap.caret_rect).flatten()
    }

    /// Scopes the focused text field's visual snapshot for the duration of a synchronous key
    /// dispatch without boxing [`TxCold`](super::TxCold), restoring the prior snapshot on drop
    /// (including across unwinds).
    #[doc(hidden)] pub fn scope_input_visual(
        snapshot: Option<std::rc::Rc<InputVisualSnapshot>>,
    ) -> InputVisualGuard {
        let prev = ACTIVE_INPUT_VISUAL
            .try_with(|slot| slot.replace(snapshot))
            .ok()
            .flatten();
        InputVisualGuard(prev)
    }

    #[doc(hidden)] pub fn replace_input_visual(
        &mut self,
        snapshot: Option<std::rc::Rc<InputVisualSnapshot>>,
    ) -> Option<std::rc::Rc<InputVisualSnapshot>> {
        ACTIVE_INPUT_VISUAL
            .try_with(|slot| slot.replace(snapshot))
            .ok()
            .flatten()
    }
}

rune_core::tls::thread_local! {
    /// Active key-dispatch [`InputVisualSnapshot`], kept in TLS rather than `TxCold` so every
    /// key/IME dispatch avoids boxing a multi-kilobyte `TxCold` and `size_of::<Tx>()` stays fixed.
    static ACTIVE_INPUT_VISUAL: std::cell::RefCell<Option<std::rc::Rc<InputVisualSnapshot>>> =
        const { std::cell::RefCell::new(None) };
}

fn current_input_visual() -> Option<std::rc::Rc<InputVisualSnapshot>> {
    ACTIVE_INPUT_VISUAL
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten()
}

/// RAII guard restoring the previous key-dispatch [`InputVisualSnapshot`] on drop.
#[doc(hidden)] pub struct InputVisualGuard(Option<std::rc::Rc<InputVisualSnapshot>>);

impl Drop for InputVisualGuard {
    fn drop(&mut self) {
        let prev = self.0.take();
        ACTIVE_INPUT_VISUAL.try_with(|slot| slot.replace(prev)).ok();
    }
}

/// Snapshot of the focused mounted text field's layout and live caret during key dispatch,
/// backing [`Tx::input_visual_line`] and [`Tx::input_at_visual_edge`] with zero eager paragraph
/// scanning when unused.
#[derive(Clone)]
#[doc(hidden)] pub struct InputVisualSnapshot {
    pub path: String,
    #[doc(hidden)] pub key: Option<String>,
    pub source: InputVisualSource,
    #[doc(hidden)] pub caret: usize,
    pub affinity: crate::text::Affinity,
    #[doc(hidden)] pub caret_rect: Option<[f32; 4]>,
}

#[derive(Clone)]
#[doc(hidden)] pub enum InputVisualSource {
    Layout(std::rc::Rc<dyn crate::text::VisualLineLayout>),
    Computed(usize, usize),
}

impl std::fmt::Debug for InputVisualSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputVisualSnapshot")
            .field("path", &self.path)
            .field("key", &self.key)
            .field("caret", &self.caret)
            .field("affinity", &self.affinity)
            .field("caret_rect", &self.caret_rect)
            .finish_non_exhaustive()
    }
}

impl InputVisualSnapshot {
    fn matches(&self, selector: &str) -> bool {
        if selector.is_empty() {
            return false;
        }
        self.path == selector
            || crate::flight::selects(selector, &self.path, self.key.as_deref())
            || (selector.contains('/')
                && (self.path.strip_suffix(selector).is_some_and(|head| head.ends_with('/'))
                    || crate::runtime::element_path::keyed_suffix_matches(&self.path, selector)))
    }

    #[doc(hidden)] pub fn visual_line(&self) -> (usize, usize) {
        match &self.source {
            InputVisualSource::Layout(laid) => laid.visual_line(self.caret, self.affinity),
            InputVisualSource::Computed(line, total) => (*line, *total),
        }
    }

    #[doc(hidden)] pub fn at_visual_edge(&self, top: bool) -> bool {
        match &self.source {
            InputVisualSource::Layout(laid) => laid.at_visual_edge(self.caret, self.affinity, top),
            InputVisualSource::Computed(line, total) => {
                if top { *line == 0 } else { *line + 1 >= *total }
            }
        }
    }
}
