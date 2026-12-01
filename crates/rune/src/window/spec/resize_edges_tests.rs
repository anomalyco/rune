use crate::{
    App, AppSpec, ConfiguredWindowOptions, MacWindowOptions, ResizeEdges, WindowOptions,
    WindowSpec, WindowsWindowOptions, el,
};

fn spec() -> AppSpec<()> {
    AppSpec::new("editor", (800.0, 600.0), || (), |_, _| el())
}

#[test]
fn resize_edges_defaults_to_auto_and_preserves_window_options_literals() {
    assert_eq!(ResizeEdges::default(), ResizeEdges::Auto);
    assert_eq!(App::new(spec()).resize_edges, ResizeEdges::Auto);
    assert_eq!(WindowSpec::new("main", spec()).app.resize_edges, ResizeEdges::Auto);

    // Existing exhaustive struct literals on WindowOptions remain valid with no added fields.
    let literal = WindowOptions {
        transparent: false,
        borderless: false,
        click_through: false,
        always_on_top: false,
        visible: true,
        position: None,
        physical_size: None,
        min_size: None,
        max_size: None,
        resizable: true,
    };
    let configured: ConfiguredWindowOptions = literal.resize_edges(ResizeEdges::Never);
    assert_eq!(configured.resize_edges, Some(ResizeEdges::Never));
}

#[test]
fn configured_options_chains_resize_edges_with_macos_and_windows() {
    let opts = WindowOptions { borderless: false, ..Default::default() }
        .resize_edges(ResizeEdges::Always)
        .macos(|mac| mac.shadow(false))
        .windows(|win| win.tool_window(true));
    assert_eq!(opts.resize_edges, Some(ResizeEdges::Always));
    assert_eq!(opts.native.shadow, Some(false));
    assert!(opts.windows.tool_window);

    let reversed = WindowOptions::default()
        .macos(MacWindowOptions::default().shadow(true))
        .windows(|win| win.no_activate(true))
        .resize_edges(ResizeEdges::Never);
    assert_eq!(reversed.resize_edges, Some(ResizeEdges::Never));
    assert_eq!(reversed.native.shadow, Some(true));
    assert!(reversed.windows.no_activate);

    let plain: ConfiguredWindowOptions = WindowOptions::default().into();
    assert_eq!(plain.resize_edges, None);
}

#[test]
fn app_and_window_spec_apply_and_forward_resize_edges() {
    let app = App::new(spec()).resize_edges(ResizeEdges::Never);
    assert_eq!(app.resize_edges, ResizeEdges::Never);
    assert_eq!(WindowSpec::from_app("main", app).app.resize_edges, ResizeEdges::Never);

    let via_spec = WindowSpec::new("main", spec()).resize_edges(ResizeEdges::Always);
    assert_eq!(via_spec.app.resize_edges, ResizeEdges::Always);

    // ConfiguredWindowOptions with resize_edges sets it on both App and WindowSpec.
    let app_cfg = App::new(spec())
        .configured_options(WindowOptions::default().resize_edges(ResizeEdges::Never));
    assert_eq!(app_cfg.resize_edges, ResizeEdges::Never);

    let spec_cfg = WindowSpec::new("main", spec())
        .configured_options(WindowOptions::default().resize_edges(ResizeEdges::Always));
    assert_eq!(spec_cfg.app.resize_edges, ResizeEdges::Always);

    // ConfiguredWindowOptions without resize_edges leaves a prior App::resize_edges intact.
    let preserved = App::new(spec())
        .resize_edges(ResizeEdges::Never)
        .configured_options(
            WindowOptions::default().windows(WindowsWindowOptions::default().tool_window(true)),
        );
    assert_eq!(preserved.resize_edges, ResizeEdges::Never);
    assert!(preserved.windows_window.tool_window);

    // Replacing WindowOptions via WindowSpec::options preserves App::resize_edges.
    let reset = spec_cfg.options(WindowOptions::default());
    assert_eq!(reset.app.resize_edges, ResizeEdges::Always);
}
