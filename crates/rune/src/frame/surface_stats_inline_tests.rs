use std::sync::Arc;
use std::time::Duration;

use super::*;

#[test]
fn surface_configure_count_tracks_totals_rates_summary_and_runtime_visibility() {
    use crate::{Env, Runtime, el};

    let mut meter = SurfaceMeter::new("main", Arc::default());
    let start = meter.started();
    let mut rt = Runtime::new((), |_: &(), _| el(), (200.0, 120.0), Env::new(true, 1.0));
    rt.core_mut().host.surface_stats = Some(meter.shared());

    assert_eq!(rt.surface_stats().unwrap().totals.configures, 0);

    meter.configured();
    meter.configured();
    let immediate = rt.surface_stats().expect("attached surface stats");
    assert_eq!(
        immediate.totals.configures, 2,
        "configures publish immediately to totals"
    );
    assert_eq!(
        immediate.per_second.configures, 0,
        "rates wait for a whole second"
    );
    assert!(
        immediate.summary().contains("2 configures"),
        "{}",
        immediate.summary()
    );

    assert!(meter.tick_at(start + Duration::from_secs(1)).is_none());
    let rolled = meter.shared().lock().unwrap().clone();
    assert_eq!(rolled.totals.configures, 2);
    assert_eq!(rolled.per_second.configures, 2);

    for _ in 0..60 {
        meter.redraw(true);
        meter.presented();
    }
    assert!(meter.tick_at(start + Duration::from_secs(2)).is_none());
    let steady = meter.shared().lock().unwrap().clone();
    assert_eq!(steady.totals.configures, 2);
    assert_eq!(steady.per_second.configures, 0);

    let stale = steady.aged(start + Duration::from_secs(5));
    assert_eq!(stale.totals.configures, 2);
    assert_eq!(stale.per_second.configures, 0);
}
