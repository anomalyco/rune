//! Unit and headless integration tests for `--prefer`, `--text-scale`, and `prefer` / `text_scale`
//! script events (`#4549`).

use std::cell::RefCell;
use std::rc::Rc;

use rune_json::{Value, json};

use super::args::{Args, LivePrefs, PreferPrefs};
use super::{parse_script, script_input, tree_rune_json};
use crate::{AppSpec, Color, Cx, El, Env, Runtime, col, el, memo};

#[derive(Clone, Copy, Debug, PartialEq)]
struct Snapshot {
    reduce_motion: bool,
    reduce_transparency: bool,
    increase_contrast: bool,
    text_scale: f32,
}

fn vec_s(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn element_by_key<'a>(tree: &'a Value, key: &str) -> &'a Value {
    tree["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"].as_str() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?} in tree"))
}

#[test]
fn headless_runtime_defaults_and_initial_overrides_flow_into_cx_and_tree() {
    type Log = Rc<RefCell<Vec<Snapshot>>>;
    fn view(log: &Log, cx: &mut Cx<Log>) -> El {
        let snap = Snapshot {
            reduce_motion: cx.system_reduced_motion(),
            reduce_transparency: cx.system_reduced_transparency(),
            increase_contrast: cx.system_increased_contrast(),
            text_scale: cx.system_text_scale(),
        };
        log.borrow_mut().push(snap);
        col()
            .key("root")
            .size(160.0, 80.0)
            .child(
                el().key("glass")
                    .size(80.0, 40.0)
                    .fill(Color { r: 1.0, g: 1.0, b: 1.0, a: 0.5 })
                    .backdrop_blur(12.0),
            )
    }

    // Without flags, defaults remain (false, false, false, 1.0) and tree JSON is byte-identical.
    let plain_log: Log = Rc::default();
    let mut plain = Runtime::new(plain_log.clone(), view, (160.0, 80.0), Env::new(true, 1.0));
    plain.frame(0.0);

    let default_log: Log = Rc::default();
    let mut with_defaults = Runtime::new(default_log.clone(), view, (160.0, 80.0), Env::new(true, 1.0));
    Args::defaults().apply_accessibility_preferences(with_defaults.core_mut());
    with_defaults.frame(0.0);

    assert_eq!(
        *default_log.borrow(),
        vec![Snapshot {
            reduce_motion: false,
            reduce_transparency: false,
            increase_contrast: false,
            text_scale: 1.0,
        }]
    );
    assert!(!with_defaults.system_increased_contrast());
    assert!(!with_defaults.system_reduced_motion());
    assert!(!with_defaults.system_reduced_transparency());
    assert_eq!(with_defaults.system_text_scale(), 1.0);

    let plain_tree = tree_rune_json(&plain, 0.0);
    let default_tree = tree_rune_json(&with_defaults, 0.0);
    assert_eq!(plain_tree.to_string(), default_tree.to_string());
    assert!(default_tree.get("prefer").is_none());
    assert!(default_tree.get("text_scale").is_none());
    assert_eq!(default_tree["reduced_motion"], false);
    assert_eq!(element_by_key(&default_tree, "glass")["backdropBlur"], 12.0);

    // With all flags set, Cx sees every override on frame 0 and tree header records them.
    let args = Args::parse_from(vec_s(&[
        "--prefer", "reduce-motion,reduce-transparency,increase-contrast",
        "--text-scale", "1.3",
    ]));
    let pref_log: Log = Rc::default();
    let mut rt = Runtime::new(pref_log.clone(), view, (160.0, 80.0), Env::new(true, 1.0));
    args.apply_accessibility_preferences(rt.core_mut());
    rt.frame(0.0);

    assert_eq!(
        *pref_log.borrow(),
        vec![Snapshot {
            reduce_motion: true,
            reduce_transparency: true,
            increase_contrast: true,
            text_scale: 1.3,
        }]
    );
    assert!(rt.system_increased_contrast());
    assert!(rt.system_reduced_motion());
    assert!(rt.system_reduced_transparency());
    assert_eq!(rt.system_text_scale(), 1.3);

    let tree = tree_rune_json(&rt, 0.0);
    assert_eq!(tree["reduced_motion"], true);
    assert_eq!(
        tree["prefer"],
        json!({
            "reduce_motion": true,
            "reduce_transparency": true,
            "increase_contrast": true,
        })
    );
    assert_eq!(tree["text_scale"], 1.3);
    assert_eq!(element_by_key(&tree, "glass")["backdropBlur"], 0.0);
}

#[test]
fn script_events_update_preferences_dynamically_and_invalidate_memos() {
    type State = Rc<RefCell<(usize, Snapshot)>>;
    fn view(state: &State, cx: &mut Cx<State>) -> El {
        let rm = cx.system_reduced_motion();
        let rt = cx.system_reduced_transparency();
        let ic = cx.system_increased_contrast();
        let ts = cx.system_text_scale();
        let state = state.clone();
        memo("prefs-card", (), move || {
            let mut slot = state.borrow_mut();
            slot.0 += 1;
            slot.1 = Snapshot {
                reduce_motion: rm,
                reduce_transparency: rt,
                increase_contrast: ic,
                text_scale: ts,
            };
            col().size(400.0, 80.0).child(
                el().key("glass")
                    .size(60.0 * ts, 30.0)
                    .fill(Color { r: 0.2, g: 0.4, b: 0.8, a: 0.6 })
                    .backdrop_blur(12.0),
            )
        })
    }

    let state: State = Rc::new(RefCell::new((
        0,
        Snapshot {
            reduce_motion: false,
            reduce_transparency: false,
            increase_contrast: false,
            text_scale: 1.0,
        },
    )));
    let mut rt = Runtime::new(state.clone(), view, (400.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(state.borrow().0, 1);
    assert_eq!(element_by_key(&tree_rune_json(&rt, 0.0), "glass")["backdropBlur"], 12.0);

    let events = parse_script(json!([
        { "t": 0.1, "prefer": { "reduce_motion": true, "reduce_transparency": true } },
        { "t": 0.2, "text_scale": 1.5 },
        { "t": 0.3, "text_scale": 9.0 },
        { "t": 0.4, "text_scale": 0.05 },
        { "t": 0.5, "prefer": { "reduce_motion": false, "reduce_transparency": false }, "text_scale": 1.0 }
    ]));

    let mut apply = |ev: &super::Ev, t: f64| -> Value {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &ev.kind, (0.0, 0.0)));
        rt.frame(1.0 / 60.0);
        tree_rune_json(&rt, t)
    };

    let t1 = apply(&events[0], 0.1);
    assert_eq!(state.borrow().0, 2, "prefer change must invalidate memo");
    assert_eq!(state.borrow().1, Snapshot { reduce_motion: true, reduce_transparency: true, increase_contrast: false, text_scale: 1.0 });
    assert_eq!(t1["prefer"], json!({ "reduce_motion": true, "reduce_transparency": true }));
    assert!(t1.get("text_scale").is_none());
    assert_eq!(element_by_key(&t1, "glass")["backdropBlur"], 0.0);

    let t2 = apply(&events[1], 0.2);
    assert_eq!(state.borrow().0, 3, "text_scale change must invalidate memo");
    assert_eq!(state.borrow().1.text_scale, 1.5);
    assert_eq!(t2["text_scale"], 1.5);
    assert_eq!(element_by_key(&t2, "glass")["rect"][2], 90.0);

    // Out-of-range positive values clamp to host 0.25..=5.0 bounds.
    let t3 = apply(&events[2], 0.3);
    assert_eq!(state.borrow().1.text_scale, 5.0);
    assert_eq!(t3["text_scale"], 5.0);

    let t4 = apply(&events[3], 0.4);
    assert_eq!(state.borrow().1.text_scale, 0.25);
    assert_eq!(t4["text_scale"], 0.25);

    // Resetting all overrides back to defaults omits prefer and text_scale from tree header.
    let (core, mut app) = rt.split_mut();
    assert!(script_input(core, &mut app, &events[4].kind, (0.0, 0.0)));
    assert!(script_input(core, &mut app, &events[5].kind, (0.0, 0.0)));
    rt.frame(1.0 / 60.0);
    let t5 = tree_rune_json(&rt, 0.5);
    assert!(t5.get("prefer").is_none());
    assert!(t5.get("text_scale").is_none());
    assert_eq!(t5["reduced_motion"], false);
    assert_eq!(element_by_key(&t5, "glass")["backdropBlur"], 12.0);
}

#[test]
fn reduced_motion_flag_skips_motion_travel_from_frame_zero() {
    fn view(width: &f32, _: &mut Cx<f32>) -> El {
        col().key("root").size(240.0, 100.0).child(
            el().key("box")
                .size(*width, 40.0)
                .fill(Color::WHITE)
                .frame_motion(rune_motion::Curve::linear(0.4)),
        )
    }

    let make = |argv: &[&str]| {
        let args = Args::parse_from(vec_s(argv));
        let mut rt = Runtime::new(40.0_f32, view, (240.0, 100.0), Env::new(true, 1.0));
        args.apply_accessibility_preferences(rt.core_mut());
        rt.frame(0.0);
        rt
    };

    let width_of = |rt: &Runtime<f32>| {
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("box"))
            .unwrap()
            .rect[2]
    };

    let mut normal = make(&[]);
    let mut reduced = make(&["--prefer", "reduce-motion"]);
    assert!(!normal.reduced_motion);
    assert!(reduced.reduced_motion);

    normal.update(|w, _| *w = 160.0);
    normal.frame(0.0);
    let normal_anim = normal.frame(0.1);
    assert!(normal_anim && width_of(&normal) < 150.0, "default run should animate width, got {}", width_of(&normal));

    reduced.update(|w, _| *w = 160.0);
    let reduced_anim = reduced.frame(1.0 / 60.0);
    assert!(!reduced_anim, "reduced motion should settle without travel frames");
    assert!((width_of(&reduced) - 160.0).abs() < 0.1, "reduced motion should land immediately, got {}", width_of(&reduced));
}

#[test]
fn live_prefs_merge_and_multi_window_desktop_members_share_overrides() {
    let mut live = LivePrefs::default();
    live.merge_from(LivePrefs::from_prefer(PreferPrefs {
        reduce_motion: Some(true),
        reduce_transparency: None,
        increase_contrast: Some(true),
    }));
    live.merge_from(LivePrefs::from_text_scale(1.4));
    live.merge_from(LivePrefs::from_prefer(PreferPrefs {
        reduce_motion: Some(false),
        reduce_transparency: Some(true),
        increase_contrast: None,
    }));
    assert_eq!(
        live,
        LivePrefs {
            prefer: PreferPrefs {
                reduce_motion: Some(false),
                reduce_transparency: Some(true),
                increase_contrast: Some(true),
            },
            text_scale: Some(1.4),
        }
    );

    // Per-window `own` overrides inherited `args`, keeping unset fields from `args`.
    let inherited = Args::parse_from(vec_s(&["--prefer", "reduce-motion,increase-contrast", "--text-scale", "1.2"]));
    let own = Args {
        prefer: PreferPrefs { reduce_motion: Some(false), ..Default::default() },
        text_scale: Some(1.6),
        ..Args::defaults()
    };
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default());
    own.apply_accessibility_preferences_with(&inherited, rt.core_mut());
    assert!(!rt.system_reduced_motion());
    assert!(!rt.system_reduced_transparency());
    assert!(rt.system_increased_contrast());
    assert_eq!(rt.system_text_scale(), 1.6);

    // Desktop windows inherit CLI flags on creation and receive mid-run `apply_prefs`.
    use super::virtual_desktop::{Member, Window};
    let spec = || AppSpec::new("Win", (100.0, 80.0), || (), |_: &(), _: &mut Cx<()>| el().key("body").size(40.0, 40.0));
    let cli = Args::parse_from(vec_s(&["--prefer", "reduce-transparency", "--text-scale", "1.25"]));
    let mut w1 = Window::try_new(crate::WindowSpec::new("a", spec()), None, &cli, true, true, 1.0).unwrap();
    let mut w2 = Window::try_new(crate::WindowSpec::new("b", spec()), None, &cli, false, false, 1.0).unwrap();
    w1.advance(0.0);
    w2.advance(0.0);
    for t in [w1.tree(0.0), w2.tree(0.0)] {
        assert_eq!(t["prefer"], json!({ "reduce_transparency": true }));
        assert_eq!(t["text_scale"], 1.25);
    }

    let patch = LivePrefs::from_prefer(PreferPrefs {
        reduce_motion: Some(true),
        reduce_transparency: None,
        increase_contrast: Some(true),
    });
    w1.apply_prefs(patch);
    w2.apply_prefs(patch);
    w1.advance(1.0 / 60.0);
    w2.advance(1.0 / 60.0);
    for t in [w1.tree(0.1), w2.tree(0.1)] {
        assert_eq!(t["reduced_motion"], true);
        assert_eq!(
            t["prefer"],
            json!({
                "reduce_motion": true,
                "reduce_transparency": true,
                "increase_contrast": true,
            })
        );
        assert_eq!(t["text_scale"], 1.25);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_try_run_applies_cli_flags_and_mid_run_script_events() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = super::headless_run::test_turn();

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) { std::fs::remove_dir_all(&self.0).ok(); }
    }
    let dir = TempDir(std::env::temp_dir().join(format!("rune-prefer-e2e-{}", std::process::id())));
    std::fs::remove_dir_all(&dir.0).ok();
    std::fs::create_dir_all(&dir.0).unwrap();

    fn app_spec() -> AppSpec<()> {
        AppSpec::new("Prefs", (120.0, 80.0), || (), |_: &(), cx: &mut Cx<()>| {
            let tag = format!(
                "rm={} rt={} ic={} ts={:.2}",
                cx.system_reduced_motion(),
                cx.system_reduced_transparency(),
                cx.system_increased_contrast(),
                cx.system_text_scale(),
            );
            col()
                .key("root")
                .size(120.0, 80.0)
                .child(
                    el().key("status")
                        .label(tag)
                        .size(40.0 * cx.system_text_scale(), 20.0)
                        .fill(Color::WHITE)
                        .backdrop_blur(10.0),
                )
        })
    }

    // 1. CLI flags apply on frame 0 and record active preferences in --tree header.
    let cli_tree = dir.0.join("cli.json");
    crate::App::new(app_spec())
        .args(vec_s(&[
            "--prefer", "reduce-motion,reduce-transparency,increase-contrast",
            "--text-scale", "1.3",
            "--scale", "1",
            "--tree", cli_tree.to_str().unwrap(),
        ]))
        .try_run()
        .unwrap();
    let parsed: Value = rune_json::parse_owned(&std::fs::read_to_string(&cli_tree).unwrap()).unwrap();
    assert_eq!(parsed["reduced_motion"], true);
    assert_eq!(
        parsed["prefer"],
        json!({ "reduce_motion": true, "reduce_transparency": true, "increase_contrast": true })
    );
    assert_eq!(parsed["text_scale"], 1.3);
    let status = element_by_key(&parsed, "status");
    assert_eq!(status["label"], "rm=true rt=true ic=true ts=1.30");
    assert_eq!(status["backdropBlur"], 0.0);

    // 2. Mid-run script flips preferences without altering earlier frames.
    let script_path = dir.0.join("script.json");
    std::fs::write(
        &script_path,
        json!([
            { "t": 0.1, "prefer": { "reduce_motion": true, "increase_contrast": true } },
            { "t": 0.2, "text_scale": 1.4 }
        ])
        .to_string(),
    )
    .unwrap();
    let base_tree = dir.0.join("step.json");
    crate::App::new(app_spec())
        .args(vec_s(&[
            "--script", script_path.to_str().unwrap(),
            "--fps", "20",
            "--at", "0.25",
            "--scale", "1",
            "--tree", base_tree.to_str().unwrap(),
            "--tree-at", "0.0,0.1,0.2",
        ]))
        .try_run()
        .unwrap();

    let read_tree = |idx: usize| -> Value {
        let path = super::tree_at_path(&base_tree, idx);
        rune_json::parse_owned(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let t0 = read_tree(0);
    assert!(t0.get("prefer").is_none());
    assert!(t0.get("text_scale").is_none());
    assert_eq!(t0["reduced_motion"], false);
    assert_eq!(element_by_key(&t0, "status")["label"], "rm=false rt=false ic=false ts=1.00");

    let t1 = read_tree(1);
    assert_eq!(t1["reduced_motion"], true);
    assert_eq!(t1["prefer"], json!({ "reduce_motion": true, "increase_contrast": true }));
    assert!(t1.get("text_scale").is_none());
    assert_eq!(element_by_key(&t1, "status")["label"], "rm=true rt=false ic=true ts=1.00");

    let t2 = read_tree(2);
    assert_eq!(t2["prefer"], json!({ "reduce_motion": true, "increase_contrast": true }));
    assert_eq!(t2["text_scale"], 1.4);
    assert_eq!(element_by_key(&t2, "status")["label"], "rm=true rt=false ic=true ts=1.40");
}
