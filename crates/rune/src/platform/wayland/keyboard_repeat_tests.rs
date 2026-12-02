//! Guards for vendored winit's Wayland `WlKeyboard` repeat lifecycle (#3158).

/// Guards the vendored-winit Wayland keyboard seam: foreign surfaces sharing the Wayland
/// connection (such as layer-shell overlays) must not arm winit's calloop repeat timer, and a
/// running repeat must stop once its winit window is closed or unfocused instead of waking the
/// event loop at the repeat rate, while keeping normal focused-window repeat defaults intact.
#[test]
fn vendored_winit_wayland_keyboard_repeat_guards_and_patch() {
    let keyboard_rs = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit/src/platform_impl/linux/wayland/seat/keyboard/mod.rs"
    ))
    .expect("read vendor/winit Wayland seat/keyboard/mod.rs");

    let enter_arm = keyboard_rs
        .split("WlKeyboardEvent::Enter { surface, .. } => {")
        .nth(1)
        .and_then(|s| s.split("WlKeyboardEvent::Leave { surface, .. } => {").next())
        .expect("WlKeyboardEvent::Enter arm");

    let leave_arm = keyboard_rs
        .split("WlKeyboardEvent::Leave { surface, .. } => {")
        .nth(1)
        .and_then(|s| {
            s.split("WlKeyboardEvent::Key { key, state: WEnum::Value(WlKeyState::Pressed), .. } => {")
                .next()
        })
        .expect("WlKeyboardEvent::Leave arm");

    let press_arm = keyboard_rs
        .split("WlKeyboardEvent::Key { key, state: WEnum::Value(WlKeyState::Pressed), .. } => {")
        .nth(1)
        .and_then(|s| {
            s.split("WlKeyboardEvent::Key { key, state: WEnum::Value(WlKeyState::Released), .. } => {")
                .next()
        })
        .expect("WlKeyboardEvent::Key Pressed arm");

    let release_arm = keyboard_rs
        .split("WlKeyboardEvent::Key { key, state: WEnum::Value(WlKeyState::Released), .. } => {")
        .nth(1)
        .and_then(|s| s.split("WlKeyboardEvent::Modifiers {").next())
        .expect("WlKeyboardEvent::Key Released arm");

    let modifiers_arm = keyboard_rs
        .split("WlKeyboardEvent::Modifiers {")
        .nth(1)
        .and_then(|s| s.split("WlKeyboardEvent::RepeatInfo { rate, delay } => {").next())
        .expect("WlKeyboardEvent::Modifiers arm");

    // Enter must drop any active repeat before the `state.windows` lookup and clear `window_id`
    // when the entered surface is not a winit window (e.g. a layer-shell overlay).
    let enter_stop_pos = enter_arm
        .find("stop_repeat(keyboard_state);")
        .expect("Enter arm must call stop_repeat");
    let enter_lookup_pos = enter_arm
        .find("state.windows.get_mut().get(&window_id)")
        .expect("Enter arm must look up window");
    assert!(
        enter_stop_pos < enter_lookup_pos,
        "Enter must drop any existing repeat before returning for a foreign surface",
    );
    let enter_none_branch = enter_arm
        .split("None => {")
        .nth(1)
        .and_then(|s| s.split("},").next())
        .expect("Enter None branch");
    assert!(
        enter_none_branch.contains("*data.window_id.lock().unwrap() = None;"),
        "Enter for a foreign surface must clear data.window_id before returning",
    );

    // Leave must still clear stale `data.window_id` even when the window was already reaped.
    let leave_none_branch = leave_arm
        .split("None => {")
        .nth(1)
        .and_then(|s| s.split("},").next())
        .expect("Leave None branch");
    assert!(
        leave_none_branch.contains("!state.windows.get_mut().contains_key(&id)")
            && leave_none_branch.contains("*current = None;"),
        "Leave for an absent/reaped window must clear a stale data.window_id",
    );

    // Key::Pressed must require a live focused winit window before delivering or arming repeat.
    let press_before_timer = press_arm
        .split(".insert_source(timer,")
        .next()
        .expect("press arm before insert_source");
    let press_focus_pos = press_before_timer
        .find("focused_window_id(")
        .expect("Key::Pressed must check focused_window_id");
    let press_input_pos = press_before_timer
        .find("key_input(")
        .expect("Key::Pressed must call key_input");
    let press_timer_pos = press_before_timer
        .find("Timer::from_duration(delay)")
        .expect("Key::Pressed must arm Timer::from_duration");
    assert!(
        press_focus_pos < press_input_pos && press_input_pos < press_timer_pos,
        "Key::Pressed must verify a live focused winit window before key_input and Timer arming",
    );
    assert!(
        press_before_timer.contains("stop_repeat(keyboard_state);"),
        "Key::Pressed must clear any stale repeat if no live winit window is focused",
    );

    // Repeat timer callback must verify the focused window is still live before setting
    // `state.dispatched_events = true` or delivering a repeat, and drop itself otherwise.
    let timer_cb = press_arm
        .split(".insert_source(timer,")
        .nth(1)
        .expect("repeat timer callback");
    let cb_focus_pos = timer_cb
        .find("focused_window_id(")
        .expect("repeat timer callback must check focused_window_id");
    let cb_drop_pos = timer_cb
        .find("keyboard_state.current_repeat = None;")
        .expect("repeat timer callback must clear current_repeat when dropping");
    let cb_dispatched_pos = timer_cb
        .find("state.dispatched_events = true;")
        .expect("repeat timer callback must still mark dispatched_events for live repeats");
    assert!(
        cb_focus_pos < cb_drop_pos && cb_drop_pos < cb_dispatched_pos,
        "repeat timer callback must check live focus and drop before setting dispatched_events",
    );
    assert!(
        timer_cb.contains("keyboard_state.repeat_token = None;")
            && timer_cb.contains("return TimeoutAction::Drop;")
            && timer_cb.contains("RepeatInfo::Repeat { gap, .. } => TimeoutAction::ToDuration(gap)"),
        "repeat timer callback must drop unfocused/closed timers and keep live RepeatInfo::Repeat cadence",
    );

    // Default RepeatInfo cadence (25 Hz / 40 ms gap, 200 ms delay) must remain unchanged.
    assert!(
        keyboard_rs.contains(
            "Self::Repeat { gap: Duration::from_millis(40), delay: Duration::from_millis(200) }"
        ),
        "RepeatInfo::default() cadence must remain 40 ms gap and 200 ms delay",
    );

    // Release and Modifiers must also avoid targeting a dead window_id.
    assert!(
        release_arm.contains("focused_window_id(")
            && release_arm.contains("key_repeats(key)")
            && release_arm.contains("stop_repeat(keyboard_state);"),
        "Key::Released must guard key_input with focused_window_id and stop matching repeating keys",
    );
    assert!(
        modifiers_arm.contains("focused_window_id("),
        "Modifiers must guard event delivery with focused_window_id",
    );

    // `focused_window_id` must reject windows absent from `state.windows` or marked `closed`,
    // clearing stale `data.window_id` to `None`.
    let helper = keyboard_rs
        .split("fn focused_window_id(")
        .nth(1)
        .and_then(|s| s.split("fn key_input(").next())
        .expect("focused_window_id helper");
    assert!(
        helper.contains("windows.contains_key(&id)")
            && helper.contains("req.closed.load(Ordering::Relaxed)")
            && helper.contains("*window_id = None;"),
        "focused_window_id must require presence in windows, !closed, and clear stale ids",
    );

    // `vendor/winit.patch` must carry the keyboard repeat hunk so `scripts/vendor-winit.sh`
    // preserves the fix across winit updates.
    let patch = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../vendor/winit.patch"
    ))
    .expect("read vendor/winit.patch");
    assert!(
        patch.contains("diff --git a/src/platform_impl/linux/wayland/seat/keyboard/mod.rs")
            && patch.contains("+fn focused_window_id(")
            && patch.contains("+                                    return TimeoutAction::Drop;"),
        "vendor/winit.patch must record the Wayland keyboard repeat focus guard",
    );
}
