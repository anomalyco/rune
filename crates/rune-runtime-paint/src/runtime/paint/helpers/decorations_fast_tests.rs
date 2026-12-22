//! Unit tests for flattened CSR code-gutter runs, pooled decoration and sweep-line scratch
//! buffers, and hoisted snapshot cluster reuse.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::sync::Arc;

use rune_core::Color;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

use crate::DecorationStyle;
use crate::edit::Block;
use crate::runtime::paint::build::snapshot::text::atoms::RunDeco;
use crate::runtime::paint::build::snapshot::text::emit_layout_runs;
use crate::runtime::paint::build::snapshot::{PaintCluster, SnapshotRecorder};
use crate::runtime::paint::content::text::glyphs::cold;

use super::snapshot_pool;
use super::{
    ACTIVE_TRIM_CAP, ActiveCodeRun, BLOCK_DECO_REST_EPOCH, BLOCK_DECO_SCRATCH, BlockDecoScratch,
    CodeGutterRun, MAX_RETAINED_CAP, MAX_RETAINED_NUMS_CAP, fmt_u32_label, park_block_scratch,
    push_code_line, release_block_scratch, take_code_gutter_run, trim_block_scratch,
    with_block_deco_scratch,
};

type Stats3 = [(usize, usize); 3];
type Stats5 = [(usize, usize); 5];
type RefRun = (f32, f32, usize, Vec<(u32, usize, u32)>);

fn assert_static<T: 'static>() {}

fn next_u64(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13; x ^= x >> 7; x ^= x << 17;
    *state = x;
    x
}

fn block_stats() -> Option<Stats3> {
    BLOCK_DECO_SCRATCH.try_with(|c| c.try_borrow().ok()?.as_ref().map(|s| [
        (s.markers.len(), s.markers.capacity()),
        (s.code_gutter_runs.len(), s.code_gutter_runs.capacity()),
        (s.code_nums.len(), s.code_nums.capacity()),
    ])).ok().flatten()
}

fn snap_stats() -> Option<Stats5> {
    snapshot_pool::SNAPSHOT_DECO_SCRATCH.try_with(|c| c.try_borrow().ok()?.as_ref().map(|s| [
        (s.markers.len(), s.markers.capacity()),
        (s.code_gutter_runs.len(), s.code_gutter_runs.capacity()),
        (s.code_nums.len(), s.code_nums.capacity()),
        (s.meta.len(), s.meta.capacity()),
        (s.order.len(), s.order.capacity()),
    ])).ok().flatten()
}

fn flat_stats() -> Option<Stats3> {
    cold::FLAT_SWEEP_SCRATCH.try_with(|c| c.try_borrow().ok()?.as_ref().map(|s| [
        (s.coords.len(), s.coords.capacity()),
        (s.order.len(), s.order.capacity()),
        (s.active.len(), s.active.capacity()),
    ])).ok().flatten()
}

fn block_epoch() -> u64 { BLOCK_DECO_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }
fn snap_epoch() -> u64 { snapshot_pool::SNAPSHOT_DECO_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }
fn flat_epoch() -> u64 { cold::FLAT_SWEEP_REST_EPOCH.try_with(Cell::get).unwrap_or(0) }

fn release_all() {
    release_block_scratch();
    snapshot_pool::release_scratch();
    cold::release_flat_sweep_scratch();
}

fn fill_block(s: &mut BlockDecoScratch) {
    s.markers.push((12.0_f32, 16.0_f32, Block::Bullet(0_u8), 0_u32));
    s.code_gutter_runs.push((0.0_f32, 20.0_f32, 1_usize, 0_usize..1_usize));
    s.code_nums.push((14.0_f32, 1_u32));
}

fn fill_snap(s: &mut snapshot_pool::SnapshotDecoScratch) {
    s.markers.push((12.0_f32, 16.0_f32, 0_usize, Block::Numbered(1_u8), 1_u32));
    s.code_gutter_runs.push((0.0_f32, 20.0_f32, 1_usize, 0_usize..1_usize));
    s.code_nums.push((14.0_f32, 0_usize, 1_u32));
    s.meta.push(("span_background", Some(DecorationStyle::Wavy)));
    s.order.push(0_usize);
}

fn fill_flat(s: &mut cold::FlatSweepScratch) {
    s.coords.push(0_usize);
    s.order.push(0_usize);
    s.active.push((1_usize, 0_usize));
}

fn assert_opt_caps_bounded<const N: usize>(opt: Option<[(usize, usize); N]>, limits: [usize; N]) {
    if let Some(st) = opt {
        for i in 0..N {
            assert_eq!(st[i].0, 0_usize);
            assert!(st[i].1 <= limits[i]);
        }
    }
}

#[test]
fn scratch_types_are_static_and_label_format_matches() {
    assert_static::<BlockDecoScratch>();
    assert_static::<snapshot_pool::SnapshotDecoScratch>();
    assert_static::<cold::FlatSweepScratch>();
    assert_static::<CodeGutterRun>();
    assert_static::<ActiveCodeRun>();
    assert_static::<PaintCluster>();

    let mut buf = [0_u8; 12];
    assert_eq!(fmt_u32_label(&mut buf, 0_u32, false), "0");
    assert_eq!(fmt_u32_label(&mut buf, 42_u32, true), "42.");
    assert_eq!(fmt_u32_label(&mut buf, u32::MAX, true), "4294967295.");
}

fn run_csr_oracle(lines: &[(bool, f32, f32, f32, bool)], has_nums: bool) {
    let mut ref_active: Option<RefRun> = None;
    let mut ref_runs: Vec<RefRun> = Vec::new();
    for (li, &(is_code, top, bot, base, first)) in lines.iter().enumerate() {
        let bits = base.to_bits();
        if is_code {
            match &mut ref_active {
                Some((_, b, c, ns)) => {
                    *b = bot;
                    if first {
                        *c += 1;
                        if has_nums { ns.push((bits, li, *c as u32)); }
                    }
                }
                None => {
                    let mut ns = Vec::new();
                    if first && has_nums { ns.push((bits, li, 1_u32)); }
                    ref_active = Some((top, bot, 1_usize, ns));
                }
            }
        } else if let Some((t, b, c, ns)) = ref_active.take() && has_nums {
            ref_runs.push((t, b - t, c, ns));
        }
    }
    if let Some((t, b, c, ns)) = ref_active.take() && has_nums {
        ref_runs.push((t, b - t, c, ns));
    }

    fn collect_csr<T>(lines: &[(bool, f32, f32, f32, bool)], has_nums: bool, runs: &mut Vec<CodeGutterRun>, nums: &mut Vec<T>, mk: impl Fn(f32, usize, u32) -> T) {
        let mut active: Option<ActiveCodeRun> = None;
        for (li, &(is_code, top, bot, base, first)) in lines.iter().enumerate() {
            if is_code {
                push_code_line(&mut active, nums, top, bot, first, |n| has_nums.then(|| mk(base, li, n)));
            } else if let Some((t, b, c, r)) = take_code_gutter_run(&mut active, nums.len()) && has_nums {
                runs.push((t, b - t, c, r));
            }
        }
        if let Some((t, b, c, r)) = take_code_gutter_run(&mut active, nums.len()) && has_nums {
            runs.push((t, b - t, c, r));
        }
    }
    with_block_deco_scratch(|s| {
        collect_csr(lines, has_nums, &mut s.code_gutter_runs, &mut s.code_nums, |y, _, n| (y, n));
        assert_eq!(s.code_gutter_runs.len(), ref_runs.len());
        for (got, want) in s.code_gutter_runs.iter().zip(ref_runs.iter()) {
            assert_eq!((got.0.to_bits(), got.1.to_bits(), got.2), (want.0.to_bits(), want.1.to_bits(), want.2));
            let slice: Vec<(u32, u32)> = s.code_nums[got.3.clone()].iter().map(|&(y, n)| (y.to_bits(), n)).collect();
            assert_eq!(slice, want.3.iter().map(|&(y, _, n)| (y, n)).collect::<Vec<(u32, u32)>>());
        }
    });
    snapshot_pool::with_snapshot_deco_scratch(|s| {
        collect_csr(lines, has_nums, &mut s.code_gutter_runs, &mut s.code_nums, |y, li, n| (y, li, n));
        assert_eq!(s.code_gutter_runs.len(), ref_runs.len());
        for (got, want) in s.code_gutter_runs.iter().zip(ref_runs.iter()) {
            let slice: Vec<(u32, usize, u32)> = s.code_nums[got.3.clone()].iter().map(|&(y, li, n)| (y.to_bits(), li, n)).collect();
            assert_eq!(slice, want.3);
        }
    });
}

#[test]
fn csr_code_gutter_runs_match_nested_vec_oracle() {
    release_all();
    run_csr_oracle(&[], true);
    run_csr_oracle(&[(false, 0.0_f32, 16.0_f32, 12.0_f32, true)], true);
    run_csr_oracle(&[(true, 0.0_f32, 16.0_f32, 12.0_f32, false)], true);
    run_csr_oracle(&[(true, 0.0_f32, 16.0_f32, 12.0_f32, true)], false);
    run_csr_oracle(&[(true, 0.0_f32, 16.0_f32, 12.0_f32, true)], true);
    let large: Vec<(bool, f32, f32, f32, bool)> = (0..(MAX_RETAINED_NUMS_CAP + 40))
        .map(|i| { let y = (i as f32) * 18.0_f32; (true, y, y + 18.0_f32, y + 14.0_f32, i % 3 != 2) })
        .collect();
    run_csr_oracle(&large, true);
    run_csr_oracle(&large, false);

    let mut seed = 0x517c_c1b7_2722_0a95_u64;
    let mut lines = Vec::new();
    for case in 0_usize..200 {
        lines.clear();
        let n = (next_u64(&mut seed) % 32) as usize;
        let (mut is_code, mut first) = (false, true);
        for i in 0..n {
            if first { is_code = next_u64(&mut seed) % 2 == 0; }
            let y = (i as f32) * 16.0_f32;
            lines.push((is_code, y, y + 16.0_f32, y + 12.0_f32, first));
            first = next_u64(&mut seed) % 3 != 0;
        }
        run_csr_oracle(&lines, case % 4 != 0);
    }
    release_all();
}

fn oracle_flat(entries: &[(usize, usize, u8)], byte: usize, first_wins: bool) -> Option<u8> {
    if first_wins {
        entries.iter().find_map(|&(a, b, v)| (a < b && a <= byte && byte < b).then_some(v))
    } else {
        entries.iter().rev().find_map(|&(a, b, v)| (a < b && a <= byte && byte < b).then_some(v))
    }
}

fn assert_flat_parity(entries: &[(usize, usize, u8)], max_coord: usize, first_wins: bool) {
    let map = if first_wins {
        cold::FlatByteMap::from_first_wins(entries.iter().copied())
    } else {
        cold::FlatByteMap::from_last_wins(entries.iter().copied())
    };
    for b in 0..=max_coord.saturating_add(1) {
        let want = oracle_flat(entries, b, first_wins);
        assert_eq!(map.get(b), want);
        assert_eq!(map.contains(b), want.is_some());
    }
}

#[test]
fn flat_byte_map_parity_across_linear_boundary_and_empty_ranges() {
    release_all();
    assert_flat_parity(&[], 8_usize, false);
    assert_flat_parity(&[(5_usize, 5_usize, 1_u8), (9_usize, 3_usize, 2_u8)], 10_usize, true);
    let inline: Vec<(usize, usize, u8)> = (0..cold::FLAT_LINEAR_MAX).map(|i| (i, i + 4_usize, (i % 3) as u8)).collect();
    assert_flat_parity(&inline, 16_usize, false);
    assert_flat_parity(&inline, 16_usize, true);
    assert!(flat_stats().is_none());

    let disjoint: Vec<(usize, usize, u8)> = (0..(cold::FLAT_LINEAR_MAX + 6)).map(|i| (i * 2, i * 2 + 2, (i / 3) as u8)).collect();
    assert_flat_parity(&disjoint, 32_usize, false);
    assert!(flat_stats().is_none());

    let spill: Vec<(usize, usize, u8)> = (0..(cold::FLAT_LINEAR_MAX + 1))
        .map(|i| (cold::FLAT_LINEAR_MAX - i, cold::FLAT_LINEAR_MAX + i + 1_usize, (i % 4) as u8))
        .collect();
    assert_flat_parity(&spill, 24_usize, false);
    assert_flat_parity(&spill, 24_usize, true);
    assert!(flat_stats().is_some());

    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut entries = Vec::new();
    for case in 0_usize..160 {
        entries.clear();
        let n = cold::FLAT_LINEAR_MAX.saturating_sub(2) + (next_u64(&mut seed) % 28) as usize;
        for _ in 0..n {
            entries.push(((next_u64(&mut seed) % 30) as usize, (next_u64(&mut seed) % 30) as usize, (next_u64(&mut seed) % 5) as u8));
        }
        assert_flat_parity(&entries, 32_usize, case % 2 == 0);
    }
    release_all();
}

#[test]
fn hoisted_clusters_reuse_and_empty_emit_layout_runs() {
    let mut rec = SnapshotRecorder::default();
    let layout = crate::text::BrokenParagraph::default();
    let (empty, fam): (Arc<str>, Arc<str>) = (Arc::from(""), Arc::from("sans"));
    let style = crate::TextStyle::new(14.0_f32, 400.0_f32);
    let (id, nd, nl) = (|_: usize, c: Option<Color>| c, |_: usize, _: bool| RunDeco::default(), |_: usize| None::<Arc<str>>);
    for vis in [0_usize..0_usize, 0_usize..2_usize] {
        emit_layout_runs(
            &mut rec, &layout, vis, 0_usize, [0.0_f32; 2], 1.0_f32, 1.0_f32,
            [0.0_f32, 0.0_f32, 100.0_f32, 40.0_f32], None, &None, &empty, None, style,
            &fam, &fam, &[], Color::WHITE, 1.0_f32, false, false, false, &id, &nd, &nl,
        );
    }
    assert!(rec.commands.is_empty());

    let mut clusters: Vec<PaintCluster> = Vec::new();
    for i in 0_usize..4 { clusters.push(PaintCluster { bytes: i..(i + 1), x: (i as f32) * 8.0_f32, advance: 8.0_f32 }); }
    clusters.clear();
    let (ptr, cap) = (clusters.as_ptr(), clusters.capacity());
    assert!(cap >= 4_usize && clusters.is_empty());
    clusters.push(PaintCluster { bytes: 0_usize..1_usize, x: 0.0_f32, advance: 7.0_f32 });
    assert_eq!((clusters.as_ptr(), clusters.capacity(), clusters.len()), (ptr, cap, 1_usize));
    let emitted = std::mem::take(&mut clusters);
    assert_eq!((emitted.len(), clusters.len(), clusters.capacity()), (1_usize, 0_usize, 0_usize));
    clusters.clear();
    assert!(clusters.is_empty());
}

#[test]
fn cold_warm_reentrant_clear_on_checkout_and_contention() {
    release_all();
    assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());
    with_block_deco_scratch(|_| {});
    snapshot_pool::with_snapshot_deco_scratch(|_| {});
    cold::with_flat_sweep_scratch(|_| {});
    assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());

    with_block_deco_scratch(|o| { fill_block(o); with_block_deco_scratch(|i| { assert!(i.markers.is_empty() && i.code_nums.is_empty()); fill_block(i); }); assert_eq!(o.markers.len(), 1); });
    snapshot_pool::with_snapshot_deco_scratch(|o| { fill_snap(o); snapshot_pool::with_snapshot_deco_scratch(|i| { assert!(i.meta.is_empty() && i.order.is_empty()); fill_snap(i); }); assert_eq!(o.meta.len(), 1); });
    cold::with_flat_sweep_scratch(|o| { fill_flat(o); cold::with_flat_sweep_scratch(|i| { assert!(i.coords.is_empty() && i.active.is_empty()); fill_flat(i); }); assert_eq!(o.active.len(), 1); });

    release_all();
    let (mut db, mut ds, mut df) = (BlockDecoScratch::default(), snapshot_pool::SnapshotDecoScratch::default(), cold::FlatSweepScratch::default());
    fill_block(&mut db); fill_snap(&mut ds); fill_flat(&mut df);
    park_block_scratch(db, block_epoch());
    snapshot_pool::park_scratch(ds, snap_epoch());
    cold::park_flat_sweep_scratch(df, flat_epoch());
    with_block_deco_scratch(|s| assert!(s.markers.is_empty() && s.code_nums.is_empty()));
    snapshot_pool::with_snapshot_deco_scratch(|s| assert!(s.meta.is_empty() && s.order.is_empty()));
    cold::with_flat_sweep_scratch(|s| assert!(s.coords.is_empty() && s.active.is_empty()));

    BLOCK_DECO_SCRATCH.try_with(|c| { let _h = c.borrow_mut(); with_block_deco_scratch(|s| fill_block(s)); trim_block_scratch(); release_block_scratch(); }).expect("TLS");
    snapshot_pool::SNAPSHOT_DECO_SCRATCH.try_with(|c| { let _h = c.borrow_mut(); snapshot_pool::with_snapshot_deco_scratch(|s| fill_snap(s)); snapshot_pool::trim_scratch(); snapshot_pool::release_scratch(); }).expect("TLS");
    let spill: Vec<(usize, usize, u8)> = (0..(cold::FLAT_LINEAR_MAX + 3)).map(|i| (0_usize, i + 1, i as u8)).collect();
    cold::FLAT_SWEEP_SCRATCH.try_with(|c| { let _h = c.borrow_mut(); assert_flat_parity(&spill, 14_usize, false); cold::trim_flat_sweep_scratch(); cold::release_flat_sweep_scratch(); }).expect("TLS");
    release_all();
}

fn assert_all_trim_rest_lifecycles() {
    with_block_deco_scratch(|s| { s.markers.reserve(MAX_RETAINED_CAP + 64); s.code_gutter_runs.reserve(MAX_RETAINED_CAP + 64); s.code_nums.reserve(MAX_RETAINED_NUMS_CAP + 64); });
    snapshot_pool::with_snapshot_deco_scratch(|s| { s.markers.reserve(MAX_RETAINED_CAP + 64); s.code_gutter_runs.reserve(MAX_RETAINED_CAP + 64); s.code_nums.reserve(MAX_RETAINED_NUMS_CAP + 64); s.meta.reserve(MAX_RETAINED_CAP + 64); s.order.reserve(MAX_RETAINED_CAP + 64); });
    cold::with_flat_sweep_scratch(|s| { s.coords.reserve(cold::MAX_RETAINED_CAP + 64); s.order.reserve(cold::MAX_RETAINED_CAP + 64); s.active.reserve(cold::MAX_RETAINED_CAP + 64); });
    assert_opt_caps_bounded(block_stats(), [MAX_RETAINED_CAP, MAX_RETAINED_CAP, MAX_RETAINED_NUMS_CAP]);
    assert_opt_caps_bounded(snap_stats(), [MAX_RETAINED_CAP, MAX_RETAINED_CAP, MAX_RETAINED_NUMS_CAP, MAX_RETAINED_CAP, MAX_RETAINED_CAP]);
    assert_opt_caps_bounded(flat_stats(), [cold::MAX_RETAINED_CAP; 3]);

    let mid = ACTIVE_TRIM_CAP + 16_usize;
    with_block_deco_scratch(|s| { s.markers.reserve(mid); s.code_gutter_runs.reserve(mid); s.code_nums.reserve(mid); });
    snapshot_pool::with_snapshot_deco_scratch(|s| { s.markers.reserve(mid); s.code_gutter_runs.reserve(mid); s.code_nums.reserve(mid); s.meta.reserve(mid); s.order.reserve(mid); });
    cold::with_flat_sweep_scratch(|s| { s.coords.reserve(mid); s.order.reserve(mid); s.active.reserve(mid); });
    assert!(block_stats().is_some() && snap_stats().is_some() && flat_stats().is_some());

    let (eb, es, ef) = (block_epoch(), snap_epoch(), flat_epoch());
    run_thread_trim_hooks();
    assert_eq!((block_epoch(), snap_epoch(), flat_epoch()), (eb.wrapping_add(1), es.wrapping_add(1), ef.wrapping_add(1)));
    let (tb, ts, tf) = (block_stats(), snap_stats(), flat_stats());
    assert_opt_caps_bounded(tb, [ACTIVE_TRIM_CAP; 3]);
    assert_opt_caps_bounded(ts, [ACTIVE_TRIM_CAP; 5]);
    assert_opt_caps_bounded(tf, [cold::ACTIVE_TRIM_CAP; 3]);
    run_thread_trim_hooks();
    assert_eq!((block_stats(), snap_stats(), flat_stats()), (tb, ts, tf));

    let (eb, es, ef) = (block_epoch(), snap_epoch(), flat_epoch());
    run_thread_rest_hooks();
    assert_eq!((block_epoch(), snap_epoch(), flat_epoch()), (eb.wrapping_add(1), es.wrapping_add(1), ef.wrapping_add(1)));
    assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());

    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        with_block_deco_scratch(|s| { fill_block(s); hook(); });
        snapshot_pool::with_snapshot_deco_scratch(|s| { fill_snap(s); hook(); });
        cold::with_flat_sweep_scratch(|s| { fill_flat(s); hook(); });
        assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());
    }
    let (mut sb, mut ss, mut sf) = (BlockDecoScratch::default(), snapshot_pool::SnapshotDecoScratch::default(), cold::FlatSweepScratch::default());
    sb.markers.reserve(8_usize); ss.meta.reserve(8_usize); sf.coords.reserve(8_usize);
    park_block_scratch(sb, block_epoch().wrapping_sub(1));
    snapshot_pool::park_scratch(ss, snap_epoch().wrapping_sub(1));
    cold::park_flat_sweep_scratch(sf, flat_epoch().wrapping_sub(1));
    assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());
}

#[test]
fn trim_rest_hooks_caps_and_stale_epoch_rejection() {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(assert_all_trim_rest_lifecycles).join().expect("fresh thread completed");
    #[cfg(target_arch = "wasm32")]
    assert_all_trim_rest_lifecycles();
}

#[cfg(panic = "unwind")]
#[test]
fn unwind_inside_checkouts_leaves_slots_empty_and_usable() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    release_all();
    assert!(catch_unwind(AssertUnwindSafe(|| with_block_deco_scratch(|s| { fill_block(s); panic!("block"); }))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| snapshot_pool::with_snapshot_deco_scratch(|s| { fill_snap(s); panic!("snap"); }))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| cold::with_flat_sweep_scratch(|s| { fill_flat(s); panic!("flat"); }))).is_err());
    assert!(block_stats().is_none() && snap_stats().is_none() && flat_stats().is_none());
    with_block_deco_scratch(|s| fill_block(s));
    snapshot_pool::with_snapshot_deco_scratch(|s| fill_snap(s));
    cold::with_flat_sweep_scratch(|s| fill_flat(s));
    assert!(block_stats().is_some() && snap_stats().is_some() && flat_stats().is_some());
    release_all();
}
