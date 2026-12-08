use super::*;

fn fill(rt: &Runtime<Real>, key: &str) -> Color {
    find(rt, key).unwrap_or_else(|| panic!("no {key}")).fill
}

#[test]
fn the_chrome_follows_the_apps_own_dark_setting() {
    let mut rt = runtime_with(base().dark(|s| s.count >= 100), Some(Some("Fade".into())), true);
    assert_eq!(fill(&rt, "playground"), tok::theme(false).bg, "the real state says light");
    rt.state.count = 100;
    rt.update(|_, _| {});
    for _ in 0..60 { rt.frame(DT); }
    assert_eq!(fill(&rt, "playground"), tok::theme(true).bg, "though the system is light");
    assert_eq!(find(&rt, "playground-theme").and_then(|e| e.label).as_deref(), Some("Dark appearance"), "and the stage starts dark with it");
}

#[test]
fn without_it_the_chrome_follows_the_system() {
    let mut rt = runtime(Some(Some("Fade".into())));
    rt.state.count = 100;
    rt.update(|_, _| {});
    for _ in 0..60 { rt.frame(DT); }
    assert_eq!(fill(&rt, "playground"), tok::theme(false).bg);
}

#[derive(Default)]
struct EnvApp {
    dark: bool,
}

#[derive(Default)]
struct EnvCard;

fn env_label(env: Env) -> String {
    format!("{}:{}", env.system_dark, env.scale)
}

fn env_app_view(_: &EnvApp, cx: &mut Cx<EnvApp>) -> El {
    text(env_label(cx.env())).key("env-probe")
}

fn env_card_view(_: &EnvCard, cx: &mut Cx<EnvCard>) -> El {
    text(env_label(cx.env())).key("env-probe")
}

fn env_page_view(_: &EnvApp, cx: &mut Cx<EnvApp>) -> El {
    text(env_label(cx.env())).key("env-probe")
}

#[allow(clippy::type_complexity)]
static ENV_SCENES: &[(&str, fn(&mut EnvApp))] = &[("Scenes/Sample", |_| {})];

fn env_runtime(window_env: Env, app_dark: Option<fn(&EnvApp) -> bool>) -> Runtime<EnvApp> {
    let mut playground = Playground::<EnvApp>::new()
        .enabled(true)
        .story(Story::new("Stories/Card", EnvCard::default, env_card_view))
        .page("Pages/Live", env_page_view);
    if let Some(f) = app_dark {
        playground = playground.dark(f);
    }
    let mut spec = AppSpec::new("env-probe", (800.0, 500.0), EnvApp::default, env_app_view);
    spec.scenes = ENV_SCENES;
    let mut rt = crate::App::new(spec)
        .playground(playground)
        .headless_runtime((800.0, 500.0), window_env);
    rt.frame(0.0);
    rt
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = rt.elements().into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("no {key}"))
        .rect;
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(DT);
}

fn assert_stage_env(rt: &Runtime<EnvApp>, expected_dark: bool, expected_scale: f32) {
    let env = rt.playground_env().expect("playground_env should be Some while open");
    assert_eq!(env.system_dark, expected_dark);
    assert_eq!(env.scale, expected_scale);
    assert_eq!(
        rt.playground_element("env-probe").and_then(|e| e.text).as_deref(),
        Some(env_label(env).as_str()),
        "playground_env must match the Env passed to the stage view",
    );
}

#[test]
fn playground_env_is_none_when_unattached_disabled_or_closed() {
    let unattached = crate::App::new(AppSpec::new("none", (320.0, 200.0), EnvApp::default, env_app_view))
        .headless_runtime((320.0, 200.0), Env::new(false, 2.0));
    assert!(unattached.playground_env().is_none());

    let disabled = crate::App::new(AppSpec::new("off", (320.0, 200.0), EnvApp::default, env_app_view))
        .playground(Playground::new().enabled(false))
        .headless_runtime((320.0, 200.0), Env::new(true, 1.0));
    assert!(disabled.playground_env().is_none());

    let closed = env_runtime(Env::new(false, 2.0), None);
    assert!(closed.playground_env().is_none());
}

#[test]
fn playground_env_tracks_stage_appearance_switch_across_story_scene_and_page() {
    let mut rt = env_runtime(Env::new(false, 2.0), None);
    assert!(rt.playground_env().is_none());

    // Open a story in a light window: stage inherits light + scale 2.0.
    rt.open_playground("Stories/Card", None);
    assert_stage_env(&rt, false, 2.0);
    assert!(!rt.env.system_dark);

    // Before overriding with the switch, system appearance updates flow through.
    rt.set_system_dark(true);
    rt.frame(DT);
    assert_stage_env(&rt, true, 2.0);
    rt.set_system_dark(false);
    rt.frame(DT);
    assert_stage_env(&rt, false, 2.0);

    // Toggle stage to dark while the host window stays light.
    click_key(&mut rt, "playground-theme");
    assert!(!rt.env.system_dark, "host window stays light");
    assert_stage_env(&rt, true, 2.0);

    // The override holds across scenes and live pages, and stays pinned if system flips.
    rt.open_playground("Scenes/Sample", None);
    assert_stage_env(&rt, true, 2.0);
    rt.open_playground("Pages/Live", None);
    assert_stage_env(&rt, true, 2.0);

    // Toggle back to light on the stage.
    click_key(&mut rt, "playground-theme");
    assert_stage_env(&rt, false, 2.0);

    // System turning dark does not erase the explicit light stage override.
    rt.set_system_dark(true);
    rt.frame(DT);
    assert!(rt.env.system_dark);
    assert_stage_env(&rt, false, 2.0);

    // Closing clears playground_env to None; reopening restores the saved override.
    rt.update(|_, tx| tx.close_playground());
    rt.frame(DT);
    assert!(rt.playground_env().is_none());

    rt.open_playground("Stories/Card", None);
    assert_stage_env(&rt, false, 2.0);
}

#[test]
fn playground_env_starts_dark_in_dark_window_and_toggles_light() {
    let mut rt = env_runtime(Env::new(true, 1.5), None);
    rt.open_playground("Stories/Card", None);
    assert_stage_env(&rt, true, 1.5);

    click_key(&mut rt, "playground-theme");
    assert!(rt.env.system_dark, "host window stays dark");
    assert_stage_env(&rt, false, 1.5);
}

#[test]
fn playground_env_follows_app_dark_callback_until_stage_switch_overrides() {
    let mut rt = env_runtime(Env::new(false, 1.0), Some(|s| s.dark));
    rt.open_playground("Stories/Card", None);
    assert_stage_env(&rt, false, 1.0);

    // App's own dark setting flips to true while system stays light.
    rt.state.dark = true;
    rt.update(|_, _| {});
    rt.frame(DT);
    assert!(!rt.env.system_dark);
    assert_stage_env(&rt, true, 1.0);

    // Stage switch overrides app_dark to light, and keeps it light even if app state changes.
    click_key(&mut rt, "playground-theme");
    assert_stage_env(&rt, false, 1.0);

    rt.state.dark = false;
    rt.update(|_, _| {});
    rt.frame(DT);
    assert_stage_env(&rt, false, 1.0);

    rt.state.dark = true;
    rt.update(|_, _| {});
    rt.frame(DT);
    assert_stage_env(&rt, false, 1.0);
}
