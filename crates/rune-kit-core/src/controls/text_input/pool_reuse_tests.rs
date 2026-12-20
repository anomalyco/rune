use std::cell::Cell;

use rune::el::InputSpec;
use rune::text::ParagraphLayout;
use rune::{
    Cx, El, Env, Ime, Key, KeyEvent, Mods, RetainedRegion, Runtime, TextEdit, Tracked, col, el,
    memo, region, text,
};

use super::{TextArea, TextField, TextInput};
#[cfg(feature = "code-editor")]
use crate::CodeEditor;
use crate::Kit;

const SMALL_DOC_BYTES: usize = 128 * 1024;
const LARGE_DOC_BYTES: usize = 1536 * 1024;
const MAX_BOUNDED_SLACK: usize = 256 * 1024 + 4096;

fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f).join().unwrap();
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

#[derive(Default)]
struct SnapshotProbe {
    last: Cell<(usize, usize, usize)>,
}

impl SnapshotProbe {
    fn record(&self, spec: &InputSpec) {
        self.last.set((
            spec.edit.text.as_ptr().addr(),
            spec.edit.text.capacity(),
            spec.edit.text.len(),
        ));
    }

    fn get(&self) -> (usize, usize, usize) {
        self.last.get()
    }
}

#[derive(Clone, Copy, Debug)]
enum ControlKind {
    TextArea,
    TextInput,
    TextField,
    #[cfg(feature = "code-editor")]
    CodeEditor,
}

struct EditorState {
    kind: ControlKind,
    edit: TextEdit,
    probe: SnapshotProbe,
}

fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
    let k = Kit::neutral(true);
    let built = match s.kind {
        ControlKind::TextArea => {
            let ctl = TextArea::new(&s.edit).rows(4).on_edit(|s: &mut EditorState| &mut s.edit);
            s.probe.record(&ctl.spec);
            ctl.build(&k)
        }
        ControlKind::TextInput => {
            let ctl = TextInput::new(&s.edit).on_edit(|s: &mut EditorState| &mut s.edit);
            s.probe.record(&ctl.spec);
            ctl.build(&k)
        }
        ControlKind::TextField => {
            let ctl = TextField::new("Doc", &s.edit).on_edit(|s: &mut EditorState| &mut s.edit);
            s.probe.record(&ctl.spec);
            ctl.build(&k)
        }
        #[cfg(feature = "code-editor")]
        ControlKind::CodeEditor => {
            let ctl = CodeEditor::new(&s.edit).rows(4).on_edit(|s: &mut EditorState| &mut s.edit);
            s.probe.record(&ctl.spec);
            ctl.build(&k)
        }
    };
    col().size(640.0, 480.0).child(built.key("field"))
}

fn verify_control_ping_pong(kind: ControlKind, size: usize) {
    InputSpec::clear_pool();

    let mut edit = TextEdit::new(make_ascii_doc(size));
    edit.focused = true;
    let initial_len = edit.text.len();

    let mut rt = Runtime::new(
        EditorState { kind, edit, probe: SnapshotProbe::default() },
        editor_view,
        (640.0, 480.0),
        Env::new(true, 1.0),
    );

    // Frame 0: unedited mount keeps exact-fit capacity (zero slack) in the live mounted node.
    rt.frame(0.0);
    let (ptr0, cap0, len0) = rt.state.probe.get();
    assert_eq!(len0, initial_len, "{kind:?} size={size}: initial len mismatch");
    assert_eq!(cap0, initial_len, "{kind:?} size={size}: unedited mount must stay exact-fit");
    assert_eq!(
        rt.input_snapshot_buffer("field"),
        Some((ptr0, cap0)),
        "{kind:?} size={size}: live mounted node must hold exact snapshot buffer",
    );

    // Warm 3 edit frames so both ping-pong buffers hold bounded editing slack.
    rt.update(|s, _| s.edit.insert("w"));
    rt.frame(1.0 / 60.0);
    rt.update(|s, _| s.edit.insert("w"));
    rt.frame(2.0 / 60.0);
    let (ptr_a, cap_a, len_a) = rt.state.probe.get();
    assert!(
        cap_a <= len_a + MAX_BOUNDED_SLACK,
        "{kind:?} size={size}: buffer A cap exceeded bound (cap={cap_a}, len={len_a})",
    );

    rt.update(|s, _| s.edit.insert("w"));
    rt.frame(3.0 / 60.0);
    let (ptr_b, cap_b, len_b) = rt.state.probe.get();
    assert_ne!(ptr_a, ptr_b, "{kind:?} size={size}: ping-pong must alternate two distinct buffers");
    assert!(
        cap_b <= len_b + MAX_BOUNDED_SLACK,
        "{kind:?} size={size}: buffer B cap exceeded bound (cap={cap_b}, len={len_b})",
    );
    assert_eq!(InputSpec::pool_len(), 1, "{kind:?} size={size}: one warm slot must be parked");
    assert_eq!(
        InputSpec::pool_leased_bytes(),
        std::mem::size_of::<InputSpec>()
            + std::mem::size_of::<TextEdit>()
            + 2 * std::mem::size_of::<usize>()
            + cap_a,
        "{kind:?} size={size}: pool lease must match parked buffer A",
    );

    let mut step = 0usize;
    let mut frame_idx = 4usize;
    let check_ping_pong = |rt: &Runtime<EditorState>, step: &mut usize, label: &str| {
        let (ptr, cap, len) = rt.state.probe.get();
        let expected = if *step % 2 == 0 { ptr_a } else { ptr_b };
        assert_eq!(
            ptr, expected,
            "{kind:?} size={size} {label} step={step}: snapshot buffer reallocated instead of ping-ponging",
        );
        assert_eq!(len, rt.state.edit.text.len(), "{kind:?} size={size} {label} step={step}: len mismatch");
        assert!(
            cap <= len + MAX_BOUNDED_SLACK,
            "{kind:?} size={size} {label} step={step}: unbounded slack (cap={cap}, len={len})",
        );
        assert_eq!(
            rt.input_snapshot_buffer("field"),
            Some((expected, cap)),
            "{kind:?} size={size} {label} step={step}: live mounted node diverged from ping-pong buffer",
        );
        *step += 1;
    };

    // 1. Real Key::Text typing sequence.
    for _ in 0..4 {
        let before = rt.state.edit.text.len();
        rt.key(KeyEvent { key: Key::Text("x".into()), mods: Mods::default() });
        rt.frame(frame_idx as f64 / 60.0);
        frame_idx += 1;
        assert_eq!(rt.state.edit.text.len(), before + 1);
        check_ping_pong(&rt, &mut step, "key-text");
    }

    // 2. Real Ime::Commit sequence.
    for _ in 0..4 {
        let before = rt.state.edit.text.len();
        rt.ime(Ime::Commit("ab".into()));
        rt.frame(frame_idx as f64 / 60.0);
        frame_idx += 1;
        assert_eq!(rt.state.edit.text.len(), before + 2);
        check_ping_pong(&rt, &mut step, "ime-commit");
    }

    // 3. Real paste + Cmd+Z undo cycles.
    let paste_chunk = "p".repeat(2048);
    for cycle in 0..3 {
        let before = rt.state.edit.text.len();
        rt.paste(paste_chunk.as_str());
        rt.frame(frame_idx as f64 / 60.0);
        frame_idx += 1;
        assert_eq!(rt.state.edit.text.len(), before + 2048, "{kind:?} size={size} paste cycle={cycle}");
        check_ping_pong(&rt, &mut step, "paste");

        rt.key(KeyEvent { key: Key::Command('z'), mods: Mods::CMD });
        rt.frame(frame_idx as f64 / 60.0);
        frame_idx += 1;
        assert_eq!(rt.state.edit.text.len(), before, "{kind:?} size={size} undo cycle={cycle}");
        check_ping_pong(&rt, &mut step, "undo");
    }

    drop(rt);
    assert_eq!(InputSpec::pool_len(), 0);
    assert_eq!(InputSpec::pool_leased_bytes(), 0);
}

#[test]
fn kit_controls_ping_pong_snapshot_buffers_across_small_and_large_docs() {
    on_fresh_thread(|| {
        let kinds = [
            ControlKind::TextArea,
            ControlKind::TextInput,
            ControlKind::TextField,
            #[cfg(feature = "code-editor")]
            ControlKind::CodeEditor,
        ];
        for kind in kinds {
            for size in [SMALL_DOC_BYTES, LARGE_DOC_BYTES] {
                verify_control_ping_pong(kind, size);
            }
        }
    });
}

#[test]
fn kit_secure_fields_never_pool_and_evict_on_secure_transition() {
    on_fresh_thread(|| {
        struct SecureState {
            model_sec_input: TextEdit,
            model_sec_area: TextEdit,
            model_sec_field: TextEdit,
            #[cfg(feature = "code-editor")]
            model_sec_code: TextEdit,
            plain_input: TextEdit,
            plain_input_view_secure: bool,
            plain_area: TextEdit,
            plain_area_view_secure: bool,
        }

        fn view(s: &SecureState, _: &mut Cx<SecureState>) -> El {
            let k = Kit::neutral(true);
            let mut plain_in = TextInput::new(&s.plain_input);
            if s.plain_input_view_secure {
                plain_in = plain_in.secure();
            }
            let mut plain_ar = TextArea::new(&s.plain_area).rows(3).build(&k).key("plain-area");
            if s.plain_area_view_secure {
                plain_ar = plain_ar.secure();
            }
            let root = col()
                .size(480.0, 400.0)
                .child(TextInput::new(&s.model_sec_input).build(&k).key("sec-in"))
                .child(TextArea::new(&s.model_sec_area).rows(2).build(&k).key("sec-area"))
                .child(TextField::new("Secret", &s.model_sec_field).build(&k).key("sec-field"))
                .child(plain_in.build(&k).key("plain-in"))
                .child(plain_ar);
            #[cfg(feature = "code-editor")]
            let root = root.child(CodeEditor::new(&s.model_sec_code).rows(2).build(&k).key("sec-code"));
            root
        }

        InputSpec::clear_pool();
        let mut rt = Runtime::new(
            SecureState {
                model_sec_input: TextEdit::new("secret-input-token").secure(),
                model_sec_area: TextEdit::new("secret-area-token").secure(),
                model_sec_field: TextEdit::new("secret-field-token").secure(),
                #[cfg(feature = "code-editor")]
                model_sec_code: TextEdit::new("secret-code-token").secure(),
                plain_input: TextEdit::new("plain-input-draft"),
                plain_input_view_secure: false,
                plain_area: TextEdit::new(make_ascii_doc(SMALL_DOC_BYTES)),
                plain_area_view_secure: false,
            },
            view,
            (480.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

        // 1. Transition the two plain fields to view `.secure()`, then edit every model-secure
        //    control across frames and verify zero entries ever enter the pool.
        rt.update(|s, _| {
            s.plain_input_view_secure = true;
            s.plain_area_view_secure = true;
        });
        rt.frame(1.0 / 60.0);
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

        rt.update(|s, _| {
            s.model_sec_input.replace_text("secret-input-next");
            s.model_sec_area.replace_text("secret-area-next");
            s.model_sec_field.replace_text("secret-field-next");
            #[cfg(feature = "code-editor")]
            s.model_sec_code.replace_text("secret-code-next");
        });
        rt.frame(2.0 / 60.0);
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "all secure kit controls must leave 0 pooled entries and 0 leased bytes",
        );

        // 2. Warm a plain TextInput and TextArea, then transition to `.secure()` -> immediate eviction.
        rt.update(|s, _| {
            s.plain_input_view_secure = false;
            s.plain_area_view_secure = false;
        });
        rt.frame(3.0 / 60.0);
        rt.update(|s, _| {
            s.plain_input.insert("!");
            s.plain_area.insert("!");
        });
        rt.frame(4.0 / 60.0);
        assert_eq!(InputSpec::pool_len(), 2, "plain kit fields warmed pool");
        assert!(InputSpec::pool_leased_bytes() >= SMALL_DOC_BYTES);

        rt.update(|s, _| {
            s.plain_input_view_secure = true;
            s.plain_area_view_secure = true;
        });
        rt.frame(5.0 / 60.0);
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "plain -> .secure() transition must evict parked kit pool slots",
        );

        drop(rt);
        assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
    });
}

#[test]
fn unchanged_memo_and_retained_kit_editors_skip_snapshot_clone_and_pool_insert() {
    on_fresh_thread(|| {
        fn check_memo_and_retained(use_code_editor: bool) {
            struct MemoState {
                doc: TextEdit,
                doc_ver: u64,
                tick: u32,
                use_code_editor: bool,
                builds: Cell<usize>,
            }

            fn memo_view(s: &MemoState, _: &mut Cx<MemoState>) -> El {
                let k = Kit::neutral(true);
                col()
                    .size(640.0, 480.0)
                    .child(text(format!("tick {}", s.tick)).key("tick"))
                    .child(memo("kit-memo-editor", s.doc_ver, || {
                        s.builds.set(s.builds.get() + 1);
                        #[cfg(feature = "code-editor")]
                        if s.use_code_editor {
                            return CodeEditor::new(&s.doc).rows(4).build(&k);
                        }
                        let _ = s.use_code_editor;
                        TextArea::new(&s.doc).rows(4).build(&k)
                    }))
            }

            InputSpec::clear_pool();
            let mut rt_memo = Runtime::new(
                MemoState {
                    doc: TextEdit::new(make_ascii_doc(LARGE_DOC_BYTES)),
                    doc_ver: 1,
                    tick: 0,
                    use_code_editor,
                    builds: Cell::new(0),
                },
                memo_view,
                (640.0, 480.0),
                Env::new(true, 1.0),
            );
            rt_memo.frame(0.0);
            assert_eq!(rt_memo.state.builds.get(), 1);
            let (mounted_ptr_0, mounted_cap_0) = rt_memo
                .input_snapshot_buffer("kit-memo-editor")
                .expect("mounted memo input");
            assert_eq!(
                mounted_cap_0, LARGE_DOC_BYTES,
                "initial mounted memo node must keep exact-fit 1.5 MiB capacity",
            );
            assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

            for step in 1..=3 {
                rt_memo.update(|s, _| s.tick += 1);
                rt_memo.frame(step as f64 / 60.0);
                assert_eq!(rt_memo.state.builds.get(), 1, "memo editor must not rebuild on sibling tick");
                assert_eq!(
                    rt_memo.input_snapshot_buffer("kit-memo-editor"),
                    Some((mounted_ptr_0, mounted_cap_0)),
                    "memo step {step}: live mounted node must keep frame-0 1.5 MiB buffer with zero CoW clone",
                );
                assert_eq!(
                    (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
                    (0, 0),
                    "unchanged memo kit editor must never CoW-clone or insert into pool",
                );
            }
            drop(rt_memo);

            struct RetainedState {
                doc: TextEdit,
                editor_region: RetainedRegion,
                sibling_region: RetainedRegion,
                tick: u32,
                use_code_editor: bool,
                builds: Cell<usize>,
            }

            fn retained_view(s: &RetainedState, _: &mut Cx<RetainedState>) -> El {
                col()
                    .size(640.0, 480.0)
                    .child(
                        el().key("sibling-host")
                            .size(200.0, 40.0)
                            .retained(&s.sibling_region, |s: &RetainedState, _| {
                                text(format!("tick {}", s.tick)).key("tick")
                            }),
                    )
                    .child(
                        el().key("retained-host")
                            .size(600.0, 400.0)
                            .retained(&s.editor_region, |s: &RetainedState, _| {
                                let k = Kit::neutral(true);
                                s.builds.set(s.builds.get() + 1);
                                #[cfg(feature = "code-editor")]
                                if s.use_code_editor {
                                    return CodeEditor::new(&s.doc).rows(4).build(&k).key("retained-editor");
                                }
                                let _ = s.use_code_editor;
                                TextArea::new(&s.doc).rows(4).build(&k).key("retained-editor")
                            }),
                    )
            }

            InputSpec::clear_pool();
            let mut rt_ret = Runtime::new(
                RetainedState {
                    doc: TextEdit::new(make_ascii_doc(LARGE_DOC_BYTES)),
                    editor_region: RetainedRegion::new(),
                    sibling_region: RetainedRegion::new(),
                    tick: 0,
                    use_code_editor,
                    builds: Cell::new(0),
                },
                retained_view,
                (640.0, 480.0),
                Env::new(true, 1.0),
            );
            rt_ret.frame(0.0);
            assert_eq!(rt_ret.state.builds.get(), 1);
            let (ret_ptr_0, ret_cap_0) = rt_ret
                .input_snapshot_buffer("retained-editor")
                .expect("mounted retained input");
            assert_eq!(
                ret_cap_0, LARGE_DOC_BYTES,
                "initial mounted retained node must keep exact-fit 1.5 MiB capacity",
            );
            assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));

            for step in 1u64..=3 {
                rt_ret.update_retained(|s, tx| {
                    s.tick += 1;
                    tx.instant();
                    s.sibling_region.invalidate();
                });
                rt_ret.frame(step as f64 / 60.0);
                let stats = rt_ret.retained_stats();
                assert_eq!(
                    (stats.splices, stats.fallbacks, stats.regions_rebuilt),
                    (step, 0, step),
                    "only sibling RetainedRegion should splice without root rebuild",
                );
                assert_eq!(rt_ret.state.builds.get(), 1, "retained kit editor must stay un-rebuilt");
                assert_eq!(
                    rt_ret.input_snapshot_buffer("retained-editor"),
                    Some((ret_ptr_0, ret_cap_0)),
                    "retained step {step}: live mounted node must keep frame-0 1.5 MiB buffer with zero CoW clone",
                );
                assert_eq!(
                    (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
                    (0, 0),
                    "unchanged retained kit editor must never CoW-clone or insert into pool",
                );
            }
            drop(rt_ret);
        }

        check_memo_and_retained(false);
        #[cfg(feature = "code-editor")]
        check_memo_and_retained(true);
    });
}

#[test]
fn five_small_text_inputs_never_evict_isolated_large_kit_editor_slot() {
    on_fresh_thread(|| {
        fn check_isolation(use_code_editor: bool) {
            struct TwoTierKitState {
                large: TextEdit,
                small: [TextEdit; 5],
                use_code_editor: bool,
                large_probe: SnapshotProbe,
            }

            fn build_large(s: &TwoTierKitState, k: &Kit) -> El {
                #[cfg(feature = "code-editor")]
                if s.use_code_editor {
                    let ed = CodeEditor::new(&s.large).rows(4);
                    s.large_probe.record(&ed.spec);
                    return ed.build(k).key("large");
                }
                let _ = s.use_code_editor;
                let ta = TextArea::new(&s.large).rows(4);
                s.large_probe.record(&ta.spec);
                ta.build(k).key("large")
            }

            fn view(s: &TwoTierKitState, _: &mut Cx<TwoTierKitState>) -> El {
                let k = Kit::neutral(true);
                let mut root = col().size(640.0, 480.0).child(build_large(s, &k));
                for (i, field) in s.small.iter().enumerate() {
                    root = root.child(TextInput::new(field).build(&k).key(format!("small-{i}")));
                }
                root
            }

            InputSpec::clear_pool();
            let mut rt = Runtime::new(
                TwoTierKitState {
                    large: TextEdit::new(make_ascii_doc(LARGE_DOC_BYTES)),
                    small: [
                        TextEdit::new(make_ascii_doc(280 * 1024)),
                        TextEdit::new(make_ascii_doc(280 * 1024)),
                        TextEdit::new(make_ascii_doc(280 * 1024)),
                        TextEdit::new(make_ascii_doc(280 * 1024)),
                        TextEdit::new("find query"),
                    ],
                    use_code_editor,
                    large_probe: SnapshotProbe::default(),
                },
                view,
                (640.0, 480.0),
                Env::new(true, 1.0),
            );

            rt.frame(0.0);
            for step in 1..=3 {
                rt.update(|s, _| s.large.insert("L"));
                rt.frame(step as f64 / 60.0);
            }
            let ptr_large_a = rt.state.large_probe.get().0;
            rt.update(|s, _| s.large.insert("L"));
            rt.frame(4.0 / 60.0);
            let ptr_large_b = rt.state.large_probe.get().0;
            assert_ne!(ptr_large_a, ptr_large_b);

            // Alternating 5 small TextInput sibling fields (exceeding the 4 small slots and 1 MiB
            // small total cap) must never evict the isolated 1.5 MiB large slot.
            for i in 0..5 {
                rt.update(|s, _| s.small[i].insert("q"));
                rt.frame((5 + i) as f64 / 60.0);
                let cur = rt.state.large_probe.get().0;
                let expected = if i % 2 == 0 { ptr_large_a } else { ptr_large_b };
                assert_eq!(
                    cur, expected,
                    "small TextInput {i} churn must never evict isolated large editor slot",
                );
                assert_eq!(
                    rt.input_snapshot_buffer("large").map(|(p, _)| p),
                    Some(expected),
                    "small TextInput {i} churn: live mounted large node must match expected ping-pong buffer",
                );
            }

            drop(rt);
            assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
        }

        check_isolation(false);
        #[cfg(feature = "code-editor")]
        check_isolation(true);
    });
}

#[test]
fn kit_pool_releases_parked_capacity_on_rest_trim_hook_and_drop() {
    on_fresh_thread(|| {
        InputSpec::clear_pool();

        let mut rt = Runtime::new(
            EditorState {
                kind: ControlKind::TextArea,
                edit: TextEdit::new(make_ascii_doc(LARGE_DOC_BYTES)),
                probe: SnapshotProbe::default(),
            },
            editor_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let warm_and_park = |rt: &mut Runtime<EditorState>, t: f64| {
            rt.update(|s, _| s.edit.insert("x"));
            rt.frame(t);
            rt.update(|s, _| s.edit.insert("y"));
            rt.frame(t + 1.0 / 60.0);
            assert_eq!(InputSpec::pool_len(), 1);
            assert!(InputSpec::pool_leased_bytes() >= LARGE_DOC_BYTES);
        };

        // 1. Solo `rt.rest()` fires thread rest hooks and drains parked capacity to 0.
        warm_and_park(&mut rt, 1.0);
        rt.rest();
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "rt.rest() must release parked kit snapshot capacity",
        );

        // 2. Resting while a sibling Runtime stays active on this thread runs thread trim hooks
        //    (the same hook list invoked by `RuntimeCore::trim_unused()`), draining parked capacity.
        fn sibling_view(_: &(), _: &mut Cx<()>) -> El {
            col().size(120.0, 60.0).child(text("alive"))
        }
        let mut sibling = Runtime::new((), sibling_view, (120.0, 60.0), Env::new(true, 1.0));
        sibling.frame(0.0);
        warm_and_park(&mut rt, 2.0);
        rt.rest();
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "thread trim hook pass must release parked kit snapshot capacity",
        );
        drop(sibling);

        // 3. `drop(rt)` releases parked capacity cleanly.
        warm_and_park(&mut rt, 3.0);
        drop(rt);
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0),
            "drop(rt) must release parked kit snapshot capacity",
        );
    });
}

#[test]
fn changed_memo_and_region_textarea_preserves_edit_hint_and_reuses_snapshot_buffer() {
    on_fresh_thread(|| {
        fn check(use_memo: bool) {
            struct CachedAreaState {
                doc: Tracked<TextEdit>,
                tick: u32,
                use_memo: bool,
                builds: Cell<usize>,
                probe: SnapshotProbe,
            }

            fn view(s: &CachedAreaState, _: &mut Cx<CachedAreaState>) -> El {
                let k = Kit::neutral(true);
                let build = || {
                    s.builds.set(s.builds.get() + 1);
                    let ctl = TextArea::new(&s.doc)
                        .rows(14)
                        .on_edit(|s: &mut CachedAreaState| &mut *s.doc);
                    s.probe.record(&ctl.spec);
                    ctl.build(&k)
                };
                let editor = if s.use_memo {
                    memo("doc", &*s.doc, build)
                } else {
                    region("doc", build)
                };
                col()
                    .size(680.0, 470.0)
                    .child(text(format!("tick {}", s.tick)).key("tick"))
                    .child(editor)
            }

            let tag = if use_memo { "memo" } else { "region" };
            InputSpec::clear_pool();
            let mut doc = TextEdit::new(make_ascii_doc(SMALL_DOC_BYTES));
            doc.focused = true;
            doc.anchor = 2;
            doc.focus = 2;

            let mut rt = Runtime::new(
                CachedAreaState {
                    doc: Tracked::new(doc),
                    tick: 0,
                    use_memo,
                    builds: Cell::new(0),
                    probe: SnapshotProbe::default(),
                },
                view,
                (680.0, 470.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);

            let assert_preserved = |rt: &Runtime<CachedAreaState>, label: &str| -> (usize, usize) {
                let (probe_ptr, probe_cap, probe_len) = rt.state.probe.get();
                assert_eq!(probe_len, rt.state.doc.text.len(), "{label}: len mismatch");
                assert_eq!(
                    rt.input_snapshot_buffer("doc"),
                    Some((probe_ptr, probe_cap)),
                    "{label}: mounted TextArea must share snapshot buffer without cloning",
                );
                let focused = rt.core().focused_input().expect("focused TextArea input");
                assert_eq!(focused.edit.text.as_ptr().addr(), probe_ptr);
                assert!(
                    focused.edit.text == rt.state.doc.text,
                    "{label}: mounted snapshot text must match live model",
                );
                let want_hash = TextEdit::hash_bytes(rt.state.doc.text.as_bytes());
                assert_eq!(focused.edit.certified_text_hash(), Some(want_hash));
                assert_eq!(
                    ParagraphLayout::hint_content_hash(focused.edit.text.as_str()),
                    Some(want_hash),
                    "{label}: edit hint must survive borrowed flatten",
                );
                (probe_ptr, probe_cap)
            };

            let mut ptr_a = 0;
            let mut ptr_b = 0;
            for step in 1..=8usize {
                let before = rt.state.doc.text.len();
                rt.ime(Ime::Commit("Q".into()));
                rt.frame(step as f64 / 60.0);
                assert_eq!(rt.state.doc.text.len(), before + 1);
                assert_eq!(rt.state.doc.focus, 2 + step);
                let (ptr, cap) = assert_preserved(&rt, &format!("{tag}/edit-{step}"));
                assert!(cap <= before + 1 + MAX_BOUNDED_SLACK);
                assert_eq!(InputSpec::pool_len(), 1);
                if step == 3 {
                    ptr_a = ptr;
                } else if step == 4 {
                    ptr_b = ptr;
                    assert_ne!(ptr_a, ptr_b);
                } else if step >= 5 {
                    let expected = if step % 2 == 1 { ptr_a } else { ptr_b };
                    assert_eq!(ptr, expected, "{tag}/edit-{step}: must ping-pong pooled buffers");
                }
            }

            // Blur, refocus, and edit again without corrupting or cloning the shared snapshot.
            rt.update(|s, tx| {
                s.doc.focused = false;
                tx.blur();
            });
            rt.frame(9.0 / 60.0);
            assert!(rt.core().focused_input().is_none());
            rt.update(|s, _| s.doc.focused = true);
            rt.frame(10.0 / 60.0);
            assert!(rt.core().focused_input().is_some());

            let before = rt.state.doc.text.len();
            rt.ime(Ime::Commit("Q".into()));
            rt.frame(11.0 / 60.0);
            assert_eq!(rt.state.doc.text.len(), before + 1);
            let steady_buf = assert_preserved(&rt, &format!("{tag}/after-refocus"));

            // Sibling-only tick hits cache without rebuilding or changing the snapshot buffer.
            let builds_before = rt.state.builds.get();
            rt.update(|s, _| s.tick += 1);
            rt.frame(12.0 / 60.0);
            assert_eq!(rt.state.builds.get(), builds_before);
            assert_eq!(rt.input_snapshot_buffer("doc"), Some(steady_buf));

            // Direct same-length replacement refreshes the certified hash and edit hint live.
            let before_hash = TextEdit::hash_bytes(rt.state.doc.text.as_bytes());
            let before_builds = rt.state.builds.get();
            rt.update(|s, _| s.doc.text.replace_range(0..1, "Z"));
            rt.frame(13.0 / 60.0);
            assert_ne!(TextEdit::hash_bytes(rt.state.doc.text.as_bytes()), before_hash);
            assert_eq!(rt.state.builds.get(), before_builds + 1);
            let _ = assert_preserved(&rt, &format!("{tag}/same-len"));

            drop(rt);
            assert_eq!((InputSpec::pool_len(), InputSpec::pool_leased_bytes()), (0, 0));
        }

        check(false);
        check(true);
    });
}

#[test]
fn kit_editor_builders_acquire_certified_snapshots_for_plain_text_only() {
    on_fresh_thread(|| {
        InputSpec::clear_pool();
        let plain = TextEdit::new("hello world\nsecond line");
        let want = Some(TextEdit::hash_bytes(plain.text.as_bytes()));
        assert_eq!(TextInput::new(&plain).spec.edit.certified_text_hash(), want);
        assert_eq!(TextArea::new(&plain).spec.edit.certified_text_hash(), want);
        assert_eq!(TextField::new("Label", &plain).spec.edit.certified_text_hash(), want);
        #[cfg(feature = "code-editor")]
        assert_eq!(CodeEditor::new(&plain).spec.edit.certified_text_hash(), want);

        let sec = TextEdit::new("secret-value").secure();
        assert_eq!(TextInput::new(&sec).spec.edit.certified_text_hash(), None);
        assert_eq!(TextArea::new(&sec).spec.edit.certified_text_hash(), None);
        assert_eq!(TextField::new("Label", &sec).spec.edit.certified_text_hash(), None);
        #[cfg(feature = "code-editor")]
        assert_eq!(CodeEditor::new(&sec).spec.edit.certified_text_hash(), None);

        let empty = TextEdit::new("");
        assert_eq!(TextInput::new(&empty).spec.edit.certified_text_hash(), None);
        assert_eq!(TextArea::new(&empty).spec.edit.certified_text_hash(), None);
        assert_eq!(TextField::new("Label", &empty).spec.edit.certified_text_hash(), None);
        #[cfg(feature = "code-editor")]
        assert_eq!(CodeEditor::new(&empty).spec.edit.certified_text_hash(), None);
        InputSpec::clear_pool();
    });
}
