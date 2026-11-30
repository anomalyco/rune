//! How the window's keys are routed: modifier and media keys, Tab's reach, and a window-wide
//! keymap's first look at every key.

use crate::el::Tx;

use super::App;

impl<S: 'static> App<S> {
    /// Send modifier keys pressed and released on their own (`Key::Modifier`, with the side)
    /// to `on_key` and the focused input's key handler, for hold-to-talk on Fn or Right Option,
    /// or a Shift tap. Off by default, since handlers written without it may act on any key.
    pub fn modifier_keys(mut self) -> Self {
        self.runtime.modifier_keys = true;
        self
    }

    /// Opt into hardware media transport keys ([`Key::Media`](crate::Key::Media): Play/Pause,
    /// Play, Pause, Next, Previous, Stop, Fast Forward, Rewind) in `on_key`, `El::on_key`,
    /// `El::on_key_preview`, `El::on_key_up`, and `Chord`.
    ///
    /// Off by default so apps that do not control media playback receive no new keys and, on
    /// macOS, never install the local `NSEventTypeSystemDefined` monitor that claims system
    /// media keys while the window is key. Text fields ignore media keys so they still reach
    /// `on_key` while typing.
    ///
    /// ```no_run
    /// use rune::{App, AppSpec, Key, MediaKey, el};
    ///
    /// let spec = AppSpec {
    ///     on_key: Some(|playing: &mut bool, ev, _| {
    ///         if ev.key == Key::Media(MediaKey::PlayPause) {
    ///             *playing = !*playing;
    ///             return true;
    ///         }
    ///         false
    ///     }),
    ///     ..AppSpec::new("Player", (480.0, 320.0), || false, |_, _| el())
    /// };
    /// App::new(spec).media_keys().run();
    /// ```
    pub fn media_keys(mut self) -> Self {
        self.runtime.media_keys = true;
        self
    }

    /// Tab and Shift-Tab visit every focusable control, buttons included, whatever the system's
    /// keyboard navigation setting. Off (the default), Tab follows macOS: with Keyboard
    /// navigation off it visits only text fields and lists.
    pub fn tab_visits_controls(mut self, on: bool) -> Self {
        self.runtime.tab_visits_controls = on;
        self
    }

    /// A window-wide keymap: hears every key going down before anything that has focus does (a
    /// field, a control's `El::on_key`, focus navigation, a modal's Escape), as a web page's
    /// capture-phase `keydown` on `window` or AppKit's key equivalents. Return true to take
    /// the key; a key it leaves goes on as it would without it (the "Key routing" order in the
    /// README). Keys mid-composition stay the input method's; repeats arrive as they do for
    /// `on_key` (`Tx::key_repeat`). [`Tx::text_focused`] says when a text
    /// field has focus, so its typing and editing keys stay its own, and [`Tx::focused`] and
    /// [`Tx::focus_within`] where focus is, for bindings that belong to one region.
    ///
    /// ```
    /// # use rune::{AppSpec, Key, KeyEvent, Tx, el};
    /// # struct App { palette: bool }
    /// # let spec = AppSpec::new("App", (640.0, 480.0), || App { palette: false }, |_, _| el());
    /// # let app = rune::App::new(spec);
    /// # let _ =
    /// app.on_key_capture(|s: &mut App, ev: &KeyEvent, _: &mut Tx| {
    ///     if ev.key == Key::Escape && s.palette {
    ///         s.palette = false;
    ///         return true;
    ///     }
    ///     false
    /// })
    /// # ;
    /// ```
    pub fn on_key_capture(mut self, f: fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool) -> Self {
        self.runtime.on_key_capture = Some(f);
        self
    }
}
