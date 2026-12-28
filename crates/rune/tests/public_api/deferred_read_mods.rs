//! Regression tests ensuring deferred `Tx` read callbacks observe the modifiers held when the
//! answer runs.

use rune::{Cx, El, Env, KeyPlatform, Mods, PhysicalInput, Runtime, Tx, el};

#[derive(Default)]
struct State {
    seen: Vec<(&'static str, bool)>,
    platforms: Vec<KeyPlatform>,
    nest: bool,
}

fn view(_: &State, _: &mut Cx<State>) -> El {
    el().key("ask").size(40.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| {
        let nest = s.nest;
        s.seen.push(("press", tx.mods().alt));
        tx.read_elements(|s: &mut State, _, tx| {
            s.seen.push(("read_elements", tx.mods().alt));
            s.platforms.push(tx.key_platform());
        });
        tx.find_links("", move |s: &mut State, _, tx| {
            s.seen.push(("find_links", tx.mods().alt));
            if nest {
                tx.find_links("", |s: &mut State, _, tx| {
                    s.seen.push(("nested_find_links", tx.mods().alt));
                });
            }
        });
        tx.element_at(20.0, 20.0, |s: &mut State, _, tx| {
            s.seen.push(("element_at", tx.mods().alt));
        });
        tx.read_gpu_resources(|s: &mut State, _, tx| {
            s.seen.push(("read_gpu_resources", tx.mods().alt));
        });
    })
}

#[test]
fn deferred_read_answers_report_held_modifiers_and_key_platform() {
    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.set_key_platform(KeyPlatform::Mac);
    rt.frame(0.0);

    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.seen,
        vec![
            ("press", true),
            ("read_elements", true),
            ("find_links", true),
            ("element_at", true),
            ("read_gpu_resources", true),
        ]
    );
    assert_eq!(rt.state.platforms, vec![KeyPlatform::Mac]);
}

#[test]
fn deferred_read_answers_reflect_modifiers_released_before_the_answer_runs() {
    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Released between the press and the frame that delivers its answers.
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);

    assert_eq!(
        rt.state.seen,
        vec![
            ("press", true),
            ("read_elements", false),
            ("find_links", false),
            ("element_at", false),
            ("read_gpu_resources", false),
        ]
    );

    // Nested read deferred to the next frame sees a release between frames.
    rt.state.seen.clear();
    rt.state.nest = true;
    rt.physical_input(PhysicalInput::Modifiers(Mods { alt: true, ..Mods::default() }));
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.contains(&("find_links", true)));
    assert!(!rt.state.seen.iter().any(|(k, _)| *k == "nested_find_links"));

    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.seen.contains(&("nested_find_links", false)));
}
