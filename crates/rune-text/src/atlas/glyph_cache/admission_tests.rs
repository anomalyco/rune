use super::*;

fn bits(quads: &[GlyphQuad]) -> Vec<[u32; 9]> {
    quads
        .iter()
        .map(|q| {
            let [x, y, w, h] = q.rect.map(f32::to_bits);
            [x, y, w, h, q.uv[0].to_bits(), q.uv[1].to_bits(), q.ink, q.byte, q.color]
        })
        .collect()
}

fn direct_lines(
    ts: &mut TextSystem,
    l: &BrokenParagraph,
    lines: std::ops::Range<usize>,
    origin: [f32; 2],
    k: f32,
    bytes: bool,
) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_lines(l, lines, origin, k, bytes, &mut out);
    bits(&out)
}

fn cached_lines(
    ts: &mut TextSystem,
    l: &Rc<BrokenParagraph>,
    lines: std::ops::Range<usize>,
    origin: [f32; 2],
    k: f32,
    bytes: bool,
) -> Vec<[u32; 9]> {
    let mut out = Vec::new();
    ts.glyphs_in_lines_cached(l, lines, origin, k, bytes, &mut out);
    bits(&out)
}

fn non_hidden_glyph_count(layout: &BrokenParagraph, lines: std::ops::Range<usize>) -> usize {
    let mut total = 0usize;
    for i in lines {
        let Some(line) = layout.get(i) else { continue };
        for item in line.items() {
            let PositionedItem::GlyphRun(gr) = item else { continue };
            if crate::is_hidden_size(gr.run().font_size()) {
                continue;
            }
            total += gr.glyphs().count();
        }
    }
    total
}

fn owned_layout(ts: &mut TextSystem, text: &str, spans: &[Span], scale: f32) -> Rc<BrokenParagraph> {
    Rc::new((*ts.layout_rich(text, spans, TextStyle::new(14.0, 400.0), scale, None)).clone())
}

/// Exact `MAX_ENTRY_GLYPHS` (`32,768`) single-line band is admitted with exact capacity reservation
/// (never doubling past `MAX_BYTES`) and hits on replay, while `MAX_ENTRY_GLYPHS + 1` (`32,769`)
/// bypasses caching completely with zero entry, zero flattened lines, and zero `Weak<Layout>`.
#[test]
fn boundary_32768_admitted_and_32769_bypassed_without_entry_or_weak() {
    assert_eq!(MAX_ENTRY_GLYPHS, 32_768);

    // 1. Exact 32,768 non-hidden glyphs: admitted and survives `begin_frame()`.
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let exact_text = "a".repeat(MAX_ENTRY_GLYPHS);
    let exact = owned_layout(&mut ts, &exact_text, &[], 1.0);
    assert_eq!(exact.len(), 1);
    assert_eq!(non_hidden_glyph_count(&exact, 0..1), MAX_ENTRY_GLYPHS);

    let got0 = cached_lines(&mut ts, &exact, 0..1, [0.0, 0.0], 1.0, false);
    let want0 = direct_lines(&mut ts, &exact, 0..1, [0.0, 0.0], 1.0, false);
    assert_eq!(got0, want0);
    assert_eq!(ts.glyph_cache.len(), 1, "32,768 glyphs must be admitted");
    assert_eq!(ts.glyph_cache.flattened, 1);
    assert_eq!(Rc::weak_count(&exact), 1);
    let entry = ts.glyph_cache.entries.values().next().expect("admitted entry");
    assert_eq!(entry.glyphs.len(), MAX_ENTRY_GLYPHS);
    assert!(
        entry.glyphs.capacity() >= MAX_ENTRY_GLYPHS && entry.glyphs.capacity() < MAX_ENTRY_GLYPHS * 2,
        "reserve_exact must prevent doubling past MAX_BYTES (cap={})",
        entry.glyphs.capacity()
    );
    assert!(
        ts.glyph_cache.bytes() <= MAX_BYTES,
        "admitted 32,768-glyph entry must stay within MAX_BYTES ({} > {MAX_BYTES})",
        ts.glyph_cache.bytes()
    );

    // Survives `begin_frame()` and hits fast-path replay with zero new flattens.
    ts.begin_frame();
    assert_eq!(ts.glyph_cache.len(), 1, "32,768-glyph entry must survive begin_frame");
    let got1 = cached_lines(&mut ts, &exact, 0..1, [6.25, 11.5], 1.0, true);
    let want1 = direct_lines(&mut ts, &exact, 0..1, [6.25, 11.5], 1.0, true);
    assert_eq!(got1, want1);
    assert_eq!(ts.glyph_cache.flattened, 1, "replay must not re-flatten");

    // 2. 32,769 non-hidden glyphs: bypassed directly with zero entry, zero flattens, zero Weak.
    let mut ts_over = TextSystem::default();
    ts_over.set_glyph_inks(Color::WHITE, &[]);
    let over_text = "a".repeat(MAX_ENTRY_GLYPHS + 1);
    let over = owned_layout(&mut ts_over, &over_text, &[], 1.0);
    assert_eq!(over.len(), 1);
    assert_eq!(non_hidden_glyph_count(&over, 0..1), MAX_ENTRY_GLYPHS + 1);

    for frame in 0..3 {
        ts_over.begin_frame();
        let got = cached_lines(&mut ts_over, &over, 0..1, [frame as f32, 0.0], 1.0, frame % 2 == 1);
        let want = direct_lines(&mut ts_over, &over, 0..1, [frame as f32, 0.0], 1.0, frame % 2 == 1);
        assert_eq!(got, want, "frame {frame}: oversized direct emission must match bit-for-bit");
        assert_eq!(ts_over.glyph_cache.len(), 0, "frame {frame}: must leave zero entries");
        assert_eq!(ts_over.glyph_cache.bytes(), 0, "frame {frame}: must account zero bytes");
        assert_eq!(ts_over.glyph_cache.flattened, 0, "frame {frame}: must flatten zero lines");
        assert_eq!(Rc::weak_count(&over), 0, "frame {frame}: must hold zero Weak<Layout>");
    }
}

/// Hidden `is_hidden_size` runs do not count toward `MAX_ENTRY_GLYPHS` during admission.
#[test]
fn hidden_size_runs_do_not_count_toward_admission_limit() {
    const HIDDEN: usize = 128;
    let hidden_span = [Span::new(0, HIDDEN).size(HIDDEN_SIZE)];

    // 128 hidden + 32,768 visible = 32,896 raw glyphs, 32,768 non-hidden -> admitted.
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &hidden_span);
    let admit_text = "a".repeat(MAX_ENTRY_GLYPHS + HIDDEN);
    let admit = owned_layout(&mut ts, &admit_text, &hidden_span, 1.0);
    assert_eq!(admit.len(), 1);
    let has_hidden_run = admit
        .get(0)
        .unwrap()
        .items()
        .any(|it| matches!(it, PositionedItem::GlyphRun(gr) if crate::is_hidden_size(gr.run().font_size())));
    assert!(has_hidden_run, "layout must include an is_hidden_size run");
    assert_eq!(non_hidden_glyph_count(&admit, 0..1), MAX_ENTRY_GLYPHS);

    let got = cached_lines(&mut ts, &admit, 0..1, [0.0, 0.0], 1.0, true);
    let want = direct_lines(&mut ts, &admit, 0..1, [0.0, 0.0], 1.0, true);
    assert_eq!(got, want);
    assert_eq!(ts.glyph_cache.len(), 1);
    assert_eq!(ts.glyph_cache.flattened, 1);
    let entry = ts.glyph_cache.entries.values().next().expect("admitted entry");
    assert_eq!(entry.glyphs.len(), MAX_ENTRY_GLYPHS);
    assert!(ts.glyph_cache.bytes() <= MAX_BYTES);

    ts.begin_frame();
    let got2 = cached_lines(&mut ts, &admit, 0..1, [3.0, 4.0], 1.0, false);
    let want2 = direct_lines(&mut ts, &admit, 0..1, [3.0, 4.0], 1.0, false);
    assert_eq!(got2, want2);
    assert_eq!(ts.glyph_cache.flattened, 1, "replay hits without re-flattening");

    // 128 hidden + 32,769 visible -> rejected cleanly.
    let mut ts_over = TextSystem::default();
    ts_over.set_glyph_inks(Color::WHITE, &hidden_span);
    let reject_text = "a".repeat(MAX_ENTRY_GLYPHS + HIDDEN + 1);
    let reject = owned_layout(&mut ts_over, &reject_text, &hidden_span, 1.0);
    assert_eq!(reject.len(), 1);
    assert_eq!(non_hidden_glyph_count(&reject, 0..1), MAX_ENTRY_GLYPHS + 1);

    let got_r = cached_lines(&mut ts_over, &reject, 0..1, [0.0, 0.0], 1.0, true);
    let want_r = direct_lines(&mut ts_over, &reject, 0..1, [0.0, 0.0], 1.0, true);
    assert_eq!(got_r, want_r);
    assert_eq!(ts_over.glyph_cache.len(), 0);
    assert_eq!(ts_over.glyph_cache.bytes(), 0);
    assert_eq!(ts_over.glyph_cache.flattened, 0);
    assert_eq!(Rc::weak_count(&reject), 0);
}

/// Requesting an oversized line band for a layout that already has a smaller cached slot evicts the
/// prior slot, retires its buffers to `spare_ring`, drops the `Weak<Layout>`, and keeps byte/gauge
/// accounting exact.
#[test]
fn oversized_band_evicts_prior_slot_and_drops_weak_ref() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let line = format!("{}\n", "a".repeat(1_000));
    let doc = line.repeat(36);
    let layout = owned_layout(&mut ts, &doc, &[], 1.0);
    assert!(layout.len() >= 36);

    // Frame 0: small 2-line band (2,000 glyphs = 64 KiB, fits SPARE_RING_MAX_BYTES on all targets).
    let got_small = cached_lines(&mut ts, &layout, 0..2, [0.0, 0.0], 1.0, false);
    let want_small = direct_lines(&mut ts, &layout, 0..2, [0.0, 0.0], 1.0, false);
    assert_eq!(got_small, want_small);
    assert_eq!(ts.glyph_cache.len(), 1);
    assert!(ts.glyph_cache.bytes() > 0);
    assert_eq!(Rc::weak_count(&layout), 1);

    // Frame 1: oversized 35-line band (35,000 > 32,768 glyphs) evicts prior slot and retires it.
    ts.begin_frame();
    let flat_before = ts.glyph_cache.flattened;
    let got_big = cached_lines(&mut ts, &layout, 0..35, [2.0, 3.0], 1.0, true);
    let want_big = direct_lines(&mut ts, &layout, 0..35, [2.0, 3.0], 1.0, true);
    assert_eq!(got_big, want_big);
    assert_eq!(ts.glyph_cache.len(), 0, "prior slot must be evicted");
    assert_eq!(ts.glyph_cache.bytes(), 0, "bytes must return to zero");
    assert_eq!(ts.glyph_cache.flattened, flat_before, "oversized band must not flatten");
    assert_eq!(Rc::weak_count(&layout), 0, "evicted slot must drop Weak<Layout>");
    assert_eq!(ts.glyph_cache.spare_ring_len(), 1, "evicted buffers should retire to spare_ring");
    assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
}

/// When the same layout has cached entries under sibling ink keys, an oversized band request
/// forgets every entry for that layout (even when queried under a different ink) so zero
/// `Weak<Layout>` handles remain and byte/gauge accounting stays exact.
#[test]
fn oversized_band_evicts_sibling_ink_keys_and_drops_all_weak_refs() {
    let mut ts = TextSystem::default();
    let line = format!("{}\n", "a".repeat(1_000));
    let doc = line.repeat(36);
    let layout = owned_layout(&mut ts, &doc, &[], 1.0);
    assert!(layout.len() >= 36);

    // Populate two distinct ink entries for the same layout (one line = 1,000 glyphs each,
    // staying comfortably under the 128 KiB wasm32 spare_ring budget across both entries).
    ts.set_glyph_inks(Color::WHITE, &[]);
    let _ = cached_lines(&mut ts, &layout, 0..1, [0.0, 0.0], 1.0, false);
    ts.set_glyph_inks(Color::BLACK, &[]);
    let _ = cached_lines(&mut ts, &layout, 0..1, [0.0, 0.0], 1.0, false);
    assert_eq!(ts.glyph_cache.len(), 2, "two sibling ink entries cached");
    assert_eq!(Rc::weak_count(&layout), 2, "two Weak<Layout> handles held");

    // Query an oversized band under a third uncached ink: layout-wide forget must evict both
    // sibling entries so Rc::weak_count drops to 0.
    ts.begin_frame();
    ts.set_glyph_inks(Color { r: 0.4, g: 0.5, b: 0.6, a: 1.0 }, &[]);
    let flat_before = ts.glyph_cache.flattened;
    let got = cached_lines(&mut ts, &layout, 0..35, [1.0, 2.0], 1.0, true);
    let want = direct_lines(&mut ts, &layout, 0..35, [1.0, 2.0], 1.0, true);
    assert_eq!(got, want);
    assert_eq!(ts.glyph_cache.len(), 0, "all sibling ink entries must be evicted");
    assert_eq!(ts.glyph_cache.bytes(), 0);
    assert_eq!(ts.glyph_cache.flattened, flat_before);
    assert_eq!(Rc::weak_count(&layout), 0, "zero Weak<Layout> handles may remain");
    assert_eq!(ts.glyph_cache.spare_ring_len(), 2, "both evicted entries retire to spare_ring");
    assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());

    // Re-populate both sibling inks and trigger oversized band on an already-cached ink key too.
    ts.begin_frame();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let _ = cached_lines(&mut ts, &layout, 0..1, [0.0, 0.0], 1.0, false);
    ts.set_glyph_inks(Color::BLACK, &[]);
    let _ = cached_lines(&mut ts, &layout, 0..1, [0.0, 0.0], 1.0, false);
    assert_eq!(ts.glyph_cache.len(), 2);
    assert_eq!(Rc::weak_count(&layout), 2);

    ts.begin_frame();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let got2 = cached_lines(&mut ts, &layout, 0..35, [3.0, 4.0], 1.0, false);
    let want2 = direct_lines(&mut ts, &layout, 0..35, [3.0, 4.0], 1.0, false);
    assert_eq!(got2, want2);
    assert_eq!(ts.glyph_cache.len(), 0, "matching + sibling ink entries must both be evicted");
    assert_eq!(ts.glyph_cache.bytes(), 0);
    assert_eq!(Rc::weak_count(&layout), 0);
    assert_eq!(ts.glyph_cache.gauge_bytes(), ts.glyph_cache.retained_bytes());
}

/// Oversized direct fallback and boundary-admitted entries match `glyphs_in_lines` bit-for-bit
/// across `bytes ∈ {false, true}`, coloured spans, scale `k != 1.0`, glides, and atlas eviction.
#[test]
fn oversized_and_boundary_parity_across_bytes_spans_scale_glide_and_eviction() {
    let mut ts = TextSystem::default();
    let spans = [
        Span::new(0, 12_000).color(Color { r: 0.9, g: 0.25, b: 0.2, a: 1.0 }),
        Span::new(12_000, 24_000).color(Color { r: 0.2, g: 0.8, b: 0.35, a: 1.0 }),
        Span::new(24_000, 36_000).color(Color { r: 0.25, g: 0.45, b: 0.95, a: 1.0 }),
    ];
    let text = "a".repeat(36_000);
    let over = owned_layout(&mut ts, &text, &spans, 1.0);
    assert_eq!(over.len(), 1);

    let cases = [
        (false, 1.0f32, [0.0f32, 0.0], [0.0f32, 0.0]),
        (true, 1.0, [11.35, -7.6], [0.0, 0.0]),
        (false, 1.5, [4.25, 9.5], [0.25, -0.5]),
        (true, 0.75, [-3.5, 14.125], [-0.25, 0.25]),
    ];
    for (idx, (bytes, k, origin, glide)) in cases.into_iter().enumerate() {
        ts.begin_frame();
        if idx == 2 {
            ts.atlas.evict_page(0);
            let filler = ts.layout_rich("QXZJ qxzj 98765 @#%&", &[], TextStyle::new(23.0, 700.0), 2.0, None);
            let mut scratch = Vec::new();
            ts.glyphs_in_lines(&filler, 0..filler.len(), [0.0, 0.0], 1.0, false, &mut scratch);
        }
        // `begin_frame()` clears `ink_spans`, so set coloured spans after it on every frame.
        ts.set_glyph_inks(Color::WHITE, &spans);
        ts.set_glide(glide);
        let got = cached_lines(&mut ts, &over, 0..1, origin, k, bytes);
        let want = direct_lines(&mut ts, &over, 0..1, origin, k, bytes);
        assert_eq!(got, want, "case {idx}: oversized direct parity failed");
        assert!(
            got.iter().any(|q| q[6] == 1)
                && got.iter().any(|q| q[6] == 2)
                && got.iter().any(|q| q[6] == 3),
            "case {idx}: all three coloured spans must be active during parity check"
        );
        assert_eq!(ts.glyph_cache.len(), 0);
        assert_eq!(ts.glyph_cache.flattened, 0);
        assert_eq!(Rc::weak_count(&over), 0);
    }
    ts.set_glide([0.0, 0.0]);

    // Boundary-admitted 32,768-glyph entry also stays bit-exact across scale, glide, and eviction.
    let exact_spans = [
        Span::new(0, 10_000).color(Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }),
        Span::new(10_000, 20_000).color(Color { r: 0.2, g: 0.75, b: 0.5, a: 1.0 }),
    ];
    let exact_text = "a".repeat(MAX_ENTRY_GLYPHS);
    let exact = owned_layout(&mut ts, &exact_text, &exact_spans, 1.0);
    ts.set_glyph_inks(Color::WHITE, &exact_spans);
    let before = cached_lines(&mut ts, &exact, 0..1, [0.0, 0.0], 1.0, true);
    assert!(
        before.iter().any(|q| q[6] == 1) && before.iter().any(|q| q[6] == 2),
        "coloured spans must be active on initial boundary paint"
    );
    assert_eq!(ts.glyph_cache.len(), 1);

    ts.begin_frame();
    ts.atlas.evict_page(0);
    let filler = ts.layout_rich("QXZJ qxzj 98765 @#%&", &[], TextStyle::new(23.0, 700.0), 2.0, None);
    let mut scratch = Vec::new();
    ts.glyphs_in_lines(&filler, 0..filler.len(), [0.0, 0.0], 1.0, false, &mut scratch);
    ts.set_glyph_inks(Color::WHITE, &exact_spans);
    let want_after = direct_lines(&mut ts, &exact, 0..1, [0.0, 0.0], 1.0, true);
    assert_ne!(want_after, before, "atlas masks moved after eviction");
    let got_after = cached_lines(&mut ts, &exact, 0..1, [0.0, 0.0], 1.0, true);
    assert_eq!(got_after, want_after, "admitted boundary entry must follow atlas eviction");
    assert!(
        got_after.iter().any(|q| q[6] == 1) && got_after.iter().any(|q| q[6] == 2),
        "coloured spans must remain active after eviction"
    );

    // Settled raster scale change (`k = 1.5`) + glide stays bit-exact.
    ts.begin_frame();
    ts.begin_frame();
    ts.set_glyph_inks(Color::WHITE, &exact_spans);
    ts.set_glide([0.25, -0.5]);
    let got_scaled = cached_lines(&mut ts, &exact, 0..1, [5.5, 8.25], 1.5, true);
    let want_scaled = direct_lines(&mut ts, &exact, 0..1, [5.5, 8.25], 1.5, true);
    assert_eq!(got_scaled, want_scaled, "scaled + glided boundary entry must match direct");
    assert!(
        got_scaled.iter().any(|q| q[6] == 1) && got_scaled.iter().any(|q| q[6] == 2),
        "coloured spans must remain active at k = 1.5 + glide"
    );
    ts.set_glide([0.0, 0.0]);
}

/// Multi-line scrolling that would push `entry.glyphs.len() + unflat_glyphs` past `MAX_ENTRY_GLYPHS`
/// pre-clears the entry once up front so the visible band flattens once into `<= MAX_ENTRY_GLYPHS`,
/// hits on replay, and grows incrementally with exact capacity when the delta fits.
#[test]
fn multiline_scrolling_preclears_without_double_flattening() {
    let mut ts = TextSystem::default();
    ts.set_glyph_inks(Color::WHITE, &[]);
    let line = format!("{}\n", "a".repeat(1_000));
    let doc = line.repeat(60);
    let layout = owned_layout(&mut ts, &doc, &[], 1.0);
    assert!(layout.len() >= 60);

    // Frame 0: lines 0..25 (25,000 glyphs).
    let got0 = cached_lines(&mut ts, &layout, 0..25, [0.0, 0.0], 1.0, false);
    let want0 = direct_lines(&mut ts, &layout, 0..25, [0.0, 0.0], 1.0, false);
    assert_eq!(got0, want0);
    assert_eq!(ts.glyph_cache.len(), 1);
    assert_eq!(ts.glyph_cache.flattened, 25);
    {
        let e = ts.glyph_cache.entries.values().next().unwrap();
        assert_eq!(e.glyphs.len(), 25_000);
        assert!(e.glyphs.capacity() >= 25_000 && e.glyphs.capacity() <= MAX_ENTRY_GLYPHS);
    }
    assert!(ts.glyph_cache.bytes() <= MAX_BYTES);

    // Frame 1: scroll to overlapping band 20..45 (5 cached + 20 unflattened -> 25k + 20k > 32,768).
    // Must pre-clear up front and flatten 20..45 once (25 lines, total 50), not accumulate 45k.
    ts.begin_frame();
    let got1 = cached_lines(&mut ts, &layout, 20..45, [0.0, -200.0], 1.0, true);
    let want1 = direct_lines(&mut ts, &layout, 20..45, [0.0, -200.0], 1.0, true);
    assert_eq!(got1, want1);
    assert_eq!(ts.glyph_cache.flattened, 50, "must pre-clear and flatten 20..45 exactly once");
    {
        let e = ts.glyph_cache.entries.values().next().unwrap();
        assert_eq!(e.glyphs.len(), 25_000);
        assert!(e.glyphs.capacity() >= 25_000 && e.glyphs.capacity() <= MAX_ENTRY_GLYPHS);
        assert_eq!(e.lines[0].0, UNFLAT, "pre-clear dropped scrolled-off lines");
    }
    assert!(ts.glyph_cache.bytes() <= MAX_BYTES);

    // Frame 2: repaint 20..45 -> fast-path replay, zero new flattens.
    ts.begin_frame();
    let got2 = cached_lines(&mut ts, &layout, 20..45, [0.0, -200.0], 1.0, false);
    let want2 = direct_lines(&mut ts, &layout, 20..45, [0.0, -200.0], 1.0, false);
    assert_eq!(got2, want2);
    assert_eq!(ts.glyph_cache.flattened, 50, "steady replay must not double-flatten");

    // Frame 3: incremental scroll to 25..50 (+5 unflattened -> 25k + 5k = 30,000 <= 32,768).
    // Keeps existing flattened lines, flattens only 45..50 (+5 -> 55), reserves exact capacity.
    ts.begin_frame();
    let got3 = cached_lines(&mut ts, &layout, 25..50, [0.0, -250.0], 1.0, true);
    let want3 = direct_lines(&mut ts, &layout, 25..50, [0.0, -250.0], 1.0, true);
    assert_eq!(got3, want3);
    assert_eq!(ts.glyph_cache.flattened, 55, "incremental scroll must only flatten new lines");
    {
        let e = ts.glyph_cache.entries.values().next().unwrap();
        assert_eq!(e.glyphs.len(), 30_000);
        assert!(e.glyphs.capacity() >= 30_000 && e.glyphs.capacity() <= MAX_ENTRY_GLYPHS);
    }
    assert!(ts.glyph_cache.bytes() <= MAX_BYTES);
    assert_eq!(
        ts.glyph_cache.bytes(),
        ts.glyph_cache.entries.values().map(Entry::size).sum::<usize>()
    );
}