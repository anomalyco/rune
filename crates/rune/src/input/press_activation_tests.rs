use super::*;

#[test]
fn unfocused_window_classifies_every_press_as_activating_until_focus_is_reported() {
    let mut state = WindowFocusActivation::default();
    assert_eq!(state, WindowFocusActivation::Unfocused);

    // X11 can deliver a click before the WM sends FocusIn; a window that opened inactive
    // starts unfocused until it reports focus.
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Activating);
    assert_eq!(state, WindowFocusActivation::Unfocused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Ordinary), PressActivation::Activating);
    assert_eq!(state, WindowFocusActivation::Unfocused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Activating), PressActivation::Activating);
    assert_eq!(state, WindowFocusActivation::Unfocused);
}

#[test]
fn just_focused_uses_platform_verdict_and_advances_to_focused() {
    // 1. Platform says activating (Windows WM_MOUSEACTIVATE / macOS acceptsFirstMouse:).
    let mut state = WindowFocusActivation::Unfocused;
    state.on_focus(true);
    assert_eq!(state, WindowFocusActivation::JustFocused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Activating), PressActivation::Activating);
    assert_eq!(state, WindowFocusActivation::Focused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Ordinary), PressActivation::Ordinary);

    // 2. Platform says ordinary (click after Alt-Tab or Cmd-Tab).
    let mut state = WindowFocusActivation::Unfocused;
    state.on_focus(true);
    assert_eq!(state.on_mouse_press(PlatformActivation::Ordinary), PressActivation::Ordinary);
    assert_eq!(state, WindowFocusActivation::Focused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Ordinary);

    // 3. Platform says nothing (X11 / Wayland / web / headless).
    let mut state = WindowFocusActivation::Unfocused;
    state.on_focus(true);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Unknown);
    assert_eq!(state, WindowFocusActivation::Focused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Ordinary);
}

#[test]
fn repeated_focus_true_does_not_regress_focused_state_and_blur_resets_to_unfocused() {
    let mut state = WindowFocusActivation::Unfocused;
    state.on_focus(true);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Unknown);
    assert_eq!(state, WindowFocusActivation::Focused);

    // Duplicate Focused(true) keeps Focused so the next click stays Ordinary.
    state.on_focus(true);
    assert_eq!(state, WindowFocusActivation::Focused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Ordinary);

    // Losing focus resets to Unfocused; regaining focus returns to JustFocused.
    state.on_focus(false);
    assert_eq!(state, WindowFocusActivation::Unfocused);
    state.on_focus(true);
    assert_eq!(state, WindowFocusActivation::JustFocused);
    assert_eq!(state.on_mouse_press(PlatformActivation::Unknown), PressActivation::Unknown);
}

#[test]
fn explicit_platform_activating_overrides_focused_state() {
    let mut state = WindowFocusActivation::Focused;
    assert_eq!(state.on_mouse_press(PlatformActivation::Activating), PressActivation::Activating);
    assert_eq!(state, WindowFocusActivation::Focused);
}

#[test]
fn thread_local_scope_nests_and_restores_cleanly() {
    assert_eq!(current(), PlatformActivation::Unknown);
    {
        let _outer = scope(PlatformActivation::Ordinary);
        assert_eq!(current(), PlatformActivation::Ordinary);
        {
            let _inner = scope(PlatformActivation::Activating);
            assert_eq!(current(), PlatformActivation::Activating);
        }
        assert_eq!(current(), PlatformActivation::Ordinary);
    }
    assert_eq!(current(), PlatformActivation::Unknown);
}

#[test]
fn vendored_winit_and_patch_preserve_macos_first_mouse_tracking() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let view = std::fs::read_to_string(root.join("vendor/winit/src/platform_impl/macos/view.rs"))
        .expect("read vendor/winit macos/view.rs");
    let macos = std::fs::read_to_string(root.join("vendor/winit/src/platform/macos.rs"))
        .expect("read vendor/winit platform/macos.rs");
    let patch = std::fs::read_to_string(root.join("vendor/winit.patch"))
        .expect("read vendor/winit.patch");

    assert!(view.contains("static FIRST_MOUSE"), "WinitView must track accepted first-mouse events");
    assert!(view.contains("pub(crate) fn current_event_is_first_mouse() -> bool"));
    assert!(macos.contains("pub fn current_event_is_first_mouse() -> bool"));
    for needle in ["static FIRST_MOUSE", "pub fn current_event_is_first_mouse() -> bool"] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves macOS first-mouse tracking"
        );
    }
}