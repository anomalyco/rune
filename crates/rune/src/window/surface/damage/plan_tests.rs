use super::{Damage, GlyphAtlas, Plan};

#[test]
fn unchanged_diff_marks_the_placeholder_before_it_becomes_a_present_rect() {
    let mut damage = Damage::default();
    let mut draw = |previous| {
        damage.plan_with(
            previous,
            &[],
            (640, 480),
            [0., 0., 0., 1.],
            1,
            GlyphAtlas::default(),
            [0.; 2],
            true,
            false,
        )
    };
    assert!(matches!(draw(None), Plan::All(_)));
    assert_eq!(
        draw(Some(&[])),
        Plan::Part {
            draw: vec![[0, 0, 1, 1]],
            present: vec![[0, 0, 1, 1]]
        }
    );
    assert!(damage.synthetic_present);
    let whole = damage.plan_with(
        None,
        &[],
        (0, 0),
        [0.; 4],
        1,
        GlyphAtlas::default(),
        [0.; 2],
        true,
        false,
    );
    assert!(matches!(whole, Plan::All("empty")));
    assert!(!damage.synthetic_present);
    damage.synthetic_present = true;
    damage.reset();
    assert!(!damage.synthetic_present);
}
