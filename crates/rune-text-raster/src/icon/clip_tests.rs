//! Unit tests for inline SVG `<clipPath>` scratch buffers and cycle/depth guards.

use std::fmt::Write as _;

use rune_core::SmallVec;

use super::{ClipDefs, Fill, MAX_CLIP_DEPTH, Point, Transform, is_empty_mask};

fn px_at(buf: &[u8], side: u32, x: u32, y: u32) -> u8 {
    buf[(y * side + x) as usize]
}

#[test]
fn cycle_detection_depth_cap_and_sibling_reuse_keep_visiting_inline() {
    // Self-cycle terminates without panicking and preserves the entry's own clip shape.
    let self_defs = ClipDefs::parse(
        r#"<defs><clipPath id="a" clip-path="url(#a)"><rect x="0" y="0" width="12" height="24"/></clipPath></defs>"#,
    );
    let self_mask = self_defs
        .resolve_shape_mask("a", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("self-cycle mask");
    assert_eq!(px_at(&self_mask, 24, 4, 12), 255);
    assert_eq!(px_at(&self_mask, 24, 18, 12), 0);

    // Mutual 2-cycle intersects both shapes once and stops before revisiting `a`.
    let mutual_defs = ClipDefs::parse(
        r#"<defs>
            <clipPath id="a" clip-path="url(#b)"><rect x="0" y="0" width="16" height="24"/></clipPath>
            <clipPath id="b" clip-path="url(#a)"><rect x="8" y="0" width="16" height="24"/></clipPath>
        </defs>"#,
    );
    let mutual_mask = mutual_defs
        .resolve_shape_mask("a", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("mutual-cycle mask");
    assert_eq!(px_at(&mutual_mask, 24, 12, 12), 255);
    assert_eq!(px_at(&mutual_mask, 24, 2, 12), 0);
    assert_eq!(px_at(&mutual_mask, 24, 20, 12), 0);

    // Sibling child shapes referencing the same `clipPath` are not treated as a cycle.
    let sibling_defs = ClipDefs::parse(
        r#"<defs>
            <clipPath id="s"><rect x="0" y="0" width="12" height="24"/></clipPath>
            <clipPath id="u">
                <rect x="0" y="0" width="24" height="12" clip-path="url(#s)"/>
                <rect x="0" y="12" width="24" height="12" clip-path="url(#s)"/>
            </clipPath>
        </defs>"#,
    );
    let sibling_mask = sibling_defs
        .resolve_shape_mask("u", Transform::IDENTITY, Point::ZERO, 24, || None)
        .expect("sibling-reuse mask");
    assert_eq!(px_at(&sibling_mask, 24, 4, 6), 255);
    assert_eq!(px_at(&sibling_mask, 24, 18, 6), 0);
    assert_eq!(px_at(&sibling_mask, 24, 4, 18), 255);
    assert_eq!(px_at(&sibling_mask, 24, 18, 18), 0);

    // A chain longer than `MAX_CLIP_DEPTH` (8) stops after the 8th clip (`c7`, x=14..24),
    // ignores `c8` (x=20..24), and never spills the inline `visiting` buffer.
    let mut chain = String::from("<defs>");
    for i in 0..(MAX_CLIP_DEPTH + 2) {
        let x = if i < MAX_CLIP_DEPTH { i * 2 } else { 20 };
        let w = 24 - x;
        if i + 1 < MAX_CLIP_DEPTH + 2 {
            write!(
                chain,
                r#"<clipPath id="c{i}" clip-path="url(#c{})"><rect x="{x}" y="0" width="{w}" height="24"/></clipPath>"#,
                i + 1,
            )
            .unwrap();
        } else {
            write!(
                chain,
                r#"<clipPath id="c{i}"><rect x="{x}" y="0" width="{w}" height="24"/></clipPath>"#,
            )
            .unwrap();
        }
    }
    chain.push_str("</defs>");
    let chain_defs = ClipDefs::parse(&chain);
    let mut no_bbox = || None;
    let mut visiting: SmallVec<usize, MAX_CLIP_DEPTH> = SmallVec::new();
    let chain_mask = chain_defs
        .rasterize_def("c0", Transform::IDENTITY, Point::ZERO, 24, &mut no_bbox, &mut visiting)
        .expect("chain mask");
    assert!(visiting.is_empty());
    assert!(!visiting.spilled());
    assert_eq!(px_at(&chain_mask, 24, 12, 12), 0);
    assert_eq!(px_at(&chain_mask, 24, 16, 12), 255);

    // Early return on an `objectBoundingBox` clip with `None` bbox also pops `visiting`.
    let obb_defs = ClipDefs::parse(
        r#"<defs><clipPath id="obb" clipPathUnits="objectBoundingBox"><rect x="0" y="0" width="1" height="1"/></clipPath></defs>"#,
    );
    let obb_mask = obb_defs
        .rasterize_def("obb", Transform::IDENTITY, Point::ZERO, 8, &mut no_bbox, &mut visiting)
        .expect("obb mask");
    assert!(is_empty_mask(&obb_mask));
    assert!(visiting.is_empty());
    assert!(!visiting.spilled());
}

#[test]
fn rule_stack_spills_past_16_and_restores_inherited_clip_rules() {
    let ring = r#"<path d="M0 0h24v24h-24Z M6 6h12v12h-12Z"/>"#;
    let mut body = String::new();
    // Depth 1: evenodd; depths 2..=16: 15 plain groups (fills the 16-slot inline stack).
    body.push_str(r#"<g clip-rule="evenodd">"#);
    for _ in 0..15 {
        body.push_str("<g>");
    }
    // Depth 17: nonzero (spills `rule_stack` to heap); depth 18: plain; depth 19: evenodd.
    body.push_str(r#"<g clip-rule="nonzero"><g><g clip-rule="evenodd">"#);
    write!(body, r#"<clipPath id="d19">{ring}</clipPath>"#).unwrap();
    body.push_str("</g></g>");
    write!(body, r#"<clipPath id="d17">{ring}</clipPath>"#).unwrap();
    body.push_str("</g>");
    write!(body, r#"<clipPath id="d16">{ring}</clipPath>"#).unwrap();
    for _ in 0..16 {
        body.push_str("</g>");
    }
    write!(body, r#"<clipPath id="d0">{ring}</clipPath>"#).unwrap();

    let defs = ClipDefs::parse(&body);
    assert_eq!(defs.defs["d19"].shapes[0].clip_rule, Fill::EvenOdd);
    assert_eq!(defs.defs["d17"].shapes[0].clip_rule, Fill::NonZero);
    assert_eq!(defs.defs["d16"].shapes[0].clip_rule, Fill::EvenOdd);
    assert_eq!(defs.defs["d0"].shapes[0].clip_rule, Fill::NonZero);

    for (id, center_expected) in [("d19", 0u8), ("d17", 255), ("d16", 0), ("d0", 255)] {
        let mask = defs
            .resolve_shape_mask(id, Transform::IDENTITY, Point::ZERO, 24, || None)
            .expect(id);
        assert_eq!(px_at(&mask, 24, 2, 2), 255, "{id}: outer frame");
        assert_eq!(px_at(&mask, 24, 12, 12), center_expected, "{id}: center");
    }
}

#[test]
fn clip_shapes_stay_inline_up_to_four_and_spill_above_four() {
    let empty_defs = ClipDefs::parse(r#"<defs><clipPath id="empty"/></defs>"#);
    let empty_def = &empty_defs.defs["empty"];
    assert!(empty_def.shapes.is_empty());
    assert!(!empty_def.shapes.spilled());
    let empty_mask = empty_defs
        .resolve_shape_mask("empty", Transform::IDENTITY, Point::ZERO, 16, || None)
        .expect("empty mask");
    assert!(is_empty_mask(&empty_mask));

    for count in 1..=8usize {
        let mut body = String::from(r#"<defs><clipPath id="s">"#);
        for i in 0..count {
            write!(body, r#"<rect x="{}" y="0" width="2" height="32"/>"#, i * 4).unwrap();
        }
        body.push_str("</clipPath></defs>");

        let defs = ClipDefs::parse(&body);
        let def = &defs.defs["s"];
        assert_eq!(def.shapes.len(), count);
        assert_eq!(def.shapes.spilled(), count > 4, "count={count}");

        let mask = defs
            .resolve_shape_mask("s", Transform::IDENTITY, Point::ZERO, 32, || None)
            .expect("strip mask");
        for i in 0..8usize {
            let strip_expected = if i < count { 255 } else { 0 };
            assert_eq!(px_at(&mask, 32, (i * 4 + 1) as u32, 16), strip_expected, "count={count} i={i}");
            assert_eq!(px_at(&mask, 32, (i * 4 + 2) as u32, 16), 0, "gap count={count} i={i}");
        }
    }
}
