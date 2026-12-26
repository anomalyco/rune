use std::sync::atomic::AtomicBool;

#[test]
fn parses_appkits_frame_string() {
    assert_eq!(crate::parse_size("1645 0 716 1084 0 0 1728 1084 "), Some((716.0, 1084.0)));
    assert_eq!(crate::parse_size("12 30"), None);
    assert_eq!(crate::parse_size(""), None);
}

#[test]
fn parse_size_rejects_non_finite_and_sub_unit_values() {
    assert_eq!(crate::parse_size("0 0 inf inf"), None);
    assert_eq!(crate::parse_size("0 0 -inf 100"), None);
    assert_eq!(crate::parse_size("0 0 100 inf"), None);
    assert_eq!(crate::parse_size("0 0 NaN 100"), None);
    assert_eq!(crate::parse_size("0 0 100 NaN"), None);
    assert_eq!(crate::parse_size("0 0 0.99 100"), None);
    assert_eq!(crate::parse_size("0 0 100 0.0"), None);
    assert_eq!(crate::parse_size("0 0 -10 100"), None);
    assert_eq!(crate::parse_size("0 0 1 1"), Some((1.0, 1.0)));
}

#[test]
#[allow(unsafe_code)]
fn parse_utf8_size_handles_null_and_invalid_utf8() {
    // SAFETY: null pointer is explicitly handled by `parse_utf8_size`.
    let from_null = unsafe { crate::parse_utf8_size(std::ptr::null()) };
    assert_eq!(from_null, None);

    // SAFETY: valid NUL-terminated C string literal.
    let from_valid = unsafe { crate::parse_utf8_size(c"1645 0 716 1084 0 0 1728 1084 ".as_ptr()) };
    assert_eq!(from_valid, Some((716.0, 1084.0)));

    // SAFETY: valid NUL-terminated C string literal with non-finite dimensions.
    let from_inf = unsafe { crate::parse_utf8_size(c"0 0 inf inf".as_ptr()) };
    assert_eq!(from_inf, None);

    let invalid_utf8: &[u8] = b"0 0 \xff 100\0";
    // SAFETY: NUL-terminated byte buffer containing invalid UTF-8.
    let from_invalid = unsafe { crate::parse_utf8_size(invalid_utf8.as_ptr().cast::<std::ffi::c_char>()) };
    assert_eq!(from_invalid, None);
}

#[test]
fn claim_launch_requires_env_and_main_thread_and_runs_once() {
    let guard = AtomicBool::new(false);
    let mut main_checks = 0usize;

    assert!(!crate::quiet::claim_launch(&guard, false, || {
        main_checks += 1;
        true
    }));
    assert_eq!(main_checks, 0);

    // Off-main-thread call must not claim the one-shot slot.
    assert!(!crate::quiet::claim_launch(&guard, true, || {
        main_checks += 1;
        false
    }));
    assert_eq!(main_checks, 1);

    // First main-thread call claims the slot.
    assert!(crate::quiet::claim_launch(&guard, true, || {
        main_checks += 1;
        true
    }));
    assert_eq!(main_checks, 2);

    // Subsequent calls short-circuit before probing the main thread again.
    assert!(!crate::quiet::claim_launch(&guard, true, || {
        main_checks += 1;
        true
    }));
    assert_eq!(main_checks, 2);
}

#[cfg(target_os = "macos")]
#[test]
fn off_main_thread_calls_are_safe_noops() {
    // Note: intentionally omits `crate::launch()` because `launch()` reads the process
    // environment (`MAC_APP_QUIET`), which would race with `busy_holds_a_marker_named_for_this_process`
    // below; `claim_launch_requires_env_and_main_thread_and_runs_once` covers the off-main-thread
    // guard for `launch()`.
    std::thread::spawn(|| {
        assert!(!crate::is_main_thread());
        assert!(!crate::remember_frame("RuneMacOffMainTest"));
        assert!(!crate::is_full_screen());
        crate::toggle_full_screen();
    })
    .join()
    .expect("worker thread panicked");
}

#[cfg(target_os = "macos")]
#[test]
#[allow(unsafe_code)]
fn busy_holds_a_marker_named_for_this_process() {
    let home = std::env::temp_dir().join(format!("rune-mac-busy-{}", std::process::id()));
    // SAFETY: the only test that reads or writes the environment.
    unsafe { std::env::set_var("HOME", &home) };
    let marker = home.join("Library/Caches/mac-app/busy").join(std::process::id().to_string());
    crate::busy(true);
    assert!(marker.exists());
    crate::busy(false);
    assert!(!marker.exists());
    std::fs::remove_dir_all(home).ok();
}
