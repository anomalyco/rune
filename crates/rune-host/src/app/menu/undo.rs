//! Process-wide and per-`NSView` state backing macOS `Edit > Undo` / `Edit > Redo`
//! `validateMenuItem:` resolution.

#![forbid(unsafe_code)]

use std::sync::Mutex;

use rune_el::StandardUndoState;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ViewUndoEntry {
    text_history: Option<(bool, bool)>,
    window_override: Option<StandardUndoState>,
}

static APP_UNDO_STATE: Mutex<Option<StandardUndoState>> = Mutex::new(None);
static VIEW_UNDO_STATES: Mutex<Vec<(usize, ViewUndoEntry)>> = Mutex::new(Vec::new());

/// Sets the app-wide fallback [`StandardUndoState`] used when no editable text field is focused
/// and the key window has no per-window `Tx::set_standard_undo_state` override.
#[doc(hidden)]
pub fn set_app_standard_undo_state(state: Option<StandardUndoState>) {
    let mut guard = APP_UNDO_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let prev = std::mem::replace(&mut *guard, state);
    drop(guard);
    drop(prev);
}

/// Updates the synced `(text_history, window_override)` for the native `NSView` at `view_addr`.
/// Removes the entry when both are `None` so idle or destroyed views retain nothing.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)]
pub fn set_view_standard_undo_state(
    view_addr: usize,
    text_history: Option<(bool, bool)>,
    window_override: Option<&StandardUndoState>,
) {
    let mut guard = VIEW_UNDO_STATES.lock().unwrap_or_else(|e| e.into_inner());
    let pos = guard.iter().position(|(addr, _)| *addr == view_addr);
    if text_history.is_none() && window_override.is_none() {
        let removed = pos.map(|i| guard.swap_remove(i));
        drop(guard);
        drop(removed);
        return;
    }
    if let Some(i) = pos {
        let entry = &mut guard[i].1;
        if entry.text_history == text_history && entry.window_override.as_ref() == window_override {
            return;
        }
        entry.text_history = text_history;
        if entry.window_override.as_ref() != window_override {
            entry.window_override = window_override.cloned();
        }
    } else {
        guard.push((
            view_addr,
            ViewUndoEntry {
                text_history,
                window_override: window_override.cloned(),
            },
        ));
    }
}

/// Pure precedence resolver for a standard `Undo` (`!is_redo`) or `Redo` (`is_redo`) menu item:
/// focused editable text field > per-window `Tx` override > `AppHandle` fallback > default
/// (enabled with `default_title`).
#[doc(hidden)]
pub fn resolve_standard_undo(
    is_redo: bool,
    text_history: Option<(bool, bool)>,
    window_override: Option<&StandardUndoState>,
    app_override: Option<&StandardUndoState>,
    default_title: &str,
) -> (bool, String) {
    if let Some((can_undo, can_redo)) = text_history {
        return (if is_redo { can_redo } else { can_undo }, default_title.to_owned());
    }
    if let Some(state) = window_override.or(app_override) {
        let item = if is_redo { state.redo() } else { state.undo() };
        return (item.is_enabled(), item.title().unwrap_or(default_title).to_owned());
    }
    (true, default_title.to_owned())
}

/// Resolves `(enabled, title)` for `view_addr` against the synced per-view and app-wide state.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)]
pub fn resolve_for_view(view_addr: usize, is_redo: bool, default_title: &str) -> (bool, String) {
    let view_entry = {
        let guard = VIEW_UNDO_STATES.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().find(|(addr, _)| *addr == view_addr).map(|(_, e)| e.clone())
    };
    let app_state = {
        let guard = APP_UNDO_STATE.lock().unwrap_or_else(|e| e.into_inner());
        guard.clone()
    };
    resolve_standard_undo(
        is_redo,
        view_entry.as_ref().and_then(|e| e.text_history),
        view_entry.as_ref().and_then(|e| e.window_override.as_ref()),
        app_state.as_ref(),
        default_title,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_el::StandardUndoItem;

    #[test]
    fn precedence_text_then_window_then_app_then_default() {
        let app = StandardUndoState::new(
            StandardUndoItem::enabled_with_title("Undo App"),
            StandardUndoItem::disabled(),
        );
        let win = StandardUndoState::new(
            StandardUndoItem::enabled_with_title("Undo Move"),
            StandardUndoItem::enabled_with_title("Redo Move"),
        );

        // Legacy default when nothing is set.
        assert_eq!(resolve_standard_undo(false, None, None, None, "Undo"), (true, "Undo".into()));
        assert_eq!(resolve_standard_undo(true, None, None, None, "Redo"), (true, "Redo".into()));

        // App-wide fallback.
        assert_eq!(
            resolve_standard_undo(false, None, None, Some(&app), "Undo"),
            (true, "Undo App".into()),
        );
        assert_eq!(
            resolve_standard_undo(true, None, None, Some(&app), "Redo"),
            (false, "Redo".into()),
        );

        // Per-window override beats app-wide fallback.
        assert_eq!(
            resolve_standard_undo(false, None, Some(&win), Some(&app), "Undo"),
            (true, "Undo Move".into()),
        );
        assert_eq!(
            resolve_standard_undo(true, None, Some(&win), Some(&app), "Redo"),
            (true, "Redo Move".into()),
        );

        // Focused editable text field beats both and restores default labels.
        assert_eq!(
            resolve_standard_undo(false, Some((true, false)), Some(&win), Some(&app), "Undo"),
            (true, "Undo".into()),
        );
        assert_eq!(
            resolve_standard_undo(true, Some((true, false)), Some(&win), Some(&app), "Redo"),
            (false, "Redo".into()),
        );

        // Editable secure field disables both with default labels.
        assert_eq!(
            resolve_standard_undo(false, Some((false, false)), Some(&win), Some(&app), "Undo"),
            (false, "Undo".into()),
        );
        assert_eq!(
            resolve_standard_undo(true, Some((false, false)), Some(&win), Some(&app), "Redo"),
            (false, "Redo".into()),
        );
    }
}
