use super::*;

fn typing() -> Playground<Real> {
    base().typing(|s| s.typing).trigger("big", 't', "Type", |s, _| s.typing = true)
}

fn typed(rt: &Runtime<Real>) -> String {
    live_of(rt).and_then(|p| p.scene()).map(|s| s.state.typed.clone()).unwrap_or_default()
}

#[test]
fn while_the_stage_is_typing_its_on_key_gets_keys_before_the_playground() {
    let mut rt = runtime_with(typing(), Some(Some("big".into())), true);
    letter(&mut rt, "t");
    rt.frame(DT);
    for c in ["j", "r", "t", "2"] { letter(&mut rt, c); }
    assert_eq!((typed(&rt), selected(&rt)), ("jrt2".into(), 0), "letters, R and triggers are the stage's");
    press(&mut rt, Key::Down);
    assert_eq!(selected(&rt), 1, "what on_key refuses still reaches the playground");
}

#[test]
fn without_typing_the_playground_keeps_its_keys() {
    let mut rt = runtime_with(base().trigger("big", 't', "Type", |s, _| s.typing = true), Some(Some("big".into())), true);
    letter(&mut rt, "t");
    rt.frame(DT);
    letter(&mut rt, "j");
    assert_eq!(selected(&rt), 1);
}

#[test]
fn lean_browser_runtime_hooks_preserve_stage_predicate_and_routing() {
    let hooks = crate::tooling::lean_browser_runtime_hooks();
    for key in [
        "playground-stage-0",
        "playground-stage-1",
        "playground-stage-42",
        "playground-stage-4294967295",
    ] {
        assert!((hooks.is_playground_stage)(key), "expected stage key: {key}");
        assert_eq!((hooks.is_playground_stage)(key), is_stage(key));
    }
    for key in [
        "",
        "playground-stage-",
        "playground-stage-abc",
        "playground-stage--1",
        "playground-stage-4294967296",
        "playground-stage-ring",
        "playground-stage-controls",
        "playground-side",
        "playground-closed",
        "field",
    ] {
        assert!(!(hooks.is_playground_stage)(key), "expected non-stage key: {key}");
        assert_eq!((hooks.is_playground_stage)(key), is_stage(key));
    }
    assert!(!(crate::runtime::tooling_hooks::DEFAULT_RUNTIME_TOOLING_HOOKS.is_playground_stage)("playground-stage-0"));
    assert!(!(hooks.interaction_on)());
    assert!(!(hooks.interaction_active)());

    let mut rt = runtime_with(base(), Some(Some("big".into())), true);
    let stage_key = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .find(|k| (hooks.is_playground_stage)(k))
        .expect("open playground mounts a stage key");
    assert!(stage_key.starts_with("playground-stage-"));
    assert!(rt.tree.under(rt.tree.app_root(), hooks.is_playground_stage));
    assert!(!rt.tree.under(0, hooks.is_playground_stage));

    tap(&mut rt, "playground-item-0");
    assert_eq!(region(&rt), Region::List);
    let before = selected(&rt);
    tap(&mut rt, "field");
    assert_eq!(focused(&rt).as_deref(), Some("field"));
    let field_idx = rt.focused_index().expect("stage field is focused");
    assert!(rt.tree.under(field_idx, hooks.is_playground_stage));
    assert_eq!(region(&rt), Region::Stage, "focus inside stage must route keyboard to Stage, not List");
    letter(&mut rt, "j");
    assert_eq!(selected(&rt), before, "typing in the focused stage field must not move the story list");
    escape(&mut rt);
    escape(&mut rt);
    assert_eq!(region(&rt), Region::List);
}
