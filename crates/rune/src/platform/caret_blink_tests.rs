use super::*;

#[test]
fn windows_caret_blink_handles_default_custom_clamp_and_infinite() {
    assert_eq!(windows_caret_blink(u32::MAX), None, "INFINITE disables blinking");
    assert_eq!(
        windows_caret_blink(0),
        Some(CaretBlinkTiming { on: 0.53, off: 0.53 }),
        "Win32 failure (0) falls back to 530 ms"
    );
    assert_eq!(
        windows_caret_blink(530),
        Some(CaretBlinkTiming { on: 0.53, off: 0.53 })
    );
    assert_eq!(
        windows_caret_blink(10),
        Some(CaretBlinkTiming { on: MIN_BLINK_MS / 1000.0, off: MIN_BLINK_MS / 1000.0 }),
        "tiny values clamp to minimum to prevent spin"
    );
    assert_eq!(
        windows_caret_blink(120_000),
        Some(CaretBlinkTiming { on: MAX_BLINK_MS / 1000.0, off: MAX_BLINK_MS / 1000.0 })
    );
}

#[test]
fn macos_caret_blink_handles_defaults_asymmetric_and_disabled() {
    assert_eq!(
        macos_caret_blink(None, None, false),
        Some(CaretBlinkTiming { on: 0.56, off: 0.56 }),
        "unset keys default to AppKit 560 ms"
    );
    assert_eq!(
        macos_caret_blink(Some(700.0), None, false),
        Some(CaretBlinkTiming { on: 0.7, off: 0.56 })
    );
    assert_eq!(
        macos_caret_blink(None, Some(400.0), false),
        Some(CaretBlinkTiming { on: 0.56, off: 0.4 })
    );
    assert_eq!(
        macos_caret_blink(Some(800.0), Some(300.0), false),
        Some(CaretBlinkTiming { on: 0.8, off: 0.3 })
    );
    assert_eq!(macos_caret_blink(Some(560.0), Some(0.0), false), None, "zero off disables blink");
    assert_eq!(macos_caret_blink(Some(0.0), Some(560.0), false), None, "zero on disables blink");
    assert_eq!(macos_caret_blink(Some(-10.0), Some(560.0), false), None);
    assert_eq!(macos_caret_blink(Some(f64::NAN), Some(560.0), false), None);
    assert_eq!(macos_caret_blink(Some(f64::INFINITY), Some(560.0), false), None);
    assert_eq!(
        macos_caret_blink(None, None, true),
        None,
        "Prefer non-blinking cursor disables blink"
    );
    assert_eq!(
        macos_caret_blink(Some(560.0), Some(560.0), true),
        None,
        "Prefer non-blinking cursor overrides explicit NSUserDefaults periods"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_current_caret_blink_returns_bounded_or_disabled() {
    if let Some(timing) = current() {
        let min = MIN_BLINK_MS / 1000.0;
        let max = MAX_BLINK_MS / 1000.0;
        assert!((min..=max).contains(&timing.on), "unexpected on period: {timing:?}");
        assert!((min..=max).contains(&timing.off), "unexpected off period: {timing:?}");
    }
}

#[test]
fn linux_caret_blink_halves_cycle_and_respects_disabled() {
    assert_eq!(linux_caret_blink(None, None), Some(CaretBlinkTiming::DEFAULT));
    assert_eq!(linux_caret_blink(Some(true), None), Some(CaretBlinkTiming::DEFAULT));
    assert_eq!(
        linux_caret_blink(Some(true), Some(1200)),
        Some(CaretBlinkTiming { on: 0.6, off: 0.6 }),
        "GTK 1200 ms cycle splits to 600 ms on / 600 ms off"
    );
    assert_eq!(
        linux_caret_blink(None, Some(1000)),
        Some(CaretBlinkTiming { on: 0.5, off: 0.5 })
    );
    assert_eq!(linux_caret_blink(Some(false), Some(1200)), None, "cursor-blink=false keeps caret solid");
    assert_eq!(linux_caret_blink(Some(false), None), None);
    assert_eq!(linux_caret_blink(Some(true), Some(0)), None, "0 ms cycle disables blink");
    assert_eq!(
        linux_caret_blink(Some(true), Some(20)),
        Some(CaretBlinkTiming { on: 0.05, off: 0.05 }),
        "tiny cycle clamps to minimum"
    );
}

#[test]
fn parses_kdeglobals_cursor_blink_rate() {
    assert_eq!(parse_kdeglobals_cursor_blink_ms("[KDE]\nCursorBlinkRate=1200\n"), Some(1200));
    assert_eq!(parse_kdeglobals_cursor_blink_ms("\u{feff}[KDE]\nCursorBlinkRate = 0\n"), Some(0));
    assert_eq!(parse_kdeglobals_cursor_blink_ms("[KDE]\nCursorBlinkRate=-1\n"), Some(0));
    assert_eq!(parse_kdeglobals_cursor_blink_ms("[General]\nCursorBlinkRate=1200\n"), None);
    assert_eq!(parse_kdeglobals_cursor_blink_ms("[KDE]\nCursorBlinkRate=bogus\n"), None);
}
