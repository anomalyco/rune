//! Consolidated macOS `harness = false` test dispatcher.
//!
//! Each macOS suite runs in its own isolated child process via `RUNE_HARNESS_SUITE=<name>` so
//! AppKit (`NSApplication`, `EventLoop`, swizzled selectors, `std::process::exit`) never leaks
//! state across suites. Select a single suite with a positional filter (e.g.
//! `cargo test -p rune --test macos_harness -- macos_quit_request`) or `RUNE_HARNESS_SUITE`.
//! On non-macOS platforms this compiles to an empty stub so zero extra macOS targets link.

#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
#[path = "../harness_support/mod.rs"]
mod harness_support;

#[cfg(target_os = "macos")]
#[path = "../macos_support/mod.rs"]
mod macos_support;

// Shared crate-root items required by `#[path = "../../src/native_menu/..."]` modules included in
// `default_menu_macos` and `menu_key_equivalent_macos`.
#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[path = "../../src/labels.rs"]
mod labels;
#[cfg(target_os = "macos")]
use labels::Label;
#[cfg(target_os = "macos")]
use rune::{Direction, PhysicalKeyCode, Shortcut, ensure_el_hooks};

#[cfg(target_os = "macos")]
mod accessibility_macos;
#[cfg(target_os = "macos")]
mod default_menu_macos;
#[cfg(target_os = "macos")]
mod help_macos;
#[cfg(target_os = "macos")]
mod launcher_wakes;
#[cfg(target_os = "macos")]
mod macos_appearance_kvo;
#[cfg(target_os = "macos")]
mod macos_callback_panic;
#[cfg(target_os = "macos")]
mod macos_drag_out;
#[cfg(all(target_os = "macos", feature = "macos-background-cursor"))]
mod macos_overlay_cursor;
#[cfg(target_os = "macos")]
mod macos_overlay_drag_out;
#[cfg(target_os = "macos")]
mod macos_overlay_source;
#[cfg(target_os = "macos")]
mod macos_quit_request;
#[cfg(target_os = "macos")]
mod macos_window_corners;
#[cfg(target_os = "macos")]
mod menu_key_equivalent_macos;
#[cfg(target_os = "macos")]
mod open_activates;
#[cfg(target_os = "macos")]
mod popup_menu_macos;
#[cfg(target_os = "macos")]
mod share_macos;
#[cfg(target_os = "macos")]
mod shortcut_layout_macos;
#[cfg(target_os = "macos")]
mod tray_macos;
#[cfg(all(target_os = "macos", feature = "media"))]
mod video_gui;

#[cfg(target_os = "macos")]
fn main() {
    use harness_support::Suite;

    // Sub-case / helper child-process env vars dispatch FIRST so grandchildren spawned by a suite
    // never re-enter the parent suite dispatcher even if `RUNE_HARNESS_SUITE` is inherited.
    if std::env::var_os("RUNE_MACOS_PANIC_CASE").is_some() {
        macos_callback_panic::main();
        return;
    }
    if std::env::var_os("RUNE_MACOS_QUIT_REQUEST_CASE").is_some() {
        macos_quit_request::main();
        return;
    }
    if std::env::var_os("RUNE_APPEARANCE_CASE").is_some() {
        macos_appearance_kvo::main();
        return;
    }
    if std::env::var_os("RUNE_OPEN_ACTIVATES_HELPER").is_some() {
        open_activates::main();
        return;
    }
    #[cfg(feature = "macos-background-cursor")]
    if std::env::var_os("RUNE_OVERLAY_CURSOR_HELPER").is_some() {
        macos_overlay_cursor::main();
        return;
    }

    const SUITES: &[Suite] = &[
        // Headless / main-thread suites that always run on macOS (without RUNE_GUI_TESTS=1).
        Suite { name: "shortcut_layout_macos", gui_only: false, skip_message: "", run: shortcut_layout_macos::main },
        Suite { name: "default_menu_macos", gui_only: false, skip_message: "", run: default_menu_macos::main },
        Suite { name: "menu_key_equivalent_macos", gui_only: false, skip_message: "", run: menu_key_equivalent_macos::main },
        Suite { name: "tray_macos", gui_only: false, skip_message: "", run: tray_macos::main },
        Suite { name: "macos_callback_panic", gui_only: false, skip_message: "", run: macos_callback_panic::main },
        Suite { name: "macos_quit_request", gui_only: false, skip_message: "", run: macos_quit_request::main },
        // Interactive GUI suites gated behind RUNE_GUI_TESTS=1.
        Suite {
            name: "macos_appearance_kvo",
            gui_only: true,
            skip_message: "macos_appearance_kvo: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_appearance_kvo::main,
        },
        Suite {
            name: "launcher_wakes",
            gui_only: true,
            skip_message: "launcher_wakes: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: launcher_wakes::main,
        },
        Suite {
            name: "macos_window_corners",
            gui_only: true,
            skip_message: "macos_window_corners: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_window_corners::main,
        },
        Suite {
            name: "accessibility_macos",
            gui_only: true,
            skip_message: "accessibility_macos: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: accessibility_macos::main,
        },
        Suite {
            name: "macos_overlay_source",
            gui_only: true,
            skip_message: "macos_overlay_source: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_overlay_source::main,
        },
        Suite {
            name: "open_activates",
            gui_only: true,
            skip_message: "open_activates: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: open_activates::main,
        },
        Suite {
            name: "macos_drag_out",
            gui_only: true,
            skip_message: "macos_drag_out: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_drag_out::main,
        },
        Suite {
            name: "macos_overlay_drag_out",
            gui_only: true,
            skip_message: "macos_overlay_drag_out: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_overlay_drag_out::main,
        },
        #[cfg(feature = "macos-background-cursor")]
        Suite {
            name: "macos_overlay_cursor",
            gui_only: true,
            skip_message: "macos_overlay_cursor: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: macos_overlay_cursor::main,
        },
        Suite {
            name: "popup_menu_macos",
            gui_only: true,
            skip_message: "popup_menu_macos: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: popup_menu_macos::main,
        },
        Suite {
            name: "share_macos",
            gui_only: true,
            skip_message: "share_macos: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: share_macos::main,
        },
        #[cfg(feature = "media")]
        Suite {
            name: "video_gui",
            gui_only: true,
            skip_message: "video_gui: skipped (set RUNE_GUI_TESTS=1 in a macOS GUI session)",
            run: video_gui::main,
        },
        Suite {
            name: "help_macos",
            gui_only: true,
            skip_message: "help_macos: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: help_macos::main,
        },
    ];

    harness_support::dispatch("macos_harness", SUITES);
}
