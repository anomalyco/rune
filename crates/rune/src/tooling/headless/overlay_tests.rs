//! Deterministic headless tests for overlay registration, `--list-windows` ordering,
//! `OverlaySpec::scenes`, placement, scripting, `--tree` / `--trace`, and virtual-clock
//! `fade_in` / `fade_out` compositing on `--desktop` (`#4741`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_json::{Value, json};

use crate::desktop::displays::VirtualDesktop;
use crate::desktop::{AnyWindowSpecDesktopExt as _, DesktopOverlay};
use crate::overlay::headless::{HeadlessOverlayPresence, PresenceEffect, PresenceEvent};
use crate::tooling::{AnyWindowSpecHeadlessExt as _, Args, Kind, try_headless, tree_rune_json_core};
use crate::{
    Align, App, AppSpec, Availability, Color, Cx, DisplayTarget, El, KeyPolicy, OverlayInput,
    OverlayLevel, OverlayOptions, OverlayPlacement, OverlaySpec, ScreenEdge, WindowOptions,
    WindowSpec, el,
};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };

fn plain_spec() -> AppSpec<()> {
    AppSpec::new("Main", (200.0, 120.0), || (), |_: &(), _: &mut Cx<()>| {
        el().key("main-bg").w_full().h_full().fill(RED)
    })
}

fn tree_keys(tree: &Value) -> Vec<String> {
    tree["elements"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["key"].as_str().map(str::to_owned))
        .collect()
}

fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("rune-headless-ov-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn flatten_lists_overlays_after_windows_including_dynamic_and_literals() {
    let _turn = crate::tooling::headless_run::test_turn();
    let mut app = App::new(plain_spec());
    assert!(!app.has_pending_headless_overlays());

    let _hud = app.overlay(
        OverlaySpec::new("hud", (180.0, 40.0), |_: &(), _| el().key("hud-root"))
            .edge(ScreenEdge::Top)
            .margin(12.0)
            .align(Align::Center),
        (),
    );
    let _settings = app.window(WindowSpec::new("settings", plain_spec()));
    let _capture = app.overlay(
        OverlaySpec::new("capture", (100.0, 100.0), |_: &(), _| el().key("cap-root"))
            .options(OverlayOptions {
                placement: Some(OverlayPlacement::FullScreen),
                ..Default::default()
            }),
        (),
    );
    // Pre-run dynamic `AppHandle::overlay` is queued and materialized after static overlays.
    let _dyn_ov = app.handle().overlay(|| {
        (OverlaySpec::new("dynamic", (80.0, 30.0), |_: &(), _| el().key("dyn-root")), ())
    });
    assert!(app.has_pending_headless_overlays());

    let main: crate::AnyWindowSpec = WindowSpec::from_app("main", app).into();
    let flat = crate::windows::flatten_with_overlays([main]);
    let keys: Vec<&str> = flat.iter().map(crate::AnyWindowSpec::key).collect();
    assert_eq!(
        keys,
        ["main", "settings", "hud", "capture", "dynamic"],
        "overlays must follow every window in --list-windows order",
    );
    assert!(!flat[0].is_overlay());
    assert!(!flat[1].is_overlay());
    assert!(flat[2].is_overlay());
    assert!(flat[3].is_overlay());
    assert!(flat[4].is_overlay());
    assert!(crate::windows::validate(&flat).is_ok());

    // `--list-windows` entrypoint succeeds without creating a GPU device.
    let mut app2 = App::new(plain_spec());
    let _h2 = app2.overlay(OverlaySpec::new("hud", (100.0, 30.0), |_: &(), _| el()), ());
    let list_args = Args::parse_from(["--list-windows"].map(String::from).into());
    try_headless(app2, list_args).expect("--list-windows succeeds with overlays");
}

#[test]
fn overlay_scenes_apply_in_either_builder_order_and_reject_unknown() {
    let _turn = crate::tooling::headless_run::test_turn();
    #[derive(Default)]
    struct CapState {
        mode: &'static str,
        setup_ran: Arc<AtomicBool>,
    }
    const SCENES: &[(&str, fn(&mut CapState))] = &[
        ("idle", |s| s.mode = "idle"),
        ("capture-drag", |s| s.mode = "dragging"),
    ];
    fn view(s: &CapState, cx: &mut Cx<CapState>) -> El {
        let wk = cx.window_key().unwrap_or("none");
        el().key(format!("{wk}-{}", s.mode)).w_full().h_full()
    }

    // Order A: OverlaySpec::scenes(...).options(...).setup(...)
    let setup_a = Arc::new(AtomicBool::new(false));
    let mut app_a = App::new(plain_spec());
    let _h_a = app_a.overlay(
        OverlaySpec::new("capture", (100.0, 100.0), view)
            .scenes(SCENES)
            .options(OverlayOptions {
                placement: Some(OverlayPlacement::FullScreen),
                input: OverlayInput::All,
                ..Default::default()
            })
            .setup(|s, _| s.setup_ran.store(true, Ordering::Release)),
        CapState { mode: "initial", setup_ran: Arc::clone(&setup_a) },
    );
    let mut flat_a = crate::windows::flatten_with_overlays([WindowSpec::from_app("main", app_a).into()]);
    let cap_a = flat_a.remove(1);
    let args = Args::parse_from(
        ["--window", "capture", "--scene", "capture-drag", "--size", "320x200", "--scale", "1"]
            .map(String::from)
            .into(),
    );
    let desk = super::try_desktop(&args, None).unwrap();
    let wake = super::HeadlessWake::default();
    let hosted = cap_a.into_headless(&args, true, true, 1.0, true, wake.clone()).unwrap();
    let mut pool = super::WindowPool::new(vec![hosted], &args, &desk, 1.0, true, wake).unwrap();
    assert!(setup_a.load(Ordering::Acquire), "overlay setup runs before first frame");
    assert_eq!(pool.windows[0].size, (320.0, 200.0), "FullScreen overlay fills --size");
    assert!(pool.windows[0].transparent);
    assert_eq!(pool.windows[0].app.rt().clear_color(), [0.0; 4]);
    pool.windows[0].app.frame(0.0);
    let tree = tree_rune_json_core(pool.windows[0].app.rt(), 0.0);
    assert!(
        tree_keys(&tree).contains(&"capture-dragging".to_owned()),
        "scene state and window_key visible in overlay tree: {tree}",
    );

    // Order B: OverlaySpec::options(...).scenes(...) + unknown scene error.
    let mut app_b = App::new(plain_spec());
    let _h_b = app_b.overlay(
        OverlaySpec::new("capture", (100.0, 100.0), view)
            .options(OverlayOptions::default())
            .scenes(SCENES),
        CapState::default(),
    );
    let bad_args = Args::parse_from(
        ["--window", "capture", "--scene", "missing"].map(String::from).into(),
    );
    let err = try_headless(app_b, bad_args).unwrap_err().message().to_owned();
    assert!(
        err.contains("no scene \"missing\"") && err.contains("idle") && err.contains("capture-drag"),
        "unexpected scene error: {err}",
    );

    // `--window capture --list-scenes` works GPU-free.
    let mut app_c = App::new(plain_spec());
    let _h_c = app_c.overlay(
        OverlaySpec::new("capture", (100.0, 100.0), view).scenes(SCENES),
        CapState::default(),
    );
    let list_scenes = Args::parse_from(
        ["--window", "capture", "--list-scenes", "--json"].map(String::from).into(),
    );
    try_headless(app_c, list_scenes).expect("--list-scenes succeeds on overlay");
}

#[test]
fn overlay_placement_edge_rect_and_under_pointer_resolve_on_virtual_display() {
    let mut app = App::new(plain_spec());
    let hud = app.overlay(
        OverlaySpec::new("hud", (120.0, 32.0), |_: &(), _| el().key("hud"))
            .edge(ScreenEdge::Top)
            .margin(16.0)
            .align(Align::Center),
        (),
    );
    let mut flat = crate::windows::flatten_with_overlays([WindowSpec::from_app("main", app).into()]);
    let args = Args::parse_from(["--window", "hud", "--size", "400x300", "--scale", "2"].map(String::from).into());
    let desk = super::try_desktop(&args, None).unwrap();
    let wake = super::HeadlessWake::default();
    let hosted = flat.remove(1).into_headless(&args, true, true, 2.0, true, wake.clone()).unwrap();
    let pool = super::WindowPool::new(vec![hosted], &args, &desk, 2.0, true, wake).unwrap();
    assert_eq!(pool.windows[0].size, (120.0, 32.0));
    assert_eq!(pool.windows[0].app.overlay_ref().unwrap().frame(), [140.0, 16.0, 120.0, 32.0]);
    assert_eq!(hud.availability(), Availability::Available);
    assert_eq!(hud.screen_to_local((280 + 20, 32 + 10)), Some((10.0, 5.0)));

    // UnderPointer targets secondary display when scripted pointer sits there.
    let script = json!({
        "displays": [
            {"id": 1, "frame": [0, 0, 800, 600], "scale": 1, "primary": true},
            {"id": 2, "frame": [800, 0, 1000, 700], "scale": 1}
        ],
        "pointer": [1200, 300],
        "events": []
    });
    let multi = VirtualDesktop::from_script(Some(&script), 1.0).unwrap();
    let mut app2 = App::new(plain_spec());
    let _cap = app2.overlay(
        OverlaySpec::new("cap", (50.0, 50.0), |_: &(), _| el())
            .options(OverlayOptions {
                display: DisplayTarget::UnderPointer,
                placement: Some(OverlayPlacement::FullScreen),
                ..Default::default()
            }),
        (),
    );
    let mut flat2 = crate::windows::flatten_with_overlays([WindowSpec::from_app("main", app2).into()]);
    let mut member = flat2.remove(1).desktop(&Args::default(), false, 1.0).unwrap();
    member.start(&multi);
    assert_eq!(member.frame(), [800.0, 0.0, 1000.0, 700.0]);
}

#[test]
fn virtual_clock_presence_fades_over_twelve_frames_at_60fps_and_reverses() {
    let mut p = HeadlessOverlayPresence::default();
    assert!(!p.drawing() && !p.accepts_input() && !p.fading());
    assert_eq!(p.alpha(0.0), 0.0);

    let eff: Vec<_> = p.step(PresenceEvent::Show { fade: 0.0, t: 0.0 }).into_iter().collect();
    assert_eq!(eff, [PresenceEffect::Revealed]);
    assert!(p.drawing() && p.accepts_input() && !p.fading());
    assert_eq!(p.alpha(0.0), 1.0);

    // 0.2 s fade_out at 60 fps = 12 frames.
    let dt = 1.0 / 60.0;
    let eff: Vec<_> = p.step(PresenceEvent::Hide { fade: 0.2, t: 0.0 }).into_iter().collect();
    assert_eq!(eff, [PresenceEffect::InputStopped]);
    let mut alphas = Vec::new();
    for k in 0..12 {
        let t = k as f64 * dt;
        let tick = p.step(PresenceEvent::Tick { t });
        assert!(tick.is_empty(), "frame {k} must stay fading");
        assert!(p.drawing() && !p.accepts_input() && p.fading());
        alphas.push(p.alpha(t));
    }
    assert_eq!(alphas.len(), 12);
    assert!((alphas[0] - 1.0).abs() < 1e-4);
    assert!((alphas[6] - 0.5).abs() < 1e-4);
    assert!((alphas[11] - (1.0 / 12.0)).abs() < 1e-4);
    for w in alphas.windows(2) {
        assert!(w[0] > w[1], "alpha must strictly decrease during fade_out: {alphas:?}");
    }
    let done: Vec<_> = p.step(PresenceEvent::Tick { t: 12.0 * dt }).into_iter().collect();
    assert_eq!(done, [PresenceEffect::Hidden]);
    assert!(!p.drawing() && !p.fading());
    assert_eq!(p.alpha(12.0 * dt), 0.0);

    // fade_in over 0.2 s and mid-fade reversal to hide.
    let eff_in: Vec<_> = p.step(PresenceEvent::Show { fade: 0.2, t: 1.0 }).into_iter().collect();
    assert_eq!(eff_in, [PresenceEffect::Revealed]);
    assert!((p.alpha(1.1) - 0.5).abs() < 1e-4);
    let rev: Vec<_> = p.step(PresenceEvent::Hide { fade: 0.1, t: 1.1 }).into_iter().collect();
    assert_eq!(rev, [PresenceEffect::InputStopped]);
    assert!((p.alpha(1.1) - 0.5).abs() < 1e-4, "reversal keeps current alpha");
    assert!((p.alpha(1.15) - 0.25).abs() < 1e-4);
    let rev_done: Vec<_> = p.step(PresenceEvent::Tick { t: 1.2 }).into_iter().collect();
    assert_eq!(rev_done, [PresenceEffect::Hidden]);
}

#[test]
fn desktop_overlay_z_rank_chrome_input_regions_keys_and_lifecycle() {
    let mut app = App::new(plain_spec());
    let after_hidden_ran = Arc::new(AtomicUsize::new(0));
    let ah = Arc::clone(&after_hidden_ran);

    let ov_regions = app.overlay(
        OverlaySpec::new("regions", (200.0, 100.0), |_: &(), _| {
            el().w_full()
                .h_full()
                .child(el().key("pill").pin(Some(10.0), Some(10.0), None, None).size(50.0, 20.0).hit())
        })
        .options(OverlayOptions {
            input: OverlayInput::Regions,
            keys: KeyPolicy::None,
            level: OverlayLevel::Status,
            ..Default::default()
        }),
        (),
    );
    let ov_top = app.overlay(
        OverlaySpec::new("top-prompt", (200.0, 100.0), |_: &(), _| el().w_full().h_full())
            .options(OverlayOptions {
                input: OverlayInput::All,
                keys: KeyPolicy::OnDemand,
                level: OverlayLevel::AboveOverlays,
                ..Default::default()
            }),
        (),
    );
    let mut flat = crate::windows::flatten_with_overlays([WindowSpec::from_app("main", app).into()]);
    let main_m = flat.remove(0).desktop(&Args::default(), true, 1.0).unwrap();
    let mut reg_m = flat.remove(0).desktop(&Args::default(), false, 1.0).unwrap();
    let mut top_m = flat.remove(0).desktop(&Args::default(), false, 1.0).unwrap();

    let desk = VirtualDesktop::single(1.0);
    reg_m.start(&desk);
    top_m.start(&desk);

    // Stacking strictly above windows; no window shadow or rounded corner.
    assert!(main_m.z_rank() < reg_m.z_rank());
    assert!(reg_m.z_rank() < top_m.z_rank());
    assert!(!reg_m.shadow() && reg_m.radius() == 0.0);
    assert!(!top_m.shadow() && top_m.radius() == 0.0);

    // Hidden initially until `show()`.
    assert!(!reg_m.visible() && reg_m.click_through() && !reg_m.can_key());
    ov_regions.show();
    let ch = reg_m.drain(&desk, 0.0);
    assert!(ch.front && !ch.keys);
    assert!(reg_m.visible() && !reg_m.click_through() && !reg_m.can_key());
    reg_m.advance(0.0);
    assert!(reg_m.hit_local((20.0, 15.0)), "inside El::hit() intercepts pointer");
    assert!(!reg_m.hit_local((150.0, 80.0)), "outside El::hit() passes through");

    // fade_out runs after_hidden only once fade finishes.
    ov_regions.after_hidden(move |_, _| { ah.fetch_add(1, Ordering::AcqRel); });
    ov_regions.fade_out(Duration::from_millis(200));
    let _fade_ch = reg_m.drain(&desk, 0.0);
    assert!(reg_m.visible() && reg_m.click_through(), "fading out draws without taking input");
    reg_m.advance(0.1);
    assert!(reg_m.visible());
    assert_eq!(after_hidden_ran.load(Ordering::Acquire), 0);
    reg_m.advance(0.1);
    assert!(!reg_m.visible());
    assert_eq!(after_hidden_ran.load(Ordering::Acquire), 1);

    // OnDemand key policy honors request_keys / release_keys and close().
    ov_top.show();
    let _show_ch = top_m.drain(&desk, 0.0);
    assert!(top_m.can_key());
    ov_top.request_keys();
    let take_ch = top_m.drain(&desk, 0.0);
    assert!(take_ch.keys);
    ov_top.release_keys();
    let rel_ch = top_m.drain(&desk, 0.0);
    assert!(rel_ch.release_keys);
    ov_top.close();
    let _close_ch = top_m.drain(&desk, 0.0);
    assert!(top_m.finished() && !top_m.visible());
    assert!(std::mem::size_of::<DesktopOverlay>() > 0);
}

#[test]
fn script_window_drag_reaches_overlay_and_duplicate_dynamic_rejected() {
    let log: Arc<Mutex<Vec<(String, Option<String>)>>> = Arc::new(Mutex::new(Vec::new()));
    let log_ov = Arc::clone(&log);

    struct DragState {
        log: Arc<Mutex<Vec<(String, Option<String>)>>>,
        dragged: bool,
    }
    fn cap_view(s: &DragState, _cx: &mut Cx<DragState>) -> El {
        let tag = if s.dragged { "cap-dragged" } else { "cap-idle" };
        el().key(tag)
            .w_full()
            .h_full()
            .on_drag(move |st: &mut DragState, ev, tx| {
                st.dragged = true;
                st.log.lock().unwrap().push((format!("{:.0},{:.0}", ev.x, ev.y), tx.window_key().map(str::to_owned)));
            })
    }

    let mut app = App::new(plain_spec());
    let cap_handle = app.overlay(
        OverlaySpec::new("capture", (200.0, 150.0), cap_view).options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            input: OverlayInput::All,
            ..Default::default()
        }),
        DragState { log: log_ov, dragged: false },
    );
    cap_handle.show();
    let app_handle = app.handle();

    let args = Args::parse_from(["--size", "200x150", "--scale", "1"].map(String::from).into());
    let desk = super::try_desktop(&args, None).unwrap();
    let wake = super::HeadlessWake::default();
    let flat = crate::windows::flatten_with_overlays([WindowSpec::from_app("main", app).into()]);
    let hosted: Vec<_> = flat
        .into_iter()
        .enumerate()
        .map(|(i, w)| w.into_headless(&args, i == 0, i == 0, 1.0, true, wake.clone()).unwrap())
        .collect();
    let mut pool = super::WindowPool::new(hosted, &args, &desk, 1.0, true, wake).unwrap();
    let _place = pool.drain_all(&args, &desk, 0.0, Some(0)).unwrap();
    for w in &mut pool.windows {
        w.app.frame(0.0);
    }

    // Dynamic duplicate overlay key queued mid-run is rejected cleanly.
    let dup = app_handle.overlay(|| (OverlaySpec::new("capture", (40.0, 40.0), |_: &(), _| el()), ()));
    let _place = pool.drain_all(&args, &desk, 0.0, Some(0)).unwrap();
    assert_eq!(pool.windows.len(), 2);
    assert_eq!(dup.availability(), Availability::Unavailable);
    assert!(dup.failure().is_some());

    // Script `{"window": "capture", "type": "drag", ...}` reaches the overlay's on_drag handler.
    let script_json = json!([
        { "t": 0.0, "window": "capture", "type": "drag", "at": [10.0, 10.0], "dx": 80.0, "dy": 50.0, "dur": 0.05 }
    ]);
    let events = crate::tooling::try_load_script(&script_json).unwrap();
    for ev in &events {
        if let Kind::SelectWindow(k) = &ev.kind {
            pool.select_window(k).unwrap();
            continue;
        }
        let (idx, pt) = pool.resolve_script_target(ev).unwrap();
        assert_eq!(pool.windows[idx].key, "capture");
        pool.windows[idx].app.script_input_at(&ev.kind, pt, ev.t);
    }
    pool.windows[1].app.frame(0.05);
    let entries = log.lock().unwrap();
    assert!(!entries.is_empty(), "overlay on_drag must receive scripted drag events");
    assert!(entries.iter().all(|(_, k)| k.as_deref() == Some("capture")));
    let tree = tree_rune_json_core(pool.windows[1].app.rt(), 0.05);
    assert!(tree_keys(&tree).contains(&"cap-dragged".to_owned()));
}

#[test]
fn gpu_overlay_snap_transparent_scene_and_trace() {
    if crate::render::Gpu::test_headless().is_none() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    #[derive(Default)]
    struct Cap { active: bool }
    const SCENES: &[(&str, fn(&mut Cap))] = &[("capture-drag", |s| s.active = true)];
    fn view(s: &Cap, _: &mut Cx<Cap>) -> El {
        let color = if s.active { GREEN } else { BLUE };
        el().key("cap-root")
            .w_full()
            .h_full()
            .child(
                el().key(if s.active { "selection-box" } else { "idle-box" })
                    .pin(Some(10.0), Some(10.0), None, None)
                    .size(40.0, 30.0)
                    .fill(color),
            )
    }

    let dir = unique_temp_dir("snap");
    let snap = dir.join("out.png");
    let tree_path = dir.join("tree.json");
    let trace_path = dir.join("trace.jsonl");

    let mut app = App::new(plain_spec());
    let _cap_handle = app.overlay(
        OverlaySpec::new("capture", (20.0, 20.0), view)
            .options(OverlayOptions {
                placement: Some(OverlayPlacement::FullScreen),
                input: OverlayInput::All,
                ..Default::default()
            })
            .scenes(SCENES),
        Cap::default(),
    );
    let args = Args::parse_from(
        [
            "--window", "capture",
            "--scene", "capture-drag",
            "--size", "120x80",
            "--scale", "1",
            "--snap", snap.to_str().unwrap(),
            "--tree", tree_path.to_str().unwrap(),
            "--trace", trace_path.to_str().unwrap(),
        ]
        .map(String::from)
        .into(),
    );
    try_headless(app, args).unwrap();

    let img = crate::tooling::test_png::open(&snap).unwrap();
    assert_eq!(img.dimensions(), (120, 80));
    let inside = img.get_pixel(25, 25).0;
    let clear = img.get_pixel(100, 60).0;
    assert!(inside[1] > 200 && inside[0] < 30 && inside[3] == 255, "scene green rect: {inside:?}");
    assert_eq!(clear[3], 0, "clear overlay area must stay transparent: {clear:?}");

    let tree: Value = rune_json::parse_owned(&std::fs::read_to_string(&tree_path).unwrap()).unwrap();
    assert!(tree_keys(&tree).contains(&"selection-box".to_owned()));
    let trace = std::fs::read_to_string(&trace_path).unwrap();
    assert!(trace.contains("selection-box"), "trace must record overlay element keys: {trace}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn gpu_desktop_overlay_composites_above_window_and_fades_out() {
    if crate::render::Gpu::test_headless().is_none() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = unique_temp_dir("desktop-fade");
    let bg = dir.join("bg.png");
    crate::tooling::test_png::RgbaImage::from_pixel(100, 100, [20, 20, 20, 255]).save(&bg).unwrap();
    let out = dir.join("frames");
    std::fs::create_dir_all(&out).unwrap();

    type HandleSlot = Option<crate::OverlayHandle<()>>;
    let main_tap_spec = AppSpec::new("Main", (100.0, 100.0), || None::<crate::OverlayHandle<()>>, |_: &HandleSlot, _| {
        el().key("trigger")
            .w_full()
            .h_full()
            .fill(RED)
            .on_press(|h: &mut HandleSlot| {
                if let Some(ov) = h.as_ref() {
                    ov.fade_out(Duration::from_millis(200));
                }
            })
    });
    let mut app = App::new(main_tap_spec);
    app.window_options = WindowOptions {
        position: Some((0, 0)),
        borderless: true,
        ..Default::default()
    };
    let overlay = app.overlay(
        OverlaySpec::new("cover", (100.0, 100.0), |_: &(), _| {
            el().key("cover-blue").w_full().h_full().fill(BLUE)
        })
        .options(OverlayOptions {
            placement: Some(OverlayPlacement::FullScreen),
            input: OverlayInput::None,
            ..Default::default()
        }),
        (),
    );
    overlay.show();
    let ov_bind = overlay.clone();
    app.handle().update(move |s, _| *s = Some(ov_bind));

    let script = dir.join("script.json");
    // Explicit zero hold releases on frame 3 (t = 0.05 s) instead of waiting the default 80 ms hold.
    std::fs::write(&script, r#"[{"t": 0.05, "type": "tap", "x": 50, "y": 50, "hold": 0.0}]"#).unwrap();
    let args = Args::parse_from(
        [
            "--desktop", bg.to_str().unwrap(),
            "--size", "100x100",
            "--scale", "1",
            "--fps", "60",
            "--script", script.to_str().unwrap(),
            "--frames", "20",
            "--out", out.to_str().unwrap(),
        ]
        .map(String::from)
        .into(),
    );
    try_headless(app, args).unwrap();

    let px = |frame: usize| -> [u8; 4] {
        let p = out.join(format!("frame_{frame:04}.png"));
        crate::tooling::test_png::open(p).unwrap().get_pixel(50, 50).0
    };
    let f_shown = px(0);
    let f_mid = px(9);   // ~0.10 s into 0.20 s fade (started at frame 3 = 0.05 s)
    let f_done = px(18); // at 0.30 s, cleanly past the 0.20 s fade, overlay hidden
    assert!(f_shown[2] > 220 && f_shown[0] < 20, "frame 0 shows blue overlay on top: {f_shown:?}");
    assert!(f_mid[0] > 40 && f_mid[2] > 40, "mid-fade frame blends blue overlay over red window: {f_mid:?}");
    assert!(f_done[0] > 220 && f_done[2] < 20, "post-fade frame reveals red window underneath: {f_done:?}");

    std::fs::remove_dir_all(&dir).ok();
}