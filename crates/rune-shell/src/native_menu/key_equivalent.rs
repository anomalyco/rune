//! A shortcut as an AppKit menu key equivalent. AppKit matches a menu item by the character a
//! key types, so the equivalent is the character the accelerator names ("cmd+b" is "b"), not
//! the one its physical key types in the current layout: on Dvorak that is "x", and the item
//! would take ⌘X from Cut. A layout that switches to QWERTY under ⌘ is AppKit's to handle.
//! Plain data, testable on every platform.
use crate::{PhysicalKeyCode, Shortcut};

/// `NSEventModifierFlags` bits. Never the function-key flag, which AppKit draws as 🌐.
#[doc(hidden)] pub const SHIFT: usize = 1 << 17;
#[doc(hidden)] pub const CONTROL: usize = 1 << 18;
#[doc(hidden)] pub const OPTION: usize = 1 << 19;
#[doc(hidden)] pub const COMMAND: usize = 1 << 20;
/// The four modifier bits AppKit compares when matching a menu key equivalent.
#[doc(hidden)] pub const MODIFIER_MASK: usize = SHIFT | CONTROL | OPTION | COMMAND;

/// A macOS `KeyDown` reduced to the fields pre-menu `keys_first` routing inspects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct KeyPress<'a> {
    /// `NSEvent.charactersIgnoringModifiers`.
    pub chars: &'a str,
    /// `NSEvent.charactersByApplyingModifiers:` without Shift (when Shift is held and needed).
    pub unshifted: Option<&'a str>,
    /// `NSEvent.modifierFlags` raw bits (extra bits outside [`MODIFIER_MASK`] are ignored).
    pub flags: usize,
    /// `NSEvent.isARepeat`.
    pub repeat: bool,
}

/// What the macOS pre-menu local `KeyDown` monitor should do for a visible `keys_first` item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum KeysFirstAction {
    /// Leave the event to AppKit's normal `NSWindow` / `NSMenu` dispatch.
    PassToAppKit,
    /// Forward a repeated navigation key to the focused `RuneView` with the item as fallback,
    /// avoiding AppKit's blocking menu-bar flash.
    DeferWithFallback,
    /// Forward a disabled item's key to the focused `RuneView` with no fallback so AppKit's
    /// `NSMenu::performKeyEquivalent:` does not swallow it.
    PassToWindow,
}

/// Normalizes AppKit `NSEvent` control characters to the scalars `KeyEquivalent::new` stores.
#[doc(hidden)] pub fn normalize_event_chars(chars: &str) -> &str {
    match chars {
        // AppKit reports Shift-Tab as NSBackTabCharacter; menu equivalents store Tab.
        "\u{19}" => "\t",
        // AppKit reports Backspace (Delete) as NSDeleteCharacter; menu equivalents store 0x08.
        "\u{7f}" => "\u{8}",
        other => other,
    }
}

/// Named navigation keys have layout-independent characters and bypass AppKit's menu-bar flash
/// when an enabled `keys_first` item repeats.
#[doc(hidden)] pub fn is_navigation_key(chars: &str) -> bool {
    matches!(
        chars,
        "\t" | "\u{f700}" | "\u{f701}" | "\u{f702}" | "\u{f703}" | "\u{f729}" | "\u{f72b}"
            | "\u{f72c}" | "\u{f72d}"
    )
}

fn eq_ignore_case(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
    }
}

fn has_uppercase(s: &str) -> bool {
    if s.is_ascii() {
        s.bytes().any(|b| b.is_ascii_uppercase())
    } else {
        s.chars().any(char::is_uppercase)
    }
}

/// Whether `press` matches an `NSMenuItem`'s `keyEquivalent` and `keyEquivalentModifierMask`.
/// An uppercase `item_key` implies `SHIFT`, as in AppKit.
#[doc(hidden)] pub fn matches_event(item_key: &str, item_mask: usize, press: KeyPress<'_>) -> bool {
    if item_key.is_empty() {
        return false;
    }
    let effective_item_mask =
        (item_mask & MODIFIER_MASK) | if has_uppercase(item_key) { SHIFT } else { 0 };
    let event_mask = press.flags & MODIFIER_MASK;
    if effective_item_mask != event_mask {
        return false;
    }
    let item_key = normalize_event_chars(item_key);
    let matches = |candidate: &str| {
        !candidate.is_empty() && eq_ignore_case(normalize_event_chars(candidate), item_key)
    };
    matches(press.chars) || (event_mask & SHIFT != 0 && press.unshifted.is_some_and(matches))
}

/// Decides whether the pre-menu local `KeyDown` monitor should intercept `press` for a visible
/// `keys_first` item.
#[doc(hidden)] pub fn classify_keys_first(
    enabled: bool,
    has_user_override: bool,
    item_key: &str,
    item_mask: usize,
    press: KeyPress<'_>,
) -> KeysFirstAction {
    if enabled {
        // Leave initial presses, System Settings overrides, and printable equivalents (including
        // shifted punctuation) to AppKit's layout translation and `menu_target_perform`.
        if !press.repeat
            || has_user_override
            || !is_navigation_key(normalize_event_chars(press.chars))
        {
            return KeysFirstAction::PassToAppKit;
        }
        let nav_press = KeyPress { unshifted: None, ..press };
        if matches_event(item_key, item_mask, nav_press) {
            KeysFirstAction::DeferWithFallback
        } else {
            KeysFirstAction::PassToAppKit
        }
    } else if matches_event(item_key, item_mask, press) {
        KeysFirstAction::PassToWindow
    } else {
        KeysFirstAction::PassToAppKit
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct KeyEquivalent {
    /// `NSMenuItem.keyEquivalent`: a lowercase letter, a digit or symbol, or AppKit's
    /// character for a named key (↩ ⇥ ⎋ ⌫ ⌦, arrows, F-keys).
    pub key: String,
    /// `NSMenuItem.keyEquivalentModifierMask`.
    pub mask: usize,
}

impl KeyEquivalent {
    /// Shift stays in the mask with the unshifted character: "cmd+shift+z" is "z" with ⇧⌘
    /// and "cmd+shift+=" is "=" with ⇧⌘ (shown ⇧⌘=), as the accelerator names them. AppKit
    /// matches either on any layout, where the shifted symbol ("+") would depend on the layout.
    #[doc(hidden)] pub fn new(shortcut: &Shortcut) -> Self {
        rune_host::app::ensure_host_hooks();
        use PhysicalKeyCode::*;
        let scalar = match shortcut.physical_key() {
            Escape => 0x1b, Enter => 0x0d, Tab => 9, Backspace => 8, Space => 32,
            ArrowUp => 0xf700, ArrowDown => 0xf701, ArrowLeft => 0xf702, ArrowRight => 0xf703,
            Insert => 0xf727, Delete => 0xf728, Home => 0xf729, End => 0xf72b, PageUp => 0xf72c, PageDown => 0xf72d,
            PrintScreen => 0xf72e,
            key if (F1..=F24).contains(&key) => 0xf704 + key as u32 - F1 as u32,
            _ => 0,
        };
        // A letter, digit or symbol: its menu keycap ("B", "="), lowercased.
        let key = char::from_u32(scalar).filter(|_| scalar != 0).map_or_else(
            || shortcut.menu_keycaps().pop().unwrap_or_default().to_lowercase(), String::from);
        let mods = shortcut.modifiers();
        let mask = [(mods.ctrl, CONTROL), (mods.alt, OPTION), (mods.shift, SHIFT), (mods.logo, COMMAND)]
            .into_iter().filter(|(on, _)| *on).fold(0, |mask, (_, bit)| mask | bit);
        Self { key, mask }
    }
}

/// Shows `shortcut` beside the item, or nothing.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn set_key_equivalent(
    item: &rune_objc::app_kit::NSMenuItem,
    shortcut: Option<&Shortcut>,
) {
    rune_host::app::ensure_host_hooks();
    let (key, mask) =
        shortcut.map(KeyEquivalent::new).map_or((String::new(), 0), |e| (e.key, e.mask));
    let ns_key = rune_objc::NSString::from_str(&key);
    // SAFETY: `item` is a live `NSMenuItem` on the main thread; `setKeyEquivalent:` takes
    // a non-null `NSString *`.
    unsafe {
        let (): () = rune_objc::msg_send![item, setKeyEquivalent: ns_key.as_objc_ptr()];
    }
    item.set_key_equivalent_modifier_mask(rune_objc::app_kit::NSEventModifierFlags(mask));
}
