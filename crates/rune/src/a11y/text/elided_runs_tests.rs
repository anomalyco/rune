//! Regression tests for emitting full unelided `Role::TextRun` entries on visually truncated or
//! line-clamped static text nodes, incremental `TreeUpdate` resize transitions, replacement-group
//! language/link attribution, and boundary guards.

use std::collections::HashMap;

use rune_a11y::{
    A11yTree, Node as AkNode, NodeId as AkId, NodeRef, NoopChangeHandler, Point, Rect, Role,
    TreeUpdate,
};

use crate::{
    Color, Cx, El, Env, InlineImage, Link, Pixels, Runtime, Span, TextEdit, col, rich, row, text,
    text_input,
};

fn node_map(tree: &TreeUpdate) -> HashMap<AkId, &AkNode> {
    tree.nodes.iter().map(|(id, n)| (*id, n)).collect()
}

fn find_by_key<'a>(tree: &'a TreeUpdate, key: &str) -> (AkId, &'a AkNode) {
    tree.nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, n)| (*id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node keyed {key:?}"))
}

fn collect_descendant_runs<'a>(
    map: &HashMap<AkId, &'a AkNode>,
    id: AkId,
    out: &mut Vec<(AkId, &'a AkNode)>,
) {
    let Some(node) = map.get(&id) else { return };
    for &cid in node.children() {
        if let Some(child) = map.get(&cid) {
            if child.role() == Role::TextRun {
                out.push((cid, child));
            }
            collect_descendant_runs(map, cid, out);
        }
    }
}

fn validate_runs(key: &str, runs: &[(AkId, &AkNode)], expected: &str) {
    assert!(!runs.is_empty(), "expected TextRun children for {key:?}");
    let mut joined = String::with_capacity(expected.len());
    for (idx, &(_, run)) in runs.iter().enumerate() {
        let val = run.value().expect("TextRun value");
        joined.push_str(val);
        let lengths = run.character_lengths();
        let positions = run.character_positions().expect("character_positions");
        let widths = run.character_widths().expect("character_widths");
        let word_starts = run.word_starts();
        assert!(lengths.len() <= 255, "{key} run {idx} exceeded 255 chars");
        assert_eq!(positions.len(), lengths.len(), "{key} run {idx} positions len");
        assert_eq!(widths.len(), lengths.len(), "{key} run {idx} widths len");
        assert!(positions.iter().all(|p| p.is_finite()), "{key} run {idx} finite positions");
        assert!(
            widths.iter().all(|w| w.is_finite() && *w >= 0.0),
            "{key} run {idx} finite non-neg widths"
        );
        let mut acc = 0usize;
        for &len in lengths {
            acc += usize::from(len);
            assert!(val.is_char_boundary(acc), "{key} run {idx} char boundary {acc}");
        }
        assert_eq!(acc, val.len(), "{key} run {idx} lengths sum");
        assert!(word_starts.windows(2).all(|w| w[0] < w[1]), "{key} run {idx} sorted word_starts");
        assert!(word_starts.iter().all(|&w| usize::from(w) < lengths.len()), "{key} run {idx} ws oob");
        if idx == 0 {
            assert!(!word_starts.contains(&0), "{key} run 0 must not contain word_start 0");
        }
        if let Some(prev) = run.previous_on_line() {
            assert!(idx > 0 && prev == runs[idx - 1].0, "{key} run {idx} previous_on_line");
            assert_eq!(runs[idx - 1].1.next_on_line(), Some(runs[idx].0));
        }
        if let Some(next) = run.next_on_line() {
            assert!(idx + 1 < runs.len() && next == runs[idx + 1].0, "{key} run {idx} next_on_line");
            assert_eq!(runs[idx + 1].1.previous_on_line(), Some(runs[idx].0));
        }
    }
    assert_eq!(joined, expected, "{key} concatenated TextRuns mismatch");
}

fn assert_runs_valid(tree: &TreeUpdate, map: &HashMap<AkId, &AkNode>, key: &str, expected: &str) -> usize {
    let (id, _) = find_by_key(tree, key);
    let mut runs = Vec::new();
    collect_descendant_runs(map, id, &mut runs);
    validate_runs(key, &runs, expected);
    runs.len()
}

fn collect_ref_runs<'a>(node: NodeRef<'a>, out: &mut Vec<NodeRef<'a>>) {
    for child in node.children() {
        if child.role() == Role::TextRun {
            out.push(child);
        }
        collect_ref_runs(child, out);
    }
}

#[derive(Debug, PartialEq)]
struct RunGeom {
    bounds: Vec<Rect>,
    positions: Vec<Vec<f32>>,
    widths: Vec<Vec<f32>>,
}

impl RunGeom {
    fn total_width(&self) -> f64 {
        let Some((x0, x1)) = self.bounds.iter().fold(None, |acc: Option<(f64, f64)>, r| {
            Some(acc.map_or((r.x0, r.x1), |(a, b)| (a.min(r.x0), b.max(r.x1))))
        }) else {
            return 0.0;
        };
        x1 - x0
    }
}

fn assert_resolved_runs_valid(resolved: &A11yTree, id: AkId, key: &str, expected: &str) -> RunGeom {
    let node = resolved.node_by_id(id).unwrap_or_else(|| panic!("missing resolved {key:?}"));
    let mut refs = Vec::new();
    collect_ref_runs(node, &mut refs);
    let pairs: Vec<(AkId, &AkNode)> = refs.iter().map(|r| (r.id(), r.data())).collect();
    validate_runs(key, &pairs, expected);
    let bounds = refs
        .iter()
        .map(|r| {
            let b = r.bounding_box().expect("resolved TextRun bounding_box");
            assert!(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite());
            assert!(b.width() >= 0.0 && b.height() >= 0.0);
            b
        })
        .collect();
    let positions = refs
        .iter()
        .map(|r| r.data().character_positions().unwrap().to_vec())
        .collect();
    let widths = refs
        .iter()
        .map(|r| r.data().character_widths().unwrap().to_vec())
        .collect();
    RunGeom { bounds, positions, widths }
}

fn settle_and_apply<S: 'static>(rt: &mut Runtime<S>, resolved: &mut A11yTree, label: &str) {
    let mut applied = 0usize;
    rt.frame(1.0 / 60.0);
    if rt.animating {
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..240 {
        if let Some(upd) = rt.a11y_update() {
            assert!(upd.tree.is_none(), "{label} must be incremental");
            resolved.apply_update(upd, &mut NoopChangeHandler);
            applied += 1;
        }
        if !rt.animating {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    if let Some(upd) = rt.a11y_update() {
        assert!(upd.tree.is_none(), "{label} final update must be incremental");
        resolved.apply_update(upd, &mut NoopChangeHandler);
        applied += 1;
    }
    assert!(!rt.animating, "{label} must settle");
    assert!(applied > 0, "{label} must emit at least one incremental update");
    assert!(rt.a11y_update().is_none(), "{label} steady turn must be empty");
}
fn slot_is_elided<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).expect("tree slot");
    rt.tree.node(slot).elided.is_some()
}

fn run_lang_pairs<'a>(
    tree: &'a TreeUpdate,
    map: &HashMap<AkId, &'a AkNode>,
    key: &str,
) -> Vec<(&'a str, Option<&'a str>)> {
    let (id, _) = find_by_key(tree, key);
    let mut runs = Vec::new();
    collect_descendant_runs(map, id, &mut runs);
    runs.into_iter()
        .map(|(_, n)| (n.value().unwrap_or_default(), n.language()))
        .collect()
}

#[test]
fn elided_static_text_and_heading_emit_full_runs_and_update_incrementally() {
    const LBL: &str = "Nightly release automation pipeline description that visually truncates";
    const HDR: &str = "Scheduled Automations Dashboard Heading That Overflows";
    const RICH: &str = "Rich styled automation summary label that definitely truncates";
    const CLAMPED: &str = "First wrapped line of a clamped summary block\nSecond line with extra words that overflow two lines quickly";
    const SEL: &str = "Selectable truncated status message inside root web area";

    struct State {
        width: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let w = s.width;
        let rich_spans = vec![
            Span::new(0, 11).bold(),
            Span::new(5, 22).italic().color(Color::srgb(0x2266cc)),
            Span::new(12, 40).underline(Color::srgb(0xcc3333)),
        ];
        col()
            .key("web")
            .role("root_web_area")
            .size(w, 400.0)
            .child(text(LBL).key("lbl").truncate().size(w, 20.0))
            .child(text(HDR).key("hdr").role("heading").level(2).truncate().size(w, 24.0))
            .child(rich(RICH, rich_spans).key("rich-lbl").truncate().size(w, 20.0))
            .child(text(CLAMPED).key("clamped").wrap().max_lines(2).size(w, 80.0))
            .child(text(SEL).key("sel-trunc").selectable(true).truncate().size(w, 20.0))
            .child(
                row()
                    .key("auto-row")
                    .role("button")
                    .label("Automation row summary")
                    .focusable(true)
                    .size(w, 24.0)
                    .child(text("Very long truncated child label").key("btn-child").truncate().size(w, 18.0))
                    .child(
                        text("Very long hidden truncated child")
                            .key("btn-hidden")
                            .a11y_hidden()
                            .truncate()
                            .size(w, 18.0),
                    ),
            )
            .child(
                row()
                    .key("raw-btn")
                    .role("button")
                    .focusable(true)
                    .size(w, 24.0)
                    .child(
                        text("Very long unlabelled button caption")
                            .key("raw-btn-child")
                            .truncate()
                            .size(w, 18.0),
                    ),
            )
            .child(
                text("Very long hidden standalone truncated label")
                    .key("hidden")
                    .a11y_hidden()
                    .truncate()
                    .size(w, 20.0),
            )
    }

    let mut rt = Runtime::new(State { width: 60.0 }, view, (1200.0, 400.0), Env::new(true, 1.0));
    rt.a11y_activate("ElidedStatic");
    rt.frame(0.0);
    let initial = rt.a11y_update().expect("initial update");
    assert!(initial.tree.is_some(), "initial update must carry tree info");
    assert!(rt.a11y_update().is_none(), "steady turn must be empty");

    for key in ["lbl", "hdr", "rich-lbl", "clamped", "sel-trunc"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided at 60pt");
    }

    let map = node_map(&initial);
    let (web_id, _) = find_by_key(&initial, "web");
    let (lbl_id, lbl_node) = find_by_key(&initial, "lbl");
    let (hdr_id, hdr_node) = find_by_key(&initial, "hdr");
    let (rich_id, _) = find_by_key(&initial, "rich-lbl");
    let (clamped_id, _) = find_by_key(&initial, "clamped");
    let (sel_id, _) = find_by_key(&initial, "sel-trunc");
    assert_eq!(lbl_node.value(), Some(LBL));
    assert_eq!(hdr_node.role(), Role::Heading);
    assert_eq!(hdr_node.label(), Some(HDR));
    for hidden_key in ["btn-child", "btn-hidden", "hidden"] {
        assert!(
            !initial.nodes.iter().any(|(_, n)| n.author_id() == Some(hidden_key)),
            "{hidden_key} must stay omitted"
        );
    }
    let mut raw_btn_runs = Vec::new();
    collect_descendant_runs(&map, find_by_key(&initial, "raw-btn").0, &mut raw_btn_runs);
    assert!(raw_btn_runs.is_empty());

    let mut resolved = A11yTree::new(initial, true);
    let lbl_narrow = assert_resolved_runs_valid(&resolved, lbl_id, "lbl", LBL);
    let hdr_narrow = assert_resolved_runs_valid(&resolved, hdr_id, "hdr", HDR);
    let rich_narrow = assert_resolved_runs_valid(&resolved, rich_id, "rich-lbl", RICH);
    assert_resolved_runs_valid(&resolved, clamped_id, "clamped", CLAMPED);
    assert_resolved_runs_valid(&resolved, sel_id, "sel-trunc", SEL);
    assert!(lbl_narrow.total_width() > 0.0 && lbl_narrow.total_width() <= 60.5);
    assert!(hdr_narrow.total_width() > 0.0 && hdr_narrow.total_width() <= 60.5);
    assert!(rich_narrow.total_width() > 0.0 && rich_narrow.total_width() <= 60.5);

    {
        let web = resolved.node_by_id(web_id).expect("RootWebArea node");
        let doc_range = web.document_range();
        let doc_text = doc_range.text();
        for expected in [LBL, HDR, RICH, CLAMPED, SEL] {
            assert!(doc_text.contains(expected), "DocumentRange missing {expected:?}");
        }
        assert!(!doc_text.contains('…'), "DocumentRange must not contain ellipsis: {doc_text:?}");
        let boxes = doc_range.bounding_boxes();
        assert!(!boxes.is_empty());
        for b in boxes {
            assert!(b.x0.is_finite() && b.y0.is_finite() && b.x1.is_finite() && b.y1.is_finite());
            assert!(b.width() >= 0.0 && b.height() >= 0.0);
        }
        let mut pos = web.document_start();
        let mut steps = 0usize;
        while !pos.is_document_end() {
            let next = pos.forward_to_word_end();
            assert!(next != pos, "forward_to_word_end must make progress");
            pos = next;
            steps += 1;
            assert!(steps < 500, "word stepping must terminate");
        }
        let _ = web.text_position_at_point(Point::new(10.0, 10.0));
        let _ = web.text_position_at_point(Point::new(f64::NAN, 0.0));
    }

    // 1. Elided -> elided resize (60pt -> 96pt) applied incrementally to the original consumer tree.
    rt.update(|s, _| s.width = 96.0);
    settle_and_apply(&mut rt, &mut resolved, "mid resize");
    assert!(slot_is_elided(&rt, "lbl"));
    let lbl_mid = assert_resolved_runs_valid(&resolved, lbl_id, "lbl@96", LBL);
    assert!(
        lbl_mid.total_width() > lbl_narrow.total_width() + 20.0 && lbl_mid.total_width() <= 96.5,
        "expected mid width in ({}, 96.5], got {}",
        lbl_narrow.total_width() + 20.0,
        lbl_mid.total_width(),
    );
    assert_ne!(lbl_mid.positions, lbl_narrow.positions);
    assert_ne!(lbl_mid.widths, lbl_narrow.widths);

    // 2. Elided -> unelided (96pt -> 1200pt) applied incrementally to the original consumer tree.
    rt.update(|s, _| s.width = 1200.0);
    settle_and_apply(&mut rt, &mut resolved, "widen");
    assert!(!slot_is_elided(&rt, "lbl"));
    assert!(!slot_is_elided(&rt, "hdr"));
    assert!(!slot_is_elided(&rt, "rich-lbl"));
    let lbl_wide = assert_resolved_runs_valid(&resolved, lbl_id, "lbl@1200", LBL);
    let hdr_wide = assert_resolved_runs_valid(&resolved, hdr_id, "hdr@1200", HDR);
    let rich_wide = assert_resolved_runs_valid(&resolved, rich_id, "rich@1200", RICH);
    assert!(lbl_wide.total_width() > 120.0, "shaped wide label width={}", lbl_wide.total_width());
    assert!(hdr_wide.total_width() > 120.0, "shaped wide heading width={}", hdr_wide.total_width());
    assert!(rich_wide.total_width() > 120.0, "shaped wide rich width={}", rich_wide.total_width());
    assert_ne!(lbl_wide.positions, lbl_narrow.positions);
    assert_ne!(lbl_wide.widths, lbl_narrow.widths);
    assert!(resolved.node_by_id(web_id).unwrap().document_range().text().contains(LBL));

    // 3. Unelided -> elided (1200pt -> 60pt) applied incrementally to the original consumer tree.
    rt.update(|s, _| s.width = 60.0);
    settle_and_apply(&mut rt, &mut resolved, "narrow");
    assert!(slot_is_elided(&rt, "lbl"));
    assert!(slot_is_elided(&rt, "hdr"));
    assert!(slot_is_elided(&rt, "rich-lbl"));
    let lbl_back = assert_resolved_runs_valid(&resolved, lbl_id, "lbl@60-back", LBL);
    let hdr_back = assert_resolved_runs_valid(&resolved, hdr_id, "hdr@60-back", HDR);
    let rich_back = assert_resolved_runs_valid(&resolved, rich_id, "rich@60-back", RICH);
    assert_eq!(lbl_back, lbl_narrow, "re-elided label geometry must match initial narrow bounds");
    assert_eq!(hdr_back, hdr_narrow, "re-elided heading geometry must match initial narrow bounds");
    assert_eq!(rich_back, rich_narrow, "re-elided rich geometry must match initial narrow bounds");
    assert!(!resolved.node_by_id(web_id).unwrap().document_range().text().contains('…'));
}

#[test]
fn elided_static_text_handles_utf8_crlf_rewrites_pills_and_run_max_bytes() {
    const UTF8: &str = "Привет мир 日本語テスト 🚀🎉 café résumé — trailing overflow text";
    const CRLF: &str = "First CRLF line\r\nSecond CRLF line that wraps and overflows past clamp\r\nThird line";
    const REWRITE: &str = "Run [raw] ~pad~ [drop] automation quickly now";
    const PILL: &str = "Launch $x$ every single morning for team";
    let chunked = format!("{} middle {} tail words", "w".repeat(260), "z".repeat(270));
    let exact_max = "a".repeat(super::RUN_MAX_BYTES);
    let over_max = "b".repeat(super::RUN_MAX_BYTES + 1);

    struct State {
        chunked: String,
        exact_max: String,
        over_max: String,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("web")
            .role("root_web_area")
            .size(60.0, 400.0)
            .child(text(UTF8).key("utf8").truncate().size(60.0, 20.0))
            .child(text(CRLF).key("crlf").wrap().max_lines(2).size(60.0, 80.0))
            .child(
                text(REWRITE)
                    .key("rewrite")
                    .a11y_replace(4..9, "safe")
                    .uncopied(10..15)
                    .a11y_exclude(16..23)
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(
                text(PILL)
                    .key("pill")
                    .inline_image(7..10, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("rocket"))
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(text(s.chunked.as_str()).key("chunked").truncate().size(60.0, 20.0))
            .child(text(s.exact_max.as_str()).key("exact-max").truncate().size(60.0, 20.0))
            .child(text(s.over_max.as_str()).key("over-max").truncate().size(60.0, 20.0))
    }

    assert_eq!(&REWRITE[4..9], "[raw]");
    assert_eq!(&REWRITE[10..15], "~pad~");
    assert_eq!(&REWRITE[16..23], "[drop] ");

    let mut rt = Runtime::new(
        State { chunked: chunked.clone(), exact_max: exact_max.clone(), over_max: over_max.clone() },
        view,
        (200.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ElidedEdge");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    for key in ["utf8", "crlf", "rewrite", "pill", "chunked", "exact-max", "over-max"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided");
    }

    let tree = rt.accessibility_tree();
    let map = node_map(&tree);
    assert_runs_valid(&tree, &map, "utf8", UTF8);
    assert_runs_valid(&tree, &map, "crlf", CRLF);
    let mut crlf_runs = Vec::new();
    collect_descendant_runs(&map, find_by_key(&tree, "crlf").0, &mut crlf_runs);
    assert_eq!(crlf_runs.len(), 3);
    assert_eq!(crlf_runs[0].1.value(), Some("First CRLF line\r\n"));
    assert_eq!(crlf_runs[0].1.character_lengths().last(), Some(&2));
    assert_eq!(crlf_runs[1].1.character_lengths().last(), Some(&2));
    assert_runs_valid(&tree, &map, "rewrite", "Run safe  automation quickly now");
    assert_runs_valid(&tree, &map, "pill", "Launch rocket every single morning for team");
    assert!(assert_runs_valid(&tree, &map, "chunked", &chunked) >= 3);
    assert_eq!(
        assert_runs_valid(&tree, &map, "exact-max", &exact_max),
        super::RUN_MAX_BYTES.div_ceil(255)
    );
    let (_, over_node) = find_by_key(&tree, "over-max");
    assert_eq!(over_node.children().len(), 0);
    assert_eq!(over_node.value(), Some(over_max.as_str()));

    let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("utf8")).expect("utf8 slot");
    let (content, lines) = rt.core().a11y_lines(slot).expect("a11y_lines");
    assert_eq!(content.as_ref(), UTF8);
    for (k, l) in lines.iter().enumerate() {
        for c in 0..l.lengths.len() {
            let b = super::runs::byte_at(&lines, k, c).expect("byte_at");
            assert!(content.is_char_boundary(b));
            assert_eq!(super::runs::position(&lines, b), Some((k, c)));
        }
    }
    let last = lines.len() - 1;
    assert_eq!(super::runs::byte_at(&lines, last, lines[last].lengths.len()), Some(UTF8.len()));
}

#[test]
fn elided_and_plain_replacement_groups_keep_full_lang_and_link_attribution() {
    const LANG_TEXT: &str = "Hello monde trailing automation text that definitely overflows";
    const LINK_TEXT: &str = "See docs for full automation schedule details that definitely overflow";
    const PILL_LANG: &str = "Launch $x$ every single morning for team";
    const REP_LANG: &str = "Run [raw] automation pipeline every night";
    const LINK_PILL: &str = "See $x$ for full automation schedule details that definitely overflow";

    assert_eq!(&LANG_TEXT[6..11], "monde");
    assert_eq!(&LINK_TEXT[4..8], "docs");
    assert_eq!(&PILL_LANG[7..10], "$x$");
    assert_eq!(&REP_LANG[4..9], "[raw]");
    assert_eq!(&LINK_PILL[4..7], "$x$");

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("web")
            .role("root_web_area")
            .size(640.0, 400.0)
            .child(
                text(LANG_TEXT)
                    .key("elided-lang")
                    .span_lang(6..11, "fr")
                    .truncate()
                    .size(80.0, 20.0),
            )
            .child(
                rich(LINK_TEXT, vec![])
                    .key("elided-link")
                    .link(Link::new(4..8, "https://example.com/docs"))
                    .on_link(|_: &mut (), _, _| {})
                    .truncate()
                    .size(140.0, 20.0),
            )
            .child(
                text(PILL_LANG)
                    .key("elided-pill-lang")
                    .inline_image(7..10, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("rocket"))
                    .span_lang(7..10, "fr")
                    .truncate()
                    .size(80.0, 20.0),
            )
            .child(
                text(PILL_LANG)
                    .key("plain-pill-lang")
                    .inline_image(7..10, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("rocket"))
                    .span_lang(7..10, "fr")
                    .size(600.0, 20.0),
            )
            .child(
                text(REP_LANG)
                    .key("elided-rep-lang")
                    .a11y_replace(4..9, "sécurisé")
                    .span_lang(4..9, "fr")
                    .truncate()
                    .size(80.0, 20.0),
            )
            .child(
                text(REP_LANG)
                    .key("plain-rep-lang")
                    .a11y_replace(4..9, "sécurisé")
                    .span_lang(4..9, "fr")
                    .size(600.0, 20.0),
            )
            .child(
                rich(LINK_PILL, vec![])
                    .key("elided-link-pill")
                    .inline_image(4..7, InlineImage::new(Pixels::new(), 12.0, 10.0, 0.5).label("rocket"))
                    .link(Link::new(4..7, "https://example.com/launch"))
                    .span_lang(4..7, "fr")
                    .on_link(|_: &mut (), _, _| {})
                    .truncate()
                    .size(140.0, 20.0),
            )
    }

    let mut rt = Runtime::new((), view, (640.0, 400.0), Env::new(true, 1.0));
    rt.a11y_activate("ElidedLangLink");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    for key in ["elided-lang", "elided-link", "elided-pill-lang", "elided-rep-lang", "elided-link-pill"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided");
    }
    assert!(!slot_is_elided(&rt, "plain-pill-lang"));
    assert!(!slot_is_elided(&rt, "plain-rep-lang"));

    let tree = rt.accessibility_tree();
    let map = node_map(&tree);

    assert_eq!(
        run_lang_pairs(&tree, &map, "elided-lang"),
        vec![
            ("Hello ", None),
            ("monde", Some("fr")),
            (" trailing automation text that definitely overflows", None),
        ]
    );
    let expected_pill = vec![
        ("Launch ", None),
        ("rocket", Some("fr")),
        (" every single morning for team", None),
    ];
    assert_eq!(run_lang_pairs(&tree, &map, "elided-pill-lang"), expected_pill);
    assert_eq!(run_lang_pairs(&tree, &map, "plain-pill-lang"), expected_pill);
    let expected_rep = vec![
        ("Run ", None),
        ("sécurisé", Some("fr")),
        (" automation pipeline every night", None),
    ];
    assert_eq!(run_lang_pairs(&tree, &map, "elided-rep-lang"), expected_rep);
    assert_eq!(run_lang_pairs(&tree, &map, "plain-rep-lang"), expected_rep);

    let (_, link_node) = find_by_key(&tree, "elided-link");
    assert_eq!(link_node.children().len(), 3, "expected [prefix, Link, suffix]");
    assert_eq!(map[&link_node.children()[0]].value(), Some("See "));
    let link_el = map[&link_node.children()[1]];
    assert_eq!(link_el.role(), Role::Link);
    assert_eq!(link_el.url(), Some("https://example.com/docs"));
    assert_eq!(link_el.children().len(), 1);
    assert_eq!(map[&link_el.children()[0]].value(), Some("docs"));
    assert_eq!(
        map[&link_node.children()[2]].value(),
        Some(" for full automation schedule details that definitely overflow")
    );

    let (_, lp_node) = find_by_key(&tree, "elided-link-pill");
    assert_eq!(lp_node.children().len(), 3, "expected [prefix, Link(rocket), suffix]");
    assert_eq!(map[&lp_node.children()[0]].value(), Some("See "));
    let lp_el = map[&lp_node.children()[1]];
    assert_eq!(lp_el.role(), Role::Link);
    assert_eq!(lp_el.url(), Some("https://example.com/launch"));
    assert_eq!(lp_el.children().len(), 1);
    let lp_run = map[&lp_el.children()[0]];
    assert_eq!(lp_run.role(), Role::TextRun);
    assert_eq!(lp_run.value(), Some("rocket"));
    assert_eq!(lp_run.language(), Some("fr"));
    assert_eq!(
        map[&lp_node.children()[2]].value(),
        Some(" for full automation schedule details that definitely overflow")
    );
}

#[test]
fn elided_static_text_respects_link_base_minus_two_cap() {
    let max_runs = super::super::tree::LINK_BASE as usize - 2;
    let at_cap = format!("hello\n{}", "\n".repeat(max_runs - 1));
    let over_lines = format!("hello\n{}", "\n".repeat(max_runs));
    let over_after_chunk = format!("{}\n{}", "a".repeat(300), "\n".repeat(max_runs - 1));
    assert!(at_cap.len() <= super::RUN_MAX_BYTES);
    assert!(over_lines.len() <= super::RUN_MAX_BYTES);
    assert!(over_after_chunk.len() <= super::RUN_MAX_BYTES);

    struct State {
        at_cap: String,
        over_lines: String,
        over_after_chunk: String,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("web")
            .role("root_web_area")
            .size(60.0, 200.0)
            .child(text(s.at_cap.as_str()).key("at-cap").wrap().max_lines(2).size(60.0, 40.0))
            .child(text(s.over_lines.as_str()).key("over-lines").wrap().max_lines(2).size(60.0, 40.0))
            .child(
                text(s.over_after_chunk.as_str())
                    .key("over-chunk")
                    .wrap()
                    .max_lines(2)
                    .size(60.0, 40.0),
            )
    }

    let mut rt = Runtime::new(State { at_cap, over_lines, over_after_chunk }, view, (120.0, 200.0), Env::new(true, 1.0));
    rt.a11y_activate("ElidedCap");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    for key in ["at-cap", "over-lines", "over-chunk"] {
        assert!(slot_is_elided(&rt, key), "{key} must be elided");
    }

    let at_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("at-cap")).unwrap();
    let (_, lines) = rt.core().a11y_lines(at_slot).expect("at-cap must emit lines");
    assert_eq!(lines.len(), max_runs);

    let over_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("over-lines")).unwrap();
    assert!(rt.core().a11y_lines(over_slot).is_none());

    let chunk_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("over-chunk")).unwrap();
    assert!(rt.core().a11y_lines(chunk_slot).is_none());

    let tree = rt.accessibility_tree();
    assert_eq!(find_by_key(&tree, "at-cap").1.children().len(), max_runs);
    assert_eq!(find_by_key(&tree, "over-lines").1.children().len(), 0);
    assert_eq!(find_by_key(&tree, "over-chunk").1.children().len(), 0);
}

#[test]
fn elided_static_text_leaves_inputs_empty_and_secure_unchanged() {
    struct State {
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut field = text_input(&s.edit, crate::tok::type_::BODY)
            .key("input")
            .label("Prompt")
            .size(60.0, 28.0)
            .on_edit(|s: &mut State| &mut s.edit);
        if let Some(t) = &mut field.text {
            t.wrap = false;
            t.truncate = true;
        }
        let mut redacted = text("Very long redacted text that must never emit runs")
            .key("redacted")
            .truncate()
            .size(60.0, 20.0);
        if let Some(t) = &mut redacted.text {
            t.redacted = true;
        }
        col()
            .key("web")
            .role("root_web_area")
            .size(60.0, 240.0)
            .child(field)
            .child(text("").key("empty-plain").size(60.0, 20.0))
            .child(text("").key("empty").truncate().size(60.0, 20.0))
            .child(
                text("Very long secret token that must never leak into runs")
                    .key("secure")
                    .secure()
                    .truncate()
                    .size(60.0, 20.0),
            )
            .child(redacted)
            .child(
                col().secure().size(60.0, 20.0).child(
                    text("Very long inherited secret token that must stay hidden")
                        .key("nested-secure")
                        .truncate()
                        .size(60.0, 20.0),
                ),
            )
    }

    let mut rt = Runtime::new(
        State { edit: TextEdit::new("Very long editable input text that overflows 60pt easily") },
        view,
        (200.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.a11y_activate("ElidedGuards");
    rt.frame(0.0);
    let _ = rt.a11y_update();

    let input_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("input")).unwrap();
    assert!(rt.tree.node(input_slot).elided.is_some());
    assert!(rt.core().a11y_uses_long_field(input_slot));
    assert!(rt.core().a11y_lines(input_slot).is_none());

    let tree = rt.accessibility_tree();
    let map = node_map(&tree);
    let mut input_runs = Vec::new();
    collect_descendant_runs(&map, find_by_key(&tree, "input").0, &mut input_runs);
    assert!(input_runs.is_empty());

    assert!(!slot_is_elided(&rt, "empty"));
    let mut empty_runs = Vec::new();
    let mut empty_plain_runs = Vec::new();
    collect_descendant_runs(&map, find_by_key(&tree, "empty").0, &mut empty_runs);
    collect_descendant_runs(&map, find_by_key(&tree, "empty-plain").0, &mut empty_plain_runs);
    assert_eq!(empty_runs.len(), empty_plain_runs.len(), "empty truncated text must match plain empty text");
    validate_runs("empty", &empty_runs, "");
    let empty_slot = rt.tree.find_slot(|n| n.key.as_deref() == Some("empty")).unwrap();
    rt.core_mut().tree.node_mut(empty_slot).set_elided(Some(crate::runtime::Elision::new(0, 0, 0)));
    assert!(rt.core().a11y_lines(empty_slot).is_none(), "elided empty text must return None");

    let (sec_id, sec_node) = find_by_key(&tree, "secure");
    assert_eq!(sec_node.value(), None);
    let mut sec_runs = Vec::new();
    collect_descendant_runs(&map, sec_id, &mut sec_runs);
    assert!(sec_runs.is_empty());
    assert_eq!(find_by_key(&tree, "redacted").1.children().len(), 0);

    for key in ["secure", "redacted", "nested-secure"] {
        let slot = rt.tree.find_slot(|n| n.key.as_deref() == Some(key)).unwrap();
        assert!(rt.core().a11y_lines(slot).is_none(), "{key} must not produce a11y_lines");
    }
}
