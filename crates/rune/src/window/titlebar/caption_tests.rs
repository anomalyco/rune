use super::*;
use crate::{Cx, Env, Runtime};

#[test]
fn no_transition_sets_transition_none() {
    let mut framed = no_transition(el().key(FRAME_KEY));
    assert_eq!(framed.cold_mut().transition.as_deref(), Some(&crate::Transition::none()));
}

#[test]
fn uses_vector_symbols_truth_table_and_vector_shape() {
    use rune_el::runtime_pods::titlebar::caption::uses_vector_symbols;

    // Windows and non-Apple/Android/Wasm Unix (e.g. Linux) with `desktop-shell` emit vector symbols.
    assert!(uses_vector_symbols(true, true, false, false));
    // Apple Unix targets, Android, and Wasm (incl. emscripten) keep flat symbols without `headless`.
    assert!(!uses_vector_symbols(false, true, false, false));
    // Lean builds without `desktop-shell` or `headless` keep flat symbols on every platform.
    assert!(!uses_vector_symbols(true, false, false, false));
    assert!(!uses_vector_symbols(false, false, false, false));
    // `headless` and `test` always select vector symbols.
    assert!(uses_vector_symbols(false, false, true, false));
    assert!(uses_vector_symbols(false, false, false, true));

    // Exhaustive 16-row truth table.
    for is_win_or_unix_desktop in [false, true] {
        for desktop_shell in [false, true] {
            for headless in [false, true] {
                for is_test in [false, true] {
                    let expected = (is_win_or_unix_desktop && desktop_shell) || headless || is_test;
                    assert_eq!(
                        uses_vector_symbols(
                            is_win_or_unix_desktop,
                            desktop_shell,
                            headless,
                            is_test,
                        ),
                        expected,
                        "desktop={is_win_or_unix_desktop} desktop_shell={desktop_shell} headless={headless} test={is_test}",
                    );
                }
            }
        }
    }

    // `rune`'s dev-dependency enables `rune-el/headless`, so `symbol_el` takes its vector branch
    // here and attaches a `Shape` to every caption button glyph.
    let is_win_or_unix_desktop = cfg!(any(
        target_os = "windows",
        all(
            unix,
            not(target_vendor = "apple"),
            not(target_os = "android"),
            not(target_family = "wasm"),
        ),
    ));
    assert!(uses_vector_symbols(
        is_win_or_unix_desktop,
        cfg!(feature = "desktop-shell"),
        true,
        cfg!(test),
    ));
    for (button, maximized) in [
        (CaptionButton::Minimize, false),
        (CaptionButton::Maximize, false),
        (CaptionButton::Maximize, true),
        (CaptionButton::Close, false),
    ] {
        let mut rt = Runtime::new(
            (button, maximized),
            |&(btn, max): &(CaptionButton, bool), _: &mut Cx<(CaptionButton, bool)>| {
                el().size(ROUND_CIRCLE, ROUND_CIRCLE).child(
                    symbol_el(
                        btn,
                        max,
                        Color::WHITE,
                        (ROUND_CIRCLE, ROUND_CIRCLE),
                        (1.0, 1.0),
                    )
                    .key("vec"),
                )
            },
            (ROUND_CIRCLE, ROUND_CIRCLE),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let vec_idx = rt
            .tree
            .find_slot(|n| n.key.as_deref() == Some("vec"))
            .expect("missing vector symbol node");
        assert!(
            rt.tree.node(vec_idx)
                .vis
                .cold
                .get()
                .and_then(|c| c.shape.as_ref())
                .is_some(),
            "{button:?} max={maximized}: vector symbol_el must carry a Shape",
        );
    }
}

#[test]
fn caption_symbol_cfg_gate_contract() {
    const SYMBOLS_RS: &str =
        include_str!("../../../../rune-el/src/runtime_pods/titlebar/caption/symbols.rs");
    const CAPTION_RS: &str =
        include_str!("../../../../rune-el/src/runtime_pods/titlebar/caption.rs");

    let compact = |src: &str| {
        src.lines()
            .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
            .flat_map(str::chars)
            .filter(|c| !c.is_whitespace())
            .collect::<String>()
            .replace(",)", ")")
    };

    let unix_desktop = r#"all(unix,not(target_vendor="apple"),not(target_os="android"),not(target_family="wasm"))"#;
    let desktop_shell_gate =
        format!(r#"all(any(target_os="windows",{unix_desktop}),feature="desktop-shell")"#);
    let vec_arm = format!(r#"#[cfg(any({desktop_shell_gate},feature="headless",test))]"#);
    let flat_arm = format!(r#"#[cfg(not(any({desktop_shell_gate},feature="headless",test)))]"#);
    let flat_item = format!(
        r#"#[cfg(any(not(any({desktop_shell_gate},feature="headless")),feature="test-support",test))]"#
    );

    let symbols = compact(SYMBOLS_RS);
    let caption = compact(CAPTION_RS);

    assert!(symbols.contains(r#"not(target_vendor="apple")"#));
    assert!(symbols.contains(r#"not(target_family="wasm")"#));
    assert!(symbols.contains(unix_desktop));
    for (name, src) in [("symbols.rs", &symbols), ("caption.rs", &caption)] {
        assert!(
            !src.contains(r#"all(target_os="windows",feature="desktop-shell")"#),
            "{name} must not re-narrow the desktop-shell gate to Windows-only",
        );
        assert!(
            !src.contains(r#"not(target_os="macos")"#) && !src.contains(r#"not(target_os="ios")"#),
            "{name} must exclude Apple targets via target_vendor = \"apple\"",
        );
        assert_eq!(
            src.matches("#[cfg(").count(),
            src.matches(&desktop_shell_gate).count(),
            "{name} has a #[cfg] gate out of sync with the desktop-shell predicate",
        );
    }
    assert_eq!(symbols.matches(&vec_arm).count(), 5);
    assert_eq!(symbols.matches(&flat_arm).count(), 1);
    assert_eq!(symbols.matches(&flat_item).count(), 4);
    assert_eq!(caption.matches(&flat_item).count(), 1);
}

#[test]
fn flat_caption_symbols_match_vector_bounds_and_preserve_ink() {
    #[derive(Clone, Copy)]
    struct Case {
        button: CaptionButton,
        maximized: bool,
        ink: Color,
        size: (f32, f32),
        scales: (f32, f32),
    }

    let cases = [
        (CaptionButton::Minimize, false, 1usize),
        (CaptionButton::Maximize, false, 1usize),
        (CaptionButton::Maximize, true, 3usize),
        (CaptionButton::Close, false, 1usize),
    ];
    let scales = [(1.0f32, 1.0f32), (1.5, 1.5), (2.0, 2.0), (1.5, 1.0)];
    let inks = [Color::WHITE, Color::BLACK, Color { r: 0.25, g: 0.55, b: 0.85, a: 0.9 }];

    for &(button, maximized, expected_leaves) in &cases {
        for &(scale, window) in &scales {
            let zoom = scale / window;
            let (w, h) = (ROUND_CIRCLE / zoom, ROUND_CIRCLE / zoom);
            for &ink in &inks {
                let mut rt = Runtime::new(
                    Case { button, maximized, ink, size: (w, h), scales: (scale, window) },
                    |c: &Case, _: &mut Cx<Case>| {
                        el().size(c.size.0, c.size.1)
                            .child(symbol_el_flat(c.button, c.maximized, c.ink, c.size, c.scales).key("flat"))
                            .child(symbol_el(c.button, c.maximized, c.ink, c.size, c.scales).key("vec"))
                    },
                    (w, h),
                    Env::new(true, scale),
                );
                rt.frame(0.0);

                let flat_idx = rt
                    .tree
                    .find_slot(|n| n.key.as_deref() == Some("flat"))
                    .expect("missing flat symbol node");
                let vec_idx = rt
                    .tree
                    .find_slot(|n| n.key.as_deref() == Some("vec"))
                    .expect("missing vector symbol node");
                assert!(rt.tree.node(flat_idx).a11y.hidden, "{button:?} max={maximized}: must be a11y_hidden");

                let flat_box = rt.core().drawn_box(flat_idx);
                let vec_box = rt.core().drawn_box(vec_idx);
                for axis in 0..4 {
                    assert!(
                        (flat_box[axis] - vec_box[axis]).abs() < 1e-3,
                        "{button:?} max={maximized} scale={scale} window={window}: axis {axis} flat={flat_box:?} vec={vec_box:?}",
                    );
                }

                let mut painted_leaves = 0usize;
                for (i, n) in rt.tree.walk_nodes() {
                    let mut cur = i;
                    let mut in_flat = cur == flat_idx;
                    while !in_flat {
                        let Some(parent) = rt.tree.node(cur).parent() else { break };
                        cur = parent;
                        if cur == flat_idx {
                            in_flat = true;
                        }
                    }
                    if !in_flat {
                        continue;
                    }
                    assert!(
                        n.vis.cold.get().and_then(|c| c.shape.as_ref()).is_none(),
                        "{button:?} max={maximized}: flat symbol node {i} must not carry a Shape",
                    );
                    assert_eq!(n.vis.rotate, 0.0, "{button:?} max={maximized}: flat symbol must not rotate");
                    assert!(
                        (n.vis.opacity - 1.0).abs() < 1e-6,
                        "{button:?} max={maximized}: flat symbol must stay at opacity 1.0",
                    );
                    if n.vis.fill.a > 0.0 {
                        assert_eq!(n.vis.fill, ink, "{button:?} max={maximized}: fill ink mismatch");
                        painted_leaves += 1;
                    }
                    if n.vis.border_width() > 0.0 {
                        assert_eq!(n.vis.border(), ink, "{button:?} max={maximized}: border ink mismatch");
                        painted_leaves += 1;
                    }
                    if let Some(ts) = n.text_spec() {
                        assert_eq!(ts.content.as_str(), "\u{00D7}");
                        assert_eq!(ts.color, ink, "{button:?} max={maximized}: text ink mismatch");
                        painted_leaves += 1;
                    }
                }
                assert_eq!(
                    painted_leaves, expected_leaves,
                    "{button:?} max={maximized} scale={scale} window={window}: unexpected painted leaf count",
                );
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
const HOOK_PROBE_SENTINEL: &str = "rune-caption-hook-probe-ok";

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in a fresh child process by flat_caption_symbols_leave_vector_and_layer_hooks_unregistered"]
fn flat_caption_symbols_leave_vector_and_layer_hooks_unregistered_child() {
    use std::sync::atomic::Ordering;

    let ink = Color::WHITE;
    let floating = linux::WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: linux::Sides::NONE,
    };
    let cap = Caption::system_headerbar(linux::ButtonLayout::default(), floating);
    let _built = [
        symbol_el_flat(CaptionButton::Minimize, false, ink, (24.0, 24.0), (1.0, 1.0)),
        symbol_el_flat(CaptionButton::Maximize, false, ink, (24.0, 24.0), (1.0, 1.0)),
        symbol_el_flat(CaptionButton::Maximize, true, ink, (24.0, 24.0), (1.0, 1.0)),
        symbol_el_flat(CaptionButton::Close, false, ink, (24.0, 24.0), (1.0, 1.0)),
        no_transition(el().key(FRAME_KEY)),
        csd_border(10.0, ink, 1.0),
        edges(EDGES_KEY, 1.0, linux::Sides::ALL),
        system_headerbar(&cap, Some("Title"), true, ink, 36.0, (1.0, 1.0)),
        resize_edges_frame(el(), linux::Sides::ALL, 1.0, false),
        acting(button_el(&cap, CaptionButton::Close), CaptionButton::Close),
    ];
    assert!(
        !crate::el::used::USED_VECTOR.load(Ordering::Relaxed),
        "flat caption symbols and chrome must keep USED_VECTOR unlatched",
    );
    assert!(
        !rune_render_fx::layers::layer_effects_registered(),
        "flat caption symbols and no_transition chrome must keep LAYER_EFFECTS_HOOK unregistered",
    );
    println!("{HOOK_PROBE_SENTINEL}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn flat_caption_symbols_leave_vector_and_layer_hooks_unregistered() {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "window::titlebar::caption::tests::flat_caption_symbols_leave_vector_and_layer_hooks_unregistered_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn isolated caption hook probe");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "isolated caption hook non-registration check failed:\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
    assert!(
        stdout.contains("running 1 test") && stdout.contains(HOOK_PROBE_SENTINEL),
        "isolated caption hook probe did not execute exactly 1 child test:\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

#[test]
fn linux_round_caption_close_keeps_path_and_a11y_node_id_across_layout_changes() {
    use crate::a11y::{ActionRequest, SemanticActionFence};
    use rune_a11y::{Action as Ak, TreeId};

    let floating = linux::WindowState {
        maximized: false,
        full_screen: false,
        resizable: true,
        minimizable: true,
        maximizable: true,
        tiled: linux::Sides::NONE,
    };
    let make_caption = |spec: &str| {
        let layout = linux::ButtonLayout::parse(spec);
        Caption { mirrored: layout.leading, ..Caption::own_frame(44.0, layout, floating) }
    };
    let close_a11y_id = |rt: &Runtime<()>| {
        rt.accessibility_tree()
            .nodes
            .iter()
            .find_map(|(id, n)| (n.author_id() == Some("rune-caption-close")).then_some(*id))
            .expect("rune-caption-close a11y node")
    };
    let close_slot_and_path = |rt: &Runtime<()>| {
        let slot = rt
            .tree
            .find_slot(|n| n.key.as_deref() == Some("rune-caption-close"))
            .expect("rune-caption-close tree slot");
        let n = rt.tree.node(slot);
        (n.id, n.path.clone())
    };

    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el().key("root"), (400.0, 240.0), Env::new(true, 1.0));
    rt.set_caption(Some(make_caption("appmenu:minimize,maximize,close")));
    rt.frame(0.0);
    rt.a11y_activate("CaptionTest");
    let _ = rt.a11y_update().expect("initial a11y tree");
    let initial_rev = rt.a11y_revision();
    let (id_before, path_before) = close_slot_and_path(&rt);
    let a11y_before = close_a11y_id(&rt);

    // Every wrapper cell under `rune-caption` carries a distinct stable key.
    let bar_slot = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some(BUTTONS_KEY))
        .expect("caption bar mounted");
    let cell_keys: Vec<Option<&str>> = rt
        .tree
        .children(bar_slot)
        .map(|c| rt.tree.node(c).key.as_deref())
        .collect();
    assert_eq!(
        cell_keys,
        vec![
            Some("rune-caption-cell-minimize"),
            Some("rune-caption-cell-maximize"),
            Some("rune-caption-cell-close"),
        ],
    );

    // Shrinking to `[Close]` (like GNOME portal `appmenu:close` arriving after launch) preserves
    // the close button's element id, path, and accessibility `NodeId`.
    rt.set_caption(Some(make_caption("appmenu:close")));
    rt.frame(1.0 / 60.0);
    let (id_after_shrink, path_after_shrink) = close_slot_and_path(&rt);
    assert_eq!((id_after_shrink, &path_after_shrink), (id_before, &path_before));
    assert_eq!(close_a11y_id(&rt), a11y_before);

    // An AT-SPI Click targeting the pre-update `NodeId` and revision still succeeds and requests close.
    let req = ActionRequest {
        action: Ak::Click,
        target_tree: TreeId::ROOT,
        target_node: a11y_before,
        data: None,
    };
    assert_eq!(rt.a11y_action_fenced(&req, SemanticActionFence::Generation(initial_rev)), Ok(()));
    rt.frame(1.0 / 60.0);
    assert!(rt.core_mut().take_user_close_request(), "pre-update a11y NodeId click must request close");

    // Flipping to leading side (`close,minimize,maximize:appmenu`) also preserves identity.
    rt.set_caption(Some(make_caption("close,minimize,maximize:appmenu")));
    rt.frame(1.0 / 60.0);
    let (id_after_flip, path_after_flip) = close_slot_and_path(&rt);
    assert_eq!((id_after_flip, &path_after_flip), (id_before, &path_before));
    assert_eq!(close_a11y_id(&rt), a11y_before);
}
