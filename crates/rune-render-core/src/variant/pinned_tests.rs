use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc,
};

use super::{PinnedState, compile_slots};

#[test]
fn compile_slots_aborts_before_first_slot_when_pre_cancelled() {
    let cancel = AtomicBool::new(true);
    let built = AtomicUsize::new(0);
    let result: Option<Vec<Option<usize>>> = compile_slots(7, &cancel, |index| {
        built.fetch_add(1, Ordering::Relaxed);
        Some(index)
    });
    assert!(result.is_none(), "pre-cancelled compile_slots must return None");
    assert_eq!(built.load(Ordering::Relaxed), 0, "no slot may compile when pre-cancelled");
}

#[test]
fn compile_slots_short_circuits_remaining_slots_on_cancel() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(7, &cancel, |index| {
        visited.push(index);
        if index == 1 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "mid-loop cancellation must discard partial result");
    assert_eq!(visited, vec![0, 1], "slots 2..7 must not run once cancelled");
}

#[test]
fn compile_slots_discards_result_when_cancelled_during_final_slot() {
    let cancel = AtomicBool::new(false);
    let mut visited = Vec::new();
    let result = compile_slots(3, &cancel, |index| {
        visited.push(index);
        if index == 2 {
            cancel.store(true, Ordering::Release);
        }
        Some(index)
    });
    assert!(result.is_none(), "cancel during final slot must suppress cache publish/flush");
    assert_eq!(visited, vec![0, 1, 2]);
}

#[test]
fn compile_slots_completes_all_slots_when_uncancelled() {
    let cancel = AtomicBool::new(false);
    let result = compile_slots(7, &cancel, |index| (index != 3).then_some(index));
    assert_eq!(
        result,
        Some(vec![Some(0), Some(1), Some(2), None, Some(4), Some(5), Some(6)]),
    );
}

#[test]
fn drop_cancels_in_flight_worker_and_joins_before_returning() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (started_tx, started_rx) = mpsc::channel();
    let built_slots = Arc::new(AtomicUsize::new(0));
    let flush_called = Arc::new(AtomicBool::new(false));
    let worker_exited = Arc::new(AtomicBool::new(false));

    let slots_w = Arc::clone(&built_slots);
    let flush_w = Arc::clone(&flush_called);
    let exited_w = Arc::clone(&worker_exited);

    let mut state = PinnedState::default();
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |cancel, sent| {
        let _mark = ExitMark(exited_w);
        let built = compile_slots(7, &cancel, |index| {
            slots_w.fetch_add(1, Ordering::AcqRel);
            if index == 0 {
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
            }
            Some(index)
        });
        if built.is_some() && !cancel.load(Ordering::Acquire) {
            flush_w.store(true, Ordering::Release);
            sent.send(Vec::new()).ok();
        }
    }));
    assert!(state.is_building());
    started_rx.recv().expect("worker entered slot 0");

    drop(state);

    assert!(
        worker_exited.load(Ordering::Acquire),
        "PinnedState::drop must join the worker thread before returning",
    );
    assert_eq!(
        built_slots.load(Ordering::Acquire),
        1,
        "cancellation must abort before compiling slots 1..7",
    );
    assert!(
        !flush_called.load(Ordering::Acquire),
        "cancelled worker must not invoke cache flush or publish results",
    );
}

#[test]
fn drop_joins_previously_cancelled_draining_workers() {
    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let (s1_tx, s1_rx) = mpsc::channel();
    let (s2_tx, s2_rx) = mpsc::channel();
    let exited1 = Arc::new(AtomicBool::new(false));
    let exited2 = Arc::new(AtomicBool::new(false));

    let e1 = Arc::clone(&exited1);
    let e2 = Arc::clone(&exited2);

    let mut state = PinnedState::default();
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |cancel, _sent| {
        let _mark = ExitMark(e1);
        s1_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s1_rx.recv().expect("worker 1 started");

    // Replacing the active worker cancels worker 1 into `draining` without blocking.
    assert!(state.spawn(rune_gpu::TextureFormat::Rgba16Float, move |cancel, _sent| {
        let _mark = ExitMark(e2);
        s2_tx.send(()).ok();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
    }));
    s2_rx.recv().expect("worker 2 started");

    drop(state);

    assert!(exited1.load(Ordering::Acquire), "Drop must join draining worker 1");
    assert!(exited2.load(Ordering::Acquire), "Drop must join active worker 2");
}

#[test]
fn drop_ignores_worker_panic_without_propagating() {
    let (started_tx, started_rx) = mpsc::channel();
    let mut state = PinnedState::default();
    assert!(state.spawn(rune_gpu::TextureFormat::Bgra8Unorm, move |_cancel, _sent| {
        started_tx.send(()).ok();
        panic!("simulated pinned-pipeline compile panic");
    }));
    started_rx.recv().expect("worker started");
    // Must join cleanly without re-panicking on drop.
    drop(state);
}

#[test]
fn scatter_dxbc_slots_places_triangle_by_slot_not_raw_kind() {
    use super::super::{
        PINNED_SLOT_GLYPH, PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_GRADIENT, PINNED_SLOT_IMAGE, PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_LAYER, PINNED_SLOT_LAYER_OPAQUE, PINNED_SLOT_RECT, PINNED_SLOT_RECT_FAST,
        PINNED_SLOT_RECT_OPAQUE,
        PINNED_SLOT_SHADOW, PINNED_SLOT_TRIANGLE, PINNED_SLOTS,
    };

    let full = super::scatter_dxbc_slots(vec![
        Some("rect"),
        Some("shadow"),
        Some("glyph"),
        Some("tri"),
        Some("glyph_atlas"),
        Some("image"),
        Some("layer"),
    ]);
    assert_eq!(full.len(), PINNED_SLOTS);
    assert_eq!(full[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(full[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(full[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(full[PINNED_SLOT_IMAGE], Some("image"));
    assert_eq!(full[PINNED_SLOT_GLYPH_ATLAS], Some("glyph_atlas"));
    assert_eq!(full[PINNED_SLOT_LAYER], Some("layer"));
    assert_eq!(full[PINNED_SLOT_TRIANGLE], Some("tri"));
    // Vulkan-only `image_fast` remains `None` on DX12.
    assert_eq!(full[PINNED_SLOT_IMAGE_FAST], None);
    assert_eq!(full[PINNED_SLOT_RECT_OPAQUE], None);
    assert_eq!(full[PINNED_SLOT_RECT_FAST], None);
    assert_eq!(full[PINNED_SLOT_LAYER_OPAQUE], None);
    assert_eq!(full[PINNED_SLOT_GRADIENT], None);

    // Cold/stale triangle, glyph-atlas, image, and layer slots leave their slots `None` while
    // preserving core slots.
    let stale = super::scatter_dxbc_slots(vec![
        Some("rect"),
        Some("shadow"),
        Some("glyph"),
        None,
        None,
        None,
        None,
    ]);
    assert_eq!(stale[PINNED_SLOT_RECT], Some("rect"));
    assert_eq!(stale[PINNED_SLOT_SHADOW], Some("shadow"));
    assert_eq!(stale[PINNED_SLOT_GLYPH], Some("glyph"));
    assert_eq!(stale[PINNED_SLOT_IMAGE], None);
    assert_eq!(stale[PINNED_SLOT_GLYPH_ATLAS], None);
    assert_eq!(stale[PINNED_SLOT_LAYER], None);
    assert_eq!(stale[PINNED_SLOT_TRIANGLE], None);
}

#[test]
fn dxbc_pinned_specs_select_dedicated_layer_and_image_slots() {
    use super::super::{
        DXBC_PINNED, DXBC_PINNED_KINDS, PINNED_SLOT_IMAGE, PINNED_SLOT_IMAGE_FAST,
        PINNED_SLOT_LAYER, PINNED_SLOT_TRIANGLE, pinned_classic_wgsl, pinned_spec_wgsl_blake3,
        pinned_wgsl,
    };
    use crate::Kind;

    assert_eq!(DXBC_PINNED.len(), 7);
    assert_eq!(DXBC_PINNED_KINDS, [0, 1, 2, 6, 2, 7, 8]);

    let image_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_IMAGE)
        .expect("PINNED_SLOT_IMAGE must map to a dedicated DXBC_PINNED spec");
    let layer_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_LAYER)
        .expect("PINNED_SLOT_LAYER must map to a dedicated DXBC_PINNED spec");
    let tri_idx = crate::dxbc::pinned_spec_index(PINNED_SLOT_TRIANGLE)
        .expect("PINNED_SLOT_TRIANGLE must map to a dedicated DXBC_PINNED spec");
    assert_eq!(crate::dxbc::pinned_spec_index(PINNED_SLOT_IMAGE_FAST), None);

    assert_eq!(image_idx, 5);
    assert_eq!(layer_idx, 6);
    assert_ne!(layer_idx, tri_idx, "slot 6 Layer must not collide with Kind::Triangle (6)");

    let image_spec = DXBC_PINNED[image_idx];
    assert_eq!(image_spec.slot, PINNED_SLOT_IMAGE);
    assert_eq!(image_spec.kind, Kind::Image.as_u32());
    assert!(image_spec.classic, "DXBC image fragment should compile from outline-free Classic WGSL");
    assert_eq!(image_spec.tag, "k7");

    let layer_spec = DXBC_PINNED[layer_idx];
    assert_eq!(layer_spec.slot, PINNED_SLOT_LAYER);
    assert_eq!(layer_spec.kind, Kind::Layer.as_u32());
    assert!(layer_spec.classic, "DXBC layer fragment should compile from outline-free Classic WGSL");
    assert_eq!(layer_spec.tag, "k8");

    // Verify each spec hashes its outline-free Classic WGSL rather than Windfoil WGSL.
    let hash_lf = |src: String| {
        let lf = if src.contains('\r') { src.replace("\r\n", "\n") } else { src };
        rune_core::blake3::hash(lf.as_bytes()).to_hex().to_string()
    };
    let image_hash = pinned_spec_wgsl_blake3(image_spec).expect("image spec WGSL hash");
    let layer_hash = pinned_spec_wgsl_blake3(layer_spec).expect("layer spec WGSL hash");
    assert_ne!(image_hash, layer_hash);
    assert_eq!(image_hash, hash_lf(pinned_classic_wgsl(Kind::Image.as_u32()).expect("classic image wgsl")));
    assert_eq!(layer_hash, hash_lf(pinned_classic_wgsl(Kind::Layer.as_u32()).expect("classic layer wgsl")));
    assert_ne!(image_hash, hash_lf(pinned_wgsl(Kind::Image.as_u32()).expect("windfoil image wgsl")));
    assert_ne!(layer_hash, hash_lf(pinned_wgsl(Kind::Layer.as_u32()).expect("windfoil layer wgsl")));
}

#[test]
fn pinned_state_shared_drop_joins_when_last_and_skips_when_sibling_active() {
    use super::super::coord::{PinnedCoordinator, PinnedKey, PinnedWork, PublishOutcome, SubmitOutcome};

    struct ExitMark(Arc<AtomicBool>);
    impl Drop for ExitMark {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release);
        }
    }

    let coord = Arc::new(PinnedCoordinator::<Vec<Option<rune_gpu::RenderPipeline>>>::new());
    let key = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: false, windfoil: true, mask: super::super::demand::ALL_SLOTS_MASK };
    let (started_tx, started_rx) = mpsc::channel();
    let exited = Arc::new(AtomicBool::new(false));
    let exited_w = Arc::clone(&exited);

    let SubmitOutcome::InFlight(j1) = coord.submit(
        key,
        || None,
        move || PinnedWork {
            build: Box::new(move |cancel| {
                let _mark = ExitMark(exited_w);
                started_tx.send(()).ok();
                while !cancel.load(Ordering::Acquire) {
                    std::thread::yield_now();
                }
                None
            }),
            publish: Box::new(|_| PublishOutcome::Published(None)),
            post_publish: Box::new(|| {}),
        },
    ) else {
        panic!("expected InFlight");
    };
    started_rx.recv().expect("worker started");

    let SubmitOutcome::InFlight(j2) = coord.submit(
        key,
        || None,
        || panic!("second PinnedState must attach to existing build"),
    ) else {
        panic!("expected shared InFlight");
    };

    let mut s1 = PinnedState::default();
    let mut s2 = PinnedState::default();
    s1.attach_shared(key.format, Arc::clone(&coord), j1);
    s2.attach_shared(key.format, Arc::clone(&coord), j2);
    assert!(s1.is_building());
    assert!(s2.is_building());

    // Dropping the first renderer's PinnedState detaches without cancelling or stalling.
    drop(s1);
    assert!(!exited.load(Ordering::Acquire), "shared worker must keep running for s2");

    // Dropping the final renderer's PinnedState cancels and joins the shared worker.
    drop(s2);
    assert!(exited.load(Ordering::Acquire), "last PinnedState::drop must join shared worker");
    assert!(coord.is_idle());
}

#[test]
fn pinned_key_separates_classic_and_windfoil_layouts() {
    use super::super::coord::PinnedKey;
    let mask = super::super::demand::ALL_SLOTS_MASK;
    let classic = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: true, windfoil: false, mask };
    let windfoil = PinnedKey { format: rune_gpu::TextureFormat::Bgra8UnormSrgb, precompiled: true, windfoil: true, mask };
    assert_ne!(classic, windfoil);
}

#[test]
fn pinned_key_separates_slot_masks() {
    use super::super::coord::PinnedKey;
    use super::super::{PINNED_SLOT_RECT_FAST, PINNED_SLOT_TRIANGLE};
    let rect = PinnedKey {
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        precompiled: false,
        windfoil: true,
        mask: 1 << PINNED_SLOT_RECT_FAST,
    };
    let tri = PinnedKey { mask: 1 << PINNED_SLOT_TRIANGLE, ..rect };
    assert_ne!(rect, tri);
}

#[test]
fn pinned_demand_tracks_only_seen_slots_and_never_retries_finished() {
    use super::super::demand::{ALL_SLOTS_MASK, PinnedDemand, slots_for_kinds};
    use super::super::{
        PINNED_SLOT_GLYPH_ATLAS, PINNED_SLOT_GRADIENT, PINNED_SLOT_LAYER,
        PINNED_SLOT_LAYER_OPAQUE, PINNED_SLOT_RECT_FAST, PINNED_SLOT_TRIANGLE,
    };
    use crate::draw::RunKind;

    let mut d = PinnedDemand::default();
    assert_eq!(d.eligible(), None);
    assert_eq!(d.missing(false), 0);
    assert_eq!(d.missing(true), ALL_SLOTS_MASK);

    d.set_eligible(true);
    let bar_mask = (1 << PINNED_SLOT_RECT_FAST) | (1 << PINNED_SLOT_GLYPH_ATLAS);
    assert!(d.observe_kinds(&[RunKind::RectFast, RunKind::AtlasGlyph, RunKind::Other], false));
    assert!(!d.observe_kinds(&[RunKind::RectFast, RunKind::AtlasGlyph], false));
    assert_eq!(d.missing(false), bar_mask);
    assert_eq!(d.missing(false) & (1 << PINNED_SLOT_TRIANGLE), 0);
    assert_eq!(d.missing(false) & (1 << PINNED_SLOT_GRADIENT), 0);
    assert_eq!(d.missing(false) & (1 << PINNED_SLOT_LAYER), 0);

    // Cancel returns in-flight slots to missing; finish marks them attempted (even on failure).
    d.begin(bar_mask);
    assert_eq!(d.missing(false), 0);
    d.cancel();
    assert_eq!(d.missing(false), bar_mask);
    d.begin(bar_mask);
    assert!(d.observe(1 << PINNED_SLOT_TRIANGLE));
    assert_eq!(d.missing(false), 1 << PINNED_SLOT_TRIANGLE);
    d.finish(true);
    assert_eq!(d.missing(false), 1 << PINNED_SLOT_TRIANGLE);

    // Cache hit marks a slot attempted without building it.
    d.note_present(1 << PINNED_SLOT_TRIANGLE);
    assert_eq!(d.missing(false), 0);

    // Switching formats keeps seen demand and seeds attempted from restored slots.
    d.reset_format(1 << PINNED_SLOT_RECT_FAST);
    assert_eq!(d.missing(false), (1 << PINNED_SLOT_GLYPH_ATLAS) | (1 << PINNED_SLOT_TRIANGLE));

    // In-flight completion for a stale format must not mark the new format attempted.
    d.begin(1 << PINNED_SLOT_GLYPH_ATLAS);
    d.finish(false);
    assert_eq!(d.missing(false), (1 << PINNED_SLOT_GLYPH_ATLAS) | (1 << PINNED_SLOT_TRIANGLE));

    // Layers demand both layer composite slots; ineligible adapters saturate immediately.
    let layer_bits = slots_for_kinds(&[], true);
    assert_eq!(layer_bits, (1 << PINNED_SLOT_LAYER) | (1 << PINNED_SLOT_LAYER_OPAQUE));
    d.set_eligible(false);
    assert!(d.is_saturated());
    assert_eq!(d.missing(true), 0);
    assert!(!d.observe(layer_bits));

    // Uber change clears eligibility and per-format progress while preserving seen slots.
    d.reset_uber();
    assert_eq!(d.eligible(), None);
    assert_eq!(d.missing(false), bar_mask | (1 << PINNED_SLOT_TRIANGLE));
}

#[test]
fn merge_pinned_slots_preserves_existing_and_returns_duplicates() {
    use super::super::demand::{merge_into_option, merge_pinned_slots, present_mask};

    let mut dst = vec![Some("r0"), None, None];
    let displaced = merge_pinned_slots(&mut dst, vec![Some("r0_dup"), None, Some("g2"), Some("i3")]);
    assert_eq!(dst, vec![Some("r0"), None, Some("g2"), Some("i3")]);
    assert_eq!(displaced, vec![Some("r0_dup")]);
    assert_eq!(present_mask(&dst), 0b1101);

    let mut opt = None;
    merge_into_option(&mut opt, vec![None, Some("s1")]);
    merge_into_option(&mut opt, vec![Some("r0"), Some("s1_dup")]);
    assert_eq!(opt, Some(vec![Some("r0"), Some("s1")]));
}
