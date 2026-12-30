//! The standard items `App::standard_menus` installs on macOS, and a regular app gets with
//! winit's default menu: an Edit menu and a Window menu with Minimize and Close, each sent to
//! the first responder (nil target). Plain data and routing decisions, testable on every
//! platform; `standard_macos` installs them.

/// What a standard item does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Role { Undo, Redo, Cut, Copy, Paste, SelectAll, Minimize, Close }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Standard {
    pub role: Role,
    /// The top-level menu it goes in, reused if the menu bar already has one by that title.
    pub menu: &'static str,
    pub title: &'static str,
    /// The AppKit action sent to the first responder.
    pub action: &'static str,
    /// Its key equivalent with Command, and Shift when `shift`.
    pub key: char,
    pub shift: bool,
    pub separator_before: bool,
    /// The ANSI virtual key code of `key`, for a key event made when a click picks the item.
    pub key_code: u16,
}

const fn item(role: Role, menu: &'static str, title: &'static str, action: &'static str, key: char, key_code: u16) -> Standard {
    Standard { role, menu, title, action, key, shift: false, separator_before: false, key_code }
}

/// In menu-bar order. No Quit: an app that asks before quitting owns that item.
#[doc(hidden)] pub const ITEMS: [Standard; 8] = [
    item(Role::Undo, "Edit", "Undo", "undo:", 'z', 0x06),
    Standard { shift: true, ..item(Role::Redo, "Edit", "Redo", "redo:", 'z', 0x06) },
    Standard { separator_before: true, ..item(Role::Cut, "Edit", "Cut", "cut:", 'x', 0x07) },
    item(Role::Copy, "Edit", "Copy", "copy:", 'c', 0x08),
    item(Role::Paste, "Edit", "Paste", "paste:", 'v', 0x09),
    item(Role::SelectAll, "Edit", "Select All", "selectAll:", 'a', 0x00),
    item(Role::Minimize, "Window", "Minimize", "performMiniaturize:", 'm', 0x2e),
    item(Role::Close, "Window", "Close", "performClose:", 'w', 0x0d),
];

#[doc(hidden)] pub fn by_action(action: &str) -> Option<&'static Standard> {
    ITEMS.iter().find(|i| i.action == action)
}

#[doc(hidden)] pub fn by_role(role: Role) -> Option<&'static Standard> {
    ITEMS.iter().find(|i| i.role == role)
}

impl Role {
    /// Whether repeated `KeyDown` events of an already-dispatched standard menu shortcut may
    /// bypass `NSMenu::performKeyEquivalent:` on macOS to avoid AppKit's blocking menu-bar flash.
    #[inline]
    #[doc(hidden)] pub const fn bypasses_menu_flash_on_repeat(self) -> bool {
        matches!(self, Self::Paste)
    }
}

/// The standard menu action last dispatched by AppKit for a `KeyDown` event, used on macOS to
/// route subsequent `isARepeat` events of the same held chord straight to the same `RuneView`
/// before `NSMenu::performKeyEquivalent:` flashes the menu-bar title and stalls the main thread.
///
/// Arming only after AppKit itself delivers the initial press preserves keyboard-layout
/// translation (including Dvorak–QWERTY ⌘ and non-Latin layouts), System Settings user key
/// equivalents, menu-item precedence, and hosted native-view `performKeyEquivalent:` handling.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ArmedRepeat {
    pub role: Role,
    pub window_number: isize,
    pub view_addr: usize,
    pub key_code: u16,
    /// `NSEvent.modifierFlags` masked to [`super::key_equivalent::MODIFIER_MASK`].
    pub flags: usize,
    /// `NSEvent.charactersIgnoringModifiers`, so switching input source mid-hold re-arms via AppKit.
    pub chars: String,
}

/// A macOS `KeyDown` reduced to the fields [`RepeatBypass::match_or_disarm`] checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct RepeatKeyDown<'a> {
    pub repeat: bool,
    pub key_code: Option<u16>,
    pub flags: usize,
    pub chars: &'a str,
    /// `NSEvent.windowNumber` (`0` when AppKit omits a window number on the event).
    pub event_window_number: isize,
    /// `NSApp.keyWindow.windowNumber`.
    pub key_window_number: isize,
    /// Address of `NSApp.keyWindow.firstResponder` when it is a `RuneView`.
    pub responder_addr: usize,
}

/// State machine tracking whether a held standard menu shortcut may bypass `NSMenu`'s repeat flash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum RepeatBypass {
    #[default]
    Idle,
    Armed(ArmedRepeat),
}

impl RepeatBypass {
    #[inline]
    #[doc(hidden)] pub const fn is_armed(&self) -> bool {
        matches!(self, Self::Armed(_))
    }

    /// Arms bypass for `armed` when its [`Role`] opts in; otherwise resets to [`Self::Idle`].
    #[doc(hidden)] pub fn arm(&mut self, mut armed: ArmedRepeat) -> bool {
        if !armed.role.bypasses_menu_flash_on_repeat() {
            *self = Self::Idle;
            return false;
        }
        armed.flags &= super::key_equivalent::MODIFIER_MASK;
        *self = Self::Armed(armed);
        true
    }

    #[inline]
    #[doc(hidden)] pub fn disarm(&mut self) {
        *self = Self::Idle;
    }

    /// Returns the armed [`Role`] if `press` is a matching repeat of the held chord in the same
    /// window and `RuneView`; otherwise disarms and returns `None` so AppKit handles the event.
    #[doc(hidden)] pub fn match_or_disarm(&mut self, press: RepeatKeyDown<'_>) -> Option<Role> {
        let Self::Armed(armed) = self else {
            return None;
        };
        let flags = press.flags & super::key_equivalent::MODIFIER_MASK;
        let same_window = press.key_window_number == armed.window_number
            && (press.event_window_number == 0 || press.event_window_number == armed.window_number);
        if press.repeat
            && press.key_code == Some(armed.key_code)
            && flags == armed.flags
            && press.chars == armed.chars
            && same_window
            && press.responder_addr == armed.view_addr
        {
            Some(armed.role)
        } else {
            *self = Self::Idle;
            None
        }
    }
}

impl Standard {
    /// What the app calls it (`rune::set_labels`); `title` is its English.
    #[doc(hidden)] pub fn label(&self) -> crate::Label<'static> {
        match self.role {
            Role::Undo => crate::Label::Undo,
            Role::Redo => crate::Label::Redo,
            Role::Cut => crate::Label::Cut,
            Role::Copy => crate::Label::Copy,
            Role::Paste => crate::Label::Paste,
            Role::SelectAll => crate::Label::SelectAll,
            Role::Minimize => crate::Label::Minimize,
            Role::Close => crate::Label::Close,
        }
    }
}

/// A key-down event as AppKit reports it: `charactersIgnoringModifiers` and its modifiers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct KeyDown { pub chars: String, pub cmd: bool, pub shift: bool, pub alt: bool, pub ctrl: bool }

impl Standard {
    /// Whether `key` is this item's own equivalent, so it can reach Rune as it is.
    #[doc(hidden)] pub fn matches(&self, key: &KeyDown) -> bool {
        if !(key.cmd && key.shift == self.shift && !key.alt && !key.ctrl) {
            return false;
        }
        if key.chars.is_ascii() && self.key.is_ascii() {
            return key.chars.len() == 1
                && key.chars.as_bytes()[0].to_ascii_lowercase() == self.key as u8;
        }
        let mut chars = key.chars.chars();
        let Some(ch) = chars.next() else { return false };
        if chars.next().is_some() {
            return false;
        }
        let mut lower = ch.to_lowercase();
        lower.next() == Some(self.key) && lower.next().is_none()
    }
}

/// A key equivalent as AppKit matches it: the key lowercased, a capital counting as Shift.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)] pub struct Equivalent { pub key: String, pub cmd: bool, pub shift: bool, pub alt: bool, pub ctrl: bool }

impl Equivalent {
    /// `None` for an item without one.
    #[doc(hidden)] pub fn new(key: &str, cmd: bool, shift: bool, alt: bool, ctrl: bool) -> Option<Self> {
        if key.is_empty() { return None; }
        // ASCII keys (nearly all) take the byte-wise lowercase; it matches `to_lowercase` on ASCII.
        let lower = if key.is_ascii() { key.to_ascii_lowercase() } else { key.to_lowercase() };
        Some(Self { shift: shift || lower != key, key: lower, cmd, alt, ctrl })
    }
}

impl Standard {
    #[doc(hidden)] pub fn equivalent(&self) -> Equivalent {
        Equivalent { key: self.key.to_string(), cmd: true, shift: self.shift, alt: false, ctrl: false }
    }
}

/// The built-in key equivalent of an item Rune manages that yields to an app's own item
/// claiming the same shortcut: the standard Edit/Window items (`STANDARD`-tagged) and the
/// app menu's built-in nil-target `terminate:` Quit item (both winit's and `add_app_items`'s).
#[doc(hidden)] pub fn yieldable_equivalent(
    in_app_menu: bool,
    is_standard: bool,
    has_target: bool,
    action: Option<&str>,
) -> Option<Equivalent> {
    let action = action?;
    if is_standard {
        return by_action(action).map(Standard::equivalent);
    }
    if in_app_menu && !has_target && action == "terminate:" {
        return Some(Equivalent { key: "q".into(), cmd: true, shift: false, alt: false, ctrl: false });
    }
    None
}

/// A menu bar entry reduced to the fields key-equivalent yielding inspects.
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Clone)]
#[doc(hidden)] pub struct YieldItem<'a> {
    in_app_menu: bool,
    is_standard: bool,
    has_target: bool,
    action: Option<&'a str>,
    equivalent: Option<Equivalent>,
}

/// Computes the effective key string of each item after built-in yieldable items release
/// any key equivalent claimed by a non-yieldable item, matching `default_macos::sync_standard`.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn resolve_yields(items: &[YieldItem<'_>]) -> Vec<String> {
    let mut claimed = std::collections::HashSet::new();
    for item in items {
        if yieldable_equivalent(item.in_app_menu, item.is_standard, item.has_target, item.action).is_none()
            && let Some(eq) = &item.equivalent
        {
            claimed.insert(eq.clone());
        }
    }
    items.iter().map(|item| {
        if let Some(eq) = yieldable_equivalent(item.in_app_menu, item.is_standard, item.has_target, item.action) {
            if !claimed.contains(&eq) { eq.key } else { String::new() }
        } else {
            item.equivalent.as_ref().map_or_else(String::new, |e| e.key.clone())
        }
    }).collect()
}

/// Where a new top-level menu named `name` goes among the menus named `tops` (index 0 the app
/// menu), in the Mac order: the app menu, File, Edit, the app's other menus, Window, Help. It
/// goes before the first menu that comes later in that order, else last. Names are the ones
/// items place themselves with, whatever language the menus' titles are in.
#[doc(hidden)] pub fn top_index(name: &str, tops: &[String]) -> usize {
    fn rank(name: &str) -> u8 { match name { "File" => 1, "Edit" => 2, "Window" => 4, "Help" => 5, _ => 3 } }
    (1..tops.len()).find(|&i| rank(&tops[i]) > rank(name)).unwrap_or(tops.len())
}

/// What a Rune view does with a standard action the menu sent it: always hand Rune the key,
/// as when no menu item matched, so text fields, `on_key` and shortcuts see it once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct Route {
    /// The event that fired the item, when it is the item's own equivalent; otherwise a
    /// made-up ⌘-key press of the item's key (a click on the item, a remapped equivalent).
    pub current: bool,
    /// When no handler takes the key, close or minimize as the window's title-bar button would.
    pub then_button: bool,
}

/// `button` is whether the window has the item's title-bar button, enabled. A window without
/// one (borderless, an overlay panel) gets ⌘W and ⌘M only as keys.
#[doc(hidden)] pub fn route(item: &Standard, button: bool, current: Option<&KeyDown>) -> Route {
    Route {
        current: current.is_some_and(|key| item.matches(key)),
        then_button: button && matches!(item.role, Role::Close | Role::Minimize),
    }
}

/// Whether a menu bar with these top-level menus, the first holding these actions, is the one
/// winit installs for a regular app: a lone app menu ending in Quit. A regular app whose
/// menu bar is still that gets the standard items; one that set its own is left alone.
#[doc(hidden)] pub fn is_winit_default(tops: usize, app_menu: &[Option<&str>]) -> bool {
    tops == 1 && app_menu.first() == Some(&Some("orderFrontStandardAboutPanel:")) && app_menu.last() == Some(&Some("terminate:"))
}

/// How an item currently sitting in a macOS `NSMenu` relates to the app's previous snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum MenuSlot {
    /// Not placed by Rune's `Native` (standard, system, or AppKit-injected item).
    Foreign,
    /// Placed by Rune's `Native` with an explicit rule (`replaces_about`, `after`, or `Location::App`).
    Anchored,
    /// Placed by Rune's `Native` in the menu's default trailing position.
    Appended,
}

/// Index of the first [`MenuSlot::Foreign`] item after the last [`MenuSlot::Appended`] item in a
/// menu, if any.
///
/// Before `Native::clear` removes the app's items during `set_menu`, remembering that item lets
/// replacement default-placed items insert ahead of trailing AppKit-injected items (such as
/// **Enter Full Screen** in **View**) instead of appending after them, while keeping `after`
/// items and the app menu on their own rules.
#[doc(hidden)] pub fn trailing_anchor_index(slots: &[MenuSlot]) -> Option<usize> {
    let last_appended = slots.iter().rposition(|&slot| slot == MenuSlot::Appended)?;
    ((last_appended + 1)..slots.len()).find(|&i| slots[i] == MenuSlot::Foreign)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(chars: &str, shift: bool) -> KeyDown { KeyDown { chars: chars.into(), cmd: true, shift, ..KeyDown::default() } }

    #[test]
    fn standard_items_are_the_mac_set_without_quit() {
        let plan: Vec<_> = ITEMS.iter().map(|i| (i.menu, i.title, i.action, i.key, i.shift)).collect();
        assert_eq!(plan, [
            ("Edit", "Undo", "undo:", 'z', false),
            ("Edit", "Redo", "redo:", 'z', true),
            ("Edit", "Cut", "cut:", 'x', false),
            ("Edit", "Copy", "copy:", 'c', false),
            ("Edit", "Paste", "paste:", 'v', false),
            ("Edit", "Select All", "selectAll:", 'a', false),
            ("Window", "Minimize", "performMiniaturize:", 'm', false),
            ("Window", "Close", "performClose:", 'w', false),
        ]);
        assert!(ITEMS.iter().all(|i| i.action != "terminate:" && i.key != 'q'));
        let mut keys: Vec<_> = ITEMS.iter().map(|i| (i.key, i.shift)).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), ITEMS.len(), "no two items share an equivalent");
        assert_eq!(ITEMS.iter().filter(|i| i.separator_before).map(|i| i.title).collect::<Vec<_>>(), ["Cut"]);
        assert_eq!(by_action("copy:").map(|i| i.role), Some(Role::Copy));
        assert_eq!(by_action("terminate:"), None);
    }

    #[test]
    fn key_codes_are_the_ansi_keys_of_the_letters() {
        // kVK_ANSI_*: what the physical keys of these letters report on a US layout.
        let codes: Vec<_> = ITEMS.iter().map(|i| (i.key, i.key_code)).collect();
        assert_eq!(codes, [('z', 6), ('z', 6), ('x', 7), ('c', 8), ('v', 9), ('a', 0), ('m', 46), ('w', 13)]);
    }

    #[test]
    fn close_and_minimize_are_keys_first_then_the_button() {
        let close = by_action("performClose:").unwrap();
        let minimize = by_action("performMiniaturize:").unwrap();
        assert_eq!(route(close, true, Some(&key("w", false))), Route { current: true, then_button: true });
        assert_eq!(route(minimize, true, None), Route { current: false, then_button: true });
        // A borderless window or an overlay panel has no button: ⌘W stays only a key.
        assert_eq!(route(close, false, Some(&key("w", false))), Route { current: true, then_button: false });
        assert_eq!(route(minimize, false, Some(&key("m", false))), Route { current: true, then_button: false });
    }

    #[test]
    fn edit_actions_always_reach_rune_as_keys() {
        let copy = by_action("copy:").unwrap();
        let redo = by_action("redo:").unwrap();
        let key_only = |current| Route { current, then_button: false };
        // A focused Rune view gets the very event that fired the item, as before the menu.
        assert_eq!(route(copy, true, Some(&key("c", false))), key_only(true), "Edit items never act on the window");
        assert_eq!(route(copy, false, Some(&key("C", false))), key_only(true));
        // ⇧⌘Z reports "Z"; ⌘Z isn't Redo's own equivalent.
        assert_eq!(route(redo, false, Some(&key("Z", true))), key_only(true));
        assert_eq!(route(redo, false, Some(&key("z", false))), key_only(false));
        // A click on the item, or an equivalent remapped in System Settings, makes ⌘C.
        assert_eq!(route(copy, false, None), key_only(false));
        let remapped = KeyDown { alt: true, ..key("c", false) };
        assert_eq!(route(copy, false, Some(&remapped)), key_only(false));
        assert_eq!(route(copy, false, Some(&KeyDown { cmd: false, ..key("c", false) })), key_only(false));
    }

    #[test]
    fn new_menus_take_the_mac_order_around_the_standard_ones() {
        let tops = |t: &[&str]| t.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let standard = tops(&["App", "Edit", "Window"]);
        assert_eq!(top_index("File", &standard), 1, "File before Edit");
        assert_eq!(top_index("View", &standard), 2, "the app's menus between Edit and Window");
        assert_eq!(top_index("Help", &standard), 3, "Help last");
        assert_eq!(top_index("Tools", &tops(&["App", "File", "Edit", "View", "Window", "Help"])), 4, "after the app's other menus");
        // The standard menus joining an app's own bar.
        assert_eq!(top_index("Edit", &tops(&["App", "File", "View", "Help"])), 2);
        assert_eq!(top_index("Window", &tops(&["App", "File", "Edit", "View", "Help"])), 4);
        assert_eq!(top_index("View", &tops(&["App"])), 1);
        assert_eq!(top_index("File", &[]), 0);
    }

    #[test]
    fn equivalents_compare_as_appkit_matches_them() {
        let close = by_action("performClose:").unwrap().equivalent();
        assert_eq!(Equivalent::new("w", true, false, false, false), Some(close.clone()));
        assert_ne!(Equivalent::new("w", true, true, false, false), Some(close.clone()), "⇧⌘W is another key");
        assert_ne!(Equivalent::new("w", false, false, false, false), Some(close));
        let redo = by_action("redo:").unwrap().equivalent();
        assert_eq!(Equivalent::new("Z", true, false, false, false), Some(redo.clone()), "a capital means Shift");
        assert_eq!(Equivalent::new("z", true, true, false, false), Some(redo));
        assert_eq!(Equivalent::new("", true, false, false, false), None);
    }

    #[test]
    fn only_winits_untouched_app_menu_counts_as_the_default() {
        let winit = [Some("orderFrontStandardAboutPanel:"), None, None, Some("hide:"), Some("hideOtherApplications:"),
            Some("unhideAllApplications:"), None, Some("terminate:")];
        assert!(is_winit_default(1, &winit));
        assert!(!is_winit_default(2, &winit), "an app that added a menu set its own");
        assert!(!is_winit_default(1, &winit[..7]), "no Quit: not winit's");
        assert!(!is_winit_default(1, &[]), "an accessory app's empty app menu");
        assert!(!is_winit_default(0, &[]));
    }

    #[test]
    fn builtin_quit_yields_cmd_q_and_restores_when_unclaimed() {
        let cmd_q = Equivalent::new("q", true, false, false, false).unwrap();
        let shift_cmd_q = Equivalent::new("q", true, true, false, false).unwrap();
        let opt_cmd_q = Equivalent::new("q", true, false, true, false).unwrap();
        let cmd_w = Equivalent::new("w", true, false, false, false).unwrap();

        // Nil-target terminate: in the app menu yields ⌘Q; targeted or non-app-menu terminate: does not.
        assert_eq!(yieldable_equivalent(true, false, false, Some("terminate:")), Some(cmd_q.clone()));
        assert_eq!(yieldable_equivalent(true, false, true, Some("terminate:")), None);
        assert_eq!(yieldable_equivalent(false, false, false, Some("terminate:")), None);
        assert_eq!(yieldable_equivalent(true, false, false, Some("hide:")), None);
        assert_eq!(yieldable_equivalent(true, false, false, Some("orderFrontStandardAboutPanel:")), None);
        assert_eq!(yieldable_equivalent(false, true, false, Some("performClose:")), Some(cmd_w.clone()));
        assert_eq!(yieldable_equivalent(false, false, false, Some("performClose:")), None);

        let builtin_quit = |current: Option<Equivalent>| YieldItem {
            in_app_menu: true, is_standard: false, has_target: false, action: Some("terminate:"), equivalent: current,
        };
        let custom = |in_app_menu: bool, eq: Equivalent| YieldItem {
            in_app_menu, is_standard: false, has_target: true, action: Some("runeMenuAction:"), equivalent: Some(eq),
        };
        let std_close = YieldItem {
            in_app_menu: false, is_standard: true, has_target: false, action: Some("performClose:"), equivalent: Some(cmd_w),
        };

        // Custom ⌘Q in another menu or the app menu steals ⌘Q from built-in Quit; ⌘W stays untouched.
        assert_eq!(resolve_yields(&[builtin_quit(Some(cmd_q.clone())), custom(false, cmd_q.clone()), std_close.clone()]), ["", "q", "w"]);
        assert_eq!(resolve_yields(&[builtin_quit(None), custom(true, cmd_q.clone())]), ["", "q"]);
        // Different modifier chords (⇧⌘Q, ⌥⌘Q) do not steal ⌘Q from built-in Quit.
        assert_eq!(resolve_yields(&[builtin_quit(Some(cmd_q.clone())), custom(false, shift_cmd_q), custom(false, opt_cmd_q)]), ["q", "q", "q"]);
        // Removing the custom ⌘Q item restores ⌘Q to built-in Quit even if its current key was cleared.
        assert_eq!(resolve_yields(&[builtin_quit(None), std_close]), ["q", "w"]);
    }

    #[test]
    fn trailing_anchor_picks_first_foreign_item_after_last_appended_app_item() {
        use MenuSlot::{Anchored, Appended, Foreign};

        // View menu with AppKit's Enter Full Screen (and an optional leading separator) after app items.
        assert_eq!(trailing_anchor_index(&[Appended, Appended, Appended, Foreign]), Some(3));
        assert_eq!(trailing_anchor_index(&[Appended, Appended, Foreign, Foreign]), Some(2));
        // No trailing foreign item -> append at the end.
        assert_eq!(trailing_anchor_index(&[Appended, Appended, Appended]), None);
        assert_eq!(trailing_anchor_index(&[Foreign, Appended, Appended]), None);
        assert_eq!(trailing_anchor_index(&[Foreign, Foreign]), None);
        assert_eq!(trailing_anchor_index(&[]), None);
        // App items chained via `after` an appended app item are skipped to reach the trailing foreign item.
        assert_eq!(trailing_anchor_index(&[Appended, Anchored, Anchored, Foreign]), Some(3));
        // An app item placed via `after` the trailing foreign item does not lose the anchor for appended items.
        assert_eq!(trailing_anchor_index(&[Appended, Appended, Foreign, Anchored]), Some(2));
        // A menu with only `after`-anchored / app-menu items sets no trailing anchor (default append stays at end).
        assert_eq!(trailing_anchor_index(&[Foreign, Anchored, Foreign, Foreign]), None);
        // Interleaved foreign items pick the first foreign item after the last appended app item.
        assert_eq!(trailing_anchor_index(&[Foreign, Appended, Foreign, Appended, Foreign]), Some(4));
    }

    #[test]
    fn repeat_bypass_arms_only_for_paste_and_matches_same_held_chord() {
        use super::super::key_equivalent::{COMMAND, OPTION};
        const CAPS_LOCK: usize = 1 << 16;
        const FUNCTION: usize = 1 << 23;

        let mut bypass = RepeatBypass::default();
        assert!(!bypass.is_armed());
        assert_eq!(by_role(Role::Paste).map(|i| i.action), Some("paste:"));

        let armed = |role, flags, chars: &str| ArmedRepeat {
            role,
            window_number: 42,
            view_addr: 0x1000,
            key_code: 0x09,
            flags,
            chars: chars.to_owned(),
        };
        let press = |flags, chars| RepeatKeyDown {
            repeat: true,
            key_code: Some(0x09),
            flags,
            chars,
            event_window_number: 42,
            key_window_number: 42,
            responder_addr: 0x1000,
        };

        // Other standard roles never arm and clear any previously armed Paste.
        for role in [Role::Undo, Role::Redo, Role::Cut, Role::Copy, Role::SelectAll, Role::Minimize, Role::Close] {
            assert!(bypass.arm(armed(Role::Paste, COMMAND, "v")));
            assert!(!bypass.arm(armed(role, COMMAND, "v")), "{role:?}");
            assert!(!bypass.is_armed(), "{role:?}");
        }

        // Paste arms, ignores non-menu modifier bits, and stays armed across consecutive repeats.
        assert!(bypass.arm(armed(Role::Paste, COMMAND | CAPS_LOCK, "v")));
        assert_eq!(bypass.match_or_disarm(press(COMMAND, "v")), Some(Role::Paste));
        assert_eq!(bypass.match_or_disarm(press(COMMAND | FUNCTION, "v")), Some(Role::Paste));
        assert_eq!(
            bypass.match_or_disarm(RepeatKeyDown { event_window_number: 0, ..press(COMMAND, "v") }),
            Some(Role::Paste),
        );
        assert!(bypass.is_armed());

        // Remapped shortcuts (e.g. ⌥⌘V in System Settings) stay armed on the exact chord AppKit matched.
        assert!(bypass.arm(armed(Role::Paste, COMMAND | OPTION, "v")));
        assert_eq!(bypass.match_or_disarm(press(COMMAND | OPTION, "v")), Some(Role::Paste));
    }

    #[test]
    fn repeat_bypass_disarms_on_fresh_press_or_any_context_change() {
        use super::super::key_equivalent::{COMMAND, SHIFT};

        let base_armed = || ArmedRepeat {
            role: Role::Paste,
            window_number: 42,
            view_addr: 0x1000,
            key_code: 0x09,
            flags: COMMAND,
            chars: "v".to_owned(),
        };
        let base_press = || RepeatKeyDown {
            repeat: true,
            key_code: Some(0x09),
            flags: COMMAND,
            chars: "v",
            event_window_number: 42,
            key_window_number: 42,
            responder_addr: 0x1000,
        };
        let mismatches = [
            ("fresh press", RepeatKeyDown { repeat: false, ..base_press() }),
            ("different key code", RepeatKeyDown { key_code: Some(0x08), ..base_press() }),
            ("missing key code", RepeatKeyDown { key_code: None, ..base_press() }),
            ("changed modifiers", RepeatKeyDown { flags: COMMAND | SHIFT, ..base_press() }),
            ("changed chars", RepeatKeyDown { chars: "м", ..base_press() }),
            ("different event window", RepeatKeyDown { event_window_number: 99, ..base_press() }),
            ("different key window", RepeatKeyDown { key_window_number: 99, ..base_press() }),
            ("different responder", RepeatKeyDown { responder_addr: 0x2000, ..base_press() }),
        ];
        for (label, ev) in mismatches {
            let mut bypass = RepeatBypass::default();
            assert!(bypass.arm(base_armed()));
            assert_eq!(bypass.match_or_disarm(ev), None, "{label}");
            assert!(!bypass.is_armed(), "{label} must disarm");
            assert_eq!(bypass.match_or_disarm(base_press()), None, "{label} stays disarmed");
        }

        let mut bypass = RepeatBypass::default();
        assert!(bypass.arm(base_armed()));
        bypass.disarm();
        assert!(!bypass.is_armed());
        assert_eq!(bypass.match_or_disarm(base_press()), None);
    }
}
