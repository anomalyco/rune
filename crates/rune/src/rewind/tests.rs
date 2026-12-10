use super::*;
use crate::edit::{Key, KeyEvent};
use crate::{Cx, El, Env, Mods, Runtime, Tx, el};

struct S {
    y: f32,
    rewind: Rewind,
    scrub: Scrub,
    sent: Vec<Sent>,
    /// Where the scrubber's stage sits in the window.
    inset: f32,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let app = el().size(400.0, 300.0)
        .child(el().key("title").absolute(10.0, s.y).size(100.0, 20.0).fill(crate::Color::WHITE))
        .child(el().key("still").absolute(200.0, 200.0).size(40.0, 40.0).fill(crate::Color::WHITE));
    el().size(400.0, 300.0)
        .child(app.time_scale(if s.scrub.is_open() { 0.0 } else { 1.0 }))
        .child(el().absolute(s.inset, s.inset).size(400.0 - s.inset, 300.0 - s.inset)
            .child(s.scrub.view(|s: &mut S| &mut s.scrub, |s: &mut S, sent: Sent, _: &mut Tx| s.sent.push(sent))))
}

fn app(rewind: Rewind) -> Runtime<S> {
    let state = S { y: 0.0, rewind, scrub: Scrub::default(), sent: Vec::new(), inset: 0.0 };
    let mut rt = Runtime::new(state, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn record(rt: &mut Runtime<S>) {
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
}

/// Moves the title to `y` at once.
fn jump(rt: &mut Runtime<S>, y: f32) {
    rt.update(|s, tx| { s.y = y; tx.instant(); });
}

fn frames(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n { rt.frame(1.0 / 60.0); }
}

fn press(key: Key, shift: bool) -> KeyEvent {
    KeyEvent { key, mods: Mods { shift, ..Mods::default() } }
}

#[test]
fn nothing_records_or_allocates_until_a_recorder_is_attached() {
    let mut rt = app(Rewind::new());
    frames(&mut rt, 5);
    assert!(rt.rewind().is_none());
    assert_eq!(rt.state.rewind.frames(), 0);
    let before = crate::tooling::test_alloc::allocs();
    for _ in 0..100 { rt.record_rewind(); }
    assert_eq!(crate::tooling::test_alloc::allocs(), before, "an unattached recorder costs a branch");
}

#[test]
fn a_poll_can_attach_the_recorder() {
    let mut rt = app(Rewind::new());
    rt.poll = Some(|s, _, tx| { if s.y == 0.0 { s.y = 1.0; tx.record_rewind(Some(&s.rewind)); true } else { false } });
    frames(&mut rt, 3);
    assert!(rt.rewind().is_some());
    assert!(rt.state.rewind.frames() > 0);
}

#[test]
fn records_each_frame_and_stops_when_detached() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 9);
    let n = rt.state.rewind.frames();
    assert!(n >= 10, "{n} frames");
    rt.update(|_, tx| tx.record_rewind(None));
    frames(&mut rt, 5);
    assert_eq!(rt.state.rewind.frames(), n, "nothing records once detached");
}

#[test]
fn the_ring_keeps_only_its_window_and_rebuilds_old_frames() {
    let mut rt = app(Rewind::new().seconds(1.0));
    record(&mut rt);
    frames(&mut rt, 30);
    jump(&mut rt, 40.0);
    frames(&mut rt, 300);
    let held = rt.state.rewind.frames();
    assert!((59..=62).contains(&held), "a second at 60 Hz, held {held}");
    // The frames that put both elements on screen are long gone; the base still has them.
    let clip = rt.state.rewind.freeze();
    let first = clip.frame(0);
    assert_eq!(first.len(), 2, "{first:?}");
    let title = first.iter().find(|(id, _)| clip.name(*id) == "title").unwrap().1;
    assert_eq!(title.rect, [10.0, 40.0, 100.0, 20.0]);
}

#[test]
fn the_ring_stays_within_its_byte_budget() {
    let budget = 4096;
    let mut rt = app(Rewind::new().max_bytes(budget));
    record(&mut rt);
    for k in 0..400 { jump(&mut rt, (k % 50) as f32); rt.frame(1.0 / 60.0); }
    assert!(rt.state.rewind.bytes() <= budget, "{} bytes", rt.state.rewind.bytes());
    assert!(rt.state.rewind.frames() > 10);
}

#[test]
fn a_one_frame_jump_is_found_and_labelled() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 10);
    jump(&mut rt, 7.5);
    frames(&mut rt, 10);
    let clip = rt.state.rewind.freeze();
    let k = (0..clip.len()).find(|&k| clip.has_jump(k)).expect("a jump");
    let changes = clip.changes(k);
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(changes[0].jump);
    assert_eq!(changes[0].label(), "title ↓7.5 pt");
    assert!((clip.activity(k) - 7.5).abs() < 0.01);
    assert_eq!(clip.activity(k + 1), 0.0, "nothing moves after");
    let path = clip.path(changes[0].id, 0..clip.len());
    assert_eq!(path.first().unwrap().1.rect[1], 0.0);
    assert_eq!(path.last().unwrap().1.rect[1], 7.5);
}

#[test]
fn a_one_frame_blip_out_and_back_is_a_jump() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 10);
    jump(&mut rt, 9.0);
    rt.frame(1.0 / 60.0);
    jump(&mut rt, 0.0);
    frames(&mut rt, 10);
    let clip = rt.state.rewind.freeze();
    let jumps: Vec<usize> = (0..clip.len()).filter(|&k| clip.has_jump(k)).collect();
    assert_eq!(jumps.len(), 1, "only the frame it went out in: {jumps:?}");
    assert_eq!(clip.changes(jumps[0])[0].label(), "title ↓9.0 pt");
}

#[test]
fn smooth_motion_is_not_a_jump() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    for k in 1..=30 { jump(&mut rt, k as f32 * 3.0); rt.frame(1.0 / 60.0); }
    let clip = rt.state.rewind.freeze();
    assert!((0..clip.len()).all(|k| !clip.has_jump(k)));
    assert!((0..clip.len()).filter(|&k| clip.activity(k) > 0.0).count() >= 29);
}

#[test]
fn freezing_pauses_recording_and_the_keys_step_select_and_resume() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 10);
    jump(&mut rt, 20.0);
    frames(&mut rt, 10);
    let rewind = rt.state.rewind.clone();
    rt.state.scrub.open(&rewind);
    let scrub = &mut rt.state.scrub;
    assert!(scrub.is_open() && rewind.is_paused());
    let held = rewind.frames();
    let clip = scrub.clip().unwrap().clone();
    // It opens on the last frame anything moved in: the jump.
    let k = scrub.frame();
    assert!(clip.has_jump(k));
    assert!(matches!(scrub.key(&press(Key::Left, false)), Keyed::Handled));
    assert_eq!(scrub.frame(), k - 1);
    scrub.key(&press(Key::Right, true));
    scrub.key(&press(Key::Right, true));
    assert_eq!(scrub.selection(), k - 1..k + 2);
    let Keyed::Send(sent) = scrub.key(&press(Key::Enter, false)) else { panic!("Return sends") };
    assert_eq!(sent.frames(), k - 1..k + 2);
    frames(&mut rt, 5);
    assert_eq!(rewind.frames(), held, "nothing records while frozen");
    assert!(matches!(rt.state.scrub.key(&press(Key::Escape, false)), Keyed::Closed));
    assert!(!rt.state.scrub.is_open() && !rewind.is_paused());
    frames(&mut rt, 5);
    assert_eq!(rewind.frames(), held + 5);
}

#[test]
fn the_scrubber_draws_the_moved_element_and_sends_from_its_button() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 5);
    jump(&mut rt, 30.0);
    frames(&mut rt, 5);
    rt.update(|s, _| { let r = s.rewind.clone(); s.scrub.open(&r); s.scrub.set_note("title jumps"); });
    rt.frame(1.0 / 60.0);
    let els = rt.elements();
    let find = |key: &str| els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("no {key}")).rect;
    let id = rt.state.scrub.clip().unwrap().changes(rt.state.scrub.frame())[0].id;
    assert_eq!(find(&format!("rewind-box-{id}")), [10.0, 30.0, 100.0, 20.0]);
    assert_eq!(find(&format!("rewind-was-{id}")), [10.0, 0.0, 100.0, 20.0]);
    assert!(els.iter().any(|e| e.key.as_deref().is_some_and(|k| k.starts_with("rewind-bin-"))), "the track lights up");
    let (x, y) = rt.find("rewind-send").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.sent.len(), 1, "send at {x},{y}: {:?}", rt.elements().iter().filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("rewind-"))).map(|e| (e.key.clone(), e.rect)).collect::<Vec<_>>());
    assert_eq!(rt.state.sent[0].note(), "title jumps");
}

#[test]
fn a_scrubber_on_an_inset_stage_still_outlines_where_the_window_drew() {
    let mut rt = app(Rewind::new());
    rt.update(|s, tx| { s.inset = 50.0; tx.instant(); });
    record(&mut rt);
    frames(&mut rt, 5);
    jump(&mut rt, 30.0);
    frames(&mut rt, 5);
    rt.update(|s, _| { let r = s.rewind.clone(); s.scrub.open(&r); });
    frames(&mut rt, 2);
    let id = rt.state.scrub.clip().unwrap().changes(rt.state.scrub.frame())[0].id;
    let rect = rt.elements().iter().find(|e| e.key.as_deref() == Some(&format!("rewind-box-{id}"))).unwrap().rect;
    assert_eq!(rect, [10.0, 30.0, 100.0, 20.0]);
    let bar = rt.elements().iter().find(|e| e.key.as_deref() == Some("rewind-bar")).map(|e| e.rect);
    assert!(bar.is_none_or(|b| b[0] >= 50.0), "the bar stays on the stage: {bar:?}");
}

#[test]
fn a_bundle_holds_a_trace_a_contact_sheet_and_a_summary() {
    let mut rt = app(Rewind::new());
    record(&mut rt);
    frames(&mut rt, 10);
    jump(&mut rt, 7.5);
    frames(&mut rt, 10);
    let clip = rt.state.rewind.freeze();
    let dir = std::env::temp_dir().join(format!("rune-rewind-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let bundle = clip.write_bundle(&dir, 0..clip.len(), "the title hops").unwrap();
    let trace = std::fs::read_to_string(dir.join("trace.jsonl")).unwrap();
    let mut lines = trace.lines();
    assert!(lines.next().unwrap().contains(r#""type":"header""#));
    let first = lines.next().unwrap();
    assert!(first.contains(r#""nm":"title""#) && first.contains(r#""nm":"still""#), "{first}");
    assert_eq!(trace.lines().count(), clip.len() + 1);
    assert!(trace.contains(",10,7.5,100,20,1,0,0]"), "the jump frame: {trace}");
    let png = std::fs::read(dir.join("contact.png")).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let summary = std::fs::read_to_string(dir.join("summary.md")).unwrap();
    assert_eq!(summary, bundle.summary());
    assert!(summary.contains("> the title hops"));
    assert!(summary.contains("## Jumps") && summary.contains("title ↓7.5 pt"), "{summary}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Opening the scrubber over another recorder resumes the one it froze before; showing a saved
/// clip keeps the frozen one until the scrubber closes.
#[test]
fn opening_over_an_open_scrubber_resumes_the_recorder_it_froze() {
    let (first, second) = (Rewind::new(), Rewind::new());
    let mut scrub = Scrub::default();
    scrub.open(&first);
    scrub.open(&second);
    assert!(!first.is_paused(), "the first recorder records again");
    assert!(second.is_paused());
    scrub.show(first.freeze());
    first.resume();
    assert!(second.is_paused(), "a story over it keeps it frozen");
    scrub.close();
    assert!(!scrub.is_open() && !second.is_paused());
    // Reopening the same recorder leaves it frozen.
    scrub.open(&first);
    scrub.open(&first);
    assert!(first.is_paused());
    scrub.close();
    assert!(!first.is_paused());
}

#[test]
fn tape_scrubs_interned_name_when_node_transitions_to_secure() {
    let q = tape::quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    let mut t = tape::Tape::new(60.0, 1 << 20);

    // Frame 1: intern static, dynamic, and empty-static non-secure nodes.
    t.begin(0.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("password_input"), || unreachable!());
    t.sample_tagged(2, q, false, None, || "secret-dynamic-key".to_owned());
    t.sample_tagged(3, q, false, Some(""), || unreachable!());
    t.sample_tagged(4, q, false, Some("stays_public"), || unreachable!());
    t.end();

    assert_eq!(t.names[0], "password_input");
    assert!(t.static_names[0]);
    assert_eq!(t.names[1], "secret-dynamic-key");
    assert!(!t.static_names[1]);
    assert_eq!(t.names[2], "");
    assert!(t.static_names[2]);
    assert_eq!(t.omitted_dynamic_names, 0);

    // Frame 2: nodes 1, 2, and 3 transition to secure (unchanged q emits no delta words).
    let bytes_before = t.bytes();
    t.begin(1.0 / 60.0, (400.0, 300.0));
    t.sample_tagged(1, q, true, Some("password_input"), || panic!("must not evaluate dynamic_name"));
    t.sample_tagged(2, q, true, None, || panic!("must not evaluate dynamic_name"));
    t.sample_tagged(3, q, true, Some(""), || panic!("must not evaluate dynamic_name"));
    t.sample_tagged(4, q, false, Some("stays_public"), || unreachable!());

    let expected_dropped = "password_input".len() + "secret-dynamic-key".len();
    assert_eq!(t.bytes(), bytes_before - expected_dropped);
    assert_eq!(t.names[0], "");
    assert_eq!(t.names[0].capacity(), 0);
    assert!(!t.static_names[0]);
    assert_eq!(t.names[1], "");
    assert_eq!(t.names[1].capacity(), 0);
    assert!(!t.static_names[1]);
    assert_eq!(t.names[2], "");
    assert!(!t.static_names[2]);
    assert_eq!(t.names[3], "stays_public");
    assert!(t.static_names[3]);
    // Only the two non-empty cleared names increment omitted_dynamic_names.
    assert_eq!(t.omitted_dynamic_names, 2);
    t.end();

    // Frame 3: staying secure does not double-count omitted_dynamic_names or underflow name_bytes.
    let bytes_f3 = t.bytes();
    t.begin(2.0 / 60.0, (400.0, 300.0));
    t.sample_tagged(1, q, true, Some("password_input"), || panic!("must not evaluate dynamic_name"));
    t.sample_tagged(2, q, true, None, || panic!("must not evaluate dynamic_name"));
    assert_eq!(t.bytes(), bytes_f3);
    assert_eq!(t.omitted_dynamic_names, 2);
    t.end();

    // Frame 4: transitioning back to non-secure keeps the interned slot anonymous.
    t.begin(3.0 / 60.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("password_input"), || panic!("must not evaluate dynamic_name"));
    assert_eq!(t.names[0], "");
    assert!(!t.static_names[0]);
    assert_eq!(t.omitted_dynamic_names, 2);
    // Same-frame transition from non-secure to secure still scrubs despite duplicate serial.
    t.sample_tagged(5, q, false, Some("same_frame_secret"), || unreachable!());
    assert_eq!(t.names[4], "same_frame_secret");
    t.sample_tagged(5, q, true, Some("same_frame_secret"), || panic!("must not evaluate dynamic_name"));
    assert_eq!(t.names[4], "");
    assert!(!t.static_names[4]);
    assert_eq!(t.omitted_dynamic_names, 3);
    t.end();

    // Direct scrub_node_name clears unseen nodes and ignores unknown IDs.
    let bytes_before_direct = t.bytes();
    t.scrub_node_name(4);
    t.scrub_node_name(999);
    assert_eq!(t.names[3], "");
    assert!(!t.static_names[3]);
    assert_eq!(t.bytes(), bytes_before_direct - "stays_public".len());
    assert_eq!(t.omitted_dynamic_names, 4);
}

#[test]
fn tape_secure_transition_does_not_double_count_privacy_safe_anonymous_node() {
    let q = tape::quantize([0.0, 0.0, 50.0, 20.0], 1.0);
    let mut t = tape::Tape::new(60.0, 1 << 20);
    t.privacy_safe = true;

    t.begin(0.0, (200.0, 200.0));
    t.sample_tagged(10, q, false, None, || panic!("privacy_safe must not call dynamic_name"));
    t.end();
    assert_eq!(t.names[0], "");
    assert_eq!(t.omitted_dynamic_names, 1);

    t.begin(1.0 / 60.0, (200.0, 200.0));
    t.sample_tagged(10, q, true, None, || panic!("secure must not call dynamic_name"));
    t.end();
    assert_eq!(t.names[0], "");
    assert!(!t.static_names[0]);
    assert_eq!(t.omitted_dynamic_names, 1);
}

#[test]
fn runtime_rewind_scrubs_name_when_element_toggles_secure() {
    struct ToggleState {
        secure: bool,
        rewind: Rewind,
    }
    fn toggle_view(s: &ToggleState, _: &mut Cx<ToggleState>) -> El {
        let mut traced = crate::text("token")
            .key("toggle-traced-key")
            .trace_name("toggle_secret_trace")
            .size(100.0, 20.0);
        let mut keyed = crate::text("token")
            .key("toggle-dynamic-secret-key")
            .size(100.0, 20.0);
        if s.secure {
            traced = traced.secure();
            keyed = keyed.secure();
        }
        crate::col()
            .size(300.0, 200.0)
            .child(traced)
            .child(keyed)
    }

    let state = ToggleState { secure: false, rewind: Rewind::new() };
    let mut rt = Runtime::new(state, toggle_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);

    let before = rt.state.rewind.snapshot_clip();
    let traced_id = (0..before.names.len() as u32)
        .find(|&id| before.name(id) == "toggle_secret_trace")
        .expect("static trace_name interned while non-secure");
    let keyed_id = (0..before.names.len() as u32)
        .find(|&id| before.name(id) == "toggle-dynamic-secret-key")
        .expect("dynamic key interned while non-secure");
    let traced_node = before.node_id(traced_id);
    let keyed_node = before.node_id(keyed_id);
    assert!(before.is_static_name(traced_id));

    rt.update(|s, tx| {
        s.secure = true;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);

    let after = rt.state.rewind.freeze();
    assert_eq!(after.node_id(traced_id), traced_node);
    assert_eq!(after.node_id(keyed_id), keyed_node);
    assert_eq!(after.name(traced_id), "");
    assert!(!after.is_static_name(traced_id));
    assert_eq!(after.name(keyed_id), "");
    assert!(!after.is_static_name(keyed_id));
    assert!(after.names.iter().all(|n| !n.contains("toggle_secret_trace") && !n.contains("toggle-dynamic-secret-key")));
}

#[test]
fn tape_record_unchanged_matches_full_recording_bit_for_bit() {
    let vp = (400.0, 300.0);
    let q1 = tape::quantize([10.0, 20.0, 100.0, 24.0], 1.0);
    let q2 = tape::quantize([200.0, 80.0, 40.0, 40.0], 0.75);
    let q1_moved = tape::quantize([10.0, 64.0, 100.0, 24.0], 0.5);
    let q3 = tape::quantize([40.0, 120.0, 60.0, 16.0], 1.0);

    let mut fast = tape::Tape::new(1.0, 1 << 20);
    let mut full = tape::Tape::new(1.0, 1 << 20);

    // Frame 0 must run a full sample pass before `record_unchanged` is allowed.
    assert!(!fast.can_record_unchanged());
    assert!(!fast.record_unchanged(0.0, vp));
    assert_eq!(fast.frames.len(), 0);

    // Frame 0: initial snapshot on both tapes.
    for t in [&mut fast, &mut full] {
        t.begin(0.0, vp);
        t.sample_tagged(1, q1, false, Some("title"), || unreachable!());
        t.sample_tagged(2, q2, false, None, || "badge".to_owned());
        t.end();
    }
    assert!(fast.can_record_unchanged());

    // Frames 1..=90 (> 1.0 s window, exercising eviction into `base` on unchanged frames).
    for step in 1..=90u32 {
        let now = f64::from(step) / 60.0;
        assert!(fast.record_unchanged(now, vp));

        full.begin(now, vp);
        full.sample_tagged(1, q1, false, Some("title"), || unreachable!());
        full.sample_tagged(2, q2, false, None, || "badge".to_owned());
        full.end();
    }

    // Frame 91: node 1 moves + fades, node 2 disappears, node 3 appears.
    let t_move = 91.0 / 60.0;
    for t in [&mut fast, &mut full] {
        t.begin(t_move, vp);
        t.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
        t.sample_tagged(3, q3, false, Some("toast"), || unreachable!());
        t.end();
    }

    // Frames 92..=105: more unchanged frames after the transition.
    for step in 92..=105u32 {
        let now = f64::from(step) / 60.0;
        assert!(fast.record_unchanged(now, vp));

        full.begin(now, vp);
        full.sample_tagged(1, q1_moved, false, Some("title"), || unreachable!());
        full.sample_tagged(3, q3, false, Some("toast"), || unreachable!());
        full.end();
    }

    assert_eq!(fast.evicted_frames, full.evicted_frames);
    let clip_fast = Clip::from_tape(&fast);
    let clip_full = Clip::from_tape(&full);
    assert_eq!(clip_fast.len(), clip_full.len());
    assert_eq!(clip_fast.raw_times(), clip_full.raw_times());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_full.frame(k), "frame {k} elements differ");
        assert_eq!(clip_fast.changes(k), clip_full.changes(k), "frame {k} changes differ");
        assert_eq!(clip_fast.frame_words(k), clip_full.frame_words(k), "frame {k} words differ");
        assert_eq!(clip_fast.activity(k), clip_full.activity(k), "frame {k} activity differs");
    }

    // Paused tape ignores unchanged frames; resuming forces one resync pass.
    let len_before = fast.frames.len();
    fast.paused = true;
    fast.needs_resync = true;
    assert!(fast.can_record_unchanged());
    assert!(fast.record_unchanged(2.0, vp));
    assert_eq!(fast.frames.len(), len_before);
    fast.paused = false;
    assert!(!fast.can_record_unchanged());
    assert!(!fast.record_unchanged(2.05, vp));
}

#[test]
fn idle_paint_skips_full_build_with_rewind_attached_and_matches_full_clip() {
    use crate::el::PassiveShapeMode;
    use crate::runtime::RuntimeCore;

    struct IdleState {
        y: f32,
        rewind: Rewind,
    }
    fn idle_view(s: &IdleState, _: &mut Cx<IdleState>) -> El {
        el().size(320.0, 200.0)
            .child(el().key("title").absolute(12.0, s.y).size(100.0, 20.0).fill(crate::Color::WHITE))
            .child(el().trace_name("badge").absolute(180.0, 40.0).size(32.0, 32.0).fill(crate::Color::WHITE))
    }

    let make = || {
        let mut rt = Runtime::new(
            IdleState { y: 0.0, rewind: Rewind::new() },
            idle_view,
            (320.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.frame(1.0 / 60.0);
        rt
    };

    let (mut fast, mut full) = (make(), make());
    assert_eq!(fast.state.rewind.frames(), 1, "frame 0 populates rewind snapshot");
    let paints_after_f0 = fast.core().paint_count();

    // 10 quiet timer frames under `PassiveShapeMode::Hold` skip `build()` while recording unchanged frames.
    for _ in 0..10 {
        let anim = RuntimeCore::with_passive_shape_mode_in(
            &mut fast,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(1.0 / 60.0),
        );
        assert!(!anim);
        full.frame(1.0 / 60.0);
    }
    assert_eq!(
        fast.core().paint_count(),
        paints_after_f0,
        "idle_paint must skip full paint on quiet frames with Rewind attached"
    );
    assert_eq!(fast.state.rewind.frames(), 11);
    assert_eq!(full.state.rewind.frames(), 11);

    // State mutation repaints and records exact movement, then quiet frames skip again.
    for r in [&mut fast, &mut full] {
        r.update(|s, tx| {
            s.y = 48.0;
            tx.instant();
        });
        r.frame(1.0 / 60.0);
    }
    let paints_after_move = fast.core().paint_count();
    for _ in 0..5 {
        RuntimeCore::with_passive_shape_mode_in(
            &mut fast,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(1.0 / 60.0),
        );
        full.frame(1.0 / 60.0);
    }
    assert_eq!(fast.core().paint_count(), paints_after_move);

    // Pausing, mutating while paused, and resuming must resync on the first quiet frame.
    let _ = fast.state.rewind.freeze();
    let _ = full.state.rewind.freeze();
    for r in [&mut fast, &mut full] {
        r.update(|s, tx| {
            s.y = 84.0;
            tx.instant();
        });
        r.frame(1.0 / 60.0);
    }
    fast.state.rewind.resume();
    full.state.rewind.resume();
    let paints_before_resume = fast.core().paint_count();
    RuntimeCore::with_passive_shape_mode_in(
        &mut fast,
        Runtime::core_mut,
        PassiveShapeMode::Hold,
        |r| r.frame(1.0 / 60.0),
    );
    full.frame(1.0 / 60.0);
    assert_eq!(
        fast.core().paint_count(),
        paints_before_resume + 1,
        "first frame after resume must resync Rewind via full paint"
    );

    let clip_fast = fast.state.rewind.freeze();
    let clip_full = full.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_full.len());
    assert_eq!(clip_fast.raw_times(), clip_full.raw_times());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_full.frame(k), "idle frame {k} differs");
        assert_eq!(clip_fast.changes(k), clip_full.changes(k), "idle changes {k} differ");
    }
}

#[test]
fn loop_step_opacity_slots_unblocked_with_rewind_and_match_fresh_clip() {
    use std::time::Duration;

    const DT: f64 = 1.0 / 60.0;

    // 1. Unkeyed `Live::smooth` opacity spring (`AnimSource::TRACKS`) takes `loop_step` with Rewind
    //    attached and matches ordinary paint instances and `Clip` frame-for-frame.
    struct SpringState {
        op: crate::Live<f32>,
        rewind: Rewind,
    }
    fn spring_view(s: &SpringState, _: &mut Cx<SpringState>) -> El {
        crate::col().size(240.0, 120.0).gap(8.0)
            .child(el().key("header").size(120.0, 20.0).fill(crate::Color::WHITE))
            .child(el().trace_name("status").size(40.0, 20.0).fill(crate::Color::WHITE))
            .child(el().size(16.0, 16.0).fill(crate::Color::WHITE).live_opacity(s.op.smooth(crate::Spring::SMOOTH)))
    }
    let make_spring = || {
        let mut rt = Runtime::new(
            SpringState { op: crate::Live::new(0.8f32), rewind: Rewind::new() },
            spring_view,
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.frame(0.0);
        rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
        rt.state.op.set(0.2);
        rt.frame(DT);
        rt
    };
    let (mut fast, mut ref_rt) = (make_spring(), make_spring());
    fast.core_mut().wall_start = Some(crate::time::now());
    let paints_before = fast.core().paint_count();
    let mut fast_steps = 0usize;
    for step in 0..18 {
        if fast.core_mut().loop_step(DT).is_ok() {
            fast_steps += 1;
        } else {
            fast.frame(DT);
        }
        ref_rt.frame(DT);
        assert_eq!(
            bytemuck::cast_slice::<crate::render::Instance, u8>(&fast.core().instances),
            bytemuck::cast_slice::<crate::render::Instance, u8>(&ref_rt.core().instances),
            "spring step {step}: instances diverged"
        );
    }
    assert!(fast_steps >= 10, "expected unkeyed spring opacity track on loop_step, got {fast_steps}");
    assert_eq!(
        fast.core().paint_count(),
        paints_before + (18 - fast_steps) as u64,
        "loop_step frames must skip full paint"
    );
    let clip_fast = fast.state.rewind.freeze();
    let clip_ref = ref_rt.state.rewind.freeze();
    assert_eq!(clip_fast.len(), clip_ref.len());
    for k in 0..clip_fast.len() {
        assert_eq!(clip_fast.frame(k), clip_ref.frame(k), "spring rewind frame {k} differs");
        assert_eq!(clip_fast.changes(k), clip_ref.changes(k), "spring rewind changes {k} differ");
    }

    // 2. Unkeyed `Tween::linear` opacity (`AnimSource::LIVE`) takes `loop_step` with Rewind attached.
    struct TweenState {
        dot: crate::Tween<f32>,
        rewind: Rewind,
    }
    fn tween_view(s: &TweenState, _: &mut Cx<TweenState>) -> El {
        crate::col().size(240.0, 120.0).gap(8.0)
            .child(el().key("header").size(120.0, 20.0).fill(crate::Color::WHITE))
            .child(el().size(12.0, 12.0).fill(crate::Color::WHITE).live_opacity(&s.dot))
    }
    let mut tw_rt = Runtime::new(
        TweenState {
            dot: crate::Tween::linear(0.2f32, 0.9f32, Duration::from_secs(10)),
            rewind: Rewind::new(),
        },
        tween_view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    tw_rt.set_system_reduced_motion(false);
    tw_rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    tw_rt.frame(0.0);
    assert_eq!(tw_rt.state.rewind.frames(), 1);
    let tw_paints = tw_rt.core().paint_count();
    let mut tw_steps = 0usize;
    for step in 1..=10u64 {
        tw_rt.core_mut().wall_start = Some(crate::time::now() - Duration::from_millis(step * 20));
        if tw_rt.core_mut().loop_step(DT).is_ok() {
            tw_steps += 1;
        }
    }
    assert_eq!(tw_steps, 10, "unkeyed Tween::linear opacity must stay on loop_step with Rewind");
    assert_eq!(tw_rt.core().paint_count(), tw_paints);
    assert_eq!(tw_rt.state.rewind.frames(), 11);

    // 3. Keyed opacity track bails cleanly (`Err("rewind: keyed opacity")`) so ordinary paint
    //    records exact opacity deltas in Rewind.
    struct KeyedState {
        op: f32,
        rewind: Rewind,
    }
    fn keyed_view(s: &KeyedState, _: &mut Cx<KeyedState>) -> El {
        crate::col().size(240.0, 120.0).child(
            el().key("fading-panel").size(100.0, 24.0).opacity(s.op).fill(crate::Color::WHITE),
        )
    }
    let mut keyed = Runtime::new(
        KeyedState { op: 0.25, rewind: Rewind::new() },
        keyed_view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    keyed.set_system_reduced_motion(false);
    keyed.frame(0.0);
    keyed.update(|s, tx| {
        tx.record_rewind(Some(&s.rewind));
        s.op = 0.9;
        tx.motion_curve(rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR));
    });
    keyed.frame(DT);
    keyed.core_mut().wall_start = Some(crate::time::now());
    assert_eq!(
        keyed.core_mut().loop_step(DT),
        Err("rewind: keyed opacity"),
        "keyed opacity track must fall back so Rewind captures opacity changes"
    );
    keyed.frame(DT);
    let keyed_clip = keyed.state.rewind.freeze();
    assert_eq!(keyed_clip.len(), 2);
    let changes = keyed_clip.changes(1);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].name, "fading-panel");
    assert!(changes[0].after.unwrap().opacity > changes[0].before.unwrap().opacity);
}

#[test]
fn rewind_gauge_tracks_heap_bytes_shrinks_on_trim_unused_and_releases_on_drop() {
    assert_eq!(tape::REWIND_GAUGE.name(), "rune.runtime.rewind");
    assert_eq!(tape::REWIND_GAUGE.kind(), procwatch::GaugeKind::Heap);

    struct BurstState {
        phase: u32,
        rewind: Rewind,
    }
    fn burst_view(s: &BurstState, _: &mut Cx<BurstState>) -> El {
        let mut root = crate::col().size(400.0, 400.0);
        if s.phase == 0 {
            for i in 0..200u32 {
                root = root.child(
                    el().key(format!("ephemeral-row-with-long-key-name-{i}"))
                        .size(20.0, 2.0)
                        .fill(crate::Color::WHITE),
                );
            }
        } else {
            root = root.child(el().key("steady").size(40.0, 20.0).fill(crate::Color::WHITE));
        }
        root
    }

    let mut rt = Runtime::new(
        BurstState { phase: 0, rewind: Rewind::new().seconds(0.25) },
        burst_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);

    // Replace the 200 ephemeral keyed rows with 1 steady element and advance past the 0.25 s window
    // so every ephemeral element ages out of `base` and `words` while dead slots remain until trim.
    rt.update(|s, tx| {
        s.phase = 1;
        tx.instant();
    });
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }

    let peak_heap = rt.state.rewind.heap_bytes();
    assert!(peak_heap > 0, "populated Rewind tape must report positive heap bytes");
    if procwatch::gauges_enabled() {
        assert_eq!(rt.state.rewind.gauge_bytes(), peak_heap);
        assert!(tape::REWIND_GAUGE.get() >= peak_heap as i64);
        assert!(
            procwatch::gauges()
                .iter()
                .any(|&(name, bytes)| name == "rune.runtime.rewind" && bytes >= peak_heap as i64)
        );
    }

    // Active `trim_unused()` compacts forgotten dead elements and shrinks slack capacities.
    #[cfg(not(target_arch = "wasm32"))]
    rt.core_mut().trim_unused();
    #[cfg(target_arch = "wasm32")]
    rt.state.rewind.trim_unused();

    let trimmed_heap = rt.state.rewind.heap_bytes();
    assert!(
        trimmed_heap < peak_heap,
        "trim_unused must compact forgotten elements and shrink heap bytes ({trimmed_heap} < {peak_heap})"
    );
    if procwatch::gauges_enabled() {
        assert_eq!(rt.state.rewind.gauge_bytes(), trimmed_heap);
        assert!(tape::REWIND_GAUGE.get() >= trimmed_heap as i64);
    }

    // Dropping the last `Rewind` reference releases its `procwatch::Lease` cleanly.
    let detached = Rewind::new();
    {
        let mut t = detached.lock();
        t.begin(0.0, (100.0, 100.0));
        for i in 0..64u64 {
            t.sample_tagged(
                i + 1,
                tape::quantize([i as f32, 0.0, 10.0, 10.0], 1.0),
                false,
                None,
                || format!("drop-lease-check-element-{i}"),
            );
        }
        t.end();
    }
    let detached_bytes = detached.heap_bytes();
    assert!(detached_bytes > 0);
    if procwatch::gauges_enabled() {
        assert_eq!(detached.gauge_bytes(), detached_bytes);
        assert!(tape::REWIND_GAUGE.get() >= detached_bytes as i64);
    }
    drop(detached);
    drop(rt);
    if procwatch::gauges_enabled() {
        assert!(tape::REWIND_GAUGE.get() >= 0, "gauge must never underflow on drop");
    }
}
