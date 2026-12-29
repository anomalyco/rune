//! iOS native edit menu (`UIEditMenuInteraction` on iOS 16+ with `UIMenuController` fallback on
//! iOS 15), presenting standard editing actions (Cut / Copy / Paste / Select All / Undo / Redo)
//! and full Rune `PopupMenu` trees (`El::field_menu` and `El::selection_menu` / selectable text)
//! anchored at the active selection rect.
//!
//! Pure action availability, `PopupMenu` -> `EditMenuPlan` planning, anchor-rect computation, and
//! state transitions compile on every target so host unit tests verify every edit-menu path
//! without a device or simulator.

use std::collections::HashSet;
use std::sync::Arc;

use crate::machine::Effects;
use crate::runtime::selection::touch_ui::TouchSelectionSnapshot;
use crate::{PopupEntry, PopupMenu};

use super::context_menu::ItemAttributes;
use super::edit_actions::EditAction;

/// `UIEditMenuArrowDirectionDown` (`NSInteger` = 2, iOS 16+): points the menu arrow down toward
/// the selection so UIKit prefers presenting the edit menu above it when space permits.
pub(crate) const UI_EDIT_MENU_ARROW_DIRECTION_DOWN: isize = 2;

/// Bitmask of enabled standard editing actions for the iOS edit menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct EditMenuActions(pub(crate) u32);

impl EditMenuActions {
    pub(crate) const NONE: Self = Self(0);
    pub(crate) const CUT: u32 = 1 << 0;
    pub(crate) const COPY: u32 = 1 << 1;
    pub(crate) const PASTE: u32 = 1 << 2;
    pub(crate) const SELECT_ALL: u32 = 1 << 3;
    pub(crate) const UNDO: u32 = 1 << 4;
    pub(crate) const REDO: u32 = 1 << 5;

    #[inline]
    pub(crate) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub(crate) const fn contains(self, bit: u32) -> bool {
        (self.0 & bit) != 0
    }

    /// Builds an [`EditMenuActions`] bitmask from live `can_perform_edit_action` flags.
    pub(crate) const fn from_flags(
        can_cut: bool,
        can_copy: bool,
        can_paste: bool,
        can_select_all: bool,
        can_undo: bool,
        can_redo: bool,
    ) -> Self {
        let mut bits = 0u32;
        if can_cut { bits |= Self::CUT; }
        if can_copy { bits |= Self::COPY; }
        if can_paste { bits |= Self::PASTE; }
        if can_select_all { bits |= Self::SELECT_ALL; }
        if can_undo { bits |= Self::UNDO; }
        if can_redo { bits |= Self::REDO; }
        Self(bits)
    }

    /// Extracts standard iOS edit-menu actions from a Rune text `PopupMenu` (returned by
    /// `RuntimeCore::take_text_menu`), suppressing Select All when `can_select_all` is false.
    #[cfg(test)]
    pub(crate) fn from_popup_menu(menu: &PopupMenu, can_select_all: bool) -> Self {
        let mut bits = 0u32;
        if menu.find("cut").is_some_and(|i| i.is_enabled()) {
            bits |= Self::CUT;
        }
        if menu.find("copy").is_some_and(|i| i.is_enabled()) {
            bits |= Self::COPY;
        }
        if menu.find("paste").is_some_and(|i| i.is_enabled()) {
            bits |= Self::PASTE;
        }
        if can_select_all && menu.find("select-all").is_some_and(|i| i.is_enabled()) {
            bits |= Self::SELECT_ALL;
        }
        Self(bits)
    }

    /// Returns enabled [`EditAction`]s in standard iOS edit-menu order.
    pub(crate) fn ordered_actions(self) -> Vec<EditAction> {
        let mut out = Vec::with_capacity(6);
        if self.contains(Self::CUT) { out.push(EditAction::Cut); }
        if self.contains(Self::COPY) { out.push(EditAction::Copy); }
        if self.contains(Self::PASTE) { out.push(EditAction::Paste); }
        if self.contains(Self::SELECT_ALL) { out.push(EditAction::SelectAll); }
        if self.contains(Self::UNDO) { out.push(EditAction::Undo); }
        if self.contains(Self::REDO) { out.push(EditAction::Redo); }
        out
    }

    /// Maps an [`EditAction`] to its corresponding Rune `PopupMenu` item id (if any).
    pub(crate) const fn popup_item_id(action: EditAction) -> Option<&'static str> {
        match action {
            EditAction::Cut => Some("cut"),
            EditAction::Copy => Some("copy"),
            EditAction::Paste => Some("paste"),
            EditAction::SelectAll => Some("select-all"),
            EditAction::Undo | EditAction::Redo => None,
        }
    }
}

/// One planned action or nested submenu in a `PopupMenu`-backed iOS edit menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditMenuNode {
    Action {
        id: String,
        title: String,
        symbol: Option<String>,
        attributes: ItemAttributes,
    },
    Submenu {
        title: String,
        enabled: bool,
        sections: Vec<Vec<EditMenuNode>>,
    },
}

/// Complete planned UIKit `UIMenu` tree built from a Rune `PopupMenu` for `UIEditMenuInteraction`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EditMenuPlan {
    pub(crate) sections: Vec<Vec<EditMenuNode>>,
}

fn plan_edit_sections(
    menu: &PopupMenu,
    can_select_all: bool,
    ancestors_enabled: bool,
) -> Vec<Vec<EditMenuNode>> {
    let mut sections: Vec<Vec<EditMenuNode>> = Vec::new();
    let mut current: Vec<EditMenuNode> = Vec::new();
    for entry in menu.entries() {
        match entry {
            PopupEntry::Separator => {
                if !current.is_empty() {
                    sections.push(std::mem::take(&mut current));
                }
            }
            PopupEntry::Item(item) => {
                let id = item.id();
                if id == "select-all" && !can_select_all {
                    continue;
                }
                // Standard editing items that are disabled (such as Cut/Copy on a collapsed caret)
                // stay omitted from the horizontal iOS edit bar, matching UIKit's native bar.
                if matches!(id, "cut" | "copy" | "paste" | "select-all") && !item.is_enabled() {
                    continue;
                }
                let effective_enabled = ancestors_enabled && item.is_enabled();
                let symbol = item
                    .symbol_name()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let title =
                    crate::popup_menu::format_title_with_badge(item.title(), item.badge_text())
                        .into_owned();
                current.push(EditMenuNode::Action {
                    id: id.to_owned(),
                    title,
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
                let child_sections =
                    plan_edit_sections(child_menu, can_select_all, effective_enabled);
                if !child_sections.is_empty() {
                    current.push(EditMenuNode::Submenu {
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

impl EditMenuPlan {
    /// Plans a UIKit `UIMenu` tree from `menu`, returning `None` when validation fails or no
    /// visible items remain.
    pub(crate) fn from_popup_menu(menu: &PopupMenu, can_select_all: bool) -> Option<Self> {
        let mut ids = HashSet::new();
        if menu.validate(&mut ids).is_err() {
            return None;
        }
        let sections = plan_edit_sections(menu, can_select_all, true);
        if sections.is_empty() {
            return None;
        }
        Some(Self { sections })
    }
}

/// Content shown in the iOS native edit menu: either standard responder actions (e.g.
/// three-finger tap Undo/Redo bar) or a planned Rune `PopupMenu` tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EditMenuContent {
    Standard(EditMenuActions),
    Popup(Arc<EditMenuPlan>),
}

impl Default for EditMenuContent {
    fn default() -> Self {
        Self::Standard(EditMenuActions::NONE)
    }
}

impl EditMenuContent {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        match self {
            Self::Standard(actions) => actions.is_empty(),
            Self::Popup(plan) => plan.sections.is_empty(),
        }
    }

    #[cfg_attr(not(target_os = "ios"), allow(dead_code))]
    pub(crate) fn from_popup_menu(menu: &PopupMenu, can_select_all: bool) -> Self {
        match EditMenuPlan::from_popup_menu(menu, can_select_all) {
            Some(plan) => Self::Popup(Arc::new(plan)),
            None => Self::Standard(EditMenuActions::NONE),
        }
    }
}

/// Computes `(target_rect [x, y, w, h], source_point (x, y))` in view points for anchoring
/// `UIEditMenuInteraction` above the active selection or caret.
pub(crate) fn anchor_for_selection(
    snapshot: Option<&TouchSelectionSnapshot>,
    caret_rect: [f32; 4],
    viewport: (f32, f32),
) -> ([f32; 4], (f32, f32)) {
    let raw = if let Some(s) = snapshot
        && (s.content_rect[2] > s.content_rect[0] || s.content_rect[3] > s.content_rect[1])
    {
        [
            s.content_rect[0],
            s.content_rect[1],
            (s.content_rect[2] - s.content_rect[0]).max(2.0),
            (s.content_rect[3] - s.content_rect[1]).max(18.0),
        ]
    } else if let Some(s) = snapshot
        && s.start.visible
    {
        [
            s.start.x,
            s.start.top,
            2.0,
            (s.start.bottom - s.start.top).max(18.0),
        ]
    } else {
        let x = if caret_rect[0].is_finite() { caret_rect[0] } else { 0.0 };
        let y = if caret_rect[1].is_finite() { caret_rect[1] } else { 0.0 };
        let w = if caret_rect[2].is_finite() && caret_rect[2] > 0.0 {
            caret_rect[2]
        } else {
            2.0
        };
        let h = if caret_rect[3].is_finite() && caret_rect[3] > 0.0 {
            caret_rect[3]
        } else {
            18.0
        };
        [x, y, w, h]
    };

    let max_x = if viewport.0.is_finite() && viewport.0 > 0.0 {
        viewport.0
    } else {
        raw[0] + raw[2]
    };
    let max_y = if viewport.1.is_finite() && viewport.1 > 0.0 {
        viewport.1
    } else {
        raw[1] + raw[3]
    };

    let x0 = raw[0].clamp(0.0, max_x);
    let y0 = raw[1].clamp(0.0, max_y);
    let x1 = (raw[0] + raw[2]).clamp(x0, max_x);
    let y1 = (raw[1] + raw[3]).clamp(y0, max_y);
    let target_rect = [x0, y0, (x1 - x0).max(2.0), (y1 - y0).max(18.0)];
    let source_point = (x0 + (x1 - x0) * 0.5, y0);
    (target_rect, source_point)
}

#[inline]
fn rect_moved(a: [f32; 4], b: [f32; 4]) -> bool {
    (a[0] - b[0]).abs() > 1.0
        || (a[1] - b[1]).abs() > 1.0
        || (a[2] - b[2]).abs() > 1.0
        || (a[3] - b[3]).abs() > 1.0
}

/// Explicit visibility state of the iOS native edit menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum EditMenuPhase {
    #[default]
    Hidden,
    Visible {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
        has_pending_popup: bool,
    },
}

/// State wrapper for one `RuneView`'s edit menu.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct EditMenuState {
    pub(crate) phase: EditMenuPhase,
}

/// Input events routed into [`EditMenuState`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EditMenuEvent {
    /// Request to present (or refresh) the edit menu at `(target_rect, source_point)`.
    Show {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
        has_pending_popup: bool,
    },
    /// Toggle visibility (e.g. three-finger tap): dismiss if open, otherwise show.
    Toggle {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
    },
    /// Post-frame sync for a `Standard` edit menu: dismiss if actions disappeared, re-present if
    /// content changed, or reposition if selection scrolled.
    Sync {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
    },
    /// Post-frame sync for a `Popup`-backed edit menu: preserves the open popup's content while
    /// `popup_still_open` is true (repositioning on `rect_moved`), or dismisses if the runtime's
    /// front text menu ended.
    SyncPopup {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        popup_still_open: bool,
    },
    /// Programmatically hide (handle drag began, typing started, backgrounded, or detached).
    Hide,
    /// UIKit notified us via `willDismissMenuForConfiguration:animator:` that the menu closed.
    UiKitDismissed,
    /// User tapped a standard responder action inside a `Standard` edit menu.
    ActionPicked(EditAction),
    /// User tapped a planned `PopupMenu` item by its Rune `PopupItem::id`.
    PopupItemPicked(String),
}

/// Declarative side effects emitted by [`step_edit_menu`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EditMenuEffect {
    /// Present `UIEditMenuInteraction` with `content` anchored at `(target_rect, source_point)`.
    Present {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
    },
    /// Reposition an already-visible `UIEditMenuInteraction` (`updateVisibleMenuPositionAnimated:`).
    UpdatePosition {
        target_rect: [f32; 4],
        source_point: (f32, f32),
        content: EditMenuContent,
    },
    /// Dismiss the currently visible `UIEditMenuInteraction`.
    Dismiss,
    /// Resolve Rune's open `text_menu` popup request (`Some(id)` / `None` on cancel).
    ResolvePopup(Option<String>),
    /// Dispatch an [`EditAction`] directly via S3's `perform_edit_action`.
    DispatchAction(EditAction),
}

impl EditMenuState {
    #[inline]
    pub(crate) fn is_visible(&self) -> bool {
        matches!(self.phase, EditMenuPhase::Visible { .. })
    }

    #[inline]
    pub(crate) fn has_pending_popup(&self) -> bool {
        matches!(
            self.phase,
            EditMenuPhase::Visible {
                has_pending_popup: true,
                ..
            }
        )
    }
}

/// Pure transition function for the iOS native edit menu.
pub(crate) fn step_edit_menu(
    state: &mut EditMenuState,
    event: EditMenuEvent,
) -> Effects<EditMenuEffect> {
    let mut effects = Effects::none();
    match event {
        EditMenuEvent::Show {
            target_rect,
            source_point,
            content,
            has_pending_popup,
        } => {
            if content.is_empty() {
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                if let EditMenuPhase::Visible {
                    has_pending_popup: prev_popup,
                    ..
                } = state.phase
                {
                    state.phase = EditMenuPhase::Hidden;
                    if prev_popup {
                        effects.push(EditMenuEffect::ResolvePopup(None));
                    }
                    effects.push(EditMenuEffect::Dismiss);
                }
                return effects;
            }
            if let EditMenuPhase::Visible {
                has_pending_popup: prev_popup,
                ..
            } = state.phase
                && prev_popup
                && !has_pending_popup
            {
                effects.push(EditMenuEffect::ResolvePopup(None));
            }
            state.phase = EditMenuPhase::Visible {
                target_rect,
                source_point,
                content: content.clone(),
                has_pending_popup,
            };
            effects.push(EditMenuEffect::Present {
                target_rect,
                source_point,
                content,
            });
        }
        EditMenuEvent::Toggle {
            target_rect,
            source_point,
            content,
        } => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
            } else if !content.is_empty() {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    content: content.clone(),
                    has_pending_popup: false,
                };
                effects.push(EditMenuEffect::Present {
                    target_rect,
                    source_point,
                    content,
                });
            }
        }
        EditMenuEvent::Sync {
            target_rect,
            source_point,
            content,
        } => {
            let EditMenuPhase::Visible {
                target_rect: prev_rect,
                content: ref prev_content,
                has_pending_popup,
                ..
            } = state.phase
            else {
                return effects;
            };
            if content.is_empty() {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
                return effects;
            }
            if content != *prev_content {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    content: content.clone(),
                    has_pending_popup,
                };
                effects.push(EditMenuEffect::Present {
                    target_rect,
                    source_point,
                    content,
                });
            } else if rect_moved(prev_rect, target_rect) {
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    content: content.clone(),
                    has_pending_popup,
                };
                effects.push(EditMenuEffect::UpdatePosition {
                    target_rect,
                    source_point,
                    content,
                });
            }
        }
        EditMenuEvent::SyncPopup {
            target_rect,
            source_point,
            popup_still_open,
        } => {
            let EditMenuPhase::Visible {
                target_rect: prev_rect,
                content: ref prev_content,
                has_pending_popup: true,
                ..
            } = state.phase
            else {
                return effects;
            };
            if !popup_still_open {
                state.phase = EditMenuPhase::Hidden;
                effects.push(EditMenuEffect::Dismiss);
                return effects;
            }
            if rect_moved(prev_rect, target_rect) {
                let content = prev_content.clone();
                state.phase = EditMenuPhase::Visible {
                    target_rect,
                    source_point,
                    content: content.clone(),
                    has_pending_popup: true,
                };
                effects.push(EditMenuEffect::UpdatePosition {
                    target_rect,
                    source_point,
                    content,
                });
            }
        }
        EditMenuEvent::Hide => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::Dismiss);
            }
        }
        EditMenuEvent::UiKitDismissed => {
            if let EditMenuPhase::Visible {
                has_pending_popup, ..
            } = state.phase
            {
                state.phase = EditMenuPhase::Hidden;
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
            }
        }
        EditMenuEvent::ActionPicked(action) => {
            let has_pending_popup = state.has_pending_popup();
            state.phase = EditMenuPhase::Hidden;
            if has_pending_popup && let Some(id) = EditMenuActions::popup_item_id(action) {
                effects.push(EditMenuEffect::ResolvePopup(Some(id.to_owned())));
            } else {
                if has_pending_popup {
                    effects.push(EditMenuEffect::ResolvePopup(None));
                }
                effects.push(EditMenuEffect::DispatchAction(action));
            }
        }
        EditMenuEvent::PopupItemPicked(id) => {
            let has_pending_popup = state.has_pending_popup();
            state.phase = EditMenuPhase::Hidden;
            if has_pending_popup {
                effects.push(EditMenuEffect::ResolvePopup(Some(id)));
            }
        }
    }
    effects
}

/// Whether an Objective-C `UICommand` / `UIAction` selector name identifies UIKit's public
/// Writing Tools responder action (`UIResponderStandardEditActions.showWritingTools:`).
#[inline]
pub(crate) fn is_writing_tools_selector(name: &str) -> bool {
    name == "showWritingTools:"
}

/// Whether a `UIMenu.identifier` string identifies UIKit's Writing Tools menu container.
#[inline]
pub(crate) fn is_writing_tools_menu_identifier(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower == "com.apple.menu.writing-tools"
        || lower.ends_with(".writing-tools")
        || lower.ends_with(".writingtools")
}

/// Whether a `Standard` edit menu should append UIKit's suggested Writing Tools actions when
/// Writing Tools is enabled (skips the three-finger tap Undo/Redo bar).
#[inline]
pub(crate) const fn standard_menu_allows_writing_tools(
    actions: EditMenuActions,
    writing_tools_enabled: bool,
) -> bool {
    writing_tools_enabled && (actions.0 & !(EditMenuActions::UNDO | EditMenuActions::REDO)) != 0
}

// ── UIKit `UIEditMenuInteraction` (iOS 16+) with iOS 15 `UIMenuController` fallback ─────────

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod suggested;
#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod uikit;

#[cfg(target_os = "ios")]
pub(in crate::platform::ios) use uikit::EditMenuHost;