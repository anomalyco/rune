use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase { Closed, Open, Closing }

#[derive(Clone, Copy)]
struct Timeline {
    phase: Phase,
    virtualized: bool,
    body: f32,
}

fn thought(s: &Timeline) -> El {
    let head = el().key("thought-header").w_full().h(28.0).fill(Color::WHITE).sticky_top(28.0);
    let mut thought = col().key("thought").w_full().child(head);
    if s.phase != Phase::Closed {
        let slot = col().key("body-slot").w_full();
        let slot = if s.phase == Phase::Closing { slot.h(0.0) } else { slot };
        thought = thought.child(slot.child(el().key("body").w_full().h(s.body).fill(Color::WHITE).transition(Transition::none())));
    }
    let row = col().w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(thought);
    if s.phase == Phase::Closing { row.clip_soft(0.0) } else { row }
}

fn group(s: &Timeline) -> El {
    let inner = col().key("steps").w_full().growth(GrowthSpec::default());
    let inner = if s.virtualized {
        inner.virtual_rows(2, 100.0,
            |_: &Timeline, i| ["thought-row", "tool"][i].into(),
            |s: &Timeline, i| if i == 0 { thought(s) } else { el().w_full().h(100.0) })
    } else {
        inner.children([thought(s).key("thought-row"), el().key("tool").w_full().h(100.0)])
    };
    col().w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
        .child(col().key("group").w_full()
            .child(el().key("group-header").w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0))
            .child(inner))
}

fn timeline(s: &Timeline, _: &mut Cx<Timeline>) -> El {
    let row = |s: &Timeline, i| match i {
        0 => el().w_full().h(2000.0),
        1 => el().key("bubble").w_full().h(72.0).fill(Color::WHITE),
        2 => group(s),
        _ => el().w_full().h(60.0),
    };
    let stack = col().key("stack").w_full().growth(GrowthSpec::default());
    let keys = ["history", "user", "group-row", "tail"];
    let stack = if s.virtualized {
        stack.virtual_rows(4, 100.0, move |_: &Timeline, i| keys[i].into(), row)
    } else {
        stack.children((0..4).map(|i| row(s, i).key(keys[i])))
    };
    col().key("scroll").size(400.0, 600.0).scroll(ScrollSpec { stick_bottom: true }).child(stack)
}

/// An already-open activity group, a nested thought, and a user bubble immediately above it.
/// Both the timeline and the group's steps own growth tracks, as in a session timeline.
/// Record actual painted/visible geometry at every frame, including two full open/close cycles.
#[test]
fn nested_thought_sticky_motion() {
    for virtualized in [false, true] {
        for body in [240.0, 1400.0] {
            for fps in [60.0, 120.0] {
                let mut rt = Runtime::new(Timeline { phase: Phase::Closed, virtualized, body }, timeline, (400.0, 600.0), Env::new(true, 1.0));
                rt.frame(0.0);
                for _ in 0..8 { rt.frame(1.0 / fps); }
                let mut errors = Vec::new();
                for phase in [Phase::Open, Phase::Closing, Phase::Open, Phase::Closing] {
                    rt.update(|s, _| s.phase = phase);
                    for f in 0..120 {
                        rt.frame(1.0 / fps);
                        let els = rt.elements();
                        let e = |key| els.iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap();
                        // The virtualizer may unmount the bubble after it leaves. Its natural
                        // content position is fixed, so the scroll offset still locates it.
                        let user = 2000.0 - rt.scroll.scrolls[&rt.node("scroll").unwrap().id].offset as f32;
                        let group = e("group-header");
                        let thought = e("thought-header");
                        let body_el = e("body");
                        let body_y = body_el.rect[1];
                        let bubble = els.iter().find(|e| e.key.as_deref() == Some("user") && !e.exiting);
                        if let Some(bubble) = bubble {
                            assert!((bubble.rect[1] - user).abs() < 0.5, "painted bubble follows the viewport");
                            let visible = ((user + 72.0).min(600.0) - user.max(0.0)).max(0.0);
                            assert!((bubble.visible[3] - visible).abs() <= 1.0, "bubble visibility follows its painted box");
                        } else {
                            assert!(user + 72.0 <= 0.0, "only an offscreen bubble may unmount");
                        }
                        if !virtualized && body == 1400.0 && fps == 120.0 {
                            println!("{phase:?} frame={f} user={user:.3} group={:.3} thought={:.3} body={body_y:.3} visible={:.3}/{:.3}/{:.3}/{:.3}",
                                group.rect[1], thought.rect[1], bubble.map_or(0.0, |e| e.visible[3]), group.visible[3], thought.visible[3], body_el.visible[3]);
                        }
                        let expected = [(group, (user + 72.0).max(0.0)), (thought, (user + 100.0).max(28.0))];
                        for (header, y) in expected {
                            if (header.rect[1] - y).abs() > 0.5 || (header.visible[3] - 28.0).abs() > 0.5 {
                                errors.push(format!("{phase:?} frame {f}: {:?} y={} want={y} visible={}", header.key, header.rect[1], header.visible[3]));
                            }
                        }
                        if (body_y - (user + 128.0)).abs() > 0.5 {
                            errors.push(format!("{phase:?} frame {f}: body={body_y} want={}", user + 128.0));
                        }
                    }
                    if phase == Phase::Closing {
                        rt.update(|s, _| s.phase = Phase::Closed);
                        for _ in 0..60 { rt.frame(1.0 / fps); }
                    }
                }
                assert!(errors.is_empty(), "virtual={virtualized} body={body} fps={fps}: {errors:#?}");
                assert!(!rt.animating, "the disclosures settle");
            }
        }
    }
}

#[test]
fn nested_thought_sticky_motion_gate() {
    let mut run = crate::motion_gate::Run::new(
        Runtime::new(Timeline { phase: Phase::Closed, virtualized: true, body: 1400.0 }, timeline, (400.0, 600.0), Env::new(true, 1.0)),
        120.0,
    );
    run.idle(0.2);
    run.step();
    for phase in [Phase::Open, Phase::Closing, Phase::Open, Phase::Closing] {
        run.act("toggle thought", |rt| rt.update(|s, _| s.phase = phase));
        run.play(1.0);
    }
    let findings = run.finish();
    for finding in &findings { println!("{finding}"); }
    // Gate the four painted landmarks. Keep the complete diagnostic output above: the
    // enclosing layout row can separately report acceleration of its height spring.
    let bad: Vec<String> = findings.iter()
        .filter(|f| ["group-header", "thought-header", "/body", "/user"].iter().any(|key| f.element.contains(key)))
        .map(ToString::to_string).collect();
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Nested rows track the same analytic spring; their displacements do not add.
/// The enclosing row's acceleration is that of one 1,400-point spring.
#[test]
fn nested_thought_follows_one_spring() {
    let mut rt = Runtime::new(Timeline { phase: Phase::Closed, virtualized: true, body: 1400.0 }, timeline, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..30 { rt.frame(1.0 / 120.0); }
    let mut max_nested_error = 0.0_f32;
    let mut max_analytic_error = 0.0_f32;
    let mut max_step = 0.0_f32;
    for phase in [Phase::Open, Phase::Closing] {
        rt.update(|s, _| s.phase = phase);
        let (from, to) = if phase == Phase::Open { (156.0, 1556.0) } else { (1556.0, 156.0) };
        let mut previous = from;
        for f in 0..120 {
            rt.frame(1.0 / 120.0);
            let elements = rt.elements();
            let id = |key| rt.node(&elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap().path).unwrap().id;
            let outer = &rt.motion.grows[&id("group-row")];
            let inner = &rt.motion.grows[&id("thought-row")];
            max_nested_error = max_nested_error.max((outer.h - inner.h - 128.0).abs());
            let (h, _) = rune_motion::Spring::new(0.18, 0.0).sample(from, 0.0, to, (f + 1) as f32 / 120.0);
            max_analytic_error = max_analytic_error.max((outer.h - h).abs());
            max_step = max_step.max((outer.h - previous).abs());
            previous = outer.h;
        }
    }
    println!("nested-error={max_nested_error:.6} analytic-error={max_analytic_error:.6} max-step={max_step:.3}");
    assert!(max_nested_error < 0.01, "nested tracks compound: {max_nested_error}");
    // A staged opening lands its final sub-point instead of sampling the infinite tail.
    assert!(max_analytic_error < 1.0, "not one analytic spring: {max_analytic_error}");
}
