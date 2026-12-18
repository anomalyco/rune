//! Isolated subprocess regression tests verifying that every `El::*_handler` setter whose generic
//! counterpart calls `rune_core::render_used::mark_layer_isolation()` marks `layer_isolation_used`
//! directly (not merely via the handle constructor) without setting `layer_effects_used`, while
//! setters whose generic counterpart omits it (and `on_action_handler` with an empty ID) do not.

#![cfg(not(target_arch = "wasm32"))]

use std::process::Command;
use std::rc::Rc;

use rune_core::render_used::{layer_effects_used, layer_isolation_used};

use super::*;
use crate::el;
use crate::input::keymap::Action;

const CHILD_ENV: &str = "RUNE_EL_HANDLER_ISO_CASE";

struct TestAction;
impl Action for TestAction {
    const ID: &'static str = "test.action";
}

// Raw tuple-field constructors bypass `Handle::new` / `any` / `from_erased` so each subprocess
// exercises the `El::*_handler` setter itself rather than the handle constructor's latch.
fn raw_tx() -> TxHandler { TxHandler(Rc::new(|_, _| {})) }
fn raw_bool() -> BoolHandler { BoolHandler(Rc::new(|_, _, _| {})) }
fn raw_key() -> KeyHandler { KeyHandler(Rc::new(|_, _, _| false)) }
fn raw_drag() -> DragHandler { DragHandler(Rc::new(|_, _, _| {})) }
fn raw_step() -> StepHandler { StepHandler(Rc::new(|_, _, _| {})) }
fn raw_value() -> ValueHandler { ValueHandler(Rc::new(|_, _, _| {})) }
fn raw_pointer() -> PointerHandler { PointerHandler(Rc::new(|_, _, _| {})) }
fn raw_wheel() -> WheelHandler { WheelHandler(Rc::new(|_, _, _| false)) }
fn raw_magnify() -> MagnifyHandler { MagnifyHandler(Rc::new(|_, _, _| false)) }
fn raw_a11y() -> A11yActionHandler { A11yActionHandler(Rc::new(|_, _, _, _| false)) }
fn raw_magic_tap() -> MagicTapHandler { MagicTapHandler(Rc::new(|_, _| false)) }
fn raw_drop_files() -> DropFilesHandler { DropFilesHandler(Rc::new(|_, _, _| {})) }
fn raw_drop_handles() -> DropFileHandlesHandler { DropFileHandlesHandler(Rc::new(|_, _, _| {})) }
fn raw_drop_text() -> DropTextHandler { DropTextHandler(Rc::new(|_, _, _| {})) }
fn raw_scroll_bool() -> ScrollBoolHandler { ScrollBoolHandler(Rc::new(|_, _| false)) }
fn raw_scroll_snap() -> ScrollSnapHandler { ScrollSnapHandler(Rc::new(|_, _| false)) }
fn raw_rotate() -> RotateHandler { RotateHandler(Rc::new(|_, _, _| false)) }
fn raw_smart_magnify() -> SmartMagnifyHandler { SmartMagnifyHandler(Rc::new(|_, _, _, _| false)) }
fn raw_button() -> ButtonHandler { ButtonHandler(Rc::new(|_, _, _| false)) }
fn raw_touch() -> TouchHandler { TouchHandler(Rc::new(|_, _, _| false)) }
fn raw_languages() -> SpellcheckLanguagesHandler { SpellcheckLanguagesHandler(Rc::new(|_, _, _| {})) }
fn raw_arena() -> GestureArenaHandler { GestureArenaHandler(Rc::new(|_, _, _| {})) }
fn raw_input_paste() -> InputPasteHandler { InputPasteHandler(Rc::new(|_, _, _| false)) }
fn raw_input_copy() -> InputCopyHandler { InputCopyHandler(Rc::new(|_, _, _| None)) }
fn raw_action() -> ActionHandler { ActionHandler(Rc::new(|_, _| false)) }

const SETTER_CASES: &[(&str, fn(), bool)] = &[
    // Direct generic counterparts in `setters.rs`.
    ("on_hover_handler", || drop(el().on_hover_handler(raw_tx())), true),
    ("chain_on_hover_handler", || drop(el().chain_on_hover_handler(raw_tx())), true),
    ("on_escape_handler", || drop(el().on_escape_handler(raw_tx())), true),
    ("chain_on_escape_handler", || drop(el().chain_on_escape_handler(raw_tx())), true),
    ("on_growth_settled_handler", || drop(el().on_growth_settled_handler(raw_tx())), true),
    ("on_submit_handler", || drop(el().on_submit_handler(raw_tx())), true),
    ("chain_on_submit_handler", || drop(el().chain_on_submit_handler(raw_tx())), true),
    ("on_input_change_handler", || drop(el().on_input_change_handler(raw_tx())), true),
    ("chain_on_input_change_handler", || drop(el().chain_on_input_change_handler(raw_tx())), true),
    ("on_input_selection_handler", || drop(el().on_input_selection_handler(raw_tx())), true),
    ("chain_on_input_selection_handler", || drop(el().chain_on_input_selection_handler(raw_tx())), true),
    ("on_focus_change_handler", || drop(el().on_focus_change_handler(raw_bool())), true),
    ("chain_on_focus_change_handler", || drop(el().chain_on_focus_change_handler(raw_bool())), true),
    ("on_focus_within_change_handler", || drop(el().on_focus_within_change_handler(raw_bool())), true),
    ("chain_on_focus_within_change_handler", || drop(el().chain_on_focus_within_change_handler(raw_bool())), true),
    ("on_hover_change_handler", || drop(el().on_hover_change_handler(raw_bool())), true),
    ("chain_on_hover_change_handler", || drop(el().chain_on_hover_change_handler(raw_bool())), true),
    ("on_pressing_change_handler", || drop(el().on_pressing_change_handler(raw_bool())), true),
    ("chain_on_pressing_change_handler", || drop(el().chain_on_pressing_change_handler(raw_bool())), true),
    ("on_step_limit_handler", || drop(el().on_step_limit_handler(raw_bool())), true),
    ("on_key_handler", || drop(el().on_key_handler(raw_key())), true),
    ("chain_on_key_handler", || drop(el().chain_on_key_handler(raw_key())), true),
    ("on_key_preview_handler", || drop(el().on_key_preview_handler(raw_key())), true),
    ("chain_on_key_preview_handler", || drop(el().chain_on_key_preview_handler(raw_key())), true),
    ("on_key_up_handler", || drop(el().on_key_up_handler(raw_key())), true),
    ("chain_on_key_up_handler", || drop(el().chain_on_key_up_handler(raw_key())), true),
    ("on_input_key_handler", || drop(el().on_input_key_handler(raw_key())), true),
    ("chain_on_input_key_handler", || drop(el().chain_on_input_key_handler(raw_key())), true),
    ("key_layer_handler", || drop(el().key_layer_handler(raw_key())), true),
    ("key_layer_up_handler", || drop(el().key_layer_up_handler(raw_key())), true),
    ("on_drag_handler", || drop(el().on_drag_handler(raw_drag())), true),
    ("chain_on_drag_handler", || drop(el().chain_on_drag_handler(raw_drag())), true),
    ("on_set_value_handler", || drop(el().on_set_value_handler(raw_value())), true),
    ("on_pointer_move_local_handler", || drop(el().on_pointer_move_local_handler(raw_pointer())), true),
    ("chain_on_pointer_move_local_handler", || drop(el().chain_on_pointer_move_local_handler(raw_pointer())), true),
    ("on_wheel_handler", || drop(el().on_wheel_handler(raw_wheel())), true),
    ("chain_on_wheel_handler", || drop(el().chain_on_wheel_handler(raw_wheel())), true),
    ("on_magnify_handler", || drop(el().on_magnify_handler(raw_magnify())), true),
    ("chain_on_magnify_handler", || drop(el().chain_on_magnify_handler(raw_magnify())), true),
    ("on_a11y_action_handler", || drop(el().on_a11y_action_handler(raw_a11y())), true),
    ("chain_on_a11y_action_handler", || drop(el().chain_on_a11y_action_handler(raw_a11y())), true),
    ("on_magic_tap_handler", || drop(el().on_magic_tap_handler(raw_magic_tap())), true),
    ("chain_on_magic_tap_handler", || drop(el().chain_on_magic_tap_handler(raw_magic_tap())), true),
    ("modal_handler", || drop(el().modal_handler(true, raw_tx())), true),
    ("on_spellcheck_handler", || drop(el().on_spellcheck_handler(true, raw_bool())), true),
    ("on_step_handler", || drop(el().on_step_handler(raw_step())), true),
    // Negative controls whose generic counterparts do not call `mark_layer_isolation()`.
    ("on_mount_handler_unmarked", || drop(el().on_mount_handler(raw_tx())), false),
    ("on_unmount_handler_unmarked", || drop(el().on_unmount_handler(raw_tx())), false),
    ("on_visible_handler_unmarked", || drop(el().on_visible_handler(raw_bool())), false),
    ("on_focus_lost_handler_unmarked", || drop(el().on_focus_lost_handler(raw_tx())), false),
    ("chain_on_focus_lost_handler_unmarked", || drop(el().chain_on_focus_lost_handler(raw_tx())), false),
];

const SIBLING_CASES: &[(&str, fn(), bool)] = &[
    // `drag_drop.rs`
    ("on_drop_files_handler", || drop(el().on_drop_files_handler(raw_drop_files())), true),
    ("on_drop_file_handles_handler", || drop(el().on_drop_file_handles_handler(raw_drop_handles())), true),
    ("on_drop_text_handler", || drop(el().on_drop_text_handler(raw_drop_text())), true),
    // `observers.rs`
    ("on_at_bottom_handler", || drop(el().on_at_bottom_handler(raw_scroll_bool())), true),
    ("on_scroll_snap_handler", || drop(el().on_scroll_snap_handler(raw_scroll_snap())), true),
    ("on_rotate_handler", || drop(el().on_rotate_handler(raw_rotate())), true),
    ("on_smart_magnify_handler", || drop(el().on_smart_magnify_handler(raw_smart_magnify())), true),
    ("on_button_handler", || drop(el().on_button_handler(raw_button())), true),
    ("on_touch_handler", || drop(el().on_touch_handler(raw_touch())), true),
    ("chain_on_touch_handler", || drop(el().chain_on_touch_handler(raw_touch())), true),
    ("on_spellcheck_languages_handler", || drop(el().on_spellcheck_languages_handler(raw_languages())), true),
    ("on_far_from_bottom_handler", || drop(el().on_far_from_bottom_handler(40.0, raw_scroll_bool())), true),
    ("on_far_from_bottom_under_handler", || drop(el().on_far_from_bottom_under_handler(40.0, "frame", raw_scroll_bool())), true),
    ("on_far_from_bottom_if_handler", || drop(el().on_far_from_bottom_if_handler(40.0, None, raw_scroll_bool())), true),
    ("on_scroll_tail_gap_handler", || drop(el().on_scroll_tail_gap_handler(40.0, raw_scroll_bool())), true),
    ("on_near_top_handler", || drop(el().on_near_top_handler(40.0, raw_scroll_bool())), true),
    ("on_near_top_if_handler", || drop(el().on_near_top_if_handler(40.0, raw_scroll_bool())), true),
    ("on_gesture_arena_handler", || drop(el().on_gesture_arena_handler(|_| {}, raw_arena())), true),
    // `text.rs`
    ("on_input_paste_handler", || drop(el().on_input_paste_handler(raw_input_paste())), true),
    ("on_input_copy_handler", || drop(el().on_input_copy_handler(raw_input_copy())), true),
    // `keymap.rs`
    ("on_action_handler", || drop(el().on_action_handler("test.action", raw_action())), true),
    ("on_typed_action_handler", || drop(el().on_typed_action_handler::<TestAction>(raw_action())), true),
    ("on_action_handler_empty_unmarked", || drop(el().on_action_handler("", raw_action())), false),
    // `long_press.rs`
    ("on_long_press_handler", || drop(el().on_long_press_handler(raw_pointer())), true),
    ("on_long_press_drag_handler", || drop(el().on_long_press_drag_handler(raw_drag())), true),
    // Negative control in `drag_drop.rs`
    ("on_drop_rejected_handler_unmarked", || drop(el().on_drop_rejected_handler(raw_drop_files())), false),
    ("chain_on_menu_bar_key_handler_unmarked", || drop(el().chain_on_menu_bar_key_handler(raw_key())), false),
];

fn run_isolated_matrix(test_name: &str, cases: &[(&str, fn(), bool)]) {
    if let Some(case) = rune_core::env::var(CHILD_ENV) {
        assert!(!layer_isolation_used(), "fresh child for `{case}` must start unmarked");
        assert!(!layer_effects_used(), "fresh child for `{case}` must start without layer_effects");
        let (_, trigger, expected) = cases
            .iter()
            .find(|(name, _, _)| *name == case)
            .unwrap_or_else(|| panic!("unknown handler isolation case `{case}`"));
        trigger();
        assert_eq!(
            layer_isolation_used(),
            *expected,
            "`{case}` expected layer_isolation_used() == {expected}",
        );
        assert!(!layer_effects_used(), "`{case}` must not set layer_effects_used()");
        return;
    }

    let exe = std::env::current_exe().expect("current test executable path");
    for (name, _, _) in cases {
        let output = Command::new(&exe)
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, name)
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn child for `{name}`: {e}"));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "isolated case `{name}` failed ({:?})\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn setters_mark_layer_isolation_matching_generics() {
    run_isolated_matrix(
        "el::handlers::setters_tests::setters_mark_layer_isolation_matching_generics",
        SETTER_CASES,
    );
}

#[test]
fn sibling_handler_setters_mark_layer_isolation_matching_generics() {
    run_isolated_matrix(
        "el::handlers::setters_tests::sibling_handler_setters_mark_layer_isolation_matching_generics",
        SIBLING_CASES,
    );
}
