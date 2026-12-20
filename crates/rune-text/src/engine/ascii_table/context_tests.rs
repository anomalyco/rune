//! Unit and fail-closed boundary tests for [`super::AsciiShapeTable::can_shape_in_context`] and
//! [`super::AsciiShapeTable::plan_segments_in_context`].

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_font::{Direction, FontRef, ShapePlan, ShaperData, UnicodeBuffer, tags};

use super::context::{
    ContextRule, ContextRuleSet, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST, push_ignore_rule,
};
use super::{
    ASCII_COUNT, ASCII_END, ASCII_START, AsciiShapeTable, PRINTABLE_MASK, has_byte,
    scan_plain_ascii, take_pair_delta_lookups,
};

const INTER_REG: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const INTER_VAR: &[u8] =
    include_bytes!("../../../../../themes/opencode/assets/fonts/InterVariable.ttf");

#[inline]
const fn bit(byte: u8) -> u128 {
    1_u128 << byte
}

#[inline]
const fn slot(byte: u8) -> usize {
    (byte - ASCII_START) as usize
}

fn make_rule(in0: u128, back: &[u128], rest: &[u128], look: &[u128]) -> ContextRule {
    let mut b = [0_u128; MAX_CTX_BACK];
    let mut r = [0_u128; MAX_CTX_REST];
    let mut l = [0_u128; MAX_CTX_LOOK];
    b[..back.len()].copy_from_slice(back);
    r[..rest.len()].copy_from_slice(rest);
    l[..look.len()].copy_from_slice(look);
    ContextRule {
        in0,
        adj_mask: 0,
        back_len: back.len() as u8,
        rest_len: rest.len() as u8,
        look_len: look.len() as u8,
        ignore_mask: 0,
        back: b,
        rest: r,
        look: l,
    }
}

fn build_default_table(bytes: &[u8]) -> Box<AsciiShapeTable> {
    let font = FontRef::from_index(bytes, 0).expect("valid font");
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[])
        .expect("shape plan");
    AsciiShapeTable::build(bytes, 0, &shaper, &plan, None, &[], UnicodeBuffer::new())
        .0
        .expect("eligible AsciiShapeTable")
}

fn synthetic_table(
    eligible_mask: u128,
    outer_ctx_eligible_mask: u128,
    edge_context_unsafe_mask: u128,
    pairs: &[(u8, u8)],
    context_rules: Option<Box<ContextRuleSet>>,
    segment_pad: u8,
) -> AsciiShapeTable {
    let mut fallback_next_mask = [0_u128; ASCII_COUNT];
    let (mut pair_first_mask, mut pair_second_mask) = (0_u128, 0_u128);
    for &(a, b) in pairs {
        fallback_next_mask[slot(a)] |= bit(b);
        pair_first_mask |= bit(a);
        pair_second_mask |= bit(b);
    }
    let (anchor_mask, adj_union_mask) = context_rules
        .as_deref()
        .map_or((0, 0), |ctx| (ctx.anchor_mask, ctx.adj_union_mask));
    AsciiShapeTable {
        id: None,
        eligible_mask,
        outer_ctx_eligible_mask,
        non_ascii_context_unsafe_mask: 0,
        edge_context_unsafe_mask,
        fallback_first_mask: pair_first_mask | anchor_mask,
        fallback_second_mask: pair_second_mask | adj_union_mask,
        pair_first_mask,
        pair_second_mask,
        fallback_next_mask,
        context_rules,
        kern_first_mask: 0,
        kern_second_mask: 0,
        glyph_id: [1; ASCII_COUNT],
        notdef_mask: 0,
        base_x_advance: [1; ASCII_COUNT],
        advance_bounds: None,
        kern_offsets: [0; ASCII_COUNT + 1],
        kern_right: Box::default(),
        kern_delta: Box::default(),
        kern_dense: None,
        punct: OnceLock::new(),
        normalized_coords: Box::default(),
        segment_guard: u8::from(segment_pad > 0),
        segment_pad,
    }
}

#[test]
fn can_shape_in_context_admits_safe_slices_and_rejects_sensitive_boundaries() {
    let inter = build_default_table(INTER_REG);
    assert!(has_byte(inter.edge_context_unsafe_mask, b':'));
    assert!(has_byte(inter.edge_context_unsafe_mask, b'-'));

    let item = b"Item a: bold";
    let prefix_mask = scan_plain_ascii(&item[..8]).expect("ascii");
    assert!(
        !inter.can_shape(&item[..8], prefix_mask, true, false),
        "existing can_shape(!whole_text) contract must still fail closed on ':'",
    );
    assert!(
        inter.can_shape_in_context(item, 0..8, prefix_mask, true),
        "safe 'Item a: ' slice followed by 'bold' must be admitted",
    );
    assert!(
        inter.can_shape_in_context(b"a-b", 1..2, bit(b'-'), true),
        "lowercase-bounded '-' must be admitted",
    );

    // Boundary-sensitive pairs across the run edge must reject.
    assert!(!inter.can_shape_in_context(b"1:30", 1..2, bit(b':'), true));
    assert!(!inter.can_shape_in_context(b"1:30", 1..4, scan_plain_ascii(b":30").unwrap(), true));
    assert!(!inter.can_shape_in_context(b"A-B", 1..2, bit(b'-'), true));
    assert!(!inter.can_shape_in_context(b"a->b", 1..2, bit(b'-'), true));

    // Non-ASCII and tab outer context within MAX_CONTEXT_CODEPOINTS must reject.
    let em_after = "foo:\u{2014}".as_bytes();
    assert!(!inter.can_shape_in_context(em_after, 0..4, scan_plain_ascii(b"foo:").unwrap(), true));
    let em_before = "\u{2014}:bar".as_bytes();
    let colon_start = "\u{2014}".len();
    assert!(!inter.can_shape_in_context(
        em_before,
        colon_start..em_before.len(),
        scan_plain_ascii(b":bar").unwrap(),
        true,
    ));
    assert!(!inter.can_shape_in_context(b"foo:\t", 0..4, scan_plain_ascii(b"foo:").unwrap(), true));
    assert!(!inter.can_shape_in_context(b"\t:bar", 1..5, scan_plain_ascii(b":bar").unwrap(), true));

    // Malformed / out-of-bounds ranges must return false without panicking.
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 2..1;
    assert!(!inter.can_shape_in_context(b"abc", reversed, 0, true));
    assert!(!inter.can_shape_in_context(b"abc", 0..4, 0, true));

    // InterVariable puts 'x' in edge_context_unsafe_mask (multiplication context between digits).
    let ivar = build_default_table(INTER_VAR);
    assert!(has_byte(ivar.edge_context_unsafe_mask, b'x'));
    assert!(!ivar.can_shape(b"x", bit(b'x'), true, false));
    assert!(ivar.can_shape_in_context(b"foo x bar", 4..5, bit(b'x'), true));
    assert!(ivar.can_shape_in_context(b"axb", 1..2, bit(b'x'), true));
    assert!(!ivar.can_shape_in_context(b"2x3", 1..2, bit(b'x'), true));
    assert!(!ivar.can_shape_in_context(b"2x3", 1..3, scan_plain_ascii(b"x3").unwrap(), true));
    assert!(!ivar.can_shape_in_context(b"2x3", 0..2, scan_plain_ascii(b"2x").unwrap(), true));
}

#[test]
fn can_shape_in_context_refuses_cross_boundary_ignore_and_ineligible_outer() {
    let elig = PRINTABLE_MASK & !bit(b'Z');
    let outer_elig = elig & !bit(b'Q');
    let mut ignores = Vec::new();
    let ign_bit = push_ignore_rule(
        &mut ignores,
        make_rule(bit(b'-'), &[bit(b'A')], &[], &[bit(b' ')]),
    )
    .expect("ignore rule");
    let mut rule = make_rule(bit(b'-'), &[bit(b'A')], &[], &[]);
    rule.ignore_mask = ign_bit;
    let ctx_rules = ContextRuleSet::from_audited(vec![rule], ignores, elig).expect("rule set");
    let table = synthetic_table(elig, outer_elig, bit(b'-'), &[], Some(ctx_rules), 0);

    // Ignore rule `A - ' '` strictly inside `run_range` (`1..5` = "A- b") suppresses `A -`.
    assert!(table.can_shape_in_context(b"xA- by", 1..5, scan_plain_ascii(b"A- b").unwrap(), true,));
    // Ignore rule reaching into pre-context (`'A'` outside `1..5`) must NOT suppress.
    assert!(!table.can_shape_in_context(b"A- by", 1..5, scan_plain_ascii(b"- by").unwrap(), true,));
    // Ignore rule reaching into post-context (`' '` outside `1..3`) must NOT suppress.
    assert!(!table.can_shape_in_context(b"xA- by", 1..3, scan_plain_ascii(b"A-").unwrap(), true,));

    // Ineligible byte `'Z'` or raw-cmap-mismatched `'Q'` inside the 5-byte window fails closed.
    let dash_y = scan_plain_ascii(b"-y").unwrap();
    assert!(!table.can_shape_in_context(b"Z-y", 1..3, dash_y, true));
    assert!(!table.can_shape_in_context(b"Q-y", 1..3, dash_y, true));
    assert!(!table.can_shape_in_context(b"y-Q", 0..2, dash_y, true));

    // Beyond `MAX_CONTEXT_CODEPOINTS` (5 bytes), `'Q'` cannot be seen by `rune-font`.
    let pad = rune_font::MAX_CONTEXT_CODEPOINTS;
    let mut far = vec![b'Q'];
    far.extend(std::iter::repeat_n(b'a', pad));
    let start = far.len();
    far.extend_from_slice(b"-y");
    assert!(table.can_shape_in_context(&far, start..far.len(), dash_y, true));

    // Runs without any `edge_context_unsafe_mask` byte bypass outer-context rejection.
    assert!(table.can_shape_in_context(b"Zxy", 1..3, scan_plain_ascii(b"xy").unwrap(), true));
}

#[test]
fn plan_segments_in_context_marks_boundary_pairs_and_isolates_multi_span_runs() {
    let table = synthetic_table(
        PRINTABLE_MASK,
        PRINTABLE_MASK,
        bit(b'-') | bit(b'>'),
        &[(b'-', b'>')],
        None,
        1,
    );

    // Pair `('-', '>')` straddling the left boundary marks index 0 dirty.
    let left_full = b"x->abcdefghijklmno";
    let left_mask = scan_plain_ascii(&left_full[2..]).unwrap();
    assert!(
        table
            .plan_segments(&left_full[2..], left_mask, true, false)
            .is_none()
    );
    let left_plan = table
        .plan_segments_in_context(left_full, 2..left_full.len(), left_mask, true)
        .expect("left boundary pair should produce a segmented plan");
    assert_eq!(left_plan.dirty_spans()[0].0, 0);

    // Pair `('-', '>')` straddling the right boundary marks the tail byte dirty.
    let right_full = b"abcdefghijklmno->y";
    let run_len = right_full.len() - 2;
    let right_mask = scan_plain_ascii(&right_full[..run_len]).unwrap();
    let right_plan = table
        .plan_segments_in_context(right_full, 0..run_len, right_mask, true)
        .expect("right boundary pair should produce a segmented plan");
    assert_eq!(right_plan.dirty_spans().last().unwrap().1 as usize, run_len);

    // Pair strictly inside pre-context (`"->"`) must not mark the run dirty.
    let pre_only = b"x->yabcdefghijklmno>";
    let pre_mask = scan_plain_ascii(&pre_only[4..]).unwrap();
    assert!(
        table
            .plan_segments_in_context(pre_only, 4..pre_only.len(), pre_mask, true)
            .is_none()
    );
    assert!(table.can_shape_in_context(pre_only, 4..pre_only.len(), pre_mask, true));

    // Real Inter-Regular multi-span run with a leading `1:30` dirty span and clean tail.
    let inter = build_default_table(INTER_REG);
    let prose = b"bold 1:30 amber lantern orchard quiet harbor copper meadow signal drift \
        under a steady coastal breeze pebble willow ember tide";
    let sub_mask = scan_plain_ascii(&prose[5..]).unwrap();
    assert!(
        inter
            .plan_segments(&prose[5..], sub_mask, true, false)
            .is_none()
    );
    let plan = inter
        .plan_segments_in_context(prose, 5..prose.len(), sub_mask, true)
        .expect("Inter sub-run with isolated '1:30' should segment");
    assert!(plan.dirty_bytes() < prose.len() - 5);
}

#[test]
fn pair_delta_dense_matches_csr_across_boundaries_and_overflow_fallback() {
    let assert_all_match = |tbl: &AsciiShapeTable, label: &str| {
        for b1 in 0..=u8::MAX {
            for b2 in 0..=u8::MAX {
                let got = tbl.pair_delta(b1, b2);
                let exp = if (ASCII_START..=ASCII_END).contains(&b1)
                    && (ASCII_START..=ASCII_END).contains(&b2)
                {
                    tbl.pair_delta_csr(usize::from(b1 - ASCII_START), b2)
                } else {
                    0
                };
                assert_eq!(got, exp, "{label}: ({b1}, {b2})");
            }
        }
    };

    let inter = build_default_table(INTER_REG);
    assert!(inter.kern_dense.is_some());
    let _ = take_pair_delta_lookups();
    assert_all_match(&inter, "Inter-Regular");
    assert_eq!(take_pair_delta_lookups(), 256 * 256);

    let boundary = inter.clone_with_overrides(
        &[],
        &[
            (b'A', b'V', i32::from(i16::MIN)),
            (b'T', b'o', i32::from(i16::MAX)),
            (ASCII_START, ASCII_END, -1),
            (ASCII_END, ASCII_START, 1),
        ],
    );
    assert!(boundary.kern_dense.is_some());
    assert_eq!(boundary.pair_delta(b'A', b'V'), i32::from(i16::MIN));
    assert_eq!(boundary.pair_delta(b'T', b'o'), i32::from(i16::MAX));
    assert_all_match(&boundary, "i16 boundary");

    for (label, delta) in [
        ("overflow hi", i32::from(i16::MAX) + 1),
        ("overflow lo", i32::from(i16::MIN) - 1),
    ] {
        let ov = inter.clone_with_overrides(&[], &[(b'A', b'V', delta)]);
        assert!(ov.kern_dense.is_none(), "{label}: dense must be None");
        let _ = take_pair_delta_lookups();
        assert_eq!(ov.pair_delta(b'A', b'V'), delta);
        assert_eq!(take_pair_delta_lookups(), 1);
        assert_all_match(&ov, label);
    }

    // Zero-kern table allocates no dense buffer; dense table reports exact boxed bytes.
    let zero = synthetic_table(PRINTABLE_MASK, PRINTABLE_MASK, 0, &[], None, 0);
    let zero_cloned = zero.clone_with_overrides(&[], &[]);
    assert!(zero_cloned.kern_dense.is_none());
    assert_all_match(&zero_cloned, "zero-kern");
    let one_dense = zero.clone_with_overrides(&[], &[(b'A', b'V', -42)]);
    let one_csr = zero.clone_with_overrides(&[], &[(b'A', b'V', i32::from(i16::MAX) + 1)]);
    assert!(one_dense.kern_dense.is_some() && one_csr.kern_dense.is_none());
    assert_eq!(
        one_dense.heap_bytes(),
        one_csr.heap_bytes() + std::mem::size_of::<[i16; ASCII_COUNT * ASCII_COUNT]>(),
    );
}
