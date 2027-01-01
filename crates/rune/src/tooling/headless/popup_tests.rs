//! End-to-end headless `--script` and `--tree` tests for simulated `PopupHost` popups (#14031).

#![cfg(feature = "desktop-shell")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rune_json::Value;

use crate::popup::{PopupDismissReason, PopupHost, PopupId, PopupOutcome, PopupPlacement, PopupSpec};
use crate::{App, AppSpec, Color, Cx, Drag, El, Phase, Tx, WheelEvent, el, text};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-headless-popup-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn read_json(path: &std::path::Path) -> Value {
    let raw = std::fs::read_to_string(path).expect("read tree json");
    rune_json::parse_owned(&raw).expect("parse tree json")
}

fn run_tree_script<S: 'static>(
    app: App<S>,
    dir: &TempDir,
    script_json: &str,
    extra_args: &[&str],
) -> PathBuf {
    let script = dir.join("script.json");
    let tree = dir.join("tree.json");
    std::fs::write(&script, script_json).unwrap();
    let mut argv: Vec<String> = [
        "--scale",
        "1",
        "--script",
        script.to_str().unwrap(),
        "--tree",
        tree.to_str().unwrap(),
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    argv.extend(extra_args.iter().map(|s| (*s).to_owned()));
    app.args(argv).try_run().expect("headless try_run");
    tree
}

#[test]
fn script_taps_popup_by_key_and_point_waits_and_dumps_tree() {
    struct State {
        host: PopupHost,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    fn menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().fill(Color::BLACK).child(
            el().key("item")
                .label("Item")
                .absolute(10.0, 12.0)
                .size(120.0, 48.0)
                .child(text("Item"))
                .on_press(|s: &mut State| s.log.lock().unwrap().push("item")),
        )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("behind")
                    .absolute(20.0, 60.0)
                    .size(160.0, 80.0)
                    .on_press(|s: &mut State| s.log.lock().unwrap().push("behind")),
            )
            .child(
                el().key("open")
                    .absolute(20.0, 10.0)
                    .size(80.0, 30.0)
                    .on_press(|s: &mut State| {
                        let spec = PopupSpec::new(PopupPlacement::at_point(
                            20.0,
                            60.0,
                            (160.0, 80.0),
                        ))
                        .dismiss_on_outside_click(false);
                        let _ = s.host.open_shared(&spec, menu);
                    }),
            )
    }

    let dir = TempDir::new("tap-tree");
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new(
        "popup-tap-tree",
        (300.0, 200.0),
        || State {
            host: PopupHost::new(),
            log: Arc::default(),
        },
        view,
    ))
    .init(move || State {
        host: PopupHost::new(),
        log: log_init,
    })
    .popup_host(|s: &mut State| &mut s.host);

    let script = r#"{"events":[
        {"t":0.05,"type":"mark","name":"before"},
        {"t":0.10,"type":"tap","key":"open"},
        {"t":0.25,"type":"wait","key":"item","wait_s":1.0},
        {"t":0.30,"type":"mark","name":"open"},
        {"t":0.40,"type":"tap","key":"item"},
        {"t":0.60,"type":"tap","x":80,"y":90},
        {"t":0.80,"type":"mark","name":"end"}
    ]}"#;
    let tree_path = run_tree_script(
        app,
        &dir,
        script,
        &["--tree-at", "mark:before,mark:open", "--at", "mark:end"],
    );

    // Before opening, `--tree` omits `popups` so existing output is unchanged.
    let before = read_json(&crate::tooling::tree_at_path(&tree_path, 0));
    assert!(before.get("popups").is_none(), "no popup open: {before}");

    // While open, `--tree` lists the popup and its elements in window points.
    let open = read_json(&crate::tooling::tree_at_path(&tree_path, 1));
    let popups = open["popups"].as_array().expect("popups array");
    assert_eq!(popups.len(), 1);
    assert!(popups[0]["id"].as_u64().is_some());
    assert!(popups[0]["host"].as_u64().is_some());
    assert_eq!(popups[0]["passive"].as_bool(), Some(false));
    let rect: Vec<f64> = popups[0]["rect"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(rect, vec![20.0, 60.0, 160.0, 80.0]);
    let item = popups[0]["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"].as_str() == Some("item"))
        .expect("item element in popup tree");
    let item_rect: Vec<f64> = item["rect"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(item_rect, vec![30.0, 72.0, 120.0, 48.0]);

    // Both the keyed tap and coordinate tap hit the popup item, never the window behind it.
    assert_eq!(*log.lock().unwrap(), vec!["item", "item"]);
}

#[test]
fn script_prefers_topmost_popup_and_skips_passive_popup() {
    struct State {
        host: PopupHost,
        log: Arc<Mutex<Vec<&'static str>>>,
    }

    fn bottom_menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("dup")
                .w_full()
                .h_full()
                .on_press(|s: &mut State| s.log.lock().unwrap().push("bottom")),
        )
    }

    fn top_menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("dup")
                .w_full()
                .h_full()
                .on_press(|s: &mut State| s.log.lock().unwrap().push("top")),
        )
    }

    fn tooltip(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("tip")
                .w_full()
                .h_full()
                .on_press(|s: &mut State| s.log.lock().unwrap().push("passive")),
        )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("dup")
                    .absolute(20.0, 60.0)
                    .size(120.0, 80.0)
                    .on_press(|s: &mut State| s.log.lock().unwrap().push("window-dup")),
            )
            .child(
                el().key("under-tip")
                    .absolute(180.0, 60.0)
                    .size(100.0, 60.0)
                    .on_press(|s: &mut State| s.log.lock().unwrap().push("under-tip")),
            )
            .child(
                el().key("open")
                    .absolute(10.0, 10.0)
                    .size(80.0, 24.0)
                    .on_press(|s: &mut State| {
                        let first = PopupSpec::new(PopupPlacement::at_point(
                            20.0,
                            60.0,
                            (120.0, 80.0),
                        ))
                        .dismiss_on_outside_click(false);
                        let second = PopupSpec::new(PopupPlacement::at_point(
                            20.0,
                            60.0,
                            (120.0, 80.0),
                        ))
                        .dismiss_on_outside_click(false);
                        let tip = PopupSpec::new(PopupPlacement::at_point(
                            180.0,
                            60.0,
                            (100.0, 60.0),
                        ))
                        .passive(true)
                        .dismiss_on_outside_click(false);
                        let _ = s.host.open_shared(&first, bottom_menu);
                        let _ = s.host.open_shared(&second, top_menu);
                        let _ = s.host.open_shared(&tip, tooltip);
                    }),
            )
    }

    let dir = TempDir::new("topmost-passive");
    let log = Arc::new(Mutex::new(Vec::new()));
    let log_init = Arc::clone(&log);
    let app = App::new(AppSpec::new(
        "popup-topmost-passive",
        (320.0, 200.0),
        || State {
            host: PopupHost::new(),
            log: Arc::default(),
        },
        view,
    ))
    .init(move || State {
        host: PopupHost::new(),
        log: log_init,
    })
    .popup_host(|s: &mut State| &mut s.host);

    let script = r#"{"events":[
        {"t":0.10,"type":"tap","key":"open"},
        {"t":0.25,"type":"wait","key":"tip","wait_s":1.0},
        {"t":0.30,"type":"tap","key":"dup"},
        {"t":0.50,"type":"tap","x":60,"y":90},
        {"t":0.70,"type":"tap","x":220,"y":90},
        {"t":0.90,"type":"mark","name":"end"}
    ]}"#;
    let tree_path = run_tree_script(app, &dir, script, &["--at", "mark:end"]);
    let tree = read_json(&tree_path);
    let popups = tree["popups"].as_array().expect("popups array");
    assert_eq!(popups.len(), 3);
    assert_eq!(popups[2]["passive"].as_bool(), Some(true));
    assert_eq!(*log.lock().unwrap(), vec!["top", "top", "under-tip"]);
}

#[test]
fn script_routes_hover_leave_wheel_capture_and_outside_dismiss() {
    #[derive(Default)]
    struct Record {
        hover: Vec<bool>,
        popup_wheel_dy: Vec<f32>,
        window_wheel_dy: Vec<f32>,
        drag_phases: Vec<Phase>,
        max_drag_dx: f32,
        outside_pressed: bool,
    }

    struct State {
        host: PopupHost,
        rec: Arc<Mutex<Record>>,
    }

    fn menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("pad")
                .w_full()
                .h_full()
                .on_hover_change(|s: &mut State, over: bool, _: &mut Tx| {
                    s.rec.lock().unwrap().hover.push(over);
                })
                .on_wheel(|s: &mut State, ev: WheelEvent, _: &mut Tx| {
                    s.rec.lock().unwrap().popup_wheel_dy.push(ev.dy);
                    true
                })
                .on_drag(|s: &mut State, d: &mut Drag, _: &mut Tx| {
                    let mut rec = s.rec.lock().unwrap();
                    if rec.drag_phases.last() != Some(&d.phase) {
                        rec.drag_phases.push(d.phase);
                    }
                    if d.dx > rec.max_drag_dx {
                        rec.max_drag_dx = d.dx;
                    }
                }),
        )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .on_wheel(|s: &mut State, ev: WheelEvent, _: &mut Tx| {
                s.rec.lock().unwrap().window_wheel_dy.push(ev.dy);
                true
            })
            .child(
                el().key("open")
                    .absolute(10.0, 10.0)
                    .size(80.0, 24.0)
                    .on_press(|s: &mut State| {
                        let spec = PopupSpec::new(PopupPlacement::at_point(
                            20.0,
                            60.0,
                            (100.0, 80.0),
                        ))
                        .dismiss_on_outside_click(true);
                        let _ = s.host.open_shared(&spec, menu);
                    }),
            )
            .child(
                el().key("outside")
                    .absolute(220.0, 10.0)
                    .size(60.0, 24.0)
                    .on_press(|s: &mut State| {
                        s.rec.lock().unwrap().outside_pressed = true;
                    }),
            )
    }

    let dir = TempDir::new("hover-wheel-drag-dismiss");
    let rec = Arc::new(Mutex::new(Record::default()));
    let rec_init = Arc::clone(&rec);
    let app = App::new(AppSpec::new(
        "popup-hover-wheel-drag",
        (320.0, 200.0),
        || State {
            host: PopupHost::new(),
            rec: Arc::default(),
        },
        view,
    ))
    .init(move || State {
        host: PopupHost::new(),
        rec: rec_init,
    })
    .popup_host(|s: &mut State| &mut s.host);

    let script = r#"{"events":[
        {"t":0.10,"type":"tap","key":"open"},
        {"t":0.25,"type":"wait","key":"pad","wait_s":1.0},
        {"t":0.30,"type":"move","key":"pad"},
        {"t":0.35,"type":"wheel","dy":-30},
        {"t":0.45,"type":"move","x":250,"y":150},
        {"t":0.55,"type":"drag","key":"pad","dx":180,"dy":0,"dur":0.2},
        {"t":0.90,"type":"tap","key":"outside"},
        {"t":1.10,"type":"mark","name":"end"}
    ]}"#;
    let tree_path = run_tree_script(app, &dir, script, &["--at", "mark:end"]);

    let r = rec.lock().unwrap();
    assert!(
        r.hover.starts_with(&[true, false]),
        "popup should hear enter then leave: {:?}",
        r.hover
    );
    assert_eq!(r.popup_wheel_dy, vec![-30.0]);
    assert!(r.window_wheel_dy.is_empty(), "window should not hear popup wheel: {:?}", r.window_wheel_dy);
    assert_eq!(r.drag_phases, vec![Phase::Down, Phase::Move, Phase::Up]);
    assert!(
        r.max_drag_dx > 120.0,
        "drag should stay captured on popup past its right edge, got {}",
        r.max_drag_dx
    );
    assert!(r.outside_pressed, "outside press should still reach the window");
    drop(r);

    let after = read_json(&tree_path);
    assert!(after.get("popups").is_none(), "outside press should dismiss popup: {after}");
}

#[test]
fn script_releases_popup_capture_when_popup_closes_mid_press() {
    struct State {
        host: PopupHost,
        open_id: Option<PopupId>,
        window_hovered: Arc<Mutex<Vec<bool>>>,
    }

    fn menu(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("close-on-down")
                .w_full()
                .h_full()
                .press_on_down()
                .on_press(|s: &mut State| {
                    if let Some(id) = s.open_id.take() {
                        s.host.dismiss(id, PopupDismissReason::Programmatic);
                    }
                }),
        )
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key("open")
                    .absolute(10.0, 10.0)
                    .size(80.0, 24.0)
                    .on_press(|s: &mut State| {
                        let spec = PopupSpec::new(PopupPlacement::at_point(
                            20.0,
                            60.0,
                            (100.0, 60.0),
                        ))
                        .dismiss_on_outside_click(false);
                        if let PopupOutcome::Native(p) = s.host.open_shared(&spec, menu) {
                            s.open_id = Some(p.id());
                        }
                    }),
            )
            .child(
                el().key("win-target")
                    .absolute(180.0, 60.0)
                    .size(80.0, 60.0)
                    .on_hover_change(|s: &mut State, over: bool, _: &mut Tx| {
                        s.window_hovered.lock().unwrap().push(over);
                    }),
            )
    }

    let dir = TempDir::new("close-mid-press");
    let hovered = Arc::new(Mutex::new(Vec::new()));
    let hovered_init = Arc::clone(&hovered);
    let app = App::new(AppSpec::new(
        "popup-close-mid-press",
        (300.0, 180.0),
        || State {
            host: PopupHost::new(),
            open_id: None,
            window_hovered: Arc::default(),
        },
        view,
    ))
    .init(move || State {
        host: PopupHost::new(),
        open_id: None,
        window_hovered: hovered_init,
    })
    .popup_host(|s: &mut State| &mut s.host);

    let script = r#"{"events":[
        {"t":0.10,"type":"tap","key":"open"},
        {"t":0.25,"type":"wait","key":"close-on-down","wait_s":1.0},
        {"t":0.30,"type":"down","key":"close-on-down"},
        {"t":0.45,"type":"move","key":"win-target"},
        {"t":0.55,"type":"up","key":"win-target"},
        {"t":0.65,"type":"mark","name":"end"}
    ]}"#;
    let tree_path = run_tree_script(app, &dir, script, &["--at", "mark:end"]);
    let after = read_json(&tree_path);
    assert!(after.get("popups").is_none(), "popup should be closed: {after}");
    assert!(
        hovered.lock().unwrap().contains(&true),
        "move after popup closes mid-press should reach window target: {:?}",
        *hovered.lock().unwrap()
    );
}
