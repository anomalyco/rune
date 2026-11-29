use super::super::*;
use crate::{Color, Cx, El, Env, LoopSpec, Runtime, TextMark, col, el, text};

struct State { mark: Option<String> }

/// Rows of text, one marked, each under two nested opacity scopes that fold into their one
/// primitive, beside a spinner that keeps frames coming so paint keep stays on.
fn view(s: &State, cx: &mut Cx<State>) -> El {
    if let Some(path) = &s.mark {
        cx.mark_texts([TextMark::new(path.clone(), 0..4, "row2")]);
    }
    let rows = (0..6).map(|i| {
        let folded = el().key(format!("outer-{i}")).opacity(0.5)
            .child(el().key(format!("inner-{i}")).opacity(0.8).child(el().key(format!("dot-{i}")).size(8.0, 8.0).fill(Color::WHITE)));
        col().key(format!("row-{i}")).gap(2.0).child(folded).child(text(format!("row{i} text")).key(format!("t{i}")).size(120.0, 18.0).selectable(true))
    });
    col().w_full().h_full().padding(8.0)
        .child(el().key("spinner").size(16.0, 16.0).fill(Color::WHITE).looping(LoopSpec::rotation(1.0)))
        .child(col().key("rows").gap(4.0).children(rows))
}

fn make(mark: bool) -> Runtime<State> {
    let mut rt = Runtime::new(State { mark: None }, view, (320.0, 320.0), Env::new(true, 2.0));
    rt.frame(0.0);
    if mark {
        rt.state.mark = Some(rt.core().tree.nodes[idx(&rt, "t2")].path.clone());
        rt.invalidate();
        rt.frame(1.0 / 60.0);
    }
    rt
}

fn idx(rt: &Runtime<State>, key: &str) -> usize {
    rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap()
}

fn assert_same(copy: &Runtime<State>, fresh: &Runtime<State>, label: &str) {
    assert_eq!(bytemuck::cast_slice::<Instance, u8>(&copy.core().instances), bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances), "{label}: instances differ");
    assert_eq!(copy.core().marks, fresh.core().marks, "{label}: marks differ");
    assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
    assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn rects differ");
}

#[test]
fn marked_and_selected_text_is_never_copied_and_copies_match_fresh() {
    let dt = 1.0 / 60.0;
    let mut rt = make(true);
    rt.set_paint_keep_strict(true);
    for _ in 0..3 { rt.frame(dt); }
    assert!(rt.core().paint.keep.on, "paint keep is on while the spinner turns");
    let recs = |rt: &Runtime<State>, key: &str| rt.core().paint.keep.recs[idx(rt, key)];
    assert!(!rt.core().mark_ranges().is_empty(), "the mark resolves");
    assert!(!recs(&rt, "t2").keep, "marked text is never copied");
    assert!(recs(&rt, "t4").keep, "unmarked text is copied");
    assert!(recs(&rt, "row-4").keep && !recs(&rt, "row-2").keep, "a marked row isn't copied whole");
    assert!(rt.core().paint.keep.unmarked > 0, "the nested scopes folded and moved later records down");

    // Select inside t4: it stops being copied with its row, while t2 stays marked.
    let d = rt.core().paint.drawn[idx(&rt, "t4")];
    let y = d[1] + d[3] / 2.0;
    rt.pointer_move(d[0] + 1.0, y);
    rt.pointer_down(d[0] + 1.0, y);
    rt.frame(dt);
    rt.pointer_move(d[0] + 40.0, y);
    rt.frame(dt);
    rt.frame(dt);
    rt.pointer_up(d[0] + 40.0, y);
    rt.frame(dt);
    rt.frame(dt);
    assert!(rt.selected_text().is_some_and(|t| !t.is_empty()), "the drag selected text in t4 at {d:?}");
    assert!(rt.core().selection_ranges().iter().any(|r| r.0 == idx(&rt, "t4")));
    assert!(rt.core().paint.keep.on);
    assert!(!recs(&rt, "t4").keep && !recs(&rt, "row-4").keep, "selected text is never copied");
    assert!(!recs(&rt, "t2").keep && recs(&rt, "t5").keep);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Release-like copies match a full paint byte for byte, frame after frame.
    let (mut copy, mut fresh) = (make(true), make(true));
    copy.core_mut().paint.keep.force_copy = true;
    for f in 0..8 {
        copy.frame(dt);
        fresh.core_mut().paint.keep.off_once = true;
        fresh.frame(dt);
        assert_same(&copy, &fresh, &format!("frame {f}"));
    }
    assert!(copy.core().paint.keep.last_kept > 0, "copies happened");
}

#[test]
fn records_after_a_folded_scope_shift_only_inside_the_subtree() {
    let dt = 1.0 / 60.0;
    let mut rt = make(false);
    for _ in 0..3 { rt.frame(dt); }
    let k = &rt.core().paint.keep;
    // Each row's records sit after the rows before it: one instance range per row, in order,
    // with no record reaching into the next row's after the folds moved markers out.
    let mut last = 0;
    for i in 0..6 {
        let r = k.recs[idx(&rt, &format!("row-{i}"))];
        assert!(r.inst[0] >= last && r.inst[1] >= r.inst[0], "row {i}: {:?} after {last}", r.inst);
        for key in [format!("outer-{i}"), format!("inner-{i}"), format!("dot-{i}"), format!("t{i}")] {
            let c = k.recs[idx(&rt, &key)];
            assert!(c.inst[0] >= r.inst[0] && c.inst[1] <= r.inst[1], "{key}: {:?} outside row {:?}", c.inst, r.inst);
        }
        last = r.inst[1];
    }
    assert!(last as usize <= rt.core().instances.len());
}
