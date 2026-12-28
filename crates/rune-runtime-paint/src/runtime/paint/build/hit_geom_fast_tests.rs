//! Unit tests for lazy `drawn`/`drawn_scale` equality reuse, drag-hit slant short-circuiting,
//! fused single-pass modal scope scanning, and `text_spec` hover/link movement in `hit_geom`.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::RefCell;

use crate::runtime::RuntimeCore;
use crate::runtime::input::capture::HoverBasis;
use crate::runtime::input::focus::{ActiveModal, ModalGeomCache, ModalScope};
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::inh::Inh;
use crate::runtime::semantic::A11yTreeSlot;
use crate::{Cx, El, Env, Link, Runtime, col, el, text};

use super::{PaintBuildHitGeomCoreExt, drawn_bits_equal, drawn_scale_bits_equal};

struct StubA11y;

impl A11yTreeSlot for StubA11y {
    fn rest(&mut self) {}
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

fn committed_runtime(view: fn(&(), &mut Cx<()>) -> El) -> Runtime<()> {
    crate::register_paint_hooks();
    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    let tx = rt.transaction();
    rt.commit(&tx);
    rt
}

fn slot_of(core: &RuntimeCore, key: &str) -> usize {
    core.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .expect("committed node slot")
}

fn seed_steady_frame(core: &mut RuntimeCore) {
    let n = core.tree.slot_cap();
    let drawn: Vec<[f32; 4]> = (0..n).map(|i| [(i as f32) * 10.0, 0.0, 8.0, 8.0]).collect();
    let inh = vec![Inh::default(); n];
    core.paint.drawn = drawn.clone();
    core.paint.drawn_scale.clear();
    core.paint.inh_scratch = inh.clone();
    core.hit.hits.clear();
    core.hit.help_hits.clear();
    {
        let keep = core.paint.keep.or_insert();
        keep.drawn = drawn;
        keep.drawn_scale.clear();
        keep.inh = inh;
        keep.hits.clear();
        keep.help.clear();
    }
    core.pointer.pos = Some((12.0, 12.0));
    core.pointer.hover_cache.borrow_mut().basis = Some(HoverBasis::default());
    let primed = core.update_hit_geom_gens(true);
    assert!(primed, "initial frame seeds hit_geom_meta");
}

fn slot_mask(n: usize, active: &[usize]) -> Box<[bool]> {
    let mut mask = vec![false; n];
    for &i in active {
        mask[i] = true;
    }
    mask.into_boxed_slice()
}

#[test]
fn bitwise_equality_helpers_distinguish_signed_zero_and_lengths() {
    assert!(drawn_bits_equal(&[], &[]));
    assert!(drawn_bits_equal(&[[1.0, 2.0, 3.0, 4.0]], &[[1.0, 2.0, 3.0, 4.0]]));
    assert!(!drawn_bits_equal(&[[0.0; 4]], &[[-0.0, 0.0, 0.0, 0.0]]));
    assert!(!drawn_bits_equal(&[[1.0; 4]], &[[1.0; 4], [1.0; 4]]));

    assert!(drawn_scale_bits_equal(&[], &[]));
    assert!(drawn_scale_bits_equal(&[], &[1.0, 1.0]));
    assert!(drawn_scale_bits_equal(&[1.0, 1.0], &[]));
    assert!(!drawn_scale_bits_equal(&[], &[1.0, 2.0]));
    assert!(!drawn_scale_bits_equal(&[0.0], &[-0.0]));
    assert!(!drawn_scale_bits_equal(&[1.0], &[1.0, 1.0]));
}

#[test]
fn stationary_drawn_respects_opacity_threshold_and_reuses_a11y_diff() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .size(240.0, 160.0)
            .child(el().key("badge").size(20.0, 20.0))
            .child(el().key("plain").hover_passes_below().size(20.0, 20.0))
    }

    let mut rt = committed_runtime(view);
    let core = rt.core_mut();
    let badge = slot_of(core, "badge");
    let plain = slot_of(core, "plain");
    let n = core.tree.slot_cap();
    core.host.a11y = Some(Box::new(StubA11y));
    seed_steady_frame(core);

    let (h0, d0, g0) = (core.tree.hit_geom_gen, core.tree.drag_hit_gen, core.paint.drawn_gen());

    // Opacity staying strictly above 0.001 leaves hit_geom_gen, drag_hit_gen, and drawn_gen flat.
    core.paint.keep.or_insert().inh[badge].opacity = 0.002;
    core.paint.inh_scratch[badge].opacity = 0.5;
    assert!(!core.update_hit_geom_gens(true));
    assert_eq!((core.tree.hit_geom_gen, core.tree.drag_hit_gen, core.paint.drawn_gen()), (h0, d0, g0));

    // Crossing 0.001 downward with stationary drawn bumps hit_geom_gen without bumping drawn_gen.
    core.paint.inh_scratch[badge].opacity = 0.0;
    assert!(core.update_hit_geom_gens(true));
    assert_eq!(core.tree.hit_geom_gen, h0 + 1);
    assert_eq!(core.paint.drawn_gen(), g0);

    // Staying at or below 0.001 (0.0 -> 0.001) does not cross the threshold.
    core.paint.keep.or_insert().inh[badge].opacity = 0.0;
    core.paint.inh_scratch[badge].opacity = 0.001;
    assert!(!core.update_hit_geom_gens(true));

    // Crossing 0.001 upward bumps hit_geom_gen while keeping drawn_gen steady.
    core.paint.keep.or_insert().inh[badge].opacity = 0.001;
    core.paint.inh_scratch[badge].opacity = 0.002;
    assert!(core.update_hit_geom_gens(true));
    assert_eq!(core.paint.drawn_gen(), g0);

    // Materialized all-1.0 drawn_scale matches empty prev drawn_scale bitwise.
    core.paint.keep.or_insert().inh[badge].opacity = 1.0;
    core.paint.inh_scratch[badge].opacity = 1.0;
    core.paint.drawn_scale = vec![1.0; n];
    assert!(!core.update_hit_geom_gens(true));
    assert_eq!(core.paint.drawn_gen(), g0);

    // Signed-zero flip on a hover_passes_below node keeps hit_geom_gen flat but bumps drawn_gen.
    core.paint.drawn_scale.clear();
    core.paint.drawn[plain][1] = -0.0;
    assert!(!core.update_hit_geom_gens(true));
    assert_ne!(core.paint.drawn_gen(), g0);
}

#[test]
fn slanted_hit_drag_short_circuits_when_drawn_matches_and_fires_on_change() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .hover_passes_below()
            .size(240.0, 160.0)
            .child(el().key("slanted").hover_passes_below().size(40.0, 20.0).slant(0.35))
            .child(el().key("plain").hover_passes_below().size(40.0, 20.0))
    }

    let mut rt = committed_runtime(view);
    let core = rt.core_mut();
    let slanted = slot_of(core, "slanted");
    let plain = slot_of(core, "plain");
    let slanted_id = core.tree.node(slanted).id;
    let plain_id = core.tree.node(plain).id;
    core.host.a11y = Some(Box::new(StubA11y));
    seed_steady_frame(core);

    let hits = vec![(slanted_id, [0.0, 0.0, 20.0, 20.0]), (plain_id, [30.0, 0.0, 50.0, 20.0])];
    core.hit.hits = hits.clone();
    core.paint.keep.or_insert().hits = hits;
    core.paint.drawn[slanted][0] = 0.0;
    core.paint.keep.or_insert().drawn[slanted][0] = 0.0;

    let (h0, d0, g0) = (core.tree.hit_geom_gen, core.tree.drag_hit_gen, core.paint.drawn_gen());
    assert!(!core.update_hit_geom_gens(true));
    assert_eq!((core.tree.hit_geom_gen, core.tree.drag_hit_gen, core.paint.drawn_gen()), (h0, d0, g0));

    // Unslanted node moving with identical clipped hit rect leaves drag_hit_gen flat.
    core.paint.drawn[plain][0] += 5.0;
    assert!(!core.update_hit_geom_gens(true));
    assert_eq!(core.tree.drag_hit_gen, d0);
    assert_eq!(core.paint.drawn_gen(), g0 + 1);
    core.paint.drawn[plain][0] -= 5.0;

    // Slanted node moving with identical clipped hit rect bumps both hit_geom_gen and drag_hit_gen.
    core.paint.drawn[slanted][0] = 5.0;
    assert!(core.update_hit_geom_gens(true));
    assert_eq!(core.tree.hit_geom_gen, h0 + 1);
    assert_eq!(core.tree.drag_hit_gen, d0 + 1);
    core.paint.drawn[slanted][0] = 0.0;

    // Signed-zero flip on slanted drawn is distinct under bitwise equality.
    core.paint.drawn[slanted][0] = -0.0;
    assert!(core.update_hit_geom_gens(true));
    assert_eq!(core.tree.drag_hit_gen, d0 + 2);
    core.paint.drawn[slanted][0] = 0.0;

    // Uncached hover skips hover scan; drag-hit still lazily reuses bitwise-equal drawn for a11y.
    core.pointer.hover_cache.borrow_mut().basis = None;
    let g_steady = core.paint.drawn_gen();
    let d_steady = core.tree.drag_hit_gen;
    assert!(core.update_hit_geom_gens(true));
    assert_eq!(core.tree.drag_hit_gen, d_steady);
    assert_eq!(core.paint.drawn_gen(), g_steady);
}

#[test]
fn multi_layer_modal_scope_fused_scan_tracks_own_host_nodes_and_roots() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .hover_passes_below()
            .size(240.0, 160.0)
            .child(el().key("modal0").hover_passes_below().size(20.0, 20.0))
            .child(el().key("host0").hover_passes_below().size(20.0, 20.0))
            .child(el().key("own_hit").hover_passes_below().size(20.0, 20.0).on_press(|_: &mut ()| {}))
            .child(el().key("own_plain").hover_passes_below().size(20.0, 20.0))
            .child(el().key("host_child").hover_passes_below().size(20.0, 20.0))
            .child(el().key("modal1").hover_passes_below().size(20.0, 20.0))
            .child(el().key("own_focus").hover_passes_below().size(20.0, 20.0).focusable(true))
            .child(el().key("outside").hover_passes_below().size(20.0, 20.0))
    }

    let mut rt = committed_runtime(view);
    let core = rt.core_mut();
    let n = core.tree.slot_cap();
    let (modal0, host0) = (slot_of(core, "modal0"), slot_of(core, "host0"));
    let (own_hit, own_plain) = (slot_of(core, "own_hit"), slot_of(core, "own_plain"));
    let (host_child, modal1) = (slot_of(core, "host_child"), slot_of(core, "modal1"));
    let (own_focus, outside) = (slot_of(core, "own_focus"), slot_of(core, "outside"));

    core.kbd.set_modal_scope(Some(ModalScope {
        layers: vec![
            ActiveModal {
                index: modal0,
                host: Some(host0),
                own: slot_mask(n, &[own_hit, own_plain]),
                host_nodes: Some(slot_mask(n, &[host_child])),
                surface_nodes: Vec::new(),
                host_surface_nodes: Vec::new(),
                geom_cache: RefCell::new(ModalGeomCache::default()),
            },
            ActiveModal {
                index: modal1,
                host: None,
                own: slot_mask(n, &[own_focus]),
                host_nodes: None,
                surface_nodes: Vec::new(),
                host_surface_nodes: Vec::new(),
                geom_cache: RefCell::new(ModalGeomCache::default()),
            },
        ],
        members: vec![false; n].into_boxed_slice(),
        outer_non_menu_blocked: None,
        outer_wheel_blocked: None,
        has_window_modal: false,
        exempt: None,
        exempt_surface_nodes: Vec::new(),
        nodes_gen: core.tree.nodes_gen(),
    }));
    seed_steady_frame(core);
    assert!(!core.update_hit_geom_gens(true));

    // Non-qualifying own node and outside node do not trigger hit_geom_gen bumps.
    for slot in [own_plain, outside] {
        core.paint.drawn[slot][0] += 3.0;
        assert!(!core.update_hit_geom_gens(true), "slot {slot} should be ignored");
        core.paint.drawn[slot][0] -= 3.0;
    }

    // Every qualifying own member, host_nodes member, modal root, and host root triggers on both
    // stationary-drawn opacity crossing and drawn motion across both layers.
    for (label, slot) in [
        ("own_hit", own_hit),
        ("host_child", host_child),
        ("own_focus", own_focus),
        ("modal0", modal0),
        ("host0", host0),
        ("modal1", modal1),
    ] {
        core.paint.keep.or_insert().inh[slot].opacity = 0.002;
        core.paint.inh_scratch[slot].opacity = 0.0;
        assert!(core.update_hit_geom_gens(true), "{label}: opacity crossing");
        core.paint.keep.or_insert().inh[slot].opacity = 1.0;
        core.paint.inh_scratch[slot].opacity = 1.0;

        core.paint.drawn[slot][0] += 2.0;
        assert!(core.update_hit_geom_gens(true), "{label}: drawn move");
        core.paint.drawn[slot][0] -= 2.0;
    }

    // Out-of-bounds layer index reports changed.
    if let Some(scope) = core.kbd.modal_scope.as_mut() {
        scope.layers[1].index = n;
    }
    assert!(core.update_hit_geom_gens(true));
}

#[test]
fn text_spec_link_and_hover_offset_track_drawn_and_scale_only() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("root")
            .hover_passes_below()
            .size(240.0, 160.0)
            .child(text("open").key("link").hover_passes_below().size(40.0, 20.0).link(Link::new(0..4, "doc")))
            .child(
                text("hover")
                    .key("hover_off")
                    .hover_passes_below()
                    .size(40.0, 20.0)
                    .on_hover_offset(|_: &mut (), _, _| {}),
            )
            .child(text("plain").key("plain_text").hover_passes_below().size(40.0, 20.0))
    }

    let mut rt = committed_runtime(view);
    let core = rt.core_mut();
    let link = slot_of(core, "link");
    let hover_off = slot_of(core, "hover_off");
    let plain_text = slot_of(core, "plain_text");
    let n = core.tree.slot_cap();
    assert!(core.tree.node(link).text_spec().is_some_and(|t| !t.cold.links.is_empty()));
    assert!(core.tree.node(hover_off).text_spec().is_some_and(|t| t.cold.on_hover_offset.is_some()));
    seed_steady_frame(core);
    assert!(!core.update_hit_geom_gens(true));

    // Plain text moving does not bump; link opacity crossing without drawn/scale change does not bump.
    core.paint.drawn[plain_text][0] += 4.0;
    assert!(!core.update_hit_geom_gens(true));
    core.paint.drawn[plain_text][0] -= 4.0;

    core.paint.keep.or_insert().inh[link].opacity = 0.002;
    core.paint.inh_scratch[link].opacity = 0.0;
    assert!(!core.update_hit_geom_gens(true));
    core.paint.keep.or_insert().inh[link].opacity = 1.0;
    core.paint.inh_scratch[link].opacity = 1.0;

    // Link drawn motion, link scale change, and hover_offset drawn motion each bump hit_geom_gen.
    core.paint.drawn[link][0] += 1.0;
    assert!(core.update_hit_geom_gens(true));
    core.paint.drawn[link][0] -= 1.0;

    core.paint.drawn_scale = vec![1.0; n];
    core.paint.drawn_scale[link] = 1.5;
    assert!(core.update_hit_geom_gens(true));
    core.paint.drawn_scale.clear();

    core.paint.drawn[hover_off][1] = -0.0;
    assert!(core.update_hit_geom_gens(true));
}
