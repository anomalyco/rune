use std::sync::{Arc, Mutex};

use super::*;
use crate::NO_CLIP;

enum TestTarget {}

impl Describe for TestTarget {
    fn held(&self) -> super::super::Held {
        match *self {}
    }
}

fn oversized_layer() -> Layer {
    let rect = [0.0, 0.0, 256.0, 256.0];
    Layer {
        begin: 0,
        end: 2,
        parent: None,
        edges: rect,
        vis: rect,
        clip: NO_CLIP,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 0.5,
        blend: Blend::SourceOver,
        blend_mode: rune_core::BlendMode::Normal,
        isolated: false, filter: crate::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2], drop_shadow: None, drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        scroll_fade_blur: None, fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: rect,
        hole: [0.0; 4],
        inline_cutout: super::super::cutout::InlineCutout::None, dither: Default::default(),
    }
}

#[test]
fn inline_fallback_diagnostic_reemits_for_newly_installed_tap() {
    let plan = [oversized_layer()];
    let pools: Pools<'_, TestTarget> = Pools {
        slots: &[None],
        retained: &[],
        spare: &[],
        bpp: 4,
    };
    let mut planner = Planner::default();
    let tid = std::thread::current().id();

    let first_seen = Arc::new(Mutex::new(Vec::new()));
    let first_sink = Arc::clone(&first_seen);
    let first_guard = rune_core::diagnostic::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid
            && diag.code() == rune_core::diagnostic::DiagnosticCode::ShaderLayerInlineFallback
        {
            rune_core::sync::lock_unpoisoned(&first_sink).push(diag.message().to_owned());
        }
    });
    planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
    assert_eq!(planner.dispositions[0], Disposition::Inline);
    planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
    drop(first_guard);
    assert_eq!(
        rune_core::sync::lock_unpoisoned(&first_seen).len(),
        1,
        "first tap must receive ShaderLayerInlineFallback once",
    );

    let second_seen = Arc::new(Mutex::new(Vec::new()));
    let second_sink = Arc::clone(&second_seen);
    let second_guard = rune_core::diagnostic::tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid
            && diag.code() == rune_core::diagnostic::DiagnosticCode::ShaderLayerInlineFallback
        {
            rune_core::sync::lock_unpoisoned(&second_sink).push(diag.message().to_owned());
        }
    });
    planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
    planner.decide(&plan, &pools, 64 * 1024, true, 128, 128);
    drop(second_guard);
    assert_eq!(
        rune_core::sync::lock_unpoisoned(&second_seen).len(),
        1,
        "newly installed tap must still receive ShaderLayerInlineFallback once",
    );
}

#[derive(Clone, Copy)]
struct HeldTarget(super::super::Held);

impl Describe for HeldTarget {
    fn held(&self) -> super::super::Held {
        self.0
    }
}

fn layer_with(w: f32, h: f32, opacity: f32, blur: f32, cache: Option<(u64, u64)>) -> Layer {
    let rect = [0.0, 0.0, w, h];
    Layer {
        edges: rect,
        vis: rect,
        frame: rect,
        opacity,
        blur,
        cache,
        ..oversized_layer()
    }
}

#[test]
fn cached_older_sig_does_not_evict_needed_spare_under_sdr_cap() {
    let mk = |size: [u32; 2], cache: Option<(u64, u64)>, last_used: u64| {
        HeldTarget(super::super::Held {
            size,
            bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
            cache,
            last_used,
            content: [0.0; 2], mipped: false,
        })
    };
    let mut planner = Planner::default();
    let budget = crate::layers::default_cache_budget_for_bpp(4);

    // 1. Older-signature retained target (1536x1024, 6 MiB) does NOT fit new 1024x1536 bounds,
    //    slot 0 holds a 6 MiB target, and spare[0] holds the exact 1024x1536 (6 MiB) target.
    //    Pass 2 must not park-and-trim slot 0 before Pass 3 claims spare[0] (6+6 > 8 MiB cap).
    let slots = [Some(mk([1536, 1024], None, 2))];
    let retained = [mk([1536, 1024], Some((7, 1)), 1)];
    let spare = [mk([1024, 1536], None, 1)];
    let pools = Pools {
        slots: &slots,
        retained: &retained,
        spare: &spare,
        bpp: 4,
    };
    let plan = [layer_with(1024.0, 1536.0, 1.0, 0.0, Some((7, 2)))];
    planner.decide(&plan, &pools, budget, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Drop(Kept::Retained(0))),
        "stale non-fitting retained target drops: {:?}",
        planner.moves,
    );
    assert!(
        planner.moves.contains(&Move::Park(0))
            && planner.moves.contains(&Move::Set {
                slot: 0,
                from: Kept::Spare(0),
            }),
        "slot 0 parks and reclaims exact 1024x1536 spare: {:?}",
        planner.moves,
    );
    assert!(
        !planner
            .moves
            .iter()
            .any(|m| matches!(m, Move::Create { .. } | Move::Drop(Kept::Spare(_)))),
        "must neither recreate nor evict needed spare: {:?}",
        planner.moves,
    );

    // 2. Older-signature retained target (64x64) DOES fit layer 0 while slot 0 holds a 6 MiB
    //    target and layer 1 needs spare[0] (6 MiB): deferred spare trim keeps spare[0] alive.
    let slots = [Some(mk([1536, 1024], None, 2)), None];
    let retained = [mk([64, 64], Some((7, 1)), 1)];
    let spare = [mk([1024, 1536], None, 1)];
    let pools = Pools {
        slots: &slots,
        retained: &retained,
        spare: &spare,
        bpp: 4,
    };
    let plan = [
        layer_with(64.0, 64.0, 1.0, 0.0, Some((7, 2))),
        layer_with(1024.0, 1536.0, 0.5, 0.0, None),
    ];
    planner.decide(&plan, &pools, budget, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 0,
            from: Kept::Retained(0),
        }) && planner.moves.contains(&Move::Set {
            slot: 1,
            from: Kept::Spare(0),
        }),
        "layer 0 takes retained and layer 1 reclaims spare[0]: {:?}",
        planner.moves,
    );
    assert!(
        !planner
            .moves
            .iter()
            .any(|m| matches!(m, Move::Create { .. } | Move::Drop(Kept::Spare(_)))),
        "deferred spare trim avoids evicting spare[0]: {:?}",
        planner.moves,
    );
}

#[test]
fn blurred_cached_layer_accounts_retained_blur_scratch_in_cache_budget() {
    let mut planner = Planner::default();
    // 128x64 HDR texture (64 KiB) + same-size blur scratch (64 KiB) = 128 KiB total.
    let blurred_spare = [HeldTarget(super::super::Held {
        size: [128, 64],
        bytes: 128 * 1024,
        cache: None,
        last_used: 1,
        content: [0.0; 2], mipped: false,
    })];
    let empty_slots = [None];

    // 1. Blurred 64x64 cached layer under 64 KiB budget must skip 128 KiB blurred spare.
    let pools = Pools {
        slots: &empty_slots,
        retained: &[],
        spare: &blurred_spare,
        bpp: 8,
    };
    let blurred_cache = [layer_with(64.0, 64.0, 1.0, 2.0, Some((9, 1)))];
    planner.decide(&blurred_cache, &pools, 64 * 1024, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Create {
            slot: 0,
            size: [64, 64],
        }) && !planner.moves.iter().any(|m| matches!(
            m,
            Move::Set {
                from: Kept::Spare(_),
                ..
            }
        )),
        "blurred 64x64 cache must not claim 128 KiB blurred spare past 64 KiB budget: {:?}",
        planner.moves,
    );

    // 2. Unblurred 64x64 cached layer under 64 KiB budget drops the blur scratch (`Move::Unblur`),
    //    leaving 64 KiB texture bytes which fits the 64 KiB budget.
    let unblurred_cache = [layer_with(64.0, 64.0, 1.0, 0.0, Some((9, 1)))];
    planner.decide(&unblurred_cache, &pools, 64 * 1024, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 0,
            from: Kept::Spare(0),
        }) && planner.moves.contains(&Move::Unblur(0))
            && !planner
                .moves
                .iter()
                .any(|m| matches!(m, Move::Create { .. })),
        "unblurred cache reclaims spare and unblurs to 64 KiB: {:?}",
        planner.moves,
    );

    // 3. Blurred 64x64 cached layer under 128 KiB budget claims the 128 KiB blurred spare and
    //    charges the full 96 KiB extra so an existing 32 KiB retained cache is trimmed.
    let retained = [HeldTarget(super::super::Held {
        size: [64, 64],
        bytes: 32 * 1024,
        cache: Some((8, 1)),
        last_used: 1,
        content: [0.0; 2], mipped: false,
    })];
    let pools_roomy = Pools {
        slots: &empty_slots,
        retained: &retained,
        spare: &blurred_spare,
        bpp: 8,
    };
    planner.decide(&blurred_cache, &pools_roomy, 128 * 1024, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 0,
            from: Kept::Spare(0),
        }) && planner.moves.contains(&Move::Drop(Kept::Retained(0))),
        "claiming 128 KiB blurred spare under 128 KiB budget must trim retained cache: {:?}",
        planner.moves,
    );

    // 4. Exact-bucket 64x64 HDR blurred target (64 KiB = 32 KiB tex + 32 KiB blur scratch)
    //    under a 64 KiB budget charges its extra 32 KiB scratch and trims another 32 KiB
    //    retained entry so active + retained stays <= 64 KiB.
    let exact_blurred_spare = [HeldTarget(super::super::Held {
        size: [64, 64],
        bytes: 64 * 1024,
        cache: None,
        last_used: 1,
        content: [0.0; 2], mipped: false,
    })];
    let pools_exact = Pools {
        slots: &empty_slots,
        retained: &retained,
        spare: &exact_blurred_spare,
        bpp: 8,
    };
    planner.decide(&blurred_cache, &pools_exact, 64 * 1024, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 0,
            from: Kept::Spare(0),
        }) && planner.moves.contains(&Move::Drop(Kept::Retained(0))),
        "exact-bucket 64x64 blurred spare must charge 32 KiB scratch and trim retained: {:?}",
        planner.moves,
    );

    // 5. Active 32 KiB cache (layer 0) + exact-bucket 64x64 HDR blurred target (layer 1,
    //    64 KiB with blur scratch) under a 64 KiB budget: layer 1 reuses the exact-bucket
    //    spare without recreating, and declines cache retention (`cache: None`) so active
    //    caches stay at 32 KiB <= 64 KiB instead of committing 96 KiB > 64 KiB.
    let two_slots = [None, None];
    let pools_active = Pools {
        slots: &two_slots,
        retained: &retained,
        spare: &exact_blurred_spare,
        bpp: 8,
    };
    let two_cached = [
        layer_with(64.0, 64.0, 1.0, 0.0, Some((8, 1))),
        layer_with(64.0, 64.0, 1.0, 2.0, Some((9, 1))),
    ];
    planner.decide(&two_cached, &pools_active, 64 * 1024, true, 4096, 16384);
    assert!(
        matches!(
            planner.dispositions[0],
            Disposition::Cached {
                cache: Some((8, 1)),
                ..
            }
        ),
        "active layer 0 cache stays retained: {:?}",
        planner.dispositions,
    );
    assert!(
        matches!(
            planner.dispositions[1],
            Disposition::Render { cache: None, .. }
        ),
        "layer 1 must decline cache retention rather than exceed 64 KiB active budget: {:?}",
        planner.dispositions,
    );
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 1,
            from: Kept::Spare(0),
        }) && !planner
            .moves
            .iter()
            .any(|m| matches!(m, Move::Create { .. })),
        "layer 1 reuses exact-bucket blurred spare without recreating: {:?}",
        planner.moves,
    );
}

#[test]
fn oversized_slot_drop_preserves_pending_spare_trim_to_sdr_cap() {
    let mk = |size: [u32; 2], cache: Option<(u64, u64)>, last_used: u64| {
        HeldTarget(super::super::Held {
            size,
            bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
            cache,
            last_used,
            content: [0.0; 2], mipped: false,
        })
    };
    let mut planner = Planner::default();
    let budget = crate::layers::default_cache_budget_for_bpp(4);
    let spare_cap = spare_bytes_for_bpp(4);

    // Pass 2 parks slot 0 (1536x1024 = 6 MiB, last_used=2) beside spare[0] (1024x1536 = 6 MiB,
    // last_used=1) while putting retained[0] (64x64) into slot 0 -> 12 MiB parked (> 8 MiB).
    // Slot 1 holds an oversized 2048x2048 SDR target (16 MiB > 8 MiB cap) and resizes to 128x64
    // (claiming small spare[1], so no Move::Create runs). End-of-pass trim MUST still evict
    // spare[0] so final parked bytes stay <= 8 MiB!
    let slots = [
        Some(mk([1536, 1024], None, 2)),
        Some(mk([2048, 2048], None, 3)),
    ];
    let retained = [mk([64, 64], Some((7, 1)), 1)];
    let spare = [mk([1024, 1536], None, 1), mk([128, 64], None, 2)];
    let pools = Pools {
        slots: &slots,
        retained: &retained,
        spare: &spare,
        bpp: 4,
    };
    let plan = [
        layer_with(64.0, 64.0, 1.0, 0.0, Some((7, 2))),
        layer_with(128.0, 64.0, 0.5, 0.0, None),
    ];
    planner.decide(&plan, &pools, budget, true, 4096, 16384);
    assert!(
        planner.moves.contains(&Move::DropSlot(1)),
        "oversized slot 1 drops directly: {:?}",
        planner.moves,
    );
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 1,
            from: Kept::Spare(1),
        }),
        "slot 1 claims fitting small spare: {:?}",
        planner.moves,
    );
    assert!(
        planner.moves.contains(&Move::Drop(Kept::Spare(0))),
        "end-of-pass trim must still evict oldest 6 MiB spare to stay <= 8 MiB: {:?}",
        planner.moves,
    );

    // Replay moves and assert final spare pool stays strictly within `spare_cap`.
    let mut live_slots = slots.to_vec();
    let mut live_retained = retained.to_vec();
    let mut live_spare = spare.to_vec();
    for &m in &planner.moves {
        match m {
            Move::Park(s) => {
                if let Some(t) = live_slots[s].take() {
                    live_spare.push(t);
                }
            }
            Move::DropSlot(s) => live_slots[s] = None,
            Move::Set {
                slot,
                from: Kept::Retained(at),
            } => live_slots[slot] = Some(live_retained.swap_remove(at)),
            Move::Set {
                slot,
                from: Kept::Spare(at),
            } => live_slots[slot] = Some(live_spare.swap_remove(at)),
            Move::Drop(Kept::Spare(at)) => {
                live_spare.swap_remove(at);
            }
            Move::Drop(Kept::Retained(at)) => {
                live_retained.swap_remove(at);
            }
            _ => {}
        }
    }
    let final_spare_bytes: u64 = live_spare.iter().map(|t| t.0.bytes).sum();
    assert!(
        final_spare_bytes <= spare_cap,
        "final spare bytes {final_spare_bytes} must be <= {spare_cap}",
    );
}

#[test]
fn mobile_tbdr_inline_transition_parks_and_reclaims_fullscreen_sheet_spare() {
    let mk = |size: [u32; 2], last_used: u64| {
        HeldTarget(super::super::Held {
            size,
            bytes: u64::from(size[0]) * u64::from(size[1]) * 4,
            cache: None,
            last_used,
            content: [0.0; 2], mipped: false,
        })
    };
    let sheet_bucket = [1280u32, 2752u32]; // 1220x2712 rounded to 64 px = 13.44 MiB SDR
    let budget = crate::layers::default_cache_budget_for_bpp(4);
    let inline_plan = [layer_with(1220.0, 2712.0, 1.0, 0.0, None)];
    let offscreen_plan = [layer_with(1220.0, 2712.0, 0.9, 0.0, None)];

    // 1. MOBILE_TBDR (16 MiB SDR cap): Offscreen -> Inline parks the 13.44 MiB target instead
    //    of dropping it, and Inline -> Offscreen reclaims it from Spare without Move::Create.
    let mut planner = Planner::default();
    let slots_open = [Some(mk(sheet_bucket, 1))];
    let pools_inline = Pools {
        slots: &slots_open,
        retained: &[],
        spare: &[],
        bpp: 4,
    };
    planner.decide_with_target_cap(
        &inline_plan,
        &pools_inline,
        budget,
        MAX_RETAINED_TARGETS,
        SparePolicy::MOBILE_TBDR,
        true,
        4096,
        16384,
    );
    assert_eq!(planner.dispositions, [Disposition::Inline]);
    assert!(
        planner.moves.contains(&Move::Park(0)),
        "MOBILE_TBDR must park 1220x2712 target on Offscreen -> Inline: {:?}",
        planner.moves,
    );
    assert!(
        !planner.moves.contains(&Move::DropSlot(0)),
        "MOBILE_TBDR must not drop 1220x2712 target on Offscreen -> Inline: {:?}",
        planner.moves,
    );
    assert!(
        !planner.moves.contains(&Move::Drop(Kept::Spare(0))),
        "MOBILE_TBDR must not trim parked 13.44 MiB spare: {:?}",
        planner.moves,
    );

    let slots_empty: [Option<HeldTarget>; 1] = [None];
    let spare_parked = [mk(sheet_bucket, 1)];
    let pools_reopen = Pools {
        slots: &slots_empty,
        retained: &[],
        spare: &spare_parked,
        bpp: 4,
    };
    planner.decide_with_target_cap(
        &offscreen_plan,
        &pools_reopen,
        budget,
        MAX_RETAINED_TARGETS,
        SparePolicy::MOBILE_TBDR,
        true,
        4096,
        16384,
    );
    assert!(
        planner.moves.contains(&Move::Set {
            slot: 0,
            from: Kept::Spare(0),
        }),
        "MOBILE_TBDR must reclaim parked 1220x2712 target on Inline -> Offscreen: {:?}",
        planner.moves,
    );
    assert!(
        !planner.moves.iter().any(|m| matches!(m, Move::Create { .. })),
        "MOBILE_TBDR must not allocate a fresh texture on reopen: {:?}",
        planner.moves,
    );

    // 2. Desktop STANDARD (8 MiB SDR) and INTEGRATED_GPU (2 MiB SDR) keep dropping 13.44 MiB.
    for policy in [SparePolicy::STANDARD, SparePolicy::INTEGRATED_GPU] {
        planner.decide_with_target_cap(
            &inline_plan,
            &pools_inline,
            budget,
            MAX_RETAINED_TARGETS,
            policy,
            true,
            4096,
            16384,
        );
        assert!(
            planner.moves.contains(&Move::DropSlot(0)),
            "{policy:?} must drop 13.44 MiB target on Offscreen -> Inline: {:?}",
            planner.moves,
        );
    }
}

fn plain_scissor_layer(
    begin: u32,
    end: u32,
    parent: Option<usize>,
    edges: [f32; 4],
    clip: [f32; 4],
    blend_mode: rune_core::BlendMode,
    isolated: bool,
) -> Layer {
    Layer {
        begin,
        end,
        parent,
        edges,
        vis: edges,
        clip,
        opacity: 1.0,
        blend_mode,
        isolated,
        frame: edges,
        ..oversized_layer()
    }
}

#[test]
fn outer_scissor_layer_isolates_for_porter_duff_child_and_explicit_flag_but_inlines_normal() {
    use rune_core::BlendMode;

    let outer_bounds = [100.0, 100.0, 500.0, 180.0];
    let inner_bounds = [100.0, 100.0, 500.0, 180.0];
    let mut planner = Planner::default();

    // 1. Integer-aligned outer layer + BlendMode::Normal child: both stay Disposition::Inline.
    let normal_plan = [
        plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
        plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, BlendMode::Normal, false),
    ];
    let slots2: [Option<TestTarget>; 2] = [None, None];
    let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
    planner.decide(&normal_plan, &pools2, 64 << 20, true, 4096, 8192);
    assert_eq!(planner.dispositions, vec![Disposition::Inline, Disposition::Inline]);

    // 2. Same outer layer + any non-normal BlendMode child: outer MUST NOT inline!
    for mode in [
        BlendMode::SrcAtop,
        BlendMode::SrcIn,
        BlendMode::DstIn,
        BlendMode::DstOut,
        BlendMode::Xor,
        BlendMode::Multiply,
    ] {
        let plan = [
            plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
            plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, mode, false),
        ];
        planner.decide(&plan, &pools2, 64 << 20, true, 4096, 8192);
        assert!(
            matches!(planner.dispositions[0], Disposition::Render { cache: None, .. }),
            "outer scissor layer scoping {mode:?} child must render offscreen, got {:?}",
            planner.dispositions[0],
        );
        assert!(
            matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }),
            "{mode:?} child must render offscreen, got {:?}",
            planner.dispositions[1],
        );
    }

    // 3. Hidden or empty non-normal child does NOT force outer layer to isolate.
    let mut hidden_child =
        plain_scissor_layer(2, 4, Some(0), inner_bounds, NO_CLIP, BlendMode::SrcIn, false);
    hidden_child.planned = Planned::Hidden;
    let hidden_plan = [
        plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
        hidden_child,
    ];
    planner.decide(&hidden_plan, &pools2, 64 << 20, true, 4096, 8192);
    assert_eq!(planner.dispositions, vec![Disposition::Inline, Disposition::Skip]);

    // 4. Grandparent (Normal) -> middle (Normal) -> child (SrcIn): middle isolates the SrcIn
    //    child while grandparent composites middle with SourceOver and stays Disposition::Inline.
    let nested_plan = [
        plain_scissor_layer(0, 7, None, outer_bounds, outer_bounds, BlendMode::Normal, false),
        plain_scissor_layer(1, 6, Some(0), outer_bounds, outer_bounds, BlendMode::Normal, false),
        plain_scissor_layer(3, 5, Some(1), inner_bounds, NO_CLIP, BlendMode::SrcIn, false),
    ];
    let slots3: [Option<TestTarget>; 3] = [None, None, None];
    let pools3 = Pools { slots: &slots3, retained: &[], spare: &[], bpp: 4 };
    planner.decide(&nested_plan, &pools3, 64 << 20, true, 4096, 8192);
    assert_eq!(planner.dispositions[0], Disposition::Inline);
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));
    assert!(matches!(planner.dispositions[2], Disposition::Render { cache: None, .. }));

    // 5. Explicit `isolated: true` isolates an integer-aligned layer even with Normal children.
    let explicit_plan = [
        plain_scissor_layer(0, 3, None, outer_bounds, outer_bounds, BlendMode::Normal, true),
    ];
    let slots1: [Option<TestTarget>; 1] = [None];
    let pools1 = Pools { slots: &slots1, retained: &[], spare: &[], bpp: 4 };
    planner.decide(&explicit_plan, &pools1, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::Render { cache: None, .. }));
}

#[test]
fn oversized_isolation_layer_clamps_to_vis_or_skips_porter_duff_children() {
    use rune_core::BlendMode;

    let mut planner = Planner::default();
    let child_bounds = [100.0, 100.0, 400.0, 180.0];

    // 1. Oversized container edges (10000x400 > max_target=4096) whose visible rect (400x200)
    //    fits within max_target: clamps to `vis` and stays isolated so SrcIn/SrcAtop still work.
    for mode in [BlendMode::SrcIn, BlendMode::SrcAtop] {
        let mut parent = plain_scissor_layer(
            0,
            5,
            None,
            [0.0, 0.0, 10_000.0, 400.0],
            NO_CLIP,
            BlendMode::Normal,
            false,
        );
        parent.vis = [0.0, 0.0, 400.0, 200.0];
        let child = plain_scissor_layer(2, 4, Some(0), child_bounds, NO_CLIP, mode, false);
        let plan = [parent, child];
        let slots2: [Option<TestTarget>; 2] = [None, None];
        let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
        planner.decide(&plan, &pools2, 64 << 20, true, 4096, 4096);
        assert_eq!(
            planner.dispositions[0],
            Disposition::Render { rect: [0.0, 0.0, 400.0, 200.0], cache: None },
            "oversized parent with fitting vis must clamp to vis and stay isolated for {mode:?}",
        );
        assert!(
            matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }),
            "{mode:?} child inside clamped isolated parent must still render",
        );
    }

    // 2. Truly oversized container (both edges and vis = 10000x400 > max_target=4096):
    //    parent falls back to Inline, normal child still inlines, and SrcIn/SrcAtop child is
    //    skipped rather than compositing against an unisolated opaque backdrop.
    for mode in [BlendMode::SrcIn, BlendMode::SrcAtop] {
        let parent = plain_scissor_layer(
            0,
            7,
            None,
            [0.0, 0.0, 10_000.0, 400.0],
            NO_CLIP,
            BlendMode::Normal,
            false,
        );
        let normal_child =
            plain_scissor_layer(1, 3, Some(0), child_bounds, NO_CLIP, BlendMode::Normal, false);
        let blend_child =
            plain_scissor_layer(4, 6, Some(0), child_bounds, NO_CLIP, mode, false);
        let plan = [parent, normal_child, blend_child];
        let slots3: [Option<TestTarget>; 3] = [None, None, None];
        let pools3 = Pools { slots: &slots3, retained: &[], spare: &[], bpp: 4 };
        planner.decide(&plan, &pools3, 64 << 20, true, 4096, 4096);
        assert_eq!(planner.dispositions[0], Disposition::Inline);
        assert_eq!(planner.dispositions[1], Disposition::Inline);
        assert_eq!(
            planner.dispositions[2],
            Disposition::Skip,
            "{mode:?} child must be skipped when parent overflows max_target to Inline",
        );
    }
}

#[test]
fn nested_scroll_fade_blur_downgrades_preserving_inner_fade_or_inlining_plain_scissor() {
    use rune_core::BlendMode;

    let outer_bounds = [0.0, 0.0, 300.0, 300.0];
    let inner_bounds = [20.0, 20.0, 220.0, 160.0];
    let alpha_fade = crate::pack_fade([0.0, 24.0, 0.0, 0.0], inner_bounds, inner_bounds);
    assert_eq!(alpha_fade[3], 0, "alpha-only fade must leave corner radii lane zero");
    let mut planner = Planner::default();

    // 1. Direct nested scroll_fade_blur with alpha fade falls through to Disposition::Render.
    let mut outer = plain_scissor_layer(0, 5, None, outer_bounds, outer_bounds, BlendMode::Normal, false);
    outer.scroll_fade_blur = Some(0);
    let mut inner_faded = plain_scissor_layer(1, 4, Some(0), inner_bounds, inner_bounds, BlendMode::Normal, false);
    inner_faded.scroll_fade_blur = Some(1);
    inner_faded.fade = alpha_fade;
    let plan_faded = [outer, inner_faded];
    let slots2: [Option<TestTarget>; 2] = [None, None];
    let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
    planner.decide(&plan_faded, &pools2, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::ScrollFadeBlur { .. }));
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));

    // 2. Direct nested scroll_fade_blur with rounded corners also falls through to Disposition::Render.
    let mut inner_rounded = plain_scissor_layer(1, 4, Some(0), inner_bounds, inner_bounds, BlendMode::Normal, false);
    inner_rounded.scroll_fade_blur = Some(1);
    inner_rounded.fade[3] = crate::pack_clip_radii(inner_bounds, [8.0; 4]);
    let plan_rounded = [outer, inner_rounded];
    planner.decide(&plan_rounded, &pools2, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::ScrollFadeBlur { .. }));
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));

    // 3. Direct nested scroll_fade_blur with plain scissor falls through to Disposition::Inline.
    let mut inner_plain = plain_scissor_layer(1, 4, Some(0), inner_bounds, inner_bounds, BlendMode::Normal, false);
    inner_plain.scroll_fade_blur = Some(1);
    let plan_plain = [outer, inner_plain];
    planner.decide(&plan_plain, &pools2, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::ScrollFadeBlur { .. }));
    assert_eq!(planner.dispositions[1], Disposition::Inline);

    // 4. Grandchild scroll_fade_blur behind an inline middle layer also downgrades cleanly.
    let mid_inline = plain_scissor_layer(1, 6, Some(0), outer_bounds, outer_bounds, BlendMode::Normal, false);
    let mut grand_faded = plain_scissor_layer(2, 5, Some(1), inner_bounds, inner_bounds, BlendMode::Normal, false);
    grand_faded.scroll_fade_blur = Some(1);
    grand_faded.fade = alpha_fade;
    let mut outer3 = outer;
    outer3.end = 7;
    let plan_grand = [outer3, mid_inline, grand_faded];
    let slots3: [Option<TestTarget>; 3] = [None, None, None];
    let pools3 = Pools { slots: &slots3, retained: &[], spare: &[], bpp: 4 };
    planner.decide(&plan_grand, &pools3, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::ScrollFadeBlur { .. }));
    assert_eq!(planner.dispositions[1], Disposition::Inline);
    assert!(matches!(planner.dispositions[2], Disposition::Render { cache: None, .. }));
}

#[test]
fn sanitize_layer_opacity_maps_non_finite_and_non_positive_to_zero() {
    use crate::layers::policy::{needed_layer_features, sanitize_layer_opacity};

    for zero in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, -0.0, 0.0] {
        assert_eq!(sanitize_layer_opacity(zero).to_bits(), 0.0f32.to_bits(), "input {zero}");
    }
    assert_eq!(sanitize_layer_opacity(0.25), 0.25);
    assert_eq!(sanitize_layer_opacity(1.0), 1.0);
    assert_eq!(sanitize_layer_opacity(1.5), 1.0);
    assert_eq!(sanitize_layer_opacity(f32::MAX), 1.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut layer =
            crate::Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, crate::LayerSpec::default());
        layer.fill[3] = bad;
        layer.params[2] = 4.0;
        assert_eq!(needed_layer_features(&[layer, crate::Instance::end_layer()]), (false, false, false));
    }
}

#[cfg(feature = "media")]
#[test]
fn isolated_surfaces_treats_nan_blend_child_as_hidden() {
    let parent =
        crate::Instance::begin_layer([0.0, 0.0, 100.0, 100.0], NO_CLIP, crate::LayerSpec::default());
    let mut child =
        crate::Instance::begin_layer([0.0, 0.0, 50.0, 50.0], NO_CLIP, crate::LayerSpec::default())
            .with_blend_mode(rune_core::BlendMode::Multiply);
    child.fill[3] = f32::NAN;
    let instances = [parent, child, crate::Instance::end_layer(), crate::Instance::end_layer()];
    let mut draw = rune_image::place::SurfaceDraw::new(0u32, [0.0, 0.0, 40.0, 40.0]);
    draw.before_instance = 1;
    assert_eq!(crate::layers::isolated_surfaces(&[draw], &instances), vec![false]);
}

#[test]
fn bucket_of_distinguishes_nan_from_oversized_and_saturates_rounding() {
    assert_eq!(bucket_of([0.0, 0.0, f32::NAN, f32::NAN]), ([0, 0], 0, 0));
    assert_eq!(bucket_of([0.0, 0.0, f32::NEG_INFINITY, -5.0]), ([0, 0], 0, 0));
    assert_eq!(bucket_of([0.0, 0.0, 0.0, -0.0]), ([0, 0], 0, 0));
    assert_eq!(bucket_of([0.0, 0.0, f32::INFINITY, 10.0]), ([u32::MAX, BUCKET], u32::MAX, 10));
    assert_eq!(
        bucket_of([0.0, 0.0, f32::MAX, u32::MAX as f32]),
        ([u32::MAX, u32::MAX], u32::MAX, u32::MAX),
    );
    assert_eq!(bucket_of([0.0, 0.0, 64.0, 65.0]), ([64, 128], 64, 65));

    let mut planner = Planner::default();
    let mut inf_with_vis = layer_with(f32::INFINITY, 64.0, 0.5, 0.0, Some((7, 1)));
    inf_with_vis.vis = [0.0, 0.0, 100.0, 64.0];
    let mut inf_all = layer_with(f32::INFINITY, f32::INFINITY, 0.5, 0.0, Some((8, 1)));
    inf_all.begin = 3;
    inf_all.end = 5;
    let plan = [inf_with_vis, inf_all];
    let slots: [Option<TestTarget>; 2] = [None, None];
    let pools = Pools { slots: &slots, retained: &[], spare: &[], bpp: 8 };
    planner.decide(&plan, &pools, 64 << 20, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::Render { cache: None, .. }));
    assert_eq!(planner.dispositions[1], Disposition::Inline);
}

#[test]
fn decide_rejects_zero_bucket_cache_and_saturates_active_bytes() {
    let mut planner = Planner::default();

    // Sub-pixel cached layer rounds to a zero-width bucket and must not consume `max_caches`.
    let sub = layer_with(0.5, 16.0, 0.5, 0.0, Some((1, 1)));
    let mut normal = layer_with(64.0, 64.0, 0.5, 0.0, Some((2, 1)));
    normal.begin = 3;
    normal.end = 5;
    let slots2: [Option<HeldTarget>; 2] = [None, None];
    let pools2 = Pools { slots: &slots2, retained: &[], spare: &[], bpp: 4 };
    planner.decide_with_target_cap(
        &[sub, normal],
        &pools2,
        64 * 1024,
        1,
        SparePolicy::STANDARD,
        true,
        4096,
        8192,
    );
    assert_eq!(planner.dispositions[0], Disposition::Skip);
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: Some((2, 1)), .. }));

    // Near-`u64::MAX` retained + new cache additions saturate instead of overflowing or wrapping.
    let huge = u64::MAX - 10;
    let retained = [
        HeldTarget(super::super::Held {
            size: [64, 64],
            bytes: huge,
            cache: Some((10, 1)),
            last_used: 2,
            content: [0.0; 2], mipped: false,
        }),
        HeldTarget(super::super::Held {
            size: [64, 64],
            bytes: 100,
            cache: Some((11, 1)),
            last_used: 1,
            content: [0.0; 2], mipped: false,
        }),
    ];
    let mut l0 = layer_with(64.0, 64.0, 0.5, 0.0, Some((10, 1)));
    let mut l1 = layer_with(64.0, 64.0, 0.5, 0.0, Some((11, 1)));
    let mut l2 = layer_with(64.0, 64.0, 0.5, 0.0, Some((12, 1)));
    (l0.begin, l0.end) = (0, 2);
    (l1.begin, l1.end) = (3, 5);
    (l2.begin, l2.end) = (6, 8);
    let slots3: [Option<HeldTarget>; 3] = [None, None, None];
    let pools3 = Pools { slots: &slots3, retained: &retained, spare: &[], bpp: 4 };
    planner.decide(&[l0, l1, l2], &pools3, huge, true, 4096, 8192);
    assert!(matches!(planner.dispositions[0], Disposition::Cached { cache: Some((10, 1)), .. }));
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));
    assert!(matches!(planner.dispositions[2], Disposition::Render { cache: None, .. }));

    // Zero-bucket and `> max_dim` retained hits are skipped on the fast path.
    let mk_h = |size, bytes, cache, last_used| {
        HeldTarget(super::super::Held { size, bytes, cache, last_used, content: [0.0; 2], mipped: false })
    };
    let fast_ret = [mk_h([64, 64], 16_384, Some((20, 1)), 1), mk_h([4096, 64], 16_384, Some((21, 1)), 2)];
    let sub_hit = layer_with(0.5, 16.0, 0.5, 0.0, Some((20, 1)));
    let mut big_hit = layer_with(5000.0, 64.0, 0.5, 0.0, Some((21, 1)));
    (big_hit.begin, big_hit.end) = (3, 5);
    planner.decide_with_target_cap(
        &[sub_hit, big_hit],
        &Pools { slots: &slots2, retained: &fast_ret, spare: &[], bpp: 4 },
        64 << 20,
        4,
        SparePolicy::STANDARD,
        true,
        4096,
        8192,
    );
    assert_eq!(planner.dispositions[0], Disposition::Skip);
    assert!(matches!(planner.dispositions[1], Disposition::Render { cache: None, .. }));

    // `trim` and `trim_parked` saturate totals past `u64::MAX` without panicking or stopping early.
    let near_max = u64::MAX - 5;
    let two_huge = [mk_h([64, 64], near_max, Some((30, 1)), 1), mk_h([64, 64], near_max, Some((31, 1)), 2)];
    let plain = layer_with(64.0, 64.0, 1.0, 0.0, None);
    let slot1 = [Some(mk_h([64, 64], 16_384, None, 3))];
    let spares_huge = [mk_h([64, 64], near_max, None, 1), mk_h([64, 64], near_max, None, 2)];
    planner.decide(
        &[plain],
        &Pools { slots: &slot1, retained: &two_huge, spare: &spares_huge, bpp: 4 },
        u64::MAX - 3,
        true,
        4096,
        8192,
    );
    assert_eq!(planner.moves.iter().filter(|m| matches!(m, Move::Drop(Kept::Retained(_)))).count(), 1);
    assert_eq!(planner.moves.iter().filter(|m| matches!(m, Move::Drop(Kept::Spare(_)))).count(), 2);

    planner.decide(
        &[plain],
        &Pools { slots: &[None], retained: &two_huge, spare: &[], bpp: 4 },
        u64::MAX - 10,
        true,
        4096,
        8192,
    );
    assert_eq!(planner.moves.iter().filter(|m| matches!(m, Move::Drop(Kept::Retained(_)))).count(), 2);
}
