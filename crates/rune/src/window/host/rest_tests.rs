//! Deterministic lifecycle tests for `App::on_rest` dirty-return propagation across visible idle
//! rest (`RestEffect::GiveBackUnused`) and unseen rest (`RestEffect::GiveBackAll`).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use super::app::{TypedWindowApp, WindowApp, give_back_app};
use crate::runtime::Waker;
use crate::window::state::rest::{
    PRESSED_AFTER, REST_AFTER, Rest, RestEffect, RestEvent, step,
};
use crate::{App, AppSpec, Cx, El, PanicPhase, Tx, WindowSpec, col, el, text};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

/// Mirrors `Host::rest_step`'s runtime/app dispatch for `GiveBackUnused` and `GiveBackAll`
/// without GPU or OS window handles, returning the number of redraws requested.
fn dispatch_give_back(
    rest: &mut Rest,
    event: RestEvent,
    app: &mut dyn WindowApp,
    launcher: bool,
) -> usize {
    let mut redraws = 0;
    for effect in step(rest, event) {
        match effect {
            RestEffect::TrimUnused => {}
            RestEffect::GiveBackUnused => {
                if give_back_app(app, false, launcher) {
                    redraws += 1;
                }
            }
            RestEffect::GiveBackAll => {
                if give_back_app(app, true, launcher) {
                    redraws += 1;
                }
            }
        }
    }
    redraws
}

#[derive(Default)]
struct RestState {
    label: &'static str,
    builds: Arc<AtomicUsize>,
    rests: usize,
    dirty_on_rest: bool,
    scroll_on_rest: bool,
    panic_on_rest: bool,
    panic_phases: Vec<PanicPhase>,
    read_layout_size: bool,
}

fn rest_view(s: &RestState, cx: &mut Cx<RestState>) -> El {
    s.builds.fetch_add(1, Ordering::Relaxed);
    let label = if s.read_layout_size && cx.layout_size("measured").is_some() {
        format!("{} (measured)", s.label)
    } else {
        s.label.to_owned()
    };
    col()
        .size(400.0, 300.0)
        .child(el().key("measured").size(80.0, 20.0))
        .child(text(label))
}

fn rest_spec() -> AppSpec<RestState> {
    AppSpec::new("Rest", (400.0, 300.0), RestState::default, rest_view)
}

fn on_rest_hook(s: &mut RestState, tx: &mut Tx) -> bool {
    if s.panic_on_rest {
        panic!("on_rest boom");
    }
    s.rests += 1;
    if s.scroll_on_rest {
        tx.scroll_to_y("list", 10.0);
    }
    if s.dirty_on_rest {
        s.label = "rested";
        true
    } else {
        false
    }
}

fn on_rest_dirty_only(s: &mut RestState, _: &mut Tx) -> bool {
    s.rests += 1;
    s.label = "replaced";
    true
}

fn render_frame<S: 'static>(app: &mut TypedWindowApp<S>, dt: f64) -> bool {
    let mut animating = false;
    app.with_driver(&mut |core, driver| {
        animating = core.frame(driver, dt);
    });
    animating
}

fn render_until_settled<S: 'static>(app: &mut TypedWindowApp<S>) {
    for _ in 0..4 {
        let animating = render_frame(app, 0.0);
        if !animating && !app.rt().stale() {
            return;
        }
    }
}

#[test]
fn absent_on_rest_persists_layout_seed_and_requests_no_redraw() {
    let layout_saves = Arc::new(AtomicUsize::new(0));
    let saves_ref = Arc::clone(&layout_saves);
    let app = App::new(rest_spec()).layout_seed(None, move |_| {
        saves_ref.fetch_add(1, Ordering::Relaxed);
    });
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    win.rt.with_state_mut(|s| s.read_layout_size = true);
    render_until_settled(&mut win);
    assert!(!win.rt().stale());
    assert!(!win.rt().needs_commit());

    assert!(!give_back_app(&mut win, false, false));
    assert_eq!(layout_saves.load(Ordering::Relaxed), 1);
    assert!(!win.rt().stale());
    assert!(!win.rt().needs_commit());
}

#[test]
fn visible_idle_rest_requests_redraw_only_when_on_rest_returns_dirty() {
    let layout_saves = Arc::new(AtomicUsize::new(0));
    let saves_ref = Arc::clone(&layout_saves);
    let app = App::new(rest_spec())
        .layout_seed(None, move |_| {
            saves_ref.fetch_add(1, Ordering::Relaxed);
        })
        .on_rest(on_rest_hook);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    win.rt.with_state_mut(|s| {
        s.label = "initial";
        s.read_layout_size = true;
    });
    render_until_settled(&mut win);
    let builds_before = win.rt.with_state_ref(|s| s.builds.load(Ordering::Relaxed));

    // 1. Clean false return at REST_AFTER requests no redraw and leaves the frame clean.
    let t0 = crate::time::now();
    let mut rest = Rest::default();
    assert_eq!(
        dispatch_give_back(&mut rest, RestEvent::Drew { now: t0, low: false }, &mut win, false),
        0
    );
    let t1 = t0 + REST_AFTER;
    assert_eq!(
        dispatch_give_back(&mut rest, RestEvent::Woke { now: t1 }, &mut win, false),
        0,
        "returning false from on_rest must not request a redraw"
    );
    assert_eq!(rest, Rest::Idle);
    assert!(!win.rt().stale());
    assert!(!win.rt().needs_commit());
    assert_eq!(win.rt.with_state_ref(|s| s.rests), 1);
    assert_eq!(layout_saves.load(Ordering::Relaxed), 1);

    // 2. Dirty true return at REST_AFTER requests a redraw and marks the runtime stale.
    let t2 = t1 + Duration::from_secs(1);
    assert_eq!(
        dispatch_give_back(&mut rest, RestEvent::Drew { now: t2, low: false }, &mut win, false),
        0
    );
    win.rt.with_state_mut(|s| s.dirty_on_rest = true);
    let t3 = t2 + REST_AFTER;
    assert_eq!(
        dispatch_give_back(&mut rest, RestEvent::Woke { now: t3 }, &mut win, false),
        1,
        "returning true from on_rest on visible idle rest must request a redraw"
    );
    assert_eq!(rest, Rest::Idle);
    assert!(win.rt().needs_commit());
    assert!(win.rt().stale());
    assert_eq!(win.rt.with_state_ref(|s| (s.rests, s.label)), (2, "rested"));

    // Follow-up frame rebuilds the view and clears stale.
    render_until_settled(&mut win);
    assert!(!win.rt().stale());
    assert!(
        win.rt.with_state_ref(|s| s.builds.load(Ordering::Relaxed)) > builds_before,
        "requested frame must rebuild the view after dirty on_rest"
    );

    // 3. Low-memory PRESSED_AFTER (1 s) idle rest also requests a redraw when dirty.
    let t4 = t3 + Duration::from_secs(1);
    assert_eq!(
        dispatch_give_back(&mut rest, RestEvent::Drew { now: t4, low: true }, &mut win, false),
        0
    );
    assert_eq!(
        dispatch_give_back(
            &mut rest,
            RestEvent::Woke { now: t4 + PRESSED_AFTER },
            &mut win,
            false,
        ),
        1,
        "returning true from on_rest at low-memory PRESSED_AFTER must request a redraw"
    );
    assert!(win.rt().stale());
    assert_eq!(win.rt.with_state_ref(|s| s.rests), 3);
}

#[test]
fn visible_idle_rest_requests_redraw_for_tx_frame_work_even_when_returning_false() {
    let app = App::new(rest_spec()).on_rest(on_rest_hook);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    render_until_settled(&mut win);
    win.rt.with_state_mut(|s| {
        s.dirty_on_rest = false;
        s.scroll_on_rest = true;
    });

    assert!(
        give_back_app(&mut win, false, false),
        "Tx frame work queued inside on_rest must request a redraw even on false return"
    );
    assert!(win.rt().needs_commit());
    assert!(win.rt().stale());
    assert_eq!(win.rt.with_state_ref(|s| s.rests), 1);
}

#[test]
fn unseen_rest_still_runs_on_rest_and_marks_stale_without_requesting_redraw() {
    for launcher in [false, true] {
        let layout_saves = Arc::new(AtomicUsize::new(0));
        let saves_ref = Arc::clone(&layout_saves);
        let app = App::new(rest_spec())
            .layout_seed(None, move |_| {
                saves_ref.fetch_add(1, Ordering::Relaxed);
            })
            .on_rest(on_rest_hook);
        let mut win = TypedWindowApp::from_app(app, noop_waker());
        win.rt.with_state_mut(|s| {
            s.read_layout_size = true;
            s.dirty_on_rest = true;
        });
        render_until_settled(&mut win);

        let t0 = crate::time::now();
        let mut rest = Rest::default();
        assert_eq!(
            dispatch_give_back(&mut rest, RestEvent::Drew { now: t0, low: false }, &mut win, launcher),
            0
        );
        assert_eq!(
            dispatch_give_back(&mut rest, RestEvent::Unseen, &mut win, launcher),
            0,
            "unseen GiveBackAll must not request an immediate redraw (launcher={launcher})"
        );
        assert_eq!(rest, Rest::Rested);
        assert_eq!(
            win.rt.with_state_ref(|s| (s.rests, s.label)),
            (1, "rested"),
            "on_rest must still execute on unseen GiveBackAll (no !all short-circuit)"
        );
        assert_eq!(layout_saves.load(Ordering::Relaxed), 1);
        assert!(
            win.rt().stale(),
            "dirty state stays marked stale so reveal redraws (launcher={launcher})"
        );
    }
}

#[test]
fn on_rest_panic_recovery_requests_redraw_when_visible_and_defers_when_unseen() {
    let mut visible = TypedWindowApp::from_app(
        App::new(rest_spec())
            .on_rest(on_rest_hook)
            .on_panic(|s, report, _| s.panic_phases.push(report.phase())),
        noop_waker(),
    );
    render_until_settled(&mut visible);
    visible.rt.with_state_mut(|s| s.panic_on_rest = true);
    assert!(
        give_back_app(&mut visible, false, false),
        "caught panic during visible idle on_rest must request a fallback redraw"
    );
    assert!(visible.rt().stale());
    visible.rt.with_state_ref(|s| {
        assert_eq!(s.panic_phases, vec![PanicPhase::Update]);
    });

    let mut unseen = TypedWindowApp::from_app(
        App::new(rest_spec())
            .on_rest(on_rest_hook)
            .on_panic(|s, report, _| s.panic_phases.push(report.phase())),
        noop_waker(),
    );
    render_until_settled(&mut unseen);
    unseen.rt.with_state_mut(|s| s.panic_on_rest = true);
    assert!(
        !give_back_app(&mut unseen, true, false),
        "caught panic during unseen on_rest must not request a redraw while hidden"
    );
    assert!(unseen.rt().stale());
    unseen.rt.with_state_ref(|s| {
        assert_eq!(s.panic_phases, vec![PanicPhase::Update]);
    });
}

#[test]
fn window_spec_on_rest_propagates_dirty_return() {
    let spec = WindowSpec::new("secondary", rest_spec())
        .on_rest(on_rest_hook)
        .on_rest(on_rest_dirty_only);
    let mut win = TypedWindowApp::from_app(spec.app, noop_waker());
    render_until_settled(&mut win);
    assert!(!win.rt().stale());

    assert!(give_back_app(&mut win, false, false));
    assert!(win.rt().stale());
    assert_eq!(win.rt.with_state_ref(|s| (s.rests, s.label)), (1, "replaced"));
}

#[test]
fn visible_give_back_runs_on_rest_before_rt_rest_so_dropped_pixels_free_same_turn() {
    use crate::Pixels;
    use std::cell::RefCell;

    struct TileState {
        cached: RefCell<Option<Pixels>>,
    }
    fn init_tile_state() -> TileState {
        TileState {
            cached: RefCell::new(Some(Pixels::from_rgba(256, 256, [12, 34, 56, 255].repeat(256 * 256)))),
        }
    }
    let spec = AppSpec::new(
        "PreRestDrop",
        (320.0, 240.0),
        init_tile_state,
        |_, _| el().size(320.0, 240.0),
    );
    let app = App::new(spec).on_rest(|s: &mut TileState, _| {
        s.cached.borrow_mut().take();
        false
    });
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    render_until_settled(&mut win);
    let px = win.rt.with_state_ref(|s| s.cached.borrow().clone().unwrap());
    // Place tile into atlas, end frame (so it is Settled { on_screen: true }), then drop our local clone.
    let placed = win.rt_mut().images.place(&px, [256.0, 256.0]).unwrap();
    win.rt_mut().images.end_frame();
    drop(px);
    assert_eq!(win.rt().images.pages.len(), 1);
    assert_eq!(placed.page, 0);

    // Visible give_back_app invokes on_rest BEFORE rt.rest(): dropping the last Pixels handle inside
    // on_rest makes strong_count == 0 during the same rest turn, freeing page 0 immediately.
    assert!(!give_back_app(&mut win, false, false));
    assert!(
        win.rt().images.pages.is_empty(),
        "Pixels dropped inside on_rest must free its atlas page on the same give_back_app turn",
    );
}

#[test]
fn rest_cross_page_compaction_remaps_instance_page_index_and_uv() {
    use crate::Pixels;
    use crate::render::KIND_IMAGE;

    let p0_keep = Pixels::from_rgba(512, 512, [10, 20, 30, 255].repeat(512 * 512));
    let p0_drop: Vec<Pixels> = (0..3).map(|i| Pixels::from_rgba(512, 512, [i as u8, 1, 2, 255].repeat(512 * 512))).collect();
    let p1_drop: Vec<Pixels> = (0..4).map(|i| Pixels::from_rgba(512, 512, [i as u8, 3, 4, 255].repeat(512 * 512))).collect();
    let p2_keep = Pixels::from_rgba(512, 512, [220, 110, 40, 255].repeat(512 * 512));

    let spec = AppSpec::new("CrossPageRemap", (600.0, 600.0), || (), |_, _| el().size(600.0, 600.0));
    let mut win = TypedWindowApp::from_app(App::new(spec), noop_waker());
    render_until_settled(&mut win);
    let rt = win.rt_mut();
    assert_eq!(rt.images.place(&p0_keep, [512.0; 2]).unwrap().page, 0);
    for p in &p0_drop { rt.images.place(p, [512.0; 2]).unwrap(); }
    for p in &p1_drop { rt.images.place(p, [512.0; 2]).unwrap(); }
    let p2_orig = rt.images.place(&p2_keep, [512.0; 2]).unwrap();
    assert_eq!(p2_orig.page, 2);
    rt.images.end_frame();

    let p0_now = rt.images.place(&p0_keep, [512.0; 2]).unwrap();
    let p2_now = rt.images.place(&p2_keep, [512.0; 2]).unwrap();
    assert_eq!((p0_now.page, p2_now.page), (0, 2));
    rt.images.end_frame();
    // Synthesize visible KIND_IMAGE instances sampling p0_keep and p2_keep on page 2.
    let make_img_inst = |page: usize, rect: [u32; 4], x: f32| crate::render::Instance {
        rect: [x, 0.0, 64.0, 64.0],
        radii: [0.0; 4],
        fill: [1.0; 4],
        border: [0.0; 4],
        params: [page as f32, KIND_IMAGE, 0.0, 1.0],
        uv: [rect[0] as f32, rect[1] as f32, rect[2] as f32, rect[3] as f32],
        clip: [0.0, 0.0, 600.0, 600.0],
        fade: [0; 4],
    };
    rt.instances.push(make_img_inst(0, p0_now.rect, 0.0));
    rt.instances.push(make_img_inst(2, p2_now.rect, 80.0));
    let p2_idx = rt.instances.len() - 1;

    rt.rest();
    assert_eq!(rt.images.pages.len(), 1, "page 2 must compact onto page 0 and truncate");
    let moved_inst = rt.instances[p2_idx];
    let expected = rt.images.place(&p2_keep, [512.0; 2]).unwrap();
    assert_eq!(expected.page, 0);
    assert_eq!(moved_inst.params[0], 0.0, "KIND_IMAGE page index must remap 2 -> 0");
    assert_eq!(moved_inst.uv[0], expected.rect[0] as f32, "remapped u0 must match relocated slot");
    assert_eq!(moved_inst.uv[1], expected.rect[1] as f32, "remapped v0 must match relocated slot");
    let rgba = rt.images.read_page_rgba(0);
    let stride = rt.images.pages[0].width as usize * 4;
    let off = expected.rect[1] as usize * stride + expected.rect[0] as usize * 4;
    assert_eq!(&rgba[off..off + 4], &[220, 110, 40, 255]);
}
