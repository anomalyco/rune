//! Bit-exact parity and exclusion tests for settled-paragraph `TextQuads` reuse inside an
//! actively revealing text node.

use super::*;
use crate::runtime::motion::reveal_phase::{FadingUnit, RevealPhase};
use crate::{
    Color, Cx, Direction, El, Env, Family, Ime, Link, LinkPaint, PillStyle, RevealUnit, Runtime,
    ScrollFade, ScrollSpec, SelectionStyle, Span, TextEdit, TextHighlight, TextStyle, col, rich,
    text, text_input,
};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn instance_bytes<S>(rt: &Runtime<S>) -> Vec<u8> {
    bytemuck::cast_slice::<Instance, u8>(&rt.instances).to_vec()
}

fn glyph_pages<S>(rt: &Runtime<S>) -> Vec<(u16, usize)> {
    let mut counts: Vec<(u16, usize)> = Vec::new();
    for inst in &rt.instances {
        if inst.params[1] == KIND_GLYPH {
            let page = inst.params[2] as u16;
            match counts.iter_mut().find(|p| p.0 == page) {
                Some(p) => p.1 += 1,
                None => counts.push((page, 1)),
            }
        }
    }
    counts
}

fn node_id_by_key<S>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"))
        .id
}

/// Builds a minimal valid SFNT colour font from bundled IBM Plex Mono where `'X'` (glyph ID 56)
/// paints through `COLR` v0 + `CPAL` v0 (`q.color != 0` -> `KIND_IMAGE`) while other ASCII letters
/// remain monochrome atlas masks (`q.color == 0` -> `KIND_GLYPH`).
fn make_colr_x_font() -> Vec<u8> {
    const BASE: &[u8] = include_bytes!("../../../../../assets/IBMPlexMono-Regular.ttf");
    let num = u16::from_be_bytes([BASE[4], BASE[5]]) as usize;
    let mut tables: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(num + 2);
    for rec in BASE[12..12 + num * 16].as_chunks::<16>().0 {
        let tag: [u8; 4] = rec[0..4].try_into().unwrap();
        let off = u32::from_be_bytes(rec[8..12].try_into().unwrap()) as usize;
        let len = u32::from_be_bytes(rec[12..16].try_into().unwrap()) as usize;
        if !matches!(&tag, b"name" | b"COLR" | b"CPAL") {
            tables.push((tag, BASE[off..off + len].to_vec()));
        }
    }

    let entries = [
        (0x0409u16, 1u16, "RuneRevealTestColr"),
        (0x0409u16, 2u16, "Regular"),
        (0x0409u16, 4u16, "RuneRevealTestColr Regular"),
        (0x0409u16, 6u16, "RuneRevealTestColr-Regular"),
    ];
    let mut str_data = Vec::new();
    let mut records = Vec::with_capacity(entries.len());
    for (lang_id, name_id, val) in entries {
        let offset = str_data.len() as u16;
        for u in val.encode_utf16() {
            str_data.extend_from_slice(&u.to_be_bytes());
        }
        let len = (str_data.len() as u16) - offset;
        records.push((lang_id, name_id, len, offset));
    }
    let storage_off = (6 + records.len() * 12) as u16;
    let mut name = Vec::with_capacity(storage_off as usize + str_data.len());
    name.extend_from_slice(&0u16.to_be_bytes());
    name.extend_from_slice(&(records.len() as u16).to_be_bytes());
    name.extend_from_slice(&storage_off.to_be_bytes());
    for (lang_id, name_id, len, offset) in records {
        name.extend_from_slice(&3u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&lang_id.to_be_bytes());
        name.extend_from_slice(&name_id.to_be_bytes());
        name.extend_from_slice(&len.to_be_bytes());
        name.extend_from_slice(&offset.to_be_bytes());
    }
    name.extend_from_slice(&str_data);

    let mut cpal = Vec::with_capacity(18);
    cpal.extend_from_slice(&0u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&1u16.to_be_bytes());
    cpal.extend_from_slice(&14u32.to_be_bytes());
    cpal.extend_from_slice(&0u16.to_be_bytes());
    cpal.extend_from_slice(&[0x30, 0x90, 0xFF, 0xFF]);

    let mut colr = Vec::with_capacity(24);
    colr.extend_from_slice(&0u16.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&14u32.to_be_bytes());
    colr.extend_from_slice(&20u32.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&56u16.to_be_bytes());
    colr.extend_from_slice(&0u16.to_be_bytes());
    colr.extend_from_slice(&1u16.to_be_bytes());
    colr.extend_from_slice(&56u16.to_be_bytes());
    colr.extend_from_slice(&0u16.to_be_bytes());

    tables.push((*b"name", name));
    tables.push((*b"CPAL", cpal));
    tables.push((*b"COLR", colr));
    tables.sort_by_key(|(tag, _)| *tag);

    let count = tables.len() as u16;
    let mut entry_sel = 0u16;
    while (1u16 << (entry_sel + 1)) <= count {
        entry_sel += 1;
    }
    let search_range = (1u16 << entry_sel) * 16;
    let range_shift = count * 16 - search_range;

    let mut out = Vec::new();
    out.extend_from_slice(&[0, 1, 0, 0]);
    out.extend_from_slice(&count.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_sel.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(offset as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

/// Settled prefix paragraphs of an actively revealing `by_line()` text hit `TextQuads` while the
/// tail still fades, produce bit-identical instances and atlas page touches to uncached gathering,
/// and miss cleanly when span ink or shaped layout changes on a settled paragraph.
#[test]
fn settled_prefix_paragraphs_hit_quads_while_tail_fades_and_miss_on_ink_or_layout_change() {
    #[derive(Clone)]
    struct StreamState {
        content: String,
        spans: Vec<Span>,
        width: f32,
    }

    fn view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
        col().w(s.width).h(320.0).child(
            rich(s.content.clone(), s.spans.clone())
                .key("code")
                .w_full()
                .wrap()
                .by_line()
                .font(TextStyle {
                    family: Family::Mono,
                    ..TextStyle::new(13.0, 400.0)
                })
                .reveal(0.16),
        )
    }

    let initial = StreamState {
        content: "fn alpha() -> u32 {\n    let x = 42;".to_owned(),
        spans: vec![
            Span {
                color: Some(rgb(0.85, 0.45, 0.25)),
                ..Span::new(0, 2)
            },
            Span {
                color: Some(rgb(0.35, 0.75, 0.95)),
                ..Span::new(3, 8)
            },
        ],
        width: 320.0,
    };

    let mut cached = Runtime::new(initial.clone(), view, (360.0, 340.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new(initial, view, (360.0, 340.0), Env::new(true, 2.0));
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    let id = node_id_by_key(&cached, "code");
    assert_eq!(cached.paint.text_quads.len(), 2, "two settled lines cached");
    assert!(
        cached
            .paint
            .text_quads
            .cached_pages(id, 0)
            .is_some_and(|p| !p.is_empty())
    );

    // Append two new lines so lines 0..2 are settled (`end <= first`) while lines 2..4 fade.
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| s.content.push_str("\n    x + 1\n}"));
    }
    for step in 0..8 {
        let copies_before = cached.paint.quads_copied();
        cached.paint.keep.off_once = true;
        uncached.paint.keep.off_once = true;
        cached.frame(1.0 / 120.0);
        uncached.frame(1.0 / 120.0);
        assert!(
            cached.motion.reveal_fading(id),
            "step={step}: tail must still be fading"
        );
        assert_eq!(
            cached.paint.quads_copied(),
            copies_before + 2,
            "step={step}: both settled prefix paragraphs must hit TextQuads while tail fades"
        );
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "step={step}: settled-prefix reuse must match uncached bit-for-bit"
        );
        assert_eq!(glyph_pages(&cached), glyph_pages(&uncached));
        assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
    }

    // Recoloring span ink on settled line 0 while the tail still fades must miss line 0, hit line 1,
    // match uncached bit-for-bit, and hit both settled lines again on the next tick.
    let copies_before_recolor = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| {
            s.spans[0].color = Some(rgb(0.2, 0.95, 0.45));
        });
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert!(cached.motion.reveal_fading(id));
    assert_eq!(
        cached.paint.quads_copied(),
        copies_before_recolor + 1,
        "changed span ink on line 0 must miss while untouched line 1 still hits"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    let copies_after_recolor = cached.paint.quads_copied();
    cached.paint.keep.off_once = true;
    uncached.paint.keep.off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.frame(1.0 / 120.0);
    assert_eq!(cached.paint.quads_copied(), copies_after_recolor + 2);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // Narrowing width so settled line 1 re-breaks must miss its old LayoutId and match uncached.
    let copies_before_rebreak = cached.paint.quads_copied();
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, tx| {
            s.width = 72.0;
            tx.instant();
        });
        rt.paint.keep.off_once = true;
        rt.frame(1.0 / 120.0);
    }
    assert_eq!(
        cached.paint.quads_copied(),
        copies_before_rebreak,
        "re-broken layouts carry new LayoutIds and must not copy stale quads"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
}

/// Verifies exact boundary conditions (`piece.end == first` vs `piece.end > first`) and continuing
/// grapheme clusters / reshaped paragraphs under `RevealUnit::Grapheme`.
#[test]
fn exact_end_equals_first_boundary_and_continuing_grapheme_match_uncached() {
    #[derive(Clone)]
    struct Doc {
        text: String,
    }

    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col().w(300.0).h(240.0).child(
            text(s.text.clone())
                .key("g")
                .w_full()
                .wrap()
                .by_line()
                .font(TextStyle::new(14.0, 400.0))
                .reveal(0.18)
                .reveal_unit(RevealUnit::Grapheme),
        )
    }

    let seed = Doc {
        text: "alpha\nbeta".to_owned(),
    };
    let mut cached = Runtime::new(seed.clone(), view, (320.0, 260.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new(seed, view, (320.0, 260.0), Env::new(true, 2.0));
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    let cid = node_id_by_key(&cached, "g");
    let uid = node_id_by_key(&uncached, "g");

    // 1. Exact `piece0.end == first` (`5 == 5`): piece 0 (`0..5`) has all cluster starts in `0..5`,
    // so `alpha == 1.0` holds for every glyph in piece 0; piece 0 hits TextQuads while piece 1 fades.
    let now = cached.t;
    for (rt, id) in [(&mut cached, cid), (&mut uncached, uid)] {
        rt.motion.set_reveal_for_test(
            id,
            RevealPhase::Fading {
                shown: 10,
                prefix_hash: crate::runtime::motion::reveal_phase::prefix_hash(b"alpha
beta"),
                words: vec![FadingUnit::new(5, now + 0.02, 0.18), FadingUnit::new(6, now + 0.04, 0.18)],
            },
        );
        rt.paint.keep.off_once = true;
    }
    let copies_before_eq = cached.paint.quads_copied();
    cached.frame(0.01);
    uncached.frame(0.01);
    assert_eq!(
        cached.paint.quads_copied(),
        copies_before_eq + 1,
        "piece0.end == first (5 == 5) must reuse piece 0 quads"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    assert_eq!(glyph_pages(&cached), glyph_pages(&uncached));

    // 2. `first == piece0.end - 1` (`4 < 5`, so `end > first`): piece 0 must stay on the slow path.
    let now2 = cached.t;
    for (rt, id) in [(&mut cached, cid), (&mut uncached, uid)] {
        rt.motion.set_reveal_for_test(
            id,
            RevealPhase::Fading {
                shown: 10,
                prefix_hash: crate::runtime::motion::reveal_phase::prefix_hash(b"alpha
beta"),
                words: vec![FadingUnit::new(4, now2, 0.18), FadingUnit::new(6, now2 + 0.04, 0.18)],
            },
        );
        rt.paint.keep.off_once = true;
    }
    let copies_before_gt = cached.paint.quads_copied();
    cached.frame(0.01);
    uncached.frame(0.01);
    assert_eq!(
        cached.paint.quads_copied(),
        copies_before_gt,
        "end > first (5 > 4) must not reuse settled quads"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // Let fade settle completely before testing continuing grapheme clusters across commits.
    for _ in 0..40 {
        cached.frame(1.0 / 60.0);
        uncached.frame(1.0 / 60.0);
    }
    assert!(!cached.motion.reveal_fading(cid));

    // 3. Continuing grapheme: append combining acute + exclamation + new paragraph onto `"beta"`
    // (`"alpha\nbeta\u{0301}!\ngamma"`). `next_grapheme_start` skips `\u{0301}` (continuing `'a'`) and
    // schedules `'!'` inside paragraph 1 (`end > first`), while paragraph 0 (`"alpha"`) stays
    // settled (`end <= first`) and hits TextQuads.
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| s.text.push_str("\u{0301}!\ngamma"));
        rt.paint.keep.off_once = true;
    }
    let copies_cont = cached.paint.quads_copied();
    cached.frame(1.0 / 120.0);
    uncached.frame(1.0 / 120.0);
    assert!(cached.motion.reveal_fading(cid));
    assert_eq!(
        cached.paint.quads_copied(),
        copies_cont + 1,
        "settled paragraph 0 hits while paragraph 1 with continuing grapheme + trailing `!` fades"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    // Settle again, then append only a combining mark onto paragraph 1 plus a new fading paragraph 2
    // (`"\u{0303}\ndelta"`): paragraph 1 reshapes (`LayoutId` changes), so it misses stale quads once,
    // matches uncached bit-for-bit, and hits on the following mid-fade tick.
    for _ in 0..40 {
        cached.frame(1.0 / 60.0);
        uncached.frame(1.0 / 60.0);
    }
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| s.text.push_str("\u{0303}\ndelta"));
        rt.paint.keep.off_once = true;
    }
    let copies_reshape = cached.paint.quads_copied();
    cached.frame(1.0 / 120.0);
    uncached.frame(1.0 / 120.0);
    assert_eq!(
        cached.paint.quads_copied(),
        copies_reshape + 1,
        "unchanged paragraph 0 hits while reshaped paragraph 1 misses stale quads"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));

    let copies_reshape_next = cached.paint.quads_copied();
    cached.paint.keep.off_once = true;
    uncached.paint.keep.off_once = true;
    cached.frame(1.0 / 120.0);
    uncached.frame(1.0 / 120.0);
    assert_eq!(
        cached.paint.quads_copied(),
        copies_reshape_next + 2,
        "newly cached reshaped paragraph 1 hits on subsequent fading frames"
    );
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
}

/// RTL, mixed bidi, Latin/Arabic ligatures (`fi`, `fl`, `لا`), and an actively reshaping RTL tail
/// hit `TextQuads` on settled prefix paragraphs and match uncached output bit-for-bit.
#[test]
fn rtl_bidi_ligatures_and_reshaped_tail_match_uncached_bit_for_bit() {
    #[derive(Clone)]
    struct BidiState {
        body: String,
    }

    fn view(s: &BidiState, _: &mut Cx<BidiState>) -> El {
        col().w(340.0).h(260.0).dir(Direction::Rtl).child(
            text(s.body.clone())
                .key("bidi")
                .w_full()
                .wrap()
                .by_line()
                .font(TextStyle::new(15.0, 400.0))
                .reveal(0.18),
        )
    }

    let start = BidiState {
        body: "لا مرحبا rust_42 بالعالم\nfirst workflow flag office\nل".to_owned(),
    };
    for scale in [1.0, 2.0] {
        let mut cached = Runtime::new(start.clone(), view, (360.0, 280.0), Env::new(true, scale));
        let mut uncached = Runtime::new(start.clone(), view, (360.0, 280.0), Env::new(true, scale));
        uncached.paint.text_quads.set_limits(0, 0);

        cached.frame(0.0);
        uncached.frame(0.0);
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
        let id = node_id_by_key(&cached, "bidi");

        // Reshape the Arabic tail (`"ل"` -> `"لا بأس في الاختبار\nنهاية السطر"`) so `ل` + `ا`
        // ligates in paragraph 2 while settled RTL/bidi paragraph 0 and ligated Latin paragraph 1
        // replay from `TextQuads`.
        for rt in [&mut cached, &mut uncached] {
            rt.update(|s, _| {
                s.body.push_str("ا بأس في الاختبار\nنهاية السطر");
            });
        }
        for step in 0..8 {
            let before = cached.paint.quads_copied();
            cached.paint.keep.off_once = true;
            uncached.paint.keep.off_once = true;
            cached.frame(1.0 / 120.0);
            uncached.frame(1.0 / 120.0);
            assert!(cached.motion.reveal_fading(id));
            assert_eq!(
                cached.paint.quads_copied(),
                before + 2,
                "scale={scale} step={step}: settled RTL/bidi and ligature paragraphs must hit"
            );
            assert_eq!(
                instance_bytes(&cached),
                instance_bytes(&uncached),
                "scale={scale} step={step}: RTL/ligature instances must match uncached bit-for-bit"
            );
            assert_eq!(glyph_pages(&cached), glyph_pages(&uncached));
        }
    }
}

/// Scrolling a revealing multi-line text across fractional (`1.5x` DPI) subpixel steps, integer
/// translations, viewport clip edges, and `ScrollFade` matches uncached output bit-for-bit.
#[test]
fn fractional_scroll_clip_and_fade_during_reveal_match_uncached() {
    #[derive(Clone)]
    struct ScrollDoc {
        content: String,
    }

    fn view(s: &ScrollDoc, _: &mut Cx<ScrollDoc>) -> El {
        col().w_full().h_full().padding(12.0).child(
            col()
                .key("vp")
                .w(260.0)
                .h(96.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .scroll_fade(ScrollFade::strength(18.0))
                .child(
                    text(s.content.clone())
                        .key("stream")
                        .w(240.0)
                        .wrap()
                        .by_line()
                        .font(TextStyle::new(13.0, 400.0))
                        .reveal(0.24),
                ),
        )
    }

    let settled_lines: String = (0..10)
        .map(|i| format!("Line {i:02}: settled streaming output inside clipped scrollport"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut cached = Runtime::new(
        ScrollDoc {
            content: settled_lines.clone(),
        },
        view,
        (320.0, 160.0),
        Env::new(true, 1.5),
    );
    let mut uncached = Runtime::new(
        ScrollDoc {
            content: settled_lines,
        },
        view,
        (320.0, 160.0),
        Env::new(true, 1.5),
    );
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    let id = node_id_by_key(&cached, "stream");

    // Append fading tail lines while scrolling the settled prefix across fractional and integer steps.
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| {
            s.content
                .push_str("\nLine 10: fading tail word alpha beta\nLine 11: gamma delta");
        });
    }
    let mut total_hits = 0u64;
    for (step, dy) in [-1.0f32, -2.0, -2.0, -1.0, -4.0, 2.0, 4.0]
        .into_iter()
        .enumerate()
    {
        let before = cached.paint.quads_copied();
        cached.wheel(80.0, 60.0, dy);
        uncached.wheel(80.0, 60.0, dy);
        cached.paint.keep.off_once = true;
        uncached.paint.keep.off_once = true;
        cached.frame(1.0 / 120.0);
        uncached.frame(1.0 / 120.0);
        assert!(
            cached.motion.reveal_fading(id),
            "step={step}: tail still fading"
        );
        total_hits += cached.paint.quads_copied() - before;
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "step={step} dy={dy}: fractional/clipped scroll during reveal must match uncached"
        );
        assert_eq!(cached.stats.glyphs, uncached.stats.glyphs);
    }
    assert!(
        total_hits > 0,
        "integer device-pixel scroll steps at 1.5x must hit TextQuads"
    );
}

/// A settled paragraph containing a `COLR` colour glyph (`q.color != 0`) misses `TextQuads`
/// cleanly without applying stale byte-0 fade/override state, while a plain settled sibling
/// paragraph hits `TextQuads` and matches uncached output bit-for-bit.
#[test]
fn color_glyph_miss_in_settled_paragraph_matches_uncached_while_plain_sibling_hits() {
    #[derive(Clone)]
    struct EmojiDoc {
        text: String,
    }

    fn view(s: &EmojiDoc, _: &mut Cx<EmojiDoc>) -> El {
        let x_pos = s.text.find('X').unwrap_or(0);
        col().w(300.0).h(220.0).child(
            rich(
                s.text.clone(),
                vec![Span {
                    color: Some(rgb(0.4, 0.85, 1.0)),
                    ..Span::new(0, 5)
                }],
            )
            .key("colr")
            .w_full()
            .wrap()
            .by_line()
            .font(TextStyle::new(15.0, 400.0))
            .span_family(x_pos..x_pos + 1, Family::Named("RuneRevealTestColr"))
            .reveal(0.20),
        )
    }

    let colr_font = std::sync::Arc::<[u8]>::from(make_colr_x_font());
    let init = EmojiDoc {
        text: "ready X done\nplain settled sibling".to_owned(),
    };
    let mut cached = Runtime::new(init.clone(), view, (320.0, 240.0), Env::new(true, 2.0));
    let mut uncached = Runtime::new(init, view, (320.0, 240.0), Env::new(true, 2.0));
    cached.add_font(colr_font.clone());
    uncached.add_font(colr_font);
    uncached.paint.text_quads.set_limits(0, 0);

    cached.frame(0.0);
    uncached.frame(0.0);
    assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    assert!(
        cached.instances.iter().any(|i| i.params[1] == KIND_IMAGE),
        "COLR glyph 'X' must emit a KIND_IMAGE quad"
    );
    let id = node_id_by_key(&cached, "colr");
    assert!(
        cached
            .paint
            .text_quads
            .instance_ptr_and_cap(id, 0)
            .is_none(),
        "paragraph 0 with COLR glyph must not stay in monochrome TextQuads"
    );
    assert!(
        cached
            .paint
            .text_quads
            .instance_ptr_and_cap(id, 1)
            .is_some(),
        "plain monochrome paragraph 1 must cache in TextQuads"
    );

    // Append fading paragraph 2 and verify paragraph 0 misses cleanly while paragraph 1 hits.
    for rt in [&mut cached, &mut uncached] {
        rt.update(|s, _| s.text.push_str("\nstreaming fading tail words"));
    }
    for step in 0..6 {
        let before = cached.paint.quads_copied();
        cached.paint.keep.off_once = true;
        uncached.paint.keep.off_once = true;
        cached.frame(1.0 / 120.0);
        uncached.frame(1.0 / 120.0);
        assert!(cached.motion.reveal_fading(id));
        assert_eq!(
            cached.paint.quads_copied(),
            before + 1,
            "step={step}: plain paragraph 1 hits while COLR paragraph 0 misses cleanly"
        );
        assert!(
            cached
                .paint
                .text_quads
                .instance_ptr_and_cap(id, 0)
                .is_none()
        );
        assert_eq!(
            instance_bytes(&cached),
            instance_bytes(&uncached),
            "step={step}: COLR miss + settled sibling hit must match uncached bit-for-bit"
        );
    }
}

/// Selections with glyph ink, editable IME fields, hovered link colours, foreground highlights,
/// bidi isolates/pills, elided text, and multi-column flows all keep the existing non-reusing
/// reveal path and match uncached output bit-for-bit, while background-only decorations preserve
/// independent decoration painting alongside settled-prefix glyph reuse.
#[test]
fn selections_ime_links_fg_highlights_isolates_elision_and_columns_keep_existing_path() {
    // 1. Selected ink (`SelectionStyle::ink`) keeps the existing slow path globally; background-only
    // selection (`SelectionStyle::new(bg)` without `ink`) paints selection rects independently and
    // still reuses settled glyph quads bit-identically.
    #[derive(Clone)]
    struct SelDoc {
        text: String,
        inked: bool,
    }
    fn sel_view(s: &SelDoc, _: &mut Cx<SelDoc>) -> El {
        let style = if s.inked {
            SelectionStyle::new(rgb(0.15, 0.35, 0.75))
                .ink(Color::WHITE)
                .inactive(rgb(0.15, 0.35, 0.75), Some(Color::WHITE))
        } else {
            SelectionStyle::new(rgb(0.15, 0.35, 0.75))
        };
        col()
            .key("grp")
            .w(300.0)
            .h(200.0)
            .selection_group(true)
            .child(
                text(s.text.clone())
                    .key("sel")
                    .w_full()
                    .wrap()
                    .by_line()
                    .selectable(true)
                    .selection_style(style)
                    .font(TextStyle::new(14.0, 400.0))
                    .reveal(0.20),
            )
    }

    for inked in [true, false] {
        let init = SelDoc {
            text: "first settled line\nsecond settled line".to_owned(),
            inked,
        };
        let mut cached = Runtime::new(init.clone(), sel_view, (320.0, 220.0), Env::new(true, 2.0));
        let mut uncached = Runtime::new(init, sel_view, (320.0, 220.0), Env::new(true, 2.0));
        uncached.paint.text_quads.set_limits(0, 0);
        cached.frame(0.0);
        uncached.frame(0.0);

        for rt in [&mut cached, &mut uncached] {
            rt.update(|s, tx| {
                s.text.push_str("\nfading tail selection line");
                tx.select_all_text("grp");
            });
            rt.paint.keep.off_once = true;
        }
        let before = cached.paint.quads_copied();
        cached.frame(1.0 / 120.0);
        uncached.frame(1.0 / 120.0);
        if inked {
            assert_eq!(
                cached.paint.quads_copied(),
                before,
                "selected_ink must keep existing path"
            );
        } else {
            assert_eq!(
                cached.paint.quads_copied(),
                before + 2,
                "inkless selection paints highlight rects independently and reuses settled glyphs"
            );
        }
        assert_eq!(instance_bytes(&cached), instance_bytes(&uncached));
    }

    // 2. Editable `text_input` with active IME preedit never enters settled-reveal reuse.
    #[derive(Clone)]
    struct FieldDoc {
        edit: TextEdit,
    }
    fn field_view(s: &FieldDoc, _: &mut Cx<FieldDoc>) -> El {
        col().w(300.0).h(180.0).child(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("inp")
                .w_full()
                .reveal(0.20),
        )
    }
    let mut edit = TextEdit::new("settled input line\nsecond line");
    edit.focused = true;
    edit.set_caret(edit.text.len());
    let mut fc = Runtime::new(
        FieldDoc { edit: edit.clone() },
        field_view,
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    let mut fu = Runtime::new(
        FieldDoc { edit },
        field_view,
        (320.0, 200.0),
        Env::new(true, 2.0),
    );
    fu.paint.text_quads.set_limits(0, 0);
    fc.frame(0.0);
    fu.frame(0.0);
    for rt in [&mut fc, &mut fu] {
        rt.update(|s, _| {
            s.edit
                .ime(&Ime::Preedit("かな".to_owned(), Some((0, 6)), Vec::new()));
        });
        rt.paint.keep.off_once = true;
    }
    let f_id = node_id_by_key(&fc, "inp");
    let now = fc.t;
    for rt in [&mut fc, &mut fu] {
        let id = node_id_by_key(rt, "inp");
        rt.motion.set_reveal_for_test(
            id,
            RevealPhase::Fading {
                shown: 24,
                prefix_hash: crate::runtime::motion::reveal_phase::prefix_hash(
                    &b"settled input line
second line"[..24],
                ),
                words: vec![FadingUnit::new(19, now, 0.20)],
            },
        );
        rt.paint.keep.off_once = true;
    }
    let before_ime = fc.paint.quads_copied();
    fc.frame(1.0 / 120.0);
    fu.frame(1.0 / 120.0);
    assert!(fc.motion.reveal_fading(f_id));
    assert_eq!(
        fc.paint.quads_copied(),
        before_ime,
        "IME text_input must keep existing path"
    );
    assert_eq!(instance_bytes(&fc), instance_bytes(&fu));

    // 3. Hovered link colour (`LinkFx`), foreground `TextHighlight`, `El::isolate`, `El::pill`,
    // elided `max_lines`, and `text_columns` each keep the existing slow path while fading.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Variant {
        LinkHover,
        FgHighlight,
        BgHighlightAndStrike,
        BidiIsolate,
        PillIsolate,
        ElidedMaxLines,
        Columns,
    }
    #[derive(Clone)]
    struct CaseDoc {
        text: String,
        variant: Variant,
    }
    fn case_view(s: &CaseDoc, _: &mut Cx<CaseDoc>) -> El {
        let mut e = rich(
            s.text.clone(),
            vec![Span {
                bg: Some(rgb(0.18, 0.2, 0.28)),
                underline: Some(rgb(0.5, 0.7, 0.9)),
                ..Span::new(0, 5)
            }],
        )
        .key("case")
        .w(240.0)
        .wrap()
        .by_line()
        .font(TextStyle::new(14.0, 400.0))
        .reveal(0.20);
        e = match s.variant {
            Variant::LinkHover => e.link(
                Link::new(0..5, "https://example.com").hover(
                    LinkPaint::new()
                        .color(rgb(1.0, 0.6, 0.1))
                        .underline(rgb(1.0, 0.6, 0.1)),
                ),
            ),
            Variant::FgHighlight => e.text_highlight(
                TextHighlight::new(0..5, rgb(0.3, 0.3, 0.1)).color(rgb(1.0, 0.9, 0.2)),
            ),
            Variant::BgHighlightAndStrike => e
                .text_highlight(TextHighlight::new(0..5, rgb(0.25, 0.25, 0.1)))
                .strike(0, 5, Some(rgb(0.9, 0.4, 0.4))),
            Variant::BidiIsolate => e.isolate(0..5, Direction::Ltr),
            Variant::PillIsolate => e.pill(0..5, PillStyle::new()),
            Variant::ElidedMaxLines => e.w(90.0).max_lines(2),
            Variant::Columns => e.text_columns(2, 12.0),
        };
        col().padding(8.0).w(280.0).h(220.0).child(e)
    }

    for variant in [
        Variant::LinkHover,
        Variant::FgHighlight,
        Variant::BgHighlightAndStrike,
        Variant::BidiIsolate,
        Variant::PillIsolate,
        Variant::ElidedMaxLines,
        Variant::Columns,
    ] {
        let init = CaseDoc {
            text: "first settled line\nsecond settled line".to_owned(),
            variant,
        };
        let mut cc = Runtime::new(init.clone(), case_view, (300.0, 240.0), Env::new(true, 2.0));
        let mut cu = Runtime::new(init, case_view, (300.0, 240.0), Env::new(true, 2.0));
        cu.paint.text_quads.set_limits(0, 0);
        cc.frame(0.0);
        cu.frame(0.0);

        if variant == Variant::LinkHover {
            // Hover over `"first"` at top-left `(8, 8)` in window points so `link_fx` is non-empty.
            cc.pointer_move(18.0, 14.0);
            cu.pointer_move(18.0, 14.0);
            cc.frame(1.0 / 120.0);
            cu.frame(1.0 / 120.0);
        }

        for rt in [&mut cc, &mut cu] {
            rt.update(|s, _| {
                s.text
                    .push_str("\nfading tail words extra overflow text for clamp and columns");
            });
            rt.paint.keep.off_once = true;
        }
        let before = cc.paint.quads_copied();
        cc.frame(1.0 / 120.0);
        cu.frame(1.0 / 120.0);
        if variant == Variant::BgHighlightAndStrike {
            assert_eq!(
                cc.paint.quads_copied(),
                before + 2,
                "background-only highlights, span bg/underline, and strikes must preserve settled glyph reuse"
            );
        } else {
            assert_eq!(
                cc.paint.quads_copied(),
                before,
                "variant={variant:?} must keep the existing non-reusing reveal path"
            );
        }
        assert_eq!(
            instance_bytes(&cc),
            instance_bytes(&cu),
            "variant={variant:?} must match uncached bit-for-bit"
        );
    }
}

/// Painting a plain single-line `text_input` (`TextFlags::INPUT_PLAIN_CONTENT`,
/// `TextLayout::Single`, `piece.end == usize::MAX`) reads `text_str = spec.display_str(...)` for
/// `piece_bytes` (the `INPUT_PLAIN_CONTENT` panic path; `is_settled_reveal_piece` already requires
/// `n.input.is_none()`), and a non-input `.reveal(...)` sibling fades normally alongside it.
#[test]
fn plain_text_input_paints_without_input_plain_content_panic() {
    #[derive(Clone)]
    struct Doc {
        plain: TextEdit,
        revealed_input: TextEdit,
        revealed_text: String,
    }
    fn view(s: &Doc, _: &mut Cx<Doc>) -> El {
        col()
            .w(300.0)
            .h(180.0)
            .child(
                text_input(&s.plain, TextStyle::new(14.0, 400.0))
                    .key("plain")
                    .w_full()
                    .single_line(),
            )
            .child(
                text_input(&s.revealed_input, TextStyle::new(14.0, 400.0))
                    .key("revealed_input")
                    .w_full()
                    .single_line()
                    .reveal(0.20),
            )
            .child(
                text(s.revealed_text.clone())
                    .key("revealed_text")
                    .w_full()
                    .font(TextStyle::new(14.0, 400.0))
                    .reveal(0.20),
            )
    }

    let init = Doc {
        plain: TextEdit::new("Search settings"),
        revealed_input: TextEdit::new("Appearance"),
        revealed_text: "Theme".to_owned(),
    };
    let mut rt = Runtime::new(init, view, (320.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);

    for key in ["plain", "revealed_input"] {
        let node = rt
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node `{key}`"));
        assert!(node.text().expect("TextSpec").is_input_plain_content());
        assert!(matches!(
            node.text_layout(),
            Some(crate::text::TextLayout::Single(_))
        ));
    }
    assert!(rt.stats.glyphs > 0);

    rt.update(|s, _| {
        s.revealed_input.text.push_str(" theme");
        s.revealed_text.push_str(" preview");
    });
    rt.paint.keep.off_once = true;
    rt.frame(1.0 / 120.0);
    let rev_id = node_id_by_key(&rt, "revealed_text");
    assert!(rt.motion.reveal_fading(rev_id));
    assert!(rt.stats.glyphs > 0);
}
