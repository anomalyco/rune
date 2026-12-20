#![forbid(unsafe_code)]

use rune_motion::{NodeId, Rect as MRect};

use super::MemoReuseCache;
use crate::runtime::HashMap;

#[test]
fn checkout_syncs_tables_gauge_when_measurement_is_abandoned() {
    let mut cache = MemoReuseCache::default();
    let origins = Vec::<[f32; 2]>::with_capacity(128);
    let mut overrides: HashMap<NodeId, MRect> = HashMap::default();
    overrides.reserve(32);
    cache.recycle_geom_scratch(origins, overrides, false);

    let retained = Vec::<[f32; 2]>::with_capacity(64);
    cache.recycle_geom_scratch(retained, HashMap::default(), true);

    let mut windowed = HashMap::default();
    windowed.reserve(16);
    let kept_lists: Vec<(String, Vec<bool>)> = Vec::with_capacity(16);
    cache.recycle_windowed(windowed, kept_lists);

    assert!(cache.table_and_scratch_bytes() > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.table_bytes(), cache.table_and_scratch_bytes());
    }

    // Checking out `take_measure_scratch` and dropping without recycling (abandoned measurement)
    // leaves only `retained_origins_scratch` accounted in `tables_gauge`.
    let taken = cache.take_measure_scratch();
    let remaining_expected = cache.table_and_scratch_bytes();
    assert!(remaining_expected > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(cache.table_bytes(), remaining_expected);
    }
    drop(taken);

    // Checking out `take_retained_origins_scratch` and dropping drops `tables_gauge` to 0.
    let taken_retained = cache.take_retained_origins_scratch();
    assert_eq!(cache.table_and_scratch_bytes(), 0);
    assert_eq!(cache.table_bytes(), 0);
    drop(taken_retained);
}
