use crate::el::InputSpec;
use crate::tooling::test_alloc::{ReleaseCheck, peak_delta, watch_release};
use crate::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, text_input};

const ONE_MIB: usize = 1024 * 1024;
const TWO_MIB: usize = 2 * ONE_MIB;
const MAX_SHORTFALL: usize = 256 * 1024;

fn on_fresh_thread(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(f).join().unwrap();
}

fn make_doc(len: usize) -> String {
    let mut s = String::with_capacity(len);
    let row = "000000 lantern orchard morning bright green park maple tree da!\n";
    let full_rows = len / row.len();
    for _ in 0..full_rows {
        s.push_str(row);
    }
    let rem = len - s.len();
    for _ in 0..rem {
        s.push('x');
    }
    assert_eq!(s.len(), len);
    assert_eq!(s.capacity(), len);
    s
}

#[test]
fn pooled_empty_large_snapshot_grows_via_realloc_after_full_wipe() {
    on_fresh_thread(|| {
        // 1. Both uncertified (`refresh_view_snapshot_into`, used by Kit TextArea/CodeEditor)
        //    and certified (`refresh_view_snapshot_certified_into`, used by `text_input`) grow an
        //    empty pooled >= 1 MiB buffer with shortfall <= 256 KiB via `realloc` (peak live delta
        //    strictly below old capacity, never allocating a second full-document buffer) after
        //    volatile-zeroing the entire old capacity.
        for (base_len, shortfall, certify) in [
            (ONE_MIB, 1usize, false),
            (ONE_MIB, MAX_SHORTFALL, false),
            (TWO_MIB, 1, false),
            (TWO_MIB, 6_149, false),
            (TWO_MIB, 1, true),
            (TWO_MIB, MAX_SHORTFALL, true),
        ] {
            let mut model = TextEdit::new(make_doc(base_len));
            let mut dst = model.view_snapshot();
            assert_eq!(dst.text.capacity(), base_len, "unedited mount must stay exact-fit");
            assert!(dst.reset_for_non_secure_pool());
            assert!(dst.text.is_empty());
            let old_ptr = dst.text.as_ptr();
            let old_cap = dst.text.capacity();
            assert_eq!(old_cap, base_len);

            model.insert(&"Q".repeat(shortfall));
            let expected_hash = TextEdit::hash_bytes(model.text.as_bytes());
            let (((), check), peak) = peak_delta(|| {
                watch_release(old_ptr, old_cap, || {
                    if certify {
                        model.refresh_view_snapshot_certified_into(&mut dst);
                    } else {
                        model.refresh_view_snapshot_into(&mut dst);
                    }
                })
            });

            assert_eq!(
                check,
                ReleaseCheck::Zeroed,
                "base={base_len} shortfall={shortfall} certify={certify}: old capacity must be zeroed before realloc",
            );
            assert!(
                peak < base_len,
                "base={base_len} shortfall={shortfall} certify={certify}: expected in-place realloc (peak={peak} >= base={base_len})",
            );
            assert_eq!(dst.text.len(), base_len + shortfall);
            assert_eq!(dst.text.as_bytes(), model.text.as_bytes());
            assert!(dst.text.capacity() >= dst.text.len());
            assert!(dst.text.capacity() <= dst.text.len() + MAX_SHORTFALL + 4096);
            if certify {
                assert_eq!(dst.certified_text_hash(), Some(expected_hash));
            } else {
                assert!(dst.certified_text_hash().is_none());
            }
        }

        // 2. Boundary exclusions keep the existing fresh-allocation path (peak >= next_cap) while
        //    still zeroing the old buffer before dealloc:
        //    - below 1 MiB capacity
        //    - shortfall > 256 KiB
        //    - non-empty destination (not cleared by pool reset)
        for (label, base_len, shortfall, clear_dst) in [
            ("below-1mib", ONE_MIB - 4096, 1usize, true),
            ("over-256kib-shortfall", TWO_MIB, MAX_SHORTFALL + 1, true),
            ("non-empty-dst", TWO_MIB, 1, false),
        ] {
            let mut model = TextEdit::new(make_doc(base_len));
            let mut dst = model.view_snapshot();
            if clear_dst {
                assert!(dst.reset_for_non_secure_pool());
            }
            let old_ptr = dst.text.as_ptr();
            let old_cap = dst.text.capacity();

            model.insert(&"Z".repeat(shortfall));
            let (((), check), peak) = peak_delta(|| {
                watch_release(old_ptr, old_cap, || {
                    model.refresh_view_snapshot_into(&mut dst);
                })
            });

            assert_eq!(check, ReleaseCheck::Zeroed, "{label}: old capacity must still be zeroed");
            assert_ne!(dst.text.as_ptr(), old_ptr, "{label}: must allocate a replacement buffer");
            assert!(
                peak >= base_len + shortfall,
                "{label}: expected full replacement allocation (peak={peak})",
            );
            assert_eq!(dst.text.len(), base_len + shortfall);
        }

        // 3. Secure source on a large cleared buffer takes the early return, wipes, and stays exact-fit.
        let mut sec = TextEdit::new(make_doc(TWO_MIB));
        let mut dst = sec.view_snapshot();
        assert!(dst.reset_for_non_secure_pool());
        let old_ptr = dst.text.as_ptr();
        let old_cap = dst.text.capacity();
        sec.set_secure(true);
        sec.insert("!");
        let (((), check), peak) = peak_delta(|| {
            watch_release(old_ptr, old_cap, || {
                sec.refresh_view_snapshot_into(&mut dst);
            })
        });
        assert_eq!(check, ReleaseCheck::Zeroed);
        assert_ne!(dst.text.as_ptr(), old_ptr);
        assert!(peak >= TWO_MIB + 1);
        assert_eq!(dst.text.capacity(), TWO_MIB + 1);
    });
}

#[test]
fn first_two_growing_edits_on_mounted_large_editor_grow_pooled_snapshots_in_place() {
    on_fresh_thread(|| {
        for use_acquire_snapshot in [true, false] {
            InputSpec::clear_pool();
            InputSpec::reset_pool_stats();

            struct State {
                edit: TextEdit,
                use_acquire_snapshot: bool,
            }

            fn view(s: &State, _: &mut Cx<State>) -> El {
                let style = TextStyle::new(14.0, 400.0);
                let field = if s.use_acquire_snapshot {
                    InputSpec::acquire_snapshot(&s.edit)
                        .into_text_input(style)
                        .key("editor")
                        .w(600.0)
                        .on_edit(|st: &mut State| &mut st.edit)
                } else {
                    text_input(&s.edit, style)
                        .key("editor")
                        .w(600.0)
                        .on_edit(|st: &mut State| &mut st.edit)
                };
                col().size(640.0, 480.0).child(field)
            }

            // Pre-size the editable model (as in `TextEdit::editing_capacity`) so model growth
            // doesn't confound the snapshot allocation check.
            let mut text = String::with_capacity(TextEdit::editing_capacity(TWO_MIB));
            text.push_str(&make_doc(TWO_MIB));
            let edit = TextEdit::new(text);

            let mut rt = Runtime::new(
                State { edit, use_acquire_snapshot },
                view,
                (640.0, 480.0),
                Env::new(true, 1.0),
            );

            // Frame 0: exact-fit mount.
            rt.frame(0.0);
            fn node_text(rt: &Runtime<State>) -> &String {
                &rt.tree
                    .nodes
                    .iter()
                    .find(|n| n.key.as_deref() == Some("editor"))
                    .expect("editor node")
                    .input
                    .as_ref()
                    .expect("input spec")
                    .edit
                    .text
            }
            assert_eq!(node_text(&rt).capacity(), TWO_MIB, "frame 0 must stay exact-fit");
            let buf0_ptr = node_text(&rt).as_ptr();

            // Frame 1: focus + caret placement parks frame 0's exact-fit buffer in the pool while
            // frame 1 mounts a second exact-fit snapshot.
            rt.update(|s, tx| {
                s.edit.focused = true;
                s.edit.set_caret(135);
                tx.instant();
            });
            rt.frame(1.0 / 120.0);
            assert_eq!(node_text(&rt).capacity(), TWO_MIB, "unedited focus frame must stay exact-fit");
            let buf1_ptr = node_text(&rt).as_ptr();
            assert_ne!(buf1_ptr, buf0_ptr);
            assert_eq!(InputSpec::pool_len(), 1);

            // First two growing edits: each pops a parked exact-fit 2 MiB buffer and grows it via
            // `realloc` after wiping, without allocating a fresh 2+ MiB snapshot buffer.
            InputSpec::reset_pool_stats();
            for (step, insert_text, watched_ptr) in [
                (1usize, "Q", buf0_ptr),
                (2usize, "é", buf1_ptr),
            ] {
                let (((), check), peak) = peak_delta(|| {
                    watch_release(watched_ptr, TWO_MIB, || {
                        rt.update(|s, tx| {
                            s.edit.insert(insert_text);
                            tx.instant();
                        });
                        rt.frame((step + 1) as f64 / 120.0);
                    })
                });
                assert_eq!(
                    check,
                    ReleaseCheck::Zeroed,
                    "acquire={use_acquire_snapshot} step={step}: pooled snapshot must be zeroed before realloc",
                );
                assert!(
                    peak < TWO_MIB,
                    "acquire={use_acquire_snapshot} step={step}: snapshot replaced instead of growing in place (peak={peak})",
                );
                let live = node_text(&rt);
                assert!(live.capacity() <= live.len() + MAX_SHORTFALL + 4096);
            }
            let (hits, misses) = InputSpec::pool_stats();
            assert_eq!(hits, 2, "acquire={use_acquire_snapshot}: both first two edits must hit pool");
            assert_eq!(misses, 0, "acquire={use_acquire_snapshot}: zero pool misses on first two edits");

            drop(rt);
            assert_eq!(InputSpec::pool_len(), 0);
        }
    });
}
