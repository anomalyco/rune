//! `El::truncate_middle` and `El::truncate_head`: the ellipsis replaces the middle or the start,
//! cuts fall between graphemes, a resize refits the cut, and copying and tools keep the whole
//! string.
use super::*;
use crate::el::Elide;
use crate::{Color, Cx, El, Env, Key, KeyEvent, Link, Mods, Span, TextStyle, col, rich};
use rune_text::segmenter::{grapheme_indices, graphemes};

const PATH: &str = "~/Projects/rune/crates/rune-kit/src/components/settings/appearance_panel.rs";

fn style() -> TextStyle { TextStyle::new(13.0, 400.0).lh(16.0) }

/// Content, how it's cut, and a byte range that is both an inline-code span and a link.
type S = (&'static str, Elide, Option<(usize, usize)>);

fn pill() -> Color { crate::color::hex("#e6339a").unwrap() }

/// `content` in a `width` pt window, cut in the middle (or at its head).
fn runtime(content: &'static str, head: bool, width: f32) -> Runtime<S> {
    cut_at(content, if head { Elide::Head } else { Elide::Middle }, None, width)
}

fn cut_at(content: &'static str, elide: Elide, marked: Option<(usize, usize)>, width: f32) -> Runtime<S> {
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let spans = s.2.map(|(a, b)| Span { mono: true, bg: Some(pill()), ..Span::new(a, b) }).into_iter().collect();
        let mut t = rich(s.0, spans).key("t").font(style()).selectable(true);
        if let Some((a, b)) = s.2 { t = t.link(Link::new(a..b, "marked")).on_link(|_: &mut S, _, _| {}); }
        col().w_full().child(match s.1 { Elide::End => t.truncate(), Elide::Middle => t.truncate_middle(), Elide::Head => t.truncate_head() })
    }
    let mut rt = Runtime::new((content, elide, marked), view, (width, 40.0), Env::new(true, 2.0));
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

fn node_idx<S>(rt: &Runtime<S>) -> usize {
    rt.tree.find_slot(|n| n.key.as_deref() == Some("t")).unwrap()
}

fn node(rt: &Runtime<S>) -> &Node {
    rt.tree.node(node_idx(rt))
}

/// The string node "t" draws, and its cut.
fn drawn(rt: &Runtime<S>) -> (String, Option<Elision>) {
    let n = node(rt);
    let content = &n.text().unwrap().content;
    match n.elided {
        Some(e) => ([&content[..e.head], "…", &content[e.tail..]].concat(), Some(e)),
        None => (content.to_string(), None),
    }
}

fn fits(rt: &Runtime<S>) -> bool {
    let n = node(rt);
    let nt = rt.core().node_target(node_idx(rt));
    let w = (nt[2] - nt[0]) * 2.0;
    n.text_layout().and_then(crate::text::TextLayout::single).unwrap().full_width() <= w + 0.5
}

#[test]
fn middle_truncation_keeps_both_ends_and_refits_on_resize() {
    let mut rt = runtime(PATH, false, 200.0);
    let (shown, e) = drawn(&rt);
    let e = e.expect("the path overflows 200 pt");
    assert!(fits(&rt), "{shown}");
    assert!(shown.starts_with("~/Projects") && shown.ends_with("panel.rs") && shown.contains('…'), "{shown}");
    let (head, tail) = (graphemes(&PATH[..e.head]).count(), graphemes(&PATH[e.tail..]).count());
    assert!(head.abs_diff(tail) <= 1, "both ends keep half: {shown}");
    let el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t")).unwrap();
    assert_eq!(el.text.as_deref(), Some(PATH), "tools and accessibility read the whole path");

    rt.set_viewport((320.0, 40.0), 2.0);
    rt.frame(0.1);
    let (wider, _) = drawn(&rt);
    assert!(fits(&rt) && wider.len() > shown.len(), "a wider box keeps more: {wider}");

    rt.set_viewport((900.0, 40.0), 2.0);
    rt.frame(0.2);
    assert_eq!(drawn(&rt), (PATH.to_owned(), None), "room for it all: no cut");

    rt.set_viewport((200.0, 40.0), 2.0);
    rt.frame(0.3);
    assert_eq!(drawn(&rt).0, shown, "narrowing again cuts as before");
}

#[test]
fn head_truncation_keeps_the_end() {
    let rt = runtime(PATH, true, 160.0);
    let (shown, e) = drawn(&rt);
    assert_eq!(e.map(|e| e.head), Some(0));
    assert!(fits(&rt) && shown.starts_with('…') && shown.ends_with("appearance_panel.rs"), "{shown}");
}

#[test]
fn cuts_fall_between_graphemes() {
    const MIXED: &str = "👩‍👩‍👧‍👦 cafe\u{301} שלום עולם 🇯🇵 नमस्ते e\u{301}e\u{301}e\u{301} 👩‍👩‍👧‍👦 done";
    let mut rt = runtime(MIXED, false, 60.0);
    let bounds: Vec<usize> = grapheme_indices(MIXED).map(|(i, _)| i).chain([MIXED.len()]).collect();
    let mut cuts = 0;
    for w in (60..400).step_by(7) {
        rt.set_viewport((w as f32, 40.0), 2.0);
        rt.frame(1.0);
        let (shown, e) = drawn(&rt);
        let Some(e) = e else { continue };
        cuts += 1;
        assert!(fits(&rt), "{w}: {shown}");
        assert!(bounds.contains(&e.head) && bounds.contains(&e.tail), "{w}: {e:?} splits a grapheme: {shown}");
    }
    assert!(cuts > 10, "most widths cut: {cuts}");
}

#[test]
fn copying_a_cut_text_copies_all_of_it() {
    let mut rt = runtime(PATH, false, 200.0);
    let r = rt.core().node_target(node_idx(&rt));
    let (y, left, right) = ((r[1] + r[3]) / 2.0, r[0] + 0.5, r[2] - 0.5);

    // A drag across the ellipsis selects what it hides too.
    rt.pointer_move(left, y);
    rt.pointer_down(left, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(right, y);
    rt.frame(2.0 / 60.0);
    rt.pointer_up(right, y);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(PATH));

    // So does Select All.
    rt.pointer_move(left + 20.0, y);
    rt.pointer_down(left + 20.0, y);
    rt.pointer_up(left + 20.0, y);
    rt.frame(1.0);
    rt.key(KeyEvent { key: Key::Command('a'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.1);
    assert_eq!(rt.selected_text().as_deref(), Some(PATH));
}

/// Instances filled with the code span's pill colour.
fn pills(rt: &Runtime<S>) -> usize {
    let want = pill().premul(1.0);
    rt.instances.iter().filter(|i| i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)).count()
}

#[test]
fn a_cut_hides_the_spans_and_links_inside_it() {
    // A link that is also an inline-code span, at the end, in the middle and at the start.
    let cases = [
        ("See the docs", Elide::End, (8, 12)),
        ("Open the config file in your editor today", Elide::Middle, (9, 15)),
        ("docs are here for you to read", Elide::Head, (0, 4)),
    ];
    for (content, elide, (a, b)) in cases {
        let mut rt = cut_at(content, elide, Some((a, b)), 20.0);
        let mut hidden = 0;
        for w in (20..300).step_by(3) {
            rt.set_viewport((w as f32, 40.0), 2.0);
            rt.frame(1.0);
            let (shown, e) = drawn(&rt);
            let gone = e.is_some_and(|e| a >= e.head && b <= e.tail);
            hidden += usize::from(gone);
            let link = rt.elements().iter().any(|e| e.path.ends_with("#link-0"));
            assert_eq!(link, !gone, "{w}: {shown}: the link is pressable only while it shows");
            assert_eq!(pills(&rt) > 0, !gone, "{w}: {shown}: the code pill draws only while it shows");
        }
        assert!(hidden > 0, "{content}: some width hides the link");
    }
}

#[test]
fn trimming_spaces_keeps_graphemes_whole() {
    // A space that begins a grapheme (before a combining accent) or ends one (after a
    // prepended mark) stays with it rather than being trimmed off beside the ellipsis.
    const SPACED: &str = "ab\u{600} cd \u{301}ef gh \u{301}ij";
    let bounds: Vec<usize> = grapheme_indices(SPACED).map(|(i, _)| i).chain([SPACED.len()]).collect();
    for elide in [Elide::End, Elide::Middle, Elide::Head] {
        let mut rt = cut_at(SPACED, elide, None, 10.0);
        for w in 10..140 {
            rt.set_viewport((w as f32, 40.0), 2.0);
            rt.frame(1.0);
            let (shown, e) = drawn(&rt);
            let Some(e) = e else { continue };
            assert!(bounds.contains(&e.head) && bounds.contains(&e.tail), "{elide:?} {w}: {shown:?}");
        }
    }
}

#[test]
fn elision_maps_ranges_across_the_cut() {
    // "abcdefgh" drawn "ab…gh".
    let e = Elision::new(2, 6, Elision::ELLIPSIS.len());
    assert_eq!(e.content(0), 0);
    assert_eq!(e.content(2), 2, "before the ellipsis");
    assert_eq!(e.content(5), 6, "after it: where the hidden middle ends");
    assert_eq!(e.content(7), 8);

    // Selections reaching into the cut highlight the ellipsis.
    assert_eq!(e.range(1, 4), (1, 5));
    assert_eq!(e.range(3, 8), (2, 7));
    assert_eq!(e.range(6, 8), (5, 7));

    // Links: hidden ones are empty, edges clamp, and only one showing on both sides takes "…".
    let empty = |(a, b): (usize, usize)| a == b;
    assert!(empty(e.mark(3, 5, true)) && empty(e.mark(2, 6, true)));
    assert_eq!(e.mark(1, 4, true), (1, 2));
    assert_eq!(e.mark(4, 8, true), (5, 7));
    assert_eq!(e.mark(1, 7, true), (1, 6));
    assert_eq!((e.mark(0, 2, true), e.mark(6, 8, true)), ((0, 2), (5, 7)));

    // Spans: also hidden when wholly cut, but "…" takes the style of the text it replaces
    // when that span shows beside it.
    assert!(empty(e.mark(3, 5, false)) && empty(e.mark(2, 6, false)));
    assert_eq!(e.mark(1, 4, false), (1, 5));
    assert_eq!(e.mark(2, 8, false), (2, 7));
    assert_eq!(e.mark(4, 8, false), (5, 7), "starting after the cut's first byte: not the ellipsis");
    assert_eq!(e.mark(1, 7, false), (1, 6));
}

#[test]
fn elision_cache_reuses_cut_evicts_superseded_and_bypasses_secure() {
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn view(s: &String, _: &mut Cx<String>) -> El {
        col().w_full().child(crate::text(s.as_str()).key("t").font(style()).truncate_middle())
    }
    let mut rt = Runtime::new(PATH.to_owned(), view, (140.0, 40.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let cut0 = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap().elided;
    assert!(cut0.is_some());
    assert_eq!(rt.text.cached_elision_count(), 1);
    let shaped_before = rt.text.shaped;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.text.shaped, shaped_before, "repeat commit reuses cached truncated cut");
    assert_eq!(rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap().elided, cut0);

    // Editing the string supersedes the old shaping and drops its cached cut on end_commit.
    rt.update(|s, _| s.push_str("/extra_leaf_module.rs"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.text.cached_elision_count(), 1, "superseded cut is replaced rather than accumulating");

    // Redacted (`secure`) text never enters the elision cache.
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn secure_view(s: &String, _: &mut Cx<String>) -> El {
        col().w_full().child(crate::text(s.as_str()).key("t").font(style()).secure().revealed(true).truncate())
    }
    let mut sec = Runtime::new(PATH.to_owned(), secure_view, (140.0, 40.0), Env::new(true, 2.0));
    sec.frame(0.0);
    assert!(sec.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap().elided.is_some());
    assert_eq!(sec.text.cached_elision_count(), 0, "redacted text bypasses elision cache");
}

#[test]
fn narrow_truncated_text_clips_to_box_and_draws_nothing_at_zero_width() {
    use crate::row;

    type RowState = (&'static str, Elide, f32, bool);
    fn row_view(s: &RowState, _: &mut Cx<RowState>) -> El {
        let spans = if s.3 { vec![Span { bg: Some(pill()), underline: Some(pill()), ..Span::new(0, s.0.len()) }] } else { Vec::new() };
        let t = rich(s.0, spans).key("t").font(style()).w(s.2);
        let t = match s.1 { Elide::End => t.truncate(), Elide::Middle => t.truncate_middle(), Elide::Head => t.truncate_head() };
        row().w(200.0).child(crate::el().w(10.0).h(16.0)).child(t)
    }

    let scale = 2.0;
    for elide in [Elide::End, Elide::Middle, Elide::Head] {
        // Zero-width box: draws no glyphs or decorations, keeps full a11y text.
        let mut zero = Runtime::new(("Hello world", elide, 0.0, true), row_view, (200.0, 40.0), Env::new(true, scale));
        zero.frame(0.0);
        let glyphs = zero.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
        assert_eq!(glyphs, 0, "{elide:?}: zero-width truncated text must draw no glyphs");
        let want_pill = pill().premul(1.0);
        let deco = zero.instances.iter().filter(|i| i.fill.iter().zip(want_pill).all(|(a, b)| (a - b).abs() < 1e-3)).count();
        assert_eq!(deco, 0, "{elide:?}: zero-width truncated text must draw no span decorations");
        let el = zero.elements().into_iter().find(|e| e.key.as_deref() == Some("t")).unwrap();
        assert_eq!(el.text.as_deref(), Some("Hello world"));

        // Box narrower than the ellipsis (5 pt < ~11 pt): every glyph and decoration clips to the box.
        let mut narrow = Runtime::new(("Hello world", elide, 5.0, true), row_view, (200.0, 40.0), Env::new(true, scale));
        narrow.frame(0.0);
        let nt = narrow.core().node_target(node_idx(&narrow));
        let (x0, x1) = (nt[0] * scale, nt[2] * scale);
        let glyph_list: Vec<_> = narrow.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
        assert!(!glyph_list.is_empty(), "{elide:?}: 5 pt box should paint clipped content");
        for g in &glyph_list {
            assert!(g.clip[0] >= x0 - 0.5 && g.clip[2] <= x1 + 0.5,
                "{elide:?}: glyph clip {:?} overflows box [{x0}, {x1}]", g.clip);
        }
        for d in narrow.instances.iter().filter(|i| i.fill.iter().zip(want_pill).all(|(a, b)| (a - b).abs() < 1e-3)) {
            assert!(d.clip[0] >= x0 - 0.5 && d.clip[2] <= x1 + 0.5,
                "{elide:?}: decoration clip {:?} overflows box [{x0}, {x1}]", d.clip);
        }
    }

    // End truncation keeps the first grapheme clipped rather than replacing it with "…" (CSS Overflow 3 / Blink).
    let mut end_narrow = Runtime::new(("Hello world", Elide::End, 5.0, false), row_view, (200.0, 40.0), Env::new(true, scale));
    end_narrow.frame(0.0);
    let n = end_narrow.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e = n.elided.expect("overflowing multi-grapheme text is elided");
    assert_eq!(e.head, 1, "first grapheme 'H' is kept before the ellipsis");
    assert_eq!(e.tail, "Hello world".len());

    // Single grapheme narrower than its own width stays un-ellipsized and clipped to the box.
    let mut single = Runtime::new(("W", Elide::End, 4.0, false), row_view, (200.0, 40.0), Env::new(true, scale));
    single.frame(0.0);
    let n = single.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
    assert!(n.elided.is_none(), "single grapheme is clipped rather than replaced by an ellipsis");
    assert!(n.text_cut(single.geom(), scale), "clipped single grapheme still counts as truncated for tooltips");
    let nt = single.core().node_target(node_idx(&single));
    let (x0, x1) = (nt[0] * scale, nt[2] * scale);
    let glyphs: Vec<_> = single.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).collect();
    assert!(!glyphs.is_empty());
    for g in glyphs {
        assert!(g.clip[0] >= x0 - 0.5 && g.clip[2] <= x1 + 0.5, "single glyph clip {:?} overflows [{x0}, {x1}]", g.clip);
    }
}

#[test]
fn shrink_preserves_explicit_min_w_in_either_order_and_leaves_min_h_alone() {
    use crate::{el, row};

    assert_eq!(std::mem::size_of::<rune_layout::CompactStyle>(), 48, "CompactStyle keeps its 48-byte size");

    fn row_widths(row_w: f32) -> [f32; 5] {
        let mut rt = Runtime::new(
            row_w,
            |&w: &f32, _: &mut Cx<f32>| {
                col().size(400.0, 400.0)
                    .child(row().w(w).child(el().key("min_then_shrink").w(300.0).h(20.0).min_w(160.0).shrink()))
                    .child(row().w(w).child(el().key("shrink_then_min").w(300.0).h(20.0).shrink().min_w(160.0)))
                    .child(row().w(w).child(el().key("shrink_auto").h(20.0).shrink().child(el().w(300.0).h(20.0))))
                    .child(row().w(w).child(el().key("override_zero").w(300.0).h(20.0).min_w(160.0).shrink().min_w(0.0)))
                    .child(row().w(w).child({
                        let mut e = el().key("in_place").w(300.0).h(20.0);
                        e.set_min_w(160.0);
                        e.set_shrink();
                        e
                    }))
            },
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let w_of = |k: &str| rt.presented(k).expect(k).0[2];
        [
            w_of("min_then_shrink"),
            w_of("shrink_then_min"),
            w_of("shrink_auto"),
            w_of("override_zero"),
            w_of("in_place"),
        ]
    }

    // In a 100 pt row: both orders stop at 160 pt; auto min_w and explicit min_w(0.0) shrink to 100 pt.
    let tight = row_widths(100.0);
    assert_eq!(tight, [160.0, 160.0, 100.0, 100.0, 160.0], "100 pt row: {tight:?}");

    // In a 200 pt row: 300 pt items with min_w(160) shrink to 200 pt in both orders.
    let medium = row_widths(200.0);
    assert_eq!(medium, [200.0, 200.0, 200.0, 200.0, 200.0], "200 pt row: {medium:?}");

    // min_h is untouched by shrink: vertical columns still need explicit .min_h(0.0), and explicit min_h stays.
    let mut rt_h = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            row().size(400.0, 200.0)
                .child(col().w(100.0).h(100.0).child(col().key("no_min_h").shrink().child(el().w(40.0).h(300.0))))
                .child(col().w(100.0).h(100.0).child(col().key("zero_min_h").shrink().min_h(0.0).child(el().w(40.0).h(300.0))))
                .child(col().w(100.0).h(100.0).child(col().key("kept_min_h").min_h(160.0).shrink().child(el().w(40.0).h(300.0))))
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_h.frame(0.0);
    assert_eq!(rt_h.presented("no_min_h").unwrap().0[3], 300.0, "shrink leaves auto min_h alone");
    assert_eq!(rt_h.presented("zero_min_h").unwrap().0[3], 100.0, "explicit min_h(0.0) allows vertical shrink");
    assert_eq!(rt_h.presented("kept_min_h").unwrap().0[3], 160.0, "explicit min_h is preserved");
}

#[test]
fn single_line_truncation_preserves_explicit_min_w_in_either_order() {
    use crate::row;

    const LONG: &str = "A very long single-line label that exceeds three hundred points when laid out at fourteen points";

    #[derive(Clone, Copy)]
    enum Kind { End, SetEnd, Middle, Head, Fade, FadeWidth }

    fn apply(t: El, kind: Kind) -> El {
        match kind {
            Kind::End => t.truncate(),
            Kind::SetEnd => {
                let mut t = t;
                t.set_truncate();
                t
            }
            Kind::Middle => t.truncate_middle(),
            Kind::Head => t.truncate_head(),
            Kind::Fade => t.truncate_fade(),
            Kind::FadeWidth => t.truncate_fade_width(2.0),
        }
    }

    for kind in [Kind::End, Kind::SetEnd, Kind::Middle, Kind::Head, Kind::Fade, Kind::FadeWidth] {
        for (row_w, want_min) in [(100.0_f32, 160.0_f32), (200.0_f32, 200.0_f32)] {
            let mut rt = Runtime::new(
                (row_w, kind),
                |&(w, k): &(f32, Kind), _: &mut Cx<(f32, Kind)>| {
                    let mk = |key: &'static str| crate::text(LONG).key(key).font(style());
                    col().size(500.0, 200.0)
                        .child(row().w(w).child(apply(mk("min_first").min_w(160.0), k)))
                        .child(row().w(w).child(apply(mk("trunc_first"), k).min_w(160.0)))
                        .child(row().w(w).child(apply(mk("auto_min"), k)))
                        .child(row().w(w).child(apply(mk("override_zero").min_w(160.0), k).min_w(0.0)))
                },
                (500.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let w_of = |key: &str| rt.presented(key).expect(key).0[2];
            assert_eq!(w_of("min_first"), want_min, "row_w={row_w}: min_w then truncate");
            assert_eq!(w_of("trunc_first"), want_min, "row_w={row_w}: truncate then min_w");
            assert_eq!(w_of("auto_min"), row_w, "row_w={row_w}: auto min_w still shrinks to row");
            assert_eq!(w_of("override_zero"), row_w, "row_w={row_w}: trailing min_w(0.0) overrides earlier min_w");
        }
    }
}

#[test]
fn shrink_by_distributes_overflow_by_weighted_factor() {
    use crate::{el, row};

    assert_eq!(std::mem::size_of::<rune_layout::CompactStyle>(), 48, "CompactStyle keeps its 48-byte size");

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(400.0, 200.0)
                // 1.0 vs 3.0 on equal 200 pt children in a 200 pt row (200 pt overflow -> 50 vs 150 pt loss).
                .child(
                    row().w(200.0)
                        .child(el().key("ratio_1").w(200.0).h(20.0).shrink())
                        .child(el().key("ratio_3").w(200.0).h(20.0).shrink_by(3.0)),
                )
                // In-place `set_shrink_by` matches `shrink_by`.
                .child(
                    row().w(200.0)
                        .child(el().key("inplace_1").w(200.0).h(20.0).shrink_by(1.0))
                        .child({
                            let mut e = el().key("inplace_3").w(200.0).h(20.0);
                            e.set_shrink_by(3.0);
                            e
                        }),
                )
                // Non-bf16 small factor (cold CompactStyle path): 1.0 vs 0.05 on equal 200 pt children
                // in a 295 pt row (105 pt overflow -> 200:10 weights -> 100 pt vs 5 pt loss).
                .child(
                    row().w(295.0)
                        .child(el().key("crumb_early").w(200.0).h(20.0).shrink())
                        .child(el().key("crumb_last").w(200.0).h(20.0).shrink_by(0.05)),
                )
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let w = |k: &str| rt.presented(k).expect(k).0[2];

    assert!((w("ratio_1") - 150.0).abs() < 0.5, "1:3 ratio steady child: got {}", w("ratio_1"));
    assert!((w("ratio_3") - 50.0).abs() < 0.5, "1:3 ratio yielding child: got {}", w("ratio_3"));
    assert!((w("inplace_1") - 150.0).abs() < 0.5, "in-place 1:3 steady child: got {}", w("inplace_1"));
    assert!((w("inplace_3") - 50.0).abs() < 0.5, "in-place 1:3 yielding child: got {}", w("inplace_3"));
    assert!((w("crumb_early") - 100.0).abs() < 0.5, "1.0 vs 0.05 earlier crumb: got {}", w("crumb_early"));
    assert!((w("crumb_last") - 195.0).abs() < 0.5, "1.0 vs 0.05 last crumb: got {}", w("crumb_last"));
}

#[test]
fn shrink_by_zero_negative_and_non_finite_clamp_to_zero_without_shrinking() {
    use crate::{el, row};

    // Fresh `shrink_by(0.0)` and invalid inputs clamp to `0.0` and leave `min-width` automatic.
    for bad in [0.0_f32, -0.0, -3.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let e = el().w(200.0).shrink_by(bad);
        assert_eq!(e.style.flex_shrink(), 0.0, "input {bad:?} must clamp flex_shrink to 0.0");
        assert!(e.style.min_size().width.is_auto(), "input {bad:?} must leave auto min_w untouched");
    }

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(400.0, 300.0)
                .child(row().w(100.0).child(el().key("zero").w(200.0).h(20.0).shrink_by(0.0)))
                .child(row().w(100.0).child(el().key("neg").w(200.0).h(20.0).shrink_by(-2.5)))
                .child(row().w(100.0).child(el().key("nan").w(200.0).h(20.0).shrink_by(f32::NAN)))
                .child(row().w(100.0).child(el().key("pos_inf").w(200.0).h(20.0).shrink_by(f32::INFINITY)))
                .child(row().w(100.0).child(el().key("neg_inf").w(200.0).h(20.0).shrink_by(f32::NEG_INFINITY)))
                // Disabling shrinking after `.shrink()` restores non-shrinking layout.
                .child(row().w(100.0).child(el().key("disable").w(200.0).h(20.0).shrink().shrink_by(0.0)))
                // Paired with a shrinking sibling: only the positive sibling yields space.
                .child(
                    row().w(250.0)
                        .child(el().key("fixed_bad").w(200.0).h(20.0).shrink_by(f32::NAN))
                        .child(el().key("sibling").w(200.0).h(20.0).shrink()),
                )
        },
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for key in ["zero", "neg", "nan", "pos_inf", "neg_inf", "disable"] {
        let rect = rt.presented(key).expect(key).0;
        assert!(rect.iter().all(|v| v.is_finite()), "{key}: rect must stay finite: {rect:?}");
        assert_eq!(rect[2], 200.0, "{key}: clamped shrink_by must not shrink");
    }
    assert_eq!(rt.presented("fixed_bad").unwrap().0[2], 200.0, "NaN shrink_by keeps full width");
    assert_eq!(rt.presented("sibling").unwrap().0[2], 50.0, "shrinking sibling absorbs all overflow");
}

#[test]
fn shrink_by_preserves_min_w_leaves_min_h_and_composes_with_truncate_in_either_order() {
    use crate::{el, row};

    const CRUMB_A: &str = "workspace-root-directory-name";
    const CRUMB_B: &str = "currently-opened-folder-name";

    // Single-line truncation variants must preserve an earlier positive `shrink_by` factor.
    assert_eq!(crate::text(CRUMB_B).shrink_by(0.05).truncate().style.flex_shrink(), 0.05);
    assert_eq!(crate::text(CRUMB_B).shrink_by(0.05).truncate_middle().style.flex_shrink(), 0.05);
    assert_eq!(crate::text(CRUMB_B).shrink_by(0.05).truncate_head().style.flex_shrink(), 0.05);
    assert_eq!(crate::text(CRUMB_B).shrink_by(0.05).truncate_fade().style.flex_shrink(), 0.05);

    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(400.0, 320.0)
                // Explicit min_w preserved in either order with shrink_by; auto min_w lowered to 0.
                .child(row().w(100.0).child(el().key("min_first").w(300.0).h(20.0).min_w(160.0).shrink_by(2.0)))
                .child(row().w(100.0).child(el().key("shrink_first").w(300.0).h(20.0).shrink_by(2.0).min_w(160.0)))
                .child(row().w(100.0).child(el().key("auto_min").h(20.0).shrink_by(2.0).child(el().w(300.0).h(20.0))))
                // CSS Flexbox §9.7: when the sum of flex-shrink factors is < 1.0, only that
                // fraction of the overflow is absorbed (300 - 0.5 * 200 = 200).
                .child(row().w(100.0).child(el().key("sub_unit").w(300.0).h(20.0).shrink_by(0.5)))
                // min_h left untouched in a column, matching shrink().
                .child(col().w(100.0).h(100.0).child(col().key("no_min_h").shrink_by(2.0).child(el().w(40.0).h(300.0))))
                // Breadcrumb row: truncate().shrink_by(0.05) and shrink_by(0.05).truncate() match.
                .child(
                    row().w(240.0)
                        .child(crate::text(CRUMB_A).key("t_first_a").font(style()).truncate())
                        .child(crate::text(CRUMB_B).key("t_first_b").font(style()).truncate().shrink_by(0.05)),
                )
                .child(
                    row().w(240.0)
                        .child(crate::text(CRUMB_A).key("s_first_a").font(style()).truncate())
                        .child(crate::text(CRUMB_B).key("s_first_b").font(style()).shrink_by(0.05).truncate()),
                )
                // Even narrower than the last crumb alone: giving earlier crumbs a higher factor
                // (20.0 vs 1.0) keeps sum(unfrozen) >= 1.0 after earlier crumbs hit 0, so the last
                // crumb shrinks all the way to fit 90 pt with ellipsis.
                .child(
                    row().w(90.0)
                        .child(crate::text(CRUMB_A).key("narrow_a").font(style()).shrink_by(20.0).truncate())
                        .child(crate::text(CRUMB_B).key("narrow_b").font(style()).truncate()),
                )
        },
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let w = |k: &str| rt.presented(k).expect(k).0[2];

    assert_eq!(w("min_first"), 160.0);
    assert_eq!(w("shrink_first"), 160.0);
    assert_eq!(w("auto_min"), 100.0);
    assert_eq!(w("sub_unit"), 200.0, "sub-unit flex-shrink absorbs its fraction of overflow");
    assert_eq!(rt.presented("no_min_h").unwrap().0[3], 300.0, "shrink_by leaves auto min_h alone");

    // In both call orders, the 0.05 last crumb stays much wider than the 1.0 earlier crumb.
    assert!(w("t_first_b") > w("t_first_a") * 2.0, "truncate().shrink_by(0.05): a={} b={}", w("t_first_a"), w("t_first_b"));
    assert_eq!(w("s_first_a"), w("t_first_a"), "shrink_by().truncate() matches truncate().shrink_by() (earlier)");
    assert_eq!(w("s_first_b"), w("t_first_b"), "shrink_by().truncate() matches truncate().shrink_by() (last)");

    // When the row is narrower than the last crumb itself, both fit within 90 pt without clipping off the edge.
    assert!(
        w("narrow_a") + w("narrow_b") <= 90.5 && w("narrow_b") <= 90.5 && w("narrow_b") > w("narrow_a"),
        "narrow breadcrumb shrinks last crumb inside 90 pt row: a={} b={}",
        w("narrow_a"),
        w("narrow_b"),
    );
}
#[test]
fn truncate_middle_with_preserves_tail_graphemes_and_custom_ellipsis() {
    use crate::MiddleTruncate;

    const FILE: &str = "quarterly_financial_report_v3.pdf";
    let opts = MiddleTruncate::tail(7).ellipsis("...");
    let full_w = crate::text::advance(FILE, style());
    let tail_w = crate::text::advance("..._v3.pdf", style());
    let mid_w = (tail_w + full_w) * 0.5;

    let mut rt = Runtime::new(
        opts.clone(),
        |o: &MiddleTruncate, _: &mut Cx<MiddleTruncate>| {
            col().w_full().child(crate::text(FILE).key("t").font(style()).truncate_middle_with(o.clone()))
        },
        (mid_w, 40.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    fn find(rt: &Runtime<MiddleTruncate>) -> &Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap()
    }

    let n = find(&rt);
    let e = n.elided.expect("file overflows mid_w");
    assert_eq!(e.ellipsis_len, 3);
    assert_eq!(&FILE[e.tail..], "_v3.pdf");
    assert!(e.head > 0 && e.head < e.tail, "expected non-empty prefix: {e:?}");
    let lw = n.text_layout().and_then(crate::text::TextLayout::single).unwrap().full_width();
    let nt = rt.core().node_target(node_idx(&rt));
    assert!(lw <= (nt[2] - nt[0]) * 2.0 + 0.5, "drawn width {lw} overflows box");
    let a11y_el = rt.elements().into_iter().find(|el| el.key.as_deref() == Some("t")).unwrap();
    assert_eq!(a11y_el.text.as_deref(), Some(FILE), "accessibility keeps full original string");

    // Wide enough for the full string -> no elision.
    rt.set_viewport((full_w + 60.0, 40.0), 2.0);
    rt.frame(0.1);
    assert!(find(&rt).elided.is_none());

    // Narrower than `ellipsis + tail` -> falls back cleanly to standard end truncation.
    let ell_w = crate::text::advance("...", style());
    let fallback_w = ell_w + (tail_w - ell_w) * 0.55;
    rt.set_viewport((fallback_w, 40.0), 2.0);
    rt.frame(0.2);
    let fe = find(&rt).elided.expect("narrow box elides via end fallback");
    assert_eq!(fe.tail, FILE.len(), "fallback must drop suffix (end truncation)");
    assert_eq!(fe.ellipsis_len, 3);
    assert!(fe.head > 0 && fe.head < FILE.len());

    // Very narrow box (< ellipsis width) keeps first grapheme clipped, matching El::truncate.
    rt.set_viewport((5.0, 40.0), 2.0);
    rt.frame(0.3);
    let te = find(&rt).elided.expect("5 pt box elides");
    assert_eq!(te.head, 1);
    assert_eq!(te.tail, FILE.len());

    // Zero-width box paints no glyphs and keeps full accessibility text.
    rt.set_viewport((0.0, 40.0), 2.0);
    rt.frame(0.4);
    let glyphs = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Glyph)).count();
    assert_eq!(glyphs, 0);
    let a11y_zero = rt.elements().into_iter().find(|el| el.key.as_deref() == Some("t")).unwrap();
    assert_eq!(a11y_zero.text.as_deref(), Some(FILE));
}

#[test]
fn truncate_middle_with_tail_longer_than_string_and_zero_tail() {
    use crate::MiddleTruncate;

    const SHORT: &str = "report.pdf";
    let full_w = crate::text::advance(SHORT, style());

    for tail_g in [0usize, SHORT.len(), SHORT.len() + 40, usize::MAX] {
        let mut rt = Runtime::new(
            tail_g,
            |&tg, _| {
                col().w_full().child(
                    crate::text(SHORT)
                        .key("t")
                        .font(style())
                        .truncate_middle_with(MiddleTruncate::tail(tg).ellipsis("...")),
                )
            },
            (full_w + 40.0, 40.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
        assert!(n.elided.is_none(), "tail_g={tail_g}: should fit uncut");

        rt.set_viewport((full_w * 0.65, 40.0), 2.0);
        rt.frame(0.1);
        let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
        let e = n.elided.expect("overflowing text must truncate");
        assert_eq!(e.tail, SHORT.len(), "tail_g={tail_g}: expected end-truncation fallback");
        assert_eq!(e.ellipsis_len, 3);
        assert!(e.head > 0 && e.head < SHORT.len(), "tail_g={tail_g}: {e:?}");
    }

    // Single grapheme with zero tail stays clipped rather than replaced by an ellipsis.
    let mut single = Runtime::new(
        (),
        |_, _| {
            col().w_full().child(
                crate::text("W")
                    .key("w")
                    .w(4.0)
                    .font(style())
                    .truncate_middle_with(MiddleTruncate::tail(0).ellipsis("...")),
            )
        },
        (100.0, 40.0),
        Env::new(true, 2.0),
    );
    single.frame(0.0);
    let wn = single.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("w")).unwrap();
    assert!(wn.elided.is_none());
    assert!(wn.text_cut(single.geom(), 2.0));
}

#[test]
fn truncate_middle_with_utf8_cjk_emoji_and_copy_across_custom_ellipsis() {
    use crate::MiddleTruncate;

    const MIXED: &str = "👩‍👩‍👧‍👦 cafe\u{301} 東京大阪 שלום 🇯🇵 नमस्ते_第3版.pdf";
    const ELL: &str = " ⋯ ";
    assert_eq!(ELL.len(), 5);
    let bounds: Vec<usize> = grapheme_indices(MIXED).map(|(i, _)| i).chain([MIXED.len()]).collect();
    let full_w = crate::text::advance(MIXED, style());
    let tail_w = crate::text::advance(&format!("{ELL}_第3版.pdf"), style());
    let mid_w = (tail_w + full_w) * 0.55;

    let mut rt = Runtime::new(
        (),
        |_, _| {
            col().w_full().child(
                crate::text(MIXED)
                    .key("t")
                    .font(style())
                    .selectable(true)
                    .truncate_middle_with(MiddleTruncate::tail(8).ellipsis(ELL)),
            )
        },
        (mid_w, 40.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
    let e = n.elided.expect("mixed string elides");
    assert_eq!(e.ellipsis_len, ELL.len());
    assert_eq!(&MIXED[e.tail..], "_第3版.pdf");
    assert!(bounds.contains(&e.head) && bounds.contains(&e.tail), "split grapheme: {e:?}");

    // Drag across the 5-byte custom ellipsis copies the full original string.
    let r = rt.core().node_target(node_idx(&rt));
    let (y, left, right) = ((r[1] + r[3]) / 2.0, r[0] + 0.5, r[2] - 0.5);
    rt.pointer_move(left, y);
    rt.pointer_down(left, y);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(right, y);
    rt.frame(2.0 / 60.0);
    rt.pointer_up(right, y);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.selected_text().as_deref(), Some(MIXED));

    // Empty custom ellipsis (0 bytes) also respects grapheme boundaries across widths.
    let mut empty_rt = Runtime::new(
        (),
        |_, _| {
            col().w_full().child(
                crate::text(MIXED)
                    .key("t")
                    .font(style())
                    .truncate_middle_with(MiddleTruncate::tail(8).ellipsis("")),
            )
        },
        (mid_w, 40.0),
        Env::new(true, 2.0),
    );
    for w in (30..=(full_w as usize)).step_by(23) {
        empty_rt.set_viewport((w as f32, 40.0), 2.0);
        empty_rt.frame(1.0);
        let en = empty_rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("t")).unwrap();
        if let Some(ee) = en.elided {
            assert_eq!(ee.ellipsis_len, 0);
            assert!(bounds.contains(&ee.head) && bounds.contains(&ee.tail), "w={w}: {ee:?}");
        }
    }
}

#[test]
fn truncate_middle_with_cold_alloc_cache_isolation_links_and_max_lines() {
    use crate::{MiddleTruncate, TextEdit, text_input};

    // Default MiddleTruncate matches truncate_middle without allocating TextCold.
    let default_el = crate::text(PATH).truncate_middle_with(MiddleTruncate::default());
    assert!(default_el.text.as_ref().unwrap().cold.get().is_none());

    // Calling truncate_middle / truncate clears any prior custom middle_truncate options.
    let cleared = crate::text(PATH)
        .truncate_middle_with(MiddleTruncate::tail(5).ellipsis("..."))
        .truncate_middle();
    assert!(cleared.text.as_ref().unwrap().cold.middle_truncate.is_none());

    // Preserves explicit min_w and sub-unit flex_shrink; text_input ignores it.
    let constrained = crate::text(PATH)
        .min_w(80.0)
        .shrink_by(0.1)
        .truncate_middle_with(MiddleTruncate::tail(6).ellipsis("..."));
    assert_eq!(constrained.style.flex_shrink(), 0.1);
    assert!(!constrained.style.min_size().width.is_auto());

    let edit = TextEdit::new(PATH.to_owned());
    let inp = text_input(&edit, style()).truncate_middle_with(MiddleTruncate::tail(6).ellipsis("..."));
    let inp_t = inp.text.as_ref().unwrap();
    assert!(!inp_t.truncate && inp_t.elide() == Elide::End && inp_t.cold.middle_truncate.is_none());

    // Identical content + width with distinct options get distinct elision cache entries, and
    // mutating options invalidates keep_epoch and updates the cut.
    const FILE: &str = "quarterly_financial_report_revised_final_v3.pdf";
    let mut rt = Runtime::new(
        MiddleTruncate::tail(4).ellipsis("…"),
        |opt: &MiddleTruncate, _| {
            let link_start = FILE.len() - 4;
            let spans = vec![Span { mono: true, bg: Some(pill()), ..Span::new(link_start, FILE.len()) }];
            col()
                .w(180.0)
                .child(crate::text(FILE).key("a").font(style()).truncate_middle_with(opt.clone()))
                .child(
                    rich(FILE, spans)
                        .key("b")
                        .font(style())
                        .link(Link::new(link_start..FILE.len(), "ext"))
                        .on_link(|_: &mut MiddleTruncate, _, _| {})
                        .truncate_middle_with(MiddleTruncate::tail(10).ellipsis(" ⋯ ")),
                )
                .child(
                    crate::text(FILE)
                        .key("clamp_after")
                        .w(120.0)
                        .font(style())
                        .max_lines(2)
                        .elide_middle_with(MiddleTruncate::tail(7).ellipsis("...")),
                )
                .child(
                    crate::text(FILE)
                        .key("clamp_before")
                        .w(120.0)
                        .font(style())
                        .elide_middle_with(MiddleTruncate::tail(7).ellipsis("..."))
                        .max_lines(2),
                )
        },
        (240.0, 160.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    fn node_by<'a>(rt: &'a Runtime<MiddleTruncate>, k: &str) -> &'a Node {
        rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap()
    }
    let ea0 = node_by(&rt, "a").elided.expect("a elides");
    let eb = node_by(&rt, "b").elided.expect("b elides");
    assert_eq!(&FILE[ea0.tail..], ".pdf");
    assert_eq!(ea0.ellipsis_len, "…".len());
    assert_eq!(&FILE[eb.tail..], "nal_v3.pdf");
    assert_eq!(eb.ellipsis_len, " ⋯ ".len());
    assert!(rt.elements().iter().any(|el| el.path.ends_with("#link-0")), "tail link after 5-byte ellipsis stays active");

    // Multi-line elide_middle_with is order-independent and preserves tail with custom ellipsis.
    let ca = node_by(&rt, "clamp_after").elided.expect("clamp_after elides");
    let cb = node_by(&rt, "clamp_before").elided.expect("clamp_before elides");
    assert_eq!(ca, cb);
    assert_eq!(&FILE[ca.tail..], "_v3.pdf");
    assert_eq!(ca.ellipsis_len, 3);
    let ca_lines = node_by(&rt, "clamp_after").text_layout().and_then(crate::text::TextLayout::single).unwrap().len();
    assert!(ca_lines <= 2);

    // Changing MiddleTruncate options on node "a" updates its elided cut and epoch.
    let epoch_before = node_by(&rt, "a").epoch;
    rt.update(|opt, _| *opt = MiddleTruncate::tail(7).ellipsis("..."));
    rt.frame(0.1);
    let ea1 = node_by(&rt, "a").elided.expect("a still elides");
    assert_eq!(&FILE[ea1.tail..], "_v3.pdf");
    assert_eq!(ea1.ellipsis_len, 3);
    assert_ne!(node_by(&rt, "a").epoch, epoch_before);
}

#[test]
fn truncate_middle_with_guards_path_and_element_details_displayed_text() {
    use crate::MiddleTruncateOptions;

    const FILE: &str = "quarterly_financial_report_v3.pdf";
    const SAMPLE_PATH: &str = "src/components/navigation/sidebar/Button.tsx";
    struct GuardState {
        opts: MiddleTruncateOptions,
        tail_w: f32,
        full_w: f32,
    }
    fn view(s: &GuardState, _: &mut Cx<GuardState>) -> El {
        col()
            .w(400.0)
            .child(crate::text(FILE).key("full").w(s.full_w + 40.0).font(style()).truncate_middle_options(s.opts.clone()))
            .child(crate::text(FILE).key("unguarded").w(s.tail_w + 2.0).font(style()).truncate_middle_options(s.opts.clone()))
            .child(crate::text(FILE).key("guarded").w(s.tail_w + 2.0).font(style()).truncate_middle_options(s.opts.clone().min_head_graphemes(1)))
            .child(crate::text(FILE).key("min_w").w(s.tail_w + 12.0).font(style()).truncate_middle_options(s.opts.clone().min_head_width(80.0)))
            .child(crate::text("short.rs").key("min_g").w(20.0).font(style()).truncate_middle_options(MiddleTruncateOptions::new().min_graphemes(12)))
            .child(crate::text(SAMPLE_PATH).key("path").w(crate::text::advance("src/components/…/Button.tsx", style()) + 16.0).font(style()).truncate_middle_options(MiddleTruncateOptions::new().path()))
    }
    let state = GuardState {
        opts: MiddleTruncateOptions::tail(7).ellipsis("..."),
        tail_w: crate::text::advance("..._v3.pdf", style()),
        full_w: crate::text::advance(FILE, style()),
    };
    let mut rt = Runtime::new(state, view, (400.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let els = rt.elements();
    let info = |k: &str| els.iter().find(|e| e.key.as_deref() == Some(k)).unwrap();
    let det = |k: &str| rt.element_details(k).unwrap();
    assert!(rt.element_details("missing").is_none());

    // Unelided text reports identical `text` and `displayed_text`.
    assert_eq!(info("full").text.as_deref(), Some(FILE));
    assert_eq!(det("full").displayed_text(), Some(FILE));

    // Unguarded emits `..._v3.pdf` at `tail_w + 2.0`; min_head_graphemes(1) falls back to end truncation.
    assert_eq!(info("unguarded").text.as_deref(), Some(FILE));
    assert_eq!(det("unguarded").displayed_text(), Some("..._v3.pdf"));
    let guarded_det = det("guarded");
    let guarded_disp = guarded_det.displayed_text().unwrap();
    assert_eq!(info("guarded").text.as_deref(), Some(FILE));
    assert!(guarded_disp.starts_with('q') && guarded_disp.ends_with("..."), "got {guarded_disp:?}");

    // min_head_width(80.0) cannot be satisfied at tail_w + 12.0 -> end truncation fallback.
    let min_w_det = det("min_w");
    let min_w_disp = min_w_det.displayed_text().unwrap();
    assert!(min_w_disp.ends_with("...") && !min_w_disp.ends_with("_v3.pdf"), "got {min_w_disp:?}");

    // min_graphemes(12) leaves 8-grapheme string unelided.
    assert_eq!(det("min_g").displayed_text(), Some("short.rs"));
    let min_g_node = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("min_g")).unwrap();
    assert!(min_g_node.elided.is_none());

    // Path mode keeps trailing segment and snaps prefix to a separator.
    let path_det = det("path");
    let path_disp = path_det.displayed_text().unwrap();
    assert!(path_disp.ends_with("/Button.tsx") && path_disp.contains("/…/"), "got {path_disp:?}");
    assert_eq!(info("path").text.as_deref(), Some(SAMPLE_PATH));
}

#[test]
fn clamped_middle_even_honors_min_head_guards() {
    use crate::MiddleTruncateOptions;

    const BODY: &str = "alpha beta gamma delta epsilon zeta eta theta iota kappa lambda";
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let base = MiddleTruncateOptions::new().ellipsis("...");
        col()
            .w(400.0)
            .child(crate::text(BODY).key("even").w(100.0).font(style()).max_lines(2).elide_middle_options(base.clone()))
            .child(crate::text(BODY).key("min_g").w(100.0).font(style()).max_lines(2).elide_middle_options(base.clone().min_head_graphemes(30)))
            .child(crate::text(BODY).key("min_w").w(100.0).font(style()).max_lines(2).elide_middle_options(base.min_head_width(300.0)))
    }
    let mut rt = Runtime::new((), view, (400.0, 240.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let elided = |k: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap().elided.expect(k);
    assert!(elided("even").tail < BODY.len(), "unguarded balanced clamp keeps a tail");
    assert_eq!(elided("min_g").tail, BODY.len(), "min_head_graphemes falls back to end clamp");
    assert_eq!(elided("min_w").tail, BODY.len(), "min_head_width falls back to end clamp");
}

#[test]
fn middle_truncate_options_retained_bytes_counts_owned_buffers() {
    use crate::MiddleTruncateOptions;

    let bytes = |opts: MiddleTruncateOptions| {
        let e = crate::text("hello").truncate_middle_options(opts);
        let mut seen = Default::default();
        e.text.as_ref().expect("text spec").retained_bytes(&mut seen)
    };
    let borrowed = bytes(MiddleTruncateOptions::new().path().ellipsis("..."));
    let mut seps = String::with_capacity(128);
    seps.push_str("/\\");
    let with_seps = bytes(MiddleTruncateOptions::new().separators(seps).ellipsis("..."));
    assert!(with_seps >= borrowed + 128, "owned separators must be counted: {with_seps} vs {borrowed}");

    let mut seps2 = String::with_capacity(128);
    seps2.push_str("/\\");
    let mut ell = String::with_capacity(256);
    ell.push_str("...");
    let with_both = bytes(MiddleTruncateOptions::new().separators(seps2).ellipsis(ell));
    assert!(
        with_both >= with_seps + 256,
        "owned ellipsis and cloned base buffer must be counted: {with_both} vs {with_seps}"
    );

    let base_borrowed = bytes(MiddleTruncateOptions::new().ellipsis("..."));
    let mut base_ell = String::with_capacity(96);
    base_ell.push_str("...");
    let base_owned = bytes(MiddleTruncateOptions::new().ellipsis(base_ell));
    assert!(base_owned >= base_borrowed + 96, "base owned ellipsis: {base_owned} vs {base_borrowed}");
}
