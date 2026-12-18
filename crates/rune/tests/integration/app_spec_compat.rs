use rune::{App, AppSpec, Chrome, Cx, El, WindowSpec};

// Exactly the public field set at 32a1715. Deliberately exhaustive: adding a required field
// must fail compilation here rather than first in a downstream Hex or Rooms checkout.
fn legacy_spec() -> AppSpec<()> {
    AppSpec {
        title: "Legacy consumer".into(),
        size: (640.0, 480.0),
        min_size: None,
        init: || (),
        view: |_: &(), _: &mut Cx<()>| -> El { rune::el() },
        scenes: &[],
        fonts: &[],
        families: ("Inter", "Inter"),
        setup: None,
        poll: None,
        on_key: None,
    }
}

#[test]
fn legacy_exhaustive_literal_and_chrome_builders_compile() {
    let _ = App::new(legacy_spec()).chrome(Chrome::DEFAULT);
    let _ = WindowSpec::new("legacy", legacy_spec()).chrome(Chrome::DEFAULT);
}

#[test]
fn app_spec_accepts_static_and_runtime_titles() {
    use std::borrow::Cow;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        rune::el()
    }

    let borrowed = AppSpec::new("Static", (320.0, 200.0), || (), view);
    assert!(matches!(borrowed.title, Cow::Borrowed("Static")));
    let rt_borrowed = App::new(borrowed).headless_runtime((320.0, 200.0), rune::Env::default());
    assert_eq!(rt_borrowed.window_title(), Some("Static"));

    let owned = AppSpec::new(String::from("Files - src"), (320.0, 200.0), || (), view);
    assert!(matches!(owned.title, Cow::Owned(ref s) if s == "Files - src"));
    let rt_owned = App::new(owned).headless_runtime((320.0, 200.0), rune::Env::default());
    assert_eq!(rt_owned.window_title(), Some("Files - src"));

    let without_init =
        AppSpec::<()>::without_init(String::from("Untitled 2"), (320.0, 200.0), view);
    assert_eq!(without_init.title, "Untitled 2");
    let rt_without_init = without_init
        .with_state(())
        .headless_runtime((320.0, 200.0), rune::Env::default());
    assert_eq!(rt_without_init.window_title(), Some("Untitled 2"));
}
