//! Unit and fail-closed boundary tests for [`super::AsciiShapeTable::can_shape_in_context`] and
//! [`super::AsciiShapeTable::plan_segments_in_context`].

#![forbid(unsafe_code)]

use std::sync::{Mutex, OnceLock};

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
        closed_anchor_unsafe_mask: u128::MAX,
        closed_neighbor_unsafe_mask: u128::MAX,
        kern_first_mask: 0,
        kern_second_mask: 0,
        glyph_id: [1; ASCII_COUNT],
        notdef_mask: 0,
        base_x_advance: [1; ASCII_COUNT],
        advance_bounds: OnceLock::from(None),
        bounds_seed: Mutex::new(None),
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

const INTER_SEMI: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-SemiBold.ttf");
const IBM_MONO: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

fn pu16(out: &mut Vec<u8>, v: u16) { out.extend_from_slice(&v.to_be_bytes()); }
fn pi16(out: &mut Vec<u8>, v: i16) { out.extend_from_slice(&v.to_be_bytes()); }
fn pu32(out: &mut Vec<u8>, v: u32) { out.extend_from_slice(&v.to_be_bytes()); }

fn build_synth_sfnt(mut tables: Vec<(rune_font::Tag, Vec<u8>)>) -> Vec<u8> {
    tables.sort_unstable_by_key(|(t, _)| t.to_u32());
    let mut out = Vec::new();
    pu32(&mut out, rune_font::SFNT_TRUETYPE);
    pu16(&mut out, tables.len() as u16);
    for _ in 0..3 { pu16(&mut out, 0); }
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(&tag.to_bytes());
        pu32(&mut out, 0);
        pu32(&mut out, off as u32);
        pu32(&mut out, data.len() as u32);
        off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 { out.push(0); }
    }
    out
}

fn synth_ascii_base() -> Vec<(rune_font::Tag, Vec<u8>)> {
    let n: u16 = 98; // 0=.notdef, 1..=95 printable ASCII, 96..=97 alt glyphs
    let mut head = vec![0_u8; 54];
    head[18..20].copy_from_slice(&1000_u16.to_be_bytes());
    let mut hhea = vec![0_u8; 36];
    hhea[34..36].copy_from_slice(&n.to_be_bytes());
    let mut maxp = Vec::new();
    pu32(&mut maxp, 0x0000_5000);
    pu16(&mut maxp, n);
    let mut hmtx = Vec::new();
    for g in 0..n {
        pu16(&mut hmtx, 500 + (g % 7) * 10);
        pi16(&mut hmtx, 0);
    }
    let mut sub12 = Vec::new();
    pu16(&mut sub12, 12); pu16(&mut sub12, 0); pu32(&mut sub12, 28); pu32(&mut sub12, 0);
    pu32(&mut sub12, 1); pu32(&mut sub12, u32::from(b' ')); pu32(&mut sub12, u32::from(b'~')); pu32(&mut sub12, 1);
    let mut cmap = Vec::new();
    for v in [0_u16, 1, 3, 10] { pu16(&mut cmap, v); }
    pu32(&mut cmap, 12);
    cmap.extend_from_slice(&sub12);
    vec![(tags::HEAD, head), (tags::HHEA, hhea), (tags::MAXP, maxp), (tags::HMTX, hmtx), (tags::CMAP, cmap)]
}

fn synth_cov1(gids: &[u16]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, 1); pu16(&mut o, gids.len() as u16);
    for &g in gids { pu16(&mut o, g); }
    o
}

fn synth_lookup(ltype: u16, flag: u16, subs: &[&[u8]]) -> Vec<u8> {
    let mut o = Vec::new();
    pu16(&mut o, ltype); pu16(&mut o, flag); pu16(&mut o, subs.len() as u16);
    let mut off = 6 + subs.len() * 2;
    for s in subs { pu16(&mut o, off as u16); off += s.len(); }
    for s in subs { o.extend_from_slice(s); }
    o
}

fn synth_layout(feat_tag: rune_font::Tag, feat_lookups: &[u16], lookups: &[Vec<u8>]) -> Vec<u8> {
    let mut sl = Vec::new();
    pu16(&mut sl, 1); sl.extend_from_slice(b"latn");
    for v in [8_u16, 4, 0, 0, 0xFFFF, 1, 0] { pu16(&mut sl, v); }
    let mut fl = Vec::new();
    pu16(&mut fl, 1); fl.extend_from_slice(&feat_tag.to_bytes());
    pu16(&mut fl, 8); pu16(&mut fl, 0); pu16(&mut fl, feat_lookups.len() as u16);
    for &li in feat_lookups { pu16(&mut fl, li); }
    let mut ll = Vec::new();
    pu16(&mut ll, lookups.len() as u16);
    let mut off = 2 + lookups.len() * 2;
    for l in lookups { pu16(&mut ll, off as u16); off += l.len(); }
    for l in lookups { ll.extend_from_slice(l); }
    let mut o = Vec::new();
    for v in [1_u16, 0, 10, (10 + sl.len()) as u16, (10 + sl.len() + fl.len()) as u16] { pu16(&mut o, v); }
    o.extend_from_slice(&sl); o.extend_from_slice(&fl); o.extend_from_slice(&ll);
    o
}

#[test]
fn lazy_advance_bounds_defers_init_drops_seed_and_tracks_heap_bytes() {
    let font = FontRef::from_index(INTER_REG, 0).expect("Inter");
    let table = build_default_table(INTER_REG);
    assert!(table.advance_bounds().is_none(), "advance_bounds must stay cold after build");
    assert!(table.advance_bounds_state().is_none());
    assert!(table.has_bounds_seed(), "eligible table must retain BoundsSeed until first read");
    let heap_cold = table.heap_bytes();

    let bounds = table.advance_bounds_with(&font).expect("Inter advance_bounds");
    assert!(bounds.max[slot(b'*')] >= 1321);
    assert!(!table.has_bounds_seed(), "BoundsSeed must be dropped after first init");
    assert!(table.advance_bounds().is_some());
    assert!(matches!(table.advance_bounds_state(), Some(Some(_))));
    assert_ne!(table.heap_bytes(), heap_cold);

    // Nonzero variable coordinates fail closed to `Some(None)` immediately with no `BoundsSeed`.
    let iv_font = FontRef::from_index(INTER_VAR, 0).expect("InterVariable");
    let iv_data = ShaperData::new(&iv_font);
    let iv_inst = rune_font::ShaperInstance::from_variations(
        &iv_font,
        [rune_font::Variation { tag: tags::WGHT, value: 650.0 }],
    );
    let iv_shaper = iv_data.shaper(&iv_font).instance(Some(&iv_inst)).build();
    let iv_plan = ShapePlan::for_shaper(&iv_shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
    let iv_table = AsciiShapeTable::build(INTER_VAR, 0, &iv_shaper, &iv_plan, None, &[], UnicodeBuffer::new()).0.unwrap();
    assert!(!iv_table.has_bounds_seed());
    assert!(matches!(iv_table.advance_bounds_state(), Some(None)));
    assert!(iv_table.advance_bounds_with(&iv_font).is_none());
}

#[test]
fn probe_one_bypass_matches_direct_shaper_on_real_and_synthetic_single_subst_pos_fonts() {
    let assert_all_ascii_0ulp = |label: &str, bytes: &[u8]| {
        let font = FontRef::from_index(bytes, 0).expect(label);
        let data = ShaperData::new(&font);
        let shaper = data.shaper(&font).build();
        let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
        let table = AsciiShapeTable::build(bytes, 0, &shaper, &plan, None, &[], UnicodeBuffer::new()).0.expect(label);
        for b in ASCII_START..=ASCII_END {
            let mut ub = UnicodeBuffer::new();
            ub.set_cluster_level(rune_font::BufferClusterLevel::MonotoneCharacters);
            ub.add(char::from(b), 0);
            ub.set_direction(Direction::LeftToRight);
            ub.set_script(tags::LATN);
            let gb = shaper.shape(ub, rune_font::ShapeOptions::new().plan(Some(&plan)));
            let (infos, pos) = (gb.glyph_infos(), gb.glyph_positions());
            let want_ok = infos.len() == 1 && pos[0].x_offset == 0 && pos[0].y_offset == 0 && pos[0].y_advance == 0;
            if has_byte(table.eligible_mask, b) && want_ok {
                assert_eq!(u32::from(table.glyph_id(b)), infos[0].glyph_id, "{label}: gid for {b:#x}");
                assert_eq!(table.base_x_advance(b), pos[0].x_advance, "{label}: adv for {b:#x}");
            }
        }
        table
    };

    for (label, bytes) in [("Inter-Regular", INTER_REG), ("Inter-SemiBold", INTER_SEMI), ("IBMPlexMono", IBM_MONO)] {
        let _ = assert_all_ascii_0ulp(label, bytes);
    }
    for (label, bytes) in [("Inter-SemiBold", INTER_SEMI), ("IBMPlexMono", IBM_MONO)] {
        let font = FontRef::from_index(bytes, 0).unwrap();
        let data = ShaperData::new(&font);
        let shaper = data.shaper(&font).build();
        let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
        let cm = font.cmap().unwrap();
        let cids: [rune_font::GlyphId; ASCII_COUNT] =
            std::array::from_fn(|s| cm.map(char::from(super::slot_to_byte(s))).unwrap_or(rune_font::GlyphId::NOTDEF));
        let gs = rune_font::audit::Gsub::from_font(&font).unwrap();
        let gp = rune_font::audit::Gpos::from_font(&font).unwrap();
        let m = super::audit::single_glyph_probe_mask(
            &plan, gs.as_ref(), gp.as_ref(), &cids, super::slot_to_byte, PRINTABLE_MASK,
        ).unwrap();
        assert_eq!(m, 0, "{label}: all printable ASCII should bypass 1-glyph probe_one");
    }
    // Explicit global `numr = 1` (`feat_mask == 0`) exposes the exact 18 covered ASCII chars.
    {
        let font = FontRef::from_index(INTER_SEMI, 0).unwrap();
        let data = ShaperData::new(&font);
        let shaper = data.shaper(&font).build();
        let numr = [rune_font::Feature::new(rune_font::Tag::new(*b"numr"), 1)];
        let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &numr).unwrap();
        let cm = font.cmap().unwrap();
        let cids: [rune_font::GlyphId; ASCII_COUNT] =
            std::array::from_fn(|s| cm.map(char::from(super::slot_to_byte(s))).unwrap_or(rune_font::GlyphId::NOTDEF));
        let gs = rune_font::audit::Gsub::from_font(&font).unwrap();
        let gp = rune_font::audit::Gpos::from_font(&font).unwrap();
        let m = super::audit::single_glyph_probe_mask(
            &plan, gs.as_ref(), gp.as_ref(), &cids, super::slot_to_byte, PRINTABLE_MASK,
        ).unwrap();
        assert_eq!(m, 0x4200_0000_0000_23ff_5b00_0000_0000);
        assert_eq!(m.count_ones(), 18);
    }

    // Synthetic font with GSUB SingleSubst (format 2: 'A' -> gid 96) + GPOS SinglePos (format 1: 'B' dx=-45)
    // plus an empty GDEF so `can_cache_probe` and the direct 1-glyph bypass are active.
    let gid_a = (b'A' - b' ') as u16 + 1;
    let gid_b = (b'B' - b' ') as u16 + 1;
    let mut ssub = Vec::new();
    pu16(&mut ssub, 2); pu16(&mut ssub, 8); pu16(&mut ssub, 1); pu16(&mut ssub, 96);
    ssub.extend_from_slice(&synth_cov1(&[gid_a]));
    let mut spos = Vec::new();
    pu16(&mut spos, 1); pu16(&mut spos, 8); pu16(&mut spos, 0x0004); pi16(&mut spos, -45);
    spos.extend_from_slice(&synth_cov1(&[gid_b]));
    let mut gdef = Vec::new();
    for v in [1_u16, 0, 0, 0, 0, 0] { pu16(&mut gdef, v); }
    let mut tables = synth_ascii_base();
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, synth_layout(tags::CALT, &[0], &[synth_lookup(1, 0, &[&ssub])])));
    tables.push((tags::GPOS, synth_layout(tags::KERN, &[0], &[synth_lookup(1, 0, &[&spos])])));
    let sfnt = build_synth_sfnt(tables);
    let sfont = FontRef::from_index(&sfnt, 0).unwrap();
    let sdata = ShaperData::new(&sfont);
    let sshaper = sdata.shaper(&sfont).build();
    let splan = ShapePlan::for_shaper(&sshaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).unwrap();
    let scids: [rune_font::GlyphId; ASCII_COUNT] =
        std::array::from_fn(|s| rune_font::GlyphId::new((s + 1) as u16));
    let sgs = rune_font::audit::Gsub::from_font(&sfont).unwrap();
    let sgp = rune_font::audit::Gpos::from_font(&sfont).unwrap();
    assert_eq!(
        super::audit::single_glyph_probe_mask(
            &splan, sgs.as_ref(), sgp.as_ref(), &scids, super::slot_to_byte, PRINTABLE_MASK,
        ),
        Some(bit(b'A') | bit(b'B')),
    );
    let synth = assert_all_ascii_0ulp("synth-single", &sfnt);
    assert_eq!(synth.glyph_id(b'A'), 96);
    assert_eq!(synth.base_x_advance(b'A'), 500 + (96 % 7) * 10);
    assert_eq!(synth.base_x_advance(b'B'), (500 + (gid_b as i32 % 7) * 10) - 45);
}

#[test]
fn closed_span_bounds_shrink_isolated_colon_and_fail_closed_on_overflow_and_ignore_marks() {
    let semi = build_default_table(INTER_SEMI);
    let heading = b"Section 123: Subsystem Design and Invariants";
    let mask = scan_plain_ascii(heading).unwrap();
    let plan = semi.plan_segments_in_context(heading, 0..heading.len(), mask, true).expect("heading plan");
    assert_eq!(plan.dirty_spans(), [(10, 14)].as_slice(), "expected closed 4-byte span \"3: S\"");
    assert!(plan.is_closed(0));

    // Closing bracket `)` has an overflowed `max_back = 7` ignore rule in Inter and must not close.
    assert!(has_byte(semi.closed_anchor_unsafe_mask, b')'));
    assert!(has_byte(semi.closed_anchor_unsafe_mask, b']'));
    assert!(has_byte(semi.closed_anchor_unsafe_mask, b'}'));
    assert!(!has_byte(semi.closed_anchor_unsafe_mask, b':'));
    // Pre-calt ccmp dotless-i/j (L3 Format 2) cannot be triggered by L52 outputs.
    assert!(!has_byte(semi.closed_neighbor_unsafe_mask, b'i'));
    assert!(!has_byte(semi.closed_neighbor_unsafe_mask, b'j'));
    let bracketed = b"amber lantern orchard foo(123456: S) quiet harbor copper meadow";
    let bmask = scan_plain_ascii(bracketed).unwrap();
    if let Some(bplan) = semi.plan_segments_in_context(bracketed, 0..bracketed.len(), bmask, true) {
        for idx in 0..bplan.dirty_spans().len() {
            assert!(!bplan.is_closed(idx), "span touching `(` / `)` must stay unclosed");
        }
    }

    let synth_chain3 = |backs: &[u16], ins: &[u16], looks: &[u16], recs: &[(u16, u16)]| {
        let hdr = 10 + (backs.len() + ins.len() + looks.len()) * 2 + recs.len() * 4;
        let (mut o, mut covs, mut off) = (Vec::new(), Vec::new(), hdr);
        pu16(&mut o, 3);
        for seq in [backs, ins, looks] {
            pu16(&mut o, seq.len() as u16);
            for &g in seq {
                let c = synth_cov1(&[g]);
                pu16(&mut o, off as u16);
                off += c.len();
                covs.push(c);
            }
        }
        pu16(&mut o, recs.len() as u16);
        for &(si, li) in recs { pu16(&mut o, si); pu16(&mut o, li); }
        for c in covs { o.extend_from_slice(&c); }
        o
    };
    let make_gdef = || {
        let mut g = Vec::new();
        for v in [1_u16, 0, 0, 0, 0, 0] { pu16(&mut g, v); }
        g
    };
    let gid = |b: u8| (b - b' ') as u16 + 1;
    let mut ssub = Vec::new();
    pu16(&mut ssub, 2); pu16(&mut ssub, 8); pu16(&mut ssub, 1); pu16(&mut ssub, 96);
    ssub.extend_from_slice(&synth_cov1(&[gid(b':')]));

    // Synthetic 3-pos contextual lookup (`A : B`) with `IGNORE_MARKS` (flag = 8) fails closed.
    let chain_ab = synth_chain3(&[gid(b'A')], &[gid(b':')], &[gid(b'B')], &[(0, 0)]);
    let mut tables = synth_ascii_base();
    tables.push((tags::GDEF, make_gdef()));
    tables.push((tags::GSUB, synth_layout(tags::CALT, &[1], &[synth_lookup(1, 0, &[&ssub]), synth_lookup(6, 8, &[&chain_ab])])));
    let sfnt = build_synth_sfnt(tables);
    let ign_table = build_default_table(&sfnt);
    assert!(ign_table.context_rules.is_some() && has_byte(ign_table.closed_anchor_unsafe_mask, b':'));
    let sample = b"amber lantern A:B quiet harbor copper meadow";
    if let Some(splan) = ign_table.plan_segments_in_context(sample, 0..sample.len(), scan_plain_ascii(sample).unwrap(), true) {
        assert!(!splan.is_closed(0), "IGNORE_MARKS lookup must fail closed to full segment_pad");
    }

    // Active GPOS PairPos with `value_format2 != 0` covering a non-ASCII GSUB output (gid 96) fails closed.
    let mut ppos = Vec::new();
    for v in [1_u16, 12, 0, 0x0004, 1, 18] { pu16(&mut ppos, v); }
    ppos.extend_from_slice(&synth_cov1(&[96]));
    for v in [1_u16, gid(b'B'), 0] { pu16(&mut ppos, v); }
    let mut t_vf2 = synth_ascii_base();
    t_vf2.push((tags::GDEF, make_gdef()));
    t_vf2.push((tags::GSUB, synth_layout(tags::CALT, &[1], &[synth_lookup(1, 0, &[&ssub]), synth_lookup(6, 0, &[&chain_ab])])));
    t_vf2.push((tags::GPOS, synth_layout(tags::KERN, &[0], &[synth_lookup(2, 0, &[&ppos])])));
    let sfnt_vf2 = build_synth_sfnt(t_vf2);
    let vf2_table = build_default_table(&sfnt_vf2);
    assert!(vf2_table.context_rules.is_some());
    assert_eq!(vf2_table.closed_anchor_unsafe_mask, u128::MAX);

    // Multi-input `ignore sub 'x' ['a', ':']` before `sub 'a' [':'] 'b'` marks both `'a'` and `':'` unsafe.
    let ign_multi = synth_chain3(&[gid(b'x')], &[gid(b'a'), gid(b':')], &[], &[]);
    let chain_low = synth_chain3(&[gid(b'a')], &[gid(b':')], &[gid(b'b')], &[(0, 0)]);
    let mut t_mi = synth_ascii_base();
    t_mi.push((tags::GDEF, make_gdef()));
    t_mi.push((tags::GSUB, synth_layout(tags::CALT, &[1], &[synth_lookup(1, 0, &[&ssub]), synth_lookup(6, 0, &[&ign_multi, &chain_low])])));
    let sfnt_mi = build_synth_sfnt(t_mi);
    let mi_table = build_default_table(&sfnt_mi);
    assert!(mi_table.context_rules.is_some());
    assert!(has_byte(mi_table.closed_anchor_unsafe_mask, b':'));
    assert!(has_byte(mi_table.closed_neighbor_unsafe_mask, b'a'));
    assert!(has_byte(mi_table.closed_neighbor_unsafe_mask, b':'));
    let ms = b"amber lantern xa:b quiet harbor copper meadow";
    if let Some(mp) = mi_table.plan_segments_in_context(ms, 0..ms.len(), scan_plain_ascii(ms).unwrap(), true) {
        assert!(!mp.is_closed(0), "multi-input ignore sub must fail closed");
    }
}

#[test]
fn active_for_anchored_filters_anchor_and_normalizes_tab() {
    let r_abc = make_rule(bit(b'A'), &[bit(b'B')], &[], &[bit(b'C')]);
    let r_space = make_rule(bit(b' '), &[bit(b'X')], &[], &[bit(b'Y')]);
    let set = ContextRuleSet::from_audited(vec![r_abc, r_space], Vec::new(), PRINTABLE_MASK)
        .expect("rule set");

    let abc = bit(b'A') | bit(b'B') | bit(b'C');
    assert_eq!(set.active_for_anchored(bit(b'B') | bit(b'C'), abc), (0, 0));
    assert_eq!(set.active_for_anchored(bit(b'A'), abc), (1, bit(b'A')));
    assert_eq!(set.active_for_anchored(bit(b'A'), bit(b'A') | bit(b'B')), (0, 0));
    assert_eq!(set.active_for_anchored(abc, abc), set.active_for(abc));

    let xty = bit(b'X') | bit(b'\t') | bit(b'Y');
    assert_eq!(set.active_for_anchored(bit(b'\t'), xty), (1 << 1, bit(b' ')));
    assert_eq!(set.active_for_anchored(bit(b'X') | bit(b'Y'), xty), (0, 0));
    assert_eq!(set.active_for_anchored(xty, xty), set.active_for(xty));
}

#[test]
fn dropped_ignore_sub_blocks_closed_span_and_preserves_cr_reachability() {
    let synth_chain3 = |backs: &[u16], ins: &[u16], looks: &[u16], recs: &[(u16, u16)]| {
        let hdr = 10 + (backs.len() + ins.len() + looks.len()) * 2 + recs.len() * 4;
        let (mut o, mut covs, mut off) = (Vec::new(), Vec::new(), hdr);
        pu16(&mut o, 3);
        for seq in [backs, ins, looks] {
            pu16(&mut o, seq.len() as u16);
            for &g in seq {
                let c = synth_cov1(&[g]);
                pu16(&mut o, off as u16);
                off += c.len();
                covs.push(c);
            }
        }
        pu16(&mut o, recs.len() as u16);
        for &(si, li) in recs { pu16(&mut o, si); pu16(&mut o, li); }
        for c in covs { o.extend_from_slice(&c); }
        o
    };
    let synth_lig1 = |first: u16, comps: &[u16], lig: u16| {
        let mut o = Vec::new();
        for v in [1_u16, 8, 1, 14] { pu16(&mut o, v); }
        o.extend_from_slice(&synth_cov1(&[first]));
        for v in [1_u16, 4, lig, (comps.len() + 1) as u16] { pu16(&mut o, v); }
        for &g in comps { pu16(&mut o, g); }
        o
    };
    let synth_single1 = |from: u16, to: u16| {
        let mut o = Vec::new();
        for v in [2_u16, 8, 1, to] { pu16(&mut o, v); }
        o.extend_from_slice(&synth_cov1(&[from]));
        o
    };
    let gid = |b: u8| (b - b' ') as u16 + 1;

    // 1. 3-glyph ligature `b c a -> 97` excludes `a` from `ignore sub a x y'`; closed-span
    // planning must refuse to close `...axyz...` into `xyz` (both cold and on FaceAuditCache hit),
    // while unrelated `...pxyz...` may still close.
    let lig = synth_lig1(gid(b'b'), &[gid(b'c'), gid(b'a')], 97);
    let ssub_y = synth_single1(gid(b'y'), 96);
    let ign_axy = synth_chain3(&[gid(b'x'), gid(b'a')], &[gid(b'y')], &[], &[]);
    let sub_xyz = synth_chain3(&[gid(b'x')], &[gid(b'y')], &[gid(b'z')], &[(0, 1)]);
    let mut tables = synth_ascii_base();
    let mut gdef = Vec::new();
    for v in [1_u16, 0, 0, 0, 0, 0] { pu16(&mut gdef, v); }
    tables.push((tags::GDEF, gdef));
    tables.push((tags::GSUB, synth_layout(
        tags::CALT,
        &[0, 2],
        &[synth_lookup(4, 0, &[&lig]), synth_lookup(1, 0, &[&ssub_y]), synth_lookup(6, 0, &[&ign_axy, &sub_xyz])],
    )));
    let sfnt = build_synth_sfnt(tables);
    let font = FontRef::from_index(&sfnt, 0).expect("valid font");
    let data = ShaperData::new(&font);
    let shaper = data.shaper(&font).build();
    let plan = ShapePlan::for_shaper(&shaper, Direction::LeftToRight, Some(tags::LATN), None, &[]).expect("plan");
    let mut cache = super::FaceAuditCache::new();
    let (t1, buf) = AsciiShapeTable::build_deferred(&sfnt, 0, &shaper, &plan, None, &[], false, Some((1, &mut cache)), UnicodeBuffer::new());
    let t1 = t1.expect("t1").0;
    let (t2, _) = AsciiShapeTable::build_deferred(&sfnt, 0, &shaper, &plan, None, &[], false, Some((1, &mut cache)), buf);
    let t2 = t2.expect("t2").0;
    assert_eq!(cache.gsub_hits, 1);
    assert_eq!(t1.closed_neighbor_unsafe_mask, t2.closed_neighbor_unsafe_mask);
    assert!(has_byte(t1.closed_neighbor_unsafe_mask, b'a'));
    assert!(!has_byte(t1.closed_anchor_unsafe_mask, b'y'));
    let with_a = b"qqqqqqqqqqqqqqqqqqqq axyz qqqqqqqqqqqqqqqqqqqq";
    let without_a = b"qqqqqqqqqqqqqqqqqqqq pxyz qqqqqqqqqqqqqqqqqqqq";
    for tbl in [&t1, &t2] {
        let pa = tbl.plan_segments_in_context(with_a, 0..with_a.len(), scan_plain_ascii(with_a).unwrap(), true).expect("axyz plan");
        assert!(!pa.is_closed(0), "dropped ignore sub must prevent closing across `a`");
        assert!(pa.dirty_spans()[0].0 <= 21, "padded span must retain backtrack `a`");
        let pp = tbl.plan_segments_in_context(without_a, 0..without_a.len(), scan_plain_ascii(without_a).unwrap(), true).expect("pxyz plan");
        assert!(pp.is_closed(0), "context without `a` stays eligible to close");
        assert_eq!(pp.dirty_spans(), [(22, 25)].as_slice());
    }

    // 2. Dropping `ignore sub a x'` must keep a following 2-position `\r y'` rule on the
    // `ContextRule` path so `\r` stays eligible and a later `Single` still populates `reachable`.
    let cr_gid = 96_u16;
    let ign_ax = synth_chain3(&[gid(b'a')], &[gid(b'x')], &[], &[]);
    let sub_cry = synth_chain3(&[cr_gid], &[gid(b'y')], &[], &[(0, 1)]);
    let ssub_cr = synth_single1(cr_gid, 101);
    let gsub_bytes = synth_layout(
        tags::CALT,
        &[0, 2, 3],
        &[
            synth_lookup(4, 0, &[&lig]),
            synth_lookup(1, 0, &[&ssub_y]),
            synth_lookup(6, 0, &[&ign_ax, &sub_cry]),
            synth_lookup(1, 0, &[&ssub_cr]),
        ],
    );
    let gsub = rune_font::audit::Gsub::parse(&gsub_bytes).expect("gsub");
    let mut reachable: Vec<super::index::SlotReach> = (0..super::TOTAL_SLOTS)
        .map(|s| super::index::SlotReach::from([rune_font::GlyphId::new(s as u16 + 1)].as_slice()))
        .collect();
    let mut st = super::audit::AuditState::new();
    st.eligible = super::ALL_AUDITED_MASK;
    super::audit::audit_gsub(&gsub, &super::audit::active_feature_tags(&[]), false, &|_| false, &mut reachable, &mut st)
        .expect("audit_gsub");
    assert!(st.ignore_rules.is_empty());
    assert_eq!(st.context_rules.len(), 2);
    assert!(has_byte(st.ignore_neighbor_unsafe, b'a'));
    assert!(has_byte(st.eligible, b'\r'));
    assert!(reachable[super::SLOT_CR].contains(&rune_font::GlyphId::new(101)));

    // 3. At `MAX_IGNORE_RULES` (32) saturation (both full 32 kept and 31 kept + 1 dropped), an
    // unrecordable 33rd guard must not set `seen` or steer a subsequent `sub x \r'` rule onto the
    // `ContextRule` path (which would evict `\r` as a non-printable anchor before a later `Single`).
    let ssub_cr_n = synth_single1(cr_gid, 100);
    let ign_z = synth_chain3(&[], &[gid(b'z')], &[], &[]);
    let sub_xcr = synth_chain3(&[gid(b'x')], &[cr_gid], &[], &[(0, 1)]);
    let ign_32: Vec<Vec<u8>> = (0..super::context::MAX_IGNORE_RULES as u8)
        .map(|k| synth_chain3(&[], &[gid(b'!' + k)], &[], &[]))
        .collect();
    let ign_32_refs: Vec<&[u8]> = ign_32.iter().map(Vec::as_slice).collect();
    let sat_bytes = synth_layout(
        tags::CALT,
        &[0, 2, 3],
        &[
            synth_lookup(6, 0, &ign_32_refs),
            synth_lookup(1, 0, &[&ssub_cr_n]),
            synth_lookup(6, 0, &[&ign_z, &sub_xcr]),
            synth_lookup(1, 0, &[&ssub_cr]),
        ],
    );
    let sat_gsub = rune_font::audit::Gsub::parse(&sat_bytes).expect("sat gsub");
    let mut sat_reach: Vec<super::index::SlotReach> = (0..super::TOTAL_SLOTS)
        .map(|s| super::index::SlotReach::from([rune_font::GlyphId::new(s as u16 + 1)].as_slice()))
        .collect();
    let mut sat_st = super::audit::AuditState::new();
    sat_st.eligible = super::ALL_AUDITED_MASK;
    super::audit::audit_gsub(&sat_gsub, &super::audit::active_feature_tags(&[]), false, &|_| false, &mut sat_reach, &mut sat_st)
        .expect("sat audit_gsub");
    assert_eq!(sat_st.ignore_rules.len(), super::context::MAX_IGNORE_RULES);
    assert!(has_byte(sat_st.ignore_anchor_unsafe, b'z'));
    assert!(has_byte(sat_st.fallback_next_mask[slot(b'x')], b'\r'));
    assert!(has_byte(sat_st.eligible, b'\r'));
    assert!(sat_reach[super::SLOT_CR].contains(&rune_font::GlyphId::new(101)));

    // 4. Same when 31 raw guards are kept and 1 is dropped (`raw_ign` saturated at 32, `ignore_rules` 31).
    let ign_aw = synth_chain3(&[gid(b'a')], &[gid(b'w')], &[], &[]);
    let mut ign_mix_refs: Vec<&[u8]> = ign_32[..31].iter().map(Vec::as_slice).collect();
    ign_mix_refs.push(&ign_aw);
    let sub_xcr_m = synth_chain3(&[gid(b'x')], &[cr_gid], &[], &[(0, 2)]);
    let mix_bytes = synth_layout(
        tags::CALT,
        &[0, 1, 3, 4],
        &[
            synth_lookup(4, 0, &[&lig]),
            synth_lookup(6, 0, &ign_mix_refs),
            synth_lookup(1, 0, &[&ssub_cr_n]),
            synth_lookup(6, 0, &[&ign_z, &sub_xcr_m]),
            synth_lookup(1, 0, &[&ssub_cr]),
        ],
    );
    let mix_gsub = rune_font::audit::Gsub::parse(&mix_bytes).expect("mix gsub");
    let mut mix_reach: Vec<super::index::SlotReach> = (0..super::TOTAL_SLOTS)
        .map(|s| super::index::SlotReach::from([rune_font::GlyphId::new(s as u16 + 1)].as_slice()))
        .collect();
    let mut mix_st = super::audit::AuditState::new();
    mix_st.eligible = super::ALL_AUDITED_MASK;
    super::audit::audit_gsub(&mix_gsub, &super::audit::active_feature_tags(&[]), false, &|_| false, &mut mix_reach, &mut mix_st)
        .expect("mix audit_gsub");
    assert_eq!(mix_st.ignore_rules.len(), super::context::MAX_IGNORE_RULES - 1);
    assert!(has_byte(mix_st.ignore_anchor_unsafe, b'z'));
    assert!(has_byte(mix_st.eligible, b'\r'));
    assert!(mix_reach[super::SLOT_CR].contains(&rune_font::GlyphId::new(101)));
}

#[test]
fn plan_segments_in_context_isolates_only_unverified_outer_edges() {
    let table = synthetic_table(
        PRINTABLE_MASK,
        PRINTABLE_MASK,
        bit(b'-') | bit(b'>'),
        &[(b'-', b'>')],
        None,
        2,
    );
    let edge = 4_u32; // 2 * segment_pad

    // Left-only emoji outer context with no interior fallback triggers marks only `0..edge` dirty
    // (unclosed so real pre-context is passed to the shaper).
    let left_str = "Done \u{2705} -abcdefghijklmnopqrstuvwxyz";
    let start = "Done \u{2705}".len();
    let left_bytes = left_str.as_bytes();
    let left_mask = scan_plain_ascii(&left_bytes[start..]).unwrap();
    let left_plan = table
        .plan_segments_in_context(left_bytes, start..left_bytes.len(), left_mask, false)
        .expect("left emoji edge should segment");
    assert_eq!(left_plan.dirty_spans(), &[(0, edge)]);
    assert!(!left_plan.is_closed(0));

    // Right-only emoji outer context marks only `n - edge..n` dirty.
    let right_str = "abcdefghijklmnopqrstuvwxyz- \u{2705}";
    let end = "abcdefghijklmnopqrstuvwxyz- ".len();
    let right_bytes = right_str.as_bytes();
    let right_mask = scan_plain_ascii(&right_bytes[..end]).unwrap();
    let right_plan = table
        .plan_segments_in_context(right_bytes, 0..end, right_mask, false)
        .expect("right emoji edge should segment");
    assert_eq!(right_plan.dirty_spans(), &[(end as u32 - edge, end as u32)]);
    assert!(!right_plan.is_closed(0));

    // Both edges unverified (emoji on left, tab on right) keep the clean middle on the table.
    let both_str = "\u{2705}abcdefghijklmnopqrstuvwxyz-0123456789\t";
    let b_start = "\u{2705}".len();
    let b_end = both_str.len() - 1;
    let b_len = (b_end - b_start) as u32;
    let b_mask = scan_plain_ascii(&both_str.as_bytes()[b_start..b_end]).unwrap();
    let both_plan = table
        .plan_segments_in_context(both_str.as_bytes(), b_start..b_end, b_mask, false)
        .expect("both unverified edges should segment");
    assert_eq!(both_plan.dirty_spans(), &[(0, edge), (b_len - edge, b_len)]);
    assert!(!both_plan.is_closed(0) && !both_plan.is_closed(1));

    // Verified right edge still inspects boundary-straddling ASCII pairs when left edge is emoji.
    let mixed = "\u{2705}abcdefghijklmnopqrstuvwxyz->y";
    let m_start = "\u{2705}".len();
    let m_end = mixed.len() - 2;
    let m_len = (m_end - m_start) as u32;
    let m_mask = scan_plain_ascii(&mixed.as_bytes()[m_start..m_end]).unwrap();
    let mixed_plan = table
        .plan_segments_in_context(mixed.as_bytes(), m_start..m_end, m_mask, false)
        .expect("emoji left + straddling ASCII right pair should segment");
    assert_eq!(mixed_plan.dirty_spans(), &[(0, edge), (m_len - 3, m_len)]);

    // Interior trigger overlapping the right edge merges cleanly into one unclosed trailing span.
    let overlap = "abcdefghijklmnopqrstuvwxyz->a\u{2705}";
    let o_end = "abcdefghijklmnopqrstuvwxyz->a".len();
    let o_mask = scan_plain_ascii(&overlap.as_bytes()[..o_end]).unwrap();
    let o_plan = table
        .plan_segments_in_context(overlap.as_bytes(), 0..o_end, o_mask, false)
        .expect("overlapping right-edge trigger should merge");
    assert_eq!(o_plan.dirty_spans(), &[(24, o_end as u32)]);
    assert!(!o_plan.is_closed(0));

    // Short runs without enough clean interior bytes still fall back to full shaping.
    let short = "\u{2705}-abcdefg";
    let s_start = "\u{2705}".len();
    let s_mask = scan_plain_ascii(&short.as_bytes()[s_start..]).unwrap();
    assert!(table.plan_segments_in_context(short.as_bytes(), s_start..short.len(), s_mask, false).is_none());

    // Real Inter-Regular: `Done ✅ ` followed by long prose keeps only the leading edge dirty.
    let inter = build_default_table(INTER_REG);
    let mut prose = String::from("Done \u{2705} ");
    let p_start = "Done \u{2705}".len();
    for _ in 0..8 {
        prose.push_str("amber lantern orchard quiet harbor, copper meadow signal drift - steady breeze. ");
    }
    let p_mask = scan_plain_ascii(&prose.as_bytes()[p_start..]).unwrap();
    let p_plan = inter
        .plan_segments_in_context(prose.as_bytes(), p_start..prose.len(), p_mask, false)
        .expect("Inter run after emoji should segment");
    assert_eq!(p_plan.dirty_spans().len(), 1);
    assert_eq!(p_plan.dirty_spans()[0], (0, u32::from(inter.segment_pad) * 2));
    assert!(!p_plan.is_closed(0));
}
