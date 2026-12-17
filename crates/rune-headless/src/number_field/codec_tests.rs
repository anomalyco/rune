use std::rc::Rc;

use rune::a11y::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, el, row, text_input};

use super::{
    CodecDraft, CodecScrubContext, CodecScrubEffect, CodecScrubState, DEFAULT_SCRUB_RATE,
    FixedDecimalCodec, Int64Codec, NumberField, NumberFieldCodec, NumberFieldLens,
    NumberFieldScrubTextHandler, NumberFieldState, NumberFieldTextHandler, ScrubEvent, ScrubPhase,
    Uint64Codec, apply_codec_input_change, commit_codec, step_codec_by, step_codec_scrub,
};

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &rune::rune_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = rect_of(rt, key);
    let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_str<S: 'static>(rt: &mut Runtime<S>, s: &str) {
    for ch in s.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
}

/// Custom exact rational codec in eighths (`k / 8`) with `page_steps = 8` (one whole unit).
struct EighthsCodec {
    min: i64,
    max: i64,
}

impl EighthsCodec {
    fn parse_num(&self, raw: &str) -> Option<i64> {
        let s = raw.trim();
        if let Some((n, d)) = s.split_once('/') {
            let num: i64 = n.trim().parse().ok()?;
            let den: i64 = d.trim().parse().ok()?;
            if den <= 0 || 8 % den != 0 {
                return None;
            }
            num.checked_mul(8 / den)
        } else {
            s.parse::<i64>().ok()?.checked_mul(8)
        }
    }

    fn format_num(&self, eighths: i64) -> String {
        if eighths == 0 {
            return "0".to_owned();
        }
        let mut num = eighths;
        let mut den = 8_i64;
        while num % 2 == 0 && den > 1 {
            num /= 2;
            den /= 2;
        }
        if den == 1 { num.to_string() } else { format!("{num}/{den}") }
    }
}

impl NumberFieldCodec for EighthsCodec {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        let s = text.trim();
        if s.is_empty() {
            return CodecDraft::Empty;
        }
        if matches!(s, "-" | "+")
            || (s.ends_with('/') && s[..s.len() - 1].trim().parse::<i64>().is_ok())
        {
            return CodecDraft::Intermediate;
        }
        match self.parse_num(s) {
            Some(n) if (self.min..=self.max).contains(&n) => CodecDraft::Valid(self.format_num(n)),
            _ => CodecDraft::Invalid,
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        let s = text.trim();
        if s.is_empty() {
            return None;
        }
        match self.parse_num(s) {
            Some(n) => Some(self.format_num(n.clamp(self.min, self.max))),
            None => previous.map(str::to_owned),
        }
    }

    fn step(&self, current: Option<&str>, steps: i64) -> Option<String> {
        let base = current.and_then(|t| self.parse_num(t)).unwrap_or(0);
        let next = base.saturating_add(steps).clamp(self.min, self.max);
        Some(self.format_num(next))
    }

    fn page_steps(&self) -> i64 {
        8
    }

    fn at_min(&self, current: Option<&str>) -> bool {
        current.and_then(|t| self.parse_num(t)).is_some_and(|n| n <= self.min)
    }

    fn at_max(&self, current: Option<&str>) -> bool {
        current.and_then(|t| self.parse_num(t)).is_some_and(|n| n >= self.max)
    }

    fn to_f64(&self, text: &str) -> Option<f64> {
        self.parse_num(text).map(|n| n as f64 / 8.0)
    }

    fn range_f64(&self) -> Option<(f64, f64)> {
        Some((self.min as f64 / 8.0, self.max as f64 / 8.0))
    }

    fn step_f64(&self) -> Option<f64> {
        Some(0.125)
    }
}

/// Codec with no `f64` projection (for values outside finite `f64` range).
struct UnprojectedCodec;

impl NumberFieldCodec for UnprojectedCodec {
    fn parse_draft(&self, text: &str) -> CodecDraft {
        let s = text.trim();
        if s.is_empty() {
            CodecDraft::Empty
        } else if s.bytes().all(|b| b.is_ascii_digit()) {
            CodecDraft::Valid(s.to_owned())
        } else {
            CodecDraft::Invalid
        }
    }

    fn commit(&self, text: &str, previous: Option<&str>) -> Option<String> {
        let s = text.trim();
        if s.is_empty() {
            None
        } else if s.bytes().all(|b| b.is_ascii_digit()) {
            Some(s.to_owned())
        } else {
            previous.map(str::to_owned)
        }
    }

    fn step(&self, current: Option<&str>, _steps: i64) -> Option<String> {
        current.map(str::to_owned)
    }
}

#[test]
fn int64_codec_preserves_exact_precision_beyond_2_pow_53() {
    let base: i64 = 9_007_199_254_740_992; // 2^53
    let odd: i64 = 9_007_199_254_740_993; // 2^53 + 1 (not representable in f64!)
    assert_eq!(base as f64, odd as f64, "sanity: f64 collapses 2^53 and 2^53+1");

    let codec = Int64Codec::new().range(base..=(base + 2));
    let mut state = NumberFieldState::with_codec(Some("9007199254740992"), &codec);
    assert_eq!(state.committed_text(), Some("9007199254740992"));
    assert_eq!(state.text(), "9007199254740992");
    assert!(!state.is_empty());
    assert!(codec.at_min(state.committed_text()));
    assert!(!codec.at_max(state.committed_text()));

    // Step +1 -> 2^53 + 1: committed text changes even though f64 projection is unchanged!
    let (changed, committed, _) = step_codec_by(&codec, &mut state, 1);
    assert_eq!(changed, Some(Some("9007199254740993".to_owned())));
    assert_eq!(committed, Some("9007199254740993".to_owned()));
    assert_eq!(state.committed_text(), Some("9007199254740993"));
    assert_eq!(codec.parse(state.committed_text().unwrap()), Some(odd));
    assert!(!codec.at_min(state.committed_text()));
    assert!(!codec.at_max(state.committed_text()));

    // Step +1 -> 2^53 + 2 (at max).
    let (changed, _, _) = step_codec_by(&codec, &mut state, 1);
    assert_eq!(changed, Some(Some("9007199254740994".to_owned())));
    assert!(codec.at_max(state.committed_text()));

    // Overflowing ASCII integer strings mark draft invalid while typing, then clamp on commit.
    state.edit_mut().replace_text("99999999999999999999999999999");
    assert_eq!(apply_codec_input_change(&codec, &mut state), None);
    assert!(state.is_invalid());
    assert_eq!(state.committed_text(), Some("9007199254740994"));
    let out = commit_codec(&codec, &mut state, true);
    assert_eq!(out.committed_text, Some(Some("9007199254740994".to_owned())));
    assert!(!state.is_invalid());

    state.edit_mut().replace_text("-99999999999999999999999999999");
    assert_eq!(apply_codec_input_change(&codec, &mut state), None);
    assert!(state.is_invalid());
    let out = commit_codec(&codec, &mut state, false);
    assert_eq!(out.changed_text, Some(Some("9007199254740992".to_owned())));
    assert_eq!(state.text(), "9007199254740992");

    // Full i64::MIN / i64::MAX bounds and -0 normalization.
    let unbounded = Int64Codec::new();
    assert_eq!(unbounded.parse_draft("-0"), CodecDraft::Valid("0".to_owned()));
    assert_eq!(unbounded.parse_draft("+0042"), CodecDraft::Valid("42".to_owned()));
    assert_eq!(unbounded.parse_draft("-"), CodecDraft::Intermediate);
    assert_eq!(unbounded.parse_draft("1.5"), CodecDraft::Invalid);
    assert_eq!(
        NumberFieldCodec::step(&unbounded, Some(&i64::MAX.to_string()), 5),
        Some(i64::MAX.to_string())
    );
    assert_eq!(
        NumberFieldCodec::step(&unbounded, Some(&i64::MIN.to_string()), -5),
        Some(i64::MIN.to_string())
    );
    assert_eq!(unbounded.format(odd), "9007199254740993");
}

#[test]
fn uint64_codec_bounds_and_high_precision() {
    let codec = Uint64Codec::new();
    assert_eq!(codec.parse_draft("-"), CodecDraft::Invalid);
    assert_eq!(codec.parse_draft("+"), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("18446744073709551615"), CodecDraft::Valid(u64::MAX.to_string()));
    assert_eq!(codec.parse_draft("18446744073709551616"), CodecDraft::Invalid);
    assert_eq!(codec.commit("18446744073709551616", None), Some(u64::MAX.to_string()));
    assert_eq!(codec.commit("-5", Some("10")), Some("0".to_owned()));
    assert!(codec.at_min(Some("0")));
    assert!(codec.at_max(Some(&u64::MAX.to_string())));
    assert_eq!(
        NumberFieldCodec::step(&codec, Some("18446744073709551614"), 1),
        Some(u64::MAX.to_string())
    );
    assert_eq!(NumberFieldCodec::step(&codec, Some("0"), -1), Some("0".to_owned()));
    assert_eq!(codec.range_f64(), None);
}

#[test]
fn fixed_decimal_codec_exact_point_one_plus_point_two_and_rounding() {
    // 0.1 + 0.2 == 0.3 with zero binary float drift.
    let tenths = FixedDecimalCodec::new(1);
    let mut state = NumberFieldState::with_codec(Some("0.1"), &tenths);
    let (ch, com, _) = step_codec_by(&tenths, &mut state, 2);
    assert_eq!(ch, Some(Some("0.3".to_owned())));
    assert_eq!(com, Some("0.3".to_owned()));
    assert_eq!(state.committed_text(), Some("0.3"));
    assert_eq!(tenths.parse_scaled("0.3"), Some(3));

    // Cents with fixed trailing zeros, required non-empty, bounds [0.00, 100.00].
    let cents = FixedDecimalCodec::new(2)
        .range_scaled(0..=10_000)
        .step_scaled(25)
        .fixed_decimals(true)
        .allow_empty(false);
    let mut price = NumberFieldState::with_codec(Some("1.5"), &cents);
    assert_eq!(price.committed_text(), Some("1.50"));
    assert_eq!(price.text(), "1.50");

    // Typing "1.2" keeps live editor buffer as "1.2" while canonical committed text is "1.20".
    price.edit_mut().replace_text("1.2");
    let ch = apply_codec_input_change(&cents, &mut price);
    assert_eq!(ch.as_ref().map(|(t, _)| t.as_deref()), Some(Some("1.20")));
    assert_eq!(price.text(), "1.2");
    assert_eq!(price.committed_text(), Some("1.20"));
    assert!(!price.is_invalid());

    // Trailing dot is intermediate when scale > 0.
    price.edit_mut().replace_text("1.");
    assert_eq!(apply_codec_input_change(&cents, &mut price), None);
    assert!(!price.is_invalid());
    assert_eq!(price.committed_text(), Some("1.20"));

    // Excess decimal digits mark draft invalid and round half-away-from-zero on commit.
    price.edit_mut().replace_text("1.235");
    assert_eq!(apply_codec_input_change(&cents, &mut price), None);
    assert!(price.is_invalid());
    let out = commit_codec(&cents, &mut price, false);
    assert_eq!(out.committed_text, Some(Some("1.24".to_owned())));
    assert_eq!(price.text(), "1.24");
    assert!(!price.is_invalid());

    // Negative half-away-from-zero rounding and i128::MIN formatting safety.
    let signed = FixedDecimalCodec::new(2);
    assert_eq!(signed.commit("-1.235", None), Some("-1.24".to_owned()));
    assert_eq!(signed.commit("-0.00", None), Some("0".to_owned()));
    assert!(signed.format_scaled(i128::MIN).starts_with('-'));

    // Clearing when allow_empty == false marks invalid and reverts on commit.
    price.edit_mut().replace_text("");
    assert_eq!(apply_codec_input_change(&cents, &mut price), None);
    assert!(price.is_invalid());
    let out = commit_codec(&cents, &mut price, true);
    assert_eq!(out.changed_text, None);
    assert_eq!(out.committed_text, Some(Some("1.24".to_owned())));
    assert_eq!(price.text(), "1.24");

    // scale = 0 rejects decimal dot as invalid.
    let whole = FixedDecimalCodec::new(0);
    assert_eq!(whole.parse_draft("."), CodecDraft::Invalid);
    assert_eq!(whole.parse_draft("1."), CodecDraft::Invalid);
}

#[test]
fn discrete_scrub_alt_shift_remainder_and_bound_reset() {
    let codec = Int64Codec::new().range(0..=10);
    let mut scrub = CodecScrubState::Idle;
    let make_ctx = |committed: Option<&'static str>, live: &'static str| CodecScrubContext {
        codec: &codec,
        rate: DEFAULT_SCRUB_RATE, // 4.0 pts / step
        committed_text: committed,
        current_value: committed.and_then(|t| codec.to_f64(t)),
        current_text: live,
    };

    // Click inside dead zone focuses input.
    assert!(
        step_codec_scrub(
            &mut scrub,
            ScrubEvent::Down { point: [20.0, 10.0] },
            make_ctx(Some("5"), "5"),
        )
        .is_empty()
    );
    let up: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Up { point: [22.0, 10.0], cancelled: false, escaped: false },
        make_ctx(Some("5"), "5"),
    )
    .into_iter()
    .collect();
    assert_eq!(up, vec![CodecScrubEffect::FocusInput]);

    // Alt slows pointer travel by 10x (40 pts per step). 10 moves of +4.0 px must emit EXACTLY 1
    // step without IEEE-754 0.1 * 10 = 0.9999999999999999 drift!
    assert!(
        step_codec_scrub(
            &mut scrub,
            ScrubEvent::Down { point: [0.0, 0.0] },
            make_ctx(Some("5"), "5"),
        )
        .is_empty()
    );
    let mut x = 0.0_f32;
    let mut emitted = Vec::new();
    for _ in 0..10 {
        x += 4.0;
        emitted.extend(step_codec_scrub(
            &mut scrub,
            ScrubEvent::Move { point: [x, 0.0], shift: false, alt: true },
            make_ctx(Some("5"), "5"),
        ));
    }
    assert_eq!(
        emitted,
        vec![
            CodecScrubEffect::Began(Some("5".to_owned())),
            CodecScrubEffect::Changed(Some("6".to_owned())),
        ]
    );

    // Shift multiplies emitted step count by 10x -> hits bound 10 and resets remainder!
    x += 6.0; // 1.5 steps -> whole 1 * 10 = +10 -> clamped to 10, 0.5 remainder dropped!
    let hit_max: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Move { point: [x, 0.0], shift: true, alt: false },
        make_ctx(Some("6"), "6"),
    )
    .into_iter()
    .collect();
    assert_eq!(hit_max, vec![CodecScrubEffect::Changed(Some("10".to_owned()))]);

    // Nudging further right against max must NOT accumulate a positive remainder dead zone.
    x += 3.0;
    assert!(
        step_codec_scrub(
            &mut scrub,
            ScrubEvent::Move { point: [x, 0.0], shift: false, alt: false },
            make_ctx(Some("10"), "10"),
        )
        .is_empty()
    );

    // Reversing left by exactly 1 step (-4.0 px) immediately steps 10 -> 9 with zero dead zone!
    x -= 4.0;
    let rev: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Move { point: [x, 0.0], shift: false, alt: false },
        make_ctx(Some("10"), "10"),
    )
    .into_iter()
    .collect();
    assert_eq!(rev, vec![CodecScrubEffect::Changed(Some("9".to_owned()))]);

    // Shift + Alt cancels to 1x normal rate and 1x step count.
    x -= 4.0;
    let both: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Move { point: [x, 0.0], shift: true, alt: true },
        make_ctx(Some("9"), "9"),
    )
    .into_iter()
    .collect();
    assert_eq!(both, vec![CodecScrubEffect::Changed(Some("8".to_owned()))]);

    // Escape cancels and restores captured pre-scrub committed text verbatim.
    let cancel: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Up { point: [x, 0.0], cancelled: true, escaped: true },
        make_ctx(Some("8"), "8"),
    )
    .into_iter()
    .collect();
    assert_eq!(
        cancel,
        vec![CodecScrubEffect::Cancelled {
            restore_committed: Some("5".to_owned()),
            restore_value: Some(5.0),
            changed: true,
        }]
    );
    assert_eq!(scrub, CodecScrubState::Idle);
}

#[test]
fn runtime_codec_typing_escape_stepping_scrub_precedence_and_a11y() {
    struct App {
        big_codec: Rc<dyn NumberFieldCodec>,
        frac_codec: Rc<dyn NumberFieldCodec>,
        unproj_codec: Rc<dyn NumberFieldCodec>,
        big: NumberFieldState,
        frac: NumberFieldState,
        unproj: NumberFieldState,
        changes: Vec<Option<String>>,
        commits: Vec<Option<String>>,
        scrubs: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let big = NumberField::new(&s.big)
            .label("Big")
            // Deliberately conflicting f64 settings — codec MUST win!
            .range(0.0..=5.0)
            .step(100.0)
            .codec_shared(Rc::clone(&s.big_codec))
            .scrub(true)
            .scrub_rate(4.0)
            .input(
                text_input(s.big.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("big-in")
                    .size(200.0, 28.0),
            )
            .scrub_target(el().key("big-scrub").size(24.0, 28.0))
            .decrement_button(el().key("big-dec").size(20.0, 28.0))
            .increment_button(el().key("big-inc").size(20.0, 28.0))
            .container(row().key("big-row").size(264.0, 28.0))
            .on_edit(|a: &mut App| &mut a.big)
            .on_change_text(|a: &mut App, t| a.changes.push(t.map(str::to_owned)))
            .on_commit_text(|a: &mut App, t| a.commits.push(t.map(str::to_owned)))
            .on_scrub_text(|a: &mut App, t, p, _| a.scrubs.push((t.map(str::to_owned), p)))
            .build();

        let frac = NumberField::new(&s.frac)
            .label("Fraction")
            .codec_shared(Rc::clone(&s.frac_codec))
            .input(
                text_input(s.frac.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("frac-in")
                    .size(120.0, 28.0),
            )
            .on_edit(|a: &mut App| &mut a.frac)
            .build();

        let unproj = NumberField::new(&s.unproj)
            .label("Unprojected")
            .codec_shared(Rc::clone(&s.unproj_codec))
            .input(
                text_input(s.unproj.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("unproj-in")
                    .size(120.0, 28.0),
            )
            .on_edit(|a: &mut App| &mut a.unproj)
            .build();

        row().size(600.0, 80.0).child(big).child(frac).child(unproj)
    }

    let big_codec: Rc<dyn NumberFieldCodec> =
        Rc::new(Int64Codec::new().range(9_007_199_254_740_992..=9_007_199_254_740_995));
    let frac_codec: Rc<dyn NumberFieldCodec> = Rc::new(EighthsCodec { min: 0, max: 16 });
    let unproj_codec: Rc<dyn NumberFieldCodec> = Rc::new(UnprojectedCodec);

    let init = App {
        frac: NumberFieldState::with_codec(Some("3/8"), frac_codec.as_ref()),
        big: NumberFieldState::from_text("9007199254740993"),
        unproj: NumberFieldState::from_text("1234567890123456789012345678901234567890"),
        big_codec,
        frac_codec,
        unproj_codec,
        changes: Vec::new(),
        commits: Vec::new(),
        scrubs: Vec::new(),
    };
    let mut rt = Runtime::new(init, view, (600.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. A11y JSON projection: exact text in `value`, codec bounds (NOT 0..=5!) in `range`.
    let tree = rt.accessibility_json();
    let big_node = find_a11y(&tree, "big-in").expect("big-in a11y");
    assert_eq!(big_node["role"], "spin-button");
    assert_eq!(big_node["value"], "9007199254740993");
    assert_eq!(
        big_node["range"],
        rune::rune_json::json!([
            9_007_199_254_740_993_i64 as f64,
            9_007_199_254_740_992_i64 as f64,
            9_007_199_254_740_995_i64 as f64,
            1.0,
        ])
    );
    // Neither stepper disabled at 2^53+1 (between 2^53 and 2^53+3).
    assert!(!has_state(find_a11y(&tree, "big-dec").unwrap(), "disabled"));
    assert!(!has_state(find_a11y(&tree, "big-inc").unwrap(), "disabled"));

    // Fraction node carries exact "3/8" alongside [0.375, 0.0, 2.0, 0.125] numeric projection.
    let frac_node = find_a11y(&tree, "frac-in").expect("frac-in a11y");
    assert_eq!(frac_node["value"], "3/8");
    assert_eq!(frac_node["range"], rune::rune_json::json!([0.375, 0.0, 2.0, 0.125]));

    // Unprojected codec omits `range` while preserving exact text and !is_empty().
    assert!(!rt.state.unproj.is_empty());
    let unproj_node = find_a11y(&tree, "unproj-in").expect("unproj-in a11y");
    assert_eq!(unproj_node["value"], "1234567890123456789012345678901234567890");
    assert!(unproj_node["range"].is_null());

    // 2. Focus `big-in`, step Up via keyboard -> exact 2^53 + 2.
    click_key(&mut rt, "big-in");
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740994"));
    assert_eq!(rt.state.changes.last(), Some(&Some("9007199254740994".to_owned())));
    assert_eq!(rt.state.commits.last(), Some(&Some("9007199254740994".to_owned())));

    // 3. Stepper decrement button twice -> hits 2^53 and disables Decrement button!
    click_key(&mut rt, "big-dec");
    click_key(&mut rt, "big-dec");
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740992"));
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "big-dec").unwrap(), "disabled"));

    // 4. Step Up back to 9007199254740993, type invalid out-of-bounds draft, press Escape ->
    //    reverts directly to exact committed text WITHOUT clamping or firing on_commit_text!
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740993"));
    let commits_before_esc = rt.state.commits.len();
    type_str(&mut rt, "999");
    assert!(rt.state.big.is_invalid());
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740993"));
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.big.is_invalid());
    assert_eq!(rt.state.big.text(), "9007199254740993");
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740993"));
    assert_eq!(rt.state.commits.len(), commits_before_esc, "Escape cancel must not fire on_commit");

    // 5. Scrub drag right +8px (+2 steps: 9007199254740993 -> 9007199254740995) then Escape ->
    //    restores exact 9007199254740993 (not lossy f64 9007199254740992)!
    let sc = rect_of(&rt, "big-scrub");
    let sy = sc[1] + sc[3] * 0.5;
    rt.pointer_move(sc[0] + 4.0, sy);
    rt.pointer_down(sc[0] + 4.0, sy);
    rt.pointer_move(sc[0] + 12.0, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740995"));
    press_key(&mut rt, Key::Escape);
    rt.pointer_up(sc[0] + 12.0, sy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.big.committed_text(), Some("9007199254740993"));
    assert_eq!(rt.state.big.text(), "9007199254740993");
    assert_eq!(
        rt.state.scrubs,
        vec![
            (Some("9007199254740993".to_owned()), ScrubPhase::Began),
            (Some("9007199254740995".to_owned()), ScrubPhase::Changed),
            (Some("9007199254740993".to_owned()), ScrubPhase::Cancelled),
        ]
    );

    // 6. Custom EighthsCodec PageUp moves by page_steps() == 8 (3/8 + 1 == 11/8), and Home moves
    //    caret instead of jumping to min.
    click_key(&mut rt, "frac-in");
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.frac.committed_text(), Some("11/8"));
    press_key(&mut rt, Key::Home);
    assert_eq!(rt.state.frac.edit().focus, 0);
    assert_eq!(rt.state.frac.committed_text(), Some("11/8"));

    // 7. AT NumericValue on unprojected codec (from_f64 returns None) leaves exact value intact.
    assert!(rt.accessibility_action("unproj-in", Action::SetValue, Some(ActionData::NumericValue(42.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.unproj.committed_text(), Some("1234567890123456789012345678901234567890"));
}

#[test]
fn erased_text_and_scrub_handlers_work_across_distinct_app_states() {
    struct AppA {
        codec: Rc<dyn NumberFieldCodec>,
        nf: NumberFieldState,
        log: Vec<String>,
    }
    struct AppB {
        codec: Rc<dyn NumberFieldCodec>,
        nf: NumberFieldState,
        count: usize,
    }

    fn build_shared(
        nf: &NumberFieldState,
        codec: Rc<dyn NumberFieldCodec>,
        lens: NumberFieldLens,
        on_change: NumberFieldTextHandler,
        on_commit: NumberFieldTextHandler,
        on_scrub: NumberFieldScrubTextHandler,
    ) -> El {
        NumberField::new(nf)
            .codec_shared(codec)
            .scrub(true)
            .input(
                text_input(nf.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("in")
                    .size(120.0, 28.0),
            )
            .increment_button(el().key("inc").size(20.0, 28.0))
            .on_edit_lens(lens)
            .on_change_text_handler(on_change)
            .on_commit_text_handler(on_commit)
            .on_scrub_text_handler(on_scrub)
            .build()
    }

    fn view_a(s: &AppA, _: &mut Cx<AppA>) -> El {
        build_shared(
            &s.nf,
            Rc::clone(&s.codec),
            NumberFieldLens::from_erased(|sa| &mut sa.downcast::<AppA>().nf),
            NumberFieldTextHandler::from_erased(|sa, t, _| {
                sa.downcast::<AppA>().log.push(format!("ch:{}", t.unwrap_or("")));
            }),
            NumberFieldTextHandler::from_erased(|sa, t, _| {
                sa.downcast::<AppA>().log.push(format!("cm:{}", t.unwrap_or("")));
            }),
            NumberFieldScrubTextHandler::from_erased(|_, _, _, _| {}),
        )
    }

    fn view_b(s: &AppB, _: &mut Cx<AppB>) -> El {
        build_shared(
            &s.nf,
            Rc::clone(&s.codec),
            NumberFieldLens::from_erased(|sa| &mut sa.downcast::<AppB>().nf),
            NumberFieldTextHandler::from_erased(|sa, _, _| sa.downcast::<AppB>().count += 1),
            NumberFieldTextHandler::from_erased(|_, _, _| {}),
            NumberFieldScrubTextHandler::from_erased(|_, _, _, _| {}),
        )
    }

    let codec: Rc<dyn NumberFieldCodec> = Rc::new(FixedDecimalCodec::new(1));

    let mut rt_a = Runtime::new(
        AppA {
            nf: NumberFieldState::with_codec(Some("0.1"), codec.as_ref()),
            codec: Rc::clone(&codec),
            log: Vec::new(),
        },
        view_a,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);
    click_key(&mut rt_a, "inc");
    assert_eq!(rt_a.state.log, vec!["ch:0.2", "cm:0.2"]);

    let mut rt_b = Runtime::new(
        AppB { codec: Rc::clone(&codec), nf: NumberFieldState::empty(), count: 0 },
        view_b,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    click_key(&mut rt_b, "inc");
    assert_eq!(rt_b.state.nf.committed_text(), Some("0.1"));
    assert_eq!(rt_b.state.count, 1);
}

#[test]
fn default_f64_empty_inference_and_text_callbacks_work() {
    let empty = NumberFieldState::empty();
    assert!(empty.is_empty());
    assert_eq!(empty.value(), None);
    assert_eq!(empty.committed_text(), None);

    struct App {
        nf: NumberFieldState,
        texts: Vec<Option<String>>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        NumberField::new(&s.nf)
            .decimals(2)
            .fixed_decimals(true)
            .step(0.5)
            .input(
                text_input(s.nf.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("in")
                    .size(120.0, 28.0),
            )
            .on_edit(|a: &mut App| &mut a.nf)
            .on_commit_text(|a: &mut App, t| a.texts.push(t.map(str::to_owned)))
            .build()
    }
    let mut rt = Runtime::new(
        App { nf: NumberFieldState::new(Some(1.5)), texts: Vec::new() },
        view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    click_key(&mut rt, "in");
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.nf.value(), Some(2.0));
    assert_eq!(rt.state.nf.committed_text(), Some("2.00"));
    assert_eq!(rt.state.texts, vec![Some("2.00".to_owned())]);
}

#[test]
fn fixed_decimal_codec_supports_locale_decimal_separator_and_f64_projections() {
    let codec = FixedDecimalCodec::new(2)
        .range_scaled(-500..=500)
        .step_scaled(25)
        .decimal_separator(',');

    assert_eq!(codec.format_scaled(150), "1,5");
    assert_eq!(codec.format_scaled(200), "2");
    assert_eq!(codec.format_scaled(-25), "-0,25");
    assert_eq!(codec.fixed_decimals(true).format_scaled(150), "1,50");

    // Both ',' and '.' accepted; output normalized to ','.
    assert_eq!(codec.parse_scaled("1,25"), Some(125));
    assert_eq!(codec.parse_scaled("1.25"), Some(125));
    assert_eq!(codec.parse_scaled(",5"), Some(50));
    assert_eq!(codec.parse_scaled(".5"), Some(50));
    assert_eq!(codec.parse_scaled_rounded("1,235"), Some(124));
    assert_eq!(codec.parse_scaled_rounded("1.235"), Some(124));
    assert_eq!(codec.parse_draft(","), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("-,"), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("1,"), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("1."), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("1.5"), CodecDraft::Valid("1,5".to_owned()));
    assert_eq!(codec.parse_draft("1,5"), CodecDraft::Valid("1,5".to_owned()));
    assert_eq!(codec.commit("1.50", None), Some("1,5".to_owned()));
    assert_eq!(codec.commit("1,50", None), Some("1,5".to_owned()));
    assert_eq!(codec.commit("bad", Some("1.25")), Some("1,25".to_owned()));
    assert_eq!(codec.step(Some("1.5"), 1), Some("1,75".to_owned()));
    assert_eq!(codec.step(Some("1,5"), -1), Some("1,25".to_owned()));
    assert_eq!(codec.from_f64(2.5), Some("2,5".to_owned()));
    assert!(codec.at_min(Some("-5,00")));
    assert!(codec.at_max(Some("5,00")));

    // Rejects multiple or mixed separators.
    for bad in ["1,2,3", "1.2.3", "1.2,3", "1,2.3", "1.000,5", ".,"] {
        assert_eq!(codec.parse_draft(bad), CodecDraft::Invalid, "bad={bad}");
        assert_eq!(codec.parse_scaled(bad), None, "bad={bad}");
    }

    // f64 projections for ARIA remain intact when separator is non-dot.
    assert_eq!(codec.to_f64("1,25"), Some(1.25));
    assert_eq!(codec.to_f64("1.25"), Some(1.25));
    assert_eq!(codec.range_f64(), Some((-5.0, 5.0)));
    assert_eq!(codec.step_f64(), Some(0.25));

    // Scale 0 rejects both ',' and '.'.
    let whole = FixedDecimalCodec::new(0).decimal_separator(',');
    assert_eq!(whole.parse_draft(","), CodecDraft::Invalid);
    assert_eq!(whole.parse_draft("1,"), CodecDraft::Invalid);
    assert_eq!(whole.parse_draft("."), CodecDraft::Invalid);

    // Invalid separators fall back to '.'.
    let fallback = FixedDecimalCodec::new(2).decimal_separator('5');
    assert_eq!(fallback.format_scaled(125), "1.25");
    assert_eq!(fallback.parse_scaled("1,25"), None);

    // Multi-byte separator.
    let arabic = FixedDecimalCodec::new(2).decimal_separator('\u{066B}');
    assert_eq!(arabic.format_scaled(125), "1\u{066B}25");
    assert_eq!(arabic.parse_scaled("1\u{066B}25"), Some(125));
    assert_eq!(arabic.to_f64("1\u{066B}25"), Some(1.25));
}

#[test]
fn codec_scrub_ignores_non_finite_moves_without_poisoning_last_x() {
    let codec = Int64Codec::new().range(0..=100);
    let mut scrub = CodecScrubState::Idle;
    let ctx = CodecScrubContext {
        codec: &codec,
        rate: DEFAULT_SCRUB_RATE,
        committed_text: Some("10"),
        current_value: Some(10.0),
        current_text: "10",
    };

    assert!(step_codec_scrub(&mut scrub, ScrubEvent::Down { point: [20.0, 10.0] }, ctx).is_empty());
    let began: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Move { point: [28.0, 10.0], shift: false, alt: false },
        ctx,
    )
    .into_iter()
    .collect();
    assert_eq!(began, vec![CodecScrubEffect::Began(Some("10".into())), CodecScrubEffect::Changed(Some("12".into()))]);

    for bad_x in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(
            step_codec_scrub(&mut scrub, ScrubEvent::Move { point: [bad_x, 10.0], shift: false, alt: false }, ctx)
                .is_empty()
        );
    }

    // Subsequent finite move continues cleanly from last_x = 28.0 (+8 pts = +2 steps -> "14").
    let next: Vec<_> = step_codec_scrub(
        &mut scrub,
        ScrubEvent::Move { point: [36.0, 10.0], shift: false, alt: false },
        ctx,
    )
    .into_iter()
    .collect();
    assert_eq!(next, vec![CodecScrubEffect::Changed(Some("14".into()))]);
}