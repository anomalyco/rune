//! Key events as the shell hands them to handlers and the focused field.

#[doc(hidden)]
pub const PRIMARY: u8 = 1;
#[doc(hidden)]
pub const CTRL: u8 = 2;
#[doc(hidden)]
pub const ALT: u8 = 4;
#[doc(hidden)]
pub const SHIFT: u8 = 8;
#[doc(hidden)]
pub const SUPER: u8 = 16;
#[doc(hidden)]
pub const HYPER: u8 = 32;

/// The platform whose keyboard conventions a chord resolves and draws with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyPlatform {
    /// ⌘ is the primary modifier; Control is a separate key. Glyph labels: "⇧⌘T".
    Mac,
    /// Ctrl is the primary modifier. Word labels: "Ctrl+Shift+T", the logo key is "Win".
    Windows,
    /// Ctrl is the primary modifier. Word labels, the logo key is "Super". The web uses this
    /// in a browser that isn't on an Apple or Windows device.
    Linux,
}

impl KeyPlatform {
    /// The platform this build runs on.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub const fn current() -> Self {
        if cfg!(any(target_os = "macos", target_os = "ios")) { return Self::Mac; }
        if cfg!(target_os = "windows") { return Self::Windows; }
        Self::Linux
    }

    /// The platform the browser runs on: `Mac` on Apple devices, `Windows` on Windows, else
    /// `Linux`, reading `navigator.userAgentData.platform` before falling back to
    /// `navigator.platform`.
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn current() -> Self {
        static PLATFORM: std::sync::OnceLock<KeyPlatform> = std::sync::OnceLock::new();
        *PLATFORM.get_or_init(|| {
            let (uad, platform) = browser_platform_strings();
            Self::from_browser_platform(uad.as_deref(), platform.as_deref())
        })
    }

    /// Resolves a browser's `navigator.userAgentData.platform` (preferred) and
    /// `navigator.platform` (fallback) into a [`KeyPlatform`], following `rune-text`'s
    /// `browser_platform.js` / `coretext_match` convention.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    pub(crate) fn from_browser_platform(
        user_agent_data_platform: Option<&str>,
        navigator_platform: Option<&str>,
    ) -> Self {
        let raw = user_agent_data_platform
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("unknown"))
            .or_else(|| navigator_platform.map(str::trim).filter(|s| !s.is_empty()))
            .unwrap_or("");
        if ["mac", "iphone", "ipad", "ipod", "ios"]
            .iter()
            .any(|p| raw.get(..p.len()).is_some_and(|q| q.eq_ignore_ascii_case(p)))
        {
            Self::Mac
        } else if raw.get(..3).is_some_and(|w| w.eq_ignore_ascii_case("win")) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    #[doc(hidden)]
    pub fn mac(self) -> bool { matches!(self, Self::Mac) }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn browser_platform_strings() -> (Option<String>, Option<String>) {
    let Ok(navigator) = js_sys::Reflect::get(&js_sys::global(), &"navigator".into()) else {
        return (None, None);
    };
    if !navigator.is_object() {
        return (None, None);
    }
    let uad = js_sys::Reflect::get(&navigator, &"userAgentData".into())
        .ok()
        .filter(|v| v.is_object())
        .and_then(|v| js_sys::Reflect::get(&v, &"platform".into()).ok())
        .and_then(|p| p.as_string());
    let platform = js_sys::Reflect::get(&navigator, &"platform".into())
        .ok()
        .and_then(|p| p.as_string());
    (uad, platform)
}

/// The modifiers held with a key. `shift`, `alt`, `ctrl` and `logo` are keys; `cmd` is the
/// platform's primary shortcut modifier, reported alongside its key: ⌘ on macOS (with `logo`)
/// and Ctrl elsewhere (with `ctrl`), so Ctrl+W on Windows is `{ cmd, ctrl }`. A test of
/// `cmd && !ctrl` therefore never passes off macOS. Match shortcuts with a
/// `Chord` ("mod+w", "ctrl+tab") rather than by comparing flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    /// The primary shortcut modifier: ⌘ on macOS, Ctrl elsewhere (the web reports either).
    pub cmd: bool,
    pub alt: bool,
    /// The Control key, on every platform; off macOS `cmd` is set with it.
    pub ctrl: bool,
    /// The Super/Windows key (Command on macOS, where `cmd` also reports it).
    pub logo: bool,
}

impl Mods {
    /// No modifiers held.
    pub const NONE: Self = Self {
        shift: false,
        cmd: false,
        alt: false,
        ctrl: false,
        logo: false,
    };
    /// Shift modifier (`shift: true`).
    pub const SHIFT: Self = Self { shift: true, ..Self::NONE };
    /// Platform primary shortcut modifier (`cmd: true`: ⌘ on macOS, Ctrl elsewhere).
    pub const CMD: Self = Self { cmd: true, ..Self::NONE };
    /// Alt / Option modifier (`alt: true`).
    pub const ALT: Self = Self { alt: true, ..Self::NONE };
    /// Control modifier (`ctrl: true`).
    pub const CTRL: Self = Self { ctrl: true, ..Self::NONE };
    /// Super / Windows / Command logo modifier (`logo: true`).
    pub const LOGO: Self = Self { logo: true, ..Self::NONE };

    /// Combines two modifier sets (`self | other`), usable in `const` contexts.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self {
            shift: self.shift || other.shift,
            cmd: self.cmd || other.cmd,
            alt: self.alt || other.alt,
            ctrl: self.ctrl || other.ctrl,
            logo: self.logo || other.logo,
        }
    }

    /// Whether no modifier flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool {
        !(self.shift || self.cmd || self.alt || self.ctrl || self.logo)
    }

    /// Whether the platform's primary shortcut modifier is held: `cmd`.
    pub fn primary(self) -> bool { self.cmd }
}

impl std::ops::BitOr for Mods {
    type Output = Self;

    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for Mods {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        *self = self.union(rhs);
    }
}

/// Extended modifier and lock key state queried through `Tx::key_modifier_state`.
///
/// Kept separate from [`Mods`] so active lock keys (such as Caps Lock or Num Lock) never disturb
/// chord matching or `Mods` equality checks. All flags default to `false`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyModifierState {
    bits: u16,
}

impl KeyModifierState {
    const CAPS_LOCK: u16 = 1 << 0;
    const NUM_LOCK: u16 = 1 << 1;
    const SCROLL_LOCK: u16 = 1 << 2;
    const ALT_GRAPH: u16 = 1 << 3;
    const HYPER: u16 = 1 << 4;
    const XKB_META: u16 = 1 << 5;

    #[inline]
    const fn set_bit(self, mask: u16, active: bool) -> Self {
        Self { bits: if active { self.bits | mask } else { self.bits & !mask } }
    }

    /// Whether Caps Lock is currently active (toggled on).
    #[inline]
    pub const fn caps_lock(self) -> bool { self.bits & Self::CAPS_LOCK != 0 }

    /// Whether Num Lock is currently active (toggled on).
    #[inline]
    pub const fn num_lock(self) -> bool { self.bits & Self::NUM_LOCK != 0 }

    /// Whether Scroll Lock is currently active (toggled on).
    #[inline]
    pub const fn scroll_lock(self) -> bool { self.bits & Self::SCROLL_LOCK != 0 }

    /// Whether AltGr (`ISO_Level3_Shift` / W3C `"AltGraph"`) is currently active.
    #[inline]
    pub const fn alt_graph(self) -> bool { self.bits & Self::ALT_GRAPH != 0 }

    /// Whether the Hyper modifier is currently active (e.g., Linux XKB virtual `Hyper` on
    /// `Mod3` or `Mod4`, distinct from `Super` / [`Mods::logo`], or browser DOM `"Hyper"`).
    #[inline]
    pub const fn hyper(self) -> bool { self.bits & Self::HYPER != 0 }

    /// Whether Linux XKB's virtual `Meta` modifier is currently active on a modifier bit
    /// distinct from `Alt` and `Super` (e.g., `altwin:meta_win` mapping `Meta` to `Mod4`).
    /// Always `false` when XKB aliases `Meta` onto `Alt`'s `Mod1` bit or on non-XKB hosts.
    #[inline]
    pub const fn xkb_meta(self) -> bool { self.bits & Self::XKB_META != 0 }

    /// Returns a copy with [`Self::caps_lock`] set to `active`.
    #[inline]
    pub const fn with_caps_lock(self, active: bool) -> Self { self.set_bit(Self::CAPS_LOCK, active) }

    /// Returns a copy with [`Self::num_lock`] set to `active`.
    #[inline]
    pub const fn with_num_lock(self, active: bool) -> Self { self.set_bit(Self::NUM_LOCK, active) }

    /// Returns a copy with [`Self::scroll_lock`] set to `active`.
    #[inline]
    pub const fn with_scroll_lock(self, active: bool) -> Self { self.set_bit(Self::SCROLL_LOCK, active) }

    /// Returns a copy with [`Self::alt_graph`] set to `active`.
    #[inline]
    pub const fn with_alt_graph(self, active: bool) -> Self { self.set_bit(Self::ALT_GRAPH, active) }

    /// Returns a copy with [`Self::hyper`] set to `active`.
    #[inline]
    pub const fn with_hyper(self, active: bool) -> Self { self.set_bit(Self::HYPER, active) }

    /// Returns a copy with [`Self::xkb_meta`] set to `active`.
    #[inline]
    pub const fn with_xkb_meta(self, active: bool) -> Self { self.set_bit(Self::XKB_META, active) }

    /// Whether no extended modifier or lock flags are set.
    #[inline]
    pub const fn is_empty(self) -> bool { self.bits == 0 }
}

impl std::fmt::Debug for KeyModifierState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyModifierState")
            .field("caps_lock", &self.caps_lock())
            .field("num_lock", &self.num_lock())
            .field("scroll_lock", &self.scroll_lock())
            .field("alt_graph", &self.alt_graph())
            .field("hyper", &self.hyper())
            .field("xkb_meta", &self.xkb_meta())
            .finish()
    }
}

/// `bits` with the modifiers that are one key on `platform` merged: Ctrl into the primary
/// off macOS, the logo key into it on macOS.
#[doc(hidden)]
pub fn fold(bits: u8, platform: KeyPlatform) -> u8 {
    let same = if platform.mac() { SUPER } else { CTRL };
    if bits & same != 0 { bits & !same | PRIMARY } else { bits }
}

/// The keys `m` says are held, as chord bits for `platform`. `cmd` repeats the key this build
/// reports as primary: ⌘ (`logo`) on macOS and iOS, Ctrl elsewhere, Ctrl or ⌘ on the web. A `Mods`
/// with `cmd` and neither key (a script, a test) holds `platform`'s primary.
#[doc(hidden)]
pub fn held(m: Mods, platform: KeyPlatform) -> u8 {
    let bare = m.cmd && !m.ctrl && !m.logo;
    let (ctrl, logo) = if bare || cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
        (m.ctrl, m.logo)
    } else if cfg!(any(target_os = "macos", target_os = "ios")) {
        (m.ctrl, m.logo || m.cmd)
    } else {
        (m.ctrl || m.cmd, m.logo)
    };
    let (ctrl_bit, logo_bit) = if platform.mac() { (CTRL, PRIMARY) } else { (PRIMARY, SUPER) };
    [(bare, PRIMARY), (ctrl, ctrl_bit), (logo, logo_bit), (m.alt, ALT), (m.shift, SHIFT)]
        .into_iter().filter(|(on, _)| *on).fold(0, |bits, (_, bit)| bits | bit)
}

/// Whether `m` holds `platform`'s primary modifier and no other but Shift, or none at all (a
/// script's `Key::Command`): ⌘ alone on macOS, Ctrl alone elsewhere. For the edit commands a
/// text field takes (copy, paste, undo), which another modifier turns into an app's chord.
pub(crate) fn primary_alone_on(m: Mods, platform: KeyPlatform) -> bool {
    matches!(held(m, platform) & !SHIFT, 0 | PRIMARY)
}

/// [`primary_alone_on`] for [`KeyPlatform::current`].
#[cfg(test)]
pub(crate) fn primary_alone(m: Mods) -> bool {
    primary_alone_on(m, KeyPlatform::current())
}

/// A logical key. More keys may come, so a `match` needs a `_` arm.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Text(String),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    /// Page Up. Unclaimed, it scrolls the nearest scroll view up by most of a viewport.
    /// Text fields leave it alone, as AppKit's do: the view scrolls and the caret stays.
    PageUp,
    /// Page Down, as `PageUp` the other way.
    PageDown,
    /// Insert (Help on older Mac keyboards). Off macOS, `Shift+Insert` pastes into a focused text
    /// field or root `on_paste` handler and `Ctrl+Insert` copies from a focused text field or text
    /// selection; bare `Insert` and other chords are left for apps to bind.
    Insert,
    /// Print Screen (SysRq). Text fields ignore it; apps can bind it. Windows sends it only
    /// on release, so its press and release arrive together.
    PrintScreen,
    /// Caps Lock. Text fields ignore it; apps can bind it.
    CapsLock,
    /// Num Lock. Text fields ignore it; apps can bind it.
    NumLock,
    /// Scroll Lock. Text fields ignore it; apps can bind it.
    ScrollLock,
    /// Mode change / layout mode switch (`Mode_switch`, DOM `"ModeChange"`). Text fields ignore it;
    /// apps can bind it.
    ModeChange,
    /// Next keyboard layout group (`ISO_Next_Group`, DOM `"GroupNext"`). Text fields ignore it;
    /// apps can bind it.
    GroupNext,
    /// Pause (Break). Text fields ignore it; apps can bind it.
    Pause,
    Escape,
    Tab,
    /// Any character typed with Cmd (Ctrl off macOS), lowercased: a letter ("a", "c", "v"), a
    /// digit (⌘1) or punctuation (⌘,). Off macOS, a key that types a non-ASCII character
    /// arrives as the US key in its place, so Ctrl+V on a Russian layout is `Command('v')`
    /// (`Tx::key_base` still says "м"). `mods` still says whether Shift, Option or Ctrl were
    /// held too. Space is the exception: Cmd-Space arrives natively as `Text(" ")` with
    /// `mods.cmd` (scripts send `Command(' ')`). The other native `Text` with `mods.cmd` is a
    /// character typed with Left Ctrl + Left Alt on Windows, which is AltGr there ("@" on a
    /// German layout's Q): it inserts, and `Chord::matches_tx` still finds "ctrl+alt+q".
    /// [`KeyEvent::is_command`] matches either form.
    Command(char),
    /// A function key, F1 through F24. Text fields ignore it; apps can bind it.
    Function(u8),
    /// The Menu (Application) key. Unclaimed, it opens the focused element's context menu, as
    /// Shift+F10 does: see `El::on_secondary_press`.
    ContextMenu,
    /// A modifier key going down (`pressed`) or up on its own, sent only where the app opts in
    /// with `App::modifier_keys` (or `Runtime::set_modifier_keys`). `mods` holds the modifiers
    /// after the change, as AppKit's flagsChanged does: Shift's press has `shift` set and its
    /// release doesn't, unless the other Shift is still down. A held modifier never repeats.
    /// `Tx::key_inferred` is true when Rune inferred a release from a modifier-state change or
    /// focus loss rather than from a physical key-up. Text fields, selection, focus traversal
    /// and shortcuts ignore it.
    Modifier { modifier: Modifier, pressed: bool },
    /// A hardware media transport key (`PlayPause`, `Next`, `Previous`, ...), sent only where
    /// the app opts in with `App::media_keys` (or `WindowSpec::media_keys`,
    /// `OverlaySpec::media_keys`, `Runtime::set_media_keys`). Off by default so apps
    /// written without it receive no new keys and never intercept system media keys on macOS.
    /// Text fields ignore it; apps can bind it in `on_key`, `El::on_key`, `El::on_key_preview`,
    /// `El::on_key_up`, and `Chord`.
    Media(MediaKey),
    /// Dedicated browser/history Back key (`XF86Back`, `VK_BROWSER_BACK`, DOM `"BrowserBack"`).
    /// Text fields ignore it; apps can bind it in `on_key`, `El::on_key`, `El::on_key_preview`,
    /// `El::on_key_up`, and `Chord`.
    BrowserBack,
    /// Dedicated browser/history Forward key (`XF86Forward`, `VK_BROWSER_FORWARD`, DOM
    /// `"BrowserForward"`). Text fields ignore it; apps can bind it in `on_key`, `El::on_key`,
    /// `El::on_key_preview`, `El::on_key_up`, and `Chord`.
    BrowserForward,
    /// A dead key, by the accent character it starts (for example `'´'` for Option+E on a US
    /// layout). Text fields ignore it; `Chord::matches_tx` matches it by the character the key
    /// types without modifiers.
    Dead(char),
}

/// A hardware media transport key carried by [`Key::Media`].
///
/// Mirrors the W3C UI Events `KeyboardEvent.key` media values (`MediaPlayPause`, `MediaPlay`,
/// `MediaPause`, `MediaTrackNext`, `MediaTrackPrevious`, `MediaStop`, `MediaFastForward`,
/// `MediaRewind`), winit's `NamedKey::Media*` variants, Linux XKB `XF86Audio*` keysyms, and
/// macOS `NSEventTypeSystemDefined` `NX_KEYTYPE_*` events.
///
/// ```
/// use rune_core::{Key, KeyEvent, MediaKey};
///
/// let ev = KeyEvent::from(Key::Media(MediaKey::PlayPause));
/// assert_eq!(ev.key, Key::Media(MediaKey::PlayPause));
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKey {
    /// Combined Play/Pause toggle (the ⏯ key on Mac, Windows, and web keyboards).
    PlayPause,
    /// Dedicated Play key (for example Linux XKB `XF86AudioPlay` or media remotes).
    Play,
    /// Dedicated Pause key (for example Linux XKB `XF86AudioPause` or media remotes).
    Pause,
    /// Next track (⏭).
    Next,
    /// Previous track (⏮).
    Previous,
    /// Stop playback (⏹).
    Stop,
    /// Fast forward (⏩).
    FastForward,
    /// Rewind (⏪).
    Rewind,
}

/// A modifier key, by side. Alt is Option on macOS; Super is Command on macOS and the Windows
/// key elsewhere.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Modifier {
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    SuperLeft,
    SuperRight,
    /// Fn, or Globe on recent Mac keyboards. Other platforms rarely report it: their keyboards
    /// handle Fn in firmware.
    Fn,
    /// AltGr (`ISO_Level3_Shift` / W3C `"AltGraph"`), emitted when the layout maps a physical key
    /// (typically Right Alt) to third-level shift rather than plain Right Alt.
    AltGraph,
    /// Left Hyper (`Hyper_L` / W3C `"Hyper"`), distinct from `SuperLeft`.
    HyperLeft,
    /// Right Hyper (`Hyper_R`), distinct from `SuperRight`.
    HyperRight,
    /// Left XKB Meta (`Meta_L`), emitted when the layout maps a key directly to Meta rather than
    /// shifted Alt.
    MetaLeft,
    /// Right XKB Meta (`Meta_R`), emitted when the layout maps a key directly to Meta rather than
    /// shifted Alt.
    MetaRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeySide {
    Left,
    Right,
}

impl Modifier {
    /// Which side of the keyboard the key is on; `None` for `Fn` and `AltGraph`.
    pub fn side(self) -> Option<KeySide> {
        use Modifier::*;
        match self {
            ShiftLeft | ControlLeft | AltLeft | SuperLeft | HyperLeft | MetaLeft => Some(KeySide::Left),
            ShiftRight | ControlRight | AltRight | SuperRight | HyperRight | MetaRight => Some(KeySide::Right),
            Fn | AltGraph => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    pub mods: Mods,
}

impl KeyEvent {
    /// Whether this is Cmd (Ctrl off macOS) plus `c`, whatever else is held: `Key::Command(c)`,
    /// or for `' '` the `Key::Text(" ")` a native Cmd-Space sends. Letters match either case;
    /// check `mods.shift` for ⇧⌘ chords.
    pub fn is_command(&self, c: char) -> bool {
        let c = c.to_ascii_lowercase();
        match &self.key {
            Key::Command(k) => *k == c,
            Key::Text(t) => c == ' ' && t == " " && self.mods.cmd,
            _ => false,
        }
    }

    /// Text typed with Cmd (macOS), Ctrl, or (off macOS) Alt alone held, such as an unclaimed
    /// Shift-Cmd-Space or Alt+D. It never inserts, matching browsers, AppKit and GTK, but still
    /// reaches key handlers. Ctrl+Alt is AltGr on Windows and Linux, so text typed with both
    /// still inserts there; Option alone types on macOS.
    #[doc(hidden)]
    pub fn is_command_chord(&self) -> bool {
        self.is_command_chord_on(KeyPlatform::current())
    }

    #[doc(hidden)]
    pub fn is_command_chord_on(&self, platform: KeyPlatform) -> bool {
        if !matches!(self.key, Key::Text(_)) {
            return false;
        }
        let h = held(self.mods, platform);
        if platform.mac() { h & (PRIMARY | CTRL) != 0 } else { (h & PRIMARY != 0) ^ (h & ALT != 0) }
    }

    /// The standard edit command this is (paste, copy, cut, select all, undo, redo, format):
    /// `Key::Command(c)` with the primary modifier alone, ⌘ on macOS and Ctrl elsewhere, or
    /// Shift too for ⇧⌘Z, plus `Shift+Insert` for paste, `Ctrl+Insert` for copy, and
    /// `Shift+Delete` for cut off macOS. Another modifier (Ctrl+Alt+V, ⌃⌘C, Ctrl+Shift+V,
    /// Ctrl+Shift+Insert, Ctrl+Shift+Delete) makes it an app's chord, which reaches `on_key`
    /// instead.
    #[doc(hidden)]
    pub fn edit_command(&self) -> Option<char> {
        self.edit_command_on(KeyPlatform::current())
    }

    #[doc(hidden)]
    pub fn edit_command_on(&self, platform: KeyPlatform) -> Option<char> {
        match &self.key {
            Key::Command(c) => (primary_alone_on(self.mods, platform) && (*c == 'z' || !self.mods.shift)).then_some(*c),
            Key::Text(s) => {
                if held(self.mods, platform) & !SHIFT != PRIMARY {
                    return None;
                }
                let mut chars = s.chars();
                let c = chars.next().filter(|_| chars.next().is_none())?.to_ascii_lowercase();
                if c == ' ' || c.is_control() {
                    return None;
                }
                (c == 'z' || !self.mods.shift).then_some(c)
            }
            Key::Insert if !platform.mac() => match held(self.mods, platform) {
                SHIFT => Some('v'),
                PRIMARY => Some('c'),
                _ => None,
            },
            Key::Delete if !platform.mac() && held(self.mods, platform) == SHIFT => Some('x'),
            _ => None,
        }
    }

    /// Alt+Space off macOS: the window menu's key. It never types a space, and on Windows opens
    /// the window menu when no handler takes it. (Option+Space types on macOS.)
    #[doc(hidden)]
    pub fn is_window_menu_chord(&self) -> bool {
        self.is_window_menu_chord_on(KeyPlatform::current())
    }

    #[doc(hidden)]
    pub fn is_window_menu_chord_on(&self, platform: KeyPlatform) -> bool {
        let m = self.mods;
        !platform.mac() && matches!(&self.key, Key::Text(t) if t == " ") && m.alt && !m.ctrl && !m.cmd && !m.logo
    }

    /// A macOS/iOS Control-letter text binding (Ctrl-A, Ctrl-E, Ctrl-K, …), as in every AppKit/UIKit field.
    #[doc(hidden)]
    pub fn control_binding(&self) -> Option<char> {
        self.control_binding_on(KeyPlatform::current())
    }

    #[doc(hidden)]
    pub fn control_binding_on(&self, platform: KeyPlatform) -> Option<char> {
        if !platform.mac() || held(self.mods, platform) & !SHIFT != CTRL {
            return None;
        }
        let c = match &self.key {
            Key::Text(s) => {
                let mut chars = s.chars();
                chars.next().filter(|_| chars.next().is_none())?.to_ascii_lowercase()
            }
            Key::Command(c) => c.to_ascii_lowercase(),
            _ => return None,
        };
        matches!(c, 'a' | 'b' | 'e' | 'f' | 'p' | 'n' | 'd' | 'h' | 'k').then_some(c)
    }
}

/// The key pressed with no modifiers.
impl From<Key> for KeyEvent {
    fn from(key: Key) -> Self {
        KeyEvent { key, mods: Mods::default() }
    }
}

impl Drop for KeyEvent {
    fn drop(&mut self) {
        if let Key::Text(text) = &mut self.key { crate::wipe::wipe(text); }
    }
}

#[cfg(test)]
#[path = "keys_tests.rs"]
mod tests;
