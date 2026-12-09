//! Builder contract tests for `on_active_trim` and `clear_on_active_trim` across `App`,
//! `WindowSpec`, and `SharedWindowSpec` (including literal struct compatibility).

use crate::{App, AppSpec, Cx, Env, Runtime, SharedWindowSpec, Tx, WindowOptions, WindowSpec, el};

#[derive(Default)]
struct TrimState {
    log: Vec<&'static str>,
}

fn empty_view(_: &TrimState, _: &mut Cx<TrimState>) -> crate::El {
    el().size(120.0, 80.0)
}

fn spec() -> AppSpec<TrimState> {
    AppSpec::new("Trim", (120.0, 80.0), TrimState::default, empty_view)
}

fn trim_first(s: &mut TrimState, _: &mut Tx) -> bool {
    s.log.push("first");
    false
}

fn trim_second(s: &mut TrimState, _: &mut Tx) -> bool {
    s.log.push("second");
    true
}

fn rest_hook(s: &mut TrimState, _: &mut Tx) -> bool {
    s.log.push("rest");
    false
}

fn memory_warning_hook(s: &mut TrimState, _: &mut Tx) -> bool {
    s.log.push("memory_warning");
    false
}

#[test]
fn app_on_active_trim_defaults_none_replaces_clears_and_is_independent_of_on_rest() {
    let default_app = App::new(spec());
    assert!(default_app.on_active_trim.is_none());
    assert!(default_app.on_rest.is_none());

    // Replacing an earlier hook keeps only the latest callback and leaves on_rest /
    // on_memory_warning untouched.
    let replaced = App::new(spec())
        .on_rest(rest_hook)
        .on_memory_warning(memory_warning_hook)
        .on_active_trim(trim_first)
        .on_active_trim(trim_second);
    assert!(replaced.on_rest.is_some());
    assert!(replaced.on_memory_warning.is_some());
    let f = replaced.on_active_trim.expect("replacement hook installed");

    let mut rt = Runtime::new(
        TrimState::default(),
        empty_view,
        (120.0, 80.0),
        Env::default(),
    );
    let changed = rt.update_if(f);
    assert!(changed, "replacement hook return value preserved");
    assert_eq!(rt.state.log, vec!["second"]);

    // Explicit clear drops the active-trim hook without disturbing on_rest or on_memory_warning.
    let cleared = replaced.clear_on_active_trim();
    assert!(cleared.on_active_trim.is_none());
    assert!(cleared.on_rest.is_some());
    assert!(cleared.on_memory_warning.is_some());

    // Clearing an already-empty App is a no-op, and re-registering after clear works.
    let re_armed = App::new(spec())
        .clear_on_active_trim()
        .on_active_trim(trim_first);
    let f = re_armed
        .on_active_trim
        .expect("re-registered hook installed");
    let changed = rt.update_if(f);
    assert!(!changed);
    assert_eq!(rt.state.log, vec!["second", "first"]);
}

#[test]
fn window_spec_and_shared_window_spec_support_replace_clear_and_literal_construction() {
    // WindowSpec literal construction stays intact (no added fields on the literal struct).
    let literal = WindowSpec {
        key: "literal".into(),
        app: App::new(spec()),
        options: WindowOptions::default(),
        on_created: None,
    };
    assert!(literal.app.on_active_trim.is_none());

    // Forwarded builders on WindowSpec replace and clear cleanly.
    let via_spec = WindowSpec::new("secondary", spec())
        .on_rest(rest_hook)
        .on_active_trim(trim_first)
        .on_active_trim(trim_second);
    assert!(via_spec.app.on_active_trim.is_some());
    let mut rt = Runtime::new(
        TrimState::default(),
        empty_view,
        (120.0, 80.0),
        Env::default(),
    );
    assert!(rt.update_if(via_spec.app.on_active_trim.unwrap()));
    assert_eq!(rt.state.log, vec!["second"]);

    let via_spec_cleared = via_spec.clear_on_active_trim();
    assert!(via_spec_cleared.app.on_active_trim.is_none());
    assert!(via_spec_cleared.app.on_rest.is_some());

    // WindowSpec::from_app preserves the configured hook and lets callers override or clear it.
    let from_app = WindowSpec::from_app("cloned", App::new(spec()).on_active_trim(trim_first));
    assert!(from_app.app.on_active_trim.is_some());
    let from_app_cleared = from_app.clear_on_active_trim();
    assert!(from_app_cleared.app.on_active_trim.is_none());

    // SharedWindowSpec defaults to None (avoiding duplicate sweeps across peer windows unless
    // explicitly opted in) and supports replace and clear.
    let shared_default = SharedWindowSpec::new("peer", "Peer", (240.0, 180.0), empty_view);
    assert!(shared_default.on_active_trim.is_none());

    let shared_replaced = shared_default
        .on_active_trim(trim_first)
        .on_active_trim(trim_second);
    assert!(shared_replaced.on_active_trim.is_some());
    assert!(rt.update_if(shared_replaced.on_active_trim.unwrap()));
    assert_eq!(rt.state.log, vec!["second", "second"]);

    let shared_cleared = shared_replaced.clear_on_active_trim();
    assert!(shared_cleared.on_active_trim.is_none());
}
