use super::{ScrollBars, WindowsCache};

#[test]
fn windows_cache_paint_generation_starts_zero_then_advances_on_change() {
    let cache = WindowsCache::new();
    assert_eq!(cache.paint_generation(), 0, "unset cache must report 0 so first paint syncs");
    let _ = cache.get_or_init(|| ScrollBars::WhenScrolling);
    let first = cache.paint_generation();
    assert_eq!(first, 1, "populated cache reports non-zero stamp");
    assert!(!cache.refresh(ScrollBars::WhenScrolling).1);
    assert_eq!(cache.paint_generation(), first, "no-op refresh keeps stamp stable");
    assert!(cache.refresh(ScrollBars::Always).1);
    let second = cache.paint_generation();
    assert!(second > first, "real preference change advances stamp");
}
