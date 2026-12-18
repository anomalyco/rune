use super::*;
use crate::PaintCommand;
use crate::render::KIND_RECT;

fn focused() -> (Runtime<App>, NodeId) {
    let mut rt = runtime();
    rt.window_focus(true);
    send(&mut rt);
    let id = node(&rt, "docked-card/editor");
    let path = rt.tree.nodes[rt.tree.node_index[&id]].path.to_string();
    rt.set_focus(Some(path), true);
    rt.frame(0.0);
    assert_eq!(rt.motion.launches().placeholder_alpha(id, rt.t, false), 0.0);
    (rt, id)
}

// The caret is the only narrow solid rectangle in this scene.
fn painted(rt: &Runtime<App>) -> f32 {
    rt.instances
        .iter()
        .filter(|q| q.params[1] == KIND_RECT && q.rect[2] > 0.0 && q.rect[2] <= 4.0 && q.rect[3] > 6.0)
        .map(|q| q.fill[3])
        .fold(0.0, f32::max)
}

fn snapshot(rt: &mut Runtime<App>) -> f32 {
    rt.frame_snapshot(0.0)
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCommand::Caret { color, .. } => Some(color.a),
            _ => None,
        })
        .fold(0.0, f32::max)
}

#[test]
fn the_empty_caret_waits_for_the_launched_text() {
    let (mut rt, id) = focused();
    let mut partial = false;
    for _ in 0..120 {
        let alpha = rt.motion.launches().placeholder_alpha(id, rt.t, false);
        assert!((painted(&rt) - alpha).abs() < 0.001, "{} at {alpha}", painted(&rt));
        partial |= alpha > 0.0 && alpha < 1.0;
        if alpha == 1.0 {
            break;
        }
        rt.frame(1.0 / 120.0);
    }
    assert!(partial);
    assert_eq!(painted(&rt), 1.0);
}

#[test]
fn snapshots_keep_the_caret_clear_of_the_launch() {
    let (mut rt, _) = focused();
    assert_eq!(snapshot(&mut rt), 0.0);
    let mut fading = false;
    for _ in 0..120 {
        rt.frame(1.0 / 120.0);
        let alpha = painted(&rt);
        if (0.2..0.8).contains(&alpha) {
            assert!((snapshot(&mut rt) - alpha).abs() < 0.001);
            fading = true;
            break;
        }
    }
    assert!(fading);
    rt.update(|_, tx| tx.settle());
    rt.frame(0.0);
    assert_eq!(snapshot(&mut rt), 1.0);
}

#[test]
fn new_input_gets_its_caret_immediately() {
    let (mut rt, _) = focused();
    rt.paste("x");
    rt.frame(0.0);
    assert_eq!(rt.state.receiver.text, "x");
    assert_eq!(painted(&rt), 1.0);
    assert_eq!(snapshot(&mut rt), 1.0);
}

#[test]
fn composition_gets_its_caret_immediately() {
    let (mut rt, _) = focused();
    rt.ime(Ime::Preedit("x".into(), Some((1, 1)), Vec::new()));
    rt.frame(0.0);
    assert!(rt.state.receiver.is_composing());
    assert_eq!(painted(&rt), 1.0);
    assert_eq!(snapshot(&mut rt), 1.0);
}

#[test]
fn launch_caret_motion_gate() {
    use crate::motion_gate::{Run, gate_rows};

    gate_rows(
        vec![("launch-caret/receive".into(), Box::new(|| {
            let (rt, id) = focused();
            let mut run = Run::new(rt, 120.0);
            let mut previous = 0.0;
            for _ in 0..48 {
                run.step();
                let opacity = painted(&run.rt);
                assert!(opacity >= previous, "caret faded backwards from {previous} to {opacity}");
                let expected = run.rt.motion.launches().placeholder_alpha(id, run.rt.t, false);
                assert!((opacity - expected).abs() < 0.001, "{opacity} at {expected}");
                previous = opacity;
            }
            assert_eq!(previous, 1.0);
            run.rec
        }))],
        &[],
    );
}
