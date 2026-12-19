use std::cell::Cell;

use crate::cold::SharedBox;
use crate::el::InputSpec;
use crate::text::ParagraphLayout;
use crate::tooling::test_alloc::{ReleaseCheck, watch_release};
use crate::{
    Color, Cx, El, Env, Runtime, TextEdit, TextStyle, Tracked, col, memo, region, text, text_input,
};

const DOC_BYTES: usize = 128 * 1024;

fn make_doc(target_bytes: usize) -> String {
    let line = "words here. words here. words here. words here. words here. abc\n";
    let mut out = line.repeat(target_bytes / line.len());
    while out.len() < target_bytes {
        out.push('a');
    }
    out
}

fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f).join().unwrap();
}

fn mounted_input<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a InputSpec {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("input node mounted")
        .input
        .as_deref()
        .expect("input spec present")
}

#[test]
fn input_spec_clone_shares_plain_edit_keeps_flags_separate_and_guards_recycle() {
    on_fresh_thread(|| {
        InputSpec::clear_pool();
        InputSpec::reset_pool_stats();

        let edit = TextEdit::new(make_doc(64 * 1024));
        let model_id = edit.model_id();
        let flags = super::InputModelFlags::of(&edit);
        let ptr = edit.text.as_ptr();
        let cap = edit.text.capacity();
        let len = edit.text.len();
        let mut a = Box::new(InputSpec::new(edit, flags));
        assert!(!format!("{a:?}").contains("SharedBox"));

        let mut b = a.clone();
        assert!(SharedBox::ptr_eq(&a.edit, &b.edit));
        assert_eq!(a.edit.strong_count(), 2);
        assert!(!a.is_edit_unique());
        assert_eq!(b.edit.text.as_ptr(), ptr);

        // Mutating per-node flags and ink colors leaves the shared `TextEdit` intact.
        b.read_only = true;
        b.local_only = true;
        b.animate_layout = true;
        b.placeholder_color = Color {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 1.0,
        };
        b.caret = Color {
            r: 0.1,
            g: 0.2,
            b: 0.3,
            a: 1.0,
        };
        b.selection = Color {
            r: 0.3,
            g: 0.4,
            b: 0.5,
            a: 1.0,
        };
        assert!(SharedBox::ptr_eq(&a.edit, &b.edit));
        assert!(!a.read_only && !a.local_only && !a.animate_layout);

        // `reset_for_pool` and `recycle_box` refuse shared snapshots without cloning or mutating.
        assert!(!a.reset_for_pool());
        assert!(SharedBox::ptr_eq(&a.edit, &b.edit));
        assert_eq!(a.edit.text.len(), len);
        InputSpec::recycle_box(model_id, b);
        assert_eq!(InputSpec::pool_len(), 0);
        assert!(a.is_edit_unique());
        assert_eq!(a.edit.text.as_ptr(), ptr);
        assert_eq!(a.edit.text.len(), len);

        // Recycling a shared clone must not evict an unrelated parked slot for the same model.
        let seed = Box::new(InputSpec::new(a.edit.view_snapshot(), flags));
        InputSpec::recycle_box(model_id, seed);
        assert_eq!(InputSpec::pool_len(), 1);
        let c = a.clone();
        InputSpec::recycle_box(model_id, c);
        assert_eq!(InputSpec::pool_len(), 1);
        InputSpec::clear_pool();

        // Dropping the last owner zeroizes the buffer immediately via `TextEdit::drop`.
        let (_, check) = watch_release(ptr, cap, || drop(a));
        assert_eq!(check, ReleaseCheck::Zeroed);
    });
}

#[test]
fn input_spec_clone_detaches_direct_flagged_and_inherited_secure_snapshots() {
    on_fresh_thread(|| {
        InputSpec::clear_pool();

        let mut sec_edit = TextEdit::new(make_doc(64 * 1024));
        sec_edit.set_secure(true);
        let sec_flags = super::InputModelFlags::of(&sec_edit);
        let sa = Box::new(InputSpec::new(sec_edit, sec_flags));
        let (sa_ptr, sa_cap) = (sa.edit.text.as_ptr(), sa.edit.text.capacity());
        let sb = sa.clone();
        let (sb_ptr, sb_cap) = (sb.edit.text.as_ptr(), sb.edit.text.capacity());
        assert!(!SharedBox::ptr_eq(&sa.edit, &sb.edit));
        assert!(sa.is_edit_unique() && sb.is_edit_unique());
        assert_ne!(sa_ptr, sb_ptr);
        let (_, check_a) = watch_release(sa_ptr, sa_cap, || drop(sa));
        assert_eq!(check_a, ReleaseCheck::Zeroed);
        assert_eq!(sb.edit.text.len(), 64 * 1024);
        let (_, check_b) = watch_release(sb_ptr, sb_cap, || drop(sb));
        assert_eq!(check_b, ReleaseCheck::Zeroed);

        let plain_edit = TextEdit::new(make_doc(64 * 1024));
        let plain_flags = super::InputModelFlags::of(&plain_edit);
        let mut plain = Box::new(InputSpec::new(plain_edit, plain_flags));
        let mut inherited = Box::new(plain.clone_for_flatten(true));
        assert!(!SharedBox::ptr_eq(&plain.edit, &inherited.edit));
        assert!(plain.is_edit_unique() && inherited.is_edit_unique());
        assert!(inherited.secure && !plain.secure && !inherited.edit.is_secure());

        let inherited2 = inherited.clone();
        let (inh2_ptr, inh2_cap) = (
            inherited2.edit.text.as_ptr(),
            inherited2.edit.text.capacity(),
        );
        assert!(!SharedBox::ptr_eq(&inherited.edit, &inherited2.edit));
        assert!(!SharedBox::ptr_eq(&plain.edit, &inherited2.edit));
        assert!(inherited.is_edit_unique() && inherited2.is_edit_unique());
        assert!(inherited2.secure && !inherited2.edit.is_secure());
        assert_ne!(inherited.edit.text.as_ptr(), inh2_ptr);
        let (_, inh2_check) = watch_release(inh2_ptr, inh2_cap, || drop(inherited2));
        assert_eq!(inh2_check, ReleaseCheck::Zeroed);

        assert!(!inherited.reset_for_pool());
        assert_eq!(inherited.edit.text.len(), 64 * 1024);
        let plain_id = plain.edit.model_id();
        let seed = Box::new(InputSpec::new(plain.edit.view_snapshot(), plain_flags));
        InputSpec::recycle_box(plain_id, seed);
        assert_eq!(InputSpec::pool_len(), 1);
        let (inh_ptr, inh_cap) = (inherited.edit.text.as_ptr(), inherited.edit.text.capacity());
        let inh_id = inherited.edit.model_id();
        let (_, inh_check) = watch_release(inh_ptr, inh_cap, || {
            InputSpec::recycle_box(inh_id, inherited);
        });
        assert_eq!(inh_check, ReleaseCheck::Zeroed);
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0)
        );

        plain.secure = true;
        let flagged = plain.clone();
        assert!(!SharedBox::ptr_eq(&plain.edit, &flagged.edit));
        assert!(plain.is_edit_unique() && flagged.is_edit_unique());
        InputSpec::recycle_box(flagged.edit.model_id(), flagged);
        assert_eq!(InputSpec::pool_len(), 0);
        drop(plain);

        fn owned_secure_view(s: &TextEdit, _: &mut Cx<TextEdit>) -> El {
            col().size(640.0, 480.0).secure().child(
                text_input(s, TextStyle::new(14.0, 400.0))
                    .key("owned")
                    .w(600.0),
            )
        }
        let mut owned_rt = Runtime::new(
            TextEdit::new(make_doc(64 * 1024)),
            owned_secure_view,
            (640.0, 480.0),
            Env::new(true, 1.0),
        );
        owned_rt.frame(0.0);
        let owned_inp = mounted_input(&owned_rt, "owned");
        assert!(owned_inp.secure && owned_inp.is_edit_unique() && !owned_inp.edit.is_secure());
        let mut owned_clone = Box::new(owned_inp.clone());
        assert!(!SharedBox::ptr_eq(&owned_inp.edit, &owned_clone.edit));
        assert!(
            owned_clone.is_edit_unique() && owned_clone.secure && !owned_clone.edit.is_secure()
        );
        assert!(!owned_clone.reset_for_pool());
        let (oc_ptr, oc_cap) = (
            owned_clone.edit.text.as_ptr(),
            owned_clone.edit.text.capacity(),
        );
        let oc_id = owned_clone.edit.model_id();
        let (_, oc_check) = watch_release(oc_ptr, oc_cap, || {
            InputSpec::recycle_box(oc_id, owned_clone);
        });
        assert_eq!(oc_check, ReleaseCheck::Zeroed);
        assert_eq!(
            (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
            (0, 0)
        );
        drop(owned_rt);
    });
}

#[test]
fn cached_region_and_memo_input_preserves_hint_ping_pongs_and_detaches_on_secure() {
    on_fresh_thread(|| {
        fn run(use_memo: bool) {
            struct State {
                doc: Tracked<TextEdit>,
                tick: u32,
                use_memo: bool,
                secure_parent: bool,
                builds: Cell<usize>,
                built_buf: Cell<(usize, usize)>,
            }

            fn view(s: &State, _: &mut Cx<State>) -> El {
                let style = TextStyle::new(14.0, 400.0);
                let build = || {
                    s.builds.set(s.builds.get() + 1);
                    let field = text_input(&s.doc, style).key("editor").w(600.0);
                    let inp = field.cold.input.as_deref().expect("input spec");
                    s.built_buf
                        .set((inp.edit.text.as_ptr().addr(), inp.edit.text.capacity()));
                    col().child(field)
                };
                let cached = if s.use_memo {
                    memo("doc", &*s.doc, build)
                } else {
                    region("doc", build)
                };
                let host = if s.secure_parent {
                    col().secure().child(cached)
                } else {
                    col().child(cached)
                };
                col()
                    .size(640.0, 480.0)
                    .child(text(format!("tick {}", s.tick)).key("tick"))
                    .child(host)
            }

            let assert_shared_and_hinted = |rt: &Runtime<State>, label: &str| -> usize {
                let (built_ptr, built_cap) = rt.state.built_buf.get();
                let inp = mounted_input(rt, "editor");
                assert_eq!(
                    (inp.edit.text.as_ptr().addr(), inp.edit.text.capacity()),
                    (built_ptr, built_cap),
                    "{label}: borrowed flatten must share snapshot buffer without cloning",
                );
                assert_eq!(
                    inp.edit.strong_count(),
                    2,
                    "{label}: cache + node share edit"
                );
                assert!(
                    inp.edit.text == rt.state.doc.text,
                    "{label}: mounted snapshot text must match live model",
                );
                let want_hash = TextEdit::hash_bytes(rt.state.doc.text.as_bytes());
                assert_eq!(
                    inp.edit.certified_text_hash(),
                    Some(want_hash),
                    "{label}: certified hash must survive borrowed flatten",
                );
                assert_eq!(
                    ParagraphLayout::hint_content_hash(inp.edit.text.as_str()),
                    Some(want_hash),
                    "{label}: paragraph edit hint must survive borrowed flatten",
                );
                built_ptr
            };

            let tag = if use_memo { "memo" } else { "region" };
            InputSpec::clear_pool();
            InputSpec::reset_pool_stats();
            let mut rt = Runtime::new(
                State {
                    doc: Tracked::new(TextEdit::new(make_doc(DOC_BYTES))),
                    tick: 0,
                    use_memo,
                    secure_parent: false,
                    builds: Cell::new(0),
                    built_buf: Cell::new((0, 0)),
                },
                view,
                (640.0, 480.0),
                Env::new(true, 1.0),
            );

            rt.frame(0.0);
            assert_shared_and_hinted(&rt, &format!("{tag}/mount"));

            // Warm 4 edits so both ping-pong buffers hold bounded editing slack.
            let mut ptr_a = 0;
            let mut ptr_b = 0;
            for step in 1..=4 {
                rt.update(|s, _| {
                    s.doc.insert("w");
                });
                rt.frame(step as f64 / 60.0);
                let p = assert_shared_and_hinted(&rt, &format!("{tag}/warm-{step}"));
                assert_eq!(InputSpec::pool_len(), 1);
                if step == 3 {
                    ptr_a = p;
                } else if step == 4 {
                    ptr_b = p;
                }
            }
            assert_ne!(ptr_a, ptr_b);

            // Steady edits ping-pong between the two pooled buffers with zero pool misses.
            InputSpec::reset_pool_stats();
            for step in 0..4usize {
                rt.update(|s, _| {
                    s.doc.insert("Q");
                });
                rt.frame((5 + step) as f64 / 60.0);
                let p = assert_shared_and_hinted(&rt, &format!("{tag}/steady-{step}"));
                let expected = if step % 2 == 0 { ptr_a } else { ptr_b };
                assert_eq!(
                    p, expected,
                    "{tag}/steady-{step}: must ping-pong pooled buffers"
                );
            }
            assert_eq!(InputSpec::pool_stats(), (4, 0));

            // Sibling-only update hits cache without rebuilding or changing the snapshot buffer.
            let builds_before = rt.state.builds.get();
            let ptr_before = mounted_input(&rt, "editor").edit.text.as_ptr().addr();
            rt.update(|s, _| s.tick += 1);
            rt.frame(10.0 / 60.0);
            assert_eq!(rt.state.builds.get(), builds_before);
            assert_eq!(
                mounted_input(&rt, "editor").edit.text.as_ptr().addr(),
                ptr_before
            );

            // Same-length direct write updates the certified hash and edit hint without stale data.
            let before_hash = TextEdit::hash_bytes(rt.state.doc.text.as_bytes());
            let before_builds = rt.state.builds.get();
            rt.update(|s, _| s.doc.text.replace_range(0..1, "Z"));
            rt.frame(11.0 / 60.0);
            assert_ne!(
                TextEdit::hash_bytes(rt.state.doc.text.as_bytes()),
                before_hash
            );
            assert_eq!(rt.state.builds.get(), before_builds + 1);
            assert_shared_and_hinted(&rt, &format!("{tag}/same-len"));

            // Holding an external `SharedBox` reader prevents recycling/mutation and wipes on drop.
            let held = mounted_input(&rt, "editor").edit.clone();
            let (held_ptr, held_cap) = (held.text.as_ptr(), held.text.capacity());
            let held_bytes = held.text.clone();
            rt.update(|s, _| {
                s.doc.insert("H");
            });
            rt.frame(12.0 / 60.0);
            assert_eq!(held.text.as_ptr(), held_ptr);
            assert_eq!(held.text, held_bytes);
            assert_eq!(held.strong_count(), 1);
            let (_, held_check) = watch_release(held_ptr, held_cap, || drop(held));
            assert_eq!(held_check, ReleaseCheck::Zeroed);

            // Wrapping the cached editor in an inherited `.secure()` parent detaches the mounted
            // snapshot and evicts parked pool entries.
            rt.update(|s, _| s.secure_parent = true);
            rt.frame(13.0 / 60.0);
            let sec_inp = mounted_input(&rt, "editor");
            assert!(
                sec_inp.is_edit_unique(),
                "{tag}: inherited secure node must detach edit"
            );
            assert!(
                sec_inp.secure && !sec_inp.edit.is_secure(),
                "{tag}: inherited secure node must set spec.secure without mutating edit.is_secure"
            );
            assert_ne!(
                sec_inp.edit.text.as_ptr().addr(),
                rt.state.built_buf.get().0
            );
            let mut sec_clone = Box::new(sec_inp.clone());
            assert!(!SharedBox::ptr_eq(&sec_inp.edit, &sec_clone.edit));
            assert!(sec_clone.is_edit_unique() && sec_clone.secure);
            assert!(!sec_clone.reset_for_pool());
            let (sc_ptr, sc_cap) = (sec_clone.edit.text.as_ptr(), sec_clone.edit.text.capacity());
            let sc_id = sec_clone.edit.model_id();
            let (_, sc_check) = watch_release(sc_ptr, sc_cap, || {
                InputSpec::recycle_box(sc_id, sec_clone);
            });
            assert_eq!(sc_check, ReleaseCheck::Zeroed);
            assert_eq!(
                (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
                (0, 0)
            );

            drop(rt);
            assert_eq!(
                (InputSpec::pool_len(), InputSpec::pool_leased_bytes()),
                (0, 0)
            );
        }

        run(false);
        run(true);
    });
}
