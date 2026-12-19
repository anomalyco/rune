use super::*;
#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use rune_json::json;

#[test]
fn clamped_mirror_repeating_char_replacement_and_ime_cancel_and_copy_then() {
    #[derive(Default)]
    struct State {
        edit: crate::TextEdit,
        copy_results: Vec<Result<(), crate::CopyError>>,
        use_copy_then: bool,
    }
    fn view(state: &State, _: &mut Cx<State>) -> El {
        crate::text_input(&state.edit, crate::tok::type_::BODY)
            .key("input")
            .on_edit(|s: &mut State| &mut s.edit)
            .on_input_copy(|s: &mut State, _cut, tx| {
                if s.use_copy_then {
                    let payload = s.edit.selected().to_owned();
                    tx.copy_then(payload, |s: &mut State, res, _| s.copy_results.push(res));
                }
                None
            })
    }

    let mut rt = Runtime::new(
        State {
            edit: crate::TextEdit::new("a".repeat(20_000)),
            ..Default::default()
        },
        view,
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let key = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("input"))
        .unwrap()
        .path
        .clone();
    rt.set_focus(Some(key.to_string()), true);
    let mut mirror = Mirror::default();

    // 1. Select all of "a".repeat(20_000) and replace with "a", "b", or IME compositionend of "a".
    for (inserted, via_ime) in [("a", false), ("b", false), ("a", true)] {
        rt.update(|s, _| {
            s.edit = crate::TextEdit::new("a".repeat(20_000));
            s.edit.focused = true;
            s.edit.set_selection(0, 20_000);
        });
        rt.frame(0.0);
        assert!(rt.web_context(&mut mirror) && mirror.is_clamped() && mirror.anchor == 0);
        if via_ime {
            let pre = json!({"kind":"preedit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":0, "end":mirror.focus, "text":inserted, "anchor":1, "focus":1});
            rt.web_edit(&pre, &mut mirror);
            assert_eq!(rt.state.edit.range(), (0, 20_000));
        }
        let commit = json!({"kind":"edit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":0, "end":mirror.focus, "text":inserted, "anchor":1, "focus":1});
        rt.web_edit(&commit, &mut mirror);
        assert_eq!(
            (
                &*rt.state.edit.text,
                rt.state.edit.anchor,
                rt.state.edit.focus
            ),
            (inserted, 1, 1)
        );
    }

    // 2. Cancelled compositionend (explicit `cancel: true` or empty zero-width edit) preserves the
    //    full clamped selection whether reporting the slice range or a collapsed slice edge.
    let repeated = "a".repeat(20_000);
    rt.update(|s, _| {
        s.edit = crate::TextEdit::new(repeated.clone());
        s.edit.focused = true;
        s.edit.set_selection(0, 20_000);
    });
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror) && mirror.is_clamped());
    for (anchor, focus, explicit_cancel) in [
        (0, mirror.focus, true),
        (mirror.focus, mirror.focus, true),
        (0, mirror.focus, false),
    ] {
        let pre = json!({"kind":"preedit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":0, "end":mirror.focus, "text":"あ", "anchor":1, "focus":1});
        rt.web_edit(&pre, &mut mirror);
        assert!(rt.state.edit.is_composing());
        let cancel = if explicit_cancel {
            json!({"kind":"edit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":mirror.focus, "end":mirror.focus, "text":"", "cancel":true, "anchor":anchor, "focus":focus})
        } else {
            json!({"kind":"edit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":mirror.focus, "end":mirror.focus, "text":"", "anchor":anchor, "focus":focus})
        };
        rt.web_edit(&cancel, &mut mirror);
        assert!(!rt.state.edit.is_composing());
        assert_eq!(&*rt.state.edit.text, repeated);
        assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 20_000));
    }

    // 2b. Genuine commit/paste whose text equals the exact mirrored slice (no `cancel: true`)
    //     replaces all 20,000 'a's with only the mirrored slice instead of being dropped as a no-op.
    let mirror_len = mirror.text.len();
    let mirror_copy = mirror.text.clone();
    let equal_commit = json!({"kind":"edit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":0, "end":mirror.focus, "text":mirror_copy.as_str(), "anchor":mirror.focus, "focus":mirror.focus});
    rt.web_edit(&equal_commit, &mut mirror);
    assert_eq!(rt.state.edit.text.len(), mirror_len);
    assert_eq!(&*rt.state.edit.text, mirror_copy.as_str());
    assert_eq!(
        (rt.state.edit.anchor, rt.state.edit.focus),
        (mirror_len, mirror_len)
    );

    let back = format!("HEAD{}TAIL", "z".repeat(8_000));
    let total = back.len();
    rt.update(|s, _| {
        s.edit = crate::TextEdit::new(back.clone());
        s.edit.focused = true;
        s.edit.set_selection(total, 4);
    });
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror) && mirror.is_clamped());
    let pre_b = json!({"kind":"preedit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":mirror.focus, "end":mirror.anchor, "text":"あ", "anchor":mirror.focus + 1, "focus":mirror.focus + 1});
    rt.web_edit(&pre_b, &mut mirror);
    let cancel_b = json!({"kind":"edit", "key":key.as_str(), "base":mirror.base, "expected":mirror.text.as_str(), "start":mirror.focus, "end":mirror.focus, "text":"", "anchor":mirror.anchor, "focus":mirror.focus});
    rt.web_edit(&cancel_b, &mut mirror);
    assert_eq!(
        (
            &*rt.state.edit.text,
            rt.state.edit.anchor,
            rt.state.edit.focus
        ),
        (back.as_str(), total, 4)
    );

    // 3. Plain clamped copy is consumed inline (no duplicate pending copy request), whereas
    //    `Tx::copy_then` inside `on_input_copy` stays queued until latched and fires its callback.
    assert_eq!(
        rt.web_field_clipboard(&key, false, &mut mirror).as_deref(),
        Some(&back[4..total])
    );
    rt.frame(0.0);
    assert!(rt.take_copy_request().is_none());

    rt.update(|s, _| s.use_copy_then = true);
    assert_eq!(
        rt.web_field_clipboard(&key, false, &mut mirror).as_deref(),
        Some(&back[4..total])
    );
    rt.frame(0.0);
    let write = rt
        .take_copy_request()
        .expect("copy_then write must stay queued for callback latching");
    assert_eq!(&*write, &back[4..total]);
    let id = write
        .id()
        .expect("latched copy_then write must carry a completion id");
    assert!(rt.complete_copy(id, Ok(())));
    rt.frame(0.0);
    assert_eq!(rt.state.copy_results, vec![Ok(())]);
}

#[test]
fn web_edit_preedit_tracks_utf16_caret_selection_and_paints_caret() {
    struct State {
        edit: crate::TextEdit,
    }
    fn view(state: &State, _: &mut Cx<State>) -> El {
        crate::col().size(400.0, 100.0).child(
            crate::text_input(&state.edit, crate::TextStyle::new(14.0, 400.0).lh(20.0))
                .key("input")
                .size(360.0, 32.0)
                .color(crate::Color::WHITE)
                .caret(
                    crate::Color::WHITE,
                    crate::Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 },
                )
                .on_edit(|s: &mut State| &mut s.edit),
        )
    }

    let mut edit = crate::TextEdit::new("开头中间末尾");
    let mid = "开头".len();
    edit.set_selection(mid, mid);
    edit.focused = true;
    let mut rt = Runtime::new(State { edit }, view, (400.0, 100.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    let key = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("input"))
        .unwrap()
        .path
        .to_string();
    rt.set_focus(Some(key.clone()), true);
    rt.frame(0.0);
    let mut mirror = Mirror::default();
    assert!(rt.web_context(&mut mirror));
    assert_eq!(
        (mirror.base, mirror.text.as_str(), mirror.anchor, mirror.focus),
        (0, "开头中间末尾", 2, 2)
    );

    // 1. Moving only the caret inside "zhongwen" updates preedit cursor, caret_index, and painted x.
    let mut xs = [0.0_f32; 9];
    for pos in [3usize, 8, 1, 0] {
        let ev = json!({
            "kind": "preedit",
            "key": key.as_str(),
            "base": mirror.base,
            "expected": mirror.text.as_str(),
            "start": 2,
            "end": 2,
            "text": "zhongwen",
            "anchor": 2 + pos,
            "focus": 2 + pos,
        });
        rt.web_edit(&ev, &mut mirror);
        assert_eq!(rt.state.edit.preedit(), Some(("zhongwen", Some((pos, pos)))));
        let (display, _) = rt.state.edit.display();
        assert_eq!(crate::runtime::caret_index(&rt.state.edit, &display), mid + pos);
        assert_eq!(rt.web_edit_context(&mut mirror), Some(false));
        let out = rt.frame_snapshot(0.0);
        assert!(!rt.web_context(&mut mirror));
        let (rect, byte_offset) = out
            .snapshot
            .commands
            .iter()
            .find_map(|c| match *c {
                crate::PaintCommand::Caret {
                    rect,
                    kind: crate::CaretKind::Primary,
                    byte_offset,
                    ..
                } => Some((rect, byte_offset)),
                _ => None,
            })
            .expect("expected painted primary caret during preedit");
        assert_eq!(byte_offset, Some(mid + pos));
        xs[pos] = rect[0];
    }
    assert!(
        xs[0] < xs[1] && xs[1] < xs[3] && xs[3] < xs[8],
        "expected strictly increasing caret x across 0, 1, 3, 8; got {:?}",
        [xs[0], xs[1], xs[3], xs[8]]
    );

    let commit = json!({
        "kind": "edit",
        "key": key.as_str(),
        "base": mirror.base,
        "expected": mirror.text.as_str(),
        "start": 2,
        "end": 2,
        "text": "中文",
        "anchor": 4,
        "focus": 4,
    });
    rt.web_edit(&commit, &mut mirror);
    assert!(!rt.state.edit.is_composing());
    assert_eq!(&*rt.state.edit.text, "开头中文中间末尾");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (12, 12));

    // 2. Supplementary emoji prefix + preedit: UTF-16 offsets, mid-surrogate, out-of-range, and omitted fallback.
    let mut emoji_edit = crate::TextEdit::new("a🎉");
    let emoji_end = emoji_edit.text.len();
    emoji_edit.set_selection(emoji_end, emoji_end);
    emoji_edit.focused = true;
    rt.update(|s, _| s.edit = emoji_edit);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    assert_eq!((mirror.anchor, mirror.focus), (3, 3));
    let pre = "a😀zhong";
    for (anchor, focus, expected) in [
        (Some(4usize), Some(4usize), (1, 1)),
        (Some(6), Some(6), (5, 5)),
        (Some(5), Some(5), (pre.len(), pre.len())),
        (Some(1), Some(1), (pre.len(), pre.len())),
        (Some(99), Some(99), (pre.len(), pre.len())),
        (None, None, (pre.len(), pre.len())),
    ] {
        let ev = match (anchor, focus) {
            (Some(a), Some(f)) => json!({
                "kind": "preedit",
                "key": key.as_str(),
                "base": mirror.base,
                "expected": mirror.text.as_str(),
                "start": 3,
                "end": 3,
                "text": pre,
                "anchor": a,
                "focus": f,
            }),
            _ => json!({
                "kind": "preedit",
                "key": key.as_str(),
                "base": mirror.base,
                "expected": mirror.text.as_str(),
                "start": 3,
                "end": 3,
                "text": pre,
            }),
        };
        rt.web_edit(&ev, &mut mirror);
        assert_eq!(rt.state.edit.preedit(), Some((pre, Some(expected))));
    }

    // 3. Non-collapsed forward and backward preedit selections map to ordered UTF-8 byte ranges.
    let mut jp_edit = crate::TextEdit::new("ab");
    jp_edit.set_selection(1, 1);
    jp_edit.focused = true;
    rt.update(|s, _| s.edit = jp_edit);
    rt.frame(0.0);
    assert!(rt.web_context(&mut mirror));
    for (anchor, focus, expected) in [(1, 3, (0, 6)), (4, 2, (3, 9))] {
        let ev = json!({
            "kind": "preedit",
            "key": key.as_str(),
            "base": mirror.base,
            "expected": mirror.text.as_str(),
            "start": 1,
            "end": 1,
            "text": "日本語",
            "anchor": anchor,
            "focus": focus,
        });
        rt.web_edit(&ev, &mut mirror);
        assert_eq!(rt.state.edit.preedit(), Some(("日本語", Some(expected))));
    }
}
