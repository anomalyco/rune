//! Regression tests for initial and single-window `window_focus` delivery in headless
//! `WindowPool` runs (issue #4131).

use std::sync::{Arc, Mutex};

use super::*;
use crate::tooling::{Args, Kind};
use crate::{
    App, AppSpec, Cx, Drag, El, Phase, PressActivation, Tx, WindowHandle, WindowOptions,
    WindowSpec, el, open_window,
};

#[derive(Default)]
struct Log {
    app_focus: Vec<bool>,
    el_focus: Vec<bool>,
    press: Vec<Option<PressActivation>>,
    vertices: Vec<(f32, f32)>,
}

struct State {
    log: Arc<Mutex<Log>>,
    focus_click: bool,
}

fn canvas_view(_: &State, _: &mut Cx<State>) -> El {
    el().key("canvas")
        .w_full()
        .h_full()
        .on_window_focus(|s: &mut State, focused, _| {
            s.log.lock().unwrap().el_focus.push(focused);
        })
        .on_drag(|s: &mut State, d: &mut Drag, tx| match d.phase {
            Phase::Down => {
                let act = tx.press_activation();
                s.log.lock().unwrap().press.push(act);
                s.focus_click = act == Some(PressActivation::Activating);
            }
            Phase::Up if !s.focus_click => {
                s.log.lock().unwrap().vertices.push((d.x, d.y));
            }
            _ => {}
        })
}

fn on_app_focus(s: &mut State, focused: bool, _: &mut Tx) {
    s.log.lock().unwrap().app_focus.push(focused);
}

fn make_single_window(
    args: &Args,
    options: WindowOptions,
    handle: Option<WindowHandle>,
    wake: HeadlessWake,
) -> (HostedWindow, Arc<Mutex<Log>>) {
    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let spec = AppSpec::new("Canvas", (200.0, 120.0), || unreachable!(), canvas_view);
    let app = App::new(spec)
        .init(move || State { log: log_init, focus_click: false })
        .on_focus(on_app_focus);
    let win = HostedWindow::from_app(
        "main".into(),
        app,
        options,
        handle,
        false,
        args,
        true,
        true,
        1.0,
        true,
        wake,
    )
    .unwrap();
    (win, log)
}

fn click(win: &mut HostedWindow, x: f32, y: f32) {
    win.app.script_input(&Kind::Move, (x, y));
    win.app.script_input(&Kind::Down, (x, y));
    win.app.script_input(&Kind::Up, (x, y));
    win.app.frame(1.0 / 60.0);
}

#[test]
fn single_visible_window_receives_initial_focus_and_press_activation_advances() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let (win, log) = make_single_window(&args, WindowOptions::default(), None, wake.clone());

    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    assert_eq!(pool.active, Some(0));
    assert!(pool.windows[0].app.rt().window_has_focus());
    assert_eq!(log.lock().unwrap().app_focus, vec![true]);

    pool.windows[0].app.frame(0.0);
    assert_eq!(log.lock().unwrap().el_focus, vec![true]);

    // First click transitions JustFocused -> Focused (Unknown on headless's platform verdict,
    // never stuck at Activating); subsequent clicks are Ordinary.
    click(&mut pool.windows[0], 40.0, 30.0);
    click(&mut pool.windows[0], 80.0, 50.0);
    click(&mut pool.windows[0], 110.0, 70.0);
    {
        let g = log.lock().unwrap();
        assert_eq!(
            g.press,
            vec![
                Some(PressActivation::Unknown),
                Some(PressActivation::Ordinary),
                Some(PressActivation::Ordinary),
            ]
        );
        assert_eq!(g.vertices, vec![(40.0, 30.0), (80.0, 50.0), (110.0, 70.0)]);
    }

    // Explicit script blur returns WindowFocusActivation to Unfocused; refocus recovers cleanly.
    pool.windows[0].app.script_input(&Kind::Focus(false), (0.0, 0.0));
    click(&mut pool.windows[0], 20.0, 20.0);
    pool.windows[0].app.script_input(&Kind::Focus(true), (0.0, 0.0));
    click(&mut pool.windows[0], 50.0, 40.0);
    click(&mut pool.windows[0], 90.0, 60.0);

    let g = log.lock().unwrap();
    assert_eq!(g.app_focus, vec![true, false, true]);
    assert_eq!(g.el_focus, vec![true, false, true]);
    assert_eq!(
        g.press,
        vec![
            Some(PressActivation::Unknown),
            Some(PressActivation::Ordinary),
            Some(PressActivation::Ordinary),
            Some(PressActivation::Activating),
            Some(PressActivation::Unknown),
            Some(PressActivation::Ordinary),
        ]
    );
    assert_eq!(
        g.vertices,
        vec![(40.0, 30.0), (80.0, 50.0), (110.0, 70.0), (50.0, 40.0), (90.0, 60.0)]
    );
}

#[test]
fn single_hidden_window_receives_focus_when_shown_and_after_hide_reshow() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let handle = WindowHandle::new("main");
    let hidden = { let mut __o: crate::WindowOptions = Default::default(); __o.visible = false; __o };
    let (win, log) = make_single_window(&args, hidden, Some(handle.clone()), wake.clone());

    let mut pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    assert_eq!(pool.active, None);
    assert!(!pool.windows[0].app.rt().window_has_focus());
    assert!(log.lock().unwrap().app_focus.is_empty());

    // First activation of a lone window (`windows.len() == 1 && active == None`) must deliver focus.
    handle.open();
    pool.drain_all(&args, &desktop, 0.01, Some(0)).unwrap();
    pool.windows[0].app.frame(0.0);
    assert_eq!(pool.active, Some(0));
    assert!(pool.windows[0].app.rt().window_has_focus());
    assert_eq!(log.lock().unwrap().app_focus, vec![true]);

    // Hiding blurs it; showing again must re-deliver `window_focus(true)`.
    handle.hide();
    pool.drain_all(&args, &desktop, 0.02, Some(1)).unwrap();
    assert_eq!(pool.active, None);
    assert!(!pool.windows[0].app.rt().window_has_focus());
    assert_eq!(log.lock().unwrap().app_focus, vec![true, false]);

    handle.show();
    pool.drain_all(&args, &desktop, 0.03, Some(2)).unwrap();
    assert_eq!(pool.active, Some(0));
    assert!(pool.windows[0].app.rt().window_has_focus());
    assert_eq!(log.lock().unwrap().app_focus, vec![true, false, true]);

    click(&mut pool.windows[0], 30.0, 30.0);
    click(&mut pool.windows[0], 60.0, 40.0);
    assert_eq!(
        log.lock().unwrap().press,
        vec![Some(PressActivation::Unknown), Some(PressActivation::Ordinary)]
    );
}

#[test]
fn list_windows_pool_does_not_dispatch_initial_focus() {
    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--list-windows", "--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let (win, log) = make_single_window(&args, WindowOptions::default(), None, wake.clone());

    let pool = WindowPool::new(vec![win], &args, &desktop, 1.0, true, wake).unwrap();
    assert_eq!(pool.active, Some(0));
    assert!(!pool.windows[0].app.rt().window_has_focus());
    assert!(log.lock().unwrap().app_focus.is_empty());
}

#[test]
fn startup_window_flag_focuses_selected_window_only_once() {
    let _opened = OpenedGuard::new();
    let main_focus = Arc::new(Mutex::new(Vec::<bool>::new()));
    let popout_focus = Arc::new(Mutex::new(Vec::<bool>::new()));
    let mf = Arc::clone(&main_focus);
    let pf = Arc::clone(&popout_focus);

    struct Rec(Arc<Mutex<Vec<bool>>>);
    fn rec_focus(s: &mut Rec, focused: bool, _: &mut Tx) {
        s.0.lock().unwrap().push(focused);
    }

    let popout_spec_log = Arc::clone(&pf);
    let main_spec = AppSpec::new("Main", (200.0, 120.0), || unreachable!(), |_, _| el().w_full().h_full());
    let main_app = App::new(main_spec)
        .init(move || {
            let pop_log = Arc::clone(&popout_spec_log);
            let pop_spec = AppSpec::new("Popout", (120.0, 80.0), || unreachable!(), |_, _| el().w_full().h_full());
            let pop_app = App::new(pop_spec).init(move || Rec(pop_log)).on_focus(rec_focus);
            drop(open_window(WindowSpec::from_app("popout-1", pop_app)));
            Rec(mf)
        })
        .on_focus(rec_focus);

    let args = Args::parse_from(["--window", "popout-1", "--scale", "1"].map(String::from).into());
    let desktop = crate::tooling::try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();
    let main_win = HostedWindow::from_app(
        "main".into(),
        main_app,
        WindowOptions::default(),
        None,
        false,
        &args,
        false,
        true,
        1.0,
        true,
        wake.clone(),
    )
    .unwrap();

    let pool = WindowPool::new(vec![main_win], &args, &desktop, 1.0, true, wake).unwrap();
    assert_eq!(pool.active, Some(1));
    assert!(!pool.windows[0].app.rt().window_has_focus());
    assert!(pool.windows[1].app.rt().window_has_focus());
    assert!(main_focus.lock().unwrap().is_empty(), "unselected main window must not spuriously gain focus");
    assert_eq!(*popout_focus.lock().unwrap(), vec![true]);
}

#[test]
fn single_window_realtime_headless_script_press_activation_is_not_stuck_activating() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-headless-focus-4131-{}", std::process::id()));
    if dir.exists() {
        std::fs::remove_dir_all(&dir).unwrap();
    }
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("clicks.json");
    let snap = dir.join("out.png");
    std::fs::write(
        &script,
        r#"[
            { "t": 0.02, "type": "tap", "x": 40, "y": 30 },
            { "t": 0.08, "type": "tap", "x": 90, "y": 60 }
        ]"#,
    )
    .unwrap();

    let log = Arc::new(Mutex::new(Log::default()));
    let log_init = Arc::clone(&log);
    let spec = AppSpec::new("Canvas", (160.0, 100.0), || unreachable!(), canvas_view);
    let app = App::new(spec)
        .init(move || State { log: log_init, focus_click: false })
        .on_focus(on_app_focus);

    let args = [
        "--realtime",
        "--script",
        script.to_str().unwrap(),
        "--fps",
        "30",
        "--scale",
        "1",
        "--at",
        "0.14",
        "--snap",
        snap.to_str().unwrap(),
    ];
    app.args(args.map(String::from)).try_run().unwrap();

    let g = log.lock().unwrap();
    assert_eq!(g.app_focus, vec![true]);
    assert_eq!(g.el_focus, vec![true]);
    assert_eq!(
        g.press,
        vec![Some(PressActivation::Unknown), Some(PressActivation::Ordinary)]
    );
    assert_eq!(g.vertices.len(), 2, "neither click should be dropped as Activating: {:?}", g.vertices);

    std::fs::remove_dir_all(&dir).unwrap();
}
