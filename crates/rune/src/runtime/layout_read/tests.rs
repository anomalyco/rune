use crate::{Env, Runtime, col, el};

#[derive(Default)]
struct S { screen: Vec<[f32; 4]>, local: Vec<[f32; 4]> }

fn view(_: &S, _: &mut crate::Cx<S>) -> crate::El {
    col().w_full().h_full().padding(10.0).child(el().key("card").w(100.0).h(40.0)
        .on_layout(|s: &mut S, r| s.local.push(r))
        .on_screen_layout(|s: &mut S, r| s.screen.push(r)))
}

fn frames(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n { rt.frame(1.0 / 120.0); }
}

#[test]
fn reads_of_one_key_count_once_per_function_and_once_for_the_whole_rect() {
    use super::{LayoutRead, Same, note_read, size};
    let mut reads: Vec<LayoutRead> = Vec::new();
    for _ in 0..3 { note_read(&mut reads, "a", Some(Same::new(size))); }
    assert!(matches!(reads[..], [LayoutRead { same: Some(Same::Static(..)), .. }]), "no allocation, one dependency");
    let top = 3.0;
    note_read(&mut reads, "a", Some(Same::new(move |r: [f32; 4]| r[1] < top)));
    assert!(matches!(reads[1].same, Some(Same::Shared(_))));
    note_read(&mut reads, "b", Some(Same::new(size)));
    note_read(&mut reads, "a", None);
    note_read(&mut reads, "a", Some(Same::new(size)));
    let kept: Vec<_> = reads.iter().map(|r| (r.key.as_str(), r.same.is_some())).collect();
    assert_eq!(kept, [("a", true), ("a", true), ("b", true), ("a", false)], "a whole-rect read keeps the value reads");
}

#[test]
fn a_screen_rect_is_the_laid_out_rect_plus_the_window_origin() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
    assert!(!rt.set_window_origin((400.0, 250.0)), "nothing laid out yet");
    rt.frame(0.0);
    frames(&mut rt, 4);
    assert_eq!(rt.state.local, [[10.0, 10.0, 100.0, 40.0]]);
    assert_eq!(rt.state.screen, [[410.0, 260.0, 100.0, 40.0]], "first layout, origin added");
}

#[test]
fn moving_the_window_reports_screen_rects_without_a_relayout() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
    rt.set_window_origin((400.0, 250.0));
    rt.frame(0.0);
    frames(&mut rt, 4);
    let commits = rt.stats.commits;

    // A move draws a frame that delivers the new rect; on_layout hears nothing.
    assert!(rt.set_window_origin((1700.0, -80.0)), "queued, so the host draws");
    frames(&mut rt, 2);
    assert_eq!(rt.state.screen.last(), Some(&[1710.0, -70.0, 100.0, 40.0]));
    assert_eq!(rt.state.local.len(), 1, "on_layout is window points: unmoved");

    // Below half a point it waits, and the drift adds up until it counts.
    assert!(!rt.set_window_origin((1700.3, -80.0)));
    assert!(rt.set_window_origin((1700.6, -80.0)));
    frames(&mut rt, 2);
    assert_eq!(rt.state.screen.len(), 3, "{:?}", rt.state.screen);
    assert!((rt.state.screen[2][0] - 1710.6).abs() < 1e-3, "{:?}", rt.state.screen);

    // A drag's moves between two frames deliver only the latest.
    rt.set_window_origin((1800.0, 0.0));
    rt.set_window_origin((1900.0, 0.0));
    frames(&mut rt, 2);
    assert_eq!(&rt.state.screen[3..], [[1910.0, 10.0, 100.0, 40.0]]);
    assert!(rt.stats.commits > commits, "handlers changed state");

    // Settled: nothing more runs.
    let (screen, commits) = (rt.state.screen.len(), rt.stats.commits);
    frames(&mut rt, 10);
    assert_eq!((rt.state.screen.len(), rt.stats.commits), (screen, commits));
}

#[test]
fn a_window_move_with_no_screen_handler_asks_for_no_frame() {
    let mut rt = Runtime::new(S::default(), |_: &S, _: &mut crate::Cx<S>| {
        el().key("card").w(100.0).h(40.0).on_layout(|s: &mut S, r| s.local.push(r))
    }, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    frames(&mut rt, 2);
    assert!(!rt.set_window_origin((50.0, 50.0)));
    assert_eq!(rt.state.local.len(), 1);
}
