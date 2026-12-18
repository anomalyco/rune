use super::*;

fn sample_run(scale: f32, fps: f64, size: (f32, f32)) -> HeadlessRun {
    HeadlessRun::from_parts(
        None,
        Vec::new(),
        scale,
        fps,
        size,
        0.0,
        0,
        0.0,
        None,
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
    )
}

#[test]
fn publish_replaces_current_run_while_earlier_references_stay_valid() {
    let _turn = test_turn();
    publish(sample_run(1.0, 30.0, (320.0, 200.0)));
    let first: &'static HeadlessRun = headless_run().expect("first run published");
    assert_eq!((first.scale(), first.fps(), first.size()), (1.0, 30.0, (320.0, 200.0)));

    publish(sample_run(2.0, 60.0, (640.0, 480.0)));
    let second: &'static HeadlessRun = headless_run().expect("second run published");
    assert_eq!((second.scale(), second.fps(), second.size()), (2.0, 60.0, (640.0, 480.0)));
    assert_eq!((first.scale(), first.fps(), first.size()), (1.0, 30.0, (320.0, 200.0)));
}

#[test]
#[should_panic(expected = "test_turn()")]
fn publish_without_test_turn_panics() {
    publish(sample_run(1.0, 60.0, (100.0, 100.0)));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn process_examples_can_publish_with_dev_dependencies() {
    use crate::app::RunScope;
    use rune_devtools::tooling::enter_headless_scope;

    assert!(!TEST_TURN_HELD.with(std::cell::Cell::get));
    let before = headless_run().map(std::ptr::from_ref);
    {
        let _scope = enter_headless_scope(RunScope::Process);
        publish(sample_run(1.0, 120.0, (420.0, 360.0)));
        assert_eq!(headless_run().unwrap().fps(), 120.0);
    }
    assert_eq!(headless_run().map(std::ptr::from_ref), before);

    let _turn = test_turn();
    {
        let _scope = enter_headless_scope(RunScope::Process);
        publish(sample_run(1.0, 60.0, (420.0, 360.0)));
    }
    assert_eq!(headless_run().unwrap().fps(), 60.0);
}

#[test]
fn test_turn_restores_previous_run_and_releases_on_drop() {
    let before = {
        let turn = test_turn();
        let before = headless_run();
        publish(sample_run(3.0, 120.0, (100.0, 50.0)));
        assert_eq!(headless_run().unwrap().scale(), 3.0);
        drop(turn);
        before
    };
    assert!(!TEST_TURN_HELD.with(std::cell::Cell::get));
    let _turn = test_turn();
    assert_eq!(headless_run().map(|r| r as *const _), before.map(|r| r as *const _));
}

#[test]
fn scoped_run_guard_returns_report_across_sequential_nested_and_unwind_scopes() {
    let _turn = test_turn();
    publish(sample_run(1.0, 24.0, (160.0, 90.0)));
    let process_run = headless_run().expect("process-wide run published");

    // Sequential scoped runs each return their own report without disturbing `RUN` or leaving
    // `headless_run()` latched to the scoped value.
    let r1 = {
        let guard = ScopedRunGuard::enter();
        assert!(guard.report().is_none(), "fresh scope starts empty");
        assert!(headless_run().is_none(), "active scope shadows process-wide RUN");
        publish(sample_run(2.0, 60.0, (320.0, 200.0)));
        let active = headless_run().expect("scoped run active");
        let report = guard.report().expect("guard reads published scoped run");
        assert!(std::ptr::eq(active, report));
        report
    };
    assert!(std::ptr::eq(headless_run().unwrap(), process_run), "drop restores process-wide RUN");

    let r2 = {
        let outer = ScopedRunGuard::enter();
        publish(sample_run(3.0, 120.0, (640.0, 480.0)));
        let outer_active = outer.report().expect("outer run published");

        // Nested publishing scope returns its own report and restores the outer slot.
        let inner = {
            let inner_guard = ScopedRunGuard::enter();
            assert!(inner_guard.report().is_none());
            assert!(headless_run().is_none());
            publish(sample_run(4.0, 30.0, (80.0, 60.0)));
            inner_guard.report().expect("inner run published")
        };
        assert!(!std::ptr::eq(inner, outer_active));
        assert_eq!(inner.scale(), 4.0);
        assert!(std::ptr::eq(headless_run().unwrap(), outer_active), "inner drop restores outer slot");
        assert!(std::ptr::eq(outer.report().unwrap(), outer_active));

        // Nested non-publishing scope returns None and restores the outer slot.
        {
            let empty_guard = ScopedRunGuard::enter();
            assert!(empty_guard.report().is_none());
        }
        assert!(std::ptr::eq(outer.report().unwrap(), outer_active));

        // Nested unwinding scope after publish restores the outer slot.
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _panic_guard = ScopedRunGuard::enter();
            publish(sample_run(5.0, 15.0, (10.0, 10.0)));
            panic!("unwind inside nested scope");
        }));
        assert!(caught.is_err());
        assert!(std::ptr::eq(headless_run().unwrap(), outer_active));
        assert!(std::ptr::eq(outer.report().unwrap(), outer_active));

        outer.report().expect("outer report preserved")
    };

    assert!(!std::ptr::eq(r1, r2));
    assert_eq!((r1.scale(), r2.scale()), (2.0, 3.0));
    assert!(std::ptr::eq(headless_run().unwrap(), process_run));

    // A non-publishing outer scope must never inherit a report published by a nested scope.
    let outer_empty = {
        let outer = ScopedRunGuard::enter();
        let inner_report = {
            let inner = ScopedRunGuard::enter();
            publish(sample_run(6.0, 60.0, (50.0, 50.0)));
            inner.report()
        };
        assert_eq!(inner_report.unwrap().scale(), 6.0);
        outer.report()
    };
    assert!(outer_empty.is_none());
    assert!(std::ptr::eq(headless_run().unwrap(), process_run));
}

#[test]
fn try_run_windows_with_args_report_returns_none_or_err_without_latching() {
    // Hold the process-wide turn on the parent thread so sibling unscoped `try_headless` unit
    // tests cannot mutate `RUN` concurrently; the spawned thread keeps `TEST_TURN_HELD == false`.
    let _turn = test_turn();
    let dir = std::env::temp_dir().join(format!(
        "rune-headless-report-nondraw-{}",
        std::process::id(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let html = dir.join("out.html");
    let missing_tree = dir.join("missing.json");

    // Run on a dedicated thread so ambient thread-local state starts clean.
    let dir_clone = dir.clone();
    std::thread::spawn(move || {
        assert!(headless_run().is_none());

        // `--help` returns Ok(None) without calling the factory or latching headless_run().
        let help_report = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            ["--help".to_owned()],
            |_| -> Vec<crate::AnyWindowSpec> { panic!("factory must not run for --help") },
        )
        .expect("--help should succeed");
        assert!(help_report.is_none());
        assert!(headless_run().is_none());

        // `--html` succeeds without publishing a HeadlessRun report.
        let html_report = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            ["--html".to_owned(), html.to_str().unwrap().to_owned()],
            |_| [crate::WindowSpec::new("main", crate::AppSpec::new("h", (60.0, 40.0), || (), |_, _| crate::el()))],
        )
        .expect("--html should succeed");
        assert!(html_report.is_none());
        assert!(html.exists());
        assert!(headless_run().is_none());

        // `--list-windows` succeeds without publishing a HeadlessRun report.
        let list_report = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            ["--list-windows".to_owned()],
            |_| [crate::WindowSpec::new("main", crate::AppSpec::new("l", (60.0, 40.0), || (), |_, _| crate::el()))],
        )
        .expect("--list-windows should succeed");
        assert!(list_report.is_none());
        assert!(headless_run().is_none());

        // Error paths (invalid flag, unknown scene, empty windows) return Err and keep headless_run cleared.
        assert!(
            crate::try_run_windows_with_args_report(
                crate::RunOptions::default(),
                ["--scale".to_owned(), "0".to_owned()],
                |_| -> Vec<crate::AnyWindowSpec> { Vec::new() },
            )
            .is_err()
        );
        assert!(headless_run().is_none());

        assert!(
            crate::try_run_windows_with_args_report(
                crate::RunOptions::default(),
                ["--scene".to_owned(), "nope".to_owned(), "--tree".to_owned(), missing_tree.to_str().unwrap().to_owned()],
                |_| [crate::WindowSpec::new("main", crate::AppSpec::new("s", (60.0, 40.0), || (), |_, _| crate::el()))],
            )
            .is_err()
        );
        assert!(headless_run().is_none());

        assert!(
            crate::try_run_windows_with_args_report(
                crate::RunOptions::default(),
                ["--tree".to_owned(), missing_tree.to_str().unwrap().to_owned()],
                |_| -> Vec<crate::AnyWindowSpec> { Vec::new() },
            )
            .is_err()
        );
        assert!(headless_run().is_none());

        // App::try_run_report matches for --help, --html, and errors.
        let app_help = crate::App::new(crate::AppSpec::new("a", (60.0, 40.0), || (), |_, _| crate::el()))
            .args(["--help".to_owned()])
            .try_run_report()
            .expect("App --help should succeed");
        assert!(app_help.is_none());

        let app_html_path = dir_clone.join("app.html");
        let app_html = crate::App::new(crate::AppSpec::new("a", (60.0, 40.0), || (), |_, _| crate::el()))
            .args(["--html".to_owned(), app_html_path.to_str().unwrap().to_owned()])
            .try_run_report()
            .expect("App --html should succeed");
        assert!(app_html.is_none());
        assert!(app_html_path.exists());

        let app_err = crate::App::new(crate::AppSpec::new("a", (60.0, 40.0), || (), |_, _| crate::el()))
            .args(["--scene".to_owned(), "missing".to_owned(), "--tree".to_owned(), missing_tree.to_str().unwrap().to_owned()])
            .try_run_report();
        assert!(app_err.is_err());
        assert!(headless_run().is_none());
    })
    .join()
    .expect("nondraw report thread panicked");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
#[cfg(any(not(target_arch = "wasm32"), feature = "png"))]
fn try_run_windows_with_args_report_returns_published_report_for_sequential_nested_and_error_runs() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    // Hold the process-wide turn on the parent thread so sibling unscoped `try_headless` unit
    // tests cannot mutate `RUN` concurrently; the spawned thread keeps `TEST_TURN_HELD == false`,
    // proving `try_run*_report` never writes to the process-wide `RUN` slot.
    let _turn = test_turn();
    let dir = std::env::temp_dir().join(format!(
        "rune-headless-report-draw-{}",
        std::process::id(),
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let backdrop = dir.join("backdrop.png");
    crate::tooling::test_png::RgbaImage::from_pixel(160, 120, [64, 64, 64, 255])
        .save(&backdrop)
        .unwrap();

    let dir_clone = dir.clone();
    std::thread::spawn(move || {
        let tree_a = dir_clone.join("a.json");
        let tree_b = dir_clone.join("b.json");
        let tree_inner = dir_clone.join("inner.json");
        let tree_app = dir_clone.join("app.json");
        let tree_orig = dir_clone.join("orig.json");
        // `backdrop` is an existing regular file, so writing a child path under it fails after publish().
        let bad_tree = backdrop.join("fail.json");

        fn spec() -> crate::AppSpec<()> {
            crate::AppSpec::new("win", (40.0, 30.0), || (), |_, _| crate::el().key("root"))
        }

        // Sequential --desktop runs return distinct reports with windows_at(0.2) populated,
        // while headless_run() stays None after each call.
        let report_a = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            [
                "--desktop", backdrop.to_str().unwrap(),
                "--scale", "2",
                "--at", "0.2",
                "--tree", tree_a.to_str().unwrap(),
            ]
            .map(String::from),
            |_| {
                [crate::WindowSpec::new("alpha", spec()).options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((10, 10)); __o.physical_size = Some((80, 60)); __o })]
            },
        )
        .expect("first desktop run should succeed")
        .expect("desktop run must return Some(report)");
        assert!(headless_run().is_none(), "headless_run must stay cleared after return");
        assert_eq!(report_a.desktop(), Some(backdrop.as_path()));
        let wins_a = report_a.windows_at(0.2);
        assert_eq!(wins_a.len(), 1);
        assert_eq!(wins_a[0].key, "alpha");
        assert!(wins_a[0].visible);

        // Nested try_run_windows_with_args_report inside factory returns its own report
        // without corrupting the outer run's report.
        let inner_slot = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static HeadlessRun>));
        let inner_slot_in = std::sync::Arc::clone(&inner_slot);
        let tree_inner_s = tree_inner.to_str().unwrap().to_owned();
        let bad_tree_s = bad_tree.to_str().unwrap().to_owned();
        let dir_for_init = dir_clone.clone();
        let report_b = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            [
                "--desktop", backdrop.to_str().unwrap(),
                "--scale", "1",
                "--at", "0.2",
                "--tree", tree_b.to_str().unwrap(),
            ]
            .map(String::from),
            move |_| {
                let inner = crate::try_run_windows_with_args_report(
                    crate::RunOptions::default(),
                    ["--scale", "3", "--tree", &tree_inner_s].map(String::from),
                    |_| [crate::WindowSpec::new("inner", spec())],
                )
                .expect("nested headless run should succeed")
                .expect("nested run must return Some(report)");
                assert!(headless_run().is_none(), "nested run must restore outer pre-publish slot");
                *inner_slot_in.lock().unwrap() = Some(inner);

                // Failing nested run (error writing output after publish) must also restore cleanly.
                let nested_err = crate::try_run_windows_with_args_report(
                    crate::RunOptions::default(),
                    ["--scale", "4", "--tree", &bad_tree_s].map(String::from),
                    |_| [crate::WindowSpec::new("bad", spec())],
                );
                assert!(nested_err.is_err(), "unwritable --tree parent must fail");
                assert!(headless_run().is_none());

                let tree_in_init = dir_for_init.join("in-init.json");
                let beta_app = crate::App::new(spec()).init(move || {
                    let outer_during_init = headless_run().expect("outer report published before init");
                    let nested = crate::try_run_windows_with_args_report(
                        crate::RunOptions::default(),
                        ["--scale", "2.5", "--tree", tree_in_init.to_str().unwrap()].map(String::from),
                        |_| [crate::WindowSpec::new("in-init", spec())],
                    )
                    .expect("nested run inside init should succeed")
                    .expect("nested run inside init must return report");
                    assert_eq!(nested.scale(), 2.5);
                    assert!(!std::ptr::eq(nested, outer_during_init));
                    assert!(
                        std::ptr::eq(headless_run().expect("outer slot restored after nested init run"), outer_during_init),
                        "nested run inside init must restore outer active headless_run()",
                    );
                });
                [crate::WindowSpec::from_app("beta", beta_app).options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((20, 20)); __o.physical_size = Some((40, 30)); __o })]
            },
        )
        .expect("second desktop run should succeed")
        .expect("second desktop run must return Some(report)");
        assert!(headless_run().is_none());
        let inner_report = inner_slot.lock().unwrap().take().expect("inner report recorded");
        assert_eq!(inner_report.scale(), 3.0);
        assert!(inner_report.desktop().is_none());
        assert_eq!(report_b.scale(), 1.0);
        assert_eq!(report_b.windows_at(0.2)[0].key, "beta");
        assert!(!std::ptr::eq(report_a, report_b));
        assert!(!std::ptr::eq(inner_report, report_b));
        // Earlier &'static report stays intact after later runs.
        assert_eq!(report_a.windows_at(0.2)[0].key, "alpha");
        assert_eq!(report_a.scale(), 2.0);

        // Error after publish at top level returns Err and leaves headless_run() cleared.
        let fail = crate::try_run_windows_with_args_report(
            crate::RunOptions::default(),
            ["--tree", bad_tree.to_str().unwrap()].map(String::from),
            |_| [crate::WindowSpec::new("bad", spec())],
        );
        assert!(fail.is_err());
        assert!(headless_run().is_none());

        // Original try_run_windows_with_args signature stays unchanged and leaves headless_run() cleared.
        let unit: Result<(), String> = crate::try_run_windows_with_args(
            crate::RunOptions::default(),
            ["--tree", tree_orig.to_str().unwrap()].map(String::from),
            |_| [crate::WindowSpec::new("orig", spec())],
        );
        unit.expect("existing try_run_windows_with_args must keep working");
        assert!(headless_run().is_none());

        // App::try_run_report also returns the published report and leaves headless_run() cleared.
        let app_report = crate::App::new(spec())
            .args(["--scale", "1.5", "--tree", tree_app.to_str().unwrap()].map(String::from))
            .try_run_report()
            .expect("App::try_run_report should succeed")
            .expect("App headless run must return Some(report)");
        assert_eq!(app_report.scale(), 1.5);
        assert!(headless_run().is_none());
    })
    .join()
    .expect("draw report thread panicked");

    std::fs::remove_dir_all(&dir).ok();
}
