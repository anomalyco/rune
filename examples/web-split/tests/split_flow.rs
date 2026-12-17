//! Headless `rune_headless::split` integration tests for `examples/web-split`.
//!
//! Verifies shell isolation on Overview, first-open placeholder -> interactive feature transitions
//! for both `settings` and `dashboard`, blocked `Fetch(503)` recovery via the `Retry` button, and
//! fail-fast `SplitError::Stale` handling without automatic retries — all on the virtual clock.

#![forbid(unsafe_code)]

use rune::lazy::{LazyError, LazyState};
use rune::{Env, Runtime};
use rune_headless::split::{self, SplitError};
use rune::rune_json::Value;
use web_split::{State, Tab, app};

const DT: f64 = 1.0 / 60.0;
const SIZE: (f32, f32) = (760.0, 520.0);

fn find_node<'a>(node: &'a Value, pred: &impl Fn(&Value) -> bool) -> Option<&'a Value> {
    if pred(node) {
        return Some(node);
    }
    node.get("children")?
        .as_array()?
        .iter()
        .find_map(|child| find_node(child, pred))
}

fn by_key<'a>(tree: &'a Value, key: &str) -> Option<&'a Value> {
    find_node(tree, &|n| n.get("key").and_then(Value::as_str) == Some(key))
}

fn boot_runtime() -> Runtime<State> {
    let mut rt = app().headless_runtime(SIZE, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn overview_shell_stays_isolated_without_calling_any_split_chunk() {
    let _scope = split::scope();
    let mut rt = boot_runtime();

    rt.frame(DT);
    let tree = rt.accessibility_json();

    assert_eq!(rt.state.tab, Tab::Overview);
    assert!(
        by_key(&tree, "overview-panel").is_some(),
        "Overview shell panel must render immediately on launch"
    );
    assert!(by_key(&tree, "settings-panel").is_none());
    assert!(by_key(&tree, "dashboard-panel").is_none());
    assert!(
        split::calls().is_empty(),
        "Overview shell must not invoke any #[rune::split] chunk on startup: {:?}",
        split::calls()
    );
}

#[test]
fn first_open_renders_placeholder_then_releases_into_interactive_settings_and_dashboard() {
    let _scope = split::scope();
    let mut rt = boot_runtime();

    // Hold `settings` before opening the Settings tab to observe the keyed placeholder.
    split::hold("settings");
    rt.click("tab-settings");
    rt.frame(DT);

    assert_eq!(rt.state.tab, Tab::Settings);
    assert_eq!(split::calls(), vec!["settings"]);
    assert!(!split::called("dashboard"));
    assert_eq!(split::pending_count("settings"), 1);

    let pending_tree = rt.accessibility_json();
    assert!(
        by_key(&pending_tree, "placeholder-settings").is_some(),
        "Settings tab must render keyed placeholder while chunk load is pending"
    );
    let pending_region = by_key(&pending_tree, "settings-panel")
        .expect("Settings region landmark must stay mounted while chunk load is pending");
    assert!(
        pending_region
            .get("states")
            .and_then(Value::as_array)
            .is_some_and(|states| states.iter().any(|st| st == "busy")),
        "Settings region must advertise busy state while loading"
    );
    assert!(by_key(&pending_tree, "settings-metrics").is_none());

    // Release `settings` and verify interactive controls mutate state.
    split::release("settings");
    rt.frame(DT);

    let ready_tree = rt.accessibility_json();
    assert!(by_key(&ready_tree, "placeholder-settings").is_none());
    let ready_region = by_key(&ready_tree, "settings-panel")
        .expect("Settings region landmark must remain mounted when ready");
    assert!(
        ready_region
            .get("states")
            .and_then(Value::as_array)
            .is_none_or(|states| !states.iter().any(|st| st == "busy")),
        "Settings region must clear busy state once ready"
    );
    assert!(by_key(&ready_tree, "settings-metrics").is_some());
    assert!(by_key(&ready_tree, "settings-audit-kv").is_some());

    let before_telemetry = rt.state.telemetry_enabled;
    rt.click("toggle-telemetry");
    rt.frame(DT);
    assert_ne!(
        rt.state.telemetry_enabled, before_telemetry,
        "Clicking toggle-telemetry inside lazy settings chunk must update app state"
    );

    // Now open `dashboard` while held, inspect its placeholder, release, and toggle filter state.
    split::hold("dashboard");
    rt.click("tab-dashboard");
    rt.frame(DT);

    assert_eq!(rt.state.tab, Tab::Dashboard);
    assert_eq!(split::pending_count("dashboard"), 1);
    assert!(by_key(&rt.accessibility_json(), "placeholder-dashboard").is_some());

    split::release("dashboard");
    rt.frame(DT);

    let dash_tree = rt.accessibility_json();
    assert!(by_key(&dash_tree, "placeholder-dashboard").is_none());
    assert!(by_key(&dash_tree, "dashboard-panel").is_some());
    assert!(by_key(&dash_tree, "dashboard-metrics").is_some());
    assert!(by_key(&dash_tree, "dashboard-audit-kv").is_some());

    assert!(!rt.state.filter_errors_only);
    rt.click("toggle-errors-only");
    rt.frame(DT);
    assert!(rt.state.filter_errors_only);
}

#[test]
fn blocked_chunk_surfaces_fetch_503_error_and_recovers_via_retry_button() {
    let _scope = split::scope();
    let mut rt = boot_runtime();

    split::hold("settings");
    rt.click("tab-settings");
    rt.frame(DT);
    assert_eq!(split::call_count("settings"), 1);
    assert!(by_key(&rt.accessibility_json(), "placeholder-settings").is_some());

    // Exhaust initial attempt + 2 automatic exponential-backoff retries with Fetch(503).
    split::fail("settings", SplitError::Fetch(503));
    rt.frame(DT);
    // Advance past first backoff window (0.25s) -> attempt 2 parks, then fail it.
    rt.frame(0.5);
    assert_eq!(split::call_count("settings"), 2);
    split::fail("settings", SplitError::Fetch(503));
    rt.frame(DT);
    // Advance past second backoff window (0.5s) -> attempt 3 parks, then fail it.
    rt.frame(1.0);
    assert_eq!(split::call_count("settings"), 3);
    split::fail("settings", SplitError::Fetch(503));
    rt.frame(DT);

    assert_eq!(
        rt.state.settings.error(),
        Some(&LazyError::Load(SplitError::Fetch(503)))
    );
    let failed_tree = rt.accessibility_json();
    assert!(
        by_key(&failed_tree, "failed-settings").is_some(),
        "Settings tab must surface failed-settings panel after Fetch(503) retries exhaust"
    );
    assert!(
        by_key(&failed_tree, "retry-settings").is_some(),
        "Failed panel must expose a clickable retry-settings button"
    );
    let failed_anns = rt.take_announcements();
    assert_eq!(failed_anns.len(), 1, "Failed chunk settle must emit one live-region announcement");
    assert_eq!(failed_anns[0].1, rune::LiveRegion::Polite);
    assert!(failed_anns[0].0.contains("Settings failed to load"));

    // Unblock `settings` and click the Retry button to recover cleanly.
    split::release("settings");
    rt.click("retry-settings");
    rt.frame(DT);

    assert_eq!(split::call_count("settings"), 4);
    assert!(rt.state.settings.is_ready());
    let recovered = rt.accessibility_json();
    assert!(by_key(&recovered, "failed-settings").is_none());
    assert!(by_key(&recovered, "settings-panel").is_some());
}

#[test]
fn stale_build_error_fails_fast_without_automatic_retries() {
    let _scope = split::scope();
    let mut rt = boot_runtime();

    let stale = SplitError::stale("aaaabbbbccccdddd", "1111222233334444");
    split::fail_next("dashboard", stale.clone());

    rt.click("tab-dashboard");
    rt.frame(DT);

    assert_eq!(split::call_count("dashboard"), 1);
    assert_eq!(
        rt.state.dashboard.error(),
        Some(&LazyError::Load(stale))
    );
    let failed_tree = rt.accessibility_json();
    assert!(by_key(&failed_tree, "failed-dashboard").is_some());
    assert!(by_key(&failed_tree, "retry-dashboard").is_some());

    // Advance the virtual clock well past normal backoff windows: Stale MUST NOT auto-retry.
    for _ in 0..10 {
        rt.frame(1.0);
    }
    assert_eq!(
        split::call_count("dashboard"),
        1,
        "SplitError::Stale must fail fast without scheduling automatic retries"
    );
    assert!(matches!(
        rt.state.dashboard.state(),
        LazyState::Failed(LazyError::Load(SplitError::Stale { .. }))
    ));

    // Manual Retry button still lets the user recover once a fresh chunk is available.
    rt.click("retry-dashboard");
    rt.frame(DT);
    assert_eq!(split::call_count("dashboard"), 2);
    assert!(rt.state.dashboard.is_ready());
    assert!(by_key(&rt.accessibility_json(), "dashboard-panel").is_some());
}