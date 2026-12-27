//! Pure-Rust iOS `UIContextMenuInteraction` planner, preview-geometry sanitizer, and
//! generation-guarded session registry.
//!
//! Compiled on every platform so `PopupMenu` -> UIKit `UIMenu`/`UIAction` planning (inline
//! separator sections, nested submenus, disabled cascading, destructive/disabled/checked
//! `UIMenuElementAttributes`/`UIMenuElementState`, SF Symbol filtering), rounded `UITargetedPreview`
//! geometry clamping, and stale-generation / disabled-item rejection are unit-tested off-device.

use crate::{PopupEntry, PopupMenu, SystemContextMenuTarget};

/// `UIMenuOptionsDisplayInline` (`1 << 0`): displays child items inline between native separators.
pub(crate) const UI_MENU_OPTIONS_DISPLAY_INLINE: usize = 1 << 0;

/// `UIMenuElementAttributesDisabled` (`1 << 0`): grays out and disables a `UIAction` / `UIMenu`.
pub(crate) const UI_MENU_ELEMENT_ATTRIBUTES_DISABLED: usize = 1 << 0;

/// `UIMenuElementAttributesDestructive` (`1 << 1`): renders a `UIAction` in destructive red.
pub(crate) const UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE: usize = 1 << 1;

/// `UIMenuElementStateOff` (`0`).
pub(crate) const UI_MENU_ELEMENT_STATE_OFF: isize = 0;

/// `UIMenuElementStateOn` (`1`).
pub(crate) const UI_MENU_ELEMENT_STATE_ON: isize = 1;

#[cfg(any(target_os = "ios", test))]
const _: () = {
    use crate::native_menu::ios::{
        UI_MENU_ELEMENT_ATTRIBUTES_DISABLED as NM_DISABLED,
        UI_MENU_ELEMENT_STATE_OFF as NM_OFF,
        UI_MENU_ELEMENT_STATE_ON as NM_ON,
        UI_MENU_OPTIONS_DISPLAY_INLINE as NM_INLINE,
    };
    assert!(UI_MENU_OPTIONS_DISPLAY_INLINE == NM_INLINE);
    assert!(UI_MENU_ELEMENT_ATTRIBUTES_DISABLED == NM_DISABLED);
    assert!(UI_MENU_ELEMENT_STATE_OFF == NM_OFF);
    assert!(UI_MENU_ELEMENT_STATE_ON == NM_ON);
};

const CONFIG_ID_PREFIX: &str = "rune-ctx:";

/// Encodes a menu session generation into the `NSString` identifier passed to
/// `+[UIContextMenuConfiguration configurationWithIdentifier:previewProvider:actionProvider:]`.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn format_config_identifier(generation: u64) -> String {
    format!("{CONFIG_ID_PREFIX}{generation}")
}

/// Decodes a `UIContextMenuConfiguration.identifier` produced by [`format_config_identifier`].
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn parse_config_identifier(raw: &str) -> Option<u64> {
    let digits = raw.strip_prefix(CONFIG_ID_PREFIX)?;
    let generation = digits.parse::<u64>().ok()?;
    (generation != 0).then_some(generation)
}

/// UIKit attribute and state flags computed from a [`crate::PopupItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ItemAttributes {
    pub enabled: bool,
    pub destructive: bool,
    pub checked: bool,
}

impl ItemAttributes {
    /// Returns the `UIMenuElementAttributes` bitmask for this item.
    #[inline]
    pub(crate) const fn uikit_attributes(self) -> usize {
        let mut attrs = 0usize;
        if !self.enabled {
            attrs |= UI_MENU_ELEMENT_ATTRIBUTES_DISABLED;
        }
        if self.destructive {
            attrs |= UI_MENU_ELEMENT_ATTRIBUTES_DESTRUCTIVE;
        }
        attrs
    }

    /// Returns the `UIMenuElementState` value for this item.
    #[inline]
    pub(crate) const fn uikit_state(self) -> isize {
        if self.checked {
            UI_MENU_ELEMENT_STATE_ON
        } else {
            UI_MENU_ELEMENT_STATE_OFF
        }
    }
}

/// One planned node in an iOS context `UIMenu` tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ContextMenuNode {
    Action {
        command_id: u32,
        title: String,
        badge: Option<String>,
        symbol: Option<String>,
        attributes: ItemAttributes,
    },
    Submenu {
        title: String,
        enabled: bool,
        sections: Vec<Vec<ContextMenuNode>>,
    },
}

/// Dense command entry mapping a UIKit `UIAction` command id back to its Rune item id and
/// effective enabled state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ContextCommandEntry {
    pub id: String,
    pub enabled: bool,
}

/// Sanitized rounded-rect bounds in `RuneView` logical points for `UITargetedPreview` /
/// `UIPreviewParameters.visiblePath`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PreviewGeometry {
    /// `[x, y, width, height]` in `RuneView` logical points.
    pub rect: [f32; 4],
    /// Corner radius clamped to `[0.0, min(width, height) * 0.5]`.
    pub corner_radius: f32,
}

impl PreviewGeometry {
    /// Validates and sanitizes raw element bounds and corner radius.
    pub(crate) fn sanitize(rect: [f32; 4], corner_radius: f32) -> Option<Self> {
        if !rect.into_iter().all(f32::is_finite) {
            return None;
        }
        let [x, y, w, h] = rect;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let max_r = (w.min(h) * 0.5).max(0.0);
        let clean_r = if corner_radius.is_finite() && corner_radius > 0.0 {
            corner_radius.min(max_r)
        } else {
            0.0
        };
        Some(Self {
            rect: [x, y, w, h],
            corner_radius: clean_r,
        })
    }

    /// Clamps the preview rect to `view`'s `[0..width, 0..height]` bounds so `visiblePath` stays
    /// strictly inside `RuneView`.
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(crate) fn clamp_to_bounds(self, view_width: f32, view_height: f32) -> Option<Self> {
        if !view_width.is_finite()
            || !view_height.is_finite()
            || view_width <= 0.0
            || view_height <= 0.0
        {
            return None;
        }
        let x0 = self.rect[0].clamp(0.0, view_width);
        let y0 = self.rect[1].clamp(0.0, view_height);
        let x1 = (self.rect[0] + self.rect[2]).clamp(0.0, view_width);
        let y1 = (self.rect[1] + self.rect[3]).clamp(0.0, view_height);
        Self::sanitize([x0, y0, x1 - x0, y1 - y0], self.corner_radius)
    }
}

/// Complete planned UIKit context menu for one hit target.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextMenuPlan {
    pub path: String,
    pub sections: Vec<Vec<ContextMenuNode>>,
    pub commands: Vec<ContextCommandEntry>,
    pub preview: PreviewGeometry,
}

fn plan_sections(
    menu: &PopupMenu,
    ancestors_enabled: bool,
    commands: &mut Vec<ContextCommandEntry>,
) -> Vec<Vec<ContextMenuNode>> {
    let mut sections: Vec<Vec<ContextMenuNode>> = Vec::new();
    let mut current: Vec<ContextMenuNode> = Vec::new();
    for entry in menu.entries() {
        match entry {
            PopupEntry::Separator => {
                if !current.is_empty() {
                    sections.push(std::mem::take(&mut current));
                }
            }
            PopupEntry::Item(item) => {
                let Ok(command_id) = u32::try_from(commands.len()) else {
                    continue;
                };
                let effective_enabled = ancestors_enabled && item.is_enabled();
                commands.push(ContextCommandEntry {
                    id: item.id().to_owned(),
                    enabled: effective_enabled,
                });
                let symbol = item
                    .symbol_name()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                current.push(ContextMenuNode::Action {
                    command_id,
                    title: item.title().to_owned(),
                    badge: item.badge_text().map(str::to_owned),
                    symbol,
                    attributes: ItemAttributes {
                        enabled: effective_enabled,
                        destructive: item.is_destructive(),
                        checked: item.is_checked(),
                    },
                });
            }
            PopupEntry::Submenu {
                title,
                menu: child_menu,
                enabled,
            } => {
                let effective_enabled = ancestors_enabled && *enabled;
                let child_sections = plan_sections(child_menu, effective_enabled, commands);
                if !child_sections.is_empty() {
                    current.push(ContextMenuNode::Submenu {
                        title: crate::popup_menu::format_title_with_badge(title, child_menu.badge_text()).into_owned(),
                        enabled: effective_enabled,
                        sections: child_sections,
                    });
                }
            }
            _ => {}
        }
    }
    if !current.is_empty() {
        sections.push(current);
    }
    sections
}

/// Plans a UIKit `UIMenu` tree and sanitized `UITargetedPreview` geometry from `target`, returning
/// `None` if preview bounds are invalid, item ids fail validation, or no visible actions remain.
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) fn plan_context_menu(target: &SystemContextMenuTarget) -> Option<ContextMenuPlan> {
    let preview = PreviewGeometry::sanitize(target.rect, target.corner_radius)?;
    let mut ids = std::collections::HashSet::new();
    if target.menu.validate(&mut ids).is_err() {
        return None;
    }
    let mut commands = Vec::new();
    let sections = plan_sections(&target.menu, true, &mut commands);
    if sections.is_empty() {
        return None;
    }
    Some(ContextMenuPlan {
        path: target.path.clone(),
        sections,
        commands,
        preview,
    })
}

struct ActiveSession {
    generation: u64,
    path: String,
    commands: Vec<ContextCommandEntry>,
    preview: PreviewGeometry,
    consumed: bool,
}

/// Monotonic generation-guarded session table owned by `RuneIosContextMenuDelegate`.
///
/// Rejects stale generations, disabled commands, out-of-range ids, and duplicate action triggers,
/// while keeping the active session alive across `willEndForConfiguration:` so a UIKit `UIAction`
/// handler fired during/after dismissal still resolves cleanly until replaced or torn down.
#[derive(Default)]
#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
pub(crate) struct ContextMenuRegistry {
    generation: u64,
    active: Option<ActiveSession>,
}

#[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
impl ContextMenuRegistry {
    fn next_generation(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.generation = 1;
        }
        self.generation
    }

    /// Starts a new context-menu session, invalidating any earlier session and returning its
    /// `(generation, configuration_identifier)`.
    pub(crate) fn begin(&mut self, plan: ContextMenuPlan) -> (u64, String) {
        let generation = self.next_generation();
        self.active = Some(ActiveSession {
            generation,
            path: plan.path,
            commands: plan.commands,
            preview: plan.preview,
            consumed: false,
        });
        (generation, format_config_identifier(generation))
    }

    /// Returns the sanitized [`PreviewGeometry`] for `configuration_identifier` when it matches
    /// the current active session.
    pub(crate) fn preview_for(&self, identifier: &str) -> Option<PreviewGeometry> {
        let generation = parse_config_identifier(identifier)?;
        let active = self.active.as_ref()?;
        (active.generation == generation).then_some(active.preview)
    }

    /// Resolves `(generation, command_id)` to `(element_path, action_id)` at most once per
    /// session, rejecting stale generations, disabled entries, and unknown command ids.
    pub(crate) fn resolve_action(
        &mut self,
        generation: u64,
        command_id: u32,
    ) -> Option<(String, String)> {
        let active = self.active.as_mut()?;
        if active.generation != generation || active.consumed {
            return None;
        }
        let idx = usize::try_from(command_id).ok()?;
        let entry = active.commands.get(idx)?;
        if !entry.enabled {
            return None;
        }
        active.consumed = true;
        Some((active.path.clone(), entry.id.clone()))
    }

    /// Invalidates all active and previous sessions (called on view teardown).
    pub(crate) fn clear(&mut self) {
        let _gen = self.next_generation();
        self.active = None;
    }
}