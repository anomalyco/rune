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
                assert!(rt.scroll.fold_sections.is_empty(), "settled folds release section measurements");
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
            let group_id = id("group-row");
            let stack_id = id("stack");
            let outer = &rt.motion.grows[&group_id];
            let nested_deficit = rt.motion.stacks[&stack_id]
                .nested_deficits
                .get(&group_id)
                .copied()
                .unwrap_or(0.0);
            let outer_presented_h = (f64::from(outer.h) - nested_deficit) as f32;
            let inner = &rt.motion.grows[&id("thought-row")];
            max_nested_error = max_nested_error.max((outer_presented_h - inner.h - 128.0).abs());
            let (h, _) = rune_motion::Spring::new(0.18, 0.0).sample(from, 0.0, to, (f + 1) as f32 / 120.0);
            max_analytic_error = max_analytic_error.max((outer_presented_h - h).abs());
            max_step = max_step.max((outer_presented_h - previous).abs());
            previous = outer_presented_h;
        }
    }
    println!("nested-error={max_nested_error:.6} analytic-error={max_analytic_error:.6} max-step={max_step:.3}");
    assert!(max_nested_error < 0.01, "nested tracks compound: {max_nested_error}");
    // A staged opening lands its final sub-point instead of sampling the infinite tail.
    assert!(max_analytic_error < 1.0, "not one analytic spring: {max_analytic_error}");
}

#[derive(Clone, Copy, Debug)]
enum CollapseShape { VirtualSections, OverflowingSections, ClosingSibling, ClosingSlot, RemovingSibling, Preview }

#[derive(Clone, Copy)]
struct Sections {
    shape: CollapseShape,
    closing: bool,
}

fn section(key: &'static str, header: &'static str, height: f32) -> El {
    col().key(key).w_full()
        .child(el().key(header).w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0))
        .child(el().w_full().h(height - 28.0))
}

fn collapsing_sections(s: &Sections, _: &mut Cx<Sections>) -> El {
    let content = match s.shape {
        CollapseShape::VirtualSections => col().key("sections").w_full().growth(GrowthSpec::default())
            .virtual_rows(4, 300.0, |_: &Sections, i| format!("section-row-{i}").into(), |s: &Sections, i| {
                match i {
                    0 | 2 => el().w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0),
                    1 => el().w_full().h(272.0),
                    _ => {
                        let slot = col().w_full().child(el().w_full().h(972.0));
                        let slot = if s.closing { slot.h(0.0) } else { slot };
                        col().w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(slot)
                    }
                }
            })
            .virtual_sticky_headers([0, 2]).virtual_overscan(10.0, 10.0),
        CollapseShape::OverflowingSections => {
            let slot = col().key("slot").w_full()
                .child(section("first-section", "first-header", 300.0))
                .child(section("second-section", "second-header", 1000.0));
            if s.closing { slot.h(0.0) } else { slot }
        }
        CollapseShape::ClosingSibling => {
            let slot = col().w_full().child(el().w_full().h(1000.0));
            let slot = if s.closing { slot.h(0.0) } else { slot };
            col().w_full()
                .child(section("first-section", "first-header", 300.0))
                .child(col().key("lower-stack").w_full().growth(GrowthSpec::default())
                    .child(col().key("lower-row").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0)).child(slot)))
        }
        CollapseShape::ClosingSlot | CollapseShape::RemovingSibling | CollapseShape::Preview => {
            let mut content = col().key("content").w_full()
                .child(section("first-section", "first-header", 300.0));
            if !s.closing || !matches!(s.shape, CollapseShape::RemovingSibling) {
                let slot = col().key("lower-slot").w_full().child(el().w_full().h(1000.0));
                let slot = if s.closing && matches!(s.shape, CollapseShape::ClosingSlot) { slot.h(0.0) } else { slot };
                content = content.child(slot);
            }
            if s.closing && matches!(s.shape, CollapseShape::Preview) { content.h(400.0) } else { content }
        }
    };
    col().key("scroll").size(400.0, 600.0).scroll(ScrollSpec { stick_bottom: true })
        .child(col().key("stack").w_full().growth(GrowthSpec::default())
            .child(col().key("outer-row").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
                .child(el().w_full().h(28.0))
                .child(content)))
}

fn check_section_collapse(shape: CollapseShape) {
    let mut rt = Runtime::new(Sections { shape, closing: false }, collapsing_sections, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt.update(|s, _| s.closing = true);
    let mut closing_frames = 0;
    for frame in 0..120 {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let key = if matches!(shape, CollapseShape::VirtualSections) { "section-row-0" } else { "first-header" };
        let header = els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        let i = rt.core().node_index(&header.path).unwrap();
        let p = rt.tree.nodes[i].parent().unwrap();
        let outer = els.iter().find(|e| e.key.as_deref() == Some("outer-row")).unwrap();
        let a = rt.core().node_index(&outer.path).unwrap();
        let outer_target_h = rt.tree.nodes[a].target[3] - rt.tree.nodes[a].target[1];
        if rt.motion.grows[&rt.tree.nodes[a].id].shutting_fold()
            || rt.paint.row_h_at(a) > outer_target_h + 0.5
        {
            closing_frames += 1;
        }
        let section_bottom = if matches!(shape, CollapseShape::VirtualSections) {
            let v = &rt.commit.virtuals[rt.tree.nodes[p].path.as_str()];
            (f64::from(rt.scroll.sticky_frame[p][2]) - f64::from(v.taffy_before()) + (v.section_end(0).unwrap() - v.scene_origin())) as f32
        } else {
            rt.scroll.sticky_frame[p][3]
        };
        let bound = section_bottom.min(rt.scroll.sticky_frame[a][3]);
        let (sticky, _) = rt.core().sticky_frame_of(i, crate::el::StickyEdge::Top);
        assert!(sticky[3] <= bound + 0.5,
            "{shape:?} frame {frame}: header bound {} exceeds its section bottom {bound}", sticky[3]);
        // The fold may clip a header at its natural position once the whole row is
        // shorter than that header; its painted box must still stay in its section.
        assert!(header.rect[1] + header.rect[3] <= section_bottom + 0.5,
            "{shape:?} frame {frame}: painted header {:?} leaks past {section_bottom}", header.rect);
    }
    assert!(closing_frames > 0, "the fixture must exercise a closing outer fold");
}

#[test]
fn nested_thought_sticky_virtual_section_keeps_its_end_on_collapse() {
    check_section_collapse(CollapseShape::VirtualSections);
}

#[test]
fn nested_thought_sticky_overflowing_section_does_not_reappear_on_collapse() {
    check_section_collapse(CollapseShape::OverflowingSections);
}

#[test]
fn nested_thought_sticky_section_does_not_borrow_a_closing_siblings_height() {
    check_section_collapse(CollapseShape::ClosingSibling);
}

#[test]
fn nested_thought_sticky_section_does_not_borrow_a_closing_slots_height() {
    check_section_collapse(CollapseShape::ClosingSlot);
}

#[test]
fn nested_thought_sticky_section_does_not_borrow_a_removed_siblings_height() {
    check_section_collapse(CollapseShape::RemovingSibling);
}

#[test]
fn nested_thought_sticky_section_does_not_borrow_a_preview_slots_height() {
    check_section_collapse(CollapseShape::Preview);
}

#[derive(Clone, Copy)]
struct RetargetSections { first: f32, second: f32 }

fn retarget_sections(s: &RetargetSections, _: &mut Cx<RetargetSections>) -> El {
    let section = |key, header, height| col().key(key).w_full()
        .child(el().key(header).w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0))
        .child(col().w_full().h(height).child(el().w_full().h(1500.0)))
        // Shared parents must be measured once, even when they own multiple headers.
        .child(el().w_full().h(0.0).sticky_top(0.0));
    col().key("scroll").size(400.0, 600.0).scroll(ScrollSpec { stick_bottom: true })
        .child(col().key("stack").w_full().growth(GrowthSpec::default())
            .child(col().w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
                .child(col().w_full().growth(GrowthSpec::default())
                    .child(col().key("outer-row").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
                        .child(section("first-section", "first-header", s.first))
                        .child(section("second-section", "second-header", s.second))))))
}

#[test]
fn nested_thought_sticky_retarget_second_shrink_keeps_in_flight_section_height() {
    let mut rt = Runtime::new(RetargetSections { first: 1000.0, second: 1000.0 }, retarget_sections, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt.update(|s, _| { s.first = 0.0; s.second = 500.0; });
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    let header = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("first-header")).unwrap();
    assert!(header.rect[1].abs() < 0.5 && header.visible[3] > 27.5, "header must already be pinned: {:?}", header.rect);
    // An independent sibling retarget must not erase the first section's unfinished close.
    rt.update(|s, _| s.second = 0.0);
    for frame in 0..120 {
        rt.frame(1.0 / 120.0);
        let header = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("first-header")).unwrap();
        assert!(header.rect[1].abs() < 0.5 && header.visible[3] > 27.5,
            "frame {frame}: a second shrink ejected the first header: {:?}", header.rect);
    }
    assert!(rt.scroll.fold_sections.is_empty());
}

#[test]
fn nested_thought_sticky_retarget_partial_reopen_does_not_keep_stale_section_shrink() {
    let mut rt = Runtime::new(RetargetSections { first: 500.0, second: 1500.0 }, retarget_sections, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt.update(|s, _| { s.first = 0.0; s.second = 0.0; });
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    // Restore the first section while the outer row is still taller than its new target.
    // Only the lower section now has height left to lose.
    rt.update(|s, _| s.first = 500.0);
    let mut saw_closing = false;
    for frame in 0..120 {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let header = els.iter().find(|e| e.key.as_deref() == Some("first-header")).unwrap();
        let i = rt.core().node_index(&header.path).unwrap();
        let p = rt.tree.nodes[i].parent().unwrap();
        let outer = els.iter().find(|e| e.key.as_deref() == Some("outer-row")).unwrap();
        let a = rt.core().node_index(&outer.path).unwrap();
        saw_closing |= rt.motion.grows[&rt.tree.nodes[a].id].shutting_fold();
        let bound = rt.scroll.sticky_frame[p][3].min(rt.scroll.sticky_frame[a][3]);
        let (sticky, _) = rt.core().sticky_frame_of(i, crate::el::StickyEdge::Top);
        assert!(sticky[3] <= bound + 0.5,
            "frame {frame}: restored section borrowed its sibling's shrink: {} > {bound}", sticky[3]);
        if bound <= 0.0 { assert!(header.visible[3] < 0.5, "an offscreen section must not reappear"); }
    }
    assert!(saw_closing, "partial reopening must leave the outer fold shutting");
    assert!(rt.scroll.fold_sections.is_empty());
}

fn delegated_retarget_sections(s: &RetargetSections, _: &mut Cx<RetargetSections>) -> El {
    let section = |key: &'static str, header: &'static str, stack_key: &'static str, row_key: &'static str, height: f32| {
        col().key(key).w_full()
            .child(el().key(header).w_full().h(28.0).fill(Color::WHITE).sticky_top(0.0))
            .child(
                col().key(stack_key).w_full().growth(GrowthSpec::default())
                    .child(
                        col().key(row_key).w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
                            .child(col().w_full().h(height).child(el().w_full().h(1500.0))),
                    ),
            )
    };
    col().key("scroll").size(400.0, 600.0).scroll(ScrollSpec { stick_bottom: true })
        .child(
            col().key("stack").w_full().growth(GrowthSpec::default())
                .child(
                    col().key("outer-row").w_full().fold_glide(rune_motion::Spring::new(0.18, 0.0))
                        .child(section("first-section", "first-header", "first-stack", "first-row", s.first))
                        .child(section("second-section", "second-header", "second-stack", "second-row", s.second)),
                ),
        )
}

#[test]
fn nested_thought_sticky_delegated_partial_reopen_does_not_keep_stale_section_shrink() {
    let mut rt = Runtime::new(
        RetargetSections { first: 500.0, second: 1500.0 },
        delegated_retarget_sections,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt.update(|s, _| { s.first = 0.0; s.second = 0.0; });
    for _ in 0..4 { rt.frame(1.0 / 120.0); }
    // Restore the first nested section while the second nested fold is still closing under the
    // delegated outer fold (`delta_d > 0` while `cur_d < -0.5`): the restored section must clear
    // its stale `fold_sections` loss instead of borrowing the lower section's remaining close.
    rt.update(|s, _| s.first = 500.0);
    let mut saw_delegated_closing = false;
    for frame in 0..120 {
        rt.frame(1.0 / 120.0);
        let els = rt.elements();
        let header = els.iter().find(|e| e.key.as_deref() == Some("first-header")).unwrap();
        let i = rt.core().node_index(&header.path).unwrap();
        let p = rt.tree.nodes[i].parent().unwrap();
        let outer = els.iter().find(|e| e.key.as_deref() == Some("outer-row")).unwrap();
        let a = rt.core().node_index(&outer.path).unwrap();
        let outer_target_h = rt.tree.nodes[a].target[3] - rt.tree.nodes[a].target[1];
        saw_delegated_closing |= !rt.motion.grows[&rt.tree.nodes[a].id].shutting_fold()
            && rt.paint.row_h_at(a) > outer_target_h + 0.5;
        let bound = rt.scroll.sticky_frame[p][3].min(rt.scroll.sticky_frame[a][3]);
        let (sticky, _) = rt.core().sticky_frame_of(i, crate::el::StickyEdge::Top);
        assert!(
            sticky[3] <= bound + 0.5,
            "frame {frame}: restored delegated section borrowed sibling shrink: {} > {bound}",
            sticky[3],
        );
        if bound <= 0.0 {
            assert!(header.visible[3] < 0.5, "frame {frame}: offscreen restored section must not reappear");
        }
    }
    assert!(saw_delegated_closing, "partial reopening must keep delegated outer closing active");
    assert!(rt.scroll.fold_sections.is_empty());
}
