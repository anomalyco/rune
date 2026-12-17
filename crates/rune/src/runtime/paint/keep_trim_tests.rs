//! Unit tests for packed `PaintRec` layout (`<= 64 B`), sparse side-table range round-trips,
//! `swap_twin` capacity isolation, `trim_unused` / `rest` twin shrinking (including retained
//! keep slots), `PAINT_GAUGE` (`retained_bytes`) accounting, and full reuse/scroll-shift parity.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::*;
use crate::{
    Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, Pixels, Runtime, ScrollSpec, SurfaceFit,
    TextStyle, col, el, row, text,
};

const BG: Color = Color { r: 0.08, g: 0.09, b: 0.12, a: 1.0 };
const CARD: Color = Color { r: 0.16, g: 0.20, b: 0.28, a: 1.0 };
const ACCENT: Color = Color { r: 0.30, g: 0.62, b: 0.94, a: 1.0 };

const DOT_STOPS: &[(f32, f32)] = &[
    (0.0, 1.0),
    (0.33, 0.4),
    (0.66, 0.8),
    (1.0, 1.0),
];

const TEST_DOTS: &[DotCycleDot] = &[
    DotCycleDot {
        x: 4.0,
        y: 8.0,
        size: 3.0,
        radius: 0.5,
        still: 0.4,
        cycle: Some(Cycle {
            period: 1.2,
            phase: 0.0,
            stops: DOT_STOPS,
            still: 0.4,
            fps: 30.0,
        }),
    },
    DotCycleDot {
        x: 12.0,
        y: 8.0,
        size: 3.0,
        radius: 0.5,
        still: 0.6,
        cycle: Some(Cycle {
            period: 1.2,
            phase: 0.5,
            stops: DOT_STOPS,
            still: 0.6,
            fps: 30.0,
        }),
    },
];

#[test]
fn paint_rec_fits_in_one_cache_line_and_round_trips_sparse_ranges() {
    assert!(
        std::mem::size_of::<PaintRec>() <= 64,
        "PaintRec must fit in one 64-byte cache line, got {} B",
        std::mem::size_of::<PaintRec>()
    );
    assert_eq!(std::mem::size_of::<PaintRec>(), 48);

    // 1. All-empty ranges with zero glyphs and inline inst_len allocate zero side-table slots.
    let mut extras = Vec::new();
    let mut empty = PaintRec::default();
    empty.store_ranges(&mut extras, [[5, 5], [2, 2], [1, 1], [3, 3], [0, 0], [4, 4], [7, 7]], 0, 0);
    assert!(extras.is_empty(), "empty secondary ranges must not push into rec_extras");
    assert_eq!(empty.range_mask, 0);
    assert_eq!(empty.glyphs(&extras), 0);
    assert_eq!(empty.inst(&extras), [0, 0]);
    assert_eq!(empty.hits(&extras), [0, 0]);
    assert_eq!(empty.wheel(&extras), [0, 0]);
    assert_eq!(empty.overlay(&extras), [0, 0]);
    assert_eq!(empty.help(&extras), [0, 0]);
    assert_eq!(empty.drop_hits(&extras), [0, 0]);
    assert_eq!(empty.pages(&extras), [0, 0]);
    assert_eq!(empty.images(&extras), [0, 0]);

    // 2. Non-empty `help` with empty `hits` still records `hits[0]`; non-zero glyphs uses RANGE_GLYPHS.
    let mut help_only = PaintRec {
        id: NodeId(7),
        inst_start: 10,
        end: 3,
        ..PaintRec::default()
    };
    help_only.set_keep(true);
    help_only.set_fits(true);
    help_only.set_own_hit(true);
    help_only.store_ranges(
        &mut extras,
        [[42, 42], [0, 0], [0, 0], [3, 4], [0, 0], [8, 10], [0, 0]],
        12,
        14,
    );
    assert_eq!(extras.len(), 4, "hits (for help seq), help, pages, and RANGE_GLYPHS are stored");
    assert!(help_only.keep());
    assert!(help_only.fits());
    assert!(help_only.own_hit());
    assert_eq!(help_only.inst(&extras), [10, 14]);
    assert_eq!(help_only.glyphs(&extras), 12);
    assert_eq!(help_only.hits(&extras), [42, 42]);
    assert_eq!(help_only.help(&extras), [3, 4]);
    assert_eq!(help_only.pages(&extras), [8, 10]);
    assert_eq!(help_only.wheel(&extras), [0, 0]);
    assert_eq!(help_only.images(&extras), [0, 0]);

    // 3. Rebase into a fresh side table shifts every present range and preserves glyphs & flags.
    let bases: KeepBases = [100, 200, 300, 400, 500, 600, 700, 800];
    let root_starts = help_only.extra_starts(&extras);
    let mut cur_extras = Vec::new();
    let rebased = help_only.rebase(
        help_only.inst_start,
        root_starts,
        bases,
        &extras,
        &mut cur_extras,
        1,
        5,
        2,
        0xCAFE,
    );
    assert_eq!(rebased.inst(&cur_extras), [100, 104]);
    assert_eq!(rebased.end, 7);
    assert_eq!(rebased.glyphs(&cur_extras), 12);
    assert!(rebased.keep());
    assert!(rebased.fits());
    assert!(rebased.own_hit());
    assert_eq!(rebased.hits(&cur_extras), [200, 200]);
    assert_eq!(rebased.help(&cur_extras), [500, 501]);
    assert_eq!(rebased.pages(&cur_extras), [700, 702]);

    // 3b. Overflowing inst_len >= u16::MAX spills inst_end into RANGE_GLYPHS and rebases accurately.
    let mut big_extras = Vec::new();
    let mut big = PaintRec { id: NodeId(9), inst_start: 100, end: 20, ..PaintRec::default() };
    big.set_keep(true);
    big.set_capture_slot(7);
    let big_end = 100 + u32::from(u16::MAX) + 500;
    big.store_ranges(&mut big_extras, [[0, 0]; 7], 4321, big_end);
    assert_eq!(big.inst_len, INST_LEN_OVERFLOW);
    assert_eq!(big.capture_slot(), 7);
    assert_eq!(big.inst(&big_extras), [100, big_end]);
    assert_eq!(big.glyphs(&big_extras), 4321);
    let mut big_cur = Vec::new();
    let big_rebased = big.rebase(
        big.inst_start, [0; 7], [250, 0, 0, 0, 0, 0, 0, 0], &big_extras, &mut big_cur, 0, 0, 0, 0xBEEF,
    );
    assert_eq!(big_rebased.inst(&big_cur), [250, big_end + 150]);
    assert_eq!(big_rebased.glyphs(&big_cur), 4321);
    assert_eq!(big_rebased.capture_slot(), super::retained::keep::ACTIVE_CAPTURE_SLOT);

    // 4. Retained capture hit rebasing leaves `pages`, `images`, and `glyphs` untouched.
    let mut ret_extras = Vec::new();
    let mut ret_rec = PaintRec::default();
    ret_rec.store_ranges(
        &mut ret_extras,
        [[10, 14], [4, 6], [2, 3], [5, 7], [0, 0], [9, 11], [1, 2]],
        0,
        0,
    );
    ret_rec.rebase_retained_hit_ranges(&mut ret_extras, [10, 4, 2, 5, 0]);
    assert_eq!(ret_rec.hits(&ret_extras), [0, 4]);
    assert_eq!(ret_rec.wheel(&ret_extras), [0, 2]);
    assert_eq!(ret_rec.overlay(&ret_extras), [0, 1]);
    assert_eq!(ret_rec.help(&ret_extras), [0, 2]);
    assert_eq!(ret_rec.pages(&ret_extras), [9, 11]);
    assert_eq!(ret_rec.images(&ret_extras), [1, 2]);
}

#[test]
fn swap_twin_and_rest_shrink_both_twins_and_retained_keep_after_peak_spike() {
    // 1. `swap_twin` must reserve only `was.len()`, never copying stale peak `was.capacity()`.
    let mut cur: Vec<u32> = Vec::with_capacity(16_384);
    cur.resize(500, 1);
    let mut prev: Vec<u32> = Vec::with_capacity(64);
    swap_twin(&mut cur, &mut prev, true, 64);
    assert_eq!(prev.len(), 500);
    assert_eq!(cur.len(), 0);
    assert!(
        cur.capacity() >= 500 && cur.capacity() <= 1_024,
        "swap_twin must reserve live len (500), not stale peak capacity (16384), got {}",
        cur.capacity()
    );

    // 2. Peak spike (16,000 -> 500 items) across PaintKeep twins + RetainedKeepState.
    let mut k = PaintKeep::default();
    k.recs.reserve_exact(16_000);
    k.recs.resize(500, PaintRec::default());
    k.prev.reserve_exact(16_000);
    k.prev.resize(16_000, PaintRec::default());
    k.rec_extras.reserve_exact(16_000);
    k.rec_extras.resize(400, [0, 1]);
    k.prev_rec_extras.reserve_exact(16_000);
    k.prev_rec_extras.resize(16_000, [0, 1]);
    k.shift.reserve_exact(16_000);
    k.shift.resize(500, shift::ShiftRec::default());
    k.prev_shift.reserve_exact(16_000);
    k.prev_shift.resize(16_000, shift::ShiftRec::default());
    k.instances.reserve_exact(16_000);
    k.marks.reserve_exact(16_000);
    k.hits.reserve_exact(16_000);
    k.wheel.reserve_exact(16_000);
    for id in 0..16_000u64 {
        k.by_id.insert(NodeId(id), id as u32);
    }
    k.retained.seed_peak_for_test(64, 16_000, 2, 500);

    let peak_bytes = k.retained_bytes();
    assert!(
        peak_bytes > 2 * 1024 * 1024,
        "expected peak PaintKeep bytes > 2 MiB before trim, got {peak_bytes}"
    );

    // (a) Periodic active trim (`idle_rest = false`) after 16,000 -> 500 spike: BOTH live buffers
    // and cleared previous-frame twins shrink tightly to 1.125x quantized (~576), never 16,000.
    k.rest(500, 500, (500, 500), 500, false);

    assert_eq!(k.recs.len(), 500, "active trim preserves live recs");
    assert!(k.recs.capacity() <= 750, "recs shrank to <= 1.5x live (750), got {}", k.recs.capacity());
    assert!(k.prev.capacity() >= 500 && k.prev.capacity() <= 750, "prev twin shrank to 1.5x live (~750), got {}", k.prev.capacity());
    assert!(k.rec_extras.capacity() <= 600, "rec_extras shrank to <= 1.5x live (600), got {}", k.rec_extras.capacity());
    assert!(k.prev_rec_extras.capacity() >= 400 && k.prev_rec_extras.capacity() <= 600, "prev_rec_extras shrank to 1.5x live (~600), got {}", k.prev_rec_extras.capacity());
    assert!(k.shift.capacity() <= 750, "shift shrank to <= 1.5x live (750), got {}", k.shift.capacity());
    assert!(k.prev_shift.capacity() >= 500 && k.prev_shift.capacity() <= 750, "prev_shift shrank to 1.5x live (~750), got {}", k.prev_shift.capacity());
    assert!(k.instances.capacity() >= 500 && k.instances.capacity() <= 750, "instances twin shrank to 1.5x live (~750), got {}", k.instances.capacity());
    assert!(k.hits.capacity() >= 500 && k.hits.capacity() <= 750, "hits twin shrank to 1.5x live (~750), got {}", k.hits.capacity());
    assert!(k.wheel.capacity() >= 500 && k.wheel.capacity() <= 750, "wheel twin shrank to 1.5x live (~750), got {}", k.wheel.capacity());
    assert!(k.by_id.capacity() <= 128, "cleared by_id map shrank, got {}", k.by_id.capacity());

    let [slots_cap, hits_cap, wheel_cap, help_cap, ov_cap] = k.retained.twin_capacities();
    assert!(slots_cap.0 <= 8 && slots_cap.1 <= 8, "retained slots twins shrank: {slots_cap:?}");
    assert!(hits_cap.0 <= 750 && hits_cap.1 >= 500 && hits_cap.1 <= 750, "retained hits twins shrank to 1.5x live: {hits_cap:?}");
    assert!(wheel_cap.0 <= 32 && wheel_cap.1 <= 32, "retained wheel twins shrank: {wheel_cap:?}");
    assert!(help_cap.0 <= 32 && help_cap.1 <= 32, "retained help twins shrank: {help_cap:?}");
    assert!(ov_cap.0 <= 32 && ov_cap.1 <= 32, "retained overlay twins shrank: {ov_cap:?}");

    let trimmed_bytes = k.retained_bytes();
    assert!(
        trimmed_bytes < peak_bytes / 6,
        "retained_bytes must drop sharply after trim (peak={peak_bytes}, trimmed={trimmed_bytes})"
    );
    // Verify `rec_extras` capacity is accurately reflected in `retained_bytes`.
    let cap_before = k.rec_extras.capacity();
    let before_extra = k.retained_bytes();
    k.rec_extras.reserve_exact(4_096);
    let cap_after = k.rec_extras.capacity();
    let after_extra = k.retained_bytes();
    assert_eq!(
        after_extra - before_extra,
        (cap_after - cap_before) * std::mem::size_of::<[u32; 2]>(),
        "retained_bytes must track rec_extras capacity exactly"
    );

    // (b) Steady 2,000-node active trim preserves working-set twin capacity (zero 30s sawtooth).
    let mut steady = PaintKeep::default();
    steady.recs.reserve_exact(2_000);
    steady.recs.resize(2_000, PaintRec::default());
    steady.prev.reserve_exact(2_000);
    steady.prev.resize(2_000, PaintRec::default());
    steady.rec_extras.reserve_exact(1_000);
    steady.rec_extras.resize(1_000, [0, 1]);
    steady.prev_rec_extras.reserve_exact(1_000);
    steady.shift.reserve_exact(2_000);
    steady.shift.resize(2_000, shift::ShiftRec::default());
    steady.prev_shift.reserve_exact(2_000);
    steady.instances.reserve_exact(2_000);
    steady.by_id.reserve(500);
    steady.retained.seed_peak_for_test(4, 2_000, 2, 2_000);

    steady.rest(2_000, 2_000, (2_000, 2_000), 2_000, false);
    assert!(steady.recs.capacity() >= 2_000, "steady active trim keeps live recs warm");
    assert!(steady.prev.capacity() >= 2_000, "steady active trim keeps prev twin >= 2000 (no sawtooth), got {}", steady.prev.capacity());
    assert!(steady.rec_extras.capacity() >= 1_000 && steady.prev_rec_extras.capacity() >= 1_000);
    assert!(steady.shift.capacity() >= 2_000 && steady.prev_shift.capacity() >= 2_000);
    assert!(steady.instances.capacity() >= 2_000);
    let [_, steady_hits, _, _, _] = steady.retained.twin_capacities();
    assert!(steady_hits.0 >= 2_000 && steady_hits.1 >= 2_000, "steady retained hits stay warm: {steady_hits:?}");

    // (c) Idle `rest(true)` drops cleared twins down to tight <= 64 / 0 floors.
    steady.rest(2_000, 2_000, (2_000, 2_000), 2_000, true);
    assert!(steady.prev.capacity() <= 64, "idle rest drops prev to <= 64, got {}", steady.prev.capacity());
    assert!(steady.prev_rec_extras.capacity() <= 64, "idle rest drops prev_rec_extras to <= 64, got {}", steady.prev_rec_extras.capacity());
    assert!(steady.prev_shift.capacity() <= 64, "idle rest drops prev_shift to <= 64, got {}", steady.prev_shift.capacity());
    assert!(steady.instances.capacity() <= 64, "idle rest drops instances to <= 64, got {}", steady.instances.capacity());
    assert_eq!(steady.by_id.capacity(), 0, "idle rest drops by_id to 0");
    let [idle_slots, idle_hits, idle_wheel, idle_help, idle_ov] = steady.retained.twin_capacities();
    assert_eq!(idle_slots.1, 0);
    assert_eq!(idle_hits.1, 0);
    assert_eq!(idle_wheel.1, 0);
    assert_eq!(idle_help.1, 0);
    assert_eq!(idle_ov.1, 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn runtime_trim_unused_shrinks_paint_keep_twins_and_retained_slots_after_peak_spike() {
    use crate::present::{PopulatedRange, RetainedLayerId, RetainedLayerSpec, ScrollConfig};

    struct SpikeState {
        count: usize,
        tick: u32,
    }

    fn view(s: &SpikeState, _: &mut Cx<SpikeState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(91)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 4_000.0), 0.0),
        );
        let mut list = col().key("list").w_full().gap(2.0);
        for i in 0..s.count {
            list = list.child(
                row()
                    .key(format!("r-{i}"))
                    .size(220.0, 20.0)
                    .fill(CARD)
                    .on_press(|st: &mut SpikeState| st.tick += 1)
                    .child(text(format!("Row {i}")).key(format!("t-{i}")).color(Color::WHITE)),
            );
        }
        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroller")
                .size(240.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
                .retained_layer(spec),
        )
    }

    let dt = 1.0 / 60.0;
    let mut rt = Runtime::new(SpikeState { count: 800, tick: 0 }, view, (260.0, 220.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.frame(dt);
    let peak_recs_cap = rt.core().paint.keep.or_init().recs.capacity();
    let peak_bytes = rt.core().paint.keep.or_init().retained_bytes();
    assert!(peak_recs_cap >= 1_600, "expected >= 1600 peak nodes, got {peak_recs_cap}");

    // Drop to a compact view and run two frames so both ping-pong twins see the smaller tree.
    rt.update(|s, _| s.count = 12);
    for _ in 0..3 {
        rt.frame(dt);
    }

    rt.core_mut().trim_unused();

    let live_nodes = rt.core().tree.nodes.len();
    let expected_cap = live_nodes.saturating_add(live_nodes / 2).max(64);
    let k = rt.core().paint.keep.or_init();
    assert!(
        k.recs.capacity() <= expected_cap,
        "recs.capacity {} exceeded 1.5x live ({expected_cap})",
        k.recs.capacity()
    );
    assert!(
        k.prev.capacity() <= expected_cap,
        "prev.capacity {} must shrink to <= 1.5x live ({expected_cap})",
        k.prev.capacity()
    );
    let steady_extras = k.rec_extras.len();
    let expected_extras_cap = if steady_extras == 0 {
        64
    } else {
        steady_extras
            .saturating_add((steady_extras >> 3).max(16))
            .max(64)
            .div_ceil(64)
            * 64
    };
    assert!(
        k.rec_extras.capacity() <= expected_extras_cap,
        "rec_extras.capacity {} exceeded quantized headroom ({expected_extras_cap})",
        k.rec_extras.capacity()
    );
    assert!(
        k.prev_rec_extras.capacity() <= expected_extras_cap,
        "prev_rec_extras.capacity {} exceeded quantized headroom ({expected_extras_cap})",
        k.prev_rec_extras.capacity()
    );
    let [_, ret_hits, _, _, _] = k.retained.twin_capacities();
    assert!(ret_hits.0 <= expected_cap && ret_hits.1 <= expected_cap, "retained hits twins must shrink: {ret_hits:?}");
    assert!(k.retained_bytes() < peak_bytes / 4);

    // First post-trim paint frame reuses kept subtrees cleanly, matches forced-fresh bit-for-bit,
    // and never re-inflates capacities back to peak.
    rt.set_paint_keep_copies(true);
    rt.update(|s, _| s.tick += 1);
    rt.frame(dt);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(
        rt.core().paint.keep.or_init().last_kept > 0,
        "first post-trim paint frame must hit PaintKeep reuse, got {}",
        rt.core().paint.keep.or_init().last_kept
    );
    let kept_inst = bytemuck::cast_slice::<Instance, u8>(&rt.core().instances).to_vec();
    let kept_hits = rt.core().hit.hits.clone();
    // Same-frame `build()` forces PaintKeep off (fresh repaint on the same atlas & clock).
    rt.core_mut().build();
    assert_eq!(kept_inst, bytemuck::cast_slice::<Instance, u8>(&rt.core().instances), "post-trim keep copy matches fresh instances");
    assert_eq!(kept_hits, rt.core().hit.hits, "post-trim keep copy matches fresh hits");

    rt.frame(dt);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert!(rt.core().paint.keep.or_init().recs.capacity() <= expected_cap * 2);
    assert!(rt.core().paint.keep.or_init().prev.capacity() <= expected_cap * 2);
    assert!(rt.core().paint.keep.or_init().recs.capacity() < peak_recs_cap / 4);
    assert!(rt.core().paint.keep.or_init().prev.capacity() < peak_recs_cap / 4);

    // Idle `rest()` drops cleared previous-frame twins down to <= 64 / 0.
    rt.rest();
    assert!(rt.core().paint.keep.or_init().prev.capacity() <= 64);
    assert_eq!(rt.core().paint.keep.or_init().retained.twin_capacities()[1].1, 0);
}

#[test]
fn packed_paint_rec_preserves_clips_transforms_dot_cycles_and_scroll_shift_parity() {
    struct RichState {
        px: Pixels,
        badge_tick: u32,
        clicks: usize,
    }

    fn view(s: &RichState, _: &mut Cx<RichState>) -> El {
        let mut list = col().key("list").w_full().gap(6.0).padding(8.0);
        for i in 0..16usize {
            let label = if i == 0 {
                format!("Live row {}", s.badge_tick)
            } else {
                format!("Steady row {i}")
            };
            let mut card = row()
                .key(format!("card-{i}"))
                .size(260.0, 36.0)
                .padding(4.0)
                .gap(6.0)
                .fill(CARD)
                .on_press(|st: &mut RichState| st.clicks += 1);
            if i % 2 == 0 {
                card = card.clip_rounded(6.0);
            }
            card = card
                .child(text(label).key(format!("lbl-{i}")).font(TextStyle::new(13.0, 400.0)).color(Color::WHITE))
                .child(el().key(format!("tip-{i}")).size(14.0, 14.0).fill(ACCENT).help(format!("Tip {i}")))
                .child(el().key(format!("ov-{i}")).size(10.0, 10.0).hit());
            if i == 2 {
                card = card.child(
                    el().key("spin-2").size(16.0, 16.0).pixel_snap(false).dot_cycle(DotCycle {
                        view: 16.0,
                        color: ACCENT,
                        fps: 30.0,
                        dots: TEST_DOTS,
                        essential: false,
                    }),
                );
            }
            if i == 3 {
                card = card.child(el().key("rot-3").size(16.0, 16.0).fill(ACCENT).rotate(0.35));
            }
            if i == 4 {
                card = card.child(el().key("img-4").size(16.0, 16.0).pixels_fit(&s.px, SurfaceFit::Fit));
            }
            list = list.child(card);
        }

        el().w_full().h_full().fill(BG).child(
            col()
                .key("scroll")
                .absolute(8.0, 8.0)
                .size(280.0, 220.0)
                .fill(BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let make = || {
        let px = Pixels::new();
        px.set(4, 4, [20, 180, 90, 255].repeat(16));
        Runtime::new(RichState { px, badge_tick: 0, clicks: 0 }, view, (300.0, 240.0), Env::new(true, 1.0))
    };

    let (mut strict, mut copy, mut fresh) = (make(), make(), make());
    strict.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;

    let dt = 1.0 / 60.0;
    for r in [&mut strict, &mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(dt);
    }

    let assert_parity = |copy: &Runtime<RichState>, fresh: &Runtime<RichState>, label: &str| {
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "{label}: instances differ"
        );
        assert_eq!(copy.core().hit.hits, fresh.core().hit.hits, "{label}: hits differ");
        assert_eq!(copy.core().hit.wheel_hits, fresh.core().hit.wheel_hits, "{label}: wheel_hits differ");
        assert_eq!(copy.core().hit.overlay_hits, fresh.core().hit.overlay_hits, "{label}: overlay_hits differ");
        assert_eq!(copy.core().hit.help_hits, fresh.core().hit.help_hits, "{label}: help_hits differ");
        assert_eq!(copy.core().paint.drawn, fresh.core().paint.drawn, "{label}: drawn differ");
        assert_eq!(copy.stats.glyphs, fresh.stats.glyphs, "{label}: glyph counts differ");
    };

    // 1. Unshifted keep copies across sibling mutation (dot cycle + clip + rotate + pixels + help + overlay).
    for step in 1..=3u32 {
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|s, _| s.badge_tick = step);
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_eq!(strict.paint_keep_mismatches(), 0, "unshifted step {step}");
        assert!(copy.core().paint.keep.or_init().last_kept >= 20, "unshifted step {step} must copy clean rows");
        assert_parity(&copy, &fresh, &format!("unshifted-{step}"));
    }

    // 2. Scroll-shifted keep copies via integer scroll steps.
    let mut saw_shifted_keep = false;
    #[cfg(debug_assertions)]
    let mut saw_nonzero_shift = false;
    for step in 1..=4u32 {
        let y = step as f32 * 16.0;
        for r in [&mut strict, &mut copy, &mut fresh] {
            r.update(|_, tx| tx.scroll_to_y("scroll", y));
        }
        strict.frame(dt);
        copy.frame(dt);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(dt);
        assert_eq!(strict.paint_keep_mismatches(), 0, "scroll step {step}");
        if copy.core().paint.keep.or_init().last_kept > 0 {
            saw_shifted_keep = true;
        }
        #[cfg(debug_assertions)]
        if strict
            .core()
            .paint
            .keep.or_init()
            .verify_shift
            .iter()
            .flatten()
            .any(|p| p.ddx_px != 0.0 || p.ddy_px != 0.0)
        {
            saw_nonzero_shift = true;
        }
        assert_parity(&copy, &fresh, &format!("scroll-{step}"));
    }
    assert!(saw_shifted_keep, "expected PaintKeep scroll-shift copies on steady scroll frames");
    #[cfg(debug_assertions)]
    assert!(saw_nonzero_shift, "expected nonzero scroll-shift translation in verify_shift");
}

#[test]
fn hit_state_and_paint_keep_rest_shrink_hit_twins_to_live_hits_and_keep_unused_marks_zero() {
    // 1. Direct HitState::rest + PaintKeep::rest on a 6,000-node tree with 100 hits & 5 wheel hits.
    let mut hit = crate::runtime::hit::HitState::new();
    hit.hits.reserve_exact(12_000);
    hit.hits.resize(100, (NodeId(1), [0.0, 0.0, 10.0, 10.0]));
    hit.wheel_hits.reserve_exact(12_000);
    hit.wheel_hits.resize(5, (NodeId(2), [0.0, 0.0, 100.0, 100.0]));
    hit.rest();
    assert_eq!(hit.hits.len(), 100);
    assert_eq!(hit.wheel_hits.len(), 5);
    assert!(
        hit.hits.capacity() <= 256,
        "HitState::hits must shrink to live hits (<= 256), not 2x live_nodes (12000), got {}",
        hit.hits.capacity()
    );
    assert!(
        hit.wheel_hits.capacity() <= 64,
        "HitState::wheel_hits must shrink to live wheel hits (<= 64), got {}",
        hit.wheel_hits.capacity()
    );

    let mut keep = PaintKeep::default();
    keep.hits.reserve_exact(12_000);
    keep.wheel.reserve_exact(12_000);
    keep.marks.reserve_exact(12_000);
    keep.rest(6_000, 6_000, (100, 5), 0, false);
    assert!(
        keep.hits.capacity() <= 256,
        "PaintKeep::hits active trim must follow live hits (<= 256), not 1.5x live_nodes (9000), got {}",
        keep.hits.capacity()
    );
    assert!(
        keep.wheel.capacity() <= 64,
        "PaintKeep::wheel active trim must follow live wheel hits (<= 64), got {}",
        keep.wheel.capacity()
    );
    assert_eq!(
        keep.marks.capacity(),
        0,
        "PaintKeep::marks must stay 0 capacity when live_marks == 0"
    );

    keep.hits.reserve_exact(12_000);
    keep.wheel.reserve_exact(12_000);
    keep.marks.reserve_exact(12_000);
    keep.rest(6_000, 6_000, (100, 5), 0, true);
    assert!(keep.hits.capacity() <= 64);
    assert!(keep.wheel.capacity() <= 32);
    assert_eq!(keep.marks.capacity(), 0);

    // 2. End-to-end Runtime with ~6,000 nodes, 20 clickable hits, 5 scroll containers (25 wheel
    //    hits), and default track_marks == false: marks stay 0 capacity and hit twins shrink tightly.
    struct DenseState {
        clicks: usize,
        marked: bool,
    }
    fn view(s: &DenseState, _: &mut Cx<DenseState>) -> El {
        let mut root = col().key("root").w_full().h_full().fill(BG);
        for g in 0..5usize {
            let mut group = col()
                .key(format!("scroll-{g}"))
                .size(200.0, 40.0)
                .scroll(ScrollSpec { stick_bottom: false });
            for r in 0..4usize {
                let idx = g * 4 + r;
                let mut item = el()
                    .key(format!("hit-{idx}"))
                    .size(180.0, 10.0)
                    .fill(CARD)
                    .on_press(|st: &mut DenseState| st.clicks += 1);
                if s.marked && idx == 0 {
                    item = item.mark(7);
                }
                group = group.child(item);
            }
            root = root.child(group);
        }
        // ~5,975 plain non-hit nodes to reach a 6,000-node tree.
        let mut filler = col().key("filler");
        for i in 0..5_975usize {
            filler = filler.child(el().key(format!("n-{i}")).size(1.0, 1.0));
        }
        root.child(filler)
    }

    let mut rt = Runtime::new(
        DenseState { clicks: 0, marked: false },
        view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.nodes.len() >= 6_000, "expected >= 6,000 nodes");
    assert!(!rt.core().track_marks);
    assert_eq!(rt.core().marks.capacity(), 0, "marks stay lazy (0 cap) when track_marks is off");
    assert_eq!(rt.core().paint.keep.or_init().marks.capacity(), 0);

    // Artificially inflate hit twins to simulate a post-spike peak before resting.
    rt.core_mut().hit.hits.reserve_exact(12_000);
    rt.core_mut().hit.wheel_hits.reserve_exact(12_000);
    rt.core_mut().paint.keep.or_insert().hits.reserve_exact(12_000);
    rt.core_mut().paint.keep.or_insert().wheel.reserve_exact(12_000);
    rt.rest();
    assert!(rt.core().hit.hits.capacity() <= 256, "got {}", rt.core().hit.hits.capacity());
    assert!(rt.core().hit.wheel_hits.capacity() <= 64, "got {}", rt.core().hit.wheel_hits.capacity());
    assert!(rt.core().paint.keep.or_init().hits.capacity() <= 64, "got {}", rt.core().paint.keep.or_init().hits.capacity());
    assert!(rt.core().paint.keep.or_init().wheel.capacity() <= 32, "got {}", rt.core().paint.keep.or_init().wheel.capacity());
    assert_eq!(rt.core().marks.capacity(), 0);
    assert_eq!(rt.core().paint.keep.or_init().marks.capacity(), 0);

    // Turning track_marks on populates marks; disabling -> rest() without an intervening frame ->
    // re-enabling invalidates PaintKeep so kept copies never drop mark 7.
    rt.core_mut().track_marks = true;
    rt.update(|s, _| s.marked = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().marks.len(), rt.core().instances.len());
    assert!(rt.core().marks.contains(&7));

    rt.core_mut().track_marks = false;
    rt.rest();
    assert_eq!(rt.core().marks.capacity(), 0, "marks freed on rest once track_marks turns off");
    assert_eq!(rt.core().paint.keep.or_init().marks.capacity(), 0, "PaintKeep::marks freed on rest");

    rt.core_mut().track_marks = true;
    rt.set_paint_keep_copies(true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().marks.len(), rt.core().instances.len());
    assert!(rt.core().marks.contains(&7), "re-enabling track_marks after rest must repaint mark 7");

    rt.core_mut().track_marks = false;
    rt.update(|s, _| s.marked = false);
    rt.frame(1.0 / 60.0);
    rt.rest();
    assert_eq!(rt.core().marks.capacity(), 0, "marks freed once track_marks turns off");
    assert_eq!(rt.core().paint.keep.or_init().marks.capacity(), 0, "PaintKeep::marks freed once track_marks turns off");
}

#[test]
fn twin_hysteresis_1_125x_avoids_doubling_on_streamed_growth_and_shrinks_symmetrically() {
    // 0. Small floors (8/16/32) are preserved without rounding up to 64, and reserve_twin_headroom
    //    always provides slack past low_water (including 49..=57 and 113..=114).
    assert_eq!(headroom_1_125(2, 8), 8);
    assert_eq!(headroom_1_125(5, 16), 16);
    assert_eq!(headroom_1_125(12, 32), 32);
    for len in [50usize, 57, 113, 114] {
        let mut v: Vec<u32> = Vec::new();
        reserve_twin_headroom(&mut v, len, 64);
        assert_eq!(v.capacity(), headroom_1_125(len, 64), "len={len}: trim and reserve must agree");
        assert!(v.capacity() > len + 16, "len={len} must reserve genuine slack, got {}", v.capacity());
    }

    // 1. +1 streamed growth across ping-pong twins stays near 1.125x and never doubles to 2x.
    let mut a: Vec<u32> = Vec::new();
    let mut b: Vec<u32> = Vec::new();
    for len in 4_000..=4_500usize {
        std::mem::swap(&mut a, &mut b);
        a.clear();
        reserve_twin_headroom(&mut a, b.len(), 64);
        a.resize(len, 1);
    }
    let max_expected = headroom_1_125(4_500, 64);
    assert!(
        a.capacity() >= 4_500 && a.capacity() <= max_expected + 64,
        "streamed twin a must stay near 1.125x ({max_expected}), got {}",
        a.capacity()
    );
    assert!(
        b.capacity() >= 4_499 && b.capacity() <= max_expected + 64,
        "streamed twin b must stay near 1.125x ({max_expected}), got {}",
        b.capacity()
    );

    // 2. Active trim_unused shrinks both RuntimeCore::instances and PaintKeep twins to 1.125x;
    //    idle rest shrinks live RuntimeCore::instances to exact 1.0x / 64 floor and cleared twin <= 64.
    let mut rt = Runtime::new(
        (),
        |_, _| {
            let mut root = col().key("root").w_full().h_full().fill(BG);
            for i in 0..400usize {
                root = root.child(el().key(format!("n-{i}")).size(10.0, 10.0).fill(CARD));
            }
            root
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.core_mut().instances.reserve_exact(16_000);
    rt.core_mut().paint.keep.or_insert().instances.reserve_exact(16_000);

    let live_inst = rt.core().instances.len();
    #[cfg(not(target_arch = "wasm32"))]
    {
        let target_active = headroom_1_125(live_inst, 64);
        rt.core_mut().trim_unused();
        assert!(
            rt.core().instances.capacity() <= target_active,
            "active trim must shrink RuntimeCore::instances to <= 1.125x ({target_active}), got {}",
            rt.core().instances.capacity()
        );
        assert!(
            rt.core().paint.keep.or_init().instances.capacity() <= target_active,
            "active trim must shrink PaintKeep::instances to <= 1.125x ({target_active}), got {}",
            rt.core().paint.keep.or_init().instances.capacity()
        );
    }

    rt.rest();
    assert!(
        rt.core().instances.capacity() <= live_inst.max(64),
        "idle rest must shrink live RuntimeCore::instances to exact 1.0x/64 ({}), got {}",
        live_inst.max(64),
        rt.core().instances.capacity()
    );
    assert!(
        rt.core().paint.keep.or_init().instances.capacity() <= 64,
        "idle rest must drop cleared PaintKeep::instances to <= 64, got {}",
        rt.core().paint.keep.or_init().instances.capacity()
    );

    // 3. Bitpacked scan_flags & inh_clips are accurately accounted in PaintKeep::retained_bytes.
    let mut k = PaintKeep::default();
    let before = k.retained_bytes();
    k.scan_flags.reserve_exact(4_096);
    k.inh_clips.reserve_exact(64);
    let after = k.retained_bytes();
    assert_eq!(
        after - before,
        k.scan_flags.capacity() * std::mem::size_of::<u8>()
            + k.inh_clips.capacity() * std::mem::size_of::<([f32; 4], [f32; 4])>(),
        "PaintKeep::retained_bytes must track scan_flags and inh_clips exactly"
    );
}

#[test]
fn bitpacked_scan_flags_preserve_fits_stamp_and_match_fresh_paint() {
    // All 6 scan bits must be distinct non-overlapping flags inside a single byte.
    let bits = [SCAN_MOVED, SCAN_CLEAN, SCAN_FITS, SCAN_RANGED, SCAN_KEEP, SCAN_LIFTED_EXCL];
    let mut union = 0u8;
    for b in bits {
        assert_eq!(b.count_ones(), 1);
        assert_eq!(union & b, 0);
        union |= b;
    }

    struct State {
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .w_full()
            .h_full()
            .fill(BG)
            .child(
                row()
                    .key("steady")
                    .size(160.0, 24.0)
                    .fill(CARD)
                    .clip_rounded(4.0)
                    .child(text("Steady").key("steady-lbl").color(Color::WHITE)),
            )
            .child(
                row()
                    .key("live")
                    .size(160.0, 24.0)
                    .fill(CARD)
                    .child(text(format!("Tick {}", s.tick)).key("live-lbl").color(Color::WHITE)),
            )
            .child(
                el().key("raised-badge")
                    .size(20.0, 20.0)
                    .fill(ACCENT)
                    .raise(),
            )
    }

    let mut copy = Runtime::new(State { tick: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    let mut fresh = Runtime::new(State { tick: 0 }, view, (200.0, 120.0), Env::new(true, 1.0));
    copy.set_paint_keep_strict(true);
    copy.core_mut().paint.keep.or_insert().force_copy = true;
    for r in [&mut copy, &mut fresh] {
        r.frame(0.0);
        r.frame(1.0 / 60.0);
    }

    // Non-committing frame reuses cached SCAN_FITS via fits_stamp without losing cleanliness.
    copy.frame(1.0 / 60.0);
    fresh.core_mut().paint.keep.or_insert().off_once = true;
    fresh.frame(1.0 / 60.0);
    assert_eq!(copy.paint_keep_mismatches(), 0);
    assert!(copy.core().paint.keep.or_init().fits_stamp.is_some());
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
        bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
    );

    // Committing frame updates only `live` while keeping `steady` clean and excluding `raised-badge`.
    for step in 1..=3u32 {
        copy.update(|s, _| s.tick = step);
        fresh.update(|s, _| s.tick = step);
        copy.frame(1.0 / 60.0);
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        fresh.frame(1.0 / 60.0);
        assert_eq!(copy.paint_keep_mismatches(), 0, "step {step}");
        assert!(copy.core().paint.keep.or_init().last_kept > 0, "step {step} must copy clean sibling");
        assert_eq!(
            bytemuck::cast_slice::<Instance, u8>(&copy.core().instances),
            bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances),
            "step {step}: bitpacked scan_flags output differs from fresh paint"
        );
    }
}

#[test]
fn large_instance_twins_settle_in_one_power_of_two_bucket_during_pan_and_trim() {
    assert_eq!(std::mem::size_of::<Instance>(), 128);
    assert_eq!(LARGE_ALLOC_BYTES, 128 * 1024);

    // 1. Small/medium allocations (< 128 KiB) keep tight 1.125x headroom; large allocations
    //    (>= 128 KiB) snap to coarse power-of-two buckets, remain monotonically non-decreasing,
    //    and strictly obey Vec's isize::MAX byte cap without overflowing on 32-bit or huge inputs.
    assert_eq!(headroom_for::<Instance>(500, 64), headroom_1_125(500, 64));
    assert_eq!(headroom_for::<u32>(4_500, 64), headroom_1_125(4_500, 64));
    assert_eq!(headroom_for::<Instance>(1_024, 64), 1_280);
    // 1.25x quarter-octave buckets: 131,072 -> 163,840 -> 196,608 -> 229,376 -> 262,144.
    assert_eq!(headroom_for::<Instance>(150_003, 64), 163_840);
    assert_eq!(headroom_for::<PaintRec>(150_003, 64), 163_840);
    assert_eq!(headroom_for::<Instance>(170_000, 64), 196_608);
    assert_eq!(headroom_for::<Instance>(195_000, 64), 229_376);
    assert_eq!(headroom_for::<Instance>(225_000, 64), 262_144);
    let mut prev_target = 0usize;
    for len in 800..=1_200usize {
        let target = headroom_for::<Instance>(len, 64);
        let low_water = len + (len >> 5).max(16);
        assert!(target >= prev_target, "headroom_for dipped at len={len}: {target} < {prev_target}");
        assert!(target >= low_water, "headroom_for({len})={target} fell below low_water={low_water}");
        prev_target = target;
    }
    let mut prev_rec_target = 0usize;
    for len in 2_200..=2_800usize {
        let target = headroom_for::<PaintRec>(len, 64);
        assert!(target >= prev_rec_target, "PaintRec headroom_for dipped at len={len}: {target} < {prev_rec_target}");
        if headroom_1_125(len, 64) * std::mem::size_of::<PaintRec>() >= LARGE_ALLOC_BYTES {
            assert_eq!((target * std::mem::size_of::<PaintRec>()) % 4096, 0, "large PaintRec bucket must be 4 KiB page-aligned");
        }
        prev_rec_target = target;
    }
    let max_inst = (isize::MAX as usize) / std::mem::size_of::<Instance>();
    let near_max = (max_inst / 2) + 1;
    let capped_near = headroom_for::<Instance>(near_max, 64);
    assert!(capped_near >= near_max && capped_near <= max_inst);
    assert!(capped_near.checked_mul(std::mem::size_of::<Instance>()).is_some_and(|b| b <= isize::MAX as usize));
    assert_eq!(headroom_for::<Instance>(usize::MAX, 64), max_inst);

    // 2. Simulate a 120-frame pan populating real Instance and overlay/help/drop twins while
    //    interleaving active trim_unused ticks every 30 frames. After both twins warm up (frame 2),
    //    instances stay pinned at 262,144 and overlay/help/drop stay pinned at 256 with 0 reallocs.
    let zero: Instance = bytemuck::Zeroable::zeroed();
    let mut cur_inst: Vec<Instance> = Vec::new();
    let mut cur_overlay: Vec<[f32; 4]> = Vec::new();
    let mut cur_help: Vec<(NodeId, [f32; 4], usize, Option<usize>)> = Vec::new();
    let mut cur_drop: Vec<(NodeId, [f32; 4], usize)> = Vec::new();
    let mut k = PaintKeep::default();

    cur_inst.resize(140_000, zero);
    cur_overlay.resize(180, [0.0; 4]);
    cur_help.resize(180, (NodeId(1), [0.0; 4], 0, None));
    cur_drop.resize(180, (NodeId(1), [0.0; 4], 0));

    let mut warmed_ptrs = None;
    let mut post_warmup_reallocs = 0usize;
    for frame in 1..=120usize {
        let frame_len = if frame < 60 {
            140_000 + (14_000 * frame) / 59
        } else {
            let phase = (frame - 60) % 20;
            let tri = if phase <= 10 { phase } else { 20 - phase };
            144_000 + tri * 1_000
        };
        let hit_len = 180 + (frame % 21);

        std::mem::swap(&mut cur_inst, &mut k.instances);
        cur_inst.clear();
        reserve_twin_headroom(&mut cur_inst, k.instances.len(), 64);
        swap_twin(&mut cur_overlay, &mut k.overlay, false, 32);
        swap_twin(&mut cur_help, &mut k.help, false, 32);
        swap_twin(&mut cur_drop, &mut k.drop, false, 32);
        cur_overlay.clear();
        cur_help.clear();
        cur_drop.clear();

        cur_inst.resize(frame_len, zero);
        cur_overlay.resize(hit_len, [0.0; 4]);
        cur_help.resize(hit_len, (NodeId(1), [0.0; 4], 0, None));
        cur_drop.resize(hit_len, (NodeId(1), [0.0; 4], 0));

        if frame % 30 == 0 {
            shrink_live_vec(&mut cur_inst, 64, false);
            let live_hits = [0, 0, cur_overlay.len(), cur_help.len(), cur_drop.len()];
            k.rest_with_side_tables(64, cur_inst.len(), live_hits, 0, (0, 0, 0, 0), false);
        }

        if frame >= 2 {
            assert_eq!((cur_inst.capacity(), k.instances.capacity()), (163_840, 163_840));
            assert_eq!((cur_overlay.capacity(), k.overlay.capacity()), (256, 256));
            assert_eq!((cur_help.capacity(), k.help.capacity()), (256, 256));
            assert_eq!((cur_drop.capacity(), k.drop.capacity()), (256, 256));
            let pair = |a: usize, b: usize| if a <= b { (a, b) } else { (b, a) };
            let ptrs = (
                pair(cur_inst.as_ptr() as usize, k.instances.as_ptr() as usize),
                pair(cur_overlay.as_ptr() as usize, k.overlay.as_ptr() as usize),
                pair(cur_help.as_ptr() as usize, k.help.as_ptr() as usize),
                pair(cur_drop.as_ptr() as usize, k.drop.as_ptr() as usize),
            );
            if let Some(expected) = warmed_ptrs {
                if ptrs != expected {
                    post_warmup_reallocs += 1;
                }
            } else {
                warmed_ptrs = Some(ptrs);
            }
        }
    }
    assert_eq!(post_warmup_reallocs, 0, "expected 0 ping-pong reallocations across 120-frame pan + active trims");

    // 3. Post-spike overshoot (524,288 -> 262,144) reclaims cleanly on active trim, and idle rest
    //    (idle_rest = true) shrinks live instances to 1.0x and drops cleared twins to tight floors.
    let live_len = cur_inst.len();
    let live_hits = [0, 0, cur_overlay.len(), cur_help.len(), cur_drop.len()];
    cur_inst.reserve_exact(524_288 - live_len);
    k.instances.reserve_exact(524_288);
    shrink_live_vec(&mut cur_inst, 64, false);
    k.rest_with_side_tables(64, live_len, live_hits, 0, (0, 0, 0, 0), false);
    assert_eq!((cur_inst.capacity(), k.instances.capacity()), (163_840, 163_840));

    shrink_live_vec(&mut cur_inst, 64, true);
    k.rest_with_side_tables(64, live_len, live_hits, 0, (0, 0, 0, 0), true);
    assert_eq!(cur_inst.capacity(), live_len);
    assert!(k.instances.capacity() <= 64);
    assert!(k.overlay.capacity() <= 32 && k.help.capacity() <= 32 && k.drop.capacity() <= 32);
}
