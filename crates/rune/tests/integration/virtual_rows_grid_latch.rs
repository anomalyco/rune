//! Subprocess-isolated regression checks for monotonic `USED_*` latches and manifest feature
//! contracts (`#9760`).
//!
//! Each scenario runs in a fresh child process of this binary so process-wide `AtomicBool` latches
//! start at `false`.

use std::process::Command;

use rune::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el};

const CHILD_ENV: &str = "RUNE_USED_LATCH_CASE";

fn virtual_rows_view(_: &(), _: &mut Cx<()>) -> El {
    let list = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            4,
            24.0,
            |_: &(), i| format!("r{i}").into(),
            |_: &(), _| el().size(100.0, 24.0),
        );
    col()
        .key("vp")
        .size(200.0, 120.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(list)
}

fn virtual_grid_view(_: &(), _: &mut Cx<()>) -> El {
    let grid = col().key("grid").virtual_grid(
        4,
        (100.0, 40.0),
        |_: &(), i| format!("t{i}").into(),
        |_: &(), _| el().size(100.0, 40.0),
    );
    col()
        .key("vp")
        .size(200.0, 160.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(grid)
}

fn flat_view<S: 'static>(_: &S, _: &mut Cx<S>) -> El {
    el().key("root").size(100.0, 60.0)
}

fn run_child_case(case: &str) {
    assert!(!rune::el::used::virtual_grid_used());
    assert!(!rune::el::used::elements_read_used());
    assert!(!rune::el::used::frame_capture_used());
    assert!(!rune_layout::css_grid_used());

    match case {
        "virtual_rows_no_css_grid" => {
            let mut rt = Runtime::new((), virtual_rows_view, (200.0, 120.0), Env::new(true, 1.0));
            rt.frame(0.0);
            assert!(
                !rune::el::used::virtual_grid_used(),
                "1-column virtual_rows must not trip USED_VIRTUAL_GRID"
            );
            assert!(
                !rune_layout::css_grid_used(),
                "1-column virtual_rows must not trip USED_CSS_GRID"
            );
            assert!(!rune::el::used::elements_read_used());
            assert!(!rune::el::used::frame_capture_used());
        }
        "virtual_grid_trips_latches" => {
            let mut rt = Runtime::new((), virtual_grid_view, (200.0, 160.0), Env::new(true, 1.0));
            rt.frame(0.0);
            assert!(
                rune::el::used::virtual_grid_used(),
                "El::virtual_grid must set USED_VIRTUAL_GRID"
            );
            assert!(
                rune_layout::css_grid_used(),
                "El::virtual_grid must apply CSS grid layout and latch USED_CSS_GRID"
            );
        }
        "read_elements_trips_latch" => {
            let mut rt = Runtime::new(
                0usize,
                flat_view::<usize>,
                (100.0, 60.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.update(|_, tx| {
                tx.read_elements(|s: &mut usize, elements, _| {
                    *s = elements.len();
                });
            });
            assert!(
                rune::el::used::elements_read_used(),
                "Tx::read_elements must set USED_ELEMENTS_READ"
            );
            rt.frame(0.0);
            assert!(
                rt.state > 0,
                "Tx::read_elements callback must deliver elements"
            );
            assert!(!rune::el::used::virtual_grid_used());
            assert!(!rune::el::used::frame_capture_used());
        }
        "capture_frame_trips_latch" => {
            let mut rt = Runtime::new((), flat_view::<()>, (100.0, 60.0), Env::new(true, 1.0));
            rt.frame(0.0);
            assert!(!rt.core().has_pending_frame_captures());
            rt.update(|_, tx| {
                tx.capture_frame(|_: &mut (), _, _| {});
            });
            assert!(
                rune::el::used::frame_capture_used(),
                "Tx::capture_frame must set USED_FRAME_CAPTURE"
            );
            assert!(
                rt.core().has_pending_frame_captures(),
                "queued Tx::capture_frame must stay visible after latching"
            );
            assert_eq!(rt.core_mut().take_frame_captures().len(), 1);
            assert!(!rune::el::used::virtual_grid_used());
            assert!(!rune::el::used::elements_read_used());
        }
        other => panic!("unknown isolated latch case `{other}`"),
    }
}

#[test]
fn used_latch_isolation_matrix() {
    if let Some(case) = rune::env::var(CHILD_ENV) {
        run_child_case(&case);
        return;
    }

    let cases = [
        "virtual_rows_no_css_grid",
        "virtual_grid_trips_latches",
        "read_elements_trips_latch",
        "capture_frame_trips_latch",
    ];
    let exe = std::env::current_exe().expect("current test executable path");
    for case in cases {
        let output = Command::new(&exe)
            .arg("--exact")
            .arg("virtual_rows_grid_latch::used_latch_isolation_matrix")
            .arg("--nocapture")
            .env(CHILD_ENV, case)
            .output()
            .unwrap_or_else(|e| panic!("failed to spawn child process for `{case}`: {e}"));
        assert!(
            output.status.success(),
            "isolated case `{case}` failed ({:?})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

fn feature_entries(manifest: &str, name: &str) -> Vec<String> {
    let normalized = manifest.replace("\r\n", "\n");
    let features = normalized
        .split("[features]\n")
        .nth(1)
        .expect("manifest must define [features]")
        .split("\n[")
        .next()
        .unwrap_or("");
    let prefix = format!("{name} = [");
    let start = features
        .lines()
        .position(|line| line.trim_start().starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing feature `{name}`"));
    let mut joined = String::new();
    for line in features.lines().skip(start) {
        let code = line.split('#').next().unwrap_or(line).trim();
        joined.push_str(code);
        if code.ends_with(']') {
            break;
        }
    }
    let inner = joined
        .strip_prefix(&prefix)
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or_else(|| panic!("malformed feature array `{name}`: {joined}"));
    inner
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.trim_matches('"').to_owned())
        .collect()
}

#[test]
fn optional_subsystem_features_stay_default_and_desktop_shell_on() {
    let rune_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    let default = feature_entries(&rune_manifest, "default");
    let desktop_shell = feature_entries(&rune_manifest, "desktop-shell");
    let full_runtime = feature_entries(&rune_manifest, "full-runtime");
    let web_browser = feature_entries(&rune_manifest, "web-browser");
    let icons = feature_entries(&rune_manifest, "icons");
    let virtual_list = feature_entries(&rune_manifest, "virtual-list");

    assert!(
        icons.iter().any(|f| f == "rune-runtime-paint/icons"),
        "`icons` must forward `rune-runtime-paint/icons`: {icons:?}"
    );
    assert!(
        virtual_list.iter().any(|f| f == "css-grid"),
        "`virtual-list` must imply `css-grid` for `El::virtual_grid*`: {virtual_list:?}"
    );
    for feat in [
        "animated-icons",
        "app-drag",
        "css-grid",
        "terminal-grid",
        "memory-inspect",
    ] {
        assert!(
            default.iter().any(|f| f == feat),
            "`default` must include `{feat}`"
        );
        assert!(
            desktop_shell.iter().any(|f| f == feat),
            "`desktop-shell` must include `{feat}`"
        );
        assert!(
            !full_runtime.iter().any(|f| f == feat),
            "`full-runtime` must omit `{feat}`"
        );
        assert!(
            !web_browser.iter().any(|f| f == feat),
            "`web-browser` must omit `{feat}`"
        );
    }
}

#[test]
fn virtual_rows_builds_and_sizes_in_fixed_and_growing_scroll_viewports() {
    #[derive(Clone, Copy)]
    struct Case {
        fixed: bool,
        with_growth: bool,
    }

    fn view(s: &Case, _: &mut Cx<Case>) -> El {
        let list = col().key("list").scroll(ScrollSpec::default());
        let list = if s.fixed {
            list.size(300.0, 400.0)
        } else {
            list.w_full().grow(1.0).min_h(0.0)
        };
        let rows = col().key("rows").w_full();
        let rows = if s.with_growth {
            rows.growth(GrowthSpec::default())
        } else {
            rows
        };
        let rows = rows.virtual_rows(
            10,
            50.0,
            |_: &Case, i| format!("row-{i}").into(),
            |_: &Case, _| el().w_full().h(50.0),
        );
        col().w_full().h_full().child(list.child(rows))
    }

    for fixed in [true, false] {
        for with_growth in [true, false] {
            let mut rt = Runtime::new(
                Case { fixed, with_growth },
                view,
                (300.0, 400.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            for _ in 0..24 {
                if !rt.frame(1.0 / 60.0) {
                    break;
                }
            }
            let list_rect = rt.presented("list").expect("list presented").0;
            let rows_rect = rt.presented("rows").expect("rows presented").0;
            let built = (0..10)
                .filter(|i| rt.presented(&format!("row-{i}")).is_some())
                .count();
            assert!(
                (list_rect[3] - 400.0).abs() < 0.5,
                "fixed={fixed} with_growth={with_growth}: expected 400 px list, got {list_rect:?}"
            );
            assert!(
                (rows_rect[3] - 500.0).abs() < 0.5,
                "fixed={fixed} with_growth={with_growth}: expected 500 px rows, got {rows_rect:?}"
            );
            assert_eq!(
                built, 10,
                "fixed={fixed} with_growth={with_growth}: expected 10 of 10 rows built"
            );
        }
    }
}

#[test]
fn showing_hidden_panel_with_new_virtual_rows_does_not_panic() {
    struct State {
        shown: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let list = || {
            let rows = col().key("rows").virtual_rows(
                200,
                120.0,
                |_: &State, i| format!("row-{i}").into(),
                |_: &State, _| el().h(20.0),
            );
            col().key("list").h(300.0).scroll(ScrollSpec::default()).child(rows)
        };
        col().key("panel").hidden(!s.shown).children(s.shown.then(list))
    }

    let mut rt = Runtime::new(
        State { shown: false },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.presented("list").is_none());

    rt.update(|s, _| s.shown = true);
    rt.frame(1.0 / 60.0);
    for _ in 0..8 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    let list_rect = rt.presented("list").expect("list presented after showing panel").0;
    assert!((list_rect[3] - 300.0).abs() < 0.5, "expected 300 px list, got {list_rect:?}");
    assert!(rt.presented("row-0").is_some(), "expected first virtual row to mount");
}
