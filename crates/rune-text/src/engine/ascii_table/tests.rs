//! Deterministic 0-ULP parity, fail-closed overflow/edge-flag, and zero-shape resize tests for
//! bounded multi-byte contextual rules in [`super::AsciiShapeTable`] (`Part of #7351`).

#![forbid(unsafe_code)]

use std::rc::Rc;
use std::time::Duration;

use rune_font::FontError;

use crate::engine::{
    AnalysisMode, BaseDirection, EngineScratch, FamilyStack, LineBreakConfig, ShapedParagraph,
    SpanInput,
};
use crate::fonts::blob::FontBlob;
use crate::fonts::collection::{FamilyId, FontCollection};
use crate::fonts::locale::GenericFamily;
use crate::{
    Affinity, Alignment, BoundingBox, Flow, ParagraphLayout, TextDir, TextFlow, TextInput,
    TextLayout, TextStyle, TextSystem,
};

use super::audit::{AuditState, audit_rule_masks, audit_rule_masks_with_ignore};
use super::context::{
    ContextRule, ContextRuleSet, MAX_CONTEXT_RULES, MAX_CTX_BACK, MAX_CTX_LOOK, MAX_CTX_REST,
    MAX_IGNORE_RULES, push_ignore_rule, push_or_merge_rule,
};
use super::segment::{MIN_SEGMENT_CLEAN_BYTES, MIN_SINGLE_SEGMENT_CLEAN_BYTES};
use super::{
    ASCII_COUNT, ASCII_START, AsciiShapeTable, MAX_CONTEXT_PAD, PRINTABLE_MASK, has_byte,
    scan_plain_ascii,
};

const INTER: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../../rune-text-fonts/assets/IBMPlexMono-Regular.ttf");

#[inline]
const fn bit(byte: u8) -> u128 {
    1_u128 << byte
}

#[inline]
fn slot(byte: u8) -> usize {
    usize::from(byte - ASCII_START)
}

fn ok_masks(masks: &[u128]) -> impl Iterator<Item = Result<u128, FontError>> + '_ {
    masks.iter().copied().map(Ok)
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

fn local_text_system() -> TextSystem {
    TextSystem::new_local(&[INTER, PLEX], ("Inter", "IBM Plex Mono"))
}

fn make_inter_collection() -> (FontCollection, FamilyId) {
    let mut col = FontCollection::new();
    col.register_fonts(FontBlob::from_static(INTER), None);
    col.register_fonts(FontBlob::from_static(PLEX), None);
    let inter = col.family_id("Inter").expect("Inter registered");
    let mono = col.family_id("IBM Plex Mono").expect("IBM Plex Mono registered");
    col.set_generic_families(GenericFamily::SansSerif, [inter]);
    col.set_generic_families(GenericFamily::Monospace, [mono]);
    (col, inter)
}

fn editor_input(content: &str, style: TextStyle, wrap_anywhere: bool) -> TextInput<'_> {
    TextInput {
        by_paragraph: true,
        dir: TextDir::Plaintext(Some(Flow::Ltr)),
        wrap_anywhere,
        ..TextInput::plain(content, &[], style)
    }
}

fn unwrap_pl(tl: TextLayout) -> Rc<ParagraphLayout> {
    match tl {
        TextLayout::Paragraphs(p) => p,
        _ => panic!("expected ParagraphLayout"),
    }
}

fn drain_clone(pl: &Rc<ParagraphLayout>) -> Rc<ParagraphLayout> {
    let mut ts = local_text_system();
    let mut out = Rc::clone(pl);
    if out.waiting() {
        let moved = ts.fill_paragraphs_in_place(
            &mut out,
            Duration::MAX,
            (0.0, f32::INFINITY),
            f32::INFINITY,
        );
        assert_eq!(moved, Some(false), "draining deferred proportional rows must not shift height");
        assert!(!out.waiting(), "drain must settle every waiting paragraph");
    }
    out
}

fn build_doc(
    count: usize,
    sep: &str,
    make_line: impl Fn(usize) -> String,
) -> (String, Vec<(usize, usize)>) {
    let mut doc = String::new();
    let mut ranges = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            doc.push_str(sep);
        }
        let s = doc.len();
        doc.push_str(&make_line(i));
        ranges.push((s, doc.len()));
    }
    (doc, ranges)
}

fn assert_shaped_0ulp(expected: &ShapedParagraph, actual: &ShapedParagraph, label: &str) {
    assert_eq!(expected.runs.len(), actual.runs.len(), "{label}: run count");
    for (i, (er, ar)) in expected.runs.iter().zip(actual.runs.iter()).enumerate() {
        assert_eq!(er.byte_start, ar.byte_start, "{label}: run {i} byte_start");
        assert_eq!(er.byte_end, ar.byte_end, "{label}: run {i} byte_end");
        assert_eq!(er.cluster_start, ar.cluster_start, "{label}: run {i} cluster_start");
        assert_eq!(er.cluster_end, ar.cluster_end, "{label}: run {i} cluster_end");
        assert_eq!(er.glyph_start, ar.glyph_start, "{label}: run {i} glyph_start");
        assert_eq!(er.glyph_end, ar.glyph_end, "{label}: run {i} glyph_end");
        assert_eq!(er.advance.to_bits(), ar.advance.to_bits(), "{label}: run {i} advance");
    }
    assert_eq!(expected.clusters.len(), actual.clusters.len(), "{label}: cluster count");
    for (i, (ec, ac)) in expected.clusters.iter().zip(actual.clusters.iter()).enumerate() {
        assert_eq!(ec.byte_start, ac.byte_start, "{label}: cluster {i} byte_start");
        assert_eq!(ec.byte_len, ac.byte_len, "{label}: cluster {i} byte_len");
        assert_eq!(ec.advance.to_bits(), ac.advance.to_bits(), "{label}: cluster {i} advance");
        assert_eq!(ec.glyph_data, ac.glyph_data, "{label}: cluster {i} glyph_data");
    }
    assert_eq!(expected.glyphs.len(), actual.glyphs.len(), "{label}: glyph count");
    for (i, (eg, ag)) in expected.glyphs.iter().zip(actual.glyphs.iter()).enumerate() {
        assert_eq!(eg.id, ag.id, "{label}: glyph {i} id");
        assert_eq!(eg.x.to_bits(), ag.x.to_bits(), "{label}: glyph {i} x");
        assert_eq!(eg.y.to_bits(), ag.y.to_bits(), "{label}: glyph {i} y");
        assert_eq!(eg.advance.to_bits(), ag.advance.to_bits(), "{label}: glyph {i} advance");
    }
}

fn assert_bb_0ulp(a: BoundingBox, b: BoundingBox, label: &str) {
    assert_eq!(a.x0.to_bits(), b.x0.to_bits(), "{label}: x0 mismatch {a:?} vs {b:?}");
    assert_eq!(a.y0.to_bits(), b.y0.to_bits(), "{label}: y0 mismatch {a:?} vs {b:?}");
    assert_eq!(a.x1.to_bits(), b.x1.to_bits(), "{label}: x1 mismatch {a:?} vs {b:?}");
    assert_eq!(a.y1.to_bits(), b.y1.to_bits(), "{label}: y1 mismatch {a:?} vs {b:?}");
}

fn assert_flow_0ulp(
    waiting: &ParagraphLayout,
    drained: &ParagraphLayout,
    samples: &[(usize, usize)],
    label: &str,
) {
    let (wf, df) = (TextFlow::Paragraphs(waiting), TextFlow::Paragraphs(drained));
    assert_eq!(wf.width().to_bits(), df.width().to_bits(), "{label}: width 0-ULP");
    assert_eq!(wf.full_width().to_bits(), df.full_width().to_bits(), "{label}: full_width 0-ULP");
    assert_eq!(wf.height().to_bits(), df.height().to_bits(), "{label}: height 0-ULP");
    for &(ls, le) in samples {
        for at in ls..=le {
            let is_soft = df.visual_line(at, Affinity::Upstream)
                != df.visual_line(at, Affinity::Downstream);
            if !is_soft && at != ls && at != le && (at - ls) % 13 != 0 {
                continue;
            }
            for side in [Affinity::Upstream, Affinity::Downstream] {
                assert_eq!(wf.visual_line(at, side), df.visual_line(at, side), "{label} at={at}");
                assert_bb_0ulp(
                    wf.caret(at, side, 1.5),
                    df.caret(at, side, 1.5),
                    &format!("{label} caret at={at}"),
                );
                assert_eq!(
                    wf.line_edge_with_affinity(at, side, false),
                    df.line_edge_with_affinity(at, side, false),
                    "{label} edge start at={at}",
                );
                assert_eq!(
                    wf.line_edge_with_affinity(at, side, true),
                    df.line_edge_with_affinity(at, side, true),
                    "{label} edge end at={at}",
                );
            }
        }
        let mid = ls + (le - ls) / 2;
        let wr = wf.range_boxes_with_lines(ls, mid, false);
        let dr = df.range_boxes_with_lines(ls, mid, false);
        assert_eq!(wr.len(), dr.len(), "{label}: range_boxes len");
        for (k, (wb, db)) in wr.iter().zip(&dr).enumerate() {
            assert_eq!(wb.2, db.2, "{label}: range_box line {k}");
            assert_bb_0ulp(wb.0, db.0, &format!("{label}: range_box {k}"));
        }
        let cb = df.caret(mid, Affinity::Downstream, 0.0);
        let y_mid = (cb.y0 + cb.y1) * 0.5;
        for x in [-4.0_f32, 0.0, cb.x0 + 1.0, 800.0] {
            let (wh, dh) = (wf.hit(x, y_mid), df.hit(x, y_mid));
            assert_eq!((wh.index, wh.side), (dh.index, dh.side), "{label} hit({x})");
        }
    }
}

fn shape_plain(engine: &mut EngineScratch, col: &FontCollection, inter: FamilyId, text: &str) -> std::sync::Arc<ShapedParagraph> {
    let span = SpanInput::plain(FamilyStack::from_slice(&[inter]), 14.0);
    engine.shape_paragraph(
        text,
        &span,
        &[],
        &[],
        &[],
        BaseDirection::Ltr,
        AnalysisMode::default(),
        LineBreakConfig::default(),
        true,
        col,
    )
}

#[test]
fn inter_context_rules_admit_false_positive_space_punct_and_reject_real_triggers_0ulp() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut ts = local_text_system();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("Inter AsciiLine");
    let sp = ascii.shape_plan.as_ref().expect("Inter AsciiShapePlan");
    let table = &sp.table;
    let ctx = table.context_rules.as_deref().expect("Inter must populate context_rules");
    assert!(ctx.rule_count() > 0 && ctx.rule_count() <= MAX_CONTEXT_RULES);
    assert!(ctx.ignore_count() > 0 && ctx.ignore_count() <= MAX_IGNORE_RULES);
    assert!(table.heap_bytes() >= std::mem::size_of::<AsciiShapeTable>() + ctx.heap_bytes());
    let max_adv = sp.max_x_advance().expect("Inter must expose static max_x_advance bounds");
    assert!(max_adv[usize::from(b'*' - ASCII_START)] >= 1321, "asterisk bound must cover asterisk.case");
    let long_arrow: i64 = b"--->".iter().map(|&b| i64::from(max_adv[usize::from(b - ASCII_START)])).sum();
    assert!(long_arrow >= 5492, "long-arrow bound must cover rightLongArrow2, got {long_arrow}");
    assert!(table.clone_with_overrides(&[], &[]).max_x_advance().is_none(), "synthetic clone fails closed");
    assert!(has_byte(table.fallback_second_mask, b' '), "fallback_second_mask keeps space for callers");
    assert!(!has_byte(table.pair_first_mask, b' '), "space must leave pair_first_mask");
    assert!(!has_byte(table.pair_second_mask, b' '), "space must leave pair_second_mask");

    let (col, inter) = make_inter_collection();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;
    let mut fast = EngineScratch::new();
    for _ in 0..4 {
        let _warm = shape_plain(&mut fast, &col, inter, "warmup plain ascii run");
    }

    let admitted = [
        "  - alpha item",
        "- [ ] unchecked task",
        "- [x] checked task",
        "let alpha = beta",
        "value -a and a- and =a and a= and [a and a[",
        "foo - bar",
        "foo  -  bar",
        "foo = bar",
        "foo : bar",
        "# Section alpha: quiet harbor notes",
        ":- ",
        " -)",
        "((alpha))",
        "A - alpha",
        "alpha - B",
        "row 0001 -a",
        "a == b",
        "a -- b",
        "a <= b",
        "cargo check --workspace --target debug",
        "A-b", "a-B", "A- b", "slot-0 #1", "row-12", "utf-8", "pr-42", "v2-beta", "line:42",
        "x=1", "foo(1) bar",
    ];
    for s in admitted {
        let mask = scan_plain_ascii(s.as_bytes()).expect("plain ascii");
        assert!(table.can_shape(s.as_bytes(), mask, true, true), "must admit {s:?}");
        let hits_before = fast.shaper.ascii_hits;
        let exp = shape_plain(&mut reference, &col, inter, s);
        let got = shape_plain(&mut fast, &col, inter, s);
        assert_eq!(fast.shaper.ascii_hits, hits_before + 1, "must hit fast path for {s:?}");
        assert_shaped_0ulp(&exp, &got, s);
    }

    let rejected = [
        ":-)", "A - B", "A  -  B", "A -B", "A- B", "A = B", "A  =  B", "((A", "[[0", "1:",
        "a->b", "a=>b", "a <- b", "a --> b", "a ==> b", "a <=> b", "12:30", "[0]", "arr[0]",
        "0001 - 2",
    ];
    for s in rejected {
        let mask = scan_plain_ascii(s.as_bytes()).expect("plain ascii");
        assert!(!table.can_shape(s.as_bytes(), mask, true, true), "must reject {s:?}");
        let exp = shape_plain(&mut reference, &col, inter, s);
        let got = shape_plain(&mut fast, &col, inter, s);
        assert_shaped_0ulp(&exp, &got, s);
    }

    // Tab must never match a literal-space `ignore sub` slot (`A-\tb` cannot suppress `A-`).
    assert!(scan_plain_ascii(b"A-\tb").is_none());
    let tab_mask = bit(b'A') | bit(b'-') | bit(b'\t') | bit(b'b');
    let (tab_act, _) = ctx.active_for(tab_mask);
    assert!(!ctx.matches_any_at(b"A- b", 1, tab_act), "literal space must suppress A-");
    assert!(ctx.matches_any_at(b"A-\tb", 1, tab_act), "tab must not suppress A-");
    assert_eq!(ctx.max_match_input_len_at(b"A-\tb", 1, tab_act), 2);
    assert!(!table.can_shape(b"A-\tb", tab_mask, true, true), "A-\\tb must reject");
    let space_mask = bit(b'A') | bit(b'-') | bit(b' ') | bit(b'b');
    assert!(
        !table.can_shape(b"A-\tb", space_mask, true, true),
        "raw tab must reject even when caller sets space bit",
    );

    let slice = b"  - alpha item";
    let slice_mask = scan_plain_ascii(slice).expect("plain ascii");
    assert!(!table.can_shape(slice, slice_mask, true, false), "!whole_text must fail closed");
    assert!(!table.can_shape(slice, slice_mask, false, true), "!plain_ascii must fail closed");

    let clean_long = "  - [ ] alpha beta gamma delta epsilon zeta quiet harbor drift";
    let clean_mask = scan_plain_ascii(clean_long.as_bytes()).expect("plain ascii");
    assert!(table.plan_segments(clean_long.as_bytes(), clean_mask, true, true).is_none());

    for (text, needle) in [
        ("amber lantern orchard quiet harbor copper meadow signal drift pebble willow breeze :-)", ":-)"),
        ("amber lantern orchard quiet harbor copper meadow A - B signal drift pebble willow breeze", " - "),
    ] {
        let mask = scan_plain_ascii(text.as_bytes()).expect("plain ascii");
        let plan = table.plan_segments(text.as_bytes(), mask, true, true).expect("dirty plan");
        let pos = text.find(needle).expect("needle") + 1;
        assert!(
            plan.dirty_spans().iter().any(|&(s, e)| (s as usize) <= pos && (e as usize) > pos),
            "dirty spans must cover {needle:?}",
        );
        let exp = shape_plain(&mut reference, &col, inter, text);
        let got = shape_plain(&mut fast, &col, inter, text);
        assert_shaped_0ulp(&exp, &got, text);
    }
}

#[test]
fn context_rule_overflow_and_edge_flags_fail_closed() {
    let mut rules = Vec::new();
    assert!(push_or_merge_rule(&mut rules, make_rule(bit(b'b'), &[bit(b'a')], &[], &[bit(b'c')])));
    assert!(push_or_merge_rule(&mut rules, make_rule(bit(b'd'), &[bit(b'a')], &[], &[bit(b'c')])));
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].in0, bit(b'b') | bit(b'd'));
    assert_eq!(rules[0].adj_mask, bit(b'a') | bit(b'c'));

    let mut st = AuditState::new();
    st.eligible = PRINTABLE_MASK | bit(b'\r') | bit(b'\n');
    for k in 0..MAX_CONTEXT_RULES {
        let look_b = b'!' + k as u8;
        audit_rule_masks(bit(b'b'), ok_masks(&[bit(b'a')]), ok_masks(&[]), ok_masks(&[bit(look_b)]), false, &mut st)
            .expect("rule insert");
    }
    assert_eq!(st.context_rules.len(), MAX_CONTEXT_RULES);
    assert_eq!(st.fallback_next_mask[slot(b'a')], 0);
    assert_eq!(st.fallback_next_mask[slot(b'b')], 0);

    // Coalescing at capacity still succeeds without poisoning 2-byte pairs.
    audit_rule_masks(bit(b'c'), ok_masks(&[bit(b'a')]), ok_masks(&[]), ok_masks(&[bit(b'!')]), false, &mut st)
        .expect("coalesce at cap");
    assert_eq!(st.context_rules.len(), MAX_CONTEXT_RULES);
    assert_eq!(st.context_rules[0].in0, bit(b'b') | bit(b'c'));

    // 65th distinct rule fails closed to 2-byte pair fallback.
    audit_rule_masks(bit(b'y'), ok_masks(&[bit(b'x')]), ok_masks(&[]), ok_masks(&[bit(b'z')]), false, &mut st)
        .expect("overflow fallback");
    assert_eq!(st.context_rules.len(), MAX_CONTEXT_RULES);
    assert!(has_byte(st.fallback_next_mask[slot(b'x')], b'y'));
    assert!(has_byte(st.edge_unsafe, b'y'));

    // Per-side bound overflow fails closed to 2-byte pairs while preserving edge flags and max_*.
    let mut ov_back = AuditState::new();
    ov_back.eligible = PRINTABLE_MASK;
    let back7 = [bit(b'p'); MAX_CTX_BACK + 1];
    audit_rule_masks(bit(b'q'), ok_masks(&back7), ok_masks(&[]), ok_masks(&[]), false, &mut ov_back).unwrap();
    assert!(ov_back.context_rules.is_empty());
    assert!(has_byte(ov_back.fallback_next_mask[slot(b'p')], b'q'));
    assert!(has_byte(ov_back.edge_unsafe, b'q'));
    assert_eq!(ov_back.max_back as usize, MAX_CTX_BACK + 1);

    let mut ov_rest = AuditState::new();
    ov_rest.eligible = PRINTABLE_MASK;
    let rest5 = [bit(b'r'); MAX_CTX_REST + 1];
    audit_rule_masks(bit(b'q'), ok_masks(&[]), ok_masks(&rest5), ok_masks(&[]), false, &mut ov_rest).unwrap();
    assert!(ov_rest.context_rules.is_empty());
    assert!(has_byte(ov_rest.fallback_next_mask[slot(b'q')], b'r'));
    assert!(has_byte(ov_rest.edge_unsafe, b'q'));
    assert_eq!(ov_rest.max_input_tail as usize, MAX_CTX_REST + 1);

    let mut ov_look = AuditState::new();
    ov_look.eligible = PRINTABLE_MASK;
    let look7 = [bit(b's'); MAX_CTX_LOOK + 1];
    audit_rule_masks(bit(b'q'), ok_masks(&[]), ok_masks(&[]), ok_masks(&look7), false, &mut ov_look).unwrap();
    assert!(ov_look.context_rules.is_empty());
    assert!(has_byte(ov_look.fallback_next_mask[slot(b'q')], b's'));
    assert!(has_byte(ov_look.edge_unsafe, b'q'));
    assert_eq!(ov_look.max_look as usize, MAX_CTX_LOOK + 1);

    // Zero mask past MAX_CTX_* still preserves ctx_unsafe / early-exit semantics.
    let mut z_back = AuditState::new();
    z_back.eligible = PRINTABLE_MASK;
    let mut back_zero = [bit(b'p'); MAX_CTX_BACK + 1];
    back_zero[MAX_CTX_BACK] = 0;
    audit_rule_masks(bit(b'm'), ok_masks(&back_zero), ok_masks(&[]), ok_masks(&[]), false, &mut z_back).unwrap();
    assert!(has_byte(z_back.ctx_unsafe, b'm'));
    assert!(z_back.context_rules.is_empty());
    assert_eq!(z_back.fallback_next_mask[slot(b'p')], 0);

    let mut z_rest = AuditState::new();
    z_rest.eligible = PRINTABLE_MASK;
    let mut rest_zero = [bit(b'r'); MAX_CTX_REST + 1];
    rest_zero[MAX_CTX_REST] = 0;
    audit_rule_masks(bit(b'm'), ok_masks(&[]), ok_masks(&rest_zero), ok_masks(&[]), false, &mut z_rest).unwrap();
    assert_eq!(z_rest.ctx_unsafe, 0);
    assert_eq!(z_rest.edge_unsafe, 0);
    assert!(z_rest.context_rules.is_empty());

    // Non-printable in0, skips, total_pos == 1, total_pos == 2, and pure-input total_pos >= 3.
    let mut flags = AuditState::new();
    flags.eligible = PRINTABLE_MASK | bit(b'\r') | bit(b'\n') | bit(b'\t');
    audit_rule_masks(bit(b'\n') | bit(b'-'), ok_masks(&[bit(b'A')]), ok_masks(&[]), ok_masks(&[bit(b'B')]), false, &mut flags).unwrap();
    assert!(!has_byte(flags.eligible, b'\n'));
    assert!(has_byte(flags.eligible, b'-'));
    assert_eq!(flags.context_rules[0].in0, bit(b'-'));

    audit_rule_masks(bit(b'\r') | bit(b'\t'), ok_masks(&[bit(b'A')]), ok_masks(&[]), ok_masks(&[bit(b'B')]), false, &mut flags).unwrap();
    assert!(!has_byte(flags.eligible, b'\r') && !has_byte(flags.eligible, b'\t'));
    assert_eq!(flags.context_rules.len(), 1);

    audit_rule_masks(bit(b'k'), ok_masks(&[bit(b'A')]), ok_masks(&[]), ok_masks(&[bit(b'B')]), true, &mut flags).unwrap();
    assert!(!has_byte(flags.eligible, b'k'));
    audit_rule_masks(bit(b'u'), ok_masks(&[]), ok_masks(&[]), ok_masks(&[]), false, &mut flags).unwrap();
    assert!(!has_byte(flags.eligible, b'u'));
    audit_rule_masks(bit(b'v'), ok_masks(&[bit(b'w')]), ok_masks(&[]), ok_masks(&[]), false, &mut flags).unwrap();
    assert!(has_byte(flags.fallback_next_mask[slot(b'w')], b'v'));
    assert!(has_byte(flags.edge_unsafe, b'v'));
    audit_rule_masks(bit(b'a'), ok_masks(&[]), ok_masks(&[bit(b'b'), bit(b'c')]), ok_masks(&[]), false, &mut flags).unwrap();
    assert!(has_byte(flags.edge_unsafe, b'a'));

    // `adj_mask` picks `rest[0]` (not `look[0]`) when `rest_len > 0`, and tab/non-ASCII/bounds are safe.
    let r_rest_look = make_rule(bit(b'a'), &[bit(b' ')], &[bit(b'b')], &[bit(b'c')]);
    let set = ContextRuleSet::from_audited(vec![r_rest_look], Vec::new(), PRINTABLE_MASK)
        .expect("rule set");
    assert_eq!(set.adj_union_mask, bit(b' ') | bit(b'b'));
    let (act, in0) = set.active_for(bit(b'\t') | bit(b'a') | bit(b'b') | bit(b'c'));
    assert_eq!((act, in0), (1, bit(b'a')));
    assert!(set.matches_any_at(b"\tabc", 1, act));
    assert_eq!(set.max_match_input_len_at(b"\tabc", 1, act), 2);
    assert!(!set.matches_any_at(b"\x80abc", 1, act));
    assert!(!set.matches_any_at(b" ab\xff", 1, act));
    assert!(!set.matches_any_at(b"abc", 0, act));
    assert!(!set.matches_any_at(b" ab", 1, act));
    assert!(!set.matches_any_at(b" abc", usize::MAX, act));

    let r_in3 = make_rule(bit(b'a'), &[], &[bit(b'b'), bit(b'c')], &[]);
    let set3 =
        ContextRuleSet::from_audited(vec![r_in3], Vec::new(), PRINTABLE_MASK).expect("set3");
    let (act3, _) = set3.active_for(bit(b'a') | bit(b'b') | bit(b'c'));
    assert_eq!(set3.max_match_input_len_at(b"abc", 0, act3), 3);
    assert_eq!(set3.max_match_input_len_at(b"abx", 0, act3), 0);
    assert!(
        ContextRuleSet::from_audited(vec![r_in3], Vec::new(), PRINTABLE_MASK & !bit(b'c'))
            .is_none()
    );
}

#[test]
fn resize_760_to_387_and_immediate_jump_zero_shapes_across_punct_orders() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);

    for tok in ["a-", "-a", "a=", "=a", "a[", "[a"] {
        let (doc, ranges) = build_doc(1_200, "\n", |i| {
            format!(
                "row {i:04} {tok} amber lantern orchard quiet harbor {tok} copper meadow signal drift pebble willow breeze harbor drift"
            )
        });
        let spec = editor_input(&doc, style, false);
        let samples = [ranges[50], ranges[600], ranges[1_100]];

        let mut ts = local_text_system();
        let pl_760 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
        assert!(pl_760.waiting(), "{tok}: 760px layout must stay waiting");
        let shaped_760 = ts.shaped;

        let pl_724 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(724.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl_760)),
        ));
        assert_eq!(ts.shaped - shaped_760, 0, "{tok}: 760 -> 724 must shape 0 paragraphs");

        let pl_387 = unwrap_pl(ts.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(387.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(pl_724)),
        ));
        assert_eq!(ts.shaped - shaped_760, 0, "{tok}: 724 -> 387 must shape 0 paragraphs");
        assert!(pl_387.waiting(), "{tok}: 387px layout must stay waiting");
        assert!(!TextFlow::Paragraphs(&pl_387).piece_at(ranges[600].0).shaped);
        assert!(TextFlow::Paragraphs(&pl_387).height() > 1_200.0 * 20.0, "{tok}: must wrap at 387px");

        let drained_387 = drain_clone(&pl_387);
        assert_flow_0ulp(&pl_387, &drained_387, &samples, &format!("{tok} step 387"));

        let mut ts_jump = local_text_system();
        let j0 = unwrap_pl(ts_jump.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
        let jump_before = ts_jump.shaped;
        let j1 = unwrap_pl(ts_jump.layout_text_owned(
            &spec,
            true,
            1.0,
            Some(387.0),
            Alignment::Start,
            Some(TextLayout::Paragraphs(j0)),
        ));
        assert_eq!(ts_jump.shaped - jump_before, 0, "{tok}: immediate 760 -> 387 must shape 0");
        assert_flow_0ulp(&j1, &drained_387, &samples, &format!("{tok} jump 387"));
    }

    let mut saw_dash_wrap = false;
    for (line, wrap_anywhere, widths) in [
        ("amber -a", false, &[52.0_f32, 54.0, 56.0, 58.0][..]),
        ("amber -a", true, &[52.0_f32, 54.0, 56.0, 58.0][..]),
        ("amber-a", false, &[48.0_f32, 50.0, 52.0, 54.0][..]),
    ] {
        let dash_after = line.find('-').expect("dash") + 1;
        let (doc, ranges) = build_doc(80, "\n", |_| line.to_string());
        let spec = editor_input(&doc, style, wrap_anywhere);
        for &w in widths {
            let mut ts = local_text_system();
            let wide = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
            assert!(wide.waiting(), "tight {line:?} wa={wrap_anywhere}: wide must wait");
            let before = ts.shaped;
            let narrow = unwrap_pl(ts.layout_text_owned(
                &spec,
                true,
                1.0,
                Some(w),
                Alignment::Start,
                Some(TextLayout::Paragraphs(wide)),
            ));
            assert_eq!(ts.shaped - before, 0, "tight {line:?} wa={wrap_anywhere} w={w}: shape 0");
            let (ls, le) = ranges[30];
            assert!(!TextFlow::Paragraphs(&narrow).piece_at(ls).shaped);
            let drained = drain_clone(&narrow);
            let df = TextFlow::Paragraphs(&drained);
            if df.visual_line(ls + dash_after, Affinity::Upstream)
                != df.visual_line(ls + dash_after, Affinity::Downstream)
            {
                saw_dash_wrap = true;
            }
            assert_flow_0ulp(&narrow, &drained, &[(ls, le)], &format!("tight {line:?} wa={wrap_anywhere} w={w}"));
        }
    }
    assert!(saw_dash_wrap, "tight fixture must wrap strictly between '-' and 'a'");
}

#[test]
fn markdown_bullets_tasks_and_code_assignments_resize_with_zero_offscreen_shapes() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let (doc, ranges) = build_doc(1_500, "\n", |i| match i % 6 {
        0 => format!("# Section alpha: overview of quiet harbor notes row {i:04} with copper meadow drift and willow breeze"),
        1 => format!("  - bullet item {i:04} describing amber lantern orchard quiet harbor and steady coastal breeze"),
        2 => format!("- [ ] unchecked task {i:04} reviewing pebble willow ember tide along the quiet breakwater"),
        3 => format!("- [x] completed task {i:04} archiving silver cedar meadow notes for the quiet harbor log"),
        4 => format!("    let target_name = default_value plus amber lantern orchard quiet harbor note {i:04}"),
        _ => format!("  - nested [alpha] entry = beta and a-b trailing detail for quiet harbor row {i:04}"),
    });
    let spec = editor_input(&doc, style, false);
    let samples = [ranges[100], ranges[101], ranges[102], ranges[750], ranges[754], ranges[1_400]];

    let mut ts = local_text_system();
    let pl_760 = unwrap_pl(ts.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    assert!(pl_760.waiting(), "markdown 760px layout must wait");
    let shaped_760 = ts.shaped;

    let pl_520 = unwrap_pl(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(520.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_760)),
    ));
    assert_eq!(ts.shaped - shaped_760, 0, "markdown 760 -> 520 must shape 0 paragraphs");

    let pl_387 = unwrap_pl(ts.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(387.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(pl_520)),
    ));
    assert_eq!(ts.shaped - shaped_760, 0, "markdown 520 -> 387 must shape 0 paragraphs");
    assert!(pl_387.waiting(), "markdown 387px layout must wait");
    for (ls, _) in [ranges[100], ranges[750], ranges[1_400]] {
        assert!(!TextFlow::Paragraphs(&pl_387).piece_at(ls).shaped, "offscreen row at {ls} must stay waiting");
    }
    assert!(TextFlow::Paragraphs(&pl_387).height() > 1_500.0 * 20.0, "markdown must wrap at 387px");

    let drained = drain_clone(&pl_387);
    assert_flow_0ulp(&pl_387, &drained, &samples, "markdown step 387");

    let mut ts_jump = local_text_system();
    let j0 = unwrap_pl(ts_jump.layout_text_owned(&spec, true, 1.0, Some(760.0), Alignment::Start, None));
    let before = ts_jump.shaped;
    let j1 = unwrap_pl(ts_jump.layout_text_owned(
        &spec,
        true,
        1.0,
        Some(387.0),
        Alignment::Start,
        Some(TextLayout::Paragraphs(j0)),
    ));
    assert_eq!(ts_jump.shaped - before, 0, "markdown immediate 760 -> 387 must shape 0");
    assert_flow_0ulp(&j1, &drained, &samples, "markdown jump 387");
}

#[test]
fn inter_multiglyph_ligature_prefixes_stay_fast_and_match_full_shaping_0ulp() {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let mut ts = local_text_system();
    let ascii = ts.ascii_line_with(style, 1.0, false, &[]).expect("Inter AsciiLine");
    let table = &ascii.shape_plan.as_ref().expect("Inter AsciiShapePlan").table;
    let ctx = table.context_rules.as_deref().expect("Inter must populate context_rules");
    assert!(ctx.rule_count() <= MAX_CONTEXT_RULES);

    let cmd = "cargo check --workspace --target debug log number 000";
    let cmd_mask = scan_plain_ascii(cmd.as_bytes()).expect("plain ascii");
    assert!(table.can_shape(cmd.as_bytes(), cmd_mask, true, true), "must admit flag prefix line");
    assert!(
        table.plan_segments(cmd.as_bytes(), cmd_mask, true, true).is_none(),
        "flag prefix line must stay on the clean ASCII fast path",
    );

    let dirty_arrow =
        "amber lantern orchard quiet harbor copper meadow signal drift pebble willow breeze a --> b";
    let dirty_mask = scan_plain_ascii(dirty_arrow.as_bytes()).expect("plain ascii");
    let plan = table.plan_segments(dirty_arrow.as_bytes(), dirty_mask, true, true).expect("dirty plan");
    let arrow_pos = dirty_arrow.find("-->").expect("needle") + 1;
    assert!(
        plan.dirty_spans().iter().any(|&(s, e)| (s as usize) <= arrow_pos && (e as usize) > arrow_pos),
        "dirty spans must cover full 3-glyph ligature",
    );

    for slice in [b"a -- b".as_slice(), b"a == b".as_slice(), b"a <= b".as_slice()] {
        let mask = scan_plain_ascii(slice).expect("plain ascii");
        assert!(
            !table.can_shape(slice, mask, true, false),
            "!whole_text must fail closed for multi-glyph ligature anchor in {slice:?}",
        );
    }

    let (col, inter) = make_inter_collection();
    let mut reference = EngineScratch::new();
    reference.shaper.ascii_fast_path = false;
    let mut fast = EngineScratch::new();
    for _ in 0..4 {
        let _warm = shape_plain(&mut fast, &col, inter, "warmup plain ascii run");
    }

    let samples = [
        "---", "===", "<<=", "<--", "==>", "a--", "==a", "<=", "!=", "!==", "...",
        "fi", "fl", "ffi", "ffl",
        "a -- b", "a == b", "a <= b", "a --> b", "a ==> b", "a <=> b",
        "a <-- b", "a --- b", "a === b", "a != b", "a !== b", "a ... b",
        "a<<=b", "a--b", "a==b", "a<=b", "a->b", "a=>b", "a<-b",
        "office waffle efficient",
        "cargo check --workspace --target debug",
    ];
    for s in samples {
        let exp = shape_plain(&mut reference, &col, inter, s);
        let got = shape_plain(&mut fast, &col, inter, s);
        assert_shaped_0ulp(&exp, &got, s);
    }

    let tokens = ["-", "=", "<", ">", "!", ".", ":", "f", "i", "l", "a", " "];
    let tail = ["-", "=", ">", "<", "i", "l", "a", " "];
    let mut buf = String::with_capacity(8);
    for t0 in tokens {
        for t1 in tokens {
            for t2 in tail {
                buf.clear();
                buf.push('a');
                buf.push_str(t0);
                buf.push_str(t1);
                buf.push_str(t2);
                buf.push('b');
                let exp = shape_plain(&mut reference, &col, inter, &buf);
                let got = shape_plain(&mut fast, &col, inter, &buf);
                assert_shaped_0ulp(&exp, &got, &buf);
            }
        }
    }
}

#[test]
fn padded_edit_window_matches_full_can_shape_for_max_17_byte_rule() {
    assert_eq!(MAX_CONTEXT_PAD, 16);
    // 17-byte rule (`bl = 6`, `in0 = 1`, `rl = 4`, `ll = 6`): matches `b"abcdefG1234UVWXYZ"`.
    let pat = b"abcdefG1234UVWXYZ";
    let rule = make_rule(
        bit(b'G'),
        &[bit(b'f'), bit(b'e'), bit(b'd'), bit(b'c'), bit(b'b'), bit(b'a')],
        &[bit(b'1'), bit(b'2'), bit(b'3'), bit(b'4')],
        &[bit(b'U'), bit(b'V'), bit(b'W'), bit(b'X'), bit(b'Y'), bit(b'Z')],
    );
    let context_rules =
        ContextRuleSet::from_audited(vec![rule], Vec::new(), PRINTABLE_MASK).expect("rule set");
    let (anchor_mask, adj_union_mask) = (context_rules.anchor_mask, context_rules.adj_union_mask);
    let mut fallback_next_mask = [0_u128; ASCII_COUNT];
    fallback_next_mask[slot(b'-')] |= bit(b'>');
    let table = AsciiShapeTable {
        id: None,
        eligible_mask: PRINTABLE_MASK,
        outer_ctx_eligible_mask: PRINTABLE_MASK,
        non_ascii_context_unsafe_mask: 0,
        edge_context_unsafe_mask: 0,
        fallback_first_mask: anchor_mask | bit(b'-'),
        fallback_second_mask: adj_union_mask | bit(b'>'),
        pair_first_mask: bit(b'-'),
        pair_second_mask: bit(b'>'),
        fallback_next_mask,
        context_rules: Some(context_rules), closed_anchor_unsafe_mask: u128::MAX, closed_neighbor_unsafe_mask: u128::MAX,
        kern_first_mask: 0,
        kern_second_mask: 0,
        glyph_id: [1; ASCII_COUNT],
        notdef_mask: 0,
        base_x_advance: [1; ASCII_COUNT],
        advance_bounds: std::sync::OnceLock::from(None), bounds_seed: std::sync::Mutex::new(None),
        kern_offsets: [0; ASCII_COUNT + 1],
        kern_right: Box::default(),
        kern_delta: Box::default(),
        kern_dense: None,
        punct: std::sync::OnceLock::new(),
        normalized_coords: Box::default(),
        segment_guard: 0,
        segment_pad: 0,
    };

    let full_ok = |bytes: &[u8]| {
        scan_plain_ascii(bytes).is_some_and(|m| table.can_shape(bytes, m, true, true))
    };
    let window_ok = |old: &[u8], new: &[u8], start: usize, new_end: usize| {
        if !full_ok(old) {
            return false;
        }
        let lo = start.saturating_sub(MAX_CONTEXT_PAD);
        let hi = new_end.saturating_add(MAX_CONTEXT_PAD).min(new.len());
        let slice = &new[lo..hi];
        scan_plain_ascii(slice).is_some_and(|m| table.can_shape(slice, m, true, true))
    };

    assert!(!full_ok(pat), "17-byte rule must reject full pattern");
    let offset = 24usize;
    let margin = vec![b'_'; offset];

    // Inserting the missing byte at every position 0..17 completes the 17-byte rule.
    for pos in 0..pat.len() {
        let mut old = margin.clone();
        old.extend_from_slice(&pat[..pos]);
        old.extend_from_slice(&pat[pos + 1..]);
        old.extend_from_slice(&margin);
        let mut new = old.clone();
        new.insert(offset + pos, pat[pos]);
        assert!(full_ok(&old), "incomplete pattern missing byte {pos} must pass");
        assert!(!full_ok(&new), "completed pattern at byte {pos} must fail");
        assert!(!window_ok(&old, &new, offset + pos, offset + pos + 1), "insert {pos}");

        let mut benign = old.clone();
        benign.insert(offset + pos, b'.');
        assert_eq!(window_ok(&old, &benign, offset + pos, offset + pos + 1), full_ok(&benign));
    }

    // Deleting a separator byte at every interior join 1..17 completes the 17-byte rule.
    for pos in 1..pat.len() {
        let mut old = margin.clone();
        old.extend_from_slice(&pat[..pos]);
        old.push(b'!');
        old.extend_from_slice(&pat[pos..]);
        old.extend_from_slice(&margin);
        let mut new = old.clone();
        new.remove(offset + pos);
        assert!(full_ok(&old), "split pattern at join {pos} must pass");
        assert!(!full_ok(&new), "joined pattern at join {pos} must fail");
        assert!(!window_ok(&old, &new, offset + pos, offset + pos), "delete join {pos}");
    }

    // Contextual 2-byte pair `->` formed by deleting `'!'`.
    let old_pair = [margin.as_slice(), b"-!>", margin.as_slice()].concat();
    let new_pair = [margin.as_slice(), b"->", margin.as_slice()].concat();
    assert!(full_ok(&old_pair));
    assert!(!window_ok(&old_pair, &new_pair, offset + 1, offset + 1));

    // Unchanged `old` containing the 17-byte rule is still rejected on a distant edit.
    let dirty_old = [margin.as_slice(), pat.as_slice(), margin.as_slice()].concat();
    let mut dirty_new = dirty_old.clone();
    dirty_new.push(b'.');
    assert!(!window_ok(&dirty_old, &dirty_new, dirty_old.len(), dirty_new.len()));
}

#[test]
fn plan_segments_single_span_and_multi_span_clean_byte_thresholds() {
    let arrow_table = |segment_pad: u8| {
        let mut fallback_next_mask = [0_u128; ASCII_COUNT];
        fallback_next_mask[slot(b'-')] |= bit(b'>');
        AsciiShapeTable {
            id: None,
            eligible_mask: PRINTABLE_MASK,
            outer_ctx_eligible_mask: PRINTABLE_MASK,
            non_ascii_context_unsafe_mask: 0,
            edge_context_unsafe_mask: 0,
            fallback_first_mask: bit(b'-'),
            fallback_second_mask: bit(b'>'),
            pair_first_mask: bit(b'-'),
            pair_second_mask: bit(b'>'),
            fallback_next_mask,
            context_rules: None, closed_anchor_unsafe_mask: u128::MAX, closed_neighbor_unsafe_mask: u128::MAX,
            kern_first_mask: 0,
            kern_second_mask: 0,
            glyph_id: [1; ASCII_COUNT],
            notdef_mask: 0,
            base_x_advance: [1; ASCII_COUNT],
            advance_bounds: std::sync::OnceLock::from(None), bounds_seed: std::sync::Mutex::new(None),
            kern_offsets: [0; ASCII_COUNT + 1],
            kern_right: Box::default(),
            kern_delta: Box::default(),
            kern_dense: None,
            punct: std::sync::OnceLock::new(),
            normalized_coords: Box::default(),
            segment_guard: 1,
            segment_pad,
        }
    };

    // Single span at index 0 with `segment_pad = 1` (`0..3`, 3 dirty bytes): also exercises the
    // early length guard (`MIN_SINGLE_SEGMENT_CLEAN_BYTES + 2`), accepting `n = 11` (< old 18).
    let pad1 = arrow_table(1);
    for clean in 0..MIN_SINGLE_SEGMENT_CLEAN_BYTES {
        let bytes = format!("->{}", "a".repeat(1 + clean));
        let mask = scan_plain_ascii(bytes.as_bytes()).expect("plain ascii");
        assert!(
            pad1.plan_segments(bytes.as_bytes(), mask, true, true)
                .is_none()
        );
    }
    let min_single = format!("->{}", "a".repeat(1 + MIN_SINGLE_SEGMENT_CLEAN_BYTES));
    let mask = scan_plain_ascii(min_single.as_bytes()).expect("plain ascii");
    let plan = pad1
        .plan_segments(min_single.as_bytes(), mask, true, true)
        .expect("single plan");
    assert_eq!(plan.dirty_spans(), [(0, 3)].as_slice());
    assert_eq!(plan.dirty_bytes(), 3);

    // Merged 58-byte single span (`1..59`, `segment_pad = 8`) mirroring the 73->74 byte cliff:
    // lengths 66..=74 (8..=16 clean bytes) plan, while 65 (7 clean bytes) returns `None`.
    let pad8 = arrow_table(8);
    let merged = format!(
        "{}->{}->{}->aa->{}",
        "a".repeat(9),
        "a".repeat(16),
        "a".repeat(16),
        "a".repeat(8),
    );
    assert_eq!(merged.len(), 59);
    for (tail, expect_some) in [(6_usize, false), (7, true), (14, true), (15, true)] {
        let bytes = format!("{merged}{}", "a".repeat(tail));
        let mask = scan_plain_ascii(bytes.as_bytes()).expect("plain ascii");
        let plan = pad8.plan_segments(bytes.as_bytes(), mask, true, true);
        if expect_some {
            let plan = plan.expect("merged single-span plan");
            assert_eq!(plan.dirty_spans(), [(1, 59)].as_slice());
            assert_eq!(plan.dirty_bytes(), 58);
        } else {
            assert!(plan.is_none());
        }
    }

    // Two disjoint dirty spans (`segment_pad = 2`, `0..4` and `4 + clean..8 + clean`, 8 dirty
    // bytes) still require `MIN_SEGMENT_CLEAN_BYTES` (16) clean bytes.
    let pad2 = arrow_table(2);
    for clean in [MIN_SINGLE_SEGMENT_CLEAN_BYTES, MIN_SEGMENT_CLEAN_BYTES - 1] {
        let bytes = format!("->{}->", "a".repeat(4 + clean));
        let mask = scan_plain_ascii(bytes.as_bytes()).expect("plain ascii");
        assert!(
            pad2.plan_segments(bytes.as_bytes(), mask, true, true)
                .is_none(),
            "two-span run with {clean} clean bytes must stay unsegmented",
        );
    }
    let multi = format!("->{}->", "a".repeat(4 + MIN_SEGMENT_CLEAN_BYTES));
    let mask = scan_plain_ascii(multi.as_bytes()).expect("plain ascii");
    let plan = pad2
        .plan_segments(multi.as_bytes(), mask, true, true)
        .expect("multi plan");
    assert_eq!(plan.dirty_spans(), [(0, 4), (20, 24)].as_slice());
    assert_eq!(plan.dirty_bytes(), 8);
}

#[test]
fn context_ignore_rules_merge_cap_remap_and_exact_matching() {
    let mut r0 = make_rule(bit(b'-'), &[bit(b'A')], &[], &[]);
    let mut r1 = make_rule(bit(b'+'), &[bit(b'A')], &[], &[]);
    let mut r2 = make_rule(bit(b'='), &[bit(b'A')], &[], &[]);
    (r0.ignore_mask, r1.ignore_mask, r2.ignore_mask) = (1, 2, 1);
    let mut merged = Vec::new();
    assert!(push_or_merge_rule(&mut merged, r0) && push_or_merge_rule(&mut merged, r1));
    assert_eq!(merged.len(), 2, "distinct ignore_mask must not merge");
    assert!(push_or_merge_rule(&mut merged, r2) && merged.len() == 2);
    assert_eq!(merged[0].in0, bit(b'-') | bit(b'='));

    let mut ignores = Vec::new();
    assert!(push_ignore_rule(&mut ignores, make_rule(0, &[], &[], &[])).is_none());
    assert!(push_ignore_rule(&mut ignores, make_rule(bit(b'-'), &[], &[bit(b'a')], &[])).is_none());
    for k in 0..MAX_IGNORE_RULES {
        let ign = make_rule(bit(b'!' + k as u8), &[bit(b'a')], &[], &[bit(b'c')]);
        assert_eq!(push_ignore_rule(&mut ignores, ign), Some(1_u32 << k));
    }
    assert_eq!(
        push_ignore_rule(&mut ignores, make_rule(bit(b'!'), &[bit(b'a')], &[], &[bit(b'c')])),
        Some(1),
    );
    assert!(
        push_ignore_rule(&mut ignores, make_rule(bit(b'Z'), &[bit(b'a')], &[], &[bit(b'c')]))
            .is_none(),
    );

    let mut st = AuditState::new();
    st.eligible = PRINTABLE_MASK;
    audit_rule_masks_with_ignore(bit(b'-'), ok_masks(&[bit(b'A')]), ok_masks(&[]), ok_masks(&[]), false, 1, &mut st)
        .expect("guarded 2-byte rule");
    assert_eq!((st.context_rules.len(), st.fallback_next_mask[slot(b'A')]), (1, 0));
    assert!(has_byte(st.edge_unsafe, b'-'));
    for k in 1..MAX_CONTEXT_RULES {
        audit_rule_masks(bit(b'b'), ok_masks(&[bit(b'a')]), ok_masks(&[]), ok_masks(&[bit(b'!' + k as u8)]), false, &mut st)
            .expect("fill rules");
    }
    assert_eq!(st.context_rules.len(), MAX_CONTEXT_RULES);
    audit_rule_masks_with_ignore(bit(b'+'), ok_masks(&[bit(b'Q')]), ok_masks(&[]), ok_masks(&[]), false, 1, &mut st)
        .expect("overflow fallback");
    assert!(st.context_rules.len() == MAX_CONTEXT_RULES && has_byte(st.fallback_next_mask[slot(b'Q')], b'+'));

    let ign_unused = make_rule(bit(b'-'), &[bit(b'x')], &[], &[bit(b'y')]);
    let ign_dropped = make_rule(bit(b'-'), &[bit(b'A')], &[], &[bit(b'z')]);
    let ign_kept = make_rule(bit(b'-'), &[bit(b'A')], &[], &[bit(b' '), bit(b'b')]);
    let ign_space = make_rule(bit(b' '), &[bit(b'A')], &[], &[bit(b'b')]);
    let mut guarded = make_rule(bit(b'-'), &[bit(b'A')], &[], &[]);
    guarded.ignore_mask = (1 << 1) | (1 << 2);
    let mut space_rule = make_rule(bit(b' '), &[bit(b'A')], &[], &[]);
    space_rule.ignore_mask = 1 << 3;
    let elig = PRINTABLE_MASK & !bit(b'z');
    let set = ContextRuleSet::from_audited(
        vec![guarded, space_rule],
        vec![ign_unused, ign_dropped, ign_kept, ign_space],
        elig,
    )
    .expect("rule set");
    assert_eq!(set.ignore_count(), 2);
    assert_eq!(set.heap_bytes(), std::mem::size_of::<ContextRuleSet>() + 4 * std::mem::size_of::<ContextRule>());
    let (act, _) = set.active_for(PRINTABLE_MASK | bit(b'\t'));
    assert!(!set.matches_any_at(b"A- b", 1, act) && !set.matches_any_at(b"A b", 1, act));
    for s in [b"A-z".as_slice(), b"A-\tb", b"A-\x10b", b"A-\x80b", b"A- ", b"A\tb"] {
        assert!(set.matches_any_at(s, 1, act), "must not suppress {s:?}");
    }

    let unguarded = make_rule(bit(b'-'), &[bit(b'A')], &[bit(b' '), bit(b'b')], &[]);
    let set2 = ContextRuleSet::from_audited(vec![guarded, unguarded], vec![ign_unused, ign_dropped, ign_kept], elig)
        .expect("set2");
    let (act2, _) = set2.active_for(PRINTABLE_MASK);
    assert!(set2.matches_any_at(b"A- b", 1, act2) && set2.max_match_input_len_at(b"A- b", 1, act2) == 3);
}
