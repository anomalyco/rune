use crate::el::InputSpec;
use crate::tooling::test_alloc::{ReleaseCheck, allocs, watch_release};
use crate::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, text_input};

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