use rune::*;

#[test]
fn window_panel_builders_preserve_exhaustive_literals_and_default_inference() {
    fn view(_: &(), _: &mut Cx<()>) -> El { el() }
    let spec = AppSpec {
        title: "compat".into(), size: (300.0, 100.0), min_size: None, init: || (), view,
        scenes: &[("scene", |_| {})], fonts: &[], families: ("Inter", "Inter"),
        setup: None, poll: Some(|_, _, _| false), on_key: Some(|_, _, _| false),
    };
    let mut options = WindowOptions::default()
        .transparent(true)
        .borderless(true)
        .click_through(false)
        .always_on_top(false)
        .visible(false)
        .resizable(false);
    options.min_size = None;
    let app = App::new(spec).on_focus(|_, _, _| {}).macos_window(MacWindowOptions::default().nonactivating_panel(true));
    let handle = app.handle();
    // Existing WindowSpec literals remain exhaustive too.
    let window = WindowSpec { key: "quick".into(), app, options, on_created: None }
        .on_focus(|_, _, _| {}).options(Default::default());
    let _ = window.options(WindowOptions::default().macos(|m| {
        m.nonactivating_panel(true).corner_radius(16.0).corner_curve_circular()
    }));
    handle.place(DisplayTarget::Primary, OverlayPlacement::FullScreen);
    let mut overlay = OverlaySpec::new("compat", (50.0, 50.0), view)
        .edge(ScreenEdge::Top)
        .margin(0.0)
        .align(Align::Center)
        .inset(0.0)
        .interactive(true);
    overlay.interactive = true;
    let _ = overlay.on_focus(|_, _, _| {}).options(Default::default());
    let _ = WindowSpec::new("launcher", AppSpec::new("launcher", (300.0, 100.0), || (), view))
        .options(WindowOptions::launcher_panel()).on_ready(|w| { assert!(w.is_ready()); });
    let _ = App::new(AppSpec::new("launcher", (300.0, 100.0), || (), view))
        .window_options(WindowOptions::launcher_panel()).on_ready(|_| {}).window_options(Default::default());
}
