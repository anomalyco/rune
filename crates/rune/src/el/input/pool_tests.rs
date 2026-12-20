#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::mem::size_of;
use crate::el::InputSpec;
use crate::tooling::test_alloc::{ReleaseCheck, allocs, peak_delta, watch_release};
use crate::{Cx, El, Env, Key, KeyEvent, Mods, RetainedRegion, Runtime, TextEdit, TextStyle, col, el, memo, text, text_input};

fn editor_node_text<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a String {
    &rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("input node mounted")
        .input
        .as_ref()
        .expect("input spec present")
        .edit
        .text
}

fn plain_editor_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col().size(640.0, 480.0).child(
        text_input(s, style)
            .key("editor")
            .w(600.0)
            .on_edit(|e: &mut TextEdit| e),
    )
}

#[test]
fn non_secure_text_input_recycles_box_and_string_with_zero_allocs_on_steady_typing() {
    InputSpec::clear_pool();
    InputSpec::reset_pool_stats();

    let style = TextStyle::new(14.0, 400.0);
    let mut doc = TextEdit::new("line of plain prose for steady typing\n".repeat(400));
    doc.focused = true;

    let mut rt = Runtime::new(
        doc,
        plain_editor_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );

    // Warm 4 frames so both ping-pong buffers A and B grow once past `String::clone`'s exact-fit
    // initial capacity and hold ample doubling headroom for steady-state typing.
    rt.frame(0.0);
    for w in 1..=3 {
        rt.update(|s, _| s.insert("w"));
        rt.frame(w as f64 / 60.0);
    }
    assert_eq!(InputSpec::pool_len(), 1, "retired non-secure InputSpec must enter pool");
    let ptr_b = editor_node_text(&rt, "editor").as_ptr();
    rt.update(|s, _| s.insert("w"));
    rt.frame(4.0 / 60.0);
    let ptr_a = editor_node_text(&rt, "editor").as_ptr();
    assert_ne!(ptr_a, ptr_b, "ping-pong must alternate two distinct live/pooled buffers");

    // Steady typing ping-pongs strictly between buffer B and buffer A with zero pool misses.
    InputSpec::reset_pool_stats();
    for step in 0..8 {
        rt.update(|s, _| s.insert("x"));
        rt.frame((step + 5) as f64 / 60.0);
        let cur_ptr = editor_node_text(&rt, "editor").as_ptr();
        let expected = if step % 2 == 0 { ptr_b } else { ptr_a };
        assert_eq!(cur_ptr, expected, "step {step}: steady typing must reuse pooled String allocation");
    }
    let (hits, misses) = InputSpec::pool_stats();
    assert_eq!(hits, 8, "every steady typing rebuild must hit the InputSpec pool");
    assert_eq!(misses, 0, "steady typing must incur zero InputSpec pool misses");

    // Direct `text_input(&rt.state, style)` call with a warm pooled slot reuses buffer B and
    // saves both the `Box<InputSpec>` and 15+ KiB `String` allocations compared to a cold call.
    assert_eq!(InputSpec::pool_len(), 1);
    drop(crate::text(""));
    let warm_before = allocs();
    let warm_el = text_input(&rt.state, style);
    let warm_allocs = allocs() - warm_before;
    let reused_ptr = warm_el.cold.input.as_deref().unwrap().edit.text.as_ptr();
    assert_eq!(reused_ptr, ptr_b, "warm text_input must pop pooled buffer B");
    drop(warm_el);

    InputSpec::clear_pool();
    drop(crate::text(""));
    let cold_before = allocs();
    let cold_el = text_input(&rt.state, style);
    let cold_allocs = allocs() - cold_before;
    drop(cold_el);
    assert!(
        warm_allocs + 2 <= cold_allocs,
        "warm pooled text_input must save Box<InputSpec> + String allocs (warm={warm_allocs}, cold={cold_allocs})",
    );

    drop(rt);
    assert_eq!(InputSpec::pool_len(), 0, "Runtime::drop must clear InputSpec pool");
}

struct SecureForm {
    model_sec: TextEdit,
    view_sec: TextEdit,
    inherited_sec: TextEdit,
    plain: TextEdit,
    plain_view_sec: bool,
    plain_in_sec_box: bool,
    plain_mounted: bool,
}

fn secure_form_view(s: &SecureForm, _: &mut Cx<SecureForm>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut root = col()
        .size(400.0, 300.0)
        .child(text_input(&s.model_sec, style).key("model-sec").w(200.0))
        .child(text_input(&s.view_sec, style).secure().key("view-sec").w(200.0))
        .child(col().secure().child(text_input(&s.inherited_sec, style).key("inherited-sec").w(200.0)));
    if s.plain_mounted {
        let mut field = text_input(&s.plain, style).key("plain").w(200.0);
        if s.plain_view_sec {
            field = field.secure();
        }
        if s.plain_in_sec_box {
            root = root.child(col().secure().child(field));
        } else {
            root = root.child(field);
        }
    }
    root
}

#[test]
fn secure_fields_never_pool_and_wipe_immediately_across_all_transitions() {
    InputSpec::clear_pool();

    let mut rt = Runtime::new(
        SecureForm {
            model_sec: TextEdit::new("model-secret-value-12345").secure(),
            view_sec: TextEdit::new("view-secret-value-12345"),
            inherited_sec: TextEdit::new("inherited-secret-value-12345"),
            plain: TextEdit::new("plain-draft-value-12345"),
            plain_view_sec: false,
            plain_in_sec_box: false,
            plain_mounted: true,
        },
        secure_form_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Model-secure, view-secure, and inherited-secure fields must NEVER pool and must wipe on rebuild.
    for (key, mutate) in [
        ("model-sec", (|s: &mut SecureForm| s.model_sec.replace_text("model-secret-next")) as fn(&mut SecureForm)),
        ("view-sec", (|s: &mut SecureForm| s.view_sec.replace_text("view-secret-next")) as fn(&mut SecureForm)),
        ("inherited-sec", (|s: &mut SecureForm| s.inherited_sec.replace_text("inherited-secret-next")) as fn(&mut SecureForm)),
    ] {
        let (ptr, len) = {
            let t = editor_node_text(&rt, key);
            (t.as_ptr(), t.len())
        };
        let (_, check) = watch_release(ptr, len, || {
            rt.update(|s, _| mutate(s));
            rt.frame(1.0 / 60.0);
        });
        assert_eq!(check, ReleaseCheck::Zeroed, "{key}: secure snapshot must wipe immediately on rebuild");
    }
    assert!(InputSpec::pool_len() <= 1, "secure fields must never enter InputSpec pool");

    // 2. Plain field transitioning to view `.secure()` must wipe immediately and evict any pooled slot.
    rt.update(|s, _| s.plain.insert("!"));
    rt.frame(2.0 / 60.0);
    assert_eq!(InputSpec::pool_len(), 1, "plain field warmed pool");
    let (ptr, len) = {
        let t = editor_node_text(&rt, "plain");
        (t.as_ptr(), t.len())
    };
    let (_, check) = watch_release(ptr, len, || {
        rt.update(|s, _| s.plain_view_sec = true);
        rt.frame(3.0 / 60.0);
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "plain -> .secure() must wipe old snapshot immediately");
    assert_eq!(InputSpec::pool_len(), 0, "plain -> .secure() must leave 0 pooled entries");

    // 3. Re-plain, warm pool, then move inside a `.secure()` container -> wipe + evict immediately.
    rt.update(|s, _| s.plain_view_sec = false);
    rt.frame(4.0 / 60.0);
    rt.update(|s, _| s.plain.insert("?"));
    rt.frame(5.0 / 60.0);
    assert_eq!(InputSpec::pool_len(), 1);
    let (ptr, len) = {
        let t = editor_node_text(&rt, "plain");
        (t.as_ptr(), t.len())
    };
    let (_, check) = watch_release(ptr, len, || {
        rt.update(|s, _| s.plain_in_sec_box = true);
        rt.frame(6.0 / 60.0);
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "plain -> col().secure() must wipe old snapshot immediately");
    assert_eq!(InputSpec::pool_len(), 0, "plain -> col().secure() must leave 0 pooled entries");

    // 4. Re-plain, warm pool, then unmount -> wipe + evict immediately.
    rt.update(|s, _| s.plain_in_sec_box = false);
    rt.frame(7.0 / 60.0);
    rt.update(|s, _| s.plain.insert("."));
    rt.frame(8.0 / 60.0);
    assert_eq!(InputSpec::pool_len(), 1);
    let (ptr, len) = {
        let t = editor_node_text(&rt, "plain");
        (t.as_ptr(), t.len())
    };
    let (_, check) = watch_release(ptr, len, || {
        rt.update(|s, tx| {
            s.plain_mounted = false;
            tx.instant();
        });
        rt.frame(9.0 / 60.0);
    });
    assert_eq!(check, ReleaseCheck::Zeroed, "unmounting plain field must wipe old snapshot immediately");
    assert_eq!(InputSpec::pool_len(), 0, "unmounting plain field must evict pooled slot");
}

#[test]
fn input_spec_pool_clears_on_idle_rest_cold_trim_and_runtime_drop() {
    InputSpec::clear_pool();
    let mut rt = Runtime::new(
        TextEdit::new("draft line 1\ndraft line 2"),
        plain_editor_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );

    let warm = |rt: &mut Runtime<TextEdit>, t: f64| {
        rt.update(|s, _| s.insert("a"));
        rt.frame(t);
        rt.update(|s, _| s.insert("b"));
        rt.frame(t + 1.0 / 60.0);
        assert_eq!(InputSpec::pool_len(), 1);
    };

    rt.frame(0.0);
    warm(&mut rt, 1.0);
    rt.rest();
    assert_eq!(InputSpec::pool_len(), 0, "IdleRest (`rest`) must clear InputSpec pool");

    warm(&mut rt, 2.0);
    rt.core_mut().trim_after_view_close();
    assert_eq!(InputSpec::pool_len(), 0, "ColdTrim (`trim_after_view_close`) must clear InputSpec pool");

    warm(&mut rt, 3.0);
    drop(rt);
    assert_eq!(InputSpec::pool_len(), 0, "Runtime::drop must clear InputSpec pool");
}

struct MultiCaretChangeState {
    edit: TextEdit,
    changes: usize,
}

fn multi_caret_change_view(s: &MultiCaretChangeState, _: &mut Cx<MultiCaretChangeState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col().size(320.0, 120.0).child(
        text_input(&s.edit, style)
            .key("mc")
            .w(280.0)
            .on_edit(|s: &mut MultiCaretChangeState| &mut s.edit)
            .on_input_change(|s: &mut MultiCaretChangeState, _| s.changes += 1),
    )
}

#[test]
fn multi_caret_typing_fires_on_input_change_when_last_caret_is_noop() {
    let mut edit = TextEdit::new("a b");
    edit.set_selection(0, 1); // selects `"a"`
    edit.add_selection(2, 3); // selects `"b"`
    edit.focused = true;

    let mut rt = Runtime::new(
        MultiCaretChangeState { edit, changes: 0 },
        multi_caret_change_view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Typing `'a'` replaces `"b"` -> `"a"` first (descending order) and `"a"` -> `"a"` last.
    // The net text changed (`"a b"` -> `"a a"`), so `on_input_change` must fire once.
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.text, "a a");
    assert_eq!(rt.state.changes, 1, "multi-caret edit must fire on_input_change even if final caret was a no-op");

    // Re-selecting both `"a"`s and typing `'a'` again makes zero text changes -> must not fire.
    rt.update(|s, _| {
        s.edit.set_selection(0, 1);
        s.edit.add_selection(2, 3);
    });
    rt.frame(2.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("a".into()), mods: Mods::default() });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.edit.text, "a a");
    assert_eq!(rt.state.changes, 1, "true no-op multi-caret replacement must not fire on_input_change");
}

fn make_ascii_doc(target_bytes: usize) -> String {
    let line = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"; // 64 bytes
    let lines = target_bytes / line.len();
    let mut out = line.repeat(lines);
    let rem = target_bytes.saturating_sub(out.len());
    for _ in 0..rem {
        out.push('a');
    }
    out
}

#[test]
fn large_docs_ping_pong_steady_typing_pastes_and_undo_bursts_with_zero_misses() {
    for size in [64 * 1024usize, 1024 * 1024, 2 * 1024 * 1024 + 4096] {
        InputSpec::clear_pool();
        InputSpec::reset_pool_stats();

        let mut doc = TextEdit::new(make_ascii_doc(size));
        doc.focused = true;
        let initial_len = doc.text.len();

        let mut rt = Runtime::new(
            doc,
            plain_editor_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );

        // Frame 0: unedited mount keeps exact-fit capacity (zero slack).
        rt.frame(0.0);
        assert_eq!(
            editor_node_text(&rt, "editor").capacity(),
            initial_len,
            "size={size}: unedited mount must stay exact-fit",
        );

        // Warm 2 edit frames so both ping-pong buffers hold bounded editing slack, then record both
        // distinct buffer addresses.
        rt.update(|s, _| s.insert("w"));
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.insert("w"));
        rt.frame(2.0 / 60.0);
        let ptr_a = editor_node_text(&rt, "editor").as_ptr();
        let cap_a = editor_node_text(&rt, "editor").capacity();
        assert!(
            cap_a <= rt.state.text.len() + 256 * 1024 + 4096,
            "size={size}: buffer A cap must stay bounded (cap={cap_a}, len={})",
            rt.state.text.len(),
        );

        rt.update(|s, _| s.insert("w"));
        rt.frame(3.0 / 60.0);
        let ptr_b = editor_node_text(&rt, "editor").as_ptr();
        let cap_b = editor_node_text(&rt, "editor").capacity();
        assert_ne!(ptr_a, ptr_b, "size={size}: ping-pong must alternate two live/pooled buffers");
        assert_eq!(InputSpec::pool_len(), 1);
        assert_eq!(
            InputSpec::pool_leased_bytes(),
            size_of::<InputSpec>() + size_of::<TextEdit>() + 2 * size_of::<usize>() + cap_a,
            "size={size}: pool lease must account for parked buffer capacity",
        );

        InputSpec::reset_pool_stats();
        let mut step = 0usize;
        let check_ping_pong = |rt: &Runtime<TextEdit>, step: &mut usize, label: &str| {
            let t = editor_node_text(rt, "editor");
            let expected = if *step % 2 == 0 { ptr_a } else { ptr_b };
            assert_eq!(t.as_ptr(), expected, "size={size} {label} step={step}: buffer reallocated");
            assert!(
                t.capacity() <= t.len() + 256 * 1024 + 4096,
                "size={size} {label} step={step}: unbounded cap={}",
                t.capacity(),
            );
            *step += 1;
        };

        // 1. Steady typing.
        for i in 0..6 {
            rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
            rt.frame((4 + i) as f64 / 60.0);
            check_ping_pong(&rt, &mut step, "typing");
        }

        // 2. Repeated 2 KiB pastes + Cmd+Z undo cycles.
        let paste_2k = "p".repeat(2048);
        let mut frame_idx = 10usize;
        for cycle in 0..4 {
            let before_len = rt.state.text.len();
            rt.paste(paste_2k.as_str());
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            assert_eq!(rt.state.text.len(), before_len + 2048, "size={size} paste cycle={cycle}");
            check_ping_pong(&rt, &mut step, "paste");

            rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            assert_eq!(rt.state.text.len(), before_len, "size={size} undo cycle={cycle}");
            check_ping_pong(&rt, &mut step, "undo");
        }

        // 3. Consecutive multi-step Cmd+Z undo burst.
        let base_len = rt.state.text.len();
        let chunk = "u".repeat(512);
        for k in 1..=3 {
            rt.paste(chunk.as_str());
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            assert_eq!(rt.state.text.len(), base_len + k * 512);
            check_ping_pong(&rt, &mut step, "burst-paste");
        }
        for k in (0..3).rev() {
            rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            assert_eq!(rt.state.text.len(), base_len + k * 512);
            check_ping_pong(&rt, &mut step, "burst-undo");
        }

        let (hits, misses) = InputSpec::pool_stats();
        assert_eq!(hits, step as u64, "size={size}: every edit/paste/undo must hit pool");
        assert_eq!(misses, 0, "size={size}: zero pool misses after warm-up");
        assert!(cap_b <= rt.state.text.len() + 256 * 1024 + 4096);

        drop(rt);
        assert_eq!(InputSpec::pool_len(), 0);
        assert_eq!(InputSpec::pool_leased_bytes(), 0);
    }
}

struct TwoTierState {
    large: TextEdit,
    small: [TextEdit; 5],
}

fn two_tier_view(s: &TwoTierState, _: &mut Cx<TwoTierState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let mut root = col()
        .size(640.0, 480.0)
        .child(text_input(&s.large, style).key("large").w(600.0));
    for (i, field) in s.small.iter().enumerate() {
        root = root.child(text_input(field, style).key(format!("small-{i}")).w(200.0));
    }
    root
}

struct TwoLargeState {
    a: TextEdit,
    b: TextEdit,
}

fn two_large_view(s: &TwoLargeState, _: &mut Cx<TwoLargeState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .size(640.0, 480.0)
        .child(text_input(&s.a, style).key("large-a").w(600.0))
        .child(text_input(&s.b, style).key("large-b").w(600.0))
}

#[test]
fn two_tier_pool_isolates_large_slot_replaces_single_large_and_bypasses_over_64_mib() {
    InputSpec::clear_pool();
    InputSpec::reset_pool_stats();

    // 1. Small sibling fields (including >4 fields and >1 MiB total small bytes) NEVER evict the
    // warm isolated large slot.
    let mut rt = Runtime::new(
        TwoTierState {
            large: TextEdit::new(make_ascii_doc(1024 * 1024)),
            small: [
                TextEdit::new(make_ascii_doc(300 * 1024)),
                TextEdit::new(make_ascii_doc(300 * 1024)),
                TextEdit::new(make_ascii_doc(300 * 1024)),
                TextEdit::new(make_ascii_doc(300 * 1024)),
                TextEdit::new("find query"),
            ],
        },
        two_tier_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for step in 1..=3 {
        rt.update(|s, _| s.large.insert("L"));
        rt.frame(step as f64 / 60.0);
    }
    let ptr_large_a = editor_node_text(&rt, "large").as_ptr();
    rt.update(|s, _| s.large.insert("L"));
    rt.frame(4.0 / 60.0);
    let ptr_large_b = editor_node_text(&rt, "large").as_ptr();
    assert_ne!(ptr_large_a, ptr_large_b);

    // Churn all 5 small fields across multiple frames; `large`'s buffer still ping-pongs with zero
    // reallocations despite small-tier round-robin + 1 MiB small-total evictions.
    for i in 0..5 {
        rt.update(|s, _| s.small[i].insert("q"));
        rt.frame((5 + i) as f64 / 60.0);
        let cur = editor_node_text(&rt, "large").as_ptr();
        let expected = if i % 2 == 0 { ptr_large_a } else { ptr_large_b };
        assert_eq!(cur, expected, "small field {i} churn must never evict warm large slot");
    }
    drop(rt);
    assert_eq!(InputSpec::pool_len(), 0);
    assert_eq!(InputSpec::pool_leased_bytes(), 0);

    // 2. Second large editor replaces only the single large slot and wipes the evicted buffer.
    let mut rt2 = Runtime::new(
        TwoLargeState {
            a: TextEdit::new(make_ascii_doc(1024 * 1024)),
            b: TextEdit::new(make_ascii_doc(1024 * 1024)),
        },
        two_large_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    let (ptr_a0, cap_a0) = {
        let t = editor_node_text(&rt2, "large-a");
        (t.as_ptr(), t.capacity())
    };
    let (_, cap_b0) = {
        let t = editor_node_text(&rt2, "large-b");
        (t.as_ptr(), t.capacity())
    };
    let (_, evicted_check) = watch_release(ptr_a0, cap_a0, || {
        rt2.update(|s, _| {
            s.a.insert("!");
            s.b.insert("!");
        });
        rt2.frame(1.0 / 60.0);
    });
    assert_eq!(evicted_check, ReleaseCheck::Zeroed, "evicted large slot must volatile-zero before dealloc");
    assert_eq!(InputSpec::pool_len(), 1, "at most 1 large slot may remain pooled");
    assert_eq!(
        InputSpec::pool_leased_bytes(),
        size_of::<InputSpec>() + size_of::<TextEdit>() + 2 * size_of::<usize>() + cap_b0,
        "leased bytes must reflect only the single surviving large slot",
    );

    // 3. > 64 MiB bypasses the pool, wipes immediately, and does not disturb another model's slot.
    let lease_before = InputSpec::pool_leased_bytes();
    let mut huge_edit = TextEdit::new(String::with_capacity(64 * 1024 * 1024 + 4096));
    huge_edit.text.push_str(&"H".repeat(4096));
    let huge_id = huge_edit.model_id();
    let huge_flags = super::InputModelFlags::of(&huge_edit);
    let huge_ptr = huge_edit.text.as_ptr();
    let huge_cap = huge_edit.text.capacity();
    let huge_spec = Box::new(InputSpec::new(huge_edit, huge_flags));
    let (_, huge_check) = watch_release(huge_ptr, huge_cap, || {
        InputSpec::recycle_box(huge_id, huge_spec);
    });
    assert_eq!(huge_check, ReleaseCheck::Zeroed, "> 64 MiB snapshot must bypass pool and wipe immediately");
    assert_eq!(InputSpec::pool_len(), 1, "> 64 MiB bypass must preserve other model's large slot");
    assert_eq!(InputSpec::pool_leased_bytes(), lease_before);

    drop(rt2);
    assert_eq!(InputSpec::pool_len(), 0);
    assert_eq!(InputSpec::pool_leased_bytes(), 0);
}

#[test]
fn full_volatile_wipe_and_zero_lease_on_grow_shrink_secure_unmount_trim_rest_and_drop() {
    InputSpec::clear_pool();

    // 1. Direct grow path in `refresh_view_snapshot_into` wipes old buffer before dealloc.
    let mut edit = TextEdit::new(make_ascii_doc(64 * 1024));
    let mut snap = edit.view_snapshot();
    let (grow_ptr, grow_cap) = (snap.text.as_ptr(), snap.text.capacity());
    edit.insert(&"G".repeat(128));
    let (_, grow_check) = watch_release(grow_ptr, grow_cap, || {
        edit.refresh_view_snapshot_into(&mut snap);
    });
    assert_eq!(grow_check, ReleaseCheck::Zeroed, "grow realloc must volatile-zero old capacity first");

    // 1b. Cleared pooled 1 MiB buffer growing by 1 B wipes spare capacity before `realloc` and
    //     avoids a second full 1 MiB simultaneous allocation peak.
    let mut big = TextEdit::new(make_ascii_doc(1024 * 1024));
    let mut pooled = big.view_snapshot();
    assert!(pooled.reset_for_non_secure_pool() && pooled.text == big.text);
    let (bp, bc) = (pooled.text.as_ptr(), pooled.text.capacity());
    big.insert("Q");
    let (big_peak, big_chk) = watch_release(bp, bc, || peak_delta(|| big.refresh_view_snapshot_into(&mut pooled)).1);
    assert_eq!(big_chk, ReleaseCheck::Zeroed, "cleared 1 MiB grow must wipe full spare capacity before realloc");
    assert!(big_peak < 256 * 1024, "small-shortfall grow must use realloc, got peak={big_peak}");

    // 2. End-to-end Select-All + Delete shrinks pooled 1 MiB buffer to 0 with full volatile wipe.
    let mut doc = TextEdit::new(make_ascii_doc(1024 * 1024));
    doc.focused = true;
    let mut rt = Runtime::new(doc, plain_editor_view, (640.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, _| s.insert("a"));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.insert("b"));
    rt.frame(2.0 / 60.0);
    rt.update(|s, _| s.insert("c"));
    rt.frame(3.0 / 60.0);
    // Select-All commits first (parking `pooled_ptr`), then Delete pops and shrinks it to `cap == 0`.
    let (pooled_ptr, pooled_cap) = {
        let t = editor_node_text(&rt, "editor");
        (t.as_ptr(), t.capacity())
    };
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods::CMD });
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.range(), (0, rt.state.text.len()));
    assert_ne!(editor_node_text(&rt, "editor").as_ptr(), pooled_ptr);
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    let (_, shrink_check) = watch_release(pooled_ptr, pooled_cap, || {
        rt.frame(5.0 / 60.0);
    });
    assert!(rt.state.text.is_empty(), "Select-All + Delete must clear model text");
    assert_eq!(shrink_check, ReleaseCheck::Zeroed, "Select-All + Delete must wipe old 1 MiB buffer");
    assert!(editor_node_text(&rt, "editor").is_empty());
    assert_eq!(editor_node_text(&rt, "editor").capacity(), 0);
    drop(rt);
    assert_eq!(InputSpec::pool_leased_bytes(), 0);

    // 3. `rest()`, `trim_after_view_close()`, `trim_unused()`, and `Runtime::drop` all volatile-wipe
    // parked 1 MiB buffers and drain `pool_leased_bytes()` to 0.
    let mut rt = Runtime::new(
        TextEdit::new(make_ascii_doc(1024 * 1024)),
        plain_editor_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let warm_and_park = |rt: &mut Runtime<TextEdit>, t: f64| -> (*const u8, usize) {
        rt.update(|s, _| s.insert("x"));
        rt.frame(t);
        let (ptr, cap) = {
            let txt = editor_node_text(rt, "editor");
            (txt.as_ptr(), txt.capacity())
        };
        rt.update(|s, _| s.insert("y"));
        rt.frame(t + 1.0 / 60.0);
        assert_eq!(InputSpec::pool_len(), 1);
        assert!(InputSpec::pool_leased_bytes() >= 1024 * 1024);
        (ptr, cap)
    };

    let (p, c) = warm_and_park(&mut rt, 1.0);
    let (_, chk) = watch_release(p, c, || rt.rest());
    assert_eq!(chk, ReleaseCheck::Zeroed, "rt.rest() must wipe parked large buffer");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    let (p, c) = warm_and_park(&mut rt, 2.0);
    let (_, chk) = watch_release(p, c, || rt.core_mut().trim_after_view_close());
    assert_eq!(chk, ReleaseCheck::Zeroed, "trim_after_view_close() must wipe parked large buffer");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    let (p, c) = warm_and_park(&mut rt, 3.0);
    let (_, chk) = watch_release(p, c, || rt.core_mut().trim_unused());
    assert_eq!(chk, ReleaseCheck::Zeroed, "trim_unused() must wipe parked large buffer");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    let (p, c) = warm_and_park(&mut rt, 4.0);
    let (_, chk) = watch_release(p, c, || drop(rt));
    assert_eq!(chk, ReleaseCheck::Zeroed, "Runtime::drop must wipe parked large buffer");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    // 4. `.secure()` transition and unmount on a 1 MiB field wipe immediately and drain lease to 0.
    let mut rt_sec = Runtime::new(
        SecureForm {
            model_sec: TextEdit::new("ms").secure(),
            view_sec: TextEdit::new("vs"),
            inherited_sec: TextEdit::new("is"),
            plain: TextEdit::new(make_ascii_doc(1024 * 1024)),
            plain_view_sec: false,
            plain_in_sec_box: false,
            plain_mounted: true,
        },
        secure_form_view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt_sec.frame(0.0);
    rt_sec.update(|s, _| s.plain.insert("1"));
    rt_sec.frame(1.0 / 60.0);
    assert!(InputSpec::pool_leased_bytes() >= 1024 * 1024);
    let (p, c) = {
        let t = editor_node_text(&rt_sec, "plain");
        (t.as_ptr(), t.capacity())
    };
    let (_, chk) = watch_release(p, c, || {
        rt_sec.update(|s, _| s.plain_view_sec = true);
        rt_sec.frame(2.0 / 60.0);
    });
    assert_eq!(chk, ReleaseCheck::Zeroed, "1 MiB plain -> .secure() must wipe immediately");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    rt_sec.update(|s, _| s.plain_view_sec = false);
    rt_sec.frame(3.0 / 60.0);
    rt_sec.update(|s, _| s.plain.insert("2"));
    rt_sec.frame(4.0 / 60.0);
    assert!(InputSpec::pool_leased_bytes() >= 1024 * 1024);
    let (p, c) = {
        let t = editor_node_text(&rt_sec, "plain");
        (t.as_ptr(), t.capacity())
    };
    let (_, chk) = watch_release(p, c, || {
        rt_sec.update(|s, tx| {
            s.plain_mounted = false;
            tx.instant();
        });
        rt_sec.frame(5.0 / 60.0);
    });
    assert_eq!(chk, ReleaseCheck::Zeroed, "1 MiB unmount must wipe immediately");
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
}

struct MemoSiblingState {
    doc: TextEdit,
    doc_ver: u64,
    tick: u32,
}

fn memo_sibling_view(s: &MemoSiblingState, _: &mut Cx<MemoSiblingState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .size(640.0, 480.0)
        .child(text(format!("tick {}", s.tick)).key("tick"))
        .child(memo("big-memo-doc", s.doc_ver, || {
            text_input(&s.doc, style).w(600.0)
        }))
}

struct RetainedSiblingState {
    doc: TextEdit,
    editor_region: RetainedRegion,
    sibling_region: RetainedRegion,
    tick: u32,
}

fn retained_sibling_view(s: &RetainedSiblingState, _: &mut Cx<RetainedSiblingState>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    col()
        .size(640.0, 480.0)
        .child(
            el().key("sibling-host")
                .size(200.0, 40.0)
                .retained(&s.sibling_region, |s: &RetainedSiblingState, _| {
                    // Non-text sibling whose width changes every tick forces a real dirty subtree
                    // splice/layout without contributing its own `lay_out_text` call.
                    el().key("tick").size(16.0 + s.tick as f32, 16.0)
                }),
        )
        .child(
            el().key("retained-host")
                .size(600.0, 400.0)
                .retained(&s.editor_region, move |s: &RetainedSiblingState, _| {
                    text_input(&s.doc, style).key("retained-editor").w(600.0)
                }),
        )
}

fn editor_layout_addr<S>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
        .and_then(|n| n.text_layout()).expect("editor layout present").address()
}

fn drain_text_fill<S: 'static>(rt: &mut Runtime<S>) {
    while (rt.core().anim_sources() & crate::runtime::AnimSource::TEXT_FILL) != 0 {
        rt.frame(1.0 / 60.0);
    }
    // Force one post-drain paint pass so both `PaintKeep` twin instance buffers are warmed
    // before `peak_delta` measures steady-state sibling commits (without triggering a commit).
    if let Some(fast) = rt.core_mut().paint.fast_mut() { fast.clear_idle_stamp(); }
    rt.frame(1.0 / 60.0);
}

#[test]
fn unchanged_memo_and_retained_large_inputs_skip_snapshot_clone_and_pool_insert_on_sibling_commit() {
    InputSpec::clear_pool();
    InputSpec::reset_pool_stats();

    // 1. Unchanged `memo(...)` large `text_input` on sibling commits.
    let mut rt_memo = Runtime::new(
        MemoSiblingState {
            doc: TextEdit::new(make_ascii_doc(1024 * 1024)),
            doc_ver: 1,
            tick: 0,
        },
        memo_sibling_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt_memo.frame(0.0);
    let memo_ptr = editor_node_text(&rt_memo, "big-memo-doc").as_ptr();
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    // Undrained mid-`fill_text` sibling commit: keep pointer stability and zero pool traffic
    // without a CPU-speed-sensitive peak bound while background shaping runs.
    InputSpec::reset_pool_stats();
    rt_memo.update(|s, _| s.tick += 1);
    rt_memo.frame(1.0 / 60.0);
    assert_eq!(editor_node_text(&rt_memo, "big-memo-doc").as_ptr(), memo_ptr);
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
    assert_eq!(InputSpec::pool_stats(), (0, 0));

    drain_text_fill(&mut rt_memo);
    let memo_layout = editor_layout_addr(&rt_memo, "big-memo-doc");
    InputSpec::reset_pool_stats();
    for step in 1..=3 {
        rt_memo.update(|s, _| s.tick += 1);
        let _ = crate::runtime::commit::relayout::take_lay_out_text_calls();
        let (_, peak) = peak_delta(|| rt_memo.frame(1.0 / 60.0));
        assert_eq!(
            crate::runtime::commit::relayout::take_lay_out_text_calls(),
            0,
            "memo step {step}: unchanged memo editor must skip lay_out_text",
        );
        assert_eq!(editor_layout_addr(&rt_memo, "big-memo-doc"), memo_layout);
        assert!(
            peak < 64 * 1024,
            "memo step {step}: settled unchanged memo sibling commit must not CoW-clone 1 MiB InputSpec (peak={peak})",
        );
        assert_eq!(
            editor_node_text(&rt_memo, "big-memo-doc").as_ptr(),
            memo_ptr,
            "memo step {step}: unchanged memo editor must keep original snapshot buffer",
        );
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "memo step {step}: CoW-shared memo node must never deep-clone or insert into pool",
        );
        assert_eq!(InputSpec::pool_stats(), (0, 0));
    }
    drop(rt_memo);

    // 2. Unchanged `retained` large `text_input` when only a sibling `RetainedRegion` invalidates.
    InputSpec::clear_pool();
    InputSpec::reset_pool_stats();
    let mut rt_ret = Runtime::new(
        RetainedSiblingState {
            doc: TextEdit::new(make_ascii_doc(1024 * 1024)),
            editor_region: RetainedRegion::new(),
            sibling_region: RetainedRegion::new(),
            tick: 0,
        },
        retained_sibling_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );
    rt_ret.frame(0.0);
    let ret_ptr = editor_node_text(&rt_ret, "retained-editor").as_ptr();
    assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

    drain_text_fill(&mut rt_ret);
    let ret_layout = editor_layout_addr(&rt_ret, "retained-editor");
    InputSpec::reset_pool_stats();
    for step in 1u64..=3 {
        rt_ret.update_retained(|s, tx| {
            s.tick += 1;
            tx.instant();
            s.sibling_region.invalidate();
        });
        let _ = crate::runtime::commit::relayout::take_lay_out_text_calls();
        let (_, peak) = peak_delta(|| rt_ret.frame(1.0 / 60.0));
        assert_eq!(
            crate::runtime::commit::relayout::take_lay_out_text_calls(),
            0,
            "retained step {step}: unchanged retained editor must skip lay_out_text",
        );
        assert_eq!(editor_layout_addr(&rt_ret, "retained-editor"), ret_layout);
        assert!(
            peak < 64 * 1024,
            "retained step {step}: settled sibling RetainedRegion splice must not CoW-clone 1 MiB InputSpec (peak={peak})",
        );
        let stats = rt_ret.retained_stats();
        assert_eq!(
            (stats.splices, stats.fallbacks, stats.regions_rebuilt),
            (step, 0, step),
            "retained step {step}: only sibling RetainedRegion should splice without root rebuild",
        );
        assert_eq!(
            editor_node_text(&rt_ret, "retained-editor").as_ptr(),
            ret_ptr,
            "retained step {step}: unchanged retained editor must keep original snapshot buffer",
        );
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "retained step {step}: CoW-shared retained node must never deep-clone or insert into pool",
        );
        assert_eq!(InputSpec::pool_stats(), (0, 0));
    }
    drop(rt_ret);
}

fn acquire_snapshot_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
    let style = TextStyle::new(14.0, 400.0);
    let spec = InputSpec::acquire_snapshot(s);
    col().size(640.0, 480.0).child(
        spec.into_text_input(style)
            .key("acquired")
            .w(600.0)
            .on_edit(|e: &mut TextEdit| e),
    )
}

#[test]
fn acquire_snapshot_and_into_text_input_reuse_pool_with_zero_misses_and_evict_secure() {
    std::thread::spawn(|| {
        InputSpec::clear_pool();
        InputSpec::reset_pool_stats();

        let mut doc = TextEdit::new(make_ascii_doc(128 * 1024));
        doc.focused = true;
        let initial_len = doc.text.len();

        let mut rt = Runtime::new(
            doc,
            acquire_snapshot_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );

        // Frame 0: pool miss, exact-fit capacity on unedited mount.
        rt.frame(0.0);
        assert_eq!(InputSpec::pool_stats(), (0, 1));
        assert_eq!(editor_node_text(&rt, "acquired").capacity(), initial_len);

        // Warm 3 edit frames so both ping-pong buffers hold bounded editing slack.
        for w in 1..=2 {
            rt.update(|s, _| s.insert("w"));
            rt.frame(w as f64 / 60.0);
        }
        let ptr_a = editor_node_text(&rt, "acquired").as_ptr();
        let cap_a = editor_node_text(&rt, "acquired").capacity();

        rt.update(|s, _| s.insert("w"));
        rt.frame(3.0 / 60.0);
        let ptr_b = editor_node_text(&rt, "acquired").as_ptr();
        assert_ne!(ptr_a, ptr_b);
        assert_eq!(InputSpec::pool_len(), 1);
        assert_eq!(
            InputSpec::pool_leased_bytes(),
            size_of::<InputSpec>() + size_of::<TextEdit>() + 2 * size_of::<usize>() + cap_a,
        );

        // Steady Key::Text, Ime::Commit, paste, and Cmd+Z undo ping-pong with zero pool misses.
        InputSpec::reset_pool_stats();
        let mut step = 0usize;
        let mut frame_idx = 4usize;
        let check = |rt: &Runtime<TextEdit>, step: &mut usize| {
            let t = editor_node_text(rt, "acquired");
            let expected = if *step % 2 == 0 { ptr_a } else { ptr_b };
            assert_eq!(t.as_ptr(), expected, "step {step}: acquire_snapshot reallocated");
            assert!(t.capacity() <= t.len() + 256 * 1024 + 4096);
            *step += 1;
        };

        for _ in 0..2 {
            rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            check(&rt, &mut step);
        }
        for _ in 0..2 {
            rt.ime(crate::Ime::Commit("ab".into()));
            rt.frame(frame_idx as f64 / 60.0);
            frame_idx += 1;
            check(&rt, &mut step);
        }
        let before_paste = rt.state.text.len();
        rt.paste("p".repeat(1024));
        rt.frame(frame_idx as f64 / 60.0);
        frame_idx += 1;
        assert_eq!(rt.state.text.len(), before_paste + 1024);
        check(&rt, &mut step);

        rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
        rt.frame(frame_idx as f64 / 60.0);
        assert_eq!(rt.state.text.len(), before_paste);
        check(&rt, &mut step);

        assert_eq!(InputSpec::pool_stats(), (step as u64, 0));

        // Active trim_unused releases parked capacity.
        rt.core_mut().trim_unused();
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

        // Re-warm pool, then verify secure `acquire_snapshot` evicts the model's pooled slot.
        rt.update(|s, _| s.insert("z"));
        rt.frame(20.0 / 60.0);
        assert_eq!(InputSpec::pool_len(), 1);
        rt.update(|s, _| s.set_secure(true));
        rt.frame(21.0 / 60.0);
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

        drop(rt);
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
    })
    .join()
    .unwrap();
}
