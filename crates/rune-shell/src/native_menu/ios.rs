//! iOS / iPadOS native menu & hardware-keyboard shortcut publishing (`UIMenuBuilder`,
//! `UIMenuSystem`, `UIMenu`, `UIKeyCommand`, `UICommand`).
//!
//! Planning, `Shortcut` -> UIKit key/modifier mapping, separator-section grouping, command-ID
//! tables, stale-generation token rejection, and live enabled/checked validation state are pure
//! Rust so they compile and test on every host platform without an iOS SDK or simulator.

use std::sync::{Arc, Mutex};

use super::{Description, EntryKind, Location};
#[doc(hidden)] pub use super::MAX_SUBMENU_DEPTH;
#[cfg(target_os = "ios")]
use super::MenuError;
use crate::{PhysicalKeyCode, Shortcut};

// ── UIKit constants (plain Rust so planning & validation tests run on every OS) ─────────────

#[doc(hidden)] pub use rune_host::platform::target_hooks::ios_keys::{
    UI_KEY_MODIFIER_ALTERNATE, UI_KEY_MODIFIER_COMMAND, UI_KEY_MODIFIER_CONTROL,
    UI_KEY_MODIFIER_SHIFT,
};

/// `UIMenuOptionsDisplayInline` (`1 << 0`): displays child items inline between native separators.
#[cfg_attr(not(any(target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const UI_MENU_OPTIONS_DISPLAY_INLINE: usize = 1 << 0;

/// `UIMenuElementAttributesDisabled` (`1 << 0`): grays out and disables a `UICommand`.
#[doc(hidden)] pub const UI_MENU_ELEMENT_ATTRIBUTES_DISABLED: usize = 1 << 0;

/// `UIMenuElementStateOff` (`0`).
#[doc(hidden)] pub const UI_MENU_ELEMENT_STATE_OFF: isize = 0;
/// `UIMenuElementStateOn` (`1`).
#[doc(hidden)] pub const UI_MENU_ELEMENT_STATE_ON: isize = 1;

// ── Standard UIKit `UIMenuIdentifier` values ────────────────────────────────────────────────

#[cfg(target_os = "ios")]
#[doc(hidden)] pub const UI_MENU_ID_ROOT: &str = "com.apple.menu.root";
#[cfg(target_os = "ios")]
#[doc(hidden)] pub const UI_MENU_ID_APPLICATION: &str = "com.apple.menu.application";
#[cfg(target_os = "ios")]
#[doc(hidden)] pub const UI_MENU_ID_ABOUT: &str = "com.apple.menu.about";
#[doc(hidden)] pub const UI_MENU_ID_FILE: &str = "com.apple.menu.file";
#[doc(hidden)] pub const UI_MENU_ID_EDIT: &str = "com.apple.menu.edit";
#[doc(hidden)] pub const UI_MENU_ID_FORMAT: &str = "com.apple.menu.format";
#[doc(hidden)] pub const UI_MENU_ID_VIEW: &str = "com.apple.menu.view";
#[doc(hidden)] pub const UI_MENU_ID_WINDOW: &str = "com.apple.menu.window";
#[doc(hidden)] pub const UI_MENU_ID_HELP: &str = "com.apple.menu.help";

/// Maps a canonical Rune top-level menu name (`MenuItem::menu`) to UIKit's standard
/// `UIMenuIdentifier`, or `None` for app-defined menus.
#[doc(hidden)] pub fn system_menu_identifier(name: &str) -> Option<&'static str> {
    match name {
        "File" => Some(UI_MENU_ID_FILE),
        "Edit" => Some(UI_MENU_ID_EDIT),
        "Format" => Some(UI_MENU_ID_FORMAT),
        "View" => Some(UI_MENU_ID_VIEW),
        "Window" => Some(UI_MENU_ID_WINDOW),
        "Help" => Some(UI_MENU_ID_HELP),
        _ => None,
    }
}

// ── Shortcut -> UIKit `UIKeyCommand` translation ────────────────────────────────────────────

/// Named special keys exported by UIKit as `UIKeyInput*` `NSString * const` symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UiKeyInputSpecial {
    Escape,
    UpArrow,
    DownArrow,
    LeftArrow,
    RightArrow,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

/// Key input for UIKit's `+[UIKeyCommand commandWithTitle:image:action:input:modifierFlags:propertyList:]`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum UiKeyInput {
    /// Literal character or control string (`"b"`, `"\r"`, `"\t"`, `"\u{8}"`, `" "`, ...).
    Literal(String),
    /// Named key resolved on iOS to UIKit's real exported `UIKeyInput*` `NSString * const`.
    Special(UiKeyInputSpecial),
}

/// UIKit `UIKeyCommand` input and `UIKeyModifierFlags` bitmask for a Rune [`Shortcut`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct UiKeyEquivalent {
    /// Input passed to `+[UIKeyCommand commandWithTitle:image:action:input:modifierFlags:propertyList:]`.
    pub input: UiKeyInput,
    /// Modifier mask (`UIKeyModifierFlags`).
    pub modifier_flags: isize,
}

impl UiKeyEquivalent {
    /// Translates `shortcut` into a UIKit `UIKeyCommand` input and `UIKeyModifierFlags` bitmask,
    /// or `None` for keys UIKit cannot represent as a `UIKeyCommand` (`Insert`, `PrintScreen`,
    /// `F13..=F24`).
    #[doc(hidden)] pub fn from_shortcut(shortcut: &Shortcut) -> Option<Self> {
        use PhysicalKeyCode::*;
        use UiKeyInputSpecial as S;
        let input = match shortcut.physical_key() {
            Escape => UiKeyInput::Special(S::Escape),
            ArrowUp => UiKeyInput::Special(S::UpArrow),
            ArrowDown => UiKeyInput::Special(S::DownArrow),
            ArrowLeft => UiKeyInput::Special(S::LeftArrow),
            ArrowRight => UiKeyInput::Special(S::RightArrow),
            PageUp => UiKeyInput::Special(S::PageUp),
            PageDown => UiKeyInput::Special(S::PageDown),
            Home => UiKeyInput::Special(S::Home),
            End => UiKeyInput::Special(S::End),
            Delete => UiKeyInput::Special(S::Delete),
            F1 => UiKeyInput::Special(S::F1),
            F2 => UiKeyInput::Special(S::F2),
            F3 => UiKeyInput::Special(S::F3),
            F4 => UiKeyInput::Special(S::F4),
            F5 => UiKeyInput::Special(S::F5),
            F6 => UiKeyInput::Special(S::F6),
            F7 => UiKeyInput::Special(S::F7),
            F8 => UiKeyInput::Special(S::F8),
            F9 => UiKeyInput::Special(S::F9),
            F10 => UiKeyInput::Special(S::F10),
            F11 => UiKeyInput::Special(S::F11),
            F12 => UiKeyInput::Special(S::F12),
            Enter => UiKeyInput::Literal("\r".to_owned()),
            Tab => UiKeyInput::Literal("\t".to_owned()),
            Backspace => UiKeyInput::Literal("\u{8}".to_owned()),
            Space => UiKeyInput::Literal(" ".to_owned()),
            key => UiKeyInput::Literal(crate::shortcuts::us_char(key)?.to_lowercase().to_string()),
        };
        let mods = shortcut.modifiers();
        let mut modifier_flags: isize = 0;
        if mods.shift {
            modifier_flags |= UI_KEY_MODIFIER_SHIFT;
        }
        if mods.ctrl {
            modifier_flags |= UI_KEY_MODIFIER_CONTROL;
        }
        if mods.alt {
            modifier_flags |= UI_KEY_MODIFIER_ALTERNATE;
        }
        if mods.logo {
            modifier_flags |= UI_KEY_MODIFIER_COMMAND;
        }
        Some(Self { input, modifier_flags })
    }
}

// ── Command token, validation state, and command table ──────────────────────────────────────

#[doc(hidden)] pub const TOKEN_PREFIX: &str = "rune:";

/// Identifies one published UIKit `UICommand` / `UIKeyCommand` across rebuild generations.
/// Encoded as an `NSString` in `UICommand.propertyList`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CommandToken {
    pub generation: u64,
    pub command_id: u32,
}

impl CommandToken {
    #[doc(hidden)] pub fn encode(self) -> String {
        format!("{TOKEN_PREFIX}{}:{}", self.generation, self.command_id)
    }

    #[doc(hidden)] pub fn decode(raw: &str) -> Option<Self> {
        let rest = raw.strip_prefix(TOKEN_PREFIX)?;
        let (gen_str, id_str) = rest.split_once(':')?;
        if id_str.contains(':') {
            return None;
        }
        let generation = gen_str.parse::<u64>().ok()?;
        let command_id = id_str.parse::<u32>().ok()?;
        Some(Self { generation, command_id })
    }
}

/// Live validation state returned to UIKit's `validateCommand:` for a Rune menu command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ValidationState {
    pub enabled: bool,
    pub checked: bool,
}

impl ValidationState {
    /// Applied to stale-generation or unknown commands so UIKit disables and unchecks them.
    #[doc(hidden)] pub const STALE: Self = Self { enabled: false, checked: false };

    #[inline]
    #[doc(hidden)] pub const fn uikit_attributes(self) -> usize {
        if self.enabled { 0 } else { UI_MENU_ELEMENT_ATTRIBUTES_DISABLED }
    }

    #[inline]
    #[doc(hidden)] pub const fn apply_attributes(self, current: usize) -> usize {
        if self.enabled {
            current & !UI_MENU_ELEMENT_ATTRIBUTES_DISABLED
        } else {
            current | UI_MENU_ELEMENT_ATTRIBUTES_DISABLED
        }
    }

    #[inline]
    #[doc(hidden)] pub const fn uikit_state(self) -> isize {
        if self.checked { UI_MENU_ELEMENT_STATE_ON } else { UI_MENU_ELEMENT_STATE_OFF }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct CommandEntry {
    #[doc(hidden)] pub id: String,
    #[doc(hidden)] pub enabled: bool,
    #[doc(hidden)] pub checked: bool,
}

/// Dense command table mapping per-rebuild command ids back to Rune menu item ids and live
/// enabled/checked validation state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct CommandTable {
    #[doc(hidden)] pub entries: Vec<CommandEntry>,
}

impl CommandTable {
    #[doc(hidden)] pub fn alloc(&mut self, id: String, enabled: bool, checked: bool) -> Option<u32> {
        let command_id = u32::try_from(self.entries.len()).ok()?;
        self.entries.push(CommandEntry { id, enabled, checked });
        Some(command_id)
    }

    /// Resolves `command_id` to its Rune item id only when the item is effectively enabled.
    #[doc(hidden)] pub fn lookup_action(&self, command_id: u32) -> Option<&str> {
        let entry = self.entries.get(usize::try_from(command_id).ok()?)?;
        entry.enabled.then_some(entry.id.as_str())
    }

    /// Returns live enabled/checked validation state for `command_id`, or `None` if out of range.
    #[doc(hidden)] pub fn validation(&self, command_id: u32) -> Option<ValidationState> {
        let entry = self.entries.get(usize::try_from(command_id).ok()?)?;
        Some(ValidationState { enabled: entry.enabled, checked: entry.checked })
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

// ── Menu tree planning ──────────────────────────────────────────────────────────────────────

/// One planned UIKit menu element (`UICommand` / `UIKeyCommand` or nested `UIMenu`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EntryPlan {
    Command {
        command_id: u32,
        title: String,
        key: Option<UiKeyEquivalent>,
        wants_priority_over_system: bool,
        validation: ValidationState,
    },
    Submenu {
        title: String,
        sections: Vec<Vec<EntryPlan>>,
    },
}

/// One planned top-level named menu (`MenuItem::menu`) for `UIMenuBuilder`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct TopMenuPlan {
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub name: String,
    pub title: String,
    pub system_identifier: Option<&'static str>,
    pub sections: Vec<Vec<EntryPlan>>,
}

/// Complete iOS / iPadOS menu plan built from a validated `Description` snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct MenuPlan {
    /// Optional custom About replacement item (`MenuItem::about`) in `Location::App`.
    pub about: Option<EntryPlan>,
    /// Remaining `Location::App` items grouped into separator-delimited inline sections.
    pub app_sections: Vec<Vec<EntryPlan>>,
    /// Named top-level menus (`Location::Named`), ordered File -> Edit -> Format -> View ->
    /// custom menus (first-seen order) -> Window -> Help.
    pub tops: Vec<TopMenuPlan>,
    /// Dense command table for `validateCommand:` and action dispatch.
    pub commands: CommandTable,
}

impl MenuPlan {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.about.is_none() && self.app_sections.is_empty() && self.tops.is_empty()
    }
}

#[doc(hidden)] pub fn top_rank(name: &str) -> u8 {
    match name {
        "File" => 1,
        "Edit" => 2,
        "Format" => 3,
        "View" => 4,
        "Window" => 6,
        "Help" => 7,
        _ => 5,
    }
}

/// Orders entries within a single menu according to `MenuItem::after`, matching macOS and Win32:
/// items naming the same anchor chain in the order given, and an unknown anchor appends at the end.
#[doc(hidden)] pub fn order_entries<'a>(entries: &'a [&'a Description]) -> Vec<&'a Description> {
    let mut ordered: Vec<&'a Description> = Vec::with_capacity(entries.len());
    let mut chained: Vec<(&'a str, *const Description)> = Vec::new();
    for &entry in entries {
        let insert_at = entry.meta.after.as_deref().and_then(|anchor| {
            let pos = chained
                .iter()
                .find(|(a, _)| *a == anchor)
                .and_then(|(_, ptr)| ordered.iter().position(|d| std::ptr::eq(*d, *ptr)))
                .or_else(|| {
                    ordered
                        .iter()
                        .position(|d| !matches!(d.kind, EntryKind::Separator) && d.meta.id == anchor)
                });
            pos.map(|i| (anchor, i + 1))
        });
        if let Some((anchor, index)) = insert_at {
            ordered.insert(index, entry);
            chained.retain(|(a, _)| *a != anchor);
            chained.push((anchor, entry as *const Description));
        } else {
            ordered.push(entry);
        }
    }
    ordered
}

#[doc(hidden)] pub fn plan_command(
    d: &Description,
    ancestors_enabled: bool,
    commands: &mut CommandTable,
) -> Option<EntryPlan> {
    let effective_enabled = ancestors_enabled && d.meta.enabled;
    let command_id = commands.alloc(d.meta.id.clone(), effective_enabled, d.meta.checked)?;
    let key = d.meta.equivalent.as_ref().and_then(UiKeyEquivalent::from_shortcut);
    Some(EntryPlan::Command {
        command_id,
        title: crate::popup_menu::format_title_with_badge(&d.meta.title, d.meta.badge.as_deref()).into_owned(),
        key,
        wants_priority_over_system: !d.meta.keys_first,
        validation: ValidationState {
            enabled: effective_enabled,
            checked: d.meta.checked,
        },
    })
}

/// Converts a slice of sibling `Description`s into non-empty separator-delimited inline sections.
/// Leading, trailing, and consecutive separators are collapsed cleanly.
#[doc(hidden)] pub fn plan_sections(
    entries: &[&Description],
    ancestors_enabled: bool,
    commands: &mut CommandTable,
) -> Vec<Vec<EntryPlan>> {
    // Depth 1: root (0) -> top-level menu (1) -> children (2..=MAX_SUBMENU_DEPTH).
    plan_sections_depth(entries, ancestors_enabled, 1, commands)
}

fn plan_sections_depth(
    entries: &[&Description],
    ancestors_enabled: bool,
    depth: usize,
    commands: &mut CommandTable,
) -> Vec<Vec<EntryPlan>> {
    let ordered = order_entries(entries);
    let mut sections: Vec<Vec<EntryPlan>> = Vec::new();
    let mut current: Vec<EntryPlan> = Vec::new();
    for d in ordered {
        match &d.kind {
            EntryKind::Separator => {
                if !current.is_empty() {
                    sections.push(std::mem::take(&mut current));
                }
            }
            EntryKind::Action => {
                if let Some(cmd) = plan_command(d, ancestors_enabled, commands) {
                    current.push(cmd);
                }
            }
            EntryKind::Submenu(children) => {
                let effective_enabled = ancestors_enabled && d.meta.enabled;
                let child_sections = if depth < super::MAX_SUBMENU_DEPTH {
                    let child_refs: Vec<&Description> = children.iter().collect();
                    plan_sections_depth(&child_refs, effective_enabled, depth + 1, commands)
                } else {
                    Vec::new()
                };
                current.push(EntryPlan::Submenu {
                    title: crate::popup_menu::format_title_with_badge(&d.meta.title, d.meta.badge.as_deref()).into_owned(),
                    sections: child_sections,
                });
            }
        }
    }
    if !current.is_empty() {
        sections.push(current);
    }
    sections
}

/// Plans an iOS / iPadOS menu tree from `descriptions`, omitting macOS-only `Location::Dock`
/// entries and titling named top-level menus with `label_menu(name)`.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn plan_menu(
    descriptions: &[Description],
    label_menu: impl Fn(&str) -> String,
) -> MenuPlan {
    plan_menu_dyn(descriptions, &label_menu)
}

#[doc(hidden)] pub fn plan_menu_dyn(descriptions: &[Description], label_menu: &dyn Fn(&str) -> String) -> MenuPlan {
    let mut about_desc: Option<&Description> = None;
    let mut app_items: Vec<&Description> = Vec::new();
    let mut named_groups: Vec<(&str, Vec<&Description>)> = Vec::new();

    for d in descriptions {
        match &d.meta.location {
            Location::Dock => {}
            Location::App => {
                if d.meta.replaces_about && about_desc.is_none() {
                    about_desc = Some(d);
                } else {
                    app_items.push(d);
                }
            }
            Location::Named(name) => {
                if let Some((_, list)) = named_groups.iter_mut().find(|(n, _)| *n == name.as_str())
                {
                    list.push(d);
                } else {
                    let pos = named_groups
                        .iter()
                        .position(|(n, _)| top_rank(n) > top_rank(name))
                        .unwrap_or(named_groups.len());
                    named_groups.insert(pos, (name.as_str(), vec![d]));
                }
            }
            _ => {}
        }
    }

    let mut commands = CommandTable::default();
    let about = about_desc.and_then(|d| plan_command(d, true, &mut commands));
    let app_sections = plan_sections(&app_items, true, &mut commands);
    let tops = named_groups
        .into_iter()
        .filter_map(|(name, items)| {
            let sections = plan_sections(&items, true, &mut commands);
            (!sections.is_empty()).then(|| TopMenuPlan {
                name: name.to_owned(),
                title: label_menu(name),
                system_identifier: system_menu_identifier(name),
                sections,
            })
        })
        .collect();

    MenuPlan {
        about,
        app_sections,
        tops,
        commands,
    }
}

// ── Active menu store (pure Rust state backing `UIMenuSystem.mainSystem`) ───────────────────

#[doc(hidden)] pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

/// Active menu tree + generation counter owned by the focused iOS [`MenuGuard`](super::MenuGuard).
#[derive(Default)]
#[doc(hidden)] pub struct MenuStore {
    #[doc(hidden)] pub generation: u64,
    #[doc(hidden)] pub owner: u64,
    #[doc(hidden)] pub plan: MenuPlan,
    #[doc(hidden)] pub sink: Option<Sink>,
}

impl MenuStore {
    #[doc(hidden)] pub fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
    }

    /// Returns `true` when `guard_id` is permitted to publish into this store.
    #[doc(hidden)] pub fn accepts_guard(&self, guard_id: u64) -> bool {
        self.owner == 0 || self.owner == guard_id
    }

    /// Commits a pre-built menu `plan` (or `None` to clear an empty snapshot) for `guard_id`.
    /// Callers build `plan` outside any mutex guarding `MenuStore` so user label callbacks never
    /// run while the store is locked.
    /// Returns `true` when `UIMenuSystem.mainSystem.setNeedsRebuild()` should be triggered.
    #[doc(hidden)] pub fn sync_plan(
        &mut self,
        guard_id: u64,
        plan: Option<MenuPlan>,
        sink: Sink,
    ) -> bool {
        if !self.accepts_guard(guard_id) {
            return false;
        }
        let Some(plan) = plan else {
            if self.owner == guard_id || !self.plan.is_empty() {
                self.bump_generation();
                self.owner = 0;
                self.plan = MenuPlan::default();
                self.sink = None;
                return true;
            }
            return false;
        };
        self.bump_generation();
        self.owner = guard_id;
        self.plan = plan;
        self.sink = Some(sink);
        true
    }

    /// Releases an existing different owner so `guard_id` can take over via `MenuGuard::claim`.
    /// Returns `true` when `guard_id` did not already own the store and should drain now.
    #[doc(hidden)] pub fn release_for_claim(&mut self, guard_id: u64) -> bool {
        if self.owner == guard_id {
            return false;
        }
        if self.owner != 0 {
            self.bump_generation();
            self.owner = 0;
            self.plan = MenuPlan::default();
            self.sink = None;
        }
        true
    }

    /// Clears the active menu when its owning guard drops. Returns `true` if a rebuild is needed.
    #[doc(hidden)] pub fn clear_owner(&mut self, guard_id: u64) -> bool {
        if self.owner != guard_id {
            return false;
        }
        self.bump_generation();
        self.owner = 0;
        self.plan = MenuPlan::default();
        self.sink = None;
        true
    }

    /// Returns a cloned `(generation, MenuPlan)` snapshot for `buildMenuWithBuilder:`.
    #[doc(hidden)] pub fn snapshot(&self) -> Option<(u64, MenuPlan)> {
        if self.owner == 0 || self.plan.is_empty() {
            return None;
        }
        Some((self.generation, self.plan.clone()))
    }

    /// Returns live validation state for `token`, or [`ValidationState::STALE`] when `token`
    /// belongs to an older generation, an unknown command, or a cleared menu.
    #[doc(hidden)] pub fn validate(&self, token: CommandToken) -> ValidationState {
        if self.owner == 0 || token.generation != self.generation {
            return ValidationState::STALE;
        }
        self.plan
            .commands
            .validation(token.command_id)
            .unwrap_or(ValidationState::STALE)
    }

    /// Whether UIKit should route `runeMenuCommand:` (and `validateCommand:`) to this responder.
    #[doc(hidden)] pub fn can_perform(&self, token: Option<CommandToken>) -> bool {
        if self.owner == 0 || self.plan.commands.is_empty() {
            return false;
        }
        match token {
            Some(tok) => {
                tok.generation == self.generation
                    && self.plan.commands.validation(tok.command_id).is_some()
            }
            None => true,
        }
    }

    /// Resolves `token` to `(sink, item_id)` for action dispatch, rejecting stale generations,
    /// unknown ids, and disabled items.
    #[doc(hidden)] pub fn resolve_dispatch(&self, token: CommandToken) -> Option<(Sink, String)> {
        if self.owner == 0 || token.generation != self.generation {
            return None;
        }
        let id = self.plan.commands.lookup_action(token.command_id)?;
        let sink = self.sink.clone()?;
        Some((sink, id.to_owned()))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn generation(&self) -> u64 {
        self.generation
    }
}

/// Synchronizes `guard_id`'s validated menu snapshot into a mutex-protected [`MenuStore`],
/// building the [`MenuPlan`] (and invoking `label_menu`) BEFORE locking `store` for commit so
/// reentrant UIKit validation or menu queries can never deadlock.
#[doc(hidden)] pub fn sync_store(
    store: &Mutex<MenuStore>,
    guard_id: u64,
    descriptions: &[Description],
    label_menu: &dyn Fn(&str) -> String,
    sink: Sink,
) -> bool {
    if !crate::sync::lock_unpoisoned(store).accepts_guard(guard_id) {
        return false;
    }
    let plan = (!descriptions.is_empty()).then(|| plan_menu_dyn(descriptions, label_menu));
    crate::sync::lock_unpoisoned(store).sync_plan(guard_id, plan, sink)
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub static ACTIVE: Mutex<MenuStore> = Mutex::new(MenuStore {
    generation: 0,
    owner: 0,
    plan: MenuPlan {
        about: None,
        app_sections: Vec::new(),
        tops: Vec::new(),
        commands: CommandTable { entries: Vec::new() },
    },
    sink: None,
});

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn sync_guard(
    guard_id: u64,
    descriptions: &[Description],
    sink: Sink,
) -> Result<(), MenuError> {
    let label_menu = |name: &str| crate::labels::label(crate::Label::Menu(name));
    let changed = sync_store(&ACTIVE, guard_id, descriptions, &label_menu, sink);
    if changed {
        uikit::request_rebuild();
    }
    Ok(())
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn release_for_claim(guard_id: u64) -> bool {
    crate::sync::lock_unpoisoned(&ACTIVE).release_for_claim(guard_id)
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn clear_guard(guard_id: u64) {
    let changed = crate::sync::lock_unpoisoned(&ACTIVE).clear_owner(guard_id);
    if changed {
        uikit::request_rebuild();
    }
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn snapshot_active() -> Option<(u64, MenuPlan)> {
    crate::sync::lock_unpoisoned(&ACTIVE).snapshot()
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn validate_token(token: CommandToken) -> ValidationState {
    crate::sync::lock_unpoisoned(&ACTIVE).validate(token)
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn can_perform_token(token: Option<CommandToken>) -> bool {
    crate::sync::lock_unpoisoned(&ACTIVE).can_perform(token)
}

#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn resolve_token(token: CommandToken) -> Option<(Sink, String)> {
    crate::sync::lock_unpoisoned(&ACTIVE).resolve_dispatch(token)
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod key_input;
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod uikit;

#[cfg(target_os = "ios")]
#[doc(hidden)] pub use uikit::{
    build_menu_with_builder, can_perform_menu_command, handle_perform_command,
    handle_validate_command, register_view_methods, request_rebuild,
};
