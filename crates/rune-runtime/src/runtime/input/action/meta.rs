//! Handler metadata for queued [`Action`]s: `Tx::live_only` eligibility, target paths, and
//! stall-warning names.

use super::*;

/// The handler an event goes to, when its `Tx::live_only` can keep the event from committing.
/// Events Rune does its own work for (focus, editing, pastes, file drops) always commit.
#[allow(dead_code)]
#[doc(hidden)] pub fn live_only_handler(action: &Action) -> Option<&'static str> {
    live_only_handler_for(action, false)
}

/// Like [`live_only_handler`], additionally returning `Some("on_ime")` when `app_ime` marks an
/// IME action as targeting [`App::on_ime`](crate::App::on_ime) rather than a focused text field.
#[doc(hidden)] pub fn live_only_handler_for(action: &Action, app_ime: bool) -> Option<&'static str> {
    Some(match action {
        Action::WindowFocus(_) => "on_window_focus",
        Action::AnimComplete { .. } => "on_anim_complete",
        Action::SequenceEnd(..) => "on_sequence_end",
        Action::DrawnLayout(..) => "on_drawn_layout_tx",
        Action::Visible(..) | Action::VisibleGone(..) => "on_visible",
        Action::Intersection(..) => "on_intersection",
        Action::Layout(..) => "on_layout_tx",
        Action::ScreenLayout(..) => "on_screen_layout",
        Action::LayoutBounds(..) => "on_layout_bounds",
        Action::PointerMove(..) => "on_pointer_move_local",
        Action::PointerLockMotion(..) => "pointer_lock",
        Action::Hover(_) => "on_hover",
        Action::HoverChange(..) => "on_hover_change",
        Action::PressingChange(..) => "on_pressing_change",
        Action::SelectionChange(..) => "on_selection_change",
        Action::Press(..) => "on_press",
        Action::DoublePress(..) => "on_double_press",
        Action::MiddlePress(..) => "on_middle_press",
        Action::ModifiedPress(..) => "on_press_with",
        Action::AnyPress(..) => "on_any_press",
        Action::PressWithin(..) => "on_press_within",
        Action::Link(..) => "on_link",
        Action::LinkSecondary(..) => "on_link_secondary",
        Action::LinkHover(..) => "on_link_hover",
        Action::TextHoverOffset(..) => "on_hover_offset",
        Action::SecondaryPress(..) => "on_secondary_press",
        Action::Drag(..) | Action::DragRepeat(..) => "on_drag",
        Action::DragStart(_) => "on_drag_start",
        Action::DragAction(..) => "on_drag_action",
        Action::DragEnd(..) => "on_drag_end",
        Action::LongPress(..) => "on_long_press",
        Action::LongPressDrag(..) => "on_long_press_drag",
        Action::EdgeDrag(..) => "on_edge_drag",
        Action::Key { .. }
        | Action::Keymap(
            crate::runtime::input::keymap::KeymapAction::Replay { .. }
                | crate::runtime::input::keymap::KeymapAction::HostedKey { .. },
        ) => "on_key",
        Action::Keymap(crate::runtime::input::keymap::KeymapAction::Dispatch(_)) => "on_action",
        Action::KeyUp(_) => "on_key_up",
        Action::Wheel(_)
        | Action::WheelRepost(_)
        | Action::Gesture(_, gesture_dispatch::Gesture::TouchWheel(_)) => "on_wheel",
        Action::Gesture(_, gesture_dispatch::Gesture::Magnify(_)) => "on_magnify",
        Action::Gesture(_, gesture_dispatch::Gesture::Rotate(_)) => "on_rotate",
        Action::Gesture(_, gesture_dispatch::Gesture::SmartMagnify(..)) => "on_smart_magnify",
        Action::Gesture(_, gesture_dispatch::Gesture::Button { .. }) => "on_button",
        Action::Touch(..) => "on_touch",
        Action::GestureArena(..) => "on_gesture_arena",
        Action::A11y(_, crate::runtime::semantic::A11yAct::Delegate(_)) => "on_a11y_action",
        Action::A11y(_, crate::runtime::semantic::A11yAct::DelegateText(_)) => "on_a11y_text_action",
        Action::A11y(_, crate::runtime::semantic::A11yAct::CustomAction(_)) => "a11y_action",
        Action::AppDrag(ev)
            if matches!(
                **ev,
                app_drag::AppDragAction::HoverMove { .. } | app_drag::AppDragAction::HoverLeave
            ) =>
        {
            "on_payload_hover"
        }
        Action::Ime(_) | Action::FinishIme { .. } if app_ime => "on_ime",
        Action::KeyboardEdit {
            target: app_ime::KeyboardTarget::App { .. },
            edit: app_ime::KeyboardEdit::Ime(_) | app_ime::KeyboardEdit::FinishComposition,
        }
        | Action::KeyboardClosed(app_ime::KeyboardTarget::App { .. }) => "on_ime",
        Action::FrameCaptured(..) => "a `capture_frame` callback",
        Action::AfterPresented(..) => "an `after_presented` callback",
        Action::SubtreeCapture(..) => "a `capture_subtree` callback",
        _ => return None,
    })
}

#[doc(hidden)] pub fn action_path(action: &Action) -> Option<&str> {
    match action {
        Action::PointerMove(path, _)
        | Action::PointerLockMotion(path, _)
        | Action::DrawnLayout(path, ..)
        | Action::Layout(path, _)
        | Action::ScreenLayout(path, _)
        | Action::LayoutBounds(path, ..)
        | Action::Hover(path)
        | Action::HoverChange(path, _)
        | Action::LinkHover(path, ..)
        | Action::TextHoverOffset(path, ..)
        | Action::Visible(path, _) | Action::VisibleGone(path, _)
        | Action::Intersection(path, _)
        | Action::PressingChange(path, ..)
        | Action::Drag(path, ..)
        | Action::DragRepeat(path, ..)
        | Action::DragStart(path)
        | Action::DragAction(path, _)
        | Action::DragEnd(path, _)
        | Action::LongPress(path, ..)
        | Action::LongPressDrag(path, _)
        | Action::EdgeDrag(path, _)
        | Action::AnyPress(path, ..)
        | Action::PressWithin(path, ..)
        | Action::SelectionChange(path, _) => Some(path.as_str()),
        Action::Press(path, ..)
        | Action::DoublePress(path, ..)
        | Action::MiddlePress(path, ..)
        | Action::ModifiedPress(path, ..)
        | Action::Link(path, ..)
        | Action::LinkSecondary(path, ..)
        | Action::SecondaryPress(path, ..) => Some(path),
        Action::Wheel(w) => w
            .chain
            .as_deref()
            .and_then(|c| c.first())
            .map(types::NodePath::as_str),
        Action::Gesture(chain, _) => chain.first().map(types::NodePath::as_str),
        Action::AnimComplete { path, .. } => path.as_deref(),
        Action::SequenceEnd(path, _) => Some(path.as_str()),
        Action::Touch(ev) => ev.path(),
        Action::GestureArena(ev) => Some(&ev.path),
        _ => None,
    }
}

/// The handler an action runs, for the stall warning.
#[cfg_attr(not(any(test, feature = "test-helpers")), allow(dead_code))]
#[doc(hidden)] pub fn handler_name(action: &Action) -> &'static str {
    handler_name_for(action, false)
}

/// Like [`handler_name`], additionally naming [`App::on_ime`](crate::App::on_ime) when `app_ime`
/// marks an IME action as targeting the app rather than a focused text field.
#[cfg_attr(not(any(debug_assertions, any(test, feature = "test-helpers"))), allow(dead_code))]
#[doc(hidden)] pub fn handler_name_for(action: &Action, app_ime: bool) -> &'static str {
    live_only_handler_for(action, app_ime).unwrap_or(match action {
        Action::Physical(..) => "on_key",
        Action::FocusControl(_) | Action::HoverFocus(_) | Action::Focus(..) | Action::Blur | Action::HostBlur(_) => {
            "a focus change"
        }
        Action::Dismiss(_) | Action::ScrimWheelDismiss(_) => "a modal's dismiss",
        Action::PrimaryRepost(_) => "a modal's primary repost",
        Action::SecondaryRepost { .. } => "a modal's secondary repost",
        Action::AtBottom(..) => "on_at_bottom",
        Action::ScrollSnap(..) => "on_scroll_snap",
        Action::GrowthSettled(..) => "on_growth_settled",
        Action::FarFromBottom(..) => "on_far_from_bottom",
        Action::NearTop(..) => "on_near_top",
        Action::VisibleRows(..) => "on_visible_rows",
        Action::FullyVisibleRows(..) => "on_fully_visible_rows",
        Action::VisibleRowsDetail(..) => "on_visible_rows_detail",
        Action::Files(_) => "on_drop_files",
        Action::AppDrag(_) => "on_payload_drop",
        Action::Ime(_)
        | Action::EditCommands(_)
        | Action::FinishIme { .. }
        | Action::KeyboardEdit { .. }
        | Action::KeyboardClosed(_) => "a text input's edit",
        Action::Paste(..) => "on_paste",
        Action::ClipboardRead(..) => "a `read_clipboard` callback",
        Action::PrimarySelectionRead(..) => "a `read_primary_selection` callback",
        Action::ClipboardFormats(..) => "a `clipboard_formats` callback",
        Action::ClipboardFormatRead(..) => "a `read_clipboard_format` callback",
        Action::DropFormatRead(..) => "a `read_drop_format` callback",
        Action::CopyImageDone(..) => "a `copy_image_then` callback",
        Action::FileDialog(..) => "a file dialog callback",
        Action::Shared(..) => "a `share` callback",
        Action::AuthSession(..) => "an `open_auth` callback",
        Action::UserPresence(..) => "a `request_user_presence` callback",
        Action::Payment(..) => "a `pay` callback",
        Action::UrlOpened(..) => "an `open_url_then` callback",
        Action::OpenWithDone(..) => "an `open_paths_with` callback",
        Action::Trashed(..) => "a `trash_paths` callback",
        Action::FrameLanded(_) => "an `on_frame_landed` callback",
        Action::FieldMenu(..) => "a field menu",
        Action::HandleDrag(..) => "a selection handle drag",
        Action::TextDrag(..) => "a text selection drag",
        Action::A11y(..) => "an accessibility action",
        Action::WindowFocus(_)
        | Action::DrawnLayout(..)
        | Action::Visible(..) | Action::VisibleGone(..)
        | Action::Intersection(..)
        | Action::Layout(..)
        | Action::ScreenLayout(..)
        | Action::LayoutBounds(..)
        | Action::PointerMove(..)
        | Action::PointerLockMotion(..)
        | Action::Hover(_)
        | Action::HoverChange(..)
        | Action::PressingChange(..)
        | Action::SelectionChange(..)
        | Action::Press(..)
        | Action::DoublePress(..)
        | Action::MiddlePress(..)
        | Action::ModifiedPress(..)
        | Action::AnimComplete { .. }
        | Action::SequenceEnd(..)
        | Action::AnyPress(..)
        | Action::PressWithin(..)
        | Action::Link(..)
        | Action::LinkSecondary(..)
        | Action::LinkHover(..)
        | Action::TextHoverOffset(..)
        | Action::SecondaryPress(..)
        | Action::Drag(..)
        | Action::DragRepeat(..)
        | Action::DragStart(_)
        | Action::DragAction(..)
        | Action::DragEnd(..)
        | Action::LongPress(..)
        | Action::LongPressDrag(..)
        | Action::EdgeDrag(..)
        | Action::Key { .. }
        | Action::KeyUp(_)
        | Action::Keymap(_)
        | Action::Wheel(_)
        | Action::WheelRepost(_)
        | Action::Gesture(..)
        | Action::Touch(..)
        | Action::GestureArena(..)
        | Action::FrameCaptured(..)
        | Action::AfterPresented(..)
        | Action::SubtreeCapture(..) => "a handler",
    })
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn stall_path(action: &Action) -> Option<&str> {
    match action {
        Action::AtBottom(path, _)
        | Action::FarFromBottom(path, _)
        | Action::NearTop(path, _)
        | Action::VisibleRows(path, _)
        | Action::FullyVisibleRows(path, _)
        | Action::VisibleRowsDetail(path, _)
        | Action::Layout(path, _)
        | Action::ScreenLayout(path, _)
        | Action::LayoutBounds(path, ..)
        | Action::ScrimWheelDismiss(path)
        | Action::ScrollSnap(path, _)
        | Action::GrowthSettled(path) => Some(path.as_str()),
        Action::Dismiss(path)
        | Action::Focus(path, ..)
        | Action::FocusControl(path) => Some(path),
        _ => action_path(action),
    }
}
