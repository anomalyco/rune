use rune::ElementInfo;
use rune::motion_gate::{ExclusiveInkSpec, Finding, Recording, check, check_json};

const SOURCE: &str = "draft/row-7/header/title";
const TARGET: &str = "saved/row-7/header/title";

fn title(path: &str, x: f32, y: f32) -> ElementInfo {
    let rect = [x, y, 96.0, 20.0];
    ElementInfo {
        role: "text",
        text: Some("Thought".into()),
        text_size: Some([52.0, 16.0]),
        rect,
        target: rect,
        visible: rect,
        ..ElementInfo::stub(path)
    }
}

fn witness() -> ExclusiveInkSpec {
    ExclusiveInkSpec::new("row 7", ["row-7/header/title"]).continuous()
}

fn events(findings: &[Finding]) -> Vec<(&'static str, usize)> {
    findings
        .iter()
        .filter(|f| matches!(f.kind, "exclusive-ink" | "ink-gap" | "handoff-jump"))
        .map(|f| (f.kind, f.frame))
        .collect()
}

#[test]
fn a_lingering_exit_does_not_mask_the_arriving_owners_jump() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.frames = 484;
    rec.start = 484;
    let mut old = title(SOURCE, 358.92, 151.0);
    rec.sample(std::slice::from_ref(&old));
    rec.loads.push(485);
    old.exiting = true;
    old.opacity = 0.65;
    let new = title(TARGET, 357.53, 192.49);
    rec.sample(&[old.clone(), new.clone()]);
    rec.sample(&[old, new]);
    rec.declare_exclusive_ink(witness().during(485, 486));

    for findings in [check(&rec), check_json(&rec.to_json()).unwrap()] {
        assert_eq!(events(&findings), [("exclusive-ink", 485), ("handoff-jump", 485)]);
        let jump = findings.iter().find(|f| f.kind == "handoff-jump").unwrap();
        assert!(jump.detail.contains("+41.49"), "{jump}");
        assert!(jump.detail.contains(SOURCE) && jump.detail.contains(TARGET), "{jump}");
    }
}

#[test]
fn a_direct_swap_between_aliases_only_checks_position_when_requested() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.sample(&[title("tray/label", 40.0, 80.0)]);
    rec.sample(&[title("thread/title", 64.0, 80.0)]);
    let spec = ExclusiveInkSpec::new("prompt", ["tray/label", "thread/title"]);
    rec.declare_exclusive_ink(spec.clone());
    assert!(events(&check(&rec)).is_empty());
    rec.declare_exclusive_ink(spec.continuous());
    assert_eq!(events(&check(&rec)), [("handoff-jump", 1)]);
}

#[test]
fn clipped_ink_and_faint_layers_leave_a_gap_despite_identical_words_nearby() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.declare_exclusive_ink(witness());
    let other = title("saved/row-17/header/title", 24.0, 164.0);
    let mut old = title(SOURCE, 24.0, 100.0);
    let mut new = title(TARGET, 24.0, 100.0);
    rec.sample(&[old.clone(), other.clone()]);
    old.exiting = true;
    old.visible = [24.0, 116.0, 96.0, 4.0]; // only padding
    new.layer_opacity = 0.01;
    rec.sample(&[old.clone(), new.clone(), other.clone()]);
    rec.sample(std::slice::from_ref(&other));
    new.layer_opacity = 1.0;
    rec.sample(&[old, new, other]);
    assert_eq!(events(&check(&rec)), [("ink-gap", 1)]);
}

#[test]
fn a_scroll_out_and_back_then_a_coincident_crossfade_are_clean() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.declare_exclusive_ink(witness().allow_coincident_crossfade(true));
    let mut old = title(SOURCE, 24.0, 100.0);
    let mut new = title(TARGET, 24.0, 100.0);
    rec.sample(std::slice::from_ref(&old));
    rec.sample(&[title(SOURCE, 24.0, -50.0)]);
    rec.sample(std::slice::from_ref(&old));
    old.exiting = true;
    old.opacity = 0.6;
    new.opacity = 0.4;
    new.scrolled[1] = 120.0; // compensated keep
    new.visible = [24.0, 108.0, 96.0, 12.0];
    rec.sample(&[old, new.clone()]);
    new.opacity = 1.0;
    rec.sample(&[new]);
    assert!(events(&check(&rec)).is_empty());
}

#[test]
fn a_handoff_can_ride_a_moving_parent_and_scroll_but_not_jump_inside_them() {
    for extra in [0.0, 0.5, 0.51, 30.0] {
        let mut rec = Recording::new((800.0, 600.0), 120.0);
        rec.declare_exclusive_ink(witness());
        for (path, x, y, scroll, local) in [
            ("panel/draft", 0.0, 0.0, 0.0, 100.0),
            ("panel/draft", 0.0, 0.0, 4.0, 106.0),
            ("panel/saved", 12.0, 24.0, 8.0, 112.0 + extra),
        ] {
            let rect = [x, y, 600.0, 400.0];
            let panel = ElementInfo { rect, visible: rect, target: rect, ..ElementInfo::stub("panel") };
            let branch = ElementInfo { parent: Some(0), rect, target: rect, visible: rect, ..ElementInfo::stub(path) };
            let mut row = title(&format!("{path}/row-7/header/title"), x + 20.0, y + local - scroll);
            row.parent = Some(1);
            row.scrolled[1] = scroll;
            rec.sample(&[panel, branch, row]);
        }
        let found = events(&check(&rec));
        if extra <= 0.5 {
            assert!(found.is_empty(), "{found:?}");
        } else {
            assert_eq!(found, [("handoff-jump", 2)]);
        }
    }
}

#[test]
fn unrelated_scroll_offsets_cannot_cancel_a_jump() {
    for (from, to) in [(0.0, 41.49), (800.0, 758.51)] {
        let mut rec = Recording::new((800.0, 600.0), 120.0);
        rec.declare_exclusive_ink(witness());
        let mut old = title(SOURCE, 20.0, 151.0);
        old.scrolled[1] = from;
        let mut new = title(TARGET, 20.0, 151.0 + from - to);
        new.scrolled[1] = to;
        rec.sample(&[old]);
        rec.sample(&[new]);
        assert_eq!(events(&check(&rec)), [("handoff-jump", 1)]);
    }
}

#[test]
fn a_clipped_gap_does_not_hide_the_jump_on_return() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.declare_exclusive_ink(witness().during(2, 3));
    rec.sample(&[title(SOURCE, 20.0, 151.0)]);
    rec.sample(&[]);
    rec.sample(&[]);
    rec.sample(&[title(TARGET, 20.0, 192.49)]);
    assert_eq!(events(&check(&rec)), [("ink-gap", 2), ("handoff-jump", 3)]);
}

#[test]
fn a_remounted_earlier_branch_takes_over_once() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.declare_exclusive_ink(witness());
    let mut old = title(SOURCE, 20.0, 151.0);
    let mut new = title(TARGET, 20.0, 192.49);
    new.opacity = 0.0;
    rec.sample(&[new.clone(), old.clone()]);
    new.opacity = 0.8;
    rec.sample(&[new, old.clone()]);
    old.exiting = true;
    rec.sample(&[old]);
    assert_eq!(events(&check(&rec)), [("exclusive-ink", 1), ("handoff-jump", 1)]);
}

#[test]
fn a_landing_checks_the_visible_source_not_an_older_hidden_reel() {
    for (landing, correct) in [("Thought", true), ("Earlier", false)] {
        let mut rec = Recording::new((800.0, 600.0), 120.0);
        let mut hidden = title("stack/row-7/header/title", 20.0, 129.0);
        hidden.text = Some("Earlier".into());
        rec.sample(&[hidden.clone()]);
        hidden.visible[3] = 0.0;
        rec.sample(&[hidden.clone(), title(SOURCE, 20.0, 151.0)]);
        rec.sample(&[hidden.clone(), title(SOURCE, 20.0, 151.0)]);
        let mut target = title(TARGET, 20.0, 151.0);
        target.text = Some(landing.into());
        rec.sample(&[hidden, target]);
        rec.declare_exclusive_ink(witness().during(2, 3).promise_destination(3, TARGET));
        for findings in [check(&rec), check_json(&rec.to_json()).unwrap()] {
            if correct {
                assert!(events(&findings).is_empty(), "{findings:?}");
            } else {
                assert_eq!(events(&findings), [("exclusive-ink", 3)]);
                assert!(findings.iter().any(|f| f.detail.contains("expected \"Thought\"")));
            }
        }
    }
}

#[test]
fn a_retiring_label_cannot_speak_for_its_successor() {
    for gap in [false, true] {
        let mut rec = Recording::new((800.0, 600.0), 120.0);
        let mut old = title("stack/row-7/header/title", 20.0, 151.0);
        old.text = Some("Earlier".into());
        rec.sample(&[old.clone()]);
        old.exiting = true;
        if gap { rec.sample(&[]); } else { rec.sample(&[old]); }
        rec.sample(&[title(SOURCE, 20.0, 151.0)]);
        rec.sample(&[title(TARGET, 20.0, 151.0)]);
        for dest in [TARGET, "row-7/header/title"] {
            rec.declare_exclusive_ink(witness().during(if gap { 2 } else { 1 }, 3).promise_destination(3, dest));
        }
        assert!(events(&check(&rec)).is_empty());
    }
}

#[test]
fn a_separate_destination_must_match_the_last_visible_source_across_a_gap() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.sample(&[title(SOURCE, 20.0, 151.0)]);
    rec.sample(&[]);
    rec.sample(&[]);
    let mut target = title(TARGET, 20.0, 151.0);
    target.text = Some("Earlier".into());
    rec.sample(&[target]);
    rec.declare_exclusive_ink(ExclusiveInkSpec::new("row 7", [SOURCE])
        .continuous().during(1, 2).promise_destination(3, TARGET));
    assert_eq!(events(&check(&rec)), [("exclusive-ink", 3)]);
}

#[test]
fn a_promise_checks_the_source_even_when_the_selectors_overlap() {
    let mut rec = Recording::new((800.0, 600.0), 120.0);
    rec.sample(&[title(SOURCE, 20.0, 151.0)]);
    let mut target = title(TARGET, 20.0, 151.0);
    target.text = Some("Earlier".into());
    rec.sample(&[target]);
    rec.declare_exclusive_ink(witness().promise_destination(1, "row-7/header/title"));
    assert_eq!(events(&check(&rec)), [("exclusive-ink", 1)]);
}

#[test]
fn a_promise_can_outlive_the_overlap_check() {
    for later in [true, false] {
        let mut rec = Recording::new((800.0, 600.0), 120.0);
        let mut old = title(SOURCE, 20.0, 151.0);
        old.text = Some("Earlier".into());
        rec.sample(&[old]);
        rec.sample(&[title(TARGET, 20.0, 151.0)]);
        rec.sample(&[]);
        if later { rec.sample(&[title(SOURCE, 20.0, 151.0)]); } else { rec.sample(&[]); }
        let mut dest = title(TARGET, 20.0, 151.0);
        if later { dest.text = Some("Earlier".into()); }
        rec.sample(&[dest]);
        rec.declare_exclusive_ink(ExclusiveInkSpec::new("row 7", [SOURCE])
            .continuous().during(2, 2).promise_destination(4, TARGET));
        let found = events(&check(&rec));
        if later { assert_eq!(found, [("exclusive-ink", 4)]); } else { assert!(found.is_empty(), "{found:?}"); }
    }
}
