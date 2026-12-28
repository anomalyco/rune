use rune::runtime::ElementInfo;
use rune::{Align, Color, Cx, Env, GrowthSpec, Runtime, TextStyle, col};

use super::optimal::classify::{
    CellKind, ColKind, classify_cell, classify_column, collect_no_wrap_ranges,
    is_long_filename_code, is_short_ident_code, is_short_metric_code,
};
use super::optimal::latch::{Effect, Event, Regime, State, step};
use super::optimal::profile::{quantile, sample_unbiased_indices};
use super::optimal::{compute_pads, end_first_nudge};
use super::super::*;

fn parse_cell(md: &str) -> Inline {
    let src = format!("| H |\n|---|\n| {md} |\n");
    let doc = parser::parse(&src);
    for b in doc {
        if let Block::Table(t) = b {
            return t.rows.into_iter().next().and_then(|r| r.into_iter().next()).unwrap_or_default();
        }
    }
    panic!("failed to parse cell from {md:?}");
}

fn plain(s: &str) -> Inline {
    Inline { text: s.to_owned(), spans: Vec::new(), links: Vec::new() }
}

struct DocState {
    src: String,
    style: MarkdownStyle,
    width: f32,
    scroll_wide: bool,
    streaming: bool,
    streaming_motion: bool,
}

fn doc_view(d: &DocState, _: &mut Cx<DocState>) -> El {
    col().w_full().h_full().child(
        col().key("stack").w_full().growth(GrowthSpec::default()).child(
            col().key("reply").w(d.width).streaming(d.streaming && d.streaming_motion).child(
                Markdown::new(d.src.as_str())
                    .streaming(d.streaming)
                    .streaming_motion(d.streaming_motion)
                    .scroll_wide(d.scroll_wide)
                    .selectable(true)
                    .render(&d.style)
                    .key("md"),
            ),
        ),
    )
}

fn run_doc(src: &str, style: MarkdownStyle, width: f32, scroll_wide: bool) -> Runtime<DocState> {
    let mut rt = Runtime::new(
        DocState {
            src: src.to_owned(),
            style,
            width,
            scroll_wide,
            streaming: false,
            streaming_motion: false,
        },
        doc_view,
        (width.max(480.0), 1000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn table_el<S>(rt: &Runtime<S>) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.role == "table")
        .expect("missing role=table element")
}

fn by_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

#[test]
fn defaults_remain_backwards_compatible() {
    let s = MarkdownStyle::neutral(true);
    assert_eq!(TableShrink::default(), TableShrink::Proportional);
    assert_eq!(TableBleed::default(), TableBleed::Symmetric);
    assert_eq!(s.table_shrink, TableShrink::Proportional);
    assert_eq!(s.table_bleed, TableBleed::Symmetric);
}

#[test]
fn classify_cell_and_column_semantics() {
    assert_eq!(classify_cell(&plain("")), CellKind::Empty);
    assert_eq!(classify_cell(&plain("—")), CellKind::Empty);
    assert_eq!(classify_cell(&plain("...")), CellKind::Empty);

    // Atomic numbers, including short ratios (< 12 chars).
    assert_eq!(classify_cell(&plain("9.0 / 10")), CellKind::Num);
    assert_eq!(classify_cell(&plain("1,495.0")), CellKind::Num);
    assert_eq!(classify_cell(&plain("224 MB")), CellKind::Num);
    assert_eq!(classify_cell(&plain("$1,200–1,500")), CellKind::Num);
    assert_eq!(classify_cell(&plain("+37.6%")), CellKind::Num);
    assert_eq!(classify_cell(&plain("38.94 s")), CellKind::Num);
    assert_eq!(classify_cell(&plain("1.2 GHz–2.4 GHz")), CellKind::Num);
    assert_eq!(classify_cell(&plain("$120 + two extra checked items")), CellKind::Label);

    // Compound multi-value metrics wrap before forcing scroll.
    assert_eq!(classify_cell(&plain("162/187 (86.6%)")), CellKind::NumList);
    assert_eq!(classify_cell(&plain("644.3 / 1,597.3 / 3,095.6")), CellKind::NumList);
    assert_eq!(classify_cell(&plain("0.87 ms (0.62 ms GPU)")), CellKind::NumList);

    // Identifiers vs comma-lists.
    assert_eq!(classify_cell(&plain("M8")), CellKind::Id);
    assert_eq!(classify_cell(&plain("M13")), CellKind::Id);
    assert_eq!(classify_cell(&plain("W8")), CellKind::Id);
    assert_eq!(classify_cell(&plain("#1234")), CellKind::Id);
    assert_eq!(classify_cell(&plain("PR #1234")), CellKind::Id);
    assert_eq!(classify_cell(&plain("v2.6.7")), CellKind::Id);
    assert_eq!(classify_cell(&plain("9ff6118b33")), CellKind::Id);
    assert_eq!(classify_cell(&plain("A-123")), CellKind::Id);
    assert_eq!(classify_cell(&plain("ses_abc123")), CellKind::Id);
    assert_eq!(classify_cell(&plain("#1811, #1779, #2173")), CellKind::Label);

    // Status badges (including short all-caps inline code).
    assert_eq!(classify_cell(&plain("pass")), CellKind::Status);
    assert_eq!(classify_cell(&plain("✅")), CellKind::Status);
    assert_eq!(classify_cell(&plain("✅ ready")), CellKind::Status);
    assert_eq!(classify_cell(&parse_cell("`RESCOPE`")), CellKind::Status);

    // Single inline code vs backtick-heavy prose.
    assert_eq!(classify_cell(&parse_cell("`crates/rune-kit-core/src/lib.rs`")), CellKind::Code);
    assert_eq!(
        classify_cell(&parse_cell("Uses `foo`, `bar`, and `baz` to coordinate layout updates")),
        CellKind::Prose
    );
    assert_eq!(
        classify_cell(&parse_cell("`alpha_one`, `beta_two`, `gamma_three`, `delta_four`")),
        CellKind::Prose
    );

    // CJK width & word counting (not treated as one giant word).
    assert_eq!(classify_cell(&plain("日本語")), CellKind::Label);
    assert_eq!(
        classify_cell(&plain("这是一个用于验证中文表格列宽自动分类的较长描述句子")),
        CellKind::Prose
    );

    // Short metric / ident / long filename helpers.
    assert!(is_short_metric_code("432.68 MB"));
    assert!(is_short_metric_code("1.5–4.5 s"));
    assert!(!is_short_metric_code("some long label"));
    assert!(is_short_ident_code("kit-and-web-apps"));
    assert!(is_short_ident_code("rune-objc"));
    assert!(!is_short_ident_code("a/b"));
    assert!(!is_short_ident_code("foo::bar"));
    assert!(is_long_filename_code("01_sample_audio_track-master-60fps.mp4"));
    assert!(!is_long_filename_code("ses_012345_sample_audio_track_file.mp4"));
    assert!(!is_long_filename_code("msg_012345_sample_audio_track_file.mp4"));
    assert!(is_long_filename_code("日本語_very_long_filename_sample_2026.mp4"));

    // Column fold excludes N/A from numeric denominator.
    let cls = classify_column(&[CellKind::Num, CellKind::Num, CellKind::Status, CellKind::Empty], 1);
    assert_eq!(cls.kind, ColKind::Num);
    assert!((cls.num_frac - 1.0).abs() < 1e-4);
    // All-placeholder status column stays Status (not Num).
    let all_na = classify_column(&[CellKind::Status, CellKind::Status], 2);
    assert_eq!(all_na.kind, ColKind::Status);
    assert_eq!(all_na.num_frac, 0.0);
}

#[test]
fn rule_a_keeps_narrow_headers_one_line_and_wraps_absurd_header() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1200.0)
        .prose_width(696.0)
        .prose_center(true);

    // Narrow table fits easily inside 696 pt: every header stays on 1 line, flush-start at x=252.
    let narrow = "| Copies at once | Projects patched |\n|---:|---:|\n| 4 | 12 |\n| 8 | 24 |\n";
    let rt = run_doc(narrow, style.clone(), 1200.0, true);
    let card = table_el(&rt).rect;
    assert!((card[0] - 252.0).abs() < 0.6, "narrow table must hug prose start x=252: {card:?}");
    assert!(card[2] < 400.0, "narrow table must hug content: {card:?}");
    let th = by_suffix(&rt, "/th").rect;
    assert!(th[3] < 42.0, "narrow header must stay single-line: {th:?}");

    // Absurdly long header (> 220 pt and > 2.5x tiny body) wraps instead of creating a huge void.
    let absurd = "| Key | Average elapsed wall clock duration measured across repeated warm benchmark iterations |\n|---|---:|\n| a | 3 |\n| b | 5 |\n";
    let rt_a = run_doc(absurd, style, 1200.0, true);
    let th_a = by_suffix(&rt_a, "/th").rect;
    assert!(th_a[3] > th[3] + 10.0, "absurd header should wrap: narrow={th:?} absurd={th_a:?}");
    let card_a = table_el(&rt_a).rect;
    assert!((card_a[0] - 252.0).abs() < 0.6, "absurd-header table stays anchored at prose start: {card_a:?}");
}

#[test]
fn end_first_three_regime_nudge_and_layout_ltr_and_rtl() {
    // text = 1200, pw = 696 -> prose spans 252..948, G = 252, end_cap = 252, end_wall = 948.
    let left = |card: f32| 600.0 - card * 0.5 + end_first_nudge(1200.0, 696.0, card, 0.0, None);
    assert!((left(300.0) - 252.0).abs() < 1e-3, "InColumn hugs prose_left");
    assert!((left(696.0) - 252.0).abs() < 1e-3, "exact pw hugs prose_left");
    assert!((left(850.0) - 252.0).abs() < 1e-3, "BleedEnd stays locked at prose_left");
    assert!((left(948.0) - 252.0).abs() < 1e-3, "at end_wall stays locked at prose_left");
    assert!((end_first_nudge(1200.0, 696.0, 1000.0, 0.0, None)).abs() < 1e-3, "past end_wall centres");
    let edge_nudge = end_first_nudge(1200.0, 696.0, 948.4, 0.0, None);
    assert!(948.4 + 2.0 * edge_nudge.abs() <= 1200.0 + 1e-3, "nudge must keep card inside text");

    // Hang applies only when card < pw.
    let hung_narrow = 600.0 - 150.0 + end_first_nudge(1200.0, 696.0, 300.0, 14.0, None);
    let hung_bleed = 600.0 - 400.0 + end_first_nudge(1200.0, 696.0, 800.0, 14.0, None);
    assert!((hung_narrow - 238.0).abs() < 1e-3);
    assert!((hung_bleed - 252.0).abs() < 1e-3);

    // Real Rune layout check for `centre_nudged` when `card > pw` and `card == end_wall` (no shrink/clip!).
    for card_w in [320.0f32, 696.0, 840.0, 948.0] {
        let nudge = end_first_nudge(1200.0, 696.0, card_w, 0.0, None);
        let mut rt = Runtime::new(
            (card_w, nudge),
            |&(cw, n), _| {
                col().w(1200.0).child(super::controls::centre_nudged(col().key("box").w_full().max_w(cw).h(20.0), n, true))
            },
            (1200.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let r = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("box")).unwrap().rect;
        assert!((r[2] - card_w).abs() < 0.5, "card_w={card_w} must not shrink: {r:?}");
        assert!((r[0] - 252.0).abs() < 0.5, "card_w={card_w} must start at x=252: {r:?}");
    }

    // Real LTR vs RTL rendered tables in BleedEnd regime.
    let style = MarkdownStyle::neutral(true)
        .table_full_width(false)
        .table_shrink(TableShrink::Proportional)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1200.0)
        .prose_width(696.0)
        .prose_center(true);
    let ltr_med = "| Alpha Column | Beta Column | Gamma Column | Delta Column | Epsilon Column | Zeta Column |\n|---|---|---|---|---|---|\n| value_one_1234 | value_two_1234 | value_three_12 | value_four_123 | value_five_123 | value_six_1234 |\n";
    let rt_ltr = run_doc(ltr_med, style.clone(), 1200.0, true);
    let rl = table_el(&rt_ltr).rect;
    assert!(rl[2] > 696.0 && rl[2] <= 948.5, "expected BleedEnd width in (696, 948]: {rl:?}");
    assert!((rl[0] - 252.0).abs() < 0.6, "LTR BleedEnd must lock left edge at 252: {rl:?}");

    let rtl_narrow = "| الاسم | القيمة |\n|---|---|\n| اختبار | 42 |\n";
    let rt_rtl = run_doc(rtl_narrow, style.clone(), 1200.0, true);
    let rr = table_el(&rt_rtl).rect;
    assert!((rr[0] + rr[2] - 948.0).abs() < 0.6, "RTL narrow table must lock right edge at 948: {rr:?}");

    // Neutral all-digit table inside an RTL document inherits RTL start-edge anchoring.
    let rtl_neutral = "مقدمة عربية.\n\n| 1 | 2 |\n|---|---|\n| 3 | 4 |\n";
    let rt_rn = run_doc(rtl_neutral, style, 1200.0, true);
    let rrn = table_el(&rt_rn).rect;
    assert!((rrn[0] + rrn[2] - 948.0).abs() < 0.6, "neutral table in RTL doc must lock right edge at 948: {rrn:?}");
}

#[test]
fn optical_end_to_start_seam_padding_and_digest_invalidation() {
    let align = [Align::Start, Align::End, Align::Start, Align::End];
    let (pl, pr) = compute_pads(4, 12.0, false, &align, true, false);
    assert_eq!(&*pl, &[12.0, 12.0, 16.0, 12.0]);
    assert_eq!(&*pr, &[12.0, 16.0, 12.0, 12.0]);

    let (cpl, cpr) = compute_pads(4, 8.0, true, &align, true, true);
    assert_eq!(&*cpl, &[0.0, 8.0, 11.0, 8.0]);
    assert_eq!(&*cpr, &[8.0, 11.0, 8.0, 8.0]);

    let (npl, npr) = compute_pads(4, 12.0, false, &align, false, false);
    assert_eq!(&*npl, &[12.0, 12.0, 12.0, 12.0]);
    assert_eq!(&*npr, &[12.0, 12.0, 12.0, 12.0]);

    // Toggling `table_column_align` or `table_bleed` changes the rendered table and style hash.
    let base = MarkdownStyle::neutral(true)
        .table_shrink(TableShrink::Optimal)
        .table_cell_padding(12.0, 8.0)
        .text_width(900.0);
    assert_ne!(hash_of(&base), hash_of(base.clone().table_bleed(TableBleed::EndFirst)));
    let src = "| Count | Label |\n|---:|:---|\n| 1 | 3.2 s |\n";
    let rt_on = run_doc(src, base.clone().table_column_align(true), 900.0, true);
    let rt_off = run_doc(src, base.table_column_align(false), 900.0, true);
    let w_on = table_el(&rt_on).rect[2];
    let w_off = table_el(&rt_off).rect[2];
    assert!((w_on - w_off - 8.0).abs() < 0.5, "End->Start seam adds +8 pt total: on={w_on} off={w_off}");
}

#[test]
fn latch_state_machine_monotonic_damping_and_schmitt_trigger() {
    let mut st = State::Empty;
    let (tw, pw, ew, pew) = (1200.0, 696.0, 948.0, 948.0);

    // Header-only stays InColumn (when sum_lo <= pw) and does NOT latch.
    let eff = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: true,
        proposed_snapped: false,
        proposed_widths: &[100.0, 120.0],
        proposed_card_w: 226.0,
        proposed_over: false,
        row_count: 0,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 226.0,
        prev_valid: false,
        cost_improves: true,
    });
    let list: Vec<_> = eff.into_iter().collect();
    assert_eq!(list, [Effect::UseRegime(Regime::InColumn), Effect::SnapMount]);
    assert!(matches!(st, State::Tentative { .. }), "header-only must stay Tentative without latching widths");

    // open_first does not promote voluntarily to Centered and does NOT latch.
    let eff = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::Centered,
        proposed_compact: false,
        proposed_snapped: false,
        proposed_widths: &[100.0, 700.0],
        proposed_card_w: 806.0,
        proposed_over: false,
        row_count: 1,
        open_first: true,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 750.0,
        prev_valid: false,
        cost_improves: true,
    });
    let list: Vec<_> = eff.into_iter().collect();
    assert_eq!(list, [Effect::UseRegime(Regime::BleedEnd)], "second tentative frame must not re-emit SnapMount");
    assert!(matches!(st, State::Tentative { .. }), "open_first must stay Tentative without latching widths");

    // Completed row 1 latches into Streaming.
    let _ = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_snapped: true,
        proposed_widths: &[100.0, 700.0],
        proposed_card_w: 806.0,
        proposed_over: false,
        row_count: 1,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 500.0,
        prev_valid: false,
        cost_improves: true,
    });
    assert!(matches!(st, State::Streaming { regime: Regime::BleedEnd, .. }));

    // Small < 6 pt delta is damped (KeepWidths) even if cost_improves is true.
    let eff = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_snapped: true,
        proposed_widths: &[103.0, 697.0],
        proposed_card_w: 806.0,
        proposed_over: false,
        row_count: 2,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 500.0,
        prev_valid: true,
        cost_improves: true,
    });
    assert!(eff.into_iter().any(|e| e == Effect::KeepWidths));

    // Larger delta without sufficient cost improvement is also damped (anti-wobble).
    let eff = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_snapped: true,
        proposed_widths: &[140.0, 660.0],
        proposed_card_w: 806.0,
        proposed_over: false,
        row_count: 3,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 500.0,
        prev_valid: true,
        cost_improves: false,
    });
    assert!(eff.into_iter().any(|e| e == Effect::KeepWidths));

    // Monotonic regime, card_w & compact latch: promote to Centered + compact, never regress.
    let _ = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::Centered,
        proposed_compact: true,
        proposed_snapped: true,
        proposed_widths: &[200.0, 800.0],
        proposed_card_w: 1006.0,
        proposed_over: false,
        row_count: 4,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 980.0,
        prev_valid: false,
        cost_improves: true,
    });
    let eff = step(&mut st, Event::StreamFrame {
        proposed_regime: Regime::InColumn,
        proposed_compact: false,
        proposed_snapped: false,
        proposed_widths: &[180.0, 500.0],
        proposed_card_w: 686.0,
        proposed_over: false,
        row_count: 5,
        open_first: false,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
        sum_lo_card: 600.0,
        prev_valid: false,
        cost_improves: true,
    });
    assert!(eff.into_iter().any(|e| e == Effect::UseRegime(Regime::Centered)));
    assert!(matches!(st, State::Streaming { compact: true, card_w, .. } if (card_w - 1006.0).abs() < 0.01));

    // Settle keeps Centered within -24 pt hysteresis and emits GlideSettle when geometry changed.
    let eff: Vec<_> = step(&mut st, Event::SettleFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_widths: &[200.0, 732.0],
        card_w: 938.0,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
    }).into_iter().collect();
    assert_eq!(eff, [Effect::UseRegime(Regime::Centered), Effect::GlideSettle]);

    // Resize far below end_wall - 24 drops to BleedEnd.
    let eff = step(&mut st, Event::SettleFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_widths: &[200.0, 704.0],
        card_w: 910.0,
        text_w: 1220.0, pw, end_wall: 958.0, phys_end_wall: 958.0,
    });
    assert!(eff.into_iter().any(|e| e == Effect::UseRegime(Regime::BleedEnd)));

    // Resize slightly above end_wall (within +24) stays BleedEnd ONLY if physically inside pw + G.
    let eff = step(&mut st, Event::SettleFrame {
        proposed_regime: Regime::Centered,
        proposed_compact: false,
        proposed_widths: &[200.0, 924.0],
        card_w: 1130.0,
        text_w: 1600.0, pw, end_wall: 1120.0, phys_end_wall: 1148.0,
    });
    assert!(eff.into_iter().any(|e| e == Effect::UseRegime(Regime::BleedEnd)));

    // Physically past pw + G must promote to Centered even within +24 of end_wall.
    let eff = step(&mut st, Event::SettleFrame {
        proposed_regime: Regime::Centered,
        proposed_compact: false,
        proposed_widths: &[200.0, 749.0],
        card_w: 955.0,
        text_w: 1200.0, pw, end_wall: 948.0, phys_end_wall: 948.0,
    });
    assert!(eff.into_iter().any(|e| e == Effect::UseRegime(Regime::Centered)));

    // First-seen settled table is purely deterministic (no GlideSettle).
    let mut fresh = State::Empty;
    let eff: Vec<_> = step(&mut fresh, Event::SettleFrame {
        proposed_regime: Regime::BleedEnd,
        proposed_compact: false,
        proposed_widths: &[200.0, 732.0],
        card_w: 938.0,
        text_w: tw, pw, end_wall: ew, phys_end_wall: pew,
    }).into_iter().collect();
    assert_eq!(eff, [Effect::UseRegime(Regime::BleedEnd)]);
}

#[test]
fn no_wrap_ranges_respects_width_and_never_pollutes_selection_copy() {
    let font = TextStyle::new(13.0, 400.0);
    let code_font = TextStyle::new(13.0, 400.0).mono();
    let inl = parse_cell("See (`kit-and-web-apps`), `432.68 MB`, and $1,200–1,500.");
    let wide = collect_no_wrap_ranges(&inl, &[], 400.0, font, code_font, 4.0);
    assert!(!wide.is_empty(), "expected protected seams at wide inner_w");
    for r in &wide {
        assert!(inl.text.is_char_boundary(r.start) && inl.text.is_char_boundary(r.end));
    }

    // Narrower than any token: no token-wide seams are emitted so tokens can still wrap.
    let narrow = collect_no_wrap_ranges(&inl, &[], 20.0, font, code_font, 4.0);
    assert!(narrow.is_empty(), "must not block wrapping when narrower than token: {narrow:?}");

    // Rendered table selection copy contains zero U+200B / U+2060 pollution.
    let style = MarkdownStyle::neutral(true).table_shrink(TableShrink::Optimal).text_width(600.0);
    let src = "| Item | Range |\n|---|---|\n| (`rune-objc`) `432.68 MB` | $1,200–1,500 |\n";
    let mut rt = run_doc(src, style, 600.0, true);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    let copied = rt.selected_text().unwrap_or_default();
    assert!(!copied.contains('\u{2060}'), "unexpected U+2060 in copied text: {copied:?}");
    assert!(!copied.contains('\u{200b}'), "unexpected U+200B in copied text: {copied:?}");
    assert!(copied.contains("rune-objc") && copied.contains("432.68 MB") && copied.contains("$1,200–1,500"));
}

#[test]
fn sticky_col0_preserves_key_paths_and_skips_transparent_hairline() {
    let k = Kit::neutral(true);
    let card_style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(420.0)
        .table_scroll_bar(k.c.border_muted, k.c.border_strong);

    let fit_src = "| Name | C1 | C2 | C3 | C4 |\n|---|---|---|---|---|\n| a | 1 | 2 | 3 | 4 |\n";
    let mut rt = run_doc(fit_src, card_style, 420.0, true);
    let th_c0_before = by_suffix(&rt, "/th/c0").path;
    let r0_c0_before = by_suffix(&rt, "/r0/c0/#0").path;

    // Force horizontal overflow (`over: false -> true`) with 5 wide columns.
    rt.update(|d, tx| {
        tx.instant();
        d.src.push_str("| alpha | 123,456.78 MB | 234,567.89 MB | 345,678.90 MB | 456,789.01 MB |\n");
    });
    rt.frame(0.0);
    assert_eq!(by_suffix(&rt, "/th/c0").path, th_c0_before, "header c0 key path must stay stable");
    assert_eq!(by_suffix(&rt, "/r0/c0/#0").path, r0_c0_before, "body c0 text key path must stay stable");
    let card_vp = by_suffix(&rt, "/scroll").rect;
    rt.set_wheel_glide(false);
    rt.wheel_xy(card_vp[0] + 100.0, card_vp[1] + 20.0, -80.0, 0.0);
    rt.frame(0.016);
    assert!(by_suffix(&rt, "/r0/c0").stuck_xy[0] > 1.0, "opaque card col 0 must stick on horizontal scroll");

    // Verify `card_w` caps outer viewport at `rescue_max_w` (1440) even when `text_width` is 1544.
    let wide_style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1544.0)
        .prose_width(696.0)
        .prose_center(true);
    let huge = "| K | A | B | C | D | E | F | G | H | I | J | L |\n|---|---|---|---|---|---|---|---|---|---|---|---|\n| r1 | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB | 1,234,567.89 MB |\n";
    let rt_wide = run_doc(huge, wide_style, 1544.0, true);
    let wc = table_el(&rt_wide).rect;
    assert!((wc[2] - 1440.0).abs() < 1.0, "overflowing card must cap at rescue_max_w=1440: {wc:?}");

    // Transparent hairline (no frame, no body) must NOT apply sticky col 0.
    let hairline = MarkdownStyle::neutral(true)
        .table_outline(None)
        .table_header_fill(Color::TRANSPARENT)
        .table_shrink(TableShrink::Optimal)
        .text_width(420.0);
    let mut rt_hl = run_doc(
        "| Name | C1 | C2 | C3 | C4 |\n|---|---|---|---|---|\n| alpha | 123,456.78 MB | 234,567.89 MB | 345,678.90 MB | 456,789.01 MB |\n",
        hairline,
        420.0,
        true,
    );
    let vp = by_suffix(&rt_hl, "/scroll").rect;
    rt_hl.set_wheel_glide(false);
    rt_hl.wheel_xy(vp[0] + 100.0, vp[1] + 20.0, -80.0, 0.0);
    rt_hl.frame(0.016);
    assert_eq!(by_suffix(&rt_hl, "/r0/c0").stuck_xy[0], 0.0, "transparent hairline must not stick col 0");
}

#[test]
fn unbiased_quantile_sampling_ignores_huge_tail_outlier() {
    let mut rows: Vec<Vec<Inline>> = (0..100).map(|i| vec![plain(&format!("r{i:02}")), plain("short")]).collect();
    let huge = "x".repeat(600);
    rows[77][1] = plain(&huge);
    let (eval, is_uniform) = sample_unbiased_indices(&rows, 2, false);
    assert!(eval.contains(&77), "widest outlier row must be included for body_max");
    let uni_count = is_uniform.iter().filter(|&&u| u).count();
    assert_eq!(uni_count, 32, "uniform sample must contain 32 evenly spaced rows");
    let mut uni_lens: Vec<f32> = eval
        .iter()
        .zip(&is_uniform)
        .filter(|&(_, &u)| u)
        .map(|(&i, _)| rows[i][1].text.len() as f32)
        .collect();
    uni_lens.sort_unstable_by(f32::total_cmp);
    assert_eq!(quantile(&uni_lens, 0.5), 5.0);
    assert_eq!(quantile(&uni_lens, 0.85), 5.0);

    // Streaming 800 -> 801 keeps power-of-two stride indices stable (only tail shifts).
    let mut big: Vec<Vec<Inline>> = (0..800).map(|i| vec![plain(&format!("r{i:03}")), plain("ok")]).collect();
    let (e800, u800) = sample_unbiased_indices(&big, 2, true);
    let s800: Vec<usize> = e800.iter().zip(&u800).filter(|&(_, &u)| u).map(|(&i, _)| i).collect();
    big.push(vec![plain("r800"), plain("ok")]);
    let (e801, u801) = sample_unbiased_indices(&big, 2, true);
    let s801: Vec<usize> = e801.iter().zip(&u801).filter(|&(_, &u)| u).map(|(&i, _)| i).collect();
    let added = s801.iter().filter(|i| !s800.contains(i)).count();
    assert!(added <= 1, "800 -> 801 must add at most 1 new uniform sample index, got {added}");

    // Round-robin outlier sampling preserves a narrow column's outlier alongside wide prose columns.
    let mut rr_rows: Vec<Vec<Inline>> = (0..120).map(|i| {
        let mut r = vec![plain(&"p".repeat(100 + (i % 10))); 8];
        r.push(plain("1"));
        r
    }).collect();
    rr_rows[53][8] = plain("999999999");
    let (rr_eval, _) = sample_unbiased_indices(&rr_rows, 9, false);
    assert!(rr_eval.contains(&53), "narrow col outlier must not be crowded out by prose cols");
}

#[test]
fn optimal_falls_back_cleanly_without_scroll_wide_or_text_width() {
    let src = "| Key | Notes |\n|---|---|\n| ok | A fairly long note that wraps smoothly when the column is constrained. |\n";
    let no_tw = MarkdownStyle::neutral(true).table_shrink(TableShrink::Optimal);
    let rt1 = run_doc(src, no_tw.clone(), 420.0, false);
    let rt2 = run_doc(src, no_tw, 420.0, true);
    let rt3 = run_doc(src, MarkdownStyle::neutral(true).table_shrink(TableShrink::Optimal).text_width(420.0), 420.0, false);
    assert!(table_el(&rt1).rect[2] > 0.0);
    assert!(table_el(&rt2).rect[2] > 0.0);
    assert!(table_el(&rt3).rect[2] > 0.0);
}

#[test]
fn streaming_optimal_end_first_passes_motion_gate_at_120hz() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1100.0)
        .prose_width(600.0)
        .prose_center(true)
        .table_scroll_bar(k.c.border_muted, k.c.border_strong);

    let rt = Runtime::new(
        DocState {
            src: "| Key | M1 | M2 | M3 | M4 | M5 |\n|---|---:|---:|---:|---:|---:|\n| a | 1 | 2 | 3 | 4 | 5 |\n"
                .to_owned(),
            style,
            width: 1100.0,
            scroll_wide: true,
            streaming: true,
            streaming_motion: true,
        },
        doc_view,
        (1140.0, 720.0),
        Env::new(true, 2.0),
    );

    let mut run = rune::motion_gate::Run::new(rt, 120.0);
    run.idle(0.1);
    run.step();

    // Drive Hug -> InColumn -> BleedEnd -> Centered -> horizontal overflow (`over: false -> true`).
    let chunks = [
        "| alpha-row | 120.5 ms | 240.0 ms | 310.2 ms | 42.0 ms | 88.1 ms |\n",
        "| beta-module | 1,240.50 MB | 2,480.00 MB | 3,120.25 MB | 4,096.00 MB | 5,120.75 MB |\n",
        "| gamma-service-node | $1,200–1,500 | $20,100–22,400 | $30,500–33,800 | $40,900–44,100 | $50,200–55,900 |\n",
        "| delta-overflow-row | 123,456,789.01 MiB | 234,567,890.12 MiB | 345,678,901.23 MiB | 456,789,012.34 MiB | 567,890,123.45 MiB |\n\n",
        "Done.\n",
    ];
    for chunk in chunks {
        run.act("stream-chunk", |rt| {
            rt.update(|d, _| {
                d.src.push_str(chunk);
            });
        });
        run.play(0.12);
    }
    run.rt.state.streaming = false;
    run.rt.invalidate();
    run.play(0.9);
    assert!(!run.rt.animating, "motion_gate scenario must rest at 0 Hz after settling");

    let findings = rune::motion_gate::check(&run.rec);
    let bad: Vec<_> = findings
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                "jump"
                    | "step-snap"
                    | "jerk"
                    | "reversal"
                    | "overshoot"
                    | "jiggle"
                    | "pixel-jitter"
                    | "remount"
                    | "appear-then-jump"
                    | "never-settles"
            )
        })
        .collect();
    assert!(bad.is_empty(), "streaming optimal table triggered motion_gate findings: {bad:#?}");
}
#[test]
fn header_wrap_stays_vertically_locked_and_bottom_aligned_mid_stream() {
    for streaming_motion in [true, false] {
        let k = Kit::neutral(true);
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .table_full_width(false)
            .table_shrink(TableShrink::Optimal)
            .table_bleed(TableBleed::EndFirst)
            .text_width(420.0)
            .prose_width(420.0);

        let mut rt = Runtime::new(
            DocState {
                src: "| Key | Clean Status | Local Friendliness | Notes |\n|---|---|---|---|\n| a | ok | 9 | short |\n"
                    .to_owned(),
                style,
                width: 420.0,
                scroll_wide: true,
                streaming: true,
                streaming_motion,
            },
            doc_view,
            (1040.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let th0 = by_suffix(&rt, "/th").rect;

        let check_locked = |rt: &Runtime<DocState>, label: &str| {
            let decor = table_el(rt).rect;
            let th = by_suffix(rt, "/th").rect;
            let tb = by_suffix(rt, "/tb").rect;
            let tbc = by_suffix(rt, "/tbc").rect;
            assert!((th[1] - (decor[1] + 2.0)).abs() < 0.6, "{label}: th top != decor+2: decor={decor:?} th={th:?}");
            assert!((tb[1] - (th[1] + th[3])).abs() < 0.6, "{label}: tb top != th bot: th={th:?} tb={tb:?}");
            assert!((tb[3] - tbc[3]).abs() < 0.6, "{label}: tb h != tbc h: tb={tb:?} tbc={tbc:?}");
            assert!(((tb[1] + tb[3] + 2.0) - (decor[1] + decor[3])).abs() < 0.6, "{label}: decor bot != tb+2: decor={decor:?} tb={tb:?}");
            // Verify painted glyph quads (catches `ContentSlides`, which paints outside scene FRAME).
            let mut saw_glyph = false;
            for inst in &rt.instances {
                if inst.params[1] != rune::render::KIND_GLYPH {
                    continue;
                }
                let gy0 = inst.rect[1];
                let gy1 = inst.rect[1] + inst.rect[3];
                assert!(gy0 >= decor[1] + 2.0, "{label}: glyph poked above decor top: gy0={gy0} decor={decor:?}");
                if gy1 <= th[1] + th[3] + 1.0 {
                    saw_glyph = true;
                }
            }
            assert!(saw_glyph, "{label}: expected painted header glyphs");
            // Check 1-line header `Key` (c0) painted glyphs sit near the bottom of `th` (not floating at top).
            let c0 = by_suffix(rt, "/th/c0").rect;
            let c0_txt = by_suffix(rt, "/th/c0/#0");
            assert!((c0_txt.rect[1] - c0_txt.target[1]).abs() < 0.5, "{label}: c0 y lagged: {:?} vs {:?}", c0_txt.rect, c0_txt.target);
            let c0_min_y = rt.instances.iter()
                .filter(|i| {
                    i.params[1] == rune::render::KIND_GLYPH
                        && i.rect[0] + i.rect[2] * 0.5 >= c0[0]
                        && i.rect[0] + i.rect[2] * 0.5 <= c0[0] + c0[2]
                        && i.rect[1] < th[1] + th[3]
                })
                .map(|i| i.rect[1])
                .fold(f32::MAX, f32::min);
            assert!(
                c0_min_y >= c0_txt.target[1] - 1.5 && c0_min_y <= c0_txt.target[1] + c0_txt.target[3],
                "{label}: c0 painted glyph floated/slid: min_y={c0_min_y} target={:?}",
                c0_txt.target
            );
            for j in 0..4 {
                let cell = by_suffix(rt, &format!("/th/c{j}")).rect;
                let txt = by_suffix(rt, &format!("/th/c{j}/#0"));
                assert!((txt.rect[1] - txt.target[1]).abs() < 0.5, "{label}: th/c{j}/#0 y lagged");
                assert!(txt.rect[1] + txt.rect[3] <= cell[1] + cell[3] + 0.5, "{label}: th/c{j}/#0 clipped");
            }
        };

        // 1 -> 2 line header wrap.
        rt.update(|d, _| {
            d.src.push_str("| b | pass | 12 | A much longer descriptive summary paragraph that forces the table to allocate prose room and wrap the multi-word headers cleanly across two lines. |\n| c | pass | 15 | Another long descriptive summary paragraph reinforcing the prose column width demand inside the narrow 420 pt measure. |\n");
        });
        rt.frame(1.0 / 120.0);
        let th1 = by_suffix(&rt, "/th").rect;
        assert!(th1[3] > th0[3] + 10.0, "motion={streaming_motion}: expected 1 -> 2 wrap: {th0:?} -> {th1:?}");
        check_locked(&rt, &format!("1->2 motion={streaming_motion}"));

        // 2 -> 1 line header unwrap (widen text_width and settle).
        rt.update(|d, _| {
            d.width = 1000.0;
            d.style = d.style.clone().text_width(1000.0).prose_width(1000.0);
            d.streaming = false;
        });
        rt.frame(1.0 / 120.0);
        let th2 = by_suffix(&rt, "/th").rect;
        assert!(th2[3] < th1[3] - 10.0, "motion={streaming_motion}: expected 2 -> 1 unwrap: {th1:?} -> {th2:?}");
        check_locked(&rt, &format!("2->1 motion={streaming_motion}"));
    }
}

#[test]
fn open_tail_bump_survives_keep_widths_and_borrows_when_flush() {
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .text_width(600.0)
        .prose_width(600.0);
    let mut rt = Runtime::new(
        DocState {
            src: "| State | Details |\n|---|---|\n| ok | A long descriptive paragraph filling the entire 600 pt measure cleanly across multiple wrapped lines of prose text for testing flush borrowing. |\n".to_owned(),
            style,
            width: 600.0,
            scroll_wide: true,
            streaming: true,
            streaming_motion: false,
        },
        doc_view,
        (640.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let c0_before = by_suffix(&rt, "/th/c0").rect[2];
    let card_before = table_el(&rt).rect[2];
    assert!((card_before - 600.0).abs() < 1.0, "expected flush 600 pt table: {card_before}");

    // Open tail row with a completed first cell containing a long bold word (no trailing newline).
    rt.update(|d, _| {
        d.src.push_str("| **reviewer/maintainer** | still typing");
    });
    rt.frame(0.016);
    let c0_after = by_suffix(&rt, "/th/c0").rect[2];
    let card_after = table_el(&rt).rect[2];
    assert!(c0_after > c0_before + 40.0, "open tail bump must widen c0 past KeepWidths: {c0_before} -> {c0_after}");
    assert!(card_after <= 600.5, "flush borrow must stay within 600 pt: {card_after}");
}

#[test]
fn wide_table_short_circuit_and_flat_sticky_col0() {
    let k = Kit::neutral(true);
    let mut head = String::from("|");
    let mut sep = String::from("|");
    let mut row = String::from("|");
    for i in 0..64 {
        head.push_str(&format!(" C{i} |"));
        sep.push_str("---|");
        row.push_str(&format!(" val{i} |"));
    }
    let src = format!("{head}\n{sep}\n{row}\n");
    // Flat framed style: opaque frame fill + translucent header fill still gets sticky col 0.
    let mut trans_head = k.c.layer_02;
    trans_head.a = 0.5;
    let flat = MarkdownStyle::from_kit(&k)
        .table_frame(k.c.bg_base, k.c.border_muted, 0.5)
        .table_header_fill(trans_head)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1544.0)
        .prose_width(696.0)
        .prose_center(true);
    let mut rt = run_doc(&src, flat, 1544.0, true);
    let card = table_el(&rt).rect;
    assert!((card[2] - 1440.0).abs() < 1.0, "64-col table must cap at rescue_max_w=1440: {card:?}");
    let vp = by_suffix(&rt, "/scroll").rect;
    rt.set_wheel_glide(false);
    rt.wheel_xy(vp[0] + 100.0, vp[1] + 20.0, -120.0, 0.0);
    rt.frame(0.016);
    assert!(by_suffix(&rt, "/r0/c0").stuck_xy[0] > 1.0, "flat opaque-frame table must stick col 0");
}

#[test]
fn glide_settle_bleed_to_centered_with_code_header_and_end_aligned_header_stays_unclipped() {
    struct SettleState {
        src: String,
        style: MarkdownStyle,
        streaming: bool,
    }
    fn view(s: &SettleState, _: &mut Cx<SettleState>) -> El {
        let mut md = Markdown::new(s.src.as_str())
            .streaming(s.streaming)
            .streaming_motion(true)
            .scroll_wide(true);
        if !s.streaming {
            // Mirrors hosts enabling `code_link` only once streaming finishes.
            md = md.code_link(Color::WHITE, |_| None);
        }
        col().w_full().h_full().child(
            col().key("stack").w_full().growth(GrowthSpec::default()).child(
                col().key("reply").w(1100.0).streaming(s.streaming).child(md.render(&s.style).key("md")),
            ),
        )
    }

    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .text_width(1100.0)
        .prose_width(600.0)
        .prose_center(true);

    // Start in BleedEnd (pw=600, G=250, end_wall=850) with inline-code headers and an Align::End header.
    let mut rt = Runtime::new(
        SettleState {
            src: "| Check | `pkg-alpha@1.0.0` | `pkg-beta@2.0.0` | Total cost |\n|---|---|---|---:|\n| auth-flow-step | 123,456.78 MB | 234,567.89 MB | 42.0 ms |\n| token-step-two | 1,234,567,890.12 MiB | 2,345,678,901.23 MiB | 88.5 ms |\n".to_owned(),
            style,
            streaming: true,
        },
        view,
        (1140.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
    let before = table_el(&rt).rect;
    let c3_before = by_suffix(&rt, "/th/c3").rect;

    // Finish stream with a wide final row that pushes into Centered AND widens `Total cost` (c3).
    rt.update(|s, _| {
        s.src.push_str("| final-verification-check-row | `unbroken_identifier_alpha_beta_gamma_delta_epsilon_01` | `unbroken_identifier_zeta_eta_theta_iota_kappa_02` | 999,888,777,666.55 MiB |\n");
        s.streaming = false;
    });
    rt.frame(1.0 / 120.0);

    let after = table_el(&rt);
    assert!(after.target[2] > 850.5, "expected Centered target > 850: {:?}", after.target);
    assert!(after.target[0] < before[0] - 50.0, "expected left edge to move left: before={before:?} target={:?}", after.target);
    // Must interpolate smoothly (GlideSettle), NOT snap in 1 frame!
    assert!(
        after.rect[0] > after.target[0] + 20.0 && after.rect[0] < before[0] - 0.5,
        "BleedEnd -> Centered settle must glide on COL_SPRING: before={before:?} f1={:?} target={:?}",
        after.rect, after.target
    );

    // `Align::End` header `Total cost` (c3) must stay flush-right and unclipped inside drawn `th/c3`.
    let c3 = by_suffix(&rt, "/th/c3");
    assert!(c3.target[2] > c3_before[2] + 30.0, "expected c3 to widen: {c3_before:?} -> {:?}", c3.target);
    let max_gx = rt.instances.iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[1] >= c3.rect[1]
                && i.rect[1] + i.rect[3] <= c3.rect[1] + c3.rect[3]
                && i.rect[0] >= c3.rect[0]
                && i.rect[0] <= c3.rect[0] + c3.rect[2] + 40.0
        })
        .map(|i| i.rect[0] + i.rect[2])
        .fold(f32::MIN, f32::max);
    let want_right = c3.rect[0] + c3.rect[2] - 12.0;
    assert!(
        max_gx <= c3.rect[0] + c3.rect[2] - 8.0 && (max_gx - want_right).abs() < 6.0,
        "Align::End header glyphs must ride drawn trailing edge without clipping: max_gx={max_gx} want_right={want_right} c3={:?}",
        c3.rect
    );
    let c3_txt = by_suffix(&rt, "/th/c3/#0").rect;
    assert!(c3_txt[3] < 24.0, "Align::End header must keep 1-line target height mid-spring: {c3_txt:?}");
}

#[test]
fn para_to_table_transition_snaps_straight_to_prose_start_edge() {
    let k = Kit::neutral(true);
    let base = MarkdownStyle::from_kit(&k)
        .table_card(&k)
        .table_full_width(false)
        .table_shrink(TableShrink::Optimal)
        .table_bleed(TableBleed::EndFirst)
        .prose_width(696.0)
        .prose_center(true);
    // Start with a 696 pt row containing `b1` as a paragraph (x_local = 0).
    let mut rt = Runtime::new(
        DocState {
            src: "Intro line.\n\nCol A | Col B".to_owned(),
            style: base.clone().text_width(696.0),
            width: 696.0,
            scroll_wide: true,
            streaming: true,
            streaming_motion: true,
        },
        doc_view,
        (1200.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Delimiter arrives and row widens to 1152 pt (prose_left = (1152 - 696) / 2 = 228).
    rt.update(|d, _| {
        d.src.push_str("\n|---|---|\n");
        d.width = 1152.0;
        d.style = base.clone().text_width(1152.0);
    });
    rt.frame(1.0 / 120.0);
    let card = table_el(&rt);
    assert!(
        (card.rect[0] - 228.0).abs() < 0.6 && (card.rect[2] - card.target[2]).abs() < 0.6,
        "Para -> Table must snap straight to prose start x=228 on frame 0: rect={:?} target={:?}",
        card.rect, card.target
    );
}
