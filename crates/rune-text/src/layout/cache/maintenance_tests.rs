#![forbid(unsafe_code)]

use crate::{TextStyle, TextSystem};

#[test]
fn shrink_cache_uses_1_25x_hysteresis_and_keeps_layouts_gauge_exact() {
    let mut text = TextSystem::default();
    let style = TextStyle::new(14.0, 400.0);

    // Grow `layouts` to a 512-bucket table (`capacity == 448`).
    let mut held = Vec::with_capacity(160);
    for i in 0..320 {
        let layout = text.layout_rich(&format!("cache shrink entry {i:03}"), &[], style, 1.0, None);
        if i < 160 {
            held.push(layout);
        }
    }
    text.end_commit();
    let peak_cap = text.layouts.capacity();
    let peak_map_bytes = text.layouts.map_bytes();
    assert!(
        peak_cap >= 448,
        "320 entries should allocate a 512-bucket table, got cap {peak_cap}",
    );

    // Advance past the active trim age window without re-touching commit 0's entries so
    // `trim_unused()` drops the 160 unheld entries and retains the 160 held ones
    // (`len == 160`, `1.25x == 200 <= 224`).
    #[cfg(not(target_arch = "wasm32"))]
    let age_commits = super::super::evict::TRIM_MAX_AGE_COMMITS + 1;
    #[cfg(target_arch = "wasm32")]
    let age_commits = 1;
    for _ in 0..age_commits {
        text.end_commit();
    }
    text.trim_unused();

    assert_eq!(text.layouts.len(), 160);
    assert!(
        text.layouts.capacity() < peak_cap,
        "1.25x hysteresis must shrink 512-bucket table for 160 live entries (old 2x kept {peak_cap}), got {}",
        text.layouts.capacity(),
    );
    assert!(text.layouts.map_bytes() < peak_map_bytes);
    assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());

    // Repeat trim at the shrunk bucket count must be stable (no thrash).
    let shrunk_cap = text.layouts.capacity();
    text.trim_unused();
    assert_eq!(text.layouts.capacity(), shrunk_cap);
    assert_eq!(text.layouts.gauge_bytes(), text.layouts.heap_bytes());
    drop(held);
}
