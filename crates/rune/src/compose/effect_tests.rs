use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::*;
use crate::{Color, Cx, El, Env, Runtime, col, el};

const GLOW_MARK: u32 = 42;
const SPARKLE_MARK: u32 = 99;

fn apply_glow_effect(node: El) -> El {
    node.effect(GLOW_MARK)
        .effect_bleed(12.0)
        .effect_backdrop(true)
        .effect_data([1.0, 2.0, 3.0, 4.0])
        .effect_fallback(Color::WHITE)
}

#[test]
fn el_fx_dyn_matches_direct_effect_slot_configuration() {
    fn direct_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 120.0).child(
            el().key("card")
                .size(100.0, 40.0)
                .effect(GLOW_MARK)
                .effect_bleed(12.0)
                .effect_backdrop(true)
                .effect_data([1.0, 2.0, 3.0, 4.0])
                .effect_fallback(Color::WHITE),
        )
    }

    fn dyn_view(_: &(), _: &mut Cx<()>) -> El {
        let fx_fn: fn(El) -> El = apply_glow_effect;
        col()
            .size(200.0, 120.0)
            .child(el().key("card").size(100.0, 40.0).fx_dyn(fx_fn))
    }

    let mut rt_direct = Runtime::new((), direct_view, (200.0, 120.0), Env::new(true, 1.0));
    let mut rt_dyn = Runtime::new((), dyn_view, (200.0, 120.0), Env::new(true, 1.0));

    rt_direct.frame(0.0);
    rt_dyn.frame(0.0);

    let direct_slot = rt_direct.effect_slot(GLOW_MARK).expect("direct slot");
    let dyn_slot = rt_dyn.effect_slot(GLOW_MARK).expect("fx_dyn slot");
    assert_eq!(dyn_slot.mark, direct_slot.mark);
    assert_eq!(dyn_slot.rect, direct_slot.rect);
    assert_eq!(dyn_slot.data, direct_slot.data);
    assert_eq!(dyn_slot.scale, direct_slot.scale);
    assert_eq!(dyn_slot.data, [1.0, 2.0, 3.0, 4.0]);
}

struct CountingPainter {
    features: rune_gpu::Features,
    animating: bool,
    released: Arc<AtomicBool>,
}

impl EffectPainter for CountingPainter {
    fn features(&self) -> rune_gpu::Features {
        self.features
    }

    fn draw(&mut self, _pass: &mut rune_gpu::RenderPass<'_>, _site: &EffectSite<'_>) {}

    fn release_gpu(&mut self) {
        self.released.store(true, Ordering::SeqCst);
    }

    fn animating(&self) -> bool {
        self.animating
    }
}

fn install_sample_chunk(registry: &mut EffectRegistry) {
    registry.register_fn(SPARKLE_MARK, |_pass, _site| {});
}

#[test]
fn effect_registry_non_generic_installer_and_stateless_adapter_work_across_state_types() {
    struct StateA;
    struct StateB;

    let mut registry = EffectRegistry::new();
    assert!(registry.is_empty());
    assert!(!registry.draws_own());
    assert!(!registry.animating());

    let installer: fn(&mut EffectRegistry) = install_sample_chunk;
    registry.install(installer);
    assert_eq!(registry.len(), 1);
    assert!(registry.contains(SPARKLE_MARK));
    assert!(registry.draws_own());

    let released = Arc::new(AtomicBool::new(false));
    registry.register(
        GLOW_MARK,
        CountingPainter {
            features: rune_gpu::Features::TIMESTAMP_QUERY,
            animating: true,
            released: Arc::clone(&released),
        },
    );
    assert_eq!(registry.len(), 2);
    assert!(registry.features().contains(rune_gpu::Features::TIMESTAMP_QUERY));
    assert!(registry.animating());

    let boxed: Box<dyn EffectCompositor> = Box::new(registry);
    let mut comp_a: StatelessCompositor = StatelessCompositor::new(boxed);
    fn assert_compositor<S: 'static, C: Compositor<S>>() {}
    assert_compositor::<StateA, StatelessCompositor>();
    assert_compositor::<StateB, StatelessCompositor>();

    assert!(<StatelessCompositor as Compositor<StateA>>::animating(&comp_a));
    assert!(<StatelessCompositor as Compositor<StateA>>::draws_own(&comp_a));
    <StatelessCompositor as Compositor<StateA>>::release_gpu(&mut comp_a);
    assert!(released.load(Ordering::SeqCst));

    let mut reg2 = EffectRegistry::new();
    reg2.install(installer);
    assert!(reg2.unregister(SPARKLE_MARK));
    assert!(!reg2.unregister(SPARKLE_MARK));
    assert!(reg2.is_empty());
    assert!(!reg2.draws_own());
}

#[test]
fn effect_registry_and_stateless_adapter_forward_trim_caches_without_short_circuiting() {
    use std::sync::Mutex;

    struct TrimPainter {
        tag: u8,
        dropped: bool,
        log: Arc<Mutex<Vec<(u8, CacheTrim)>>>,
    }
    impl EffectPainter for TrimPainter {
        fn draw(&mut self, _: &mut rune_gpu::RenderPass<'_>, _: &EffectSite<'_>) {}
        fn trim_caches(&mut self, trim: CacheTrim) -> bool {
            self.log.lock().unwrap().push((self.tag, trim));
            self.dropped
        }
    }

    let log = Arc::new(Mutex::new(Vec::new()));
    let mut registry = EffectRegistry::new();
    registry.register_fn(1, |_, _| {});
    assert!(!registry.trim_caches(CacheTrim::Active));

    registry.register(
        GLOW_MARK,
        TrimPainter {
            tag: 1,
            dropped: true,
            log: Arc::clone(&log),
        },
    );
    registry.register(
        SPARKLE_MARK,
        TrimPainter {
            tag: 2,
            dropped: false,
            log: Arc::clone(&log),
        },
    );

    let boxed: Box<dyn EffectCompositor> = Box::new(registry);
    let mut comp: StatelessCompositor = StatelessCompositor::new(boxed);
    let trim = CacheTrim::MemoryWarning { all: true };
    assert!(<StatelessCompositor as Compositor<()>>::trim_caches(
        &mut comp, trim
    ));

    let mut recorded = log.lock().unwrap().clone();
    recorded.sort_by_key(|(tag, _)| *tag);
    assert_eq!(recorded, vec![(1, trim), (2, trim)]);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn stateless_compositor_and_effect_registry_render_headless_parity() {
    use std::sync::atomic::AtomicUsize;

    use crate::render::Gpu;
    use crate::tooling::{AppSpec, Args};
    use crate::App;

    if !Gpu::test_adapter_available() {
        return;
    }
    let _turn = crate::tooling::headless_run::test_turn();

    struct ProbeState;

    let prepared = Arc::new(AtomicUsize::new(0));
    let drawn = Arc::new(AtomicUsize::new(0));
    let p_count = Arc::clone(&prepared);
    let d_count = Arc::clone(&drawn);

    struct ProbePainter {
        prepared: Arc<AtomicUsize>,
        drawn: Arc<AtomicUsize>,
    }

    impl EffectPainter for ProbePainter {
        fn prepare(&mut self, f: &mut PaintFrame<'_>) {
            assert!(f.effect_slot(GLOW_MARK).is_some());
            self.prepared.fetch_add(1, Ordering::SeqCst);
        }

        fn draw(&mut self, _pass: &mut rune_gpu::RenderPass<'_>, site: &EffectSite<'_>) {
            assert_eq!(site.mark, GLOW_MARK);
            assert_eq!(site.data, [1.0, 2.0, 3.0, 4.0]);
            self.drawn.fetch_add(1, Ordering::SeqCst);
        }
    }

    let mut registry = EffectRegistry::new();
    registry.register(GLOW_MARK, ProbePainter { prepared: p_count, drawn: d_count });

    let app = App::new(AppSpec::new(
        "stateless-effect-probe",
        (64.0, 48.0),
        || ProbeState,
        |_: &ProbeState, _: &mut Cx<ProbeState>| {
            col()
                .size(64.0, 48.0)
                .child(el().size(32.0, 24.0).fx_dyn(apply_glow_effect))
        },
    ))
    .effect_compositor(Box::new(registry) as Box<dyn EffectCompositor>);

    let args = Args { scale: Some(1.0), ..Default::default() };
    crate::tooling::try_headless(app, args)
        .map_err(|e| e.message().to_owned())
        .expect("headless effect_compositor run");

    assert!(prepared.load(Ordering::SeqCst) >= 1, "painter prepare ran");
    assert!(drawn.load(Ordering::SeqCst) >= 1, "painter draw ran for matching effect slot");
}