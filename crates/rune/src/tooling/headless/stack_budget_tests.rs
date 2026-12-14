//! Stack-budget regression tests for `keycaps::Overlay`, `HeadlessLoop`, and `run_headless_pool`.

use super::super::frame::HeadlessLoop;

#[test]
fn headless_types_stay_within_stack_budget() {
    assert!(
        std::mem::size_of::<crate::input::keycaps::Overlay>() <= 128,
        "keycaps::Overlay grew to {} bytes (budget <= 128); keep Runtime<Scene> boxed",
        std::mem::size_of::<crate::input::keycaps::Overlay>(),
    );
    assert!(
        std::mem::size_of::<HeadlessLoop<'_>>() <= 2048,
        "HeadlessLoop grew to {} bytes (budget <= 2048); keep large backends and telemetry boxed",
        std::mem::size_of::<HeadlessLoop<'_>>(),
    );
}

#[cfg(all(
    not(any(target_os = "android", target_os = "ios")),
    any(debug_assertions, feature = "tooling"),
))]
#[test]
fn headless_pool_runs_on_2mib_thread_stack() {
    use crate::tooling::headless_run;
    use crate::{Align, App, AppSpec, Color, Cx, OverlaySpec, ScreenEdge, WindowSpec, el, text};

    let handle = std::thread::Builder::new()
        .name("rune-headless-2mib".into())
        .stack_size(2 * 1024 * 1024)
        .spawn(|| {
            let _turn = headless_run::test_turn();
            let dir = std::env::temp_dir().join(format!("rune-stack-budget-2mib-{}", std::process::id()));
            std::fs::remove_dir_all(&dir).ok();
            std::fs::create_dir_all(&dir).unwrap();

            // 1. Multi-window + overlay `--tree` run through `run_headless_pool`.
            let tree_path = dir.join("tree.json");
            let main_spec = AppSpec::new(
                "Main",
                (240.0, 160.0),
                || (),
                |_: &(), _: &mut Cx<()>| el().key("main-root").w_full().h_full().child(text("Main")),
            );
            let side_spec = AppSpec::new(
                "Side",
                (160.0, 120.0),
                || (),
                |_: &(), _: &mut Cx<()>| el().key("side-root").w_full().h_full().child(text("Side")),
            );
            let mut app = App::new(main_spec);
            let _side = app.window(WindowSpec::new("side", side_spec));
            let _hud = app.overlay(
                OverlaySpec::new("hud", (180.0, 40.0), |_: &(), _: &mut Cx<()>| {
                    el().key("hud-root").w_full().h_full().child(text("HUD"))
                })
                .edge(ScreenEdge::Top)
                .margin(8.0)
                .align(Align::Center),
                (),
            );
            app.args(["--tree", tree_path.to_str().unwrap()].map(String::from))
                .try_run()
                .expect("multi-window + overlay --tree run must complete on a 2 MiB thread");
            let tree: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&tree_path).expect("tree JSON must exist"),
            )
            .expect("tree JSON must parse");
            assert!(tree["elements"].as_array().is_some_and(|els| !els.is_empty()));

            // 2. CPU-rendered headless frame run (with keycap/pointer overlay when enabled).
            let snap_path = dir.join("cpu.png");
            let cpu_spec = AppSpec::new(
                "Cpu",
                (48.0, 32.0),
                || (),
                |_: &(), _: &mut Cx<()>| {
                    el().key("cpu-root")
                        .w_full()
                        .h_full()
                        .fill(Color { r: 0.15, g: 0.45, b: 0.85, a: 1.0 })
                },
            );
            let mut cpu_args = vec![
                "--frames".into(),
                "2".into(),
                "--fps".into(),
                "60".into(),
                "--scale".into(),
                "1".into(),
                "--snap".into(),
                snap_path.to_str().unwrap().into(),
            ];
            if cfg!(any(debug_assertions, feature = "keys-overlay")) {
                cpu_args.extend(["--keys".into(), "bottom-left".into(), "--pointer".into()]);
            }
            App::new(cpu_spec)
                .cpu_first(crate::CpuFirst::Only)
                .args(cpu_args)
                .try_run()
                .expect("CPU-rendered headless run must complete on a 2 MiB thread");
            let img = ::image::open(&snap_path).expect("CPU snap PNG must exist").into_rgba8();
            assert_eq!(img.dimensions(), (48, 32));

            std::fs::remove_dir_all(&dir).ok();
        })
        .expect("spawn 2 MiB test thread");
    handle.join().expect("2 MiB headless thread must not overflow stack or panic");
}
