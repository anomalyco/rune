use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use crate::{
    FixedDecimalCodec, Int64Codec, Kit, NumberField, NumberFieldState, ScrubPhase, Uint64Codec,
};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

#[test]
fn kit_number_field_supports_exact_i64_and_fixed_decimal_codecs() {
    struct App {
        id_codec: Int64Codec,
        amount_codec: FixedDecimalCodec,
        count_codec: Uint64Codec,
        id: NumberFieldState,
        amount: NumberFieldState,
        count: NumberFieldState,
        id_commits: Vec<Option<String>>,
        amount_changes: Vec<Option<String>>,
        scrub_events: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col()
            .gap(8.0)
            .child(
                NumberField::new(&s.id)
                    .label("ID")
                    .prefix("#")
                    .stepper(true)
                    .scrub(true)
                    .scrub_rate(4.0)
                    .codec(s.id_codec)
                    .on_edit(|a: &mut App| &mut a.id)
                    .on_commit_text(|a: &mut App, t| a.id_commits.push(t.map(str::to_owned)))
                    .on_scrub_text(|a: &mut App, t, p, _| {
                        a.scrub_events.push((t.map(str::to_owned), p))
                    })
                    .build(&k)
                    .key("id-field"),
            )
            .child(
                NumberField::new(&s.amount)
                    .label("Amount")
                    .codec(s.amount_codec)
                    .on_edit(|a: &mut App| &mut a.amount)
                    .on_change_text(|a: &mut App, t| a.amount_changes.push(t.map(str::to_owned)))
                    .build(&k)
                    .key("amt-field"),
            )
            .child(
                NumberField::new(&s.count)
                    .label("Count")
                    .codec(s.count_codec)
                    .on_edit(|a: &mut App| &mut a.count)
                    .build(&k)
                    .key("cnt-field"),
            )
    }

    let id_codec = Int64Codec::new().range(9_007_199_254_740_992..=9_007_199_254_740_994);
    let amount_codec = FixedDecimalCodec::new(1).step_scaled(2);
    let count_codec = Uint64Codec::new().max(u64::MAX);

    let init = App {
        id: NumberFieldState::with_codec(Some("9007199254740993"), &id_codec),
        amount: NumberFieldState::with_codec(Some("0.1"), &amount_codec),
        count: NumberFieldState::empty(),
        id_codec,
        amount_codec,
        count_codec,
        id_commits: Vec::new(),
        amount_changes: Vec::new(),
        scrub_events: Vec::new(),
    };
    let mut rt = Runtime::new(init, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Step amount 0.1 + 0.2 == 0.3 exactly via keyboard Up.
    let amt_r = rect_of(&rt, "amt-field");
    let (ax, ay) = (amt_r[0] + 40.0, amt_r[1] + amt_r[3] * 0.5);
    rt.pointer_move(ax, ay);
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.amount.committed_text(), Some("0.3"));
    assert_eq!(rt.state.amount_changes, vec![Some("0.3".to_owned())]);

    // Prefix-scrub ID +4px (9007199254740993 -> 9007199254740994), then Escape restores exact odd i64.
    let prefix_r = rect_of(&rt, "prefix");
    let py = prefix_r[1] + prefix_r[3] * 0.5;
    rt.pointer_move(prefix_r[0] + 6.0, py);
    rt.pointer_down(prefix_r[0] + 6.0, py);
    rt.pointer_move(prefix_r[0] + 10.0, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.id.committed_text(), Some("9007199254740994"));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_up(prefix_r[0] + 10.0, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.id.committed_text(), Some("9007199254740993"));
    assert_eq!(
        rt.state.scrub_events,
        vec![
            (Some("9007199254740993".to_owned()), ScrubPhase::Began),
            (Some("9007199254740994".to_owned()), ScrubPhase::Changed),
            (Some("9007199254740993".to_owned()), ScrubPhase::Cancelled),
        ]
    );

    // Click increment stepper on ID -> exact 9007199254740994.
    let inc_r = rect_of(&rt, "increment");
    let (ix, iy) = (inc_r[0] + inc_r[2] * 0.5, inc_r[1] + inc_r[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.id.committed_text(), Some("9007199254740994"));
    assert_eq!(rt.state.id_commits, vec![Some("9007199254740994".to_owned())]);
}