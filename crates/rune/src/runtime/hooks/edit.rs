//! Lazy `OnceLock` dispatch table for text-field editing (`rune-edit`), spellchecking
//! (`rune-spell`), IME composition/host sync, field context menus, text-field painting, pointer
//! click/drag-select/text-drag-drop, and accessibility edit/spelling actions (`text_input`,
//! `El::text_input_owned`, `secret_input`, `edit_access*`, `El::on_edit*`, `El::ime_cursor`,
//! `App::on_ime`, `App::on_field_menu`, `WindowSpec::on_ime`, `WindowSpec::on_field_menu`,
//! `OverlaySpec::on_field_menu`, `Tx::resolve_field_menu`).
//!
//! Registering `EDIT_HOOK` also registers `SELECTION_HOOK` so text inputs always have selection
//! drag, copy/select-all, and edge-scroll support. When an application never uses editable fields
//! or IME, Thin LTO folds `EDIT_HOOK.get()` to `None` and dead-strips `rune-edit`, `rune-spell`,
//! `field_menu.rs` (including its `PopupMenu` root), `paint/content/text/field.rs`, host IME
//! dispatch, and `a11y` edit/spelling paths automatically with zero feature-flag friction.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

#[cfg_attr(not(feature = "text-edit"), allow(dead_code))]
mod a11y;
#[cfg_attr(not(feature = "text-edit"), allow(dead_code))]
mod runtime;

pub(in crate::runtime) use a11y::{
    InputPrepFlags, input_prep_flags, placeholder_measure_key, prepare_secure_input_text,
};
pub(crate) use a11y::{
    a11y_field_display_selection, a11y_field_select_bytes, a11y_field_selection,
    a11y_focused_input_hash, a11y_hash_input_line_cache, a11y_hash_input_node_print,
    a11y_hash_input_text, a11y_input_drawn_len, a11y_input_drawn_text, a11y_input_focus_hash,
    a11y_input_props, a11y_long_field_build_lines_box, a11y_long_field_lines_box_print,
    a11y_uses_long_field,
};

use super::{HookSlot, register_selection};
use crate::KeyEvent;
use crate::a11y::text::runs::Line;
use crate::edit::EditOutcome;
use crate::el::{EditFn, InputSpec, Tx};
use crate::runtime::semantic::{SemanticHost, SemanticView};
use crate::runtime::app_ime::{KeyboardEdit, KeyboardTarget};
use crate::runtime::{AppDriver, RuntimeCore, field_menu, frame, paint, selection};

/// Dispatch table for text-field editing, spellcheck, IME, field context menus, and field paint.
#[allow(clippy::type_complexity)]
pub(crate) struct EditHooks {
    pub(in crate::runtime) with_focused_state_dyn: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        &mut dyn FnMut(crate::states::States<'_>, &EditFn, &mut Tx) -> (EditOutcome, crate::InputCause),
        bool,
        &mut Tx,
    ) -> bool,
    pub(in crate::runtime) copy_or_cut_focused:
        fn(&mut RuntimeCore, &mut dyn AppDriver, bool, &mut Tx) -> bool,
    pub(in crate::runtime) run_input_key:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &KeyEvent, &mut Tx) -> bool,
    pub(in crate::runtime) run_focused_edit_commands:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &[crate::edit::EditCmd], bool, &mut Tx) -> bool,
    pub(in crate::runtime) try_focused_tab_edit: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        &KeyEvent,
        bool,
        crate::KeyPlatform,
        &mut Tx,
    ) -> bool,
    pub(in crate::runtime) try_focused_key_edit: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        &KeyEvent,
        &crate::edit::KeyCommands,
        bool,
        crate::KeyPlatform,
        bool,
        &mut Tx,
    ) -> bool,
    pub(in crate::runtime) paste_into_focused_field: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        &crate::ClipboardContent,
        bool,
        &mut Tx,
    ) -> (bool, bool),
    pub(in crate::runtime) field_menu: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        String,
        (f32, f32),
        Option<(f32, f32)>,
        bool,
        &mut Tx,
    ) -> bool,
    pub(in crate::runtime) build_field_menu: fn(
        &RuntimeCore,
        &mut dyn AppDriver,
        usize,
        String,
        (f32, f32),
        Option<usize>,
    ) -> Option<(crate::PopupMenu, field_menu::FieldMenu)>,
    pub(in crate::runtime) field_menu_pick:
        fn(&mut RuntimeCore, &mut dyn AppDriver, field_menu::FieldMenu, &str, &mut Tx),
    pub(in crate::runtime) latch_field_menu_resolution:
        fn(&mut RuntimeCore, &mut dyn AppDriver, Option<String>, &mut Tx),
    pub(in crate::runtime) finish_deferred_field_menu: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        &mut Tx,
        Option<&mut frame::EndOfFrameRequests>,
    ),
    #[cfg(any(target_os = "ios", target_os = "windows", test))]
    #[cfg_attr(not(any(target_os = "ios", test)), allow(dead_code))]
    pub(in crate::runtime) can_perform_edit_action:
        fn(&RuntimeCore, &mut dyn AppDriver, field_menu::EditAction) -> bool,
    #[cfg(any(target_os = "ios", target_os = "windows", test))]
    pub(in crate::runtime) perform_edit_action:
        fn(&mut RuntimeCore, &mut dyn AppDriver, field_menu::EditAction) -> bool,
    pub(in crate::runtime) run_ime:
        fn(&mut RuntimeCore, &mut dyn AppDriver, crate::Ime, &mut Tx) -> bool,
    pub(in crate::runtime) finish_ime:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &mut Tx, bool) -> bool,
    pub(in crate::runtime) run_keyboard_edit: fn(
        &mut RuntimeCore,
        &mut dyn AppDriver,
        KeyboardTarget,
        KeyboardEdit,
        &mut Tx,
    ) -> bool,
    pub(in crate::runtime) run_keyboard_closed:
        fn(&mut RuntimeCore, &mut dyn AppDriver, KeyboardTarget, &mut Tx) -> bool,
    pub(in crate::runtime) input_down: fn(
        &mut RuntimeCore,
        usize,
        (f32, f32),
        f64,
        bool,
        Option<usize>,
        bool,
        Option<crate::PressActivation>,
    ),
    pub(in crate::runtime) input_touch_down:
        fn(&mut RuntimeCore, usize, (f32, f32), f64, bool, Option<usize>),
    pub(in crate::runtime) input_drag: fn(&mut RuntimeCore, f32, f32, bool),
    pub(in crate::runtime) focus_input:
        fn(&mut RuntimeCore, &mut dyn AppDriver, String, f32, f32, &mut Tx) -> bool,
    pub(in crate::runtime) drag_field_handle_view:
        fn(&mut RuntimeCore, &mut dyn AppDriver, f32, f32) -> bool,
    pub(in crate::runtime) step_text_drag_move: fn(&mut RuntimeCore, f32, f32, bool),
    pub(in crate::runtime) handoff_text_drag_to_drag_out: fn(&mut RuntimeCore, (f32, f32)) -> bool,
    pub(in crate::runtime) finish_text_drag_on_release: fn(&mut RuntimeCore, f32, f32) -> bool,
    pub(in crate::runtime) run_text_drag_drop:
        fn(&mut RuntimeCore, &mut dyn AppDriver, selection::drag::TextDragDrop, &mut Tx) -> bool,
    pub(in crate::runtime) run_text_drag_os_end:
        fn(&mut RuntimeCore, &mut dyn AppDriver, &str, crate::DragOutcome, &mut Tx) -> bool,
    pub(in crate::runtime) paint_text_field: fn(&mut RuntimeCore, &mut paint::content::TextLeaf),
    pub(in crate::runtime) single_line_scroll: fn(
        &mut selection::caret::TextInputState,
        &crate::text::TextSystem,
        &str,
        &InputSpec,
        &str,
        &crate::text::TextLayout,
        bool,
        bool,
        f32,
        f32,
    ) -> f32,
    pub(in crate::runtime) spell_pause_tick:
        fn(&mut Option<crate::spell::pause::Watch>, f64) -> (Option<f64>, bool),
    pub(in crate::runtime) spell_pause_waiting_for:
        fn(Option<&crate::spell::pause::Watch>, &str, (usize, usize)) -> Option<usize>,
    pub(in crate::runtime) spell_pause_state_sig: fn(Option<&crate::spell::pause::Watch>) -> u64,
    pub(crate) spell_revision: fn() -> u64,
    #[cfg(target_os = "macos")]
    pub(crate) spell_refresh_user_replacements: fn(),
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(in crate::runtime) spell_misspelled_at: fn(&str, usize) -> Option<(usize, usize)>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) host_ime: fn(
        &mut RuntimeCore,
        bool,
        &winit::window::Window,
        &mut crate::input::host_events::ImeSync,
        winit::event::Ime,
    ) -> crate::input::host_events::ImeOutcome,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) sync_ime: fn(
        &winit::window::Window,
        &mut RuntimeCore,
        &mut crate::input::host_events::ImeSync,
        bool,
    ),
    #[cfg(target_os = "windows")]
    pub(crate) prewarm_win32_ime:
        fn(&winit::window::Window, &RuntimeCore, &mut crate::input::host_events::ImeSync),
    #[cfg(target_os = "windows")]
    pub(crate) ime_install: fn(&winit::window::Window) -> bool,
    #[cfg(target_os = "windows")]
    pub(crate) ime_take_layout_changed: fn(&winit::window::Window) -> bool,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ime_blur_cleanup: fn(&winit::window::Window),
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ime_take_key_commands: fn(&winit::window::Window) -> Vec<String>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ime_take_direct_commit: fn(&winit::window::Window) -> Option<String>,
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) key_commands_from_macos_selectors: fn(&[String]) -> crate::edit::KeyCommands,
    pub(crate) a11y_edit_set_value: fn(
        &mut SemanticHost<'_>,
        &mut dyn AppDriver,
        String,
        zeroize::Zeroizing<String>,
        &mut Tx,
    ) -> bool,
    pub(crate) a11y_edit_replace: fn(
        &mut SemanticHost<'_>,
        &mut dyn AppDriver,
        String,
        zeroize::Zeroizing<String>,
        &mut Tx,
    ) -> bool,
    pub(crate) a11y_edit_select:
        fn(&mut SemanticHost<'_>, &mut dyn AppDriver, String, usize, usize, &mut Tx) -> bool,
    pub(crate) a11y_field_display_misspelled:
        fn(SemanticView<'_>, usize, &str) -> Vec<(usize, usize)>,
    pub(crate) a11y_field_display_misspelled_in_bands:
        fn(SemanticView<'_>, usize, &str, &[(usize, usize)]) -> Vec<(usize, usize)>,
    pub(crate) a11y_split_lines_for_spelling:
        fn(&str, Vec<Line>, &[(usize, usize)], usize) -> Vec<Line>,
    pub(crate) a11y_split_lines_for_spelling_with:
        fn(Option<&str>, Vec<Line>, &[(usize, usize)], usize, bool) -> Vec<Line>,
    pub(crate) a11y_field_select_bytes: fn(&InputSpec, usize, usize) -> (usize, usize),
    pub(crate) a11y_hash_input_node_print: fn(
        SemanticView<'_>,
        usize,
        &InputSpec,
        bool,
        bool,
        bool,
        &mut rune_core::fx::FxHasher,
        &mut u64,
    ),
    pub(crate) a11y_hash_input_text: fn(&InputSpec, &mut rune_core::fx::FxHasher),
    pub(crate) a11y_field_selection:
        fn(SemanticView<'_>, usize, &str, &[Line]) -> Option<crate::a11y::TextSelection>,
    pub(crate) a11y_field_display_selection: fn(&InputSpec, bool) -> Option<(usize, usize)>,
    pub(crate) a11y_input_drawn_text: for<'a> fn(&'a InputSpec) -> std::borrow::Cow<'a, str>,
    pub(crate) a11y_input_drawn_len:
        fn(Option<&crate::el::TextSpec>, &InputSpec) -> Option<usize>,
    pub(crate) a11y_input_props: fn(SemanticView<'_>, usize, &InputSpec, &mut crate::a11y::Node),
    pub(crate) a11y_uses_long_field: fn(SemanticView<'_>, usize) -> bool,
    pub(crate) a11y_long_field_lines_box_print:
        fn(SemanticView<'_>, usize, &crate::a11y::tree::Walk) -> u64,
    pub(crate) a11y_long_field_build_lines_box:
        fn(
            SemanticView<'_>,
            usize,
            &crate::a11y::tree::Walk,
        ) -> Vec<(crate::a11y::NodeId, crate::a11y::Node)>,
    pub(crate) a11y_hash_input_line_cache:
        fn(SemanticView<'_>, usize, &InputSpec, &mut rune_core::fx::FxHasher),
    pub(crate) a11y_focused_input_hash: fn(SemanticView<'_>) -> u64,
    pub(crate) a11y_input_focus_hash:
        fn(SemanticView<'_>, &crate::runtime::types::Node) -> u64,
    pub(in crate::runtime) input_prep_flags: fn(&InputSpec) -> InputPrepFlags,
    pub(in crate::runtime) prepare_secure_input_text: fn(&mut crate::el::TextSpec, &InputSpec),
    pub(in crate::runtime) placeholder_measure_key: fn(&InputSpec, &crate::el::TextSpec, f32) -> u64,
}

#[cfg(feature = "text-edit")]
static EDIT_HOOK: HookSlot<EditHooks> = HookSlot::new();

#[cfg(all(feature = "text-edit", not(any(target_os = "ios", target_os = "android"))))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn ime_blur_cleanup_impl(window: &winit::window::Window) {
    crate::platform::ime::cancel(window);
    crate::platform::ime::sync_cursor_area(window, None);
}

#[cfg(all(feature = "text-edit", not(any(target_os = "ios", target_os = "android"))))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn key_commands_from_macos_selectors_impl(selectors: &[String]) -> crate::edit::KeyCommands {
    crate::edit::KeyCommands::from_macos_selectors(selectors)
}

/// Registers the text-editing, spellcheck, IME, and field-menu subsystem hooks (and selection
/// hooks) on first text-input or IME construction.
#[inline]
pub(crate) fn register_edit() {
    #[cfg(feature = "text-edit")]
    {
        if EDIT_HOOK.get().is_some() {
            return;
        }
        register_edit_cold();
    }
}

#[cfg(feature = "text-edit")]
fn extract_html_pills_impl(html: &str) -> Vec<(std::ops::Range<usize>, String)> {
    rune_edit::TextEdit::from_html(html)
        .pills()
        .map(|(r, id)| (r, id.to_owned()))
        .collect()
}

#[cfg(feature = "text-edit")]
#[cold]
#[inline(never)]
fn register_edit_cold() {
    rune_render::layers::register_layer_effects();
    register_selection();
    crate::clipboard::register_clipboard();
    crate::popup_menu::register_popup_menu();
    crate::drag_out::register_drag_out();
    rune_transfer::clipboard::register_html_pill_extractor(extract_html_pills_impl);
    EDIT_HOOK.register(EditHooks {
        with_focused_state_dyn: RuntimeCore::with_focused_state_dyn_impl,
        copy_or_cut_focused: RuntimeCore::copy_or_cut_focused_impl,
        run_input_key: RuntimeCore::run_input_key_impl,
        run_focused_edit_commands: RuntimeCore::run_focused_edit_commands_impl,
        try_focused_tab_edit: RuntimeCore::try_focused_tab_edit_impl,
        try_focused_key_edit: RuntimeCore::try_focused_key_edit_impl,
        paste_into_focused_field: RuntimeCore::paste_into_focused_field_impl,
        field_menu: RuntimeCore::field_menu_impl,
        build_field_menu: RuntimeCore::build_field_menu_impl,
        field_menu_pick: RuntimeCore::field_menu_pick_impl,
        latch_field_menu_resolution: RuntimeCore::latch_field_menu_resolution_impl,
        finish_deferred_field_menu: RuntimeCore::finish_deferred_field_menu_impl,
        #[cfg(any(target_os = "ios", target_os = "windows", test))]
        can_perform_edit_action: RuntimeCore::can_perform_edit_action_impl,
        #[cfg(any(target_os = "ios", target_os = "windows", test))]
        perform_edit_action: RuntimeCore::perform_edit_action_impl,
        run_ime: RuntimeCore::run_ime_impl,
        finish_ime: RuntimeCore::finish_ime_impl,
        run_keyboard_edit: RuntimeCore::run_keyboard_edit_impl,
        run_keyboard_closed: RuntimeCore::run_keyboard_closed_impl,
        input_down: RuntimeCore::input_down_impl,
        input_touch_down: RuntimeCore::input_touch_down_impl,
        input_drag: RuntimeCore::input_drag_impl,
        focus_input: RuntimeCore::focus_input_impl,
        drag_field_handle_view: RuntimeCore::drag_field_handle_view_impl,
        step_text_drag_move: RuntimeCore::step_text_drag_move_impl,
        handoff_text_drag_to_drag_out: RuntimeCore::handoff_text_drag_to_drag_out_impl,
        finish_text_drag_on_release: RuntimeCore::finish_text_drag_on_release_impl,
        run_text_drag_drop: RuntimeCore::run_text_drag_drop_impl,
        run_text_drag_os_end: RuntimeCore::run_text_drag_os_end_impl,
        paint_text_field: RuntimeCore::paint_text_field_impl,
        single_line_scroll: crate::runtime::commit::text_layout::single_line_scroll,
        spell_pause_tick: crate::spell::pause::tick,
        spell_pause_waiting_for: crate::spell::pause::waiting_for,
        spell_pause_state_sig: crate::spell::pause::state_sig,
        spell_revision: crate::spell::revision,
        #[cfg(target_os = "macos")]
        spell_refresh_user_replacements: crate::spell::refresh_user_replacements,
        spell_misspelled_at: crate::spell::misspelled_at,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        host_ime: crate::input::host_events::ime_impl,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        sync_ime: crate::input::host_events::sync_ime_impl,
        #[cfg(target_os = "windows")]
        prewarm_win32_ime: crate::input::host_events::prewarm_win32_ime_impl,
        #[cfg(target_os = "windows")]
        ime_install: crate::platform::ime::install,
        #[cfg(target_os = "windows")]
        ime_take_layout_changed: crate::platform::ime::take_layout_changed,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        ime_blur_cleanup: ime_blur_cleanup_impl,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        ime_take_key_commands: crate::platform::ime::take_key_commands,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        ime_take_direct_commit: crate::platform::ime::take_direct_commit,
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        key_commands_from_macos_selectors: key_commands_from_macos_selectors_impl,
        a11y_edit_set_value: crate::a11y::actions::edit_set_value,
        a11y_edit_replace: crate::a11y::actions::edit_replace,
        a11y_edit_select: crate::a11y::actions::edit_select,
        a11y_field_display_misspelled: crate::a11y::text::field_display_misspelled,
        a11y_field_display_misspelled_in_bands: crate::a11y::text::field_display_misspelled_in_bands,
        a11y_split_lines_for_spelling: crate::a11y::text::split_lines_for_spelling,
        a11y_split_lines_for_spelling_with: crate::a11y::text::split_lines_for_spelling_with,
        a11y_field_select_bytes: crate::a11y::actions::field_select_bytes_impl,
        a11y_hash_input_node_print: crate::a11y::node::hash_input_node_print_impl,
        a11y_hash_input_text: crate::a11y::node::hash_input_text_impl,
        a11y_field_selection: crate::a11y::text::field_selection_impl,
        a11y_field_display_selection: crate::a11y::text::field_display_selection_impl,
        a11y_input_drawn_text: crate::a11y::text::input_drawn_text_impl,
        a11y_input_drawn_len: crate::a11y::text::input_drawn_len_impl,
        a11y_input_props: crate::a11y::text::input_props_impl,
        a11y_uses_long_field: crate::a11y::text::uses_long_field_impl,
        a11y_long_field_lines_box_print: crate::a11y::text::lines_box_print_impl,
        a11y_long_field_build_lines_box: crate::a11y::text::build_lines_box_impl,
        a11y_hash_input_line_cache: crate::a11y::text::hash_input_line_cache_impl,
        a11y_focused_input_hash: crate::a11y::tree::focused_input_hash_impl,
        a11y_input_focus_hash: crate::a11y::tree::input_focus_hash_impl,
        input_prep_flags: a11y::input_prep_flags_impl,
        prepare_secure_input_text: a11y::prepare_secure_input_text_impl,
        placeholder_measure_key: a11y::placeholder_measure_key_impl,
    });
}

/// Returns the registered editing hooks, or `None` if no editable field or IME API has been used
/// in this process.
#[inline(always)]
pub(crate) fn edit() -> Option<&'static EditHooks> {
    #[cfg(feature = "text-edit")]
    {
        if let Some(h) = EDIT_HOOK.get() {
            return Some(h);
        }
        if crate::el::used::USED_EDIT.load(std::sync::atomic::Ordering::Relaxed) {
            register_edit_cold();
            return EDIT_HOOK.get();
        }
        None
    }
    #[cfg(not(feature = "text-edit"))]
    {
        None
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::runtime) fn single_line_scroll(
    edit_state: &mut selection::caret::TextInputState,
    text: &crate::text::TextSystem,
    path: &str,
    inp: &InputSpec,
    content: &str,
    laid: &crate::text::TextLayout,
    redacted: bool,
    keep_unfocused: bool,
    s: f32,
    visible: f32,
) -> f32 {
    let Some(h) = edit() else {
        debug_assert!(
            false,
            "single_line_scroll dispatched without edit hook registered"
        );
        return 0.0;
    };
    (h.single_line_scroll)(edit_state, text, path, inp, content, laid, redacted, keep_unfocused, s, visible)
}

#[inline]
pub(in crate::runtime) fn spell_pause_tick(
    watch: &mut Option<crate::spell::pause::Watch>,
    now: f64,
) -> (Option<f64>, bool) {
    let Some(h) = edit() else {
        return (None, false);
    };
    (h.spell_pause_tick)(watch, now)
}

#[inline]
pub(in crate::runtime) fn spell_pause_waiting_for(
    watch: Option<&crate::spell::pause::Watch>,
    path: &str,
    range: (usize, usize),
) -> Option<usize> {
    let h = edit()?;
    (h.spell_pause_waiting_for)(watch, path, range)
}

#[inline]
pub(in crate::runtime) fn spell_pause_state_sig(
    watch: Option<&crate::spell::pause::Watch>,
) -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.spell_pause_state_sig)(watch)
}

#[inline]
pub(crate) fn spell_revision() -> u64 {
    let Some(h) = edit() else {
        return 0;
    };
    (h.spell_revision)()
}

#[cfg(target_os = "macos")]
#[inline]
pub(crate) fn spell_refresh_user_replacements() {
    if let Some(h) = edit() {
        (h.spell_refresh_user_replacements)();
    }
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[inline]
pub(in crate::runtime) fn spell_misspelled_at(text: &str, at: usize) -> Option<(usize, usize)> {
    let h = edit()?;
    (h.spell_misspelled_at)(text, at)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn host_ime(
    rt: &mut RuntimeCore,
    has_on_ime: bool,
    window: &winit::window::Window,
    ime_state: &mut crate::input::host_events::ImeSync,
    ime: winit::event::Ime,
) -> crate::input::host_events::ImeOutcome {
    let Some(h) = edit() else {
        return crate::input::host_events::ImeOutcome {
            redraw: false,
            sync_area: false,
        };
    };
    (h.host_ime)(rt, has_on_ime, window, ime_state, ime)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn sync_ime(
    window: &winit::window::Window,
    rt: &mut RuntimeCore,
    ime_state: &mut crate::input::host_events::ImeSync,
    focused: bool,
) {
    if let Some(h) = edit() {
        (h.sync_ime)(window, rt, ime_state, focused);
    }
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn prewarm_win32_ime(
    window: &winit::window::Window,
    rt: &RuntimeCore,
    ime_state: &mut crate::input::host_events::ImeSync,
) {
    if let Some(h) = edit() {
        (h.prewarm_win32_ime)(window, rt, ime_state);
    }
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn ime_install(window: &winit::window::Window) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.ime_install)(window)
}

#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn ime_take_layout_changed(window: &winit::window::Window) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.ime_take_layout_changed)(window)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn ime_blur_cleanup(window: &winit::window::Window) {
    if let Some(h) = edit() {
        (h.ime_blur_cleanup)(window);
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn ime_take_key_commands(window: &winit::window::Window) -> Vec<String> {
    let Some(h) = edit() else {
        return Vec::new();
    };
    (h.ime_take_key_commands)(window)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn ime_take_direct_commit(window: &winit::window::Window) -> Option<String> {
    let h = edit()?;
    (h.ime_take_direct_commit)(window)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn key_commands_from_macos_selectors(selectors: &[String]) -> crate::edit::KeyCommands {
    if selectors.is_empty() {
        return crate::edit::KeyCommands::default();
    }
    let Some(h) = edit() else {
        return crate::edit::KeyCommands::default();
    };
    (h.key_commands_from_macos_selectors)(selectors)
}

#[inline]
pub(crate) fn a11y_edit_set_value(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    value: zeroize::Zeroizing<String>,
    tx: &mut Tx,
) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.a11y_edit_set_value)(host, app, path, value, tx)
}

#[inline]
pub(crate) fn a11y_edit_replace(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    value: zeroize::Zeroizing<String>,
    tx: &mut Tx,
) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.a11y_edit_replace)(host, app, path, value, tx)
}

#[inline]
pub(crate) fn a11y_edit_select(
    host: &mut SemanticHost<'_>,
    app: &mut dyn AppDriver,
    path: String,
    a: usize,
    b: usize,
    tx: &mut Tx,
) -> bool {
    let Some(h) = edit() else {
        return false;
    };
    (h.a11y_edit_select)(host, app, path, a, b, tx)
}

#[inline]
pub(crate) fn a11y_field_display_misspelled(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
) -> Vec<(usize, usize)> {
    let Some(h) = edit() else {
        return Vec::new();
    };
    (h.a11y_field_display_misspelled)(view, i, content)
}

#[inline]
pub(crate) fn a11y_field_display_misspelled_in_bands(
    view: SemanticView<'_>,
    i: usize,
    content: &str,
    bands: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    let Some(h) = edit() else {
        return Vec::new();
    };
    (h.a11y_field_display_misspelled_in_bands)(view, i, content, bands)
}

#[inline]
pub(crate) fn a11y_split_lines_for_spelling(
    content: &str,
    lines: Vec<Line>,
    misspelled: &[(usize, usize)],
    max_runs: usize,
) -> Vec<Line> {
    let Some(h) = edit() else {
        return lines;
    };
    (h.a11y_split_lines_for_spelling)(content, lines, misspelled, max_runs)
}

#[inline]
pub(crate) fn a11y_split_lines_for_spelling_with(
    content: Option<&str>,
    lines: Vec<Line>,
    misspelled: &[(usize, usize)],
    max_runs: usize,
    rtl_from_right: bool,
) -> Vec<Line> {
    let Some(h) = edit() else {
        return lines;
    };
    (h.a11y_split_lines_for_spelling_with)(content, lines, misspelled, max_runs, rtl_from_right)
}
