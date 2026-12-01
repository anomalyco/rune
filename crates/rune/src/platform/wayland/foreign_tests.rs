use super::{Effect, Event, State, step};

#[test]
fn a_focused_window_exports_once_and_names_its_handle_until_hidden() {
    let mut s = State::default();
    assert_eq!(s.handle(), None);
    assert_eq!(step(&mut s, Event::Focused { can_export: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Export]);
    // Focus moving away and back while exporting or exported asks for nothing new.
    assert!(step(&mut s, Event::Focused { can_export: true }).into_iter().next().is_none());
    assert_eq!(s.handle(), None, "no handle before the compositor answers");
    assert!(step(&mut s, Event::Handle("h1".into())).into_iter().next().is_none());
    assert_eq!(s.handle(), Some("h1"));
    assert!(step(&mut s, Event::Focused { can_export: true }).into_iter().next().is_none());
    assert_eq!(s.handle(), Some("h1"));

    // Hidden: the export goes, and the next focus exports again.
    assert_eq!(step(&mut s, Event::Hidden).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert_eq!(s.handle(), None);
    assert!(step(&mut s, Event::Handle("late".into())).into_iter().next().is_none(), "a handle after hiding is dropped");
    assert_eq!(s.handle(), None);
    assert_eq!(step(&mut s, Event::Focused { can_export: true }).into_iter().collect::<Vec<_>>(), vec![Effect::Export]);

    // Hidden before the compositor answers: the export goes all the same.
    assert_eq!(step(&mut s, Event::Hidden).into_iter().collect::<Vec<_>>(), vec![Effect::Destroy]);
    assert_eq!(s, State::Idle);
    assert!(step(&mut s, Event::Hidden).into_iter().next().is_none(), "hiding again does nothing");
}

#[test]
fn without_the_protocol_a_window_never_exports_and_names_no_handle() {
    let mut s = State::default();
    assert!(step(&mut s, Event::Focused { can_export: false }).into_iter().next().is_none());
    assert_eq!(s, State::Unavailable);
    assert!(step(&mut s, Event::Focused { can_export: true }).into_iter().next().is_none());
    assert!(step(&mut s, Event::Handle("x".into())).into_iter().next().is_none());
    assert_eq!(s.handle(), None);
    assert!(step(&mut s, Event::Hidden).into_iter().next().is_none());
    assert_eq!(s, State::Idle);
    // An empty handle names nothing.
    let mut e = State::Exporting;
    step(&mut e, Event::Handle(String::new()));
    assert_eq!(e.handle(), None);
}
