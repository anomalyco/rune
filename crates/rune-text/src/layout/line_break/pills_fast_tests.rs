#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use rune_core::rest_hooks::{hash_usable_cap, run_thread_rest_hooks, run_thread_trim_hooks};

use crate::engine::{Alignment, BrokenParagraph, EngineScratch, PositionedItem, ShapedParagraph};
use crate::layout::justify;
use crate::layout::rich::TextInput;
use crate::layout::span::BareIcon;
use crate::{
    CodeBlockLayout, Flow, HangingIndent, Icon, InlineBox, InlineBoxRun, PILL_BOX, PillChip,
    SPAN_BOX, SpanBox, SpanBoxRun, TextDir, TextStyle, TextSystem,
};

use super::super::{
    ActiveCap, BreakSpec, CapsMap, LineBreakFixupScratch, LineCap, break_new, count_fixup_boxes,
    take_line_break_passes,
};
use super::{
    ACTIVE_TRIM_CAP, FIXUP_REST_EPOCH, FIXUP_SCRATCH, MAX_RETAINED_CAP,
    PILL_TRAIL_INDEX_THRESHOLD, PillBox, collect_misplaced_pills, park_fixup_scratch,
    release_fixup_scratch, with_fixup_scratch,
};

const IS_HASH: [bool; 14] = [
    true, true, true, true, true, true, false, true, false, false, false, false, false, true,
];
const FILE_ICON: Icon = Icon { name: "file", view: 16.0, body: "" };

fn assert_static<T: 'static>() {}
fn body() -> TextStyle { TextStyle::new(14.0, 400.0).lh(20.0) }

fn plain_pill(start: usize, end: usize) -> PillChip {
    PillChip {
        start: start as u32, end: end as u32, icon: None, icon_anim_rate: None,
        icon_playback: None, image: None, bg: None, fg: None, ring: None,
        radius: None, pad_x: None, margin_x: None, bare: None,
    }
}

fn bare_pill(start: usize, end: usize) -> PillChip {
    PillChip {
        icon: Some(&FILE_ICON),
        bare: Some(Box::new(BareIcon {
            size: 16.0, gap: 4.0, radius: 0.0, image: None, replace: None, label: None, help: None,
        })),
        ..plain_pill(start, end)
    }
}

fn marker_range(content: &str, needle: &str) -> (usize, usize) {
    let start = content.find(needle).expect("marker present");
    (start, start + needle.len())
}

fn split_pills(text: &str) -> Vec<PillChip> {
    text.split(' ')
        .scan(0_usize, |pos, tok| {
            let start = *pos;
            let end = start + tok.len();
            *pos = end + 1;
            Some(plain_pill(start, end))
        })
        .collect()
}

fn shape_case(
    ts: &mut TextSystem, content: &str, pills: &[PillChip], span_boxes: &[SpanBoxRun],
    inline_boxes: &[InlineBoxRun], dir: TextDir, total_fit: bool,
) -> Arc<ShapedParagraph> {
    let mut input = TextInput::plain(content, &[], body());
    input.pills = pills;
    input.span_boxes = span_boxes;
    input.inline_boxes = inline_boxes;
    input.dir = dir;
    input.total_fit = total_fit;
    let align = if total_fit { Alignment::Justify } else { Alignment::Start };
    Arc::clone(&ts.layout_for_spec(&input, 1.0, Some(320.0), align).shaped)
}

fn scratch_stats(s: &LineBreakFixupScratch) -> [(usize, usize); 14] {
    let p = &s.pill_scratch;
    [
        (s.caps.base.len(), s.caps.base.capacity()),
        (s.caps.active.len(), s.caps.active.capacity()),
        (s.caps.by_anchor.len(), s.caps.by_anchor.capacity()),
        (s.caps.tried.len(), s.caps.tried.capacity()),
        (s.caps.set.len(), s.caps.set.capacity()),
        (s.box_meta.len(), s.box_meta.capacity()),
        (s.lines_meta.len(), s.lines_meta.capacity()),
        (s.live_keys.len(), s.live_keys.capacity()),
        (p.before.len(), p.before.capacity()),
        (p.next_clusters.len(), p.next_clusters.capacity()),
        (p.atoms.len(), p.atoms.capacity()),
        (p.stale_lines.len(), p.stale_lines.capacity()),
        (p.boxes.len(), p.boxes.capacity()),
        (p.trails.len(), p.trails.capacity()),
    ]
}

fn pooled_stats() -> Option<[(usize, usize); 14]> {
    FIXUP_SCRATCH.try_with(|c| c.try_borrow().ok()?.as_ref().map(scratch_stats)).ok().flatten()
}

fn rest_epoch() -> u64 { FIXUP_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }

fn reserve_all(s: &mut LineBreakFixupScratch, vec_n: usize, hash_n: usize) {
    s.caps.base.reserve(hash_n); s.caps.active.reserve(hash_n); s.caps.by_anchor.reserve(hash_n);
    s.caps.tried.reserve(hash_n); s.caps.set.reserve(hash_n); s.box_meta.reserve(hash_n);
    s.lines_meta.reserve(vec_n); s.live_keys.reserve(hash_n);
    s.pill_scratch.before.reserve(vec_n); s.pill_scratch.next_clusters.reserve(vec_n);
    s.pill_scratch.atoms.reserve(vec_n); s.pill_scratch.stale_lines.reserve(vec_n);
    s.pill_scratch.boxes.reserve(vec_n); s.pill_scratch.trails.reserve(hash_n);
}

fn populate_all(s: &mut LineBreakFixupScratch, tag: usize) {
    let key = (tag, 1_usize);
    let anchor = (tag, Some(tag as u64));
    let cap = LineCap::Width(42.0_f32 + tag as f32);
    let id = PILL_BOX | (tag as u64) << 1;
    s.caps.base.insert(key, cap);
    s.caps.active.insert(key, ActiveCap { cap, anchor: Some(anchor) });
    s.caps.by_anchor.insert((tag, anchor), cap);
    s.caps.tried.insert(((tag, anchor), 0_u8, 42_u32));
    s.caps.set.insert(key, 30.0_f32);
    s.box_meta.insert(tag as u64, (tag, 0_usize));
    s.lines_meta.push((key, 120.0_f32));
    s.live_keys.insert(key);
    s.pill_scratch.before.push((0, 1, 8.0_f32, false));
    s.pill_scratch.next_clusters.push((1, 2, 8.0_f32, false, false));
    s.pill_scratch.atoms.push((0, 0, 8.0_f32, false, false));
    s.pill_scratch.stale_lines.push(true);
    s.pill_scratch.boxes.push(PillBox { id, x: 2.0_f32, width: 6.0_f32 });
    s.pill_scratch.trails.insert(id | 1, 0_usize);
}

fn caps_eq_bits(a: &CapsMap, b: &CapsMap) -> bool {
    a.base.len() == b.base.len()
        && a.base.iter().all(|(k, v)| b.base.get(k).is_some_and(|o| CapsMap::cap_bits(*o) == CapsMap::cap_bits(*v)))
        && a.active.len() == b.active.len()
        && a.active.iter().all(|(k, v)| b.active.get(k).is_some_and(|o| o.anchor == v.anchor && CapsMap::cap_bits(o.cap) == CapsMap::cap_bits(v.cap)))
        && a.by_anchor.len() == b.by_anchor.len()
        && a.by_anchor.iter().all(|(k, v)| b.by_anchor.get(k).is_some_and(|o| CapsMap::cap_bits(*o) == CapsMap::cap_bits(*v)))
        && a.set.len() == b.set.len()
        && a.set.iter().all(|(k, v)| b.set.get(k).is_some_and(|o| o.to_bits() == v.to_bits()))
        && a.tried == b.tried
}

fn assert_layout_bits_eq(a: &BrokenParagraph, b: &BrokenParagraph, ctx: &str) {
    assert_eq!(a.lines.len(), b.lines.len(), "{ctx}: line count");
    let boxes_of = |bp: &BrokenParagraph| -> Vec<Vec<(u64, u32, u32, u32, u32)>> {
        bp.lines().map(|l| l.items().filter_map(|it| match it {
            PositionedItem::InlineBox(ib) => Some((ib.id, ib.x.to_bits(), ib.y.to_bits(), ib.width.to_bits(), ib.height.to_bits())),
            PositionedItem::GlyphRun(_) => None,
        }).collect()).collect()
    };
    for (i, (la, lb)) in a.lines().zip(b.lines()).enumerate() {
        assert_eq!(la.text_range(), lb.text_range(), "{ctx}: line {i} text_range");
    }
    for (i, (la, lb)) in a.lines.iter().zip(&b.lines).enumerate() {
        assert_eq!(
            (la.item_start, la.item_len, la.flags, la.top.to_bits(), la.baseline.to_bits(), la.bottom.to_bits(), la.advance.to_bits(), la.byte_start, la.byte_end),
            (lb.item_start, lb.item_len, lb.flags, lb.top.to_bits(), lb.baseline.to_bits(), lb.bottom.to_bits(), lb.advance.to_bits(), lb.byte_start, lb.byte_end),
            "{ctx}: line {i}",
        );
    }
    assert_eq!(boxes_of(a), boxes_of(b), "{ctx}: inline boxes");
    assert_eq!(
        (a.width.to_bits(), a.full_width.to_bits(), a.height.to_bits(), a.height_f64.to_bits(), a.alignment),
        (b.width.to_bits(), b.full_width.to_bits(), b.height.to_bits(), b.height_f64.to_bits(), b.alignment),
        "{ctx}: summary",
    );
}

#[test]
fn types_are_static_and_count_fixup_boxes_matches_two_pass_scan() {
    assert_static::<LineBreakFixupScratch>();
    assert_static::<PillBox>();
    let mut ts = TextSystem::default();
    let plain_boxes = [InlineBoxRun { at: 0, slot: InlineBox::new(16.0, 12.0), child: 0 }];
    let many_text = "@a @b @c @d @e @f @g @h @i @j";
    let many_pills = split_pills(many_text);
    assert!(many_pills.len() * 2 > PILL_TRAIL_INDEX_THRESHOLD);

    let mix_text = "alpha @alice beta [tag] gamma";
    let (pa, pb) = marker_range(mix_text, "@alice");
    let (sa, sb) = marker_range(mix_text, "[tag]");
    let mix_pills = [plain_pill(pa, pb)];
    let mix_spans = [SpanBoxRun { start: sa as u32, end: sb as u32, style: SpanBox::new().pad_x(8.0, 8.0) }];
    for (label, shaped) in [
        ("empty", shape_case(&mut ts, "", &[], &[], &[], TextDir::Auto, false)),
        ("plain-inline", shape_case(&mut ts, "hello world", &[], &[], &plain_boxes, TextDir::Auto, false)),
        ("span-only", shape_case(&mut ts, mix_text, &[], &mix_spans, &[], TextDir::Auto, false)),
        ("pill-only", shape_case(&mut ts, mix_text, &mix_pills, &[], &[], TextDir::Auto, false)),
        ("many-pills", shape_case(&mut ts, many_text, &many_pills, &[], &[], TextDir::Auto, false)),
        ("mixed", shape_case(&mut ts, mix_text, &mix_pills, &mix_spans, &plain_boxes, TextDir::Auto, false)),
    ] {
        let want_p = shaped.inline_boxes.iter().filter(|b| b.inline_box.id & PILL_BOX != 0).count();
        let want_s = shaped.inline_boxes.iter().filter(|b| b.inline_box.id & SPAN_BOX != 0).count();
        assert_eq!(count_fixup_boxes(&shaped), (want_p, want_s), "{label}");
    }
}

#[test]
fn pooled_and_gated_fixup_matches_cold_and_ungated_across_modes() {
    release_fixup_scratch();
    let mut ts = TextSystem::default();
    let mut es = EngineScratch::default();

    let span_text = "intro alpha_tag middle beta_tag trailing words for wrapping neatly";
    let (s0a, s0b) = marker_range(span_text, "alpha_tag");
    let (s1a, s1b) = marker_range(span_text, "beta_tag");
    let span_only = [
        SpanBoxRun { start: s0a as u32, end: s0b as u32, style: SpanBox::new().pad_x(10.0, 10.0) },
        SpanBoxRun { start: s1a as u32, end: s1b as u32, style: SpanBox::new().pad_x(14.0, 14.0) },
    ];
    let pill_text = "see @alice_smith_team and @file_item plus @packagesdesktopcrates ";
    let (p0a, p0b) = marker_range(pill_text, "@alice_smith_team");
    let (p1a, p1b) = marker_range(pill_text, "@file_item");
    let (p2a, p2b) = marker_range(pill_text, "@packagesdesktopcrates");
    let mut boxed_icon = plain_pill(p2a, p2b);
    boxed_icon.icon = Some(&FILE_ICON);
    boxed_icon.pad_x = Some(8.0);
    let pill_only = [plain_pill(p0a, p0b), bare_pill(p1a, p1b), boxed_icon];

    let rtl_text = "שלום @alice בעולם and [קוד] tail";
    let (rpa, rpb) = marker_range(rtl_text, "@alice");
    let (rsa, rsb) = marker_range(rtl_text, "[קוד]");
    let rtl_pills = [plain_pill(rpa, rpb)];
    let rtl_spans = [SpanBoxRun { start: rsa as u32, end: rsb as u32, style: SpanBox::new().pad_x(6.0, 6.0) }];
    let many_text = "@p0 @p1 @p2 @p3 @p4 @p5 @p6 @p7 @p8 @p9 @p10";
    let many_pills = split_pills(many_text);

    let cases: [(&str, &str, &[PillChip], &[SpanBoxRun], TextDir); 5] = [
        ("span-only", span_text, &[], &span_only, TextDir::Fixed(Flow::Ltr)),
        ("pill-only", pill_text, &pill_only, &[], TextDir::Fixed(Flow::Ltr)),
        ("many-pills", many_text, &many_pills, &[], TextDir::Fixed(Flow::Ltr)),
        ("mixed-ltr", rtl_text, &rtl_pills, &rtl_spans, TextDir::Fixed(Flow::Ltr)),
        ("mixed-rtl", rtl_text, &rtl_pills, &rtl_spans, TextDir::Fixed(Flow::Rtl)),
    ];
    let widths = [None, Some(14.0_f32), Some(24.0_f32), Some(56.0_f32), Some(120.0_f32), Some(240.0_f32), Some(600.0_f32)];
    let fit_base = -justify::BASE_EM * 14.0_f32;

    for (label, text, pills, spans, dir) in cases {
        let shaped = shape_case(&mut ts, text, pills, spans, &[], dir, false);
        let fit_shaped = shape_case(&mut ts, text, pills, spans, &[], dir, true);
        let (pill_boxes, span_boxes) = count_fixup_boxes(&shaped);
        for wrap in [false, true] {
            for max_w in widths {
                for (pretty, fit) in [(false, None), (true, None), (false, Some(fit_base))] {
                    let cur = if fit.is_some() { Arc::clone(&fit_shaped) } else { Arc::clone(&shaped) };
                    let align = if fit.is_some() { Alignment::Justify } else { Alignment::Start };
                    let tag = format!("{label} w={max_w:?} wrap={wrap} p={pretty} f={}", fit.is_some());
                    let run_once = |es: &mut EngineScratch, out: &mut BrokenParagraph| {
                        let _reset = take_line_break_passes();
                        break_new(
                            es, out, Arc::clone(&cur), text, &[], CodeBlockLayout::DEFAULT, 0.0,
                            HangingIndent::None, &[], true, 14.0, 1.0, max_w, wrap, pretty, &[], fit, align,
                        );
                        take_line_break_passes()
                    };
                    release_fixup_scratch();
                    let (mut cold, mut warm, mut reent) = (BrokenParagraph::default(), BrokenParagraph::default(), BrokenParagraph::default());
                    let cold_passes = run_once(&mut es, &mut cold);
                    if max_w.is_none() {
                        assert_eq!(cold_passes, 1, "{tag}: unbounded pass count");
                        assert!(pooled_stats().is_none(), "{tag}: unbounded must not warm pool");
                    }
                    with_fixup_scratch(|s| populate_all(s, 7));
                    assert_eq!(run_once(&mut es, &mut warm), cold_passes, "{tag}: warm passes");
                    assert_layout_bits_eq(&cold, &warm, &format!("{tag}: warm"));
                    let reent_passes = with_fixup_scratch(|outer| {
                        populate_all(outer, 3);
                        let p = run_once(&mut es, &mut reent);
                        assert!(scratch_stats(outer).iter().all(|&(len, _)| len == 1), "{tag}: outer intact");
                        p
                    });
                    assert_eq!(reent_passes, cold_passes, "{tag}: re-entrant passes");
                    assert_layout_bits_eq(&cold, &reent, &format!("{tag}: re-entrant"));
                }
                if let Some(width) = max_w {
                    let spec = BreakSpec::resolve(
                        &shaped, text, &[], CodeBlockLayout::DEFAULT, 0.0, HangingIndent::None, &[],
                        14.0, 1.0, Some(width), wrap, Alignment::Start, justify::alignment(false),
                    );
                    let (mut gated, mut ungated) = (LineBreakFixupScratch::default(), LineBreakFixupScratch::default());
                    for (ord, b) in shaped.inline_boxes.iter().enumerate() {
                        gated.box_meta.entry(b.inline_box.id).or_insert((b.inline_box.index, ord));
                        ungated.box_meta.entry(b.inline_box.id).or_insert((b.inline_box.index, ord));
                    }
                    let (mut bp_g, mut bp_u) = (BrokenParagraph::default(), BrokenParagraph::default());
                    for step in 0..=4 * (pill_boxes / 2 + span_boxes) {
                        spec.break_capped(&mut es, &mut bp_g, Arc::clone(&shaped), &gated.caps, Some(&mut gated.lines_meta), 0.0, &[]);
                        spec.break_capped(&mut es, &mut bp_u, Arc::clone(&shaped), &ungated.caps, Some(&mut ungated.lines_meta), 0.0, &[]);
                        let cg = collect_misplaced_pills(&bp_g, wrap, pill_boxes > 0, span_boxes > 0, &mut gated);
                        let cu = collect_misplaced_pills(&bp_u, wrap, true, true, &mut ungated);
                        assert_eq!(cg, cu, "{label} w={width} wrap={wrap} step={step}: changed");
                        assert!(caps_eq_bits(&gated.caps, &ungated.caps), "{label} w={width} wrap={wrap} step={step}: caps");
                        if pill_boxes == 0 {
                            assert_eq!(gated.pill_scratch.boxes.capacity(), 0);
                            assert_eq!(gated.pill_scratch.trails.capacity(), 0);
                            assert_eq!(gated.pill_scratch.atoms.capacity(), 0);
                        }
                        if !cg { break; }
                    }
                }
            }
        }
    }

    let shaped = shape_case(&mut ts, pill_text, &pill_only, &[], &[], TextDir::Fixed(Flow::Ltr), false);
    let spec = BreakSpec::resolve(
        &shaped, pill_text, &[], CodeBlockLayout::DEFAULT, 0.0, HangingIndent::None, &[],
        14.0, 1.0, Some(160.0), false, Alignment::Start, justify::alignment(false),
    );
    let seed = [((0_usize, 0_usize), 84.0_f32)];
    release_fixup_scratch();
    let (mut cold, mut warm) = (BrokenParagraph::default(), BrokenParagraph::default());
    spec.break_with_blocks(&mut es, &mut cold, Arc::clone(&shaped), CapsMap::from_pretty(&seed), 0.0, &[]);
    with_fixup_scratch(|s| populate_all(s, 11));
    spec.break_with_blocks(&mut es, &mut warm, shaped, CapsMap::from_pretty(&seed), 0.0, &[]);
    assert_layout_bits_eq(&cold, &warm, "seeded break_with_blocks");

    release_fixup_scratch();
    let plain = shape_case(&mut ts, "plain text without boxes", &[], &[], &[], TextDir::Auto, false);
    let _reset = take_line_break_passes();
    let mut out = BrokenParagraph::default();
    break_new(
        &mut es, &mut out, plain, "plain text without boxes", &[], CodeBlockLayout::DEFAULT,
        12.0, HangingIndent::None, &[], true, 14.0, 1.0, Some(80.0), false, false, &[], None, Alignment::Start,
    );
    assert_eq!(take_line_break_passes(), 1);
    assert!(pooled_stats().is_none());
}

fn assert_tls_trim_rest_and_epoch_lifecycle() {
    run_thread_rest_hooks();
    assert!(pooled_stats().is_none());
    with_fixup_scratch(|s| assert!(scratch_stats(s).iter().all(|&p| p == (0, 0))));
    assert!(pooled_stats().is_none());

    let (max_hash, trim_hash) = (hash_usable_cap(MAX_RETAINED_CAP), hash_usable_cap(ACTIVE_TRIM_CAP));
    assert!(trim_hash < max_hash);

    with_fixup_scratch(|s| { reserve_all(s, MAX_RETAINED_CAP + 64, max_hash + 64); populate_all(s, 1); });
    for (i, &(len, cap)) in pooled_stats().expect("capped scratch").iter().enumerate() {
        let bound = if IS_HASH[i] { max_hash } else { MAX_RETAINED_CAP };
        assert_eq!(len, 0, "slot {i} cleared");
        assert!(cap <= bound, "slot {i} cap={cap} > {bound}");
    }

    run_thread_rest_hooks();
    with_fixup_scratch(|s| { reserve_all(s, ACTIVE_TRIM_CAP + 32, trim_hash + 16); populate_all(s, 2); });
    for (i, &(len, cap)) in pooled_stats().expect("warm scratch").iter().enumerate() {
        let (lo, hi) = if IS_HASH[i] { (trim_hash, max_hash) } else { (ACTIVE_TRIM_CAP, MAX_RETAINED_CAP) };
        assert_eq!(len, 0);
        assert!(cap > lo && cap <= hi, "warm slot {i} cap={cap} not in ({lo}, {hi}]");
    }

    let before_trim = rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(rest_epoch(), before_trim.wrapping_add(1));
    let trimmed = pooled_stats().expect("trimmed scratch stays parked");
    for (i, &(len, cap)) in trimmed.iter().enumerate() {
        let bound = if IS_HASH[i] { trim_hash } else { ACTIVE_TRIM_CAP };
        assert_eq!(len, 0);
        assert!(cap > 0 && cap <= bound, "trimmed slot {i} cap={cap} > {bound}");
    }
    run_thread_trim_hooks();
    assert_eq!(pooled_stats(), Some(trimmed), "trim hook must stay idempotent");

    let before_rest = rest_epoch();
    run_thread_rest_hooks();
    assert_eq!(rest_epoch(), before_rest.wrapping_add(1));
    assert!(pooled_stats().is_none());

    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_fixup_scratch(|s| { reserve_all(s, 16, 16); populate_all(s, 4); hook(); });
        assert!(pooled_stats().is_none(), "in-flight hook drops stale scratch");
    }

    let mut stale = LineBreakFixupScratch::default();
    reserve_all(&mut stale, 8, 8);
    park_fixup_scratch(stale, rest_epoch().wrapping_sub(1));
    assert!(pooled_stats().is_none());

    let mut dirty = LineBreakFixupScratch::default();
    populate_all(&mut dirty, 9);
    park_fixup_scratch(dirty, rest_epoch());
    with_fixup_scratch(|s| assert!(scratch_stats(s).iter().all(|&(len, _)| len == 0)));
    FIXUP_SCRATCH.try_with(|c| { let _held = c.borrow_mut(); with_fixup_scratch(|s| populate_all(s, 5)); }).expect("TLS ok");

    #[cfg(not(target_arch = "wasm32"))]
    {
        run_thread_rest_hooks();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_fixup_scratch(|s| { populate_all(s, 6); panic!("fixup scratch unwind"); });
        })).is_err();
        assert!(panicked);
        assert!(pooled_stats().expect("cleared after unwind").iter().all(|&(len, _)| len == 0));
    }
    run_thread_rest_hooks();
    assert!(pooled_stats().is_none());
}

#[test]
fn tls_trim_rest_and_epoch_lifecycle() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_tls_trim_rest_and_epoch_lifecycle).join().expect("thread joined");
    #[cfg(target_arch = "wasm32")]
    assert_tls_trim_rest_and_epoch_lifecycle();
}