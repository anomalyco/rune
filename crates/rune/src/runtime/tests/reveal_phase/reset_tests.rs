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
    let mut rt = stream();
    rt.frame(0.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path == "root/p/t").unwrap().id;
    rt.update(|s, _| *s = Some(Stream::streamed("old words pending")));
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let alpha = rt.motion.reveal_fade(id).unwrap().alpha(4, rt.scene.store().node_time(id));
    assert!(alpha > 0.0 && alpha < 1.0);

    // The instant navigation away is setup. The first frame of the returning
    // page must already show the entire prefix, even with a retained fade.
    if remount {
        rt.update(|s, tx| {
            *s = None;
            tx.instant();
        });
        rt.frame(1.0 / 120.0);
        assert!(!rt.tree.find_slot(|n| n.id == id).is_some());
    }
    let mut run = Run::new(rt, 120.0);
    assert!(run.rt.motion.reveal_fading(id));
    let history = if remount { "old words pending offline" } else { "old words pending" };
    run.act("show history", |rt| rt.update(|s, _| {
        *s = Some(Stream { reveal: 0.0, ..Stream::streamed(history) });
    }));
    let settled = run.rt.tree.find_slot(|n| n.path == "root/p/t" && n.id == id).is_some()
        && run.rt.motion.reveal_caught_up_content(id, history)
        && run.rt.motion.anim_sources & AnimSource::REVEAL == 0;
    run.assert_invariant("root/p/t", settled, "zero reveal shows all history on the same key without a reveal wake");

    run.act("resume", |rt| rt.update(|s, _| *s = Some(Stream::streamed(&format!("{history} live")))));
    let live_only = run.rt.motion.reveals_map().get(&id).is_some_and(|p| {
        matches!(p.words(), [word] if word.byte as usize == history.len() + 1)
    });
    run.assert_invariant("root/p/t", live_only, "only the new word fades after re-entry");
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
fn late_zero_reveal_mount_seeds_the_first_live_append() {
    let mut rt = Runtime::new(None, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| *s = Some(Stream { reveal: 0.0, ..Stream::streamed("old words") }));
    rt.frame(0.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path == "root/p/t").unwrap().id;
    assert!(rt.motion.reveal_caught_up_content(id, "old words"));
    rt.update(|s, _| *s = Some(Stream::streamed("old words live")));
    rt.frame(0.0);
    assert_eq!(rt.motion.reveal_fade(id).unwrap().first_fading_byte(), Some(10));
}

#[test]
fn reveal_builders_canonicalize_disabled_and_zero_durations() {
    for (input, expected) in [(-0.25, -1.0_f32), (-2.0, -1.0), (f32::NAN, -1.0), (-0.0, 0.0), (0.0, 0.0), (0.25, 0.25)] {
        for el in [text("t").reveal(input), text("t").reveal_graphemes(input)] {
            assert_eq!(el.text.as_deref().unwrap().reveal.to_bits(), expected.to_bits());
        }
    }
}

#[test]
fn negative_reveal_opts_out_without_advancing_the_prefix() {
    let mut rt = stream();
    rt.frame(0.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path == "root/p/t").unwrap().id;
    rt.update(|s, _| *s = Some(Stream { reveal: -1.0, ..Stream::streamed("old new") }));
    rt.frame(0.0);
    assert!(rt.motion.reveal_caught_up_content(id, "old"));
    rt.update(|s, _| *s = Some(Stream::streamed("old new")));
    rt.frame(0.0);
    assert_eq!(rt.motion.reveal_fade(id).unwrap().first_fading_byte(), Some(4));
}

#[test]
fn negative_reveal_clears_orphaned_fade_on_remount_and_instant_commit() {
    // Remount (e.g. tab switch away mid-fade, returning after stream end with no `.reveal()`),
    // both animated and instant (which takes the plain-resting-mount fast path).
    for instant_remount in [false, true] {
        let mut rt = stream();
        rt.frame(0.0);
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path == "root/p/t").unwrap().id;
        rt.update(|s, _| *s = Some(Stream::streamed("old words pending")));
        rt.frame(1.0 / 120.0);
        rt.frame(1.0 / 120.0);
        assert!(rt.motion.reveal_fading(id));
        rt.update(|s, tx| {
            *s = None;
            tx.instant();
        });
        rt.frame(1.0 / 120.0);
        assert!(rt.motion.reveal_fading(id), "instant unmount keeps reveal while absent");
        rt.update(|s, tx| {
            *s = Some(Stream { reveal: -1.0, ..Stream::streamed("old words pending") });
            if instant_remount { tx.instant(); }
        });
        rt.frame(1.0 / 120.0);
        assert!(!rt.motion.has_reveal(id), "instant_remount={instant_remount}: remounting with reveal < 0 must drop orphaned reveal");
        assert_eq!(rt.motion.anim_sources & AnimSource::REVEAL, 0);
    }

    // Live `Tx::instant` and `Tx::settle` dropping `.reveal()` to negative.
    for settle in [false, true] {
        let mut rt = stream();
        rt.frame(0.0);
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.path == "root/p/t").unwrap().id;
        rt.update(|s, _| *s = Some(Stream::streamed("old words pending")));
        rt.frame(1.0 / 120.0);
        assert!(rt.motion.reveal_fading(id));
        rt.update(|s, tx| {
            *s = Some(Stream { reveal: -1.0, ..Stream::streamed("old words pending") });
            if settle { tx.settle(); } else { tx.instant(); }
        });
        rt.frame(1.0 / 120.0);
        assert!(!rt.motion.has_reveal(id), "settle={settle}: snapping with reveal < 0 must drop orphaned reveal");
        assert_eq!(rt.motion.anim_sources & AnimSource::REVEAL, 0);
    }
}
