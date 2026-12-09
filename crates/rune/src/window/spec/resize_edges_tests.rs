use crate::{App, AppSpec, ResizeEdges, WindowOptions, WindowSpec, el};

fn spec() -> AppSpec<()> {
    AppSpec::new("editor", (800.0, 600.0), || (), |_, _| el())
}

#[test]
fn resize_edges_defaults_to_auto_and_builds_on_window_options() {
    assert_eq!(ResizeEdges::default(), ResizeEdges::Auto);
    assert_eq!(App::new(spec()).resize_edges, ResizeEdges::Auto);
    assert_eq!(WindowSpec::new("main", spec()).app.resize_edges, ResizeEdges::Auto);

    let configured: WindowOptions = WindowOptions::default().resize_edges(ResizeEdges::Never);
    assert_eq!(configured.resize_edges_override(), Some(ResizeEdges::Never));
}

#[test]
fn window_options_chains_resize_edges_with_macos_and_windows() {
    let opts = WindowOptions::default()
        .borderless(false)
        .resize_edges(ResizeEdges::Always)
        .macos(|mac| mac.shadow(false))
        .windows(|win| win.tool_window(true));
    assert_eq!(opts.resize_edges_override(), Some(ResizeEdges::Always));
    assert_eq!(opts.macos_options().shadow, Some(false));
    assert!(opts.windows_options().tool_window);

    let reversed = WindowOptions::default()
        .macos(|mac| mac.shadow(true))
        .windows(|win| win.no_activate(true))
        .resize_edges(ResizeEdges::Never);
    assert_eq!(reversed.resize_edges_override(), Some(ResizeEdges::Never));
    assert_eq!(reversed.macos_options().shadow, Some(true));
    assert!(reversed.windows_options().no_activate);

    let plain = WindowOptions::default();
    assert_eq!(plain.resize_edges_override(), None);
}

#[test]
fn app_and_window_spec_apply_and_forward_resize_edges() {
    let app = App::new(spec()).resize_edges(ResizeEdges::Never);
    assert_eq!(app.resize_edges, ResizeEdges::Never);
    assert_eq!(WindowSpec::from_app("main", app).app.resize_edges, ResizeEdges::Never);

    let via_spec = WindowSpec::new("main", spec()).resize_edges(ResizeEdges::Always);
    assert_eq!(via_spec.app.resize_edges, ResizeEdges::Always);

    // WindowOptions with resize_edges sets it on both App and WindowSpec.
    let app_cfg = App::new(spec())
        .window_options(WindowOptions::default().resize_edges(ResizeEdges::Never));
    assert_eq!(app_cfg.resize_edges, ResizeEdges::Never);

    let spec_cfg = WindowSpec::new("main", spec())
        .options(WindowOptions::default().resize_edges(ResizeEdges::Always));
    assert_eq!(spec_cfg.app.resize_edges, ResizeEdges::Always);

    // WindowOptions without resize_edges leaves a prior App::resize_edges intact.
    let preserved = App::new(spec())
        .resize_edges(ResizeEdges::Never)
        .window_options(WindowOptions::default().windows(|w| w.tool_window(true)));
    assert_eq!(preserved.resize_edges, ResizeEdges::Never);
    assert!(preserved.windows_window.tool_window);

    // Replacing WindowOptions via WindowSpec::options preserves App::resize_edges.
    let reset = spec_cfg.options(WindowOptions::default());
    assert_eq!(reset.app.resize_edges, ResizeEdges::Always);
}
