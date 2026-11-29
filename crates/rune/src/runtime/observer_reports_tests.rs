//! `El::on_layout`, `El::on_drawn_layout` and `El::on_visible` as an element comes, changes,
//! leaves at once, comes back and fades out.
use crate::{Env, Runtime, Transition, col, el};

#[derive(Default)]
struct S {
    top: f32,
    show: bool,
    fade: bool,
    log: Vec<String>,
}

fn view(s: &S, _: &mut crate::Cx<S>) -> crate::El {
    let mut root = col().w_full().h_full().child(el().key("top").w_full().h(s.top));
    if s.show {
        let mut card = el().key("card").w(100.0).h(40.0)
            .on_layout(|s: &mut S, r| s.log.push(format!("layout {r:?}")))
            .on_drawn_layout(|s: &mut S, r| s.log.push(format!("drawn {r:?}")))
            .on_visible(|s: &mut S, on, _| s.log.push(format!("visible {on}")));
        if s.fade { card = card.transition(Transition::opacity()); }
        root = root.child(card);
    }
    root
}

fn settle(rt: &mut Runtime<S>) -> String {
    for _ in 0..30 { rt.frame(0.1); }
    std::mem::take(&mut rt.state.log).join("; ")
}

#[test]
fn reports_follow_an_element_in_through_changes_and_out() {
    let mut rt = Runtime::new(S { show: true, ..S::default() }, view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let mut steps = vec![settle(&mut rt)];
    rt.update(|s, _| s.top = 100.0);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.top = 300.0);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = false);
    steps.push(settle(&mut rt));
    rt.update(|s, _| { s.show = true; s.top = 0.0; });
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.fade = true);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = false);
    steps.push(settle(&mut rt));
    rt.update(|s, _| s.show = true);
    steps.push(settle(&mut rt));
    assert_eq!(steps, [
        "layout [0.0, 0.0, 100.0, 40.0]; drawn [0.0, 0.0, 100.0, 40.0]; visible true",
        "layout [0.0, 100.0, 100.0, 40.0]; drawn [0.0, 100.0, 100.0, 40.0]",
        "layout [0.0, 300.0, 100.0, 40.0]; visible false; drawn [0.0, 300.0, 100.0, 40.0]",
        // Removed at once: nothing more, and nothing kept.
        "",
        // Back where it started: heard again as new.
        "layout [0.0, 0.0, 100.0, 40.0]; visible true; drawn [0.0, 0.0, 100.0, 40.0]",
        // A transition changes no rect.
        "",
        // Fading out: an exiting element hears nothing.
        "",
        "layout [0.0, 0.0, 100.0, 40.0]; visible true; drawn [0.0, 0.0, 100.0, 40.0]",
    ]);
}
