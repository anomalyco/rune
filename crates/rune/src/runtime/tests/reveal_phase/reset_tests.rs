use super::*;
use crate::motion_gate::{Recording, Run, gate_rows};

fn view(state: &Option<Stream>, _: &mut Cx<Option<Stream>>) -> El {
    col().key("root").w(300.0).children(state.as_ref().map(|s| {
        col().key("p").child(text(s.content.clone()).key("t").reveal(s.reveal))
    }))
}

fn stream() -> Runtime<Option<Stream>> {
    Runtime::new(Some(Stream::streamed("old")), view, (300.0, 200.0), Env::new(true, 1.0))
}

fn record_reset(remount: bool) -> Recording {
    let mut run = Run::new(stream(), 120.0);
    run.step();
    let id = run.rt.tree.nodes.iter().find(|n| n.path == "root/p/t").unwrap().id;
    run.act("append", |rt| rt.update(|s, _| *s = Some(Stream::streamed("old words pending"))));
    run.step();
    let alpha = run.rt.motion.reveal_fade(id).unwrap().alpha(4, run.rt.scene.store().node_time(id));
    assert!(alpha > 0.0 && alpha < 1.0);

    if remount {
        run.act("leave", |rt| rt.update(|s, tx| {
            *s = None;
            tx.instant();
        }));
        assert!(run.rt.motion.reveal_fading(id));
    }
    let history = if remount { "old words pending offline" } else { "old words pending" };
    run.act("show history", |rt| rt.update(|s, _| {
        *s = Some(Stream { reveal: 0.0, ..Stream::streamed(history) });
    }));
    assert_eq!(run.rt.tree.nodes.iter().find(|n| n.path == "root/p/t").unwrap().id, id);
    assert!(run.rt.motion.reveal_caught_up_content(id, history), "remount={remount}");
    assert_eq!(run.rt.motion.anim_sources & AnimSource::REVEAL, 0);

    run.act("resume", |rt| rt.update(|s, _| *s = Some(Stream::streamed(&format!("{history} live")))));
    let words = run.rt.motion.reveals_map()[&id].words();
    assert_eq!(words.len(), 1);
    assert_eq!(words[0].byte as usize, history.len() + 1);
    run.play(0.2);
    run.quiet();
    run.step_n(4);
    run.rec
}

#[test]
fn zero_reveal_motion_gate() {
    gate_rows(vec![
        ("zero-reveal/live".into(), Box::new(|| record_reset(false))),
        ("zero-reveal/remount".into(), Box::new(|| record_reset(true))),
    ], &[]);
}

#[test]
fn negative_reveal_opts_out_without_advancing_the_prefix() {
    let mut rt = stream();
    rt.frame(0.0);
    let id = rt.tree.nodes.iter().find(|n| n.path == "root/p/t").unwrap().id;
    rt.update(|s, _| *s = Some(Stream { reveal: -1.0, ..Stream::streamed("old new") }));
    rt.frame(0.0);
    assert!(rt.motion.reveal_caught_up_content(id, "old"));
    rt.update(|s, _| *s = Some(Stream::streamed("old new")));
    rt.frame(0.0);
    assert_eq!(rt.motion.reveal_fade(id).unwrap().first_fading_byte(), Some(4));
}
