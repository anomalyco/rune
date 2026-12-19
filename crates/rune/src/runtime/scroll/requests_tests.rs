use super::super::sticky::{Hold, Keep};
use super::*;

/// What a frame measured about the keeps' elements: the one element in the tree, whether a
/// viewport surrounds it, whether that viewport is pinned, and how far down it was drawn.
#[derive(Clone, Copy, Debug)]
struct Scene { mounted: Option<&'static str>, viewport: bool, pinned: bool, top: f32 }

#[derive(Clone, Copy, Debug)]
enum Input {
    CaptureKey { viewport: &'static str, virtualized: bool, header: Option<&'static str> }, Fold,
    FoldOpen { viewport: &'static str, mounted: Option<&'static str>, end: usize },
    Place { viewport: &'static str, first: bool, to: f64, at_end: bool }, Tail,
    EndGives { header: &'static str, pinned: &'static str }, EndClamp(Scene),
    Frame { glide: &'static str, moving: &'static str, mounted: bool }, Scrolled, Destination,
}
use Input::*;

#[derive(Clone, Debug, Default, PartialEq)]
struct Old {
    keeps: Vec<OldKeep>,
    scroll_reveals: Vec<OldReveal>,
}
#[derive(Clone, Debug, PartialEq)]
struct OldKeep { path: String, viewport: String, was: f32, virtual_row: Option<(String, String, f32)>, hold: Option<(String, f32)> }
#[derive(Clone, Debug, PartialEq)]
struct OldReveal { viewport: String, scope: Option<String>, key: String, center: bool, at_end: bool }

#[derive(Debug, PartialEq)]
enum Placement { None, Rest, Move(f64) }

// The old fields and mutations, independent of the request machine. The placement event
// supplies the already measured offset, just as reveal_row_once did after clamping it.
impl Old {
    fn apply(&mut self, input: Input) -> Placement {
        match input {
            CaptureKey { viewport, virtualized, header } => {
                self.keeps.retain(|k| k.viewport != viewport);
                self.scroll_reveals.retain(|r| r.viewport != viewport);
                let row = virtualized.then(|| ("list".into(), "row".into(), 3.0));
                self.keeps.push(OldKeep { path: "item".into(), viewport: viewport.into(), was: 7.0, virtual_row: row,
                    hold: header.map(|h| (h.into(), 1.0)) });
            }
            Fold => {
                self.keeps.retain(|k| k.viewport != "a");
                self.keeps.push(OldKeep { path: "below".into(), viewport: "a".into(), was: 7.0, virtual_row: None, hold: None });
            }
            // fold_hold.rs: a fold opening.
            FoldOpen { viewport, mounted, end } => {
                let nodes = ["root", mounted.unwrap_or("absent")];
                self.keeps.retain(|k| k.viewport != viewport || nodes.iter().position(|n| *n == k.path).is_none_or(|i| i >= end));
            }
            Place { viewport, first, to, at_end } => {
                if first {
                    self.scroll_reveals.retain(|r| r.viewport != viewport);
                    self.scroll_reveals.push(OldReveal { viewport: viewport.into(), scope: Some("scope".into()),
                        key: "mark".into(), center: viewport == "a", at_end });
                } else if let Some(r) = self.scroll_reveals.iter_mut().find(|r| r.viewport == viewport) {
                    r.at_end |= at_end;
                }
                if (to - 5.0).abs() < 0.5 {
                    if first { return Placement::Rest; }
                    return Placement::None;
                }
                return Placement::Move(to);
            }
            Tail => if let Some(r) = self.scroll_reveals.iter_mut().find(|r| r.viewport == "a" && r.at_end) {
                r.scope = None;
                r.key = "new".into();
            },
            // fold_hold.rs: end_takes_over.
            EndGives { header, pinned: on } => {
                let header = header.to_string();
                let giving: Vec<&String> = vec![&header];
                let pinned = |viewport: &str| viewport == on;
                let drop: Vec<usize> = self.keeps.iter().enumerate()
                    .filter(|(_, k)| k.hold.as_ref().is_some_and(|h| giving.contains(&&h.0)) && pinned(&k.viewport)).map(|(i, _)| i).collect();
                for i in drop.into_iter().rev() { self.keeps.remove(i); }
            }
            // sticky.rs: the end of follow_keeps.
            EndClamp(Scene { mounted, viewport, pinned, top }) => {
                let nodes = [mounted.unwrap_or("absent"), "viewport"];
                let drawn = [top, 0.0];
                let viewport_of = |_: usize| viewport.then_some(1);
                let scrolls = [(1, pinned)];
                let mut keeps = std::mem::take(&mut self.keeps);
                keeps.retain(|k| {
                    let Some(i) = nodes.iter().position(|n| *n == k.path) else { return true };
                    let Some(s) = viewport_of(i) else { return false };
                    !(scrolls.iter().find(|st| st.0 == s).is_some_and(|st| st.1)
                        && drawn[i] - drawn[s] > k.was + 0.5)
                });
                self.keeps = keeps;
            }
            Frame { glide, moving, mounted } => {
                if self.keeps.is_empty() && self.scroll_reveals.is_empty() { return Placement::None; }
                let animating = |viewport: &str| viewport == moving;
                let gliding = |viewport: &str| viewport == glide;
                self.keeps.retain(|k| animating(&k.viewport));
                self.scroll_reveals.retain(|r| gliding(&r.viewport) || (animating(&r.viewport) && mounted));
            }
            Scrolled => { self.keeps.clear(); self.scroll_reveals.clear(); }
            Destination => self.scroll_reveals.clear(),
        }
        Placement::None
    }
}

fn drive(requests: &mut Requests, input: Input) -> Placement {
    let anchor = |v: &str, p: &str, header: Option<&str>| Keep { path: p.into(), viewport: v.into(), was: 7.0, virtual_row: None,
        hold: header.map(|h| Hold { path: h.into(), inset: 1.0, just_finished_give: false, just_finished_shut_frames: 0 }), fallbacks: Vec::new(), explicit: false };
    let effects = match input {
        CaptureKey { viewport, virtualized, header } => requests.step(Event::Arrive(Request::Capture(Keep { virtual_row:
            virtualized.then(|| ("list".into(), "row".into(), 3.0)), ..anchor(viewport, "item", header) }))),
        Fold => requests.step(Event::Arrive(Request::FoldAnchor(anchor("a", "below", None)))),
        FoldOpen { viewport, mounted, end } => requests.step(FoldOpens { viewport, end,
            index: |path: &str| (Some(path) == mounted).then_some(1) }),
        Place { viewport, first, to, at_end } => requests.step(Event::Place { viewport, scope: Some("scope"),
            key: "mark", highlight: None, center: viewport == "a", detach: false, first, at_end, from: 5.0, to }),
        Tail => requests.step(Event::NewTail { viewport: "a", key: "new" }),
        EndGives { header, pinned } => requests.step(EndTakesOver { giving: &[&header.to_string()],
            pinned: |v: &str| v == pinned }),
        EndClamp(Scene { mounted, viewport, pinned, top }) => requests.step(EndClamps { shown: |k: &Keep| {
            if mounted != Some(k.path.as_str()) { Shown::Unmounted }
            else if !viewport { Shown::Loose }
            else if !pinned { Shown::Free }
            else { Shown::Pinned(top) }
        } }),
        Frame { glide, moving, mounted } => requests.step(Finish { gliding: |v: &str| v == glide,
            animating: |v: &str| v == moving, mounted: |_: &Reveal| mounted }),
        Scrolled => requests.step(Event::Cancel),
        Destination => requests.step(Event::Destination),
    };
    match effects {
        Effects::None => Placement::None, Effects::One(Effect::Rest) => Placement::Rest,
        Effects::One(Effect::Move(to)) => Placement::Move(to), _ => panic!("unexpected placements"),
    }
}

fn walk(inputs: &[Input], old: &Old, real: &Requests, sequence: &mut Vec<Input>) {
    if sequence.len() == 5 { return; }
    for &input in inputs {
        sequence.push(input);
        let (mut old, mut real) = (old.clone(), real.clone());
        assert_eq!(drive(&mut real, input), old.apply(input), "{sequence:?}");
        let snapshot = Old { keeps: real.keeps().map(|k| OldKeep { path: k.path.as_str().to_owned(), viewport: k.viewport.as_str().to_owned(),
            was: k.was, virtual_row: k.virtual_row.as_ref().map(|(v, r, y)| (v.as_str().to_owned(), r.clone(), *y)), hold: k.hold.as_ref().map(|h| (h.path.as_str().to_owned(), h.inset)) }).collect(),
            scroll_reveals: real.reveals().map(|r| OldReveal { viewport: r.viewport.clone(), scope: r.scope.clone(),
                key: r.key.clone(), center: r.center, at_end: r.at_end }).collect() };
        assert_eq!(snapshot, old, "{sequence:?}");
        walk(inputs, &old, &real, sequence);
        sequence.pop();
    }
}

const HELD_A: Input = CaptureKey { viewport: "a", virtualized: false, header: Some("header") };
const PINNED_PAST: Scene = Scene { mounted: Some("below"), viewport: true, pinned: true, top: 7.75 };

#[test]
fn every_request_sequence_matches_the_separate_keep_and_reveal_lists() {
    const INPUTS: &[Input] = &[HELD_A, CaptureKey { viewport: "b", virtualized: true, header: Some("header") }, Fold,
        Place { viewport: "a", first: true, to: 4.5, at_end: false },
        Place { viewport: "b", first: true, to: 5.25, at_end: true },
        Place { viewport: "a", first: false, to: 5.0, at_end: true }, Tail,
        EndGives { header: "header", pinned: "a" }, EndClamp(PINNED_PAST),
        Frame { glide: "b", moving: "", mounted: false }, Frame { glide: "", moving: "a", mounted: false },
        Frame { glide: "", moving: "a", mounted: true }, Frame { glide: "a", moving: "b", mounted: true },
        Scrolled, Destination];
    walk(INPUTS, &Old::default(), &Requests::default(), &mut Vec::new());
}

/// Each release condition, on anchors that must stay and anchors that must go.
#[test]
fn every_keep_release_matches_the_old_conditions() {
    const INPUTS: &[Input] = &[HELD_A, CaptureKey { viewport: "a", virtualized: false, header: None },
        CaptureKey { viewport: "b", virtualized: false, header: Some("header") }, Fold,
        Place { viewport: "a", first: true, to: 4.5, at_end: false },
        EndGives { header: "header", pinned: "a" }, EndGives { header: "header", pinned: "" },
        EndGives { header: "other", pinned: "a" },
        EndClamp(Scene { mounted: None, viewport: true, pinned: true, top: 9.0 }),
        EndClamp(Scene { mounted: Some("item"), viewport: false, pinned: false, top: 7.0 }),
        EndClamp(Scene { mounted: Some("item"), viewport: true, pinned: false, top: 9.0 }),
        EndClamp(Scene { mounted: Some("below"), viewport: true, pinned: true, top: 7.5 }),
        EndClamp(PINNED_PAST),
        FoldOpen { viewport: "a", mounted: Some("item"), end: 2 },
        FoldOpen { viewport: "a", mounted: Some("item"), end: 1 },
        FoldOpen { viewport: "a", mounted: None, end: 2 },
        FoldOpen { viewport: "b", mounted: Some("item"), end: 2 }];
    walk(INPUTS, &Old::default(), &Requests::default(), &mut Vec::new());
}

#[test]
fn stop_drops_only_the_target_viewports_reveals_and_keeps_holds() {
    let mut reqs = Requests::default();
    let anchor = |v: &str| Keep { path: "item".into(), viewport: v.into(), was: 7.0, virtual_row: None, hold: None, fallbacks: Vec::new(), explicit: true };
    reqs.step(Event::Arrive(Request::Capture(anchor("a"))));
    reqs.step(Event::Arrive(Request::Capture(anchor("b"))));
    reqs.step(Event::Place { first: true, scope: None, key: "r1", highlight: None, viewport: "a", center: true, detach: false, at_end: false, from: 0.0, to: 100.0 });
    reqs.step(Event::Place { first: true, scope: None, key: "r2", highlight: None, viewport: "b", center: true, detach: false, at_end: false, from: 0.0, to: 100.0 });

    reqs.step(Event::Stop { viewport: "missing" });
    assert_eq!(reqs.reveals().count(), 2);
    assert_eq!(reqs.keeps().count(), 2);

    reqs.step(Event::Stop { viewport: "a" });
    let reveals: Vec<&str> = reqs.reveals().map(|r| r.viewport.as_str()).collect();
    let keeps: Vec<&str> = reqs.keeps().map(|k| k.viewport.as_str()).collect();
    assert_eq!(reveals, vec!["b"], "only viewport a's reveal was dropped");
    assert_eq!(keeps, vec!["a", "b"], "keep_on_screen holds stay intact");
}

#[test]
fn release_pin_clears_at_end_and_marks_only_target_viewport_detached() {
    let mut reqs = Requests::default();
    reqs.step(Event::Place { first: true, scope: None, key: "r1", highlight: Some("m1"), viewport: "a", center: true, detach: false, at_end: true, from: 0.0, to: 100.0 });
    reqs.step(Event::Place { first: true, scope: None, key: "r2", highlight: None, viewport: "b", center: true, detach: false, at_end: true, from: 0.0, to: 100.0 });

    reqs.step(Event::ReleasePin { viewport: "a" });
    let a = reqs.reveals().find(|r| r.viewport == "a").expect("a stays registered");
    let b = reqs.reveals().find(|r| r.viewport == "b").expect("b stays registered");
    assert!(!a.at_end && a.detach, "viewport a reveal detached and at_end cleared");
    assert!(b.at_end && !b.detach, "viewport b reveal untouched");

    // Follow-up placement on detached viewport cannot re-enable at_end.
    reqs.step(Event::Place { first: false, scope: None, key: "r1", highlight: Some("m1"), viewport: "a", center: true, detach: false, at_end: true, from: 100.0, to: 100.0 });
    let a = reqs.reveals().find(|r| r.viewport == "a").unwrap();
    assert!(!a.at_end && a.detach, "follow-up place preserves detach");
}

#[test]
fn glide_reveal_state_machine_transitions_and_cancellations() {
    use super::super::reveal::{GLIDE_SETTLE_PASSES, ScrollReveal};

    let mut state = GlideRevealState::Idle;
    let id = NodeId(42);
    let reveal = ScrollReveal::center(Some("vp".into()), "r90".into(), true);

    // BeginApproach -> Approaching + Launch effect.
    let eff = step_glide_reveal(
        &mut state,
        GlideRevealEvent::BeginApproach {
            id,
            viewport: "root/vp".into(),
            reveal: reveal.clone(),
            detached: false,
            estimated_end: 2000.0,
        },
    );
    assert_eq!(eff, Effects::one(GlideRevealEffect::Launch { estimated_end: 2000.0, detached: false }));
    assert!(matches!(state, GlideRevealState::Approaching { estimated_end, detached: false, .. } if (estimated_end - 2000.0).abs() < 1e-6));

    // Tick outside overscan window stays Approaching with zero effects.
    let eff = step_glide_reveal(&mut state, GlideRevealEvent::Tick { offset: 1650.0, viewport_h: 200.0, gliding: true, frame: 1 });
    assert_eq!(eff, Effects::none());
    assert!(matches!(state, GlideRevealState::Approaching { .. }));

    // ReleasePin marks active glide reveal detached.
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::ReleasePin { viewport: "root/vp" });
    assert!(matches!(state, GlideRevealState::Approaching { detached: true, .. }));

    // Entering destination overscan window transitions Approaching -> SettlingExact + RefineExact.
    let eff = step_glide_reveal(&mut state, GlideRevealEvent::Tick { offset: 1820.0, viewport_h: 200.0, gliding: true, frame: 2 });
    assert_eq!(eff, Effects::one(GlideRevealEffect::RefineExact));
    assert!(matches!(state, GlideRevealState::SettlingExact { passes_left, detached: true, .. } if passes_left == GLIDE_SETTLE_PASSES));

    // Measured geometry shift retargets GlideTo and decrements passes_left.
    let eff = step_glide_reveal(
        &mut state,
        GlideRevealEvent::Refined {
            mounted: true,
            target_offset: 2060.0,
            current_offset: 1820.0,
            aim_offset: Some(2000.0),
            viewport_h: 200.0,
            gliding: true,
        },
    );
    assert_eq!(eff, Effects::one(GlideRevealEffect::Retarget { target_offset: 2060.0, detached: true }));
    assert!(matches!(state, GlideRevealState::SettlingExact { passes_left, .. } if passes_left == GLIDE_SETTLE_PASSES - 1));

    // Matching aim while gliding burns zero passes.
    let eff = step_glide_reveal(
        &mut state,
        GlideRevealEvent::Refined {
            mounted: true,
            target_offset: 2060.1,
            current_offset: 1950.0,
            aim_offset: Some(2060.0),
            viewport_h: 200.0,
            gliding: true,
        },
    );
    assert_eq!(eff, Effects::none());
    assert!(matches!(state, GlideRevealState::SettlingExact { passes_left, .. } if passes_left == GLIDE_SETTLE_PASSES - 1));

    // Landing on the measured offset returns to Idle.
    let eff = step_glide_reveal(
        &mut state,
        GlideRevealEvent::Refined {
            mounted: true,
            target_offset: 2060.0,
            current_offset: 2060.0,
            aim_offset: None,
            viewport_h: 200.0,
            gliding: false,
        },
    );
    assert_eq!(eff, Effects::none());
    assert_eq!(state, GlideRevealState::Idle);

    // BeginApproach clears unless_visible; shared passes_left decrements across SettlingExact -> Approaching
    // without resetting; ClampEstimate clamps estimated_end; NewTail updates key when not detached;
    // NoProgress terminates cleanly to Idle.
    let mut reveal_uv = reveal.clone();
    reveal_uv.unless_visible = true;
    let _ = step_glide_reveal(
        &mut state,
        GlideRevealEvent::BeginApproach {
            id,
            viewport: "root/vp".into(),
            reveal: reveal_uv,
            detached: false,
            estimated_end: 3000.0,
        },
    );
    assert!(matches!(&state, GlideRevealState::Approaching { reveal, passes_left, .. } if !reveal.unless_visible && *passes_left == GLIDE_SETTLE_PASSES));
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::ClampEstimate { max: 2500.0 });
    assert!(matches!(state, GlideRevealState::Approaching { estimated_end, .. } if (estimated_end - 2500.0).abs() < 1e-6));
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::NewTail { viewport: "root/vp", key: "r120" });
    assert!(matches!(&state, GlideRevealState::Approaching { reveal, .. } if reveal.key == "r120" && reveal.scope.is_none()));
    // Enter SettlingExact, then target shifts > viewport away -> re-approaches with decremented shared budget.
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::Tick { offset: 2400.0, viewport_h: 200.0, gliding: true, frame: 3 });
    let eff = step_glide_reveal(
        &mut state,
        GlideRevealEvent::Refined {
            mounted: false,
            target_offset: 3200.0,
            current_offset: 2400.0,
            aim_offset: Some(2500.0),
            viewport_h: 200.0,
            gliding: true,
        },
    );
    assert_eq!(eff, Effects::one(GlideRevealEffect::Retarget { target_offset: 3200.0, detached: false }));
    assert!(matches!(state, GlideRevealState::Approaching { passes_left, .. } if passes_left == GLIDE_SETTLE_PASSES - 1));
    // Re-entering SettlingExact preserves decremented passes_left (never resets).
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::Tick { offset: 3100.0, viewport_h: 200.0, gliding: false, frame: 4 });
    assert!(matches!(state, GlideRevealState::SettlingExact { passes_left, .. } if passes_left == GLIDE_SETTLE_PASSES - 1));
    // NoProgress terminates cleanly to Idle.
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::NoProgress);
    assert_eq!(state, GlideRevealState::Idle);

    // Stop on another viewport leaves active state alone; Cancel resets to Idle.
    let _ = step_glide_reveal(
        &mut state,
        GlideRevealEvent::BeginApproach {
            id,
            viewport: "root/vp".into(),
            reveal,
            detached: false,
            estimated_end: 2000.0,
        },
    );
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::Stop { viewport: "root/other" });
    assert!(matches!(state, GlideRevealState::Approaching { .. }));
    let _ = step_glide_reveal(&mut state, GlideRevealEvent::Cancel);
    assert_eq!(state, GlideRevealState::Idle);
}

#[test]
fn long_jump_animated_reveal_commits_once_on_frame_zero_and_lands_exact() {
    use std::borrow::Cow;
    use crate::el::{col, el, text};
    use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec};

    const DT: f64 = 1.0 / 60.0;

    fn list_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 200.0).child(
            col()
                .key("vp")
                .size(300.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(col().key("list").w_full().growth(GrowthSpec::default()).virtual_overscan(0.5, 0.25).virtual_rows(
                    120,
                    30.0, // estimate intentionally differs from actual 44/52pt heights
                    |_: &(), i| Cow::Owned(format!("r{i}")),
                    |_: &(), i| {
                        let h = if i.is_multiple_of(2) { 44.0 } else { 52.0 };
                        el().w_full().h(h).child(text(format!("row {i}")))
                    },
                )),
        )
    }

    let scroll_offset = |rt: &Runtime<()>| -> f64 {
        let i = rt.tree.nodes.iter().position(|n| n.named("vp")).expect("vp");
        rt.scroll.scrolls[&rt.tree.nodes[i].id].offset
    };

    let mut rt = Runtime::new((), list_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for _ in 0..8 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert_eq!(scroll_offset(&rt), 0.0);

    // 1. `unless_visible` on an already-mounted visible row does 0 commits and 0 movement.
    let commits0 = rt.stats.commits;
    rt.update_if(|_, tx| {
        tx.scroll_center_unless_visible_in("vp", "r1");
        false
    });
    rt.frame(DT);
    assert_eq!(rt.stats.commits, commits0, "unless_visible on mounted visible row must run 0 commits");
    assert_eq!(scroll_offset(&rt), 0.0, "unless_visible on mounted visible row must not move");
    assert!(rt.scroll.requests.glide_reveal().is_idle());

    // 2. Animated long-jump reveal to unmounted r90 (> GLIDE_REACH * viewport away):
    //    frame 0 runs at most 1 commit at the glide launch point without mounting r90.
    let commits1 = rt.stats.commits;
    rt.update_if(|_, tx| {
        tx.scroll_center_in("vp", "r90");
        false
    });
    let animating = rt.frame(DT);
    assert!(animating, "long-jump animated reveal must glide across frames");
    assert!(
        rt.stats.commits - commits1 <= 1,
        "frame 0 of long-jump animated reveal must run at most 1 commit, ran {}",
        rt.stats.commits - commits1
    );
    assert!(
        matches!(rt.scroll.requests.glide_reveal(), GlideRevealState::Approaching { .. }),
        "expected Approaching state after frame 0, got {:?}",
        rt.scroll.requests.glide_reveal()
    );
    assert!(
        !rt.tree.nodes.iter().any(|n| n.key.as_deref() == Some("r90")),
        "frame 0 must not mount destination row r90 before gliding into its window"
    );

    // Advance until glide finishes; r90 must mount and settle centred on its exact measured geometry.
    for _ in 0..360 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert!(
        rt.scroll.requests.glide_reveal().is_idle(),
        "glide reveal must return to Idle on landing, got {:?}",
        rt.scroll.requests.glide_reveal()
    );
    let r90 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r90") && !e.exiting)
        .expect("r90 must be mounted after glide lands");
    let r90_mid = r90.rect[1] + r90.rect[3] * 0.5;
    assert!(
        (r90_mid - 100.0).abs() < 1.5,
        "r90 must land centred at viewport midpoint 100.0, got {r90_mid} (rect={:?})",
        r90.rect
    );

    // 3. User wheel scroll input cancels Approaching cleanly without pulling back to target.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("vp", 0.0);
        false
    });
    rt.frame(DT);
    assert_eq!(scroll_offset(&rt), 0.0);

    rt.update_if(|_, tx| {
        tx.scroll_center_in("vp", "r90");
        false
    });
    rt.frame(DT);
    assert!(matches!(rt.scroll.requests.glide_reveal(), GlideRevealState::Approaching { .. }));
    let before_wheel = scroll_offset(&rt);

    rt.wheel(150.0, 100.0, 120.0);
    rt.frame(DT);
    assert!(
        rt.scroll.requests.glide_reveal().is_idle(),
        "user wheel scroll must cancel Approaching state, got {:?}",
        rt.scroll.requests.glide_reveal()
    );
    for _ in 0..120 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert!(
        scroll_offset(&rt) < before_wheel,
        "cancelled glide must stay where user scrolled ({} vs launch {})",
        scroll_offset(&rt),
        before_wheel
    );
}

#[test]
fn stick_bottom_long_jump_reveal_lands_handles_new_tail_and_repins() {
    use std::borrow::Cow;
    use crate::el::{GrowthSpec, col, el, text};
    use crate::{Cx, El, Env, Runtime, ScrollSpec};

    const DT: f64 = 1.0 / 60.0;

    fn chat_view(rows: &usize, _: &mut Cx<usize>) -> El {
        let count = *rows;
        col().size(300.0, 200.0).child(
            col()
                .key("chat")
                .size(300.0, 200.0)
                .scroll(ScrollSpec::stick_bottom())
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(0.5, 0.25)
                        .virtual_rows(
                            count,
                            30.0,
                            |_: &usize, i| Cow::Owned(format!("r{i}")),
                            |_: &usize, i| el().w_full().h(44.0).child(text(format!("msg {i}"))),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(100usize, chat_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Scroll to the top so we are unpinned and far from the tail.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("chat", 0.0);
        false
    });
    rt.frame(DT);
    assert_eq!(rt.scroll_pinned("chat"), Some(false));

    // Long-jump animated reveal to the last row (not detached): enters Approaching without
    // prematurely pinning mid-glide.
    rt.update_if(|_, tx| {
        tx.scroll_center_in("chat", "r99");
        false
    });
    rt.frame(DT);
    assert!(matches!(rt.scroll.requests.glide_reveal(), GlideRevealState::Approaching { .. }));
    assert_eq!(rt.scroll_pinned("chat"), Some(false), "must not pin prematurely while approaching");

    // Append a new tail row mid-glide and fire NewTail: GlideRevealState updates target key.
    let vp_path = rt.scroll.requests.glide_reveal().viewport().expect("active vp").to_owned();
    rt.update(|rows, _| *rows = 101);
    rt.scroll.requests.step(Event::NewTail { viewport: &vp_path, key: "r100" });
    assert_eq!(
        rt.scroll.requests.glide_reveal().reveal().map(|r| r.key.as_str()),
        Some("r100"),
        "NewTail must update active GlideRevealState target key"
    );

    for _ in 0..400 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert!(rt.scroll.requests.glide_reveal().is_idle(), "stick_bottom glide reveal must settle to Idle");
    assert_eq!(rt.scroll_pinned("chat"), Some(true), "stick_bottom long-jump reveal to tail must re-pin on landing");
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("r100") && !e.exiting),
        "new tail row r100 must be mounted after landing"
    );
}

#[test]
fn unrelated_viewport_wheel_keeps_approaching_and_touch_cancels_settling_without_snap_back() {
    use std::borrow::Cow;
    use crate::el::{col, el, row, text};
    use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec};

    const DT: f64 = 1.0 / 60.0;

    fn two_panes(_: &(), _: &mut Cx<()>) -> El {
        let pane = |name: &'static str| {
            col()
                .key(name)
                .size(150.0, 200.0)
                .scroll(ScrollSpec::default())
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .virtual_overscan(0.5, 0.25)
                        .virtual_rows(
                            120,
                            30.0,
                            |_: &(), i| Cow::Owned(format!("r{i}")),
                            move |_: &(), i| {
                                let h = if i.is_multiple_of(2) { 44.0 } else { 52.0 };
                                el().w_full().h(h).child(text(format!("{name} {i}")))
                            },
                        ),
                )
        };
        row().size(300.0, 200.0).child(pane("left")).child(pane("right"))
    }

    let offset_of = |rt: &Runtime<()>, name: &str| -> f64 {
        let i = rt.tree.nodes.iter().position(|n| n.named(name)).expect(name);
        rt.scroll.scrolls[&rt.tree.nodes[i].id].offset
    };

    let mut rt = Runtime::new((), two_panes, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Start long-jump glide reveal on `left`, then wheel on unrelated `right` pane.
    rt.update_if(|_, tx| {
        tx.scroll_center_in("left", "r90");
        false
    });
    rt.frame(DT);
    assert!(matches!(rt.scroll.requests.glide_reveal(), GlideRevealState::Approaching { .. }));

    rt.wheel(225.0, 100.0, -80.0);
    rt.frame(DT);
    assert!(
        !rt.scroll.requests.glide_reveal().is_idle(),
        "wheeling unrelated right pane must not cancel left's active GlideRevealState"
    );
    assert!(offset_of(&rt, "right") > 0.0, "right pane scrolled from wheel");

    for _ in 0..360 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert!(rt.scroll.requests.glide_reveal().is_idle());
    let left_r90 = rt
        .elements()
        .into_iter()
        .find(|e| e.path.contains("left") && e.key.as_deref() == Some("r90") && !e.exiting)
        .expect("left r90 must mount and settle even after right pane wheel");
    let mid = left_r90.rect[1] + left_r90.rect[3] * 0.5;
    assert!((mid - 100.0).abs() < 1.5, "left r90 centred at 100.0, got {mid}");

    // 2. Restart long-jump on `left`, advance until SettlingExact, then cancel via vertical touch pan
    //    and verify companion Reveal is also cleared so follow_keeps never snaps back.
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_to_y("left", 0.0);
        false
    });
    rt.frame(DT);
    rt.update_if(|_, tx| {
        tx.scroll_center_in("left", "r90");
        false
    });
    let mut entered_settling = false;
    for _ in 0..120 {
        rt.frame(DT);
        if matches!(rt.scroll.requests.glide_reveal(), GlideRevealState::SettlingExact { .. }) {
            entered_settling = true;
            break;
        }
    }
    assert!(entered_settling, "must enter SettlingExact while gliding to r90");

    let touched = rt.touch_scroll_start(75.0, 100.0);
    let (pan_id, horiz) = rt.touch_scroll_pan(75.0, 100.0, false, touched);
    assert!(!horiz);
    let pan_id = pan_id.expect("vertical touch pan on left");
    rt.touch_scroll_move(pan_id, 60.0);
    rt.touch_scroll_end(Some(pan_id), 0.0);
    rt.frame(DT);
    assert!(rt.scroll.requests.glide_reveal().is_idle(), "touch pan must cancel SettlingExact");
    assert!(
        rt.scroll.requests.reveals().all(|r| !r.viewport.ends_with("left")),
        "touch pan must also clear companion sticky::Reveal so follow_keeps cannot snap back"
    );
    let after_touch = offset_of(&rt, "left");
    for _ in 0..60 {
        if !rt.frame(DT) {
            break;
        }
    }
    assert!(
        (offset_of(&rt, "left") - after_touch).abs() < 2.0,
        "left viewport must stay where touch dragged it ({after_touch} -> {})",
        offset_of(&rt, "left")
    );
}

#[test]
fn gross_under_and_over_estimation_converge_to_exact_measured_row() {
    use std::borrow::Cow;
    use crate::el::{col, el, text};
    use crate::{Cx, Env, GrowthSpec, Runtime, ScrollSpec};

    const DT: f64 = 1.0 / 60.0;

    for (label, estimate, actual) in [("under-est", 16.0f32, 64.0f32), ("over-est", 120.0f32, 24.0f32)] {
        let mut rt = Runtime::new(
            (estimate, actual),
            |&(est, act): &(f32, f32), _: &mut Cx<(f32, f32)>| {
                col().size(300.0, 200.0).child(
                    col()
                        .key("vp")
                        .size(300.0, 200.0)
                        .scroll(ScrollSpec::default())
                        .child(
                            col()
                                .key("list")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.5, 0.25)
                                .virtual_rows(
                                    80,
                                    est,
                                    |_: &(f32, f32), i| Cow::Owned(format!("r{i}")),
                                    move |_: &(f32, f32), i| el().w_full().h(act).child(text(format!("r {i}"))),
                                ),
                        ),
                )
            },
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..8 {
            if !rt.frame(DT) {
                break;
            }
        }
        let commits0 = rt.stats.commits;
        rt.update_if(|_, tx| {
            tx.scroll_center_in("vp", "r60");
            false
        });
        rt.frame(DT);
        assert!(rt.stats.commits - commits0 <= 1, "{label}: frame 0 must run at most 1 commit");

        for _ in 0..480 {
            if !rt.frame(DT) {
                break;
            }
        }
        assert!(rt.scroll.requests.glide_reveal().is_idle(), "{label}: must converge to Idle without stranding");
        let r60 = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("r60") && !e.exiting)
            .unwrap_or_else(|| panic!("{label}: r60 must be mounted after landing"));
        let mid = r60.rect[1] + r60.rect[3] * 0.5;
        assert!(
            (mid - 100.0).abs() < 1.5,
            "{label}: r60 must land centred at 100.0, got {mid} (rect={:?})",
            r60.rect
        );
    }
}

#[test]
fn cancel_viewport_already_visible_reveal_and_caret_follow_preserve_sibling_holds_and_coast() {
    use crate::el::{ScrollSpec, col, el, row, text_input};
    use crate::runtime::scroll::mode::{Hand, ScrollMode};
    use crate::runtime::{Env, Runtime};
    use crate::{Cx, El, Key, KeyEvent, TextEdit, TextStyle};

    let mut reqs = Requests::default();
    let anchor = |v: &str| Keep {
        path: "item".into(),
        viewport: v.into(),
        was: 5.0,
        virtual_row: None,
        hold: None,
        fallbacks: Vec::new(),
        explicit: true,
    };
    reqs.step(Event::Arrive(Request::Capture(anchor("left"))));
    reqs.step(Event::Arrive(Request::Capture(anchor("right"))));
    reqs.step(Event::CancelViewport { viewport: "right" });
    let remaining: Vec<&str> = reqs.keeps().map(|k| k.viewport.as_str()).collect();
    assert_eq!(remaining, vec!["left"]);

    struct Dual {
        edit: TextEdit,
        lead_h: f32,
    }
    fn dual_view(s: &Dual, _: &mut Cx<Dual>) -> El {
        let left = col()
            .key("left")
            .size(160.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("l_lead").size(160.0, s.lead_h).motion(crate::Spring::new(0.4, 0.0)))
            .children((1..12).map(|k| el().key(format!("l{k}")).size(160.0, 40.0)));
        let right = col()
            .key("right")
            .size(160.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().key("r0").size(160.0, s.lead_h).motion(crate::Spring::new(0.4, 0.0)))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .w_full()
                    .on_edit(|s: &mut Dual| &mut s.edit),
            )
            .child(el().key("r_tail").size(160.0, 400.0));
        row().size(320.0, 120.0).child(left).child(right)
    }

    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    let mut rt = Runtime::new(Dual { edit, lead_h: 40.0 }, dual_view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Start an in-flight subtree resize in both viewports so `finish_keeps` retains active holds.
    rt.update(|s, _| s.lead_h = 64.0);
    rt.frame(1.0 / 120.0);

    let left_idx = rt.core().scroll_viewport("left").unwrap();
    let left_id = rt.tree.nodes[left_idx].id;
    let left_path = rt.tree.nodes[left_idx].path.to_string();
    let right_idx = rt.core().scroll_viewport("right").unwrap();
    let right_path = rt.tree.nodes[right_idx].path.to_string();

    {
        let st = rt.scroll.scrolls.get_mut(&left_id).unwrap();
        st.offset = 80.0;
        st.mode = ScrollMode::Momentum { v: 240.0, hand: Hand::default() };
    }
    rt.scroll.requests.step(Event::Arrive(Request::Capture(anchor(&left_path))));
    rt.scroll.requests.step(Event::Arrive(Request::Capture(anchor(&right_path))));

    rt.update(|_, tx| {
        tx.scroll_center_unless_visible_in("left", "l3");
    });
    rt.frame(1.0 / 120.0);
    assert!(
        matches!(rt.scroll.scrolls[&left_id].mode, ScrollMode::Momentum { v, .. } if v > 200.0),
        "already-visible unless_visible reveal must not halt active momentum coast: {:?}",
        rt.scroll.scrolls[&left_id].mode
    );
    assert_eq!(rt.scroll.requests.keeps().count(), 2, "already-visible reveal must not drop holds");

    rt.key(KeyEvent { key: Key::Text("!".into()), mods: crate::Mods::default() });
    rt.frame(1.0 / 120.0);
    let kept_viewports: Vec<&str> = rt.scroll.requests.keeps().map(|k| k.viewport.as_str()).collect();
    assert_eq!(
        kept_viewports,
        vec![left_path.as_str()],
        "caret-follow in right viewport must preserve left viewport's hold"
    );
}

#[test]
fn capture_anchor_keeps_scopes_to_pending_retained_regions() {
    use crate::el::{ScrollSpec, col, el, row};
    use crate::runtime::{Env, Runtime};
    use crate::{Color, Cx, El, RetainedRegion};

    struct ScopeState {
        tick: u32,
        dirty_inner: RetainedRegion,
        dirty_outer: RetainedRegion,
        clean_ext: RetainedRegion,
    }

    fn rows(prefix: &str) -> El {
        col().w_full().children((0..12usize).map(|i| {
            el().key(format!("{prefix}-{i}")).size(100.0, 30.0).fill(Color::WHITE)
        }))
    }

    fn view(s: &ScopeState, _: &mut Cx<ScopeState>) -> El {
        let vp_enclosing = col()
            .key("vp-enclosing")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_anchor()
            .child(
                col()
                    .w_full()
                    .child(rows("enc"))
                    .child(
                        s.dirty_inner
                            .view("dirty-inner", |s: &ScopeState, _| {
                                let c = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
                                el().key("di-box").size(100.0, 30.0).fill(c)
                            })
                            .size(100.0, 30.0),
                    ),
            );
        let dirty_outer = s
            .dirty_outer
            .view("dirty-outer", |s: &ScopeState, _| {
                let c = if s.tick % 2 == 0 { Color::WHITE } else { Color::BLACK };
                col()
                    .key("vp-descendant")
                    .w_full()
                    .h_full()
                    .scroll(ScrollSpec::default())
                    .scroll_anchor()
                    .child(rows("desc").child(el().key("do-box").size(100.0, 30.0).fill(c)))
            })
            .size(100.0, 100.0);
        // Shares the "dirty-outer" string prefix without a '/' segment boundary.
        let prefix_sibling = col()
            .key("dirty-outer-2")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_anchor()
            .child(rows("pref"));
        let vp_ext = col()
            .key("vp-ext")
            .size(100.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_anchor()
            .child(
                col().w_full().child(rows("ext")).child(
                    s.clean_ext
                        .view("clean-ext", |_: &ScopeState, _| {
                            el().key("ce-box").size(100.0, 30.0).fill(Color::WHITE)
                        })
                        .size(100.0, 30.0),
                ),
            );
        row()
            .key("root")
            .size(440.0, 120.0)
            .child(vp_enclosing)
            .child(dirty_outer)
            .child(prefix_sibling)
            .child(vp_ext)
    }

    let mut rt = Runtime::new(
        ScopeState {
            tick: 0,
            dirty_inner: RetainedRegion::new(),
            dirty_outer: RetainedRegion::new(),
            clean_ext: RetainedRegion::new(),
        },
        view,
        (440.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| {
        for k in ["vp-enclosing", "vp-descendant", "dirty-outer-2", "vp-ext"] {
            tx.scroll_to_instant(k, 0.0, 60.0);
        }
    });
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    rt.core_mut().scroll.requests.step(Event::Cancel);

    rt.update_retained(|s, tx| {
        s.tick = 1;
        tx.instant();
        s.dirty_inner.invalidate();
        s.dirty_outer.invalidate();
    });
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), true);
    let mut scoped: Vec<String> = rt
        .core()
        .scroll
        .requests
        .keeps()
        .map(|k| k.viewport.as_str().to_owned())
        .collect();
    scoped.sort();
    assert_eq!(scoped, vec!["root/dirty-outer/vp-descendant", "root/vp-enclosing"]);
    for k in rt.core().scroll.requests.keeps() {
        let vi = rt.core().tree.index_of_path(k.viewport.as_str()).unwrap();
        assert_eq!(k.viewport.ptr_addr(), rt.core().tree.nodes[vi].path.ptr_addr());
    }

    rt.core_mut().scroll.requests.step(Event::Cancel);
    rt.core_mut().capture_keeps_scoped(&mut Tx::default(), false);
    assert_eq!(rt.core().scroll.requests.keeps().count(), 4);
    rt.core_mut().scroll.requests.step(Event::Cancel);

    rt.frame(1.0 / 60.0);
    assert_eq!(rt.retained_stats().splices, 1);
    assert_eq!(rt.retained_stats().fallbacks, 0);
}
