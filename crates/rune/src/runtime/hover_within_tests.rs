use super::*;
use crate::{col, el};
use crate::el::Cursor;

#[derive(Default)]
struct S { log: Vec<String>, late: bool, presses: usize }

fn log(name: &'static str) -> impl Fn(&mut S, bool, &mut Tx) + 'static {
    move |s: &mut S, on, _| s.log.push(format!("{name}{}", if on { "+" } else { "-" }))
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let inner = el().key("inner").absolute(10.0, 10.0).size(40.0, 40.0).fill(Color::WHITE)
        .cursor(Cursor::Pointer).on_press(|s: &mut S| s.presses += 1).on_hover_change(log("inner"));
    let mut root = col().w_full().h_full()
        .child(el().key("outer").absolute(10.0, 10.0).size(100.0, 100.0).on_hover_change(log("outer")).child(inner))
        .child(el().key("sib").absolute(150.0, 10.0).size(60.0, 60.0).fill(Color::WHITE).on_press(|s: &mut S| s.presses += 1).on_hover_change(log("sib")));
    if s.late {
        root = root.child(el().key("late").absolute(10.0, 150.0).size(40.0, 40.0).on_hover_change(log("late")));
    }
    root
}

fn step(rt: &mut Runtime<S>, t: &mut f64) -> Vec<String> {
    *t += 1.0 / 60.0;
    rt.frame(*t);
    std::mem::take(&mut rt.state.log)
}

#[test]
fn hover_within_enters_and_leaves_once_and_holds_still_while_the_pointer_rests() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 2.0));
    let mut t = 0.0;
    rt.frame(t);
    rt.pointer_move(5.0, 5.0);
    assert!(step(&mut rt, &mut t).is_empty());

    rt.pointer_move(80.0, 80.0);
    assert_eq!(step(&mut rt, &mut t), ["outer+"]);
    assert_eq!(rt.core().pointer.hover_within.len(), 1);
    assert_eq!(rt.cursor(), Cursor::Default);

    rt.pointer_move(30.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["inner+"]);
    let within = rt.core().pointer.hover_within.clone();
    assert_eq!(within.len(), 2);
    let hovered = rt.core().pointer.hovered.clone();
    assert!(hovered.as_deref().is_some_and(|p| p.ends_with("inner")), "{hovered:?}");
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Resting, or moving inside the same elements, changes nothing.
    for _ in 0..3 { assert!(step(&mut rt, &mut t).is_empty()); }
    rt.pointer_move(31.0, 31.0);
    assert!(step(&mut rt, &mut t).is_empty());
    assert_eq!(rt.core().pointer.hover_within, within);
    assert_eq!(rt.core().pointer.hovered, hovered);

    // Crossing to the sibling leaves both, in the order they were entered, then enters it.
    rt.pointer_move(170.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["outer-", "inner-", "sib+"]);
    assert_eq!(rt.cursor(), Cursor::Default);

    // A press holds the pointer inside what it pressed until it lets go.
    rt.pointer_down(170.0, 30.0);
    assert!(step(&mut rt, &mut t).is_empty());
    rt.pointer_move(280.0, 200.0);
    assert!(step(&mut rt, &mut t).is_empty(), "the held press stays inside sib");
    rt.pointer_up(280.0, 200.0);
    assert_eq!(step(&mut rt, &mut t), ["sib-"]);
    assert!(rt.core().pointer.hover_within.is_empty());
    assert!(rt.core().pointer.hovered.is_none());
}

#[test]
fn elements_mounting_and_unmounting_under_a_still_pointer_hear_it() {
    let mut rt = Runtime::new(S::default(), view, (300.0, 240.0), Env::new(true, 2.0));
    let mut t = 0.0;
    rt.frame(t);
    rt.pointer_move(20.0, 160.0);
    assert!(step(&mut rt, &mut t).is_empty());
    rt.update(|s, _| s.late = true);
    let mut heard: Vec<String> = (0..3).flat_map(|_| step(&mut rt, &mut t)).collect();
    rt.pointer_move(21.0, 161.0);
    heard.extend(step(&mut rt, &mut t));
    assert_eq!(heard, ["late+"], "an element mounting under the pointer hears it enter once");
    for _ in 0..2 { assert!(step(&mut rt, &mut t).is_empty()); }
    rt.update(|s, _| s.late = false);
    let heard: Vec<String> = (0..3).flat_map(|_| step(&mut rt, &mut t)).collect();
    assert_eq!(heard, ["late-"], "one unmounting from under it hears it leave");

    // Hover still follows the pointer after commits renumbered the nodes.
    rt.pointer_move(30.0, 30.0);
    assert_eq!(step(&mut rt, &mut t), ["outer+", "inner+"]);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    rt.update(|s, _| s.late = true);
    assert!(step(&mut rt, &mut t).is_empty(), "a commit elsewhere moves no hover");
    assert_eq!(rt.cursor(), Cursor::Pointer);
}
