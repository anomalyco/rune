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
    let app = el()
        .size(400.0, 300.0)
        .child(
            el().key("title")
                .absolute(10.0, s.y)
                .size(100.0, 20.0)
                .fill(crate::Color::WHITE),
        )
        .child(
            el().key("still")
                .absolute(200.0, 200.0)
                .size(40.0, 40.0)
                .fill(crate::Color::WHITE),
        );
    el().size(400.0, 300.0)
        .child(app.time_scale(if s.scrub.is_open() { 0.0 } else { 1.0 }))
        .child(
            el().absolute(s.inset, s.inset)
                .size(400.0 - s.inset, 300.0 - s.inset)
                .child(s.scrub.view(
                    |s: &mut S| &mut s.scrub,
                    |s: &mut S, sent: Sent, _: &mut Tx| s.sent.push(sent),
                )),
        )
}

fn app(rewind: Rewind) -> Runtime<S> {
    let state = S {
        y: 0.0,
        rewind,
        scrub: Scrub::default(),
        sent: Vec::new(),
        inset: 0.0,
    };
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
    rt.update(|s, tx| {
        s.y = y;
        tx.instant();
    });
}

fn frames(rt: &mut Runtime<S>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn press(key: Key, shift: bool) -> KeyEvent {
    KeyEvent {
        key,
        mods: Mods {
            shift,
            ..Mods::default()
        },
    }
}

#[test]
fn nothing_records_or_allocates_until_a_recorder_is_attached() {
    let mut rt = app(Rewind::new());
    frames(&mut rt, 5);
    assert!(rt.rewind().is_none());
    assert_eq!(rt.state.rewind.frames(), 0);
    let before = crate::tooling::test_alloc::allocs();
    for _ in 0..100 {
        rt.record_rewind();
    }
    assert_eq!(
        crate::tooling::test_alloc::allocs(),
        before,
        "an unattached recorder costs a branch"
    );
}

#[test]
fn a_poll_can_attach_the_recorder() {
    let mut rt = app(Rewind::new());
    rt.poll = Some(|s, _, tx| {
        if s.y == 0.0 {
            s.y = 1.0;
            tx.record_rewind(Some(&s.rewind));
            true
        } else {
            false
        }
    });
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
    let title = first
        .iter()
        .find(|(id, _)| clip.name(*id) == "title")
        .unwrap()
        .1;
    assert_eq!(title.rect, [10.0, 40.0, 100.0, 20.0]);
}

#[test]
fn the_ring_stays_within_its_byte_budget() {
    let budget = 20 * 1024;
    let mut rt = app(Rewind::new().max_bytes(budget));
    record(&mut rt);
    for k in 0..1000 {
        jump(&mut rt, (k % 50) as f32);
        rt.frame(1.0 / 60.0);
    }
    assert!(
        rt.state.rewind.heap_bytes() <= budget,
        "{} heap bytes",
        rt.state.rewind.heap_bytes()
    );
    assert!(
        rt.state.rewind.bytes() <= budget,
        "{} bytes",
        rt.state.rewind.bytes()
    );
    assert!(rt.state.rewind.frames() > 10);
    assert!(rt.state.rewind.lock().evicted_frames > 0);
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
    for k in 1..=30 {
        jump(&mut rt, k as f32 * 3.0);
        rt.frame(1.0 / 60.0);
    }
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
    assert!(matches!(
        scrub.key(&press(Key::Left, false)),
        Keyed::Handled
    ));
    assert_eq!(scrub.frame(), k - 1);
    scrub.key(&press(Key::Right, true));
    scrub.key(&press(Key::Right, true));
    assert_eq!(scrub.selection(), k - 1..k + 2);
    let Keyed::Send(sent) = scrub.key(&press(Key::Enter, false)) else {
        panic!("Return sends")
    };
    assert_eq!(sent.frames(), k - 1..k + 2);
    frames(&mut rt, 5);
    assert_eq!(rewind.frames(), held, "nothing records while frozen");
    assert!(matches!(
        rt.state.scrub.key(&press(Key::Escape, false)),
        Keyed::Closed
    ));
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
    rt.update(|s, _| {
        let r = s.rewind.clone();
        s.scrub.open(&r);
        s.scrub.set_note("title jumps");
    });
    rt.frame(1.0 / 60.0);
    let els = rt.elements();
    let find = |key: &str| {
        els.iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("no {key}"))
            .rect
    };
    let id = rt
        .state
        .scrub
        .clip()
        .unwrap()
        .changes(rt.state.scrub.frame())[0]
        .id;
    assert_eq!(find(&format!("rewind-box-{id}")), [10.0, 30.0, 100.0, 20.0]);
    assert_eq!(find(&format!("rewind-was-{id}")), [10.0, 0.0, 100.0, 20.0]);
    assert!(
        els.iter().any(|e| e
            .key
            .as_deref()
            .is_some_and(|k| k.starts_with("rewind-bin-"))),
        "the track lights up"
    );
    let (x, y) = rt.find("rewind-send").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.sent.len(),
        1,
        "send at {x},{y}: {:?}",
        rt.elements()
            .iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("rewind-")))
            .map(|e| (e.key.clone(), e.rect))
            .collect::<Vec<_>>()
    );
    assert_eq!(rt.state.sent[0].note(), "title jumps");
}

#[test]
fn a_scrubber_on_an_inset_stage_still_outlines_where_the_window_drew() {
    let mut rt = app(Rewind::new());
    rt.update(|s, tx| {
        s.inset = 50.0;
        tx.instant();
    });
    record(&mut rt);
    frames(&mut rt, 5);
    jump(&mut rt, 30.0);
    frames(&mut rt, 5);
    rt.update(|s, _| {
        let r = s.rewind.clone();
        s.scrub.open(&r);
    });
    frames(&mut rt, 2);
    let id = rt
        .state
        .scrub
        .clip()
        .unwrap()
        .changes(rt.state.scrub.frame())[0]
        .id;
    let rect = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some(&format!("rewind-box-{id}")))
        .unwrap()
        .rect;
    assert_eq!(rect, [10.0, 30.0, 100.0, 20.0]);
    let bar = rt
        .elements()
        .iter()
        .find(|e| e.key.as_deref() == Some("rewind-bar"))
        .map(|e| e.rect);
    assert!(
        bar.is_none_or(|b| b[0] >= 50.0),
        "the bar stays on the stage: {bar:?}"
    );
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
    let bundle = clip
        .write_bundle(&dir, 0..clip.len(), "the title hops")
        .unwrap();
    let trace = std::fs::read_to_string(dir.join("trace.jsonl")).unwrap();
    let mut lines = trace.lines();
    assert!(lines.next().unwrap().contains(r#""type":"header""#));
    let first = lines.next().unwrap();
    assert!(
        first.contains(r#""nm":"title""#) && first.contains(r#""nm":"still""#),
        "{first}"
    );
    assert_eq!(trace.lines().count(), clip.len() + 1);
    assert!(
        trace.contains(",10,7.5,100,20,1,0,0]"),
        "the jump frame: {trace}"
    );
    let png = std::fs::read(dir.join("contact.png")).unwrap();
    assert_eq!(&png[1..4], b"PNG");
    let summary = std::fs::read_to_string(dir.join("summary.md")).unwrap();
    assert_eq!(summary, bundle.summary());
    assert!(summary.contains("> the title hops"));
    assert!(
        summary.contains("## Jumps") && summary.contains("title ↓7.5 pt"),
        "{summary}"
    );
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
    t.sample_tagged(1, q, true, Some("password_input"), || {
        panic!("must not evaluate dynamic_name")
    });
    t.sample_tagged(2, q, true, None, || {
        panic!("must not evaluate dynamic_name")
    });
    t.sample_tagged(3, q, true, Some(""), || {
        panic!("must not evaluate dynamic_name")
    });
    t.sample_tagged(4, q, false, Some("stays_public"), || unreachable!());

    let expected_dropped = "password_input".len() + "secret-dynamic-key".len();
    assert_eq!(t.bytes(), bytes_before - expected_dropped);
    assert_eq!(t.names[0], "");
    assert_eq!(t.names[0].heap_bytes(), 0);
    assert!(!t.static_names[0]);
    assert_eq!(t.names[1], "");
    assert_eq!(t.names[1].heap_bytes(), 0);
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
    t.sample_tagged(1, q, true, Some("password_input"), || {
        panic!("must not evaluate dynamic_name")
    });
    t.sample_tagged(2, q, true, None, || {
        panic!("must not evaluate dynamic_name")
    });
    assert_eq!(t.bytes(), bytes_f3);
    assert_eq!(t.omitted_dynamic_names, 2);
    t.end();

    // Frame 4: transitioning back to non-secure keeps the interned slot anonymous.
    t.begin(3.0 / 60.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("password_input"), || {
        panic!("must not evaluate dynamic_name")
    });
    assert_eq!(t.names[0], "");
    assert!(!t.static_names[0]);
    assert_eq!(t.omitted_dynamic_names, 2);
    // Same-frame transition from non-secure to secure still scrubs despite duplicate serial.
    t.sample_tagged(5, q, false, Some("same_frame_secret"), || unreachable!());
    assert_eq!(t.names[4], "same_frame_secret");
    t.sample_tagged(5, q, true, Some("same_frame_secret"), || {
        panic!("must not evaluate dynamic_name")
    });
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
    t.sample_tagged(10, q, false, None, || {
        panic!("privacy_safe must not call dynamic_name")
    });
    t.end();
    assert_eq!(t.names[0], "");
    assert_eq!(t.omitted_dynamic_names, 1);

    t.begin(1.0 / 60.0, (200.0, 200.0));
    t.sample_tagged(10, q, true, None, || {
        panic!("secure must not call dynamic_name")
    });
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
        crate::col().size(300.0, 200.0).child(traced).child(keyed)
    }

    let state = ToggleState {
        secure: false,
        rewind: Rewind::new(),
    };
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
fn tape_name_static_is_zero_alloc_and_dynamic_is_exact_fit() {
    let q = tape::quantize([0.0, 0.0, 40.0, 20.0], 1.0);
    let mut t = tape::Tape::new(1.0, 1 << 20);

    t.begin(0.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("header_bar"), || unreachable!());
    t.sample_tagged(2, q, false, None, || String::with_capacity(64));
    t.sample_tagged(3, q, false, None, || {
        let mut s = String::with_capacity(128);
        s.push_str("dyn-row");
        s
    });
    t.end();

    // Static trace names and empty dynamic strings incur zero heap bytes; dynamic names trim
    // excess String capacity to an exact-fit Box<str>.
    assert_eq!(t.names[0], "header_bar");
    assert_eq!(t.names[0].heap_bytes(), 0);
    assert!(t.static_names[0]);
    assert_eq!(t.names[1], "");
    assert_eq!(t.names[1].heap_bytes(), 0);
    assert!(!t.static_names[1]);
    assert_eq!(t.names[2], "dyn-row");
    assert_eq!(t.names[2].heap_bytes(), "dyn-row".len());
    assert!(!t.static_names[2]);
    assert_eq!(t.name_heap_bytes(), "dyn-row".len());

    // Clip snapshots preserve every name and static tag losslessly.
    let clip = Clip::from_tape(&t);
    assert_eq!(clip.name(0), "header_bar");
    assert!(clip.is_static_name(0));
    assert_eq!(clip.name(1), "");
    assert!(!clip.is_static_name(1));
    assert_eq!(clip.name(2), "dyn-row");
    assert!(!clip.is_static_name(2));

    // Scrubbing the dynamic slot releases its heap bytes in O(1).
    let heap_before_scrub = t.heap_bytes();
    t.scrub_node_name(3);
    assert_eq!(t.names[2], "");
    assert_eq!(t.names[2].heap_bytes(), 0);
    assert_eq!(t.name_heap_bytes(), 0);
    assert_eq!(t.heap_bytes(), heap_before_scrub - "dyn-row".len());

    // Add an ephemeral dynamic node, let it disappear and age out, then verify compaction keeps
    // `name_heap_bytes()` exact.
    t.begin(0.1, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("header_bar"), || unreachable!());
    t.sample_tagged(4, q, false, None, || "ephemeral-dynamic-key".to_owned());
    t.end();
    assert_eq!(t.name_heap_bytes(), "ephemeral-dynamic-key".len());

    t.begin(0.2, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("header_bar"), || unreachable!());
    t.end();
    t.begin(2.0, (400.0, 300.0));
    t.sample_tagged(1, q, false, Some("header_bar"), || unreachable!());
    t.end();

    #[cfg(not(target_arch = "wasm32"))]
    {
        t.rest();
        assert_eq!(t.names.len(), 1);
        assert_eq!(t.names[0], "header_bar");
        assert_eq!(t.names[0].heap_bytes(), 0);
        assert_eq!(t.name_heap_bytes(), 0);
    }
}

#[test]
fn default_rewind_budget_is_2_mib_30s_and_releases_burst_chunks() {
    assert_eq!(Rewind::DEFAULT_MAX_BYTES, 2 << 20);
    assert_eq!(Rewind::DEFAULT_WINDOW_SECS, 30.0);
    assert_eq!(Rewind::new().lock().max_bytes, 2 << 20);
    assert_eq!(Rewind::new().lock().window, 30.0);
    assert_eq!(Rewind::new_privacy_safe().lock().max_bytes, 2 << 20);
    assert_eq!(Rewind::new_privacy_safe().lock().window, 30.0);

    // Simulate a multi-chunk burst frame that temporarily exceeds a tight 4 KiB budget, followed
    // by steady frames and `record_unchanged` fast-path frames: eviction must bound `bytes()` and
    // immediately release drained 16 KiB chunks without breaking `record_unchanged`.
    let budget = 4096usize;
    let mut t = tape::Tape::new(60.0, budget);
    t.begin(0.0, (400.0, 300.0));
    for i in 0..2500u64 {
        t.sample_tagged(
            i + 1,
            tape::quantize([i as f32 * 3.25, i as f32 * 1.5, 100.0, 24.0], 1.0),
            false,
            Some("burst_cell"),
            || unreachable!(),
        );
    }
    t.end_for(1);
    assert!(
        t.ring.chunk_count() >= 2,
        "burst frame should span multiple 16 KiB chunks, got {}",
        t.ring.chunk_count()
    );
    let burst_ring_heap = t.ring.heap_bytes();

    // Steady frame keeps a single element; subsequent frames evict the burst frame out of the ring.
    t.begin(0.1, (400.0, 300.0));
    t.sample_tagged(
        1,
        tape::quantize([1.0, 0.0, 10.0, 10.0], 1.0),
        false,
        Some("burst_cell"),
        || unreachable!(),
    );
    t.end_for(1);
    assert!(t.can_record_unchanged(1, (400.0, 300.0)));
    for step in 1..=8u32 {
        assert!(t.record_unchanged(1, 0.1 + step as f64 * 0.016, (400.0, 300.0)));
    }
    assert!(
        t.ring.heap_bytes() < burst_ring_heap,
        "evicting burst frame must immediately release drained chunks ({} < {burst_ring_heap})",
        t.ring.heap_bytes()
    );
    assert!(
        t.ring.chunk_count() <= 1,
        "steady ring after burst eviction should hold at most 1 chunk, got {}",
        t.ring.chunk_count()
    );
    assert_eq!(t.name_heap_bytes(), 0);
    if procwatch::gauges_enabled() {
        assert_eq!(t.gauge_bytes(), t.heap_bytes());
    }
}

#[test]
fn steady_full_ring_bounds_segmented_chunks_without_power_of_two_jumps() {
    let budget = 40 * 1024usize;
    let mut t = tape::Tape::new(60.0, budget);
    for frame in 0..320u32 {
        t.begin(frame as f64 * (1.0 / 60.0), (400.0, 300.0));
        for i in 0..16u64 {
            let x = (frame as f32) + (i as f32) * 10.0;
            t.sample_tagged(
                i + 1,
                tape::quantize(
                    [x, x * 0.5, 20.0 + (frame % 7) as f32, 16.0],
                    0.5 + (frame % 5) as f32 * 0.1,
                ),
                false,
                Some("steady_cell"),
                || unreachable!(),
            );
        }
        t.end_for(1);
        if frame >= 20 {
            assert!(t.frames.len() > 1);
            assert!(
                t.heap_bytes() <= budget,
                "heap_bytes {} > budget {budget}",
                t.heap_bytes()
            );
            assert!(t.bytes() <= budget, "bytes {} > budget {budget}", t.bytes());
            assert!(
                t.ring.chunk_count() <= 2,
                "frame {frame}: 40 KiB physical budget must stay within 2 segmented 16 KiB chunks, got {}",
                t.ring.chunk_count()
            );
        }
    }
}

#[test]
fn tape_name_from_str_and_sample_tagged_str_intern_single_alloc_and_scrub() {
    let empty = tape::TapeName::from_str("");
    assert_eq!(empty.as_str(), "");
    assert_eq!(empty.heap_bytes(), 0);

    let exact = tape::TapeName::from_str("row-key");
    assert_eq!(exact.as_str(), "row-key");
    assert_eq!(exact.heap_bytes(), "row-key".len());

    let q = tape::quantize([4.0, 8.0, 64.0, 20.0], 1.0);
    let mut t = tape::Tape::new(60.0, 1 << 20);
    t.begin(0.0, (320.0, 200.0));
    t.sample_tagged_str(
        tape::StableKey::from_raw_node(1),
        q,
        false,
        Some("static_badge"),
        || panic!("static_name must not evaluate dynamic_name"),
    );
    t.sample_tagged_str(
        tape::StableKey::from_raw_node(2),
        q,
        false,
        None,
        || "borrowed-dyn-key",
    );
    t.sample_tagged_str(tape::StableKey::from_raw_node(3), q, false, None, || "");
    t.sample_tagged_str(
        tape::StableKey::from_raw_node(4),
        q,
        true,
        Some("secret_static"),
        || panic!("secure must not evaluate dynamic_name"),
    );
    t.end_for(1);

    assert_eq!(t.names[0], "static_badge");
    assert_eq!(t.names[0].heap_bytes(), 0);
    assert!(t.static_names[0]);
    assert_eq!(t.names[1], "borrowed-dyn-key");
    assert_eq!(t.names[1].heap_bytes(), "borrowed-dyn-key".len());
    assert!(!t.static_names[1]);
    assert_eq!(t.names[2], "");
    assert_eq!(t.names[2].heap_bytes(), 0);
    assert_eq!(t.names[3], "");
    assert_eq!(t.name_heap_bytes(), "borrowed-dyn-key".len());

    // Already-interned nodes skip `dynamic_name` on subsequent frames and scrub on `secure = true`.
    t.begin(1.0 / 60.0, (320.0, 200.0));
    t.sample_tagged_str(tape::StableKey::from_raw_node(2), q, false, None, || {
        panic!("already-interned node must not re-evaluate dynamic_name")
    });
    t.sample_tagged_str(tape::StableKey::from_raw_node(2), q, true, None, || {
        panic!("secure transition must not evaluate dynamic_name")
    });
    t.end_for(1);

    assert_eq!(t.names[1], "");
    assert_eq!(t.name_heap_bytes(), 0);
}

#[test]
fn runtime_rewind_redacts_nested_secure_subtree_and_scrubs_ancestor_toggle() {
    struct SubtreeState {
        vault_secure: bool,
        show_inner: bool,
        rewind: Rewind,
    }

    fn subtree_view(s: &SubtreeState, _: &mut Cx<SubtreeState>) -> El {
        let mut vault = crate::col().key("vault-root").size(200.0, 120.0);
        if s.vault_secure {
            vault = vault.secure();
        }
        if s.show_inner {
            vault = vault.child(
                el().size(180.0, 80.0)
                    .child(
                        el().key("vault-dynamic-leaf")
                            .size(120.0, 24.0)
                            .fill(crate::Color::WHITE),
                    )
                    .child(
                        el().trace_name("vault_static_leaf")
                            .size(120.0, 24.0)
                            .fill(crate::Color::WHITE),
                    ),
            );
        }
        crate::col()
            .size(320.0, 240.0)
            .child(
                el().key("public-sibling")
                    .trace_name("public_trace")
                    .size(120.0, 24.0)
                    .fill(crate::Color::WHITE),
            )
            .child(vault)
    }

    // 1. Mount initially secure: nested descendants under `.secure()` ancestor never leak names.
    let mut born_secure = Runtime::new(
        SubtreeState {
            vault_secure: true,
            show_inner: true,
            rewind: Rewind::new(),
        },
        subtree_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    born_secure.frame(0.0);
    born_secure.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    born_secure.frame(1.0 / 60.0);
    let born_clip = born_secure.state.rewind.snapshot_clip();
    assert!(born_clip.names.iter().any(|n| n == "public_trace"));
    assert!(
        born_clip.names.iter().all(|n| {
            !n.contains("vault-root")
                && !n.contains("vault-dynamic-leaf")
                && !n.contains("vault_static_leaf")
        }),
        "descendants of .secure() ancestor must be recorded anonymously: {:?}",
        born_clip.names
    );

    // 2. Mount initially non-secure (`!has_secure_nodes`), intern names, then toggle ancestor
    //    `.secure()` while hiding inner children so unseen/unmounted interned descendants scrub too.
    let mut toggled = Runtime::new(
        SubtreeState {
            vault_secure: false,
            show_inner: true,
            rewind: Rewind::new(),
        },
        subtree_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    toggled.frame(0.0);
    toggled.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    toggled.frame(1.0 / 60.0);
    let before = toggled.state.rewind.snapshot_clip();
    assert!(before.names.iter().any(|n| n == "vault-dynamic-leaf"));
    assert!(before.names.iter().any(|n| n == "vault_static_leaf"));

    // First toggle ancestor `.secure()` while children are still present (one unseen via 0 opacity/clip
    // or visible): all descendants in the `.secure()` subtree must scrub their interned names.
    toggled.update(|s, tx| {
        s.vault_secure = true;
        tx.instant();
    });
    toggled.frame(1.0 / 60.0);
    let after = toggled.state.rewind.freeze();
    assert!(after.names.iter().any(|n| n == "public_trace"));
    assert!(
        after.names.iter().all(|n| {
            !n.contains("vault-root")
                && !n.contains("vault-dynamic-leaf")
                && !n.contains("vault_static_leaf")
        }),
        "toggling ancestor to .secure() must scrub all descendant names: {:?}",
        after.names
    );
}
