use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rune_json::{Value, json};

use super::args::{Args, TreeTime, parse_tree_at};
use super::headless::Timeline;
use super::{
    AppSpec, Ev, Kind, Pos, ScriptEvent, ScriptPoint, apply_rune_tree_hook, clear_tree_hook, headless,
    headless_run, load_script, parse_script, script_input, script_point, set_tree_hook,
    tree_at_path,
};
use crate::{Color, Cx, Drag, El, Env, Phase, Runtime, col, el, row};

struct TreeHookGuard;
impl Drop for TreeHookGuard {
    fn drop(&mut self) {
        clear_tree_hook();
    }
}

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rune-{tag}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn vec_s(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn parse_tree_at_parses_seconds_and_marks_and_rejects_invalid() {
    assert_eq!(
        parse_tree_at("0, 0.25, 1.5").unwrap(),
        vec![TreeTime::Seconds(0.0), TreeTime::Seconds(0.25), TreeTime::Seconds(1.5)]
    );
    assert_eq!(
        parse_tree_at("mark:start,mark:mid+0.2,0.9").unwrap(),
        vec![TreeTime::Mark("start".into()), TreeTime::Mark("mid+0.2".into()), TreeTime::Seconds(0.9)]
    );
    for bad in ["", "0.1,", ",0.2", "0.1,,0.2", "-0.1", "NaN", "inf", "abc", "mark:"] {
        assert!(parse_tree_at(bad).is_err(), "should reject {bad:?}");
    }
}

#[test]
fn tree_at_flag_requires_tree_and_formats_output_paths() {
    let alone = Args { tree_at: vec![TreeTime::Seconds(0.2)], ..Args::defaults() };
    assert_eq!(alone.validate(), Err("--tree-at needs --tree"));

    let ok = Args::parse_from(vec_s(&["--tree", "out.json", "--tree-at", "0.1,0.5"]));
    assert!(ok.headless());
    assert_eq!(ok.tree_at, vec![TreeTime::Seconds(0.1), TreeTime::Seconds(0.5)]);

    assert_eq!(tree_at_path(Path::new("out.json"), 0), PathBuf::from("out.0.json"));
    assert_eq!(tree_at_path(Path::new("dir/my.tree.json"), 2), PathBuf::from("dir/my.tree.2.json"));
    assert_eq!(tree_at_path(Path::new("dir/tree"), 1), PathBuf::from("dir/tree.1.json"));
    assert_eq!(tree_at_path(Path::new("dir/v1.2"), 0), PathBuf::from("dir/v1.2.0.json"));
}

#[test]
fn timeline_resolves_tree_at_times_marks_and_extends_last_frame() {
    let script = parse_script(json!([
        {"t": 0.2, "type": "mark", "name": "open"},
        {"t": 0.6, "type": "mark", "name": "done"},
    ]));
    let args = Args::parse_from(vec_s(&[
        "--tree", "out.json",
        "--tree-at", "mark:done,0.1,mark:open+0.15",
        "--at", "0.2",
        "--fps", "100",
    ]));
    let tl = Timeline::of(&args, &script).unwrap();
    assert_eq!(tl.snap_frame, 20);
    assert_eq!(tl.tree_frames, vec![(60, 0), (10, 1), (35, 2)]);
    assert_eq!(tl.last_frame, 60, "last_frame extends to cover the latest --tree-at time");

    let missing = Args::parse_from(vec_s(&["--tree", "out.json", "--tree-at", "mark:nope"]));
    assert!(Timeline::of(&missing, &script).unwrap_err().contains("no mark \"nope\""));
}

#[test]
fn drag_to_key_parses_toward_positions_and_exposes_script_point_toward() {
    let script = parse_script(json!([
        {"t": 0.1, "type": "drag", "key": "card", "to": "slot", "dur": 0.05}
    ]));
    assert!(matches!(&script[0].kind, Kind::Move) && matches!(&script[0].pos, Pos::Key(k) if k == "card"));
    assert!(matches!(&script[1].kind, Kind::Down) && matches!(&script[1].pos, Pos::Key(k) if k == "card"));
    let moves = &script[2..script.len() - 1];
    assert!(moves.len() >= 2);
    for m in moves {
        assert!(matches!(m.kind, Kind::Move));
        assert!(matches!(&m.pos, Pos::Toward(k, f) if k == "slot" && (0.0..=1.0).contains(f)));
        assert!(matches!(
            m.public().event,
            ScriptEvent::Pointer { at: ScriptPoint::Toward(ref k), .. } if k == "slot"
        ));
    }
    let last = script.last().unwrap();
    assert!(matches!(last.kind, Kind::Up));
    assert!(matches!(&last.pos, Pos::Toward(k, f) if k == "slot" && (*f - 1.0).abs() < 1e-6));
}

#[test]
fn script_point_toward_caches_target_measured_at_drag_start_even_if_target_moves() {
    struct State {
        target_shift: f32,
        points: Vec<(Phase, [f32; 2])>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("src")
                    .absolute(10.0, 20.0)
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .on_drag(|st: &mut State, d: &mut Drag, _| {
                        st.points.push((d.phase, [d.dx, d.dy]));
                        if d.phase == Phase::Move {
                            // Shift the target during the drag; cached target must not chase it.
                            st.target_shift = 90.0;
                        }
                    }),
            )
            .child(
                el().key("dst")
                    .absolute(100.0 + s.target_shift, 60.0)
                    .size(40.0, 40.0)
                    .fill(Color::WHITE),
            )
    }

    let mut rt = Runtime::new(State { target_shift: 0.0, points: Vec::new() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let src_center = rt.find("src").unwrap();
    let initial_dst_center = rt.find("dst").unwrap();
    assert_eq!(src_center, (20.0, 30.0));
    assert_eq!(initial_dst_center, (120.0, 80.0));

    let script = load_script(&json!([
        {"t": 0.0, "type": "drag", "key": "src", "to": "dst", "dur": 0.05}
    ]));
    let mut last_down = (0.0, 0.0);
    let mut drag_target = None;
    for ev in &script {
        if ev.kind.is_down() {
            drag_target = None;
        }
        let pt = script_point(rt.core(), ev, last_down, &mut drag_target).unwrap();
        if ev.kind.is_down() {
            last_down = pt;
        }
        if ev.kind.is_up() {
            drag_target = None;
        }
        let (core, mut app) = rt.split_mut();
        script_input(core, &mut app, &ev.kind, pt);
        rt.frame(1.0 / 120.0);
    }

    // Target moved on the first move, yet the drag finished at the originally measured centre.
    assert_eq!(rt.find("dst").unwrap(), (210.0, 80.0));
    let (up_phase, up_delta) = *rt.state.points.last().unwrap();
    assert_eq!(up_phase, Phase::Up);
    let expected_dx = initial_dst_center.0 - src_center.0;
    let expected_dy = initial_dst_center.1 - src_center.1;
    assert!((up_delta[0] - expected_dx).abs() < 1e-3 && (up_delta[1] - expected_dy).abs() < 1e-3,
        "expected drag delta ({expected_dx}, {expected_dy}), got {up_delta:?}");

    // Missing target reports a clear error.
    let err = script_point(
        rt.core(),
        &Ev { t: 0.0, kind: Kind::Move, pos: Pos::Toward("missing".into(), 0.5) },
        (0.0, 0.0),
        &mut None,
    )
    .unwrap_err();
    assert!(err.contains("no element with key \"missing\""), "{err}");
}

#[test]
fn set_tree_hook_injects_and_replaces_fields() {
    let _turn = headless_run::test_turn();
    let _guard = TreeHookGuard;

    let mut tree = json!({ "t": 0.25, "elements": [] });
    apply_rune_tree_hook(&mut tree);
    assert!(tree.get("host").is_none());

    set_tree_hook(|t| {
        let host = json!({ "focus": "pane-a", "seen_t": &t["t"] });
        t["host"] = host;
    });
    apply_rune_tree_hook(&mut tree);
    assert_eq!(tree["host"]["focus"], "pane-a");
    assert_eq!(tree["host"]["seen_t"], 0.25);

    set_tree_hook(|t| {
        t["host"] = json!({ "focus": "pane-b" });
    });
    apply_rune_tree_hook(&mut tree);
    assert_eq!(tree["host"]["focus"], "pane-b");
}

#[test]
fn headless_tree_at_drag_to_and_tree_hook_end_to_end() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let _guard = TreeHookGuard;
    let dir = TempDir::new("tree-at-drag-hook");

    let host_stage = Arc::new(Mutex::new(String::from("idle")));
    let hook_stage = host_stage.clone();
    set_tree_hook(move |tree| {
        let stage = hook_stage.lock().unwrap().clone();
        tree["hostStage"] = json!(stage);
    });

    // Store shared state handle via thread-local for the AppSpec init fn pointer.
    thread_local! {
        static STAGE_SLOT: std::cell::RefCell<Option<Arc<Mutex<String>>>> = const { std::cell::RefCell::new(None) };
    }
    STAGE_SLOT.with(|s| *s.borrow_mut() = Some(host_stage.clone()));

    struct State {
        stage: Arc<Mutex<String>>,
        label: String,
        last_pos: Option<[f32; 2]>,
    }

    fn init() -> State {
        let stage = STAGE_SLOT.with(|s| s.borrow_mut().take().unwrap());
        State { stage, label: "idle".into(), last_pos: None }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color::BLACK)
            .child(
                row()
                    .w_full()
                    .h_full()
                    .child(
                        el().key("card")
                            .absolute(20.0, 30.0)
                            .size(40.0, 40.0)
                            .fill(Color::WHITE)
                            .on_drag(|st: &mut State, d: &mut Drag, _| {
                                st.last_pos = Some([d.dx, d.dy]);
                                let next = match d.phase {
                                    Phase::Down => "down",
                                    Phase::Move => "dragging",
                                    Phase::Up => {
                                        // "card" centre is (40, 50), "drop-zone" centre is (170, 100) => delta (130, 50).
                                        if (d.dx - 130.0).abs() < 1.0 && (d.dy - 50.0).abs() < 1.0 {
                                            "dropped-on-target"
                                        } else {
                                            "dropped-elsewhere"
                                        }
                                    }
                                };
                                st.label = next.into();
                                *st.stage.lock().unwrap() = next.into();
                            }),
                    )
                    .child(
                        el().key("drop-zone")
                            .absolute(140.0, 80.0)
                            .size(60.0, 40.0)
                            .fill(Color::WHITE),
                    )
                    .child(crate::text(&s.label).key("status")),
            )
    }

    let script_path = dir.0.join("script.json");
    std::fs::write(
        &script_path,
        json!([
            {"t": 0.1, "type": "drag", "key": "card", "to": "drop-zone", "dur": 0.2},
            {"t": 0.5, "type": "mark", "name": "after"}
        ])
        .to_string(),
    )
    .unwrap();
    let tree_path = dir.0.join("tree.json");

    let args = Args::parse_from(vec_s(&[
        "--script",
        script_path.to_str().unwrap(),
        "--tree",
        tree_path.to_str().unwrap(),
        "--tree-at",
        "0.0,0.2,mark:after",
        "--at",
        "0.6",
        "--fps",
        "60",
        "--scale",
        "1",
    ]));
    let spec = AppSpec::new("tree-at-drag", (240.0, 160.0), init, view);
    headless(crate::App::new(spec), args);

    let read_tree = |p: PathBuf| -> Value {
        rune_json::parse_owned(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))).unwrap()
    };
    let status_text = |tree: &Value| -> String {
        tree["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["key"] == "status")
            .and_then(|e| e["text"].as_str())
            .unwrap_or("")
            .to_owned()
    };

    let t0 = read_tree(dir.0.join("tree.0.json"));
    let t1 = read_tree(dir.0.join("tree.1.json"));
    let t2 = read_tree(dir.0.join("tree.2.json"));
    let t_end = read_tree(tree_path);

    assert!((t0["t"].as_f64().unwrap() - 0.0).abs() < 1e-3);
    assert!((t1["t"].as_f64().unwrap() - 0.2).abs() < 0.02);
    assert!((t2["t"].as_f64().unwrap() - 0.5).abs() < 0.02);
    assert!((t_end["t"].as_f64().unwrap() - 0.6).abs() < 0.02);

    assert_eq!(status_text(&t0), "idle");
    assert_eq!(t0["hostStage"], "idle");

    assert_eq!(status_text(&t1), "dragging");
    assert_eq!(t1["hostStage"], "dragging");

    assert_eq!(status_text(&t2), "dropped-on-target");
    assert_eq!(t2["hostStage"], "dropped-on-target");

    assert_eq!(status_text(&t_end), "dropped-on-target");
    assert_eq!(t_end["hostStage"], "dropped-on-target");
}
