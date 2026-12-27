//! Focused headless tests for `ScrollGlide::curve` / `Tx::scroll_key_glide` (#12791),
//! `KeyScroll` (#12789), and `ScrollPos::{velocity, phase}` / `El::on_scroll_end*` (#12788).

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use rune::{
    App, AppSpec, Curve, Cx, Easing, El, Env, Key, KeyEvent, KeyScroll, Mods, Runtime, ScrollAlign,
    ScrollGlide, ScrollPhase, ScrollPos, ScrollSpec, Spring, StateAccess, TouchPhase, Tx, col, el,
};

use crate::app::shared_runtime::SharedWindowDefaults;

fn offset_y<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll viewport")
        .id;
    rt.scroll.scrolls[&id].offset
}

fn is_gliding<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("missing scroll viewport")
        .id;
    rt.scroll.scrolls[&id].glide().is_some()
}

fn virtual_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("vp")
        .w(300.0)
        .h(200.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            col().key("list").w_full().virtual_rows(
                40,
                40.0,
                |_: &(), i| Cow::Owned(format!("r{i}")),
                |_: &(), _| el().w_full().h(40.0),
            ),
        )
}

#[test]
fn scroll_key_glide_virtual_row_end_align_follows_ease_out_tween() {
    let mut rt = Runtime::new((), virtual_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Row r12 spans [480, 520). End(16.0) in a 200 pt viewport lands at 520 + 16 - 200 = 336.
    let target = 336.0_f64;
    let glide = ScrollGlide::new()
        .curve(Curve::tween(0.3, Easing::EASE_OUT))
        .pre_jump(false);
    rt.update(|_, tx| tx.scroll_key_glide("r12", ScrollAlign::End(16.0), glide));
    rt.frame(0.0);
    assert!(offset_y(&rt, "vp").abs() < 0.5, "starts at 0 on frame(0.0): {}", offset_y(&rt, "vp"));
    assert!(is_gliding(&rt, "vp"));

    rt.frame(0.15);
    let expected_mid = target * f64::from(Easing::EASE_OUT.eval(0.5));
    let mid = offset_y(&rt, "vp");
    assert!(
        (mid - expected_mid).abs() < 1.0,
        "at 150 ms expected ~{expected_mid}, got {mid}"
    );
    assert!(is_gliding(&rt, "vp"));

    rt.frame(0.15);
    let landed = offset_y(&rt, "vp");
    assert!(
        (landed - target).abs() < 1.0,
        "at 300 ms expected ~{target}, got {landed}"
    );
    assert!(!is_gliding(&rt, "vp"));

    // Start(12.0) and Center with Curve::Instant jump immediately.
    rt.update(|_, tx| {
        tx.scroll_key_glide(
            "r10",
            ScrollAlign::Start(12.0),
            ScrollGlide::new().curve(Curve::Instant),
        );
    });
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - (400.0 - 12.0)).abs() < 1.0);
    assert!(!is_gliding(&rt, "vp"));

    // Reduced motion jumps instead of running the tween.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_key_glide(
            "r20",
            ScrollAlign::Center,
            ScrollGlide::new().curve(Curve::tween(0.3, Easing::EASE_OUT)),
        );
    });
    rt.frame(0.0);
    // Row r20 spans [800, 840); centered in 200 pt viewport => 800 - (200 - 40)/2 = 720.
    assert!((offset_y(&rt, "vp") - 720.0).abs() < 1.0);
    assert!(!is_gliding(&rt, "vp"));
}

#[test]
fn scroll_to_glide_tween_retargets_from_current_offset() {
    let view = |_: &(), _: &mut Cx<()>| {
        col()
            .key("vp")
            .w(300.0)
            .h(200.0)
            .scroll(ScrollSpec::default())
            .child(el().w_full().h(2000.0))
    };
    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.scroll_to_glide("vp", 0.0, 400.0, ScrollGlide::new().curve(Curve::linear(0.2)));
    });
    rt.frame(0.0);
    rt.frame(0.1);
    let mid = offset_y(&rt, "vp");
    assert!((mid - 200.0).abs() < 1.0, "expected ~200, got {mid}");

    // Mid-tween retarget starts a fresh 200 ms linear tween from `mid` (~200) to 600.
    rt.update(|_, tx| {
        tx.scroll_to_glide("vp", 0.0, 600.0, ScrollGlide::new().curve(Curve::linear(0.2)));
    });
    rt.frame(0.0);
    rt.frame(0.1);
    let mid2 = offset_y(&rt, "vp");
    assert!((mid2 - 400.0).abs() < 1.0, "expected ~400, got {mid2}");
    rt.frame(0.1);
    assert!((offset_y(&rt, "vp") - 600.0).abs() < 0.5);
    assert!(!is_gliding(&rt, "vp"));
}

#[test]
fn key_scroll_defaults_and_gliding_held_arrow_and_overrides() {
    fn view(override_spec: &Option<KeyScroll>, _: &mut Cx<Option<KeyScroll>>) -> El {
        let mut vp = col()
            .key("vp")
            .w(300.0)
            .h(200.0)
            .focusable(true)
            .scroll(ScrollSpec::default())
            .child(el().w_full().h(2000.0));
        if let Some(spec) = *override_spec {
            vp = vp.key_scroll(spec);
        }
        vp
    }

    // Default behavior: 40 pt line, 90% (180 pt) page, instant jump.
    let mut def = Runtime::new(None, view, (300.0, 200.0), Env::new(true, 1.0));
    def.frame(0.0);
    def.update(|_, tx| tx.focus("vp", false));
    def.frame(0.0);
    def.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    def.frame(0.0);
    assert!((offset_y(&def, "vp") - 40.0).abs() < 1e-3);
    assert!(!is_gliding(&def, "vp"));
    def.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
    def.frame(0.0);
    assert!((offset_y(&def, "vp") - 220.0).abs() < 1e-3);

    // App::key_scroll with custom line, page overlap, and glide curve (inherited by shared windows).
    let cfg = KeyScroll::new()
        .line(24.0)
        .page_overlap(30.0)
        .glide(Some(Curve::linear(0.2)));
    let app = App::new(AppSpec::new("ks", (300.0, 200.0), || None, view)).key_scroll(cfg);
    assert_eq!(SharedWindowDefaults::from_app(&app).key_scroll, cfg);
    let mut rt = app.headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    assert_eq!(rt.key_scroll(), cfg);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("vp", false));
    rt.frame(0.0);

    // Single Down glides over multiple frames to 24 pt.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.05);
    let y1 = offset_y(&rt, "vp");
    assert!(y1 > 0.0 && y1 < 24.0, "expected mid-glide in (0, 24), got {y1}");
    assert!(is_gliding(&rt, "vp"));

    // Held Down (repeat mid-glide) accumulates onto the in-flight target (24 + 24 = 48).
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.1);
    let y2 = offset_y(&rt, "vp");
    assert!(y2 > y1 && y2 < 48.0, "expected continuous motion in ({y1}, 48), got {y2}");
    rt.frame(0.1);
    assert!((offset_y(&rt, "vp") - 48.0).abs() < 0.5);
    assert!(!is_gliding(&rt, "vp"));

    // Tx::scroll_page follows page_overlap (200 - 30 = 170) and glide; App::headless_runtime
    // enables motion_needs_cause, so an out-of-input update opts in with tx.animated().
    rt.update(|_, tx| {
        tx.animated();
        tx.scroll_page("vp", 1);
    });
    rt.frame(0.1);
    assert!(is_gliding(&rt, "vp"));
    rt.frame(0.1);
    assert!((offset_y(&rt, "vp") - 218.0).abs() < 0.5);

    // Reduced motion jumps even when a glide curve is configured.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 242.0).abs() < 0.5);
    assert!(!is_gliding(&rt, "vp"));

    // Per-viewport El::key_scroll overrides Tx::set_key_scroll.
    rt.set_system_reduced_motion(false);
    rt.update(|s, tx| {
        tx.set_key_scroll(KeyScroll::new().line(10.0).page_fraction(0.5));
        *s = Some(KeyScroll::new().line(60.0).page_fraction(0.5));
    });
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 302.0).abs() < 0.5);
    rt.update(|_, tx| tx.scroll_page("vp", 1));
    rt.frame(0.0);
    assert!((offset_y(&rt, "vp") - 402.0).abs() < 0.5);

    // Spring-based glide keeps moving smoothly on repeat as well.
    let spring_cfg = KeyScroll::new().line(30.0).glide(Some(Curve::Spring(Spring::new(0.18, 0.0))));
    rt.update(|s, _| *s = Some(spring_cfg));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.016);
    assert!(is_gliding(&rt, "vp"));
}

#[test]
fn scroll_pos_velocity_phase_and_on_scroll_end_on_fling() {
    #[derive(Default)]
    struct S {
        log: Rc<RefCell<Vec<ScrollPos>>>,
        ends: Rc<RefCell<Vec<ScrollPos>>>,
        state_ends: Vec<ScrollPos>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let log = s.log.clone();
        let ends = s.ends.clone();
        col()
            .key("list")
            .w(300.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| log.borrow_mut().push(pos))
            .on_scroll_end(move |pos| ends.borrow_mut().push(pos))
            .on_scroll_end_state(|st: &mut S, pos: ScrollPos, tx: &mut Tx| {
                st.state_ends.push(pos);
                tx.live_only();
            })
            .child(el().w_full().h(4000.0))
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.state.ends.borrow().is_empty(), "no on_scroll_end on initial layout");
    assert!(rt.state.state_ends.is_empty());
    rt.state.log.borrow_mut().clear();

    // Fling downward (negative pointer velocity => positive offset velocity).
    rt.update(|_, tx| tx.fling("list", [0.0, -900.0]));
    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    // Extra idle frames must not re-fire on_scroll_end.
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }

    let seen = rt.state.log.borrow().clone();
    assert!(seen.len() > 3, "fling should report multiple frames: {}", seen.len());
    let first = seen[0];
    assert_eq!(first.phase, ScrollPhase::Coasting);
    assert!(first.velocity[1] > 0.0, "expected positive offset velocity, got {:?}", first.velocity);
    assert!(
        first.target.is_some_and(|t| t[1] > first.offset[1]),
        "expected projected coast target ahead of offset: {first:?}"
    );

    let last = *seen.last().expect("non-empty log");
    assert_eq!(last.phase, ScrollPhase::Rest);
    assert_eq!(last.velocity, [0.0, 0.0]);
    assert_eq!(last.target, None);

    let ends = rt.state.ends.borrow().clone();
    assert_eq!(ends.len(), 1, "on_scroll_end must fire once at rest: {ends:?}");
    assert_eq!(ends[0].phase, ScrollPhase::Rest);
    assert_eq!(ends[0].velocity, [0.0, 0.0]);
    assert!((ends[0].offset[1] - last.offset[1]).abs() < 1e-3);
    assert_eq!(rt.state.state_ends.len(), 1);
}

#[test]
fn scroll_pos_reports_tracking_returning_and_erased_scroll_end() {
    #[derive(Default)]
    struct S {
        phases: Rc<RefCell<Vec<ScrollPhase>>>,
        ends: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let phases = s.phases.clone();
        col()
            .key("list")
            .w(300.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| phases.borrow_mut().push(pos.phase))
            .on_scroll_end_handler(|state: StateAccess<'_>, pos: ScrollPos, tx: &mut Tx| {
                assert_eq!(pos.phase, ScrollPhase::Rest);
                if let Some(st) = state.cast::<S>() {
                    st.ends += 1;
                }
                tx.live_only();
            })
            .child(el().w_full().h(1600.0))
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.state.phases.borrow_mut().clear();

    // Pull past top edge -> Tracking, release -> Returning -> Rest, on_scroll_end fires once.
    rt.touch(1, TouchPhase::Started, 120.0, 100.0, 0.0);
    for i in 1..=3 {
        rt.touch(1, TouchPhase::Moved, 120.0, 100.0 + 30.0 * i as f32, f64::from(i) * 0.016);
        rt.frame(0.016);
    }
    assert!(rt.state.phases.borrow().contains(&ScrollPhase::Tracking));
    assert_eq!(rt.state.ends, 0);

    rt.touch(1, TouchPhase::Ended, 120.0, 190.0, 0.064);
    for _ in 0..120 {
        if !rt.frame(0.016) {
            break;
        }
    }
    let phases = rt.state.phases.borrow().clone();
    assert!(phases.contains(&ScrollPhase::Returning), "expected Returning in {phases:?}");
    assert_eq!(phases.last(), Some(&ScrollPhase::Rest));
    assert_eq!(rt.state.ends, 1);
}
