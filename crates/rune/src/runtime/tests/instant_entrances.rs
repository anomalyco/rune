//! `El::instant_entrances`: what a subtree gains mounts whole in an animated commit, and still
//! leaves on its transition.
use super::*;
use crate::Color;
use rune_motion::Transition;

#[derive(Default)]
struct App {
    open: bool,
    instant: bool,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let mut root = col().key("root").size(300.0, 200.0);
    if s.instant {
        root = root.instant_entrances();
    }
    if s.open {
        root = root.child(
            col().key("panel").absolute(20.0, 20.0).size(200.0, 100.0).fill(Color::WHITE)
                .transition(Transition::scale(0.9).combined(Transition::opacity()))
                .child(el().key("row").size(100.0, 20.0).fill(Color::WHITE)),
        );
    }
    root
}

fn opacity_of(rt: &Runtime<App>, key: &str) -> Option<f32> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.opacity)
}

fn opened(instant: bool) -> Runtime<App> {
    let mut rt = Runtime::new(App { instant, ..Default::default() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.animated();
        s.open = true;
    });
    rt.frame(1.0 / 120.0);
    rt
}

#[test]
fn gained_elements_mount_whole_and_still_leave_on_their_transition() {
    // Without it, the same commit fades and scales the panel in.
    let rt = opened(false);
    assert!(opacity_of(&rt, "panel").unwrap() < 0.5, "control: the panel's entrance plays");

    let mut rt = opened(true);
    assert_eq!(opacity_of(&rt, "panel"), Some(1.0), "the panel mounts whole");
    assert_eq!(opacity_of(&rt, "row"), Some(1.0), "and so does what it holds");
    let scale = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("panel")).map(|e| e.scale).unwrap();
    assert!((scale - 1.0).abs() < 1e-4, "no scale entrance either: {scale}");

    rt.update(|s, tx| {
        tx.animated();
        s.open = false;
    });
    rt.frame(1.0 / 120.0);
    let leaving = opacity_of(&rt, "panel").expect("still on screen while it leaves");
    assert!(leaving < 1.0, "its exit still fades: {leaving}");
}
