#![forbid(unsafe_code)]

use super::MemoReuseCache;
use crate::runtime::HashMap;

#[test]
fn checkout_syncs_tables_gauge_when_measurement_is_abandoned() {
    let mut cache = MemoReuseCache::default();
    let mut windowed = HashMap::default();
    windowed.reserve(16);
    let kept_lists: Vec<(String, Vec<bool>)> = Vec::with_capacity(16);
    cache.recycle_windowed(windowed, kept_lists);

    assert!(cache.table_and_scratch_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.table_bytes(), cache.table_and_scratch_bytes());
    }

    // Checking out `take_measure_scratch` and dropping without recycling (abandoned measurement)
    // drops `tables_gauge` back to 0.
    let (taken_windowed, taken_kept) = cache.take_measure_scratch();
    assert_eq!(cache.table_and_scratch_bytes(), 0);
    assert_eq!(cache.table_bytes(), 0);
    drop((taken_windowed, taken_kept));
}
