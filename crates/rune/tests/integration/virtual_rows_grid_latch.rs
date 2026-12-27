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
