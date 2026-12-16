//! Stable physical key names. Display text is a separate, layout-dependent operation.
use super::{Shortcut, ShortcutError, parse::{ALT, CTRL, SHIFT, SUPER}};
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use winit::keyboard::KeyCode as PhysicalKeyCode;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub use crate::input::mobile_key_code::KeyCode as PhysicalKeyCode;

const KEYS: &[(PhysicalKeyCode, &str)] = {
    use PhysicalKeyCode::*;
    &[
        (KeyA,"a"),(KeyB,"b"),(KeyC,"c"),(KeyD,"d"),(KeyE,"e"),(KeyF,"f"),(KeyG,"g"),(KeyH,"h"),
        (KeyI,"i"),(KeyJ,"j"),(KeyK,"k"),(KeyL,"l"),(KeyM,"m"),(KeyN,"n"),(KeyO,"o"),(KeyP,"p"),
        (KeyQ,"q"),(KeyR,"r"),(KeyS,"s"),(KeyT,"t"),(KeyU,"u"),(KeyV,"v"),(KeyW,"w"),(KeyX,"x"),(KeyY,"y"),(KeyZ,"z"),
        (Digit0,"0"),(Digit1,"1"),(Digit2,"2"),(Digit3,"3"),(Digit4,"4"),(Digit5,"5"),(Digit6,"6"),(Digit7,"7"),(Digit8,"8"),(Digit9,"9"),
        (F1,"f1"),(F2,"f2"),(F3,"f3"),(F4,"f4"),(F5,"f5"),(F6,"f6"),(F7,"f7"),(F8,"f8"),(F9,"f9"),(F10,"f10"),
        (F11,"f11"),(F12,"f12"),(F13,"f13"),(F14,"f14"),(F15,"f15"),(F16,"f16"),(F17,"f17"),(F18,"f18"),(F19,"f19"),(F20,"f20"),
        (F21,"f21"),(F22,"f22"),(F23,"f23"),(F24,"f24"),
        (Escape,"escape"),(Enter,"enter"),(Space,"space"),(Tab,"tab"),(Backspace,"backspace"),(Delete,"delete"),(Insert,"insert"),
        (Home,"home"),(End,"end"),(PageUp,"pageup"),(PageDown,"pagedown"),(ArrowLeft,"left"),(ArrowRight,"right"),(ArrowUp,"up"),(ArrowDown,"down"),
        (PrintScreen,"printscreen"),
        (Minus,"minus"),(Equal,"equal"),(Comma,"comma"),(Period,"period"),(Slash,"slash"),(Semicolon,"semicolon"),(Quote,"quote"),
        (BracketLeft,"bracketleft"),(BracketRight,"bracketright"),(Backslash,"backslash"),(Backquote,"backquote"),
    ]
};

pub(super) fn named(name: &str) -> Option<PhysicalKeyCode> { KEYS.iter().find(|(_, n)| *n == name).map(|(key, _)| *key) }
pub(super) fn name(key: PhysicalKeyCode) -> Option<&'static str> { KEYS.iter().find(|(k, _)| *k == key).map(|(_, name)| *name) }

impl Shortcut {
    /// Build from the hardware key reported by the window, never its typed/logical character.
    /// Modifiers alone do not form a registerable shortcut.
    pub fn from_physical_key(key: PhysicalKeyCode, mods: crate::Mods) -> Result<Self, ShortcutError> {
        name(key).ok_or_else(|| ShortcutError::InvalidAccelerator(format!("{key:?}")))?;
        let mut bits = 0;
        if mods.ctrl || (!cfg!(any(target_os = "macos", target_os = "ios")) && mods.cmd) { bits |= CTRL; }
        if mods.alt { bits |= ALT; }
        if mods.shift { bits |= SHIFT; }
        if mods.logo || (cfg!(any(target_os = "macos", target_os = "ios")) && mods.cmd) { bits |= SUPER; }
        Ok(Self { key, mods: bits })
    }

    pub fn physical_key(&self) -> PhysicalKeyCode { self.key }

    /// Refuses a chord that would take its key from typing everywhere: no ⌘, ⌃ or ⌥ (Ctrl,
    /// Alt or Super elsewhere) on a key other than F1–F24 or Print Screen. Shift alone isn't
    /// enough. Global registration applies it unless `App::allow_unmodified_shortcuts`.
    ///
    /// ```
    /// use rune::Shortcut;
    ///
    /// assert!("printscreen".parse::<Shortcut>().unwrap().require_modifier().is_ok());
    /// assert!("space".parse::<Shortcut>().unwrap().require_modifier().is_err());
    /// ```
    pub fn require_modifier(&self) -> Result<(), ShortcutError> {
        let standalone = self.key == PhysicalKeyCode::PrintScreen
            || self.key_name().strip_prefix('f').is_some_and(|n| !n.is_empty());
        if standalone || self.mods & (CTRL | ALT | SUPER) != 0 { return Ok(()); }
        Err(self.needs_modifier())
    }

    #[cold]
    #[inline(never)]
    fn needs_modifier(&self) -> ShortcutError {
        let names = if cfg!(any(target_os = "macos", target_os = "ios")) { "⌘, ⌃ or ⌥" } else { "Ctrl, Alt or Super" };
        ShortcutError::InvalidAccelerator(format!("{self} needs {names}"))
    }

    pub fn modifiers(&self) -> crate::Mods {
        crate::Mods { ctrl: self.mods & CTRL != 0, alt: self.mods & ALT != 0, shift: self.mods & SHIFT != 0,
            logo: self.mods & SUPER != 0, cmd: self.mods & if cfg!(any(target_os = "macos", target_os = "ios")) { SUPER } else { CTRL } != 0 }
    }

    pub(super) fn key_name(&self) -> &'static str { name(self.key).expect("validated physical shortcut key") }

    /// Whether `ev` is this chord, for a window that handles it without a menu: letter and
    /// digit keys only.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn matches_key(&self, ev: &crate::KeyEvent) -> bool {
        let (want, m) = (self.modifiers(), ev.mods);
        let logo = cfg!(any(target_os = "macos", target_os = "ios")) || want.logo == m.logo;
        if want.shift != m.shift || want.alt != m.alt || want.cmd != m.cmd || want.ctrl != m.ctrl || !logo { return false; }
        let name = self.key_name();
        match &ev.key {
            crate::Key::Command(c) => name.len() == 1 && name.starts_with(c.to_ascii_lowercase()),
            crate::Key::Text(t) => name.len() == 1 && name.eq_ignore_ascii_case(t),
            _ => false,
        }
    }

    /// Human-facing keycaps, ending in the key: a capital letter or symbol ("K", "/"), or a
    /// name ("Space", "F5"; glyphs such as ↩ ⇥ ⎋ ⌫ on macOS). macOS translates the physical key
    /// using the current keyboard layout on the UI thread, under the chord's ⌘ and ⌃ (some
    /// layouts change while they're held); elsewhere (or when layout data is unavailable)
    /// these are US labels. Persist Display/FromStr, not these labels. A menu shows
    /// `menu_keycaps` instead.
    pub fn keycaps(&self) -> Vec<String> {
        let mut labels = modifier_keycaps(self.modifiers());
        labels.push(self.key_label());
        labels
    }

    /// Keycaps as a menu shows this chord: the key the accelerator names, on every layout.
    /// "cmd+b" is ⌘B on Dvorak too, where AppKit matches the menu item by the typed "b", not
    /// by the key in QWERTY's B position (which types "x" there). Use these for menu items
    /// and for hints of keys an app matches by character; `keycaps` for a global shortcut,
    /// which follows the key's position.
    pub fn menu_keycaps(&self) -> Vec<String> {
        let mut labels = modifier_keycaps(self.modifiers());
        let name = self.key_name();
        labels.push(crate::input::key_table::shortcut_named_label(name)
            .unwrap_or_else(|| crate::input::key_table::capital_keycap(us_label(name))));
        labels
    }

    /// Formats this shortcut as a menu display string matching native menu formatting:
    /// compact modifier glyphs on macOS and iOS (`"⇧⌘S"`) and `"+"`-joined keycaps elsewhere
    /// (`"Ctrl+Shift+S"`).
    pub fn menu_display(&self) -> String {
        self.menu_keycaps()
            .join(if cfg!(any(target_os = "macos", target_os = "ios")) { "" } else { "+" })
    }

    /// Converts this shortcut to a [`Chord`](crate::Chord) for in-window key matching.
    pub fn to_chord(&self) -> crate::Chord {
        use PhysicalKeyCode::*;
        let key = match self.key {
            Escape => crate::ChordKey::Escape,
            Enter => crate::ChordKey::Enter,
            Tab => crate::ChordKey::Tab,
            Backspace => crate::ChordKey::Backspace,
            Delete => crate::ChordKey::Delete,
            Insert => crate::ChordKey::Insert,
            Home => crate::ChordKey::Home,
            End => crate::ChordKey::End,
            PageUp => crate::ChordKey::PageUp,
            PageDown => crate::ChordKey::PageDown,
            ArrowLeft => crate::ChordKey::Left,
            ArrowRight => crate::ChordKey::Right,
            ArrowUp => crate::ChordKey::Up,
            ArrowDown => crate::ChordKey::Down,
            PrintScreen => crate::ChordKey::PrintScreen,
            Space => crate::ChordKey::Char(' '),
            key if (F1..=F24).contains(&key) => {
                crate::ChordKey::Function((key as u32 - F1 as u32 + 1) as u8)
            }
            key => crate::ChordKey::Char(us_char(key).expect("validated physical shortcut key")),
        };
        let mut chord = crate::Chord::new(key);
        if self.mods & CTRL != 0 { chord = chord.with(crate::ChordMod::Ctrl); }
        if self.mods & ALT != 0 { chord = chord.with(crate::ChordMod::Alt); }
        if self.mods & SHIFT != 0 { chord = chord.with(crate::ChordMod::Shift); }
        if self.mods & SUPER != 0 { chord = chord.with(crate::ChordMod::Super); }
        chord
    }

    fn key_label(&self) -> String {
        let name = self.key_name();
        if let Some(label) = crate::input::key_table::shortcut_named_label(name) { return label; }
        #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
        if let Some(label) = super::macos::keycode(name)
            .and_then(|key| super::layout_macos::label(key, super::macos::carbon_mods(self))) {
            return crate::input::key_table::capital_keycap(&label);
        }
        crate::input::key_table::capital_keycap(us_label(name))
    }
}

/// Keycaps for a chord being held, before a non-modifier key has been pressed.
pub fn modifier_keycaps(mods: crate::Mods) -> Vec<String> {
    crate::input::key_table::modifier_keycaps(mods)
}

/// The character `key` types unshifted on a US layout: 'a', '7', '['. None for keys that type
/// no single printable character (F1, Space, arrows).
pub(crate) fn us_char(key: PhysicalKeyCode) -> Option<char> {
    let mut chars = us_label(name(key)?).chars();
    chars.next().filter(|_| chars.next().is_none())
}

fn us_label(name: &str) -> &str {
    crate::input::key_table::punctuation_symbol(name).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_storage_roundtrips_every_supported_key() {
        for &(key, _) in KEYS {
            let shortcut = Shortcut::from_physical_key(key, crate::Mods { ctrl: true, shift: true, ..Default::default() }).unwrap();
            assert_eq!(shortcut.to_string().parse::<Shortcut>().unwrap().physical_key(), key);
            assert_eq!(shortcut.physical_key(), key);
        }
        assert!(Shortcut::from_physical_key(PhysicalKeyCode::ShiftLeft, crate::Mods::default()).is_err());
        let bare = Shortcut::from_physical_key(PhysicalKeyCode::PrintScreen, crate::Mods::default()).unwrap();
        assert_eq!(bare.to_string(), "printscreen");
        assert!(bare.require_modifier().is_ok());
        let shifted = Shortcut::from_physical_key(PhysicalKeyCode::PrintScreen, crate::Mods { shift: true, ..Default::default() }).unwrap();
        assert_eq!(shifted.to_string(), "shift+printscreen");
        assert!(shifted.require_modifier().is_ok());
        assert!("space".parse::<Shortcut>().unwrap().require_modifier().is_err());
        assert!("shift+a".parse::<Shortcut>().unwrap().require_modifier().is_err());
    }

    #[test]
    fn keycaps_capitalize_characters_and_name_keys() {
        let _guard = crate::labels::test_lock();
        crate::set_labels(|_| None);
        let key = |s: &str| s.parse::<Shortcut>().unwrap().keycaps().pop().unwrap();
        assert_eq!(key("ctrl+space"), "Space");
        assert_eq!(key("ctrl+f5"), "F5");
        assert_eq!(key("ctrl+left"), "←");
        assert_eq!(key("ctrl+enter"), if cfg!(target_os = "macos") { "↩" } else { "Return" });
        assert_eq!(key("printscreen"), "Print Screen");
        assert_eq!(key("ctrl+printscreen"), "Print Screen");
        assert_eq!("printscreen".parse::<Shortcut>().unwrap().menu_keycaps(), ["Print Screen"]);
        assert_eq!(crate::input::key_table::capital_keycap("k"), "K");
        assert_eq!(crate::input::key_table::capital_keycap("ß"), "ß");
        assert_eq!(crate::input::key_table::capital_keycap("ı"), "ı");
        assert_eq!(crate::input::key_table::capital_keycap("K"), "K");
        assert_eq!(crate::input::key_table::capital_keycap("/"), "/");
    }

    #[test]
    fn menu_display_and_to_chord_cover_every_supported_key() {
        let _guard = crate::labels::test_lock();
        crate::set_labels(|_| None);
        let save: Shortcut = "mod+shift+s".parse().unwrap();
        let sep = if cfg!(any(target_os = "macos", target_os = "ios")) { "" } else { "+" };
        assert_eq!(save.menu_display(), save.menu_keycaps().join(sep));
        let save_chord = save.to_chord();
        assert_eq!(save_chord.key(), crate::ChordKey::Char('s'));
        assert!(save_chord.matches(&crate::KeyEvent {
            key: crate::Key::Command('s'),
            mods: crate::Mods {
                shift: true,
                cmd: true,
                ctrl: !cfg!(any(target_os = "macos", target_os = "ios")),
                logo: cfg!(any(target_os = "macos", target_os = "ios")),
                alt: false,
            },
        }));
        for &(key, _) in KEYS {
            let sc = Shortcut::from_physical_key(key, crate::Mods { ctrl: true, ..Default::default() }).unwrap();
            let chord = sc.to_chord();
            assert!(!sc.menu_display().is_empty());
            assert!(chord.mods_on(crate::KeyPlatform::Linux).contains(&crate::ChordMod::Primary));
        }
    }
}
