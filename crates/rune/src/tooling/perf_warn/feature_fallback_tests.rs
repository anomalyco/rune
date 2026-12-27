use super::*;

#[test]
fn virtual_list_feature_disabled_warns_once_per_path_and_respects_silence() {
    let _clock = FakeStallClock::new();
    take_log();

    let site = std::panic::Location::caller();
    for _ in 0..3 {
        rune_runtime::runtime::tooling_hooks::virtual_list_feature_disabled(
            "root/eager_rows",
            Some(site),
            false,
        );
        rune_runtime::runtime::tooling_hooks::virtual_list_feature_disabled(
            "root/lazy_rows",
            Some(site),
            true,
        );
        rune_runtime::runtime::tooling_hooks::virtual_list_feature_disabled(
            "root/items",
            None,
            true,
        );
    }

    let log = take_log();
    assert_eq!(log.len(), 3, "expected one warning per distinct list path, got {log:?}");

    let loc = format!("{}:{}:", site.file(), site.line());
    assert!(
        log.iter().any(|entry| {
            entry.contains("\"root/eager_rows\"")
                && entry.contains(&loc)
                && entry.contains("is not windowed and mounts every row")
                && entry.contains("`virtual-list`")
                && entry.contains("default-features = false")
        }),
        "missing eager virtualize warning in {log:?}"
    );
    assert!(
        log.iter().any(|entry| {
            entry.contains("\"root/lazy_rows\"")
                && entry.contains(&loc)
                && entry.contains("builds no rows or items")
                && entry.contains("`virtual-list`")
        }),
        "missing lazy virtual_rows warning in {log:?}"
    );
    assert!(
        log.iter().any(|entry| {
            entry.contains("\"root/items\"")
                && !entry.contains("(at ")
                && entry.contains("builds no rows or items")
                && entry.contains("`virtual-list`")
        }),
        "missing site-less virtual_items warning in {log:?}"
    );

    let _off = FakeEnabled::new(false);
    rune_runtime::runtime::tooling_hooks::virtual_list_feature_disabled(
        "root/silenced_list",
        Some(site),
        false,
    );
    assert_eq!(
        take_log(),
        Vec::<String>::new(),
        "FakeEnabled(false) must silence virtual_list_feature_disabled warnings"
    );
}

#[test]
fn retained_paint_caret_blink_fallback_warns_once_and_respects_silence() {
    let _clock = FakeStallClock::new();
    take_log();

    for _ in 0..3 {
        rune_runtime::runtime::tooling_hooks::retained_paint_caret_blink_fallback();
    }

    let log = take_log();
    assert_eq!(log.len(), 1, "expected a single deduplicated warning, got {log:?}");
    assert!(
        log[0].contains("`retained-paint`")
            && log[0].contains("`partial-damage`")
            && log[0].contains("full paint build")
            && log[0].contains("default-features = false"),
        "unexpected warning text: {}",
        log[0]
    );

    // Run on a fresh thread with FakeEnabled(false) so the per-thread dedup slot is unseen.
    let silenced = std::thread::spawn(|| {
        let _clock = FakeStallClock::new();
        take_log();
        let _off = FakeEnabled::new(false);
        rune_runtime::runtime::tooling_hooks::retained_paint_caret_blink_fallback();
        take_log()
    })
    .join()
    .expect("spawned thread panicked");
    assert_eq!(
        silenced,
        Vec::<String>::new(),
        "FakeEnabled(false) must silence retained_paint_caret_blink_fallback warnings"
    );
}
