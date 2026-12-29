use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::frame::stage::{FrameStage, StageBoundary, new_host_observability};
use crate::rewind::Rewind;
use crate::{
    App, AppSpec, Color, Cx, El, Env, Runtime, TextEdit, TextStyle, Transition, col, el, memo,
    text, text_input,
};

#[test]
fn flatten_propagates_in_secure_top_down_from_secure_redacted_and_input_ancestors() {
    struct FormState {
        secret_edit: TextEdit,
    }

    fn form_view(s: &FormState, _: &mut Cx<FormState>) -> El {
        let mut redacted_parent = text("masked-parent").key("redacted-parent");
        redacted_parent.static_text_mut().unwrap().redacted = true;
        let redacted_parent = redacted_parent
            .child(
                el().key("redacted-child")
                    .child(el().key("redacted-grandchild").trace_name("redacted_leaf")),
            )
            .portal("portal-host", el().key("redacted-portal-child"));

        col()
            .key("root")
            .size(320.0, 240.0)
            .child(el().key("portal-host").overlay_target("portal-host"))
            .child(
                el().key("public-branch")
                    .child(el().key("public-leaf").trace_name("public_leaf")),
            )
            .child(
                el().key("secure-branch").secure().child(
                    el().key("secure-mid")
                        .child(el().key("secure-deep").trace_name("secure_deep")),
                ),
            )
            .child(redacted_parent)
            .child(
                text_input(&s.secret_edit, TextStyle::new(14.0, 400.0))
                    .key("secure-input")
                    .w(120.0)
                    .h(24.0),
            )
    }

    let mut secret_edit = TextEdit::new("hunter2");
    secret_edit.set_secure(true);
    let mut rt = Runtime::new(
        FormState { secret_edit },
        form_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);

    let by_key = |rt: &Runtime<FormState>, k: &str| {
        rt.tree
            .find_slot(|n| n.key.as_deref() == Some(k))
            .unwrap_or_else(|| panic!("missing key {k}"))
    };

    for public_key in ["root", "portal-host", "public-branch", "public-leaf"] {
        let idx = by_key(&rt, public_key);
        assert!(
            !rt.tree.node(idx).in_secure(),
            "{public_key} must not have IN_SECURE"
        );
        assert!(!rt.tree.node_is_secure(idx));
        assert!(!types::TreeState::node_is_secure_in(rt.tree.slots_slice(), idx));
    }

    for secure_key in [
        "secure-branch",
        "secure-mid",
        "secure-deep",
        "redacted-parent",
        "redacted-child",
        "redacted-grandchild",
        "redacted-portal-child",
        "secure-input",
    ] {
        let idx = by_key(&rt, secure_key);
        assert!(
            rt.tree.node(idx).in_secure(),
            "{secure_key} must propagate IN_SECURE"
        );
        assert!(rt.tree.node_is_secure(idx));
        assert!(types::TreeState::node_is_secure_in(rt.tree.slots_slice(), idx));
    }
}

#[test]
fn has_secure_nodes_and_record_rewind_redact_memo_and_exiting_children_under_toggled_parent() {
    struct SecState {
        secure: bool,
        show_vault: bool,
        show_child: bool,
        tick: u32,
        rewind: Rewind,
    }

    fn sec_view(s: &SecState, _: &mut Cx<SecState>) -> El {
        let mut root = col()
            .key("root")
            .size(240.0, 160.0)
            .child(el().key("public-peer").size(80.0, 20.0).fill(Color::WHITE));
        if s.show_vault {
            let mut vault = col().key("vault").size(160.0, 100.0).child(memo(
                "memo-inside-vault",
                s.tick,
                || {
                    el().key("memo-inside-vault")
                        .trace_name("memo_inside_vault_trace")
                        .size(80.0, 20.0)
                        .fill(Color::WHITE)
                },
            ));
            if s.secure {
                vault = vault.secure();
            }
            if s.show_child {
                vault = vault.child(
                    el().key("departing-secret")
                        .trace_name("departing_secret_trace")
                        .size(120.0, 24.0)
                        .fill(Color::WHITE)
                        .transition(Transition::opacity()),
                );
            }
            root = root.child(vault);
        }
        root
    }

    let mut rt = Runtime::new(
        SecState {
            secure: false,
            show_vault: true,
            show_child: true,
            tick: 0,
            rewind: Rewind::new(),
        },
        sec_view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);
    let before = rt.state.rewind.snapshot_clip();
    assert!(
        before
            .names
            .iter()
            .any(|n| n.as_str() == "memo_inside_vault_trace")
    );
    assert!(
        before
            .names
            .iter()
            .any(|n| n.as_str() == "departing_secret_trace")
    );

    // Turn `vault` secure while keeping `s.tick == 0` (testing memoized child inside `vault`) and
    // starting `departing-secret`'s exit animation in the same commit.
    rt.update(|s, _| {
        s.secure = true;
        s.show_child = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    for key in ["vault", "memo-inside-vault", "departing-secret"] {
        let idx = rt
            .tree
            .find_slot(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected {key} in tree"));
        assert!(
            rt.tree.node(idx).in_secure(),
            "{key} must have IN_SECURE under newly secured vault"
        );
        assert!(rt.tree.node_is_secure(idx));
    }
    for (i, _) in rt.tree.iter_slot_nodes() {
        assert_eq!(
            rt.tree.node_is_secure(i),
            types::TreeState::node_is_secure_in(rt.tree.slots_slice(), i),
            "node_is_secure diverged at index {i}"
        );
    }
    let mid_exit = rt.state.rewind.snapshot_clip();
    assert!(mid_exit.names.iter().any(|n| n.as_str() == "public-peer"));
    assert!(
        mid_exit.names.iter().all(|n| {
            !n.as_str().contains("vault")
                && !n.as_str().contains("memo_inside_vault_trace")
                && !n.as_str().contains("departing_secret_trace")
        }),
        "memo child and exiting child under newly secured parent must be scrubbed: {:?}",
        mid_exit.names
    );

    // Toggle `vault` back to non-secure with `s.tick == 0`: memo child must lose `IN_SECURE`,
    // then unmount `vault` and let exits finish so `has_secure_nodes` clears.
    rt.update(|s, _| s.secure = false);
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        if rt
            .tree
            .find_slot(|n| n.key.as_deref() == Some("departing-secret")).is_none()
        {
            break;
        }
    }
    let memo_idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("memo-inside-vault"))
        .unwrap();
    assert!(!rt.tree.node(memo_idx).in_secure());
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);

    rt.update(|s, _| s.show_vault = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.has_secure_nodes);
}

#[test]
fn in_place_focus_sync_promotes_secure_input_without_commit_and_invalidates_prev_summary() {
    struct FocusSecState {
        first: TextEdit,
        second: TextEdit,
        tick: u32,
        rewind: Rewind,
    }

    fn focus_sec_view(s: &FocusSecState, _: &mut Cx<FocusSecState>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .key("root")
            .size(280.0, 140.0)
            .child(
                text_input(&s.first, style)
                    .key("plain-first")
                    .size(200.0, 28.0)
                    .local_only(true)
                    .on_edit(|st: &mut FocusSecState| &mut st.first),
            )
            .child(memo("memo-wrap", s.tick, || {
                // Rebuilt only when `s.tick` changes; initial mount is non-secure.
                el().key("memo-wrap").size(220.0, 36.0)
            }))
            .child(
                text_input(&s.second, style)
                    .key("promoted-second")
                    .size(200.0, 28.0)
                    .local_only(true)
                    .on_edit(|st: &mut FocusSecState| &mut st.second),
            )
    }

    let mut first = TextEdit::new("alpha");
    first.focused = true;
    let second = TextEdit::new("hunter2");
    let mut rt = Runtime::new(
        FocusSecState {
            first,
            second,
            tick: 0,
            rewind: Rewind::new(),
        },
        focus_sec_view,
        (280.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        tx.record_rewind(Some(&s.rewind));
        tx.focus("plain-first", false);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.tree.has_secure_nodes);
    assert!(!rt.motion.has_secure_nodes);
    assert!(
        rt.state
            .rewind
            .snapshot_clip()
            .names
            .iter()
            .any(|n| n.as_str() == "promoted-second")
    );

    let second_idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("promoted-second"))
        .unwrap();
    let second_path = rt.tree.node(second_idx).path.to_string();

    let commits_before = rt.stats.commits;
    // Mutate `second` to secure in app state WITHOUT marking a commit dirty, then run an in-place
    // focus sync into `promoted-second` so `sync_input_focus` mutates the mounted `Node` in place
    // with zero rebuild commits.
    rt.state.second.set_secure(true);
    rt.set_focus(Some(second_path.clone()), true);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.stats.commits, commits_before,
        "in-place focus sync must not run a commit"
    );
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    assert!(rt.tree.node(second_idx).in_secure());
    assert!(rt.tree.node_is_secure(second_idx));
    assert!(rt.element_is_secure(&second_path));

    // Recording a frame without committing scrubs the newly secured input's interned tape name.
    rt.record_rewind();
    assert!(
        rt.state
            .rewind
            .snapshot_clip()
            .names
            .iter()
            .all(|n| !n.as_str().contains("promoted-second")),
        "in-place secure promotion must scrub Rewind immediately without waiting for commit"
    );

    // A subsequent commit keeps `has_secure_nodes == true` because `prev_summary` was invalidated.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.has_secure_nodes);
    assert!(rt.motion.has_secure_nodes);
    assert!(rt.element_is_secure(&second_path));
}

#[test]
fn prune_exited_attributes_work_to_apply_frame_stage_only_when_nodes_exist() {
    let events = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = events.clone();
    let spec = AppSpec::new("prune-stage", (200.0, 120.0), || true, |_, _| el());
    let mut app = App::new(spec).on_frame_stage(move |ev| {
        sink.borrow_mut().push((ev.stage(), ev.boundary()));
    });
    let obs = new_host_observability(app.observability.take(), Some("main"));

    fn view(present: &bool, _: &mut Cx<bool>) -> El {
        col()
            .key("root")
            .size(200.0, 120.0)
            .children(present.then(|| {
                el().key("fading-box")
                    .size(80.0, 24.0)
                    .transition(Transition::opacity())
            }))
    }

    let mut rt = Runtime::new(true, view, (200.0, 120.0), Env::new(true, 1.0));
    let mut empty_nodes = Vec::new();
    let saved_tree = rt.tree.swap_in_dense_preview(&mut empty_nodes);
    let saved_origins = std::mem::take(&mut rt.tree.root_origins);
    {
        let _scope = obs.scope_stages(Some(1));
        rt.prune_exited();
    }
    assert!(
        events.borrow().is_empty(),
        "empty tree prune_exited must not emit Apply stage: {:?}",
        *events.borrow()
    );
    rt.tree.restore_after_dense_preview(&mut empty_nodes, saved_tree);
    rt.tree.root_origins = saved_origins;

    rt.frame(0.0);
    let fading_id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("fading-box"))
        .unwrap()
        .id;

    rt.update(|present, _| *present = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_exiting(fading_id));

    let mut saw_prune_apply = false;
    for step in 0..180u64 {
        events.borrow_mut().clear();
        let was_present = rt.tree.find_slot(|n| n.id == fading_id).is_some();
        {
            let _scope = obs.scope_stages(Some(10 + step));
            rt.frame(1.0 / 60.0);
        }
        let still_present = rt.tree.find_slot(|n| n.id == fading_id).is_some();
        if was_present && !still_present {
            let apply_events: Vec<_> = events
                .borrow()
                .iter()
                .copied()
                .filter(|&(stage, _)| stage == FrameStage::Apply)
                .collect();
            assert_eq!(
                apply_events,
                vec![
                    (FrameStage::Apply, StageBoundary::Begin),
                    (FrameStage::Apply, StageBoundary::End),
                ],
                "delayed exit prune frame must emit balanced Apply stage boundaries"
            );
            saw_prune_apply = true;
            break;
        }
    }
    assert!(saw_prune_apply, "fading-box exit must finish and prune");
}

fn record_rewind_reference<S: 'static>(rt: &Runtime<S>, ref_r: &Rewind) {
    let c = rt.core();
    let mut tape = ref_r.lock();
    tape.begin(c.clock, c.viewport);
    if c.paint.drawn.len() == c.tree.slot_cap()
        && c.paint.inh_scratch.len() == c.tree.slot_cap()
    {
        for (i, n) in c.tree.walk_nodes() {
            if (n.key.is_none() && n.trace_name.is_none()) || !c.paint.was_seen(i, true) {
                continue;
            }
            let key = crate::rewind::StableKey::for_path(n.path.as_str(), n.id.0);
            let q = crate::rewind::quantize(c.spatial_offset_xywh(i, c.paint.drawn[i]), c.paint.inh_scratch[i].opacity);
            tape.sample_tagged_str(key, q, false, n.trace_name, || {
                n.key.as_deref().unwrap_or(n.path.as_str())
            });
        }
    }
    tape.end_for(0);
}

fn assert_rewind_clips_equal(label: &str, actual: &Rewind, expected: &Rewind) {
    let (ca, ce) = (actual.snapshot_clip(), expected.snapshot_clip());
    assert_eq!(ca.len(), ce.len(), "{label}: frame count mismatch");
    for k in 0..ca.len() {
        let norm = |clip: &crate::rewind::Clip| {
            let mut rows: Vec<(crate::rewind::StableKey, String, [u32; 4], u32)> = clip
                .frame(k)
                .into_iter()
                .map(|(id, shot)| {
                    (
                        clip.stable_key(id).unwrap(),
                        clip.name(id).to_owned(),
                        shot.rect.map(f32::to_bits),
                        shot.opacity.to_bits(),
                    )
                })
                .collect();
            rows.sort_by_key(|a| a.0);
            rows
        };
        assert_eq!(norm(&ca), norm(&ce), "{label}: frame {k} bit-exact parity mismatch");
    }
}
#[test]
fn sparse_rewind_target_cache_matches_full_scan_across_scroll_needs_sync_compact_and_commits() {
    struct ParityState {
        phase: u32,
        extra_visible: bool,
        burst_rows: usize,
        spinner_op: crate::Live<f32>,
        rewind: Rewind,
        rewind2: Rewind,
    }

    fn view(s: &ParityState, _: &mut Cx<ParityState>) -> El {
        let mut scroller = col()
            .key("scroller")
            .size(200.0, 80.0)
            .scroll(crate::ScrollSpec { stick_bottom: false });
        for i in 0..16usize {
            scroller = scroller
                .child(el().size(180.0, 4.0)) // unkeyed filler
                .child(
                    el().key(format!("row-{i}"))
                        .size(180.0, 16.0)
                        .fill(Color::WHITE),
                );
        }
        let mut root = col()
            .key("root")
            .size(300.0, 240.0)
            .child(
                el().key("chrome-header")
                    .size(280.0, 20.0)
                    .fill(Color::WHITE),
            )
            .child(
                el().trace_name("trace_only_badge")
                    .size(40.0, 16.0)
                    .fill(Color::WHITE),
            )
            // Unkeyed live-opacity spinner forces build() + record_rewind() on steady frames while
            // leaving every keyed/trace-named target bit-identical.
            .child(
                el().size(8.0, 8.0)
                    .fill(Color::WHITE)
                    .live_opacity(&s.spinner_op),
            )
            .child(scroller);
        for _ in 0..32 {
            root = root.child(el().size(8.0, 2.0));
        }
        if s.extra_visible {
            root = root.child(
                el().key(format!("extra-{}", s.phase))
                    .size(50.0, 14.0)
                    .fill(Color::WHITE),
            );
        }
        for b in 0..s.burst_rows {
            root = root.child(
                el().key(format!("burst-{b}"))
                    .size(20.0, 2.0)
                    .fill(Color::WHITE),
            );
        }
        root
    }

    let record_reference = record_rewind_reference::<ParityState>;
    let assert_clips_equal = assert_rewind_clips_equal;

    let mut rt = Runtime::new(
        ParityState {
            phase: 0,
            extra_visible: true,
            burst_rows: 0,
            spinner_op: crate::Live::new(0.5),
            rewind: Rewind::new().seconds(0.25),
            rewind2: Rewind::new().seconds(5.0),
        },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    let ref_rewind = Rewind::new().seconds(0.25);
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));

    let step = |rt: &mut Runtime<ParityState>, ref_r: &Rewind, dt: f64| {
        rt.frame(dt);
        record_reference(rt, ref_r);
    };

    // 1. Initial sync + steady frames hit the sparse unchanged path without rebuilding the cache.
    step(&mut rt, &ref_rewind, 1.0 / 60.0);
    let (_, rebuilds0, _, _) = rt.core().motion.rewind_cache_stats();
    assert_eq!(rebuilds0, 1, "initial frame builds sparse target cache once");
    for op in [0.6_f32, 0.7, 0.8, 0.9] {
        rt.state.spinner_op.set(op);
        rt.core_mut().clock += 1.0 / 60.0;
        rt.record_rewind();
        record_reference(&rt, &ref_rewind);
    }
    let (hits1, rebuilds1, unchanged1, _) = rt.core().motion.rewind_cache_stats();
    assert_eq!(rebuilds1, rebuilds0, "steady frames must not rebuild target cache");
    assert!(hits1 >= 4, "steady record_rewind calls must hit cached targets (got {hits1})");
    assert!(
        unchanged1 >= 4,
        "unchanged target frames must take O(1) unchanged path (got {unchanged1})"
    );
    assert_clips_equal("steady", &rt.state.rewind, &ref_rewind);

    // 2. Scroll viewport: moves rows while stationary chrome stays cached & skipped.
    let scroller_id = rt
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("scroller"))
        .unwrap()
        .id;
    for off in [12.0_f64, 28.0, 44.0] {
        rt.core_mut()
            .scroll
            .scrolls
            .entry(scroller_id)
            .or_default()
            .offset = off;
        step(&mut rt, &ref_rewind, 1.0 / 60.0);
    }
    assert_clips_equal("scroll", &rt.state.rewind, &ref_rewind);

    // 3. NeedsSync (e.g. after PoseOnly frames) forces full sparse resync with exact parity.
    rt.state.rewind.mark_needs_resync();
    rt.core_mut()
        .scroll
        .scrolls
        .get_mut(&scroller_id)
        .unwrap()
        .offset = 60.0;
    step(&mut rt, &ref_rewind, 1.0 / 60.0);
    step(&mut rt, &ref_rewind, 1.0 / 60.0);
    assert_clips_equal("after-needs-sync", &rt.state.rewind, &ref_rewind);

    // 4. Commit adding/removing burst nodes + Tape::compact invalidates cached tape slots cleanly.
    rt.update(|s, tx| {
        s.burst_rows = 80;
        tx.instant();
    });
    step(&mut rt, &ref_rewind, 1.0 / 60.0);
    rt.update(|s, tx| {
        s.burst_rows = 0;
        s.phase = 1;
        s.extra_visible = false;
        tx.instant();
    });
    for _ in 0..24 {
        step(&mut rt, &ref_rewind, 1.0 / 60.0);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let epoch_before = rt.state.rewind.lock().compaction_epoch();
    #[cfg(not(target_arch = "wasm32"))]
    {
        rt.state.rewind.rest();
        ref_rewind.rest();
    }
    #[cfg(target_arch = "wasm32")]
    {
        rt.state.rewind.trim_unused();
        ref_rewind.trim_unused();
    }
    rt.core_mut()
        .scroll
        .scrolls
        .get_mut(&scroller_id)
        .unwrap()
        .offset = 20.0;
    step(&mut rt, &ref_rewind, 1.0 / 60.0);
    #[cfg(not(target_arch = "wasm32"))]
    assert!(
        rt.state.rewind.lock().compaction_epoch() > epoch_before,
        "compaction must bump compaction_epoch and invalidate cached slots"
    );
    assert_clips_equal("after-compact", &rt.state.rewind, &ref_rewind);

    // 5. Commit + swapping to a second Rewind tape invalidates via tape_id cleanly.
    let (_, rebuilds_before_swap, _, _) = rt.core().motion.rewind_cache_stats();
    rt.update(|s, tx| {
        s.extra_visible = true;
        s.phase = 2;
        tx.instant();
        tx.record_rewind(Some(&s.rewind2));
    });
    let ref_rewind2 = Rewind::new().seconds(5.0);
    step(&mut rt, &ref_rewind2, 1.0 / 60.0);
    step(&mut rt, &ref_rewind2, 1.0 / 60.0);
    let (_, rebuilds_after_swap, _, _) = rt.core().motion.rewind_cache_stats();
    assert!(
        rebuilds_after_swap > rebuilds_before_swap,
        "swapping attached Rewind tape must rebuild target cache"
    );
    assert_clips_equal("after-tape-swap", &rt.state.rewind2, &ref_rewind2);
}

#[test]
fn record_rewind_slot_deltas_falls_back_on_duplicate_keys_preserving_first_sample() {
    struct DupState {
        rewind: Rewind,
    }

    fn view(_: &DupState, _: &mut Cx<DupState>) -> El {
        // Two sibling elements whose paths will collide onto one StableKey when exercising
        // `record_rewind_slot_deltas`'s duplicate-key fallback path.
        col()
            .key("root")
            .size(200.0, 120.0)
            .child(el().key("dup-a").size(40.0, 20.0).fill(Color::WHITE))
            .child(el().key("dup-b").size(80.0, 30.0).fill(Color::WHITE))
    }

    let mut rt = Runtime::new(
        DupState { rewind: Rewind::new().seconds(5.0) },
        view,
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(1.0 / 60.0);

    let first_idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("dup-a"))
        .expect("dup-a node");
    let second_idx = rt
        .tree
        .find_slot(|n| n.key.as_deref() == Some("dup-b"))
        .expect("dup-b node");
    let first_rect = rt.paint.drawn[first_idx];

    // Assign identical paths so both mounted nodes hash to the same `StableKey`, then mutate
    // ONLY the second duplicate's drawn rect and call `record_rewind_slot_deltas` with
    // `changed_nodes = &[second_idx]`: first-sample-wins semantics must keep `first_rect`.
    let mut deltas = Vec::new();
    {
        let core = rt.core_mut();
        core.tree.node_mut(second_idx).path = core.tree.node(first_idx).path.clone();
        core.motion.rewind_cache.borrow_mut().invalidate();
        core.clock += 1.0 / 60.0;
        core.paint.drawn[second_idx] = [99.0, 77.0, 80.0, 30.0];
        let _ = core.node_lists();
        core.motion.record_rewind_slot_deltas_tree(
            core.clock,
            core.viewport,
            &core.tree,
            &core.paint,
            &[second_idx],
            &mut deltas,
        );
    }

    let clip = rt.state.rewind.snapshot_clip();
    let last_frame = clip.frame(clip.len() - 1);
    let dup_key = crate::rewind::StableKey::for_path(
        rt.tree.node(first_idx).path.as_str(),
        rt.tree.node(first_idx).id.0,
    );
    let (_, shot) = last_frame
        .into_iter()
        .find(|&(id, _)| clip.stable_key(id) == Some(dup_key))
        .expect("dup key must be recorded");
    assert_eq!(
        shot.rect.map(f32::to_bits),
        first_rect.map(f32::to_bits),
        "second duplicate must never overwrite the first duplicate's slot via slot deltas"
    );

    // Rest releases cached slot capacity cleanly on MotionState.
    rt.core_mut().rest();
    assert!(rt.core().motion.retained_bytes() < 64 * 1024);
}

#[test]
fn incremental_rewind_target_cache_carries_surviving_nodes_and_invalidates_on_break() {
    struct CarryState {
        leading_filler: bool,
        order: [&'static str; 3],
        show_c: bool,
        show_extra: bool,
        b_height: f32,
        rewind: Rewind,
        rewind2: Rewind,
    }

    fn view(s: &CarryState, _: &mut Cx<CarryState>) -> El {
        let mut root = col().key("root").size(240.0, 200.0);
        if s.leading_filler {
            root = root.child(el().size(0.0, 0.0));
        }
        for k in s.order {
            if k == "c" && !s.show_c {
                continue;
            }
            let h = if k == "b" { s.b_height } else { 16.0 };
            root = root.child(el().key(k).size(100.0, h).fill(Color::WHITE));
        }
        if s.show_extra {
            root = root.child(el().key("extra").size(40.0, 12.0).fill(Color::WHITE));
        }
        root
    }

    let record_ref = record_rewind_reference::<CarryState>;
    let assert_clips_equal = assert_rewind_clips_equal;

    let mut rt = Runtime::new(
        CarryState {
            leading_filler: false,
            order: ["a", "b", "c"],
            show_c: true,
            show_extra: false,
            b_height: 16.0,
            rewind: Rewind::new().seconds(5.0),
            rewind2: Rewind::new().seconds(5.0),
        },
        view,
        (240.0, 200.0),
        Env::new(true, 1.0),
    );
    let ref_r = Rewind::new().seconds(5.0);
    let dt = 1.0 / 60.0;
    rt.frame(0.0);
    rt.update(|s, tx| tx.record_rewind(Some(&s.rewind)));
    rt.frame(dt);
    record_ref(&rt, &ref_r);

    let find_id = |rt: &Runtime<CarryState>, k: &str| {
        rt.tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().id
    };
    let (id_a, id_b, id_c) = (find_id(&rt, "a"), find_id(&rt, "b"), find_id(&rt, "c"));
    let slot_a0 = rt.core().motion.rewind_cache.borrow().slot_for_node(id_a).unwrap();
    let dfs_a0 = rt.core().tree.walk_present().position(|s| s == slot_a0.0 as usize).unwrap();
    let slot_b0 = rt.core().motion.rewind_cache.borrow().slot_for_node(id_b).unwrap();
    let slot_c0 = rt.core().motion.rewind_cache.borrow().slot_for_node(id_c).unwrap();
    assert!(rt.core().motion.rewind_cache.borrow().is_baseline_synced());
    let serial0 = rt.state.rewind.lock().serial();
    let (_, reb0, unch0, delta0) = rt.core().motion.rewind_cache_stats();
    let (car0, lkp0) = rt.core().motion.rewind_cache_carry_stats();
    assert_eq!((car0, lkp0), (0, 4));

    // 1. Insert unkeyed filler: bumps `nodes_gen` and shifts `node_idx` while keeping
    //    `baseline_synced`, `tape_slot`, `last_drawn_bits`, and `last_opacity_bits`.
    rt.update(|s, tx| {
        s.leading_filler = true;
        tx.instant();
    });
    rt.frame(dt);
    record_ref(&rt, &ref_r);
    let (_, reb1, unch1, delta1) = rt.core().motion.rewind_cache_stats();
    let (car1, lkp1) = rt.core().motion.rewind_cache_carry_stats();
    assert_eq!((reb1, car1, lkp1), (reb0 + 1, car0 + 4, lkp0));
    assert_eq!(rt.state.rewind.lock().serial(), serial0);
    assert_eq!((unch1, delta1), (unch0 + 1, delta0));
    let slot_a1 = rt.core().motion.rewind_cache.borrow().slot_for_node(id_a).unwrap();
    assert_eq!(slot_a1.0, slot_a0.0, "stable SlotId keeps node a at its slot");
    assert_eq!(rt.core().tree.walk_present().position(|s| s == slot_a1.0 as usize), Some(dfs_a0 + 1), "leading filler shifts node a by +1 in DFS order");
    assert_eq!((slot_a1.1, slot_a1.2, slot_a1.3, slot_a1.4, slot_a1.5), (slot_a0.1, slot_a0.2, slot_a0.3, slot_a0.4, true));
    assert!(rt.core().motion.rewind_cache.borrow().is_baseline_synced());

    // Resize `b` on commit: still keeps `baseline_synced` and records via delta fast path.
    rt.update(|s, tx| {
        s.b_height = 24.0;
        tx.instant();
    });
    rt.frame(dt);
    record_ref(&rt, &ref_r);
    let (_, reb1b, unch1b, delta1b) = rt.core().motion.rewind_cache_stats();
    let (car1b, lkp1b) = rt.core().motion.rewind_cache_carry_stats();
    assert_eq!((reb1b, car1b, lkp1b), (reb1 + 1, car1 + 4, lkp1));
    assert_eq!(rt.state.rewind.lock().serial(), serial0);
    assert_eq!((unch1b, delta1b), (unch1, delta1 + 1));
    assert_clips_equal("shift-and-resize", &rt.state.rewind, &ref_r);

    // 2. Reorder surviving keyed `NodeId`s: carries via `prev_index` without dropping baseline.
    rt.update(|s, tx| {
        s.order = ["c", "a", "b"];
        tx.instant();
    });
    rt.frame(dt);
    record_ref(&rt, &ref_r);
    let (_, reb2, unch2, delta2) = rt.core().motion.rewind_cache_stats();
    let (car2, lkp2) = rt.core().motion.rewind_cache_carry_stats();
    assert_eq!((reb2, car2, lkp2), (reb1b + 1, car1b + 4, lkp1b));
    assert_eq!(rt.state.rewind.lock().serial(), serial0);
    assert_eq!((unch2, delta2), (unch1b, delta1b + 1));
    assert!(rt.core().motion.rewind_cache.borrow().is_baseline_synced());
    let (sa2, sb2, sc2) = {
        let c = rt.core().motion.rewind_cache.borrow();
        (c.slot_for_node(id_a).unwrap(), c.slot_for_node(id_b).unwrap(), c.slot_for_node(id_c).unwrap())
    };
    assert_eq!((sa2.0, sb2.0, sc2.0), (slot_a0.0, slot_b0.0, slot_c0.0));
    let pos_a = rt.core().tree.walk_present().position(|s| s == sa2.0 as usize).unwrap();
    let pos_b = rt.core().tree.walk_present().position(|s| s == sb2.0 as usize).unwrap();
    let pos_c = rt.core().tree.walk_present().position(|s| s == sc2.0 as usize).unwrap();
    assert!(pos_c < pos_a && pos_a < pos_b, "reordered DFS order c < a < b: ({pos_c}, {pos_a}, {pos_b})");
    assert_eq!((sa2.2, sb2.2, sc2.2), (slot_a0.2, slot_b0.2, slot_c0.2));
    assert_clips_equal("reordered", &rt.state.rewind, &ref_r);

    // 3. Unmounting a previously `was_seen` node (`c`) invalidates baseline and emits exact unmount.
    rt.update(|s, tx| {
        s.show_c = false;
        tx.instant();
    });
    rt.frame(dt);
    record_ref(&rt, &ref_r);
    let (_, _, unch3, delta3) = rt.core().motion.rewind_cache_stats();
    let (car3, lkp3) = rt.core().motion.rewind_cache_carry_stats();
    assert_eq!((unch3, delta3), (unch2, delta2));
    assert_eq!((car3, lkp3), (car2 + 3, lkp2));
    assert_eq!(rt.state.rewind.lock().serial(), serial0 + 1);
    assert_clips_equal("unmount-c", &rt.state.rewind, &ref_r);

    // 4. Direct invalidation checks: unmount omission, duplicate key, `tape_id`, `compaction_epoch`,
    //    `serial`, `delta_epoch`, and `has_secure_nodes`.
    rt.update(|s, tx| {
        s.show_extra = true;
        tx.instant();
    });
    rt.frame(dt);
    let (tape_id, epoch, serial, delta_epoch) = {
        let t = rt.state.rewind.lock();
        (t.tape_id(), t.compaction_epoch(), t.serial(), t.delta_epoch())
    };
    let resync = |rt: &mut Runtime<CarryState>| {
        let core = rt.core_mut();
        core.clock += dt;
        core.motion.rewind_cache.borrow_mut().invalidate();
        let _ = core.node_lists();
        core.motion.record_rewind_tree(core.clock, core.viewport, &core.tree, &core.paint);
    };
    {
        let core = rt.core_mut();
        let lists = core.node_lists();
        let ng = core.tree.nodes_gen().wrapping_add(1);
        let targets = lists.rewind_targets_tree(&core.tree);
        let without_last = &targets[..targets.len() - 1];
        let mut c = core.motion.rewind_cache.borrow_mut();
        assert!(!c.rebuild_for_test(tape_id, core.tree.slots_slice(), ng, epoch, serial, delta_epoch, true, false, without_last, |_| None));
        assert!(!c.is_baseline_synced());
    }
    for (tid_off, ep_off, ser_off, de_off, secure) in [
        (1, 0, 0, 0, false),
        (0, 1, 0, 0, false),
        (0, 0, 1, 0, false),
        (0, 0, 0, 1, false),
        (0, 0, 0, 0, true),
    ] {
        resync(&mut rt);
        let (tid, ep, ser, de) = {
            let t = rt.state.rewind.lock();
            (t.tape_id(), t.compaction_epoch(), t.serial(), t.delta_epoch())
        };
        let core = rt.core_mut();
        let lists = core.node_lists();
        let ng = core.tree.nodes_gen().wrapping_add(1);
        let mut c = core.motion.rewind_cache.borrow_mut();
        assert!(c.is_baseline_synced());
        assert!(!c.rebuild_for_test(
            tid + tid_off,
            core.tree.slots_slice(),
            ng,
            ep + ep_off,
            ser + ser_off,
            de + de_off,
            true,
            secure,
            lists.rewind_targets_tree(&core.tree),
            |_| None,
        ));
    }
    // Duplicate key created by colliding `extra`'s path onto `a` invalidates `baseline_synced`.
    resync(&mut rt);
    let (tid, ep, ser, de) = {
        let t = rt.state.rewind.lock();
        (t.tape_id(), t.compaction_epoch(), t.serial(), t.delta_epoch())
    };
    let a_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("a")).unwrap();
    let e_idx = rt.tree.find_slot(|n| n.key.as_deref() == Some("extra")).unwrap();
    {
        let core = rt.core_mut();
        let orig_path = core.tree.node(e_idx).path.clone();
        core.tree.node_mut(e_idx).path = core.tree.node(a_idx).path.clone();
        core.tree.nodes_changed();
        let lists = core.node_lists();
        let ng = core.tree.nodes_gen();
        let mut c = core.motion.rewind_cache.borrow_mut();
        assert!(!c.rebuild_for_test(tid, core.tree.slots_slice(), ng, ep, ser, de, true, false, lists.rewind_targets_tree(&core.tree), |_| None));
        assert!(!c.is_baseline_synced());
        core.tree.node_mut(e_idx).path = orig_path;
        core.tree.nodes_changed();
    }
    // Swapping to a new `Rewind` tape rebuilds fresh and stays consistent.
    rt.update(|s, tx| {
        s.show_extra = false;
        tx.instant();
        tx.record_rewind(Some(&s.rewind2));
    });
    rt.frame(dt);
    assert!(rt.state.rewind2.lock().serial() >= 1);
    assert!(rt.core().motion.rewind_cache.borrow().is_baseline_synced());
}
