//! `El::exit_delay`: a removed element holds whole at rest, ignores hits while waiting, then
//! leaves on its exit spring. Waiting sleeps until the exit starts; instant/settle commits and
//! unseen removals ignore the delay.
use rune::{Color, Cx, El, ElementInfo, Env, Runtime, Stagger, StaggerFrom, Transition, col, el};

const RISE: f32 = 12.0;
const HZ: f64 = 120.0;

#[derive(Default)]
struct S {
    rows: usize,
    gap: f32,
    start: f32,
    stagger_last: bool,
    own_scale: f32,
    window_scale: f32,
    clicks: u32,
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    if s.window_scale > 0.0 {
        cx.time_scale(s.window_scale);
    }
    let mut stagger = Stagger::new(s.gap).start(s.start);
    if s.stagger_last {
        stagger = stagger.from(StaggerFrom::Last);
    }
    let rows = (0..s.rows).map(|i| {
        let mut row = el()
            .key(format!("row{i}"))
            .size(100.0, 20.0)
            .fill(Color::BLACK)
            .transition(Transition::offset(0.0, RISE).combined(Transition::opacity()))
            .exit_delay(stagger.delay(i, s.rows))
            .on_press(|s: &mut S| s.clicks += 1);
        if s.own_scale > 0.0 {
            row = row.time_scale(s.own_scale);
        }
        row
    });
    col().w_full().h_full().children(rows)
}

fn app(s: S) -> Runtime<S> {
    let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn find_row(rt: &Runtime<S>, i: usize) -> Option<ElementInfo> {
    let key = format!("row{i}");
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key.as_str()))
}

fn click(rt: &mut Runtime<S>, x: f32, y: f32) {
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn waits_whole_ignores_hits_then_leaves_and_prunes_cleanly() {
    let mut rt = app(S { rows: 1, start: 0.2, ..S::default() });
    let initial_rect = find_row(&rt, 0).expect("row0 present").rect;
    click(&mut rt, 50.0, 10.0);
    assert_eq!(rt.state.clicks, 1);

    rt.update(|s, _| s.rows = 0);
    let mut t = 0.0;
    let mut clicked_while_waiting = false;
    let mut moved = false;
    let mut gone = false;
    while t < 1.5 {
        rt.frame(1.0 / HZ);
        t += 1.0 / HZ;
        let Some(e) = find_row(&rt, 0) else {
            gone = true;
            break;
        };
        assert!(e.exiting, "t={t:.3}: removed row reports exiting");
        if t < 0.2 - 1e-6 {
            assert_eq!(e.opacity, 1.0, "t={t:.3}: stays opaque while waiting");
            assert_eq!(e.rect, initial_rect, "t={t:.3}: stays on its old rect while waiting");
            if !clicked_while_waiting && t >= 0.1 {
                click(&mut rt, 50.0, 10.0);
                assert_eq!(rt.state.clicks, 1, "t={t:.3}: exiting row ignores hits while waiting");
                clicked_while_waiting = true;
            }
        } else {
            let offset = 1.0 - (e.rect[1] - e.target[1]) / RISE;
            assert!((offset - e.opacity).abs() < 0.02, "t={t:.3}: offset {offset} vs opacity {}", e.opacity);
            moved |= e.opacity < 0.5;
        }
    }
    assert!(clicked_while_waiting);
    assert!(moved, "exit spring played after delay");
    assert!(gone, "row pruned once exit finished");
    assert!(rt.wake_deadline().is_none(), "no lingering wake after exit prunes");
    assert!(!rt.frame(1.0 / HZ), "idle after exit prunes");
}

#[test]
fn waiting_sleeps_until_exit_starts() {
    let mut rt = app(S { rows: 1, start: 0.5, ..S::default() });
    rt.update(|s, _| s.rows = 0);
    assert!(!rt.frame(1.0 / HZ), "waiting draws nothing new");
    let wake = rt.wake_deadline().expect("a wake for the exit start");
    assert!((wake - 0.5).abs() < 1.5 / HZ, "wakes when exit starts: {wake}");

    rt.frame(wake - 1.0 / HZ);
    assert_eq!(find_row(&rt, 0).unwrap().opacity, 1.0);
    assert!(rt.frame(0.1), "the exit runs");
    assert!(find_row(&rt, 0).unwrap().opacity < 1.0);
}

#[test]
fn staggered_list_leaves_in_order_and_prunes_with_zero_lingering_wakes() {
    let mut rt = app(S { rows: 4, gap: 0.05, ..S::default() });
    rt.update(|s, _| s.rows = 0);

    let mut starts = [None; 4];
    let mut t = 0.0;
    while t < 1.5 {
        rt.frame(1.0 / HZ);
        t += 1.0 / HZ;
        for (i, start) in starts.iter_mut().enumerate() {
            if let Some(e) = find_row(&rt, i) {
                let offset = 1.0 - (e.rect[1] - e.target[1]) / RISE;
                assert!((offset - e.opacity).abs() < 0.02, "row {i} t={t:.3}: offset {offset} vs {}", e.opacity);
                if e.opacity < 1.0 && start.is_none() {
                    *start = Some(t);
                }
            }
        }
    }

    let starts = starts.map(Option::unwrap);
    for (i, w) in starts.windows(2).enumerate() {
        assert!((w[1] - w[0] - 0.05).abs() < 1.5 / HZ, "row {} leaves 50 ms after row {i}: {starts:?}", i + 1);
    }
    for i in 0..4 {
        assert!(find_row(&rt, i).is_none(), "row {i} pruned");
    }
    assert!(rt.wake_deadline().is_none(), "zero lingering wakes");
    assert!(!rt.frame(1.0 / HZ));

    // StaggerFrom::Last leaves bottom to top.
    let mut rev = app(S { rows: 3, gap: 0.05, stagger_last: true, ..S::default() });
    rev.update(|s, _| s.rows = 0);
    let mut rev_starts = [None; 3];
    let mut t = 0.0;
    while t < 1.5 {
        rev.frame(1.0 / HZ);
        t += 1.0 / HZ;
        for (i, start) in rev_starts.iter_mut().enumerate() {
            if let Some(e) = find_row(&rev, i)
                && e.opacity < 1.0
                && start.is_none()
            {
                *start = Some(t);
            }
        }
    }
    let rev_starts = rev_starts.map(Option::unwrap);
    assert!(rev_starts[2] < rev_starts[1] && rev_starts[1] < rev_starts[0], "bottom to top: {rev_starts:?}");
    assert!((rev_starts[1] - rev_starts[2] - 0.05).abs() < 1.5 / HZ);
    assert!((rev_starts[0] - rev_starts[1] - 0.05).abs() < 1.5 / HZ);
    assert!(rev.wake_deadline().is_none());
}

#[test]
fn readding_while_waiting_cancels_exit_and_restores_hits() {
    let mut rt = app(S { rows: 1, start: 0.25, ..S::default() });
    rt.update(|s, _| s.rows = 0);
    rt.frame(0.1);
    let waiting = find_row(&rt, 0).expect("row waiting");
    assert!(waiting.exiting);
    assert_eq!(waiting.opacity, 1.0);
    click(&mut rt, 50.0, 10.0);
    assert_eq!(rt.state.clicks, 0, "not clickable while waiting to exit");

    rt.update(|s, _| s.rows = 1);
    rt.frame(1.0 / HZ);
    let revived = find_row(&rt, 0).expect("row revived");
    assert!(!revived.exiting);
    assert_eq!(revived.opacity, 1.0);
    assert!(rt.wake_deadline().is_none(), "cancelled exit clears wake");
    click(&mut rt, 50.0, 10.0);
    assert_eq!(rt.state.clicks, 1, "clickable again after re-add");

    assert!(!rt.frame(0.3), "nothing animates past original delay");
    let kept = find_row(&rt, 0).expect("row remains present");
    assert!(!kept.exiting);
    assert_eq!(kept.opacity, 1.0);
    assert!(rt.wake_deadline().is_none());
}

#[test]
fn instant_and_settle_ignore_exit_delay() {
    // Tx::instant unmounts at once.
    let mut rt = app(S { rows: 1, start: 0.3, ..S::default() });
    rt.update(|s, tx| {
        s.rows = 0;
        tx.instant();
    });
    rt.frame(1.0 / HZ);
    assert!(find_row(&rt, 0).is_none());
    assert!(rt.wake_deadline().is_none());

    // Runtime::settle_all ends a waiting delayed exit at once.
    let mut rt = app(S { rows: 1, start: 0.3, ..S::default() });
    rt.update(|s, _| s.rows = 0);
    rt.frame(0.1);
    assert!(find_row(&rt, 0).is_some());
    rt.settle_all();
    assert!(!rt.frame(1.0 / HZ));
    assert!(find_row(&rt, 0).is_none());
    assert!(rt.wake_deadline().is_none());
}

#[test]
fn time_scales_stretch_exit_delay() {
    for (own_scale, window_scale) in [(0.5, 0.0), (0.0, 0.5)] {
        let mut rt = app(S { rows: 1, start: 0.2, own_scale, window_scale, ..S::default() });
        rt.update(|s, _| s.rows = 0);
        rt.frame(0.38);
        assert_eq!(find_row(&rt, 0).unwrap().opacity, 1.0, "{own_scale} {window_scale}: still waits at 0.38 s");
        rt.frame(0.1);
        assert!(find_row(&rt, 0).unwrap().opacity < 1.0, "{own_scale} {window_scale}: leaves after 0.4 s");
    }
}

#[test]
fn reduce_motion_keeps_delay_and_only_fades() {
    let mut rt = app(S { rows: 1, start: 0.3, ..S::default() });
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    rt.update(|s, _| s.rows = 0);

    let mut t = 0.0;
    let mut gone = None;
    while t < 1.0 {
        rt.frame(1.0 / HZ);
        t += 1.0 / HZ;
        let Some(e) = find_row(&rt, 0) else {
            gone = Some(t);
            break;
        };
        assert!((e.rect[1] - e.target[1]).abs() < 1e-4, "t={t:.3}: nothing travels under Reduce Motion");
        if t < 0.3 - 1e-6 {
            assert_eq!(e.opacity, 1.0, "t={t:.3}: holds opaque during delay");
        }
    }
    let gone = gone.expect("fades out after delay");
    assert!(gone > 0.3 && gone < 0.6, "short fade completes after delay: {gone}");
}