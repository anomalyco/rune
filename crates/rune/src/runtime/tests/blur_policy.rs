//! Unit tests for renderer-aware blur gating (`BlurPolicy`, `App::blur_policy`,
//! `WindowOptions::blur_policy`, `Cx::blur_allowed`, lazy memo/region invalidation, and
//! blur-pass suppression across `El::blur`, `El::backdrop_blur`, `El::live_blur`,
//! `Transition::blur_replace`, and `ScrollFade::blur`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_core::{AdapterInfo, Backend, DeviceType};

use crate::app::shared_runtime::SharedWindowDefaults;
use crate::app::shared_runtime::window_parts::shared_window_parts;
use crate::{
    App, AppSpec, BackdropBlurBatching, BlurPolicy, Color, Cx, El, ElementInfo, Env, Live, RenderTier, RendererKind,
    RetainedRegion, Runtime, ScrollFade, ScrollSpec, SharedWindowSpec, Transition, WindowOptions,
    col, el, memo, region, text,
};

fn adapter(device_type: DeviceType, backend: Backend) -> Arc<AdapterInfo> {
    Arc::new(AdapterInfo::new(device_type, backend))
}

fn has_backdrop_blur<S>(rt: &Runtime<S>) -> bool {
    rt.instances
        .iter()
        .any(|q| q.kind() == Some(crate::render::Kind::BackdropBlur))
}

fn max_layer_blur<S>(rt: &Runtime<S>) -> f32 {
    rt.instances
        .iter()
        .filter(|q| q.kind() == Some(crate::render::Kind::Layer))
        .map(|q| q.params[2])
        .fold(0.0_f32, f32::max)
}

fn info<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn unit_view(_: &(), _: &mut Cx<()>) -> El {
    el().size(40.0, 20.0)
}

#[test]
fn blur_policy_matrix_covers_always_auto_disabled_and_backends() {
    assert_eq!(BlurPolicy::default(), BlurPolicy::Always);

    let cases = [
        (RendererKind::Gpu, None, None, false, true),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Dx12),
            false,
            true,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Metal),
            false,
            true,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Vulkan),
            false,
            true,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::BrowserWebGpu),
            false,
            true,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Noop),
            false,
            true,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Gl),
            false,
            false,
        ),
        (RendererKind::Gpu, None, Some(Backend::Gl), false, false),
        (
            RendererKind::Gpu,
            Some(RenderTier::SoftwareGpu),
            Some(Backend::Vulkan),
            false,
            false,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::SoftwareGpu),
            Some(Backend::Dx12),
            false,
            false,
        ),
        (RendererKind::Cpu, None, None, false, false),
        (
            RendererKind::Cpu,
            Some(RenderTier::SoftwareCpu),
            None,
            false,
            false,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::SoftwareCpu),
            None,
            false,
            false,
        ),
        (
            RendererKind::Gpu,
            Some(RenderTier::HardwareGpu),
            Some(Backend::Metal),
            true,
            false,
        ),
    ];

    for (kind, tier, backend, reduced, expected_auto) in cases {
        assert!(
            BlurPolicy::Always.allows(kind, tier, backend, reduced),
            "Always must allow ({kind:?}, {tier:?}, {backend:?}, {reduced})",
        );
        assert!(
            !BlurPolicy::Disabled.allows(kind, tier, backend, reduced),
            "Disabled must block ({kind:?}, {tier:?}, {backend:?}, {reduced})",
        );
        assert_eq!(
            BlurPolicy::Auto.allows(kind, tier, backend, reduced),
            expected_auto,
            "Auto mismatch for ({kind:?}, {tier:?}, {backend:?}, {reduced})",
        );
    }
}

#[test]
fn app_and_window_options_blur_policy_override_and_preserve_size_invariants() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160);
        assert!(std::mem::size_of::<WindowOptions>() <= 64);
    }

    let default_opts = WindowOptions::default();
    assert!(default_opts.extra.is_none());
    assert_eq!(default_opts.blur_policy_override(), None);

    let mut opts = WindowOptions::default().blur_policy(BlurPolicy::Disabled);
    assert_eq!(opts.blur_policy_override(), Some(BlurPolicy::Disabled));
    let (mut mac, mut win, mut linux, mut edges, mut tr) = Default::default();
    opts.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert_eq!(
        opts.blur_policy_override(),
        Some(BlurPolicy::Disabled),
        "blur_policy must survive apply_pending_extra",
    );

    let make_spec = || AppSpec::new("Blur", (120.0, 80.0), || (), unit_view);
    let (_, _, _, default_cfg) = App::new(make_spec()).into_parts(None);
    assert_eq!(default_cfg.blur_policy, BlurPolicy::Always);

    let app_auto = App::new(make_spec()).blur_policy(BlurPolicy::Auto);
    let defaults_auto = SharedWindowDefaults::from_app(&app_auto);
    assert_eq!(defaults_auto.blur_policy, BlurPolicy::Auto);
    let (_, _, _, auto_cfg) = app_auto.into_parts(None);
    assert_eq!(auto_cfg.blur_policy, BlurPolicy::Auto);

    // WindowOptions overrides App regardless of builder order, without changing shared defaults.
    let overridden = App::new(make_spec())
        .blur_policy(BlurPolicy::Auto)
        .window_options(WindowOptions::default().blur_policy(BlurPolicy::Disabled));
    let shared_defaults = SharedWindowDefaults::from_app(&overridden);
    assert_eq!(shared_defaults.blur_policy, BlurPolicy::Auto);
    let (_, _, _, overridden_cfg) = overridden.into_parts(None);
    assert_eq!(overridden_cfg.blur_policy, BlurPolicy::Disabled);

    let window_first = App::new(make_spec())
        .window_options(WindowOptions::default().blur_policy(BlurPolicy::Disabled))
        .blur_policy(BlurPolicy::Always);
    let (_, _, _, window_first_cfg) = window_first.into_parts(None);
    assert_eq!(window_first_cfg.blur_policy, BlurPolicy::Disabled);

    // Shared secondary windows inherit App::blur_policy unless their WindowOptions overrides it.
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let inherited_spec = SharedWindowSpec::new("s1", "S1", (100.0, 80.0), unit_view);
    let (inherited_core, _) = shared_window_parts(
        &inherited_spec,
        &shared_defaults,
        None,
        (100.0, 80.0),
        Env::default(),
        Arc::clone(&wake),
        None,
        false,
    );
    assert_eq!(inherited_core.blur_policy(), BlurPolicy::Auto);

    let override_spec = SharedWindowSpec::new("s2", "S2", (100.0, 80.0), unit_view)
        .options(WindowOptions::default().blur_policy(BlurPolicy::Always));
    let (override_core, _) = shared_window_parts(
        &override_spec,
        &shared_defaults,
        None,
        (100.0, 80.0),
        Env::default(),
        wake,
        None,
        false,
    );
    assert_eq!(override_core.blur_policy(), BlurPolicy::Always);
}

#[test]
fn cx_blur_allowed_tracks_only_reading_views_memos_and_regions() {
    fn count_real(counter: &Cell<u32>) {
        if !crate::memo::is_verifying() {
            counter.set(counter.get() + 1);
        }
    }

    // 1. A view that never reads cx.blur_allowed() does not rebuild when policy changes,
    //    but flipping blur_allowed still marks stale, requests a redraw wake, and repaints.
    struct Unread {
        views: Cell<u32>,
    }
    let mut unread = Runtime::new(
        Unread {
            views: Cell::new(0),
        },
        |s: &Unread, _| {
            s.views.set(s.views.get() + 1);
            el().size(60.0, 40.0).fill(Color::WHITE).backdrop_blur(8.0)
        },
        (120.0, 80.0),
        Env::default(),
    );
    unread.frame(0.0);
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    unread.set_live_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));
    assert_eq!(unread.state.views.get(), 1);
    assert!(has_backdrop_blur(&unread));
    assert!(!unread.stale());
    assert!(!unread.set_blur_policy(BlurPolicy::Always));
    assert!(!unread.stale());
    assert_eq!(wakes.load(Ordering::Relaxed), 0);
    assert!(unread.set_blur_policy(BlurPolicy::Disabled));
    assert!(!unread.needs_commit());
    assert!(unread.stale(), "unread policy flip must mark runtime stale for redraw");
    assert!(unread.live_pending(), "unread policy flip must latch a live wake");
    assert_eq!(wakes.load(Ordering::Relaxed), 1, "unread policy flip must request redraw");
    unread.frame(1.0 / 60.0);
    assert!(!unread.stale(), "stale must clear after repaint");
    assert_eq!(unread.state.views.get(), 1, "unread view must not rebuild");
    assert!(
        !has_backdrop_blur(&unread),
        "paint pass must still drop backdrop_blur"
    );

    // 2. Reading views, memos, and regions rebuild only when resolved blur_allowed flips.
    struct Tracked {
        memo_builds: Rc<Cell<u32>>,
        static_builds: Rc<Cell<u32>>,
        region_builds: Rc<Cell<u32>>,
    }
    let memo_builds = Rc::new(Cell::new(0));
    let static_builds = Rc::new(Cell::new(0));
    let region_builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        Tracked {
            memo_builds: Rc::clone(&memo_builds),
            static_builds: Rc::clone(&static_builds),
            region_builds: Rc::clone(&region_builds),
        },
        |s: &Tracked, cx: &mut Cx<Tracked>| {
            let mb = Rc::clone(&s.memo_builds);
            let sb = Rc::clone(&s.static_builds);
            let rb = Rc::clone(&s.region_builds);
            let m_blur = memo("bp-memo", 0u32, || {
                count_real(&mb);
                text(if cx.blur_allowed() { "on" } else { "off" })
            });
            let m_static = memo("bp-static", 0u32, || {
                count_real(&sb);
                text("static")
            });
            let r_blur = region("bp-region", || {
                count_real(&rb);
                let key = if cx.blur_allowed() { "r-on" } else { "r-off" };
                col().child(el().key(key).size(20.0, 20.0))
            });
            col()
                .size(200.0, 100.0)
                .child(m_blur)
                .child(m_static)
                .child(r_blur)
        },
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(
        (memo_builds.get(), static_builds.get(), region_builds.get()),
        (1, 1, 1)
    );
    assert!(rt.find("r-on").is_some());

    // Switching Always -> Auto on default Gpu/None keeps blur_allowed == true: no rebuild or redraw.
    assert!(rt.set_blur_policy(BlurPolicy::Auto));
    assert!(rt.blur_allowed());
    assert!(!rt.needs_commit());
    assert!(!rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (memo_builds.get(), static_builds.get(), region_builds.get()),
        (1, 1, 1)
    );

    // Switching Auto -> Disabled flips blur_allowed to false: reading memo/region rebuild, static stays cached.
    assert!(rt.set_blur_policy(BlurPolicy::Disabled));
    assert!(!rt.blur_allowed());
    assert!(rt.needs_commit());
    rt.frame(1.0 / 60.0);
    assert_eq!(
        (memo_builds.get(), static_builds.get(), region_builds.get()),
        (2, 1, 2)
    );
    assert!(rt.find("r-off").is_some());

    // Back to Auto (true), then backend transitions flip blur_allowed cleanly without polling.
    assert!(rt.set_blur_policy(BlurPolicy::Auto));
    rt.frame(1.0 / 60.0);
    assert!(rt.blur_allowed());
    assert!(rt.find("r-on").is_some());

    rt.set_renderer_kind(RendererKind::Cpu);
    assert!(!rt.blur_allowed());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r-off").is_some());

    rt.set_renderer_kind(RendererKind::Gpu);
    rt.set_render_tier(Some(RenderTier::HardwareGpu));
    rt.core_mut()
        .set_gpu_adapter_info(Some(adapter(DeviceType::IntegratedGpu, Backend::Gl)));
    assert!(!rt.blur_allowed(), "WebGL2/GL must disable blur under Auto");
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r-off").is_some());

    rt.core_mut()
        .set_gpu_adapter_info(Some(adapter(DeviceType::DiscreteGpu, Backend::Metal)));
    assert!(
        rt.blur_allowed(),
        "native Metal hardware GPU must allow blur under Auto"
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r-on").is_some());

    rt.set_render_tier(Some(RenderTier::SoftwareGpu));
    assert!(
        !rt.blur_allowed(),
        "SoftwareGpu must disable blur under Auto"
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r-off").is_some());

    rt.set_render_tier(Some(RenderTier::HardwareGpu));
    assert!(rt.blur_allowed());
    rt.set_system_reduced_transparency(true);
    assert!(
        !rt.blur_allowed(),
        "reduced transparency must disable blur under Auto"
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.find("r-off").is_some());
}

#[test]
fn disabled_blur_policy_skips_blur_passes_and_preserves_fill_border_and_opacity() {
    struct State {
        live_blur: Live<f32>,
        show_badge: bool,
    }
    const FILL: Color = Color {
        r: 0.2,
        g: 0.4,
        b: 0.8,
        a: 0.9,
    };
    const BORDER: Color = Color {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let mut rt = Runtime::new(
        State {
            live_blur: Live::new(5.0),
            show_badge: false,
        },
        |s: &State, _| {
            let list = col()
                .key("list")
                .size(160.0, 100.0)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(24.0).blur(6.0))
                .children((0..12).map(|i| el().key(format!("r-{i}")).w_full().h(30.0).fill(FILL)));
            let mut root = col()
                .size(200.0, 260.0)
                .child(
                    el().key("glass")
                        .size(80.0, 40.0)
                        .fill(FILL)
                        .border(2.0, BORDER)
                        .opacity(0.7)
                        .backdrop_blur(10.0)
                        .blur(6.0)
                        .child(el().size(10.0, 10.0).fill(Color::WHITE)),
                )
                .child(
                    el().key("live")
                        .size(40.0, 40.0)
                        .fill(FILL)
                        .live_blur(&s.live_blur),
                )
                .child(
                    col().key("clipped")
                        .size(40.0, 20.0)
                        .clip_rounded(6.0)
                        .blur(6.0)
                        .fill(FILL)
                        .child(el().key("overflow").size(80.0, 40.0).fill(Color::WHITE)),
                )
                .child(list);
            if s.show_badge {
                root = root.child(
                    el().key("badge")
                        .size(40.0, 20.0)
                        .fill(FILL)
                        .transition(Transition::blur_replace()),
                );
            }
            root
        },
        (200.0, 260.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.show_badge = true;
        tx.scroll_to_instant("list", 0.0, 60.0);
    });
    rt.frame(1.0 / 60.0);

    assert!(has_backdrop_blur(&rt), "default Always emits backdrop_blur");
    assert!(max_layer_blur(&rt) > 0.0, "default Always emits layer blur");
    assert!(
        !rt.core().layer_scroll_fade_blurs().is_empty(),
        "default Always emits scroll_fade blur",
    );
    let els_on = rt.elements();
    let glass_on = info(&els_on, "glass");
    assert!(glass_on.backdrop_blur > 0.0);
    assert!(glass_on.blur > 0.0);
    assert!(info(&els_on, "clipped").clips);
    assert!(info(&els_on, "list").clips);

    // Disabled strips every blur pass while keeping fills, border, opacity, and elements intact.
    rt.set_blur_policy(BlurPolicy::Disabled);
    rt.frame(1.0 / 60.0);
    assert!(!has_backdrop_blur(&rt), "Disabled skips backdrop_blur");
    assert_eq!(max_layer_blur(&rt), 0.0, "Disabled clears layer blur sigma");
    assert!(
        rt.core().layer_scroll_fade_blurs().is_empty(),
        "Disabled skips scroll_fade blur",
    );
    assert!(
        rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Rect)),
        "solid/bordered rects remain painted when blur is disabled",
    );
    assert!(
        rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Layer)
            && (q.fill[3] - 0.7).abs() < 1e-4
            && q.params[2] == 0.0),
        "opacity layer remains intact with blur cleared to 0",
    );
    let els_off = rt.elements();
    let glass_off = info(&els_off, "glass");
    assert_eq!(glass_off.backdrop_blur, 0.0);
    assert_eq!(glass_off.blur, 0.0);
    assert!((glass_off.opacity - 0.7).abs() < 1e-4, "opacity preserved");
    assert_eq!(glass_off.border_color, Some(BORDER), "border preserved");
    assert_eq!(glass_off.fill, FILL, "fill preserved");
    assert_eq!(info(&els_off, "live").blur, 0.0);
    assert!(info(&els_off, "clipped").clips, "rounded clip preserved");
    assert_eq!(info(&els_off, "clipped").blur, 0.0);
    assert_eq!(
        info(&els_off, "overflow").visible,
        info(&els_on, "overflow").visible,
        "clipped child visible rect preserved",
    );
    assert!(
        info(&els_off, "overflow").visible[2] <= 40.0 + 1e-3,
        "overflow stays clipped to parent width",
    );
    assert!(info(&els_off, "list").clips, "scroll clip preserved");
    assert_eq!(
        info(&els_off, "list").visible,
        info(&els_on, "list").visible,
        "scroll viewport visible rect preserved",
    );

    // Blur transitions complete exit and re-entry cleanly under Disabled with zero blur.
    rt.update(|s, tx| {
        s.show_badge = false;
        tx.animated();
    });
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        assert_eq!(max_layer_blur(&rt), 0.0);
    }
    assert!(
        rt.elements().iter().all(|e| e.key.as_deref() != Some("badge")),
        "exiting blur_replace badge must complete and unmount under Disabled",
    );
    rt.update(|s, tx| {
        s.show_badge = true;
        tx.animated();
    });
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        assert_eq!(max_layer_blur(&rt), 0.0);
    }
    let els_entered = rt.elements();
    let badge_entered = info(&els_entered, "badge");
    assert!(!badge_entered.exiting);
    assert!(
        (badge_entered.opacity - 1.0).abs() < 1e-3,
        "entering blur_replace badge must finish fading in",
    );
    assert_eq!(badge_entered.blur, 0.0);

    // Re-enabling Always restores blur passes.
    rt.set_blur_policy(BlurPolicy::Always);
    rt.frame(1.0 / 60.0);
    assert!(has_backdrop_blur(&rt), "Always restores backdrop_blur");
    assert!(max_layer_blur(&rt) > 0.0, "Always restores layer blur");
}

#[test]
fn blur_allowed_read_tracks_retained_regions_across_splices_and_unmount() {
    struct S {
        region_a: RetainedRegion,
        region_b: RetainedRegion,
        mount_a: bool,
        a_read: bool,
        phase: u32,
        views: Cell<u32>,
    }

    let mut rt = Runtime::new(
        S {
            region_a: RetainedRegion::new(),
            region_b: RetainedRegion::new(),
            mount_a: true,
            a_read: false,
            phase: 0,
            views: Cell::new(0),
        },
        |s: &S, _cx: &mut Cx<S>| {
            s.views.set(s.views.get() + 1);
            let mut root = col().key("root").w_full().h_full();
            if s.mount_a {
                let panel_a = s
                    .region_a
                    .view("panel-a", |s: &S, cx: &mut Cx<S>| {
                        let body = if s.a_read {
                            memo("ret-a-bp", 0u8, || {
                                el().child(text(if cx.blur_allowed() { "a-on" } else { "a-off" }).key("a-lbl"))
                            })
                        } else {
                            text(format!("a-p{}", s.phase)).key("a-lbl")
                        };
                        el().key("panel-a-body").w_full().h_full().child(body)
                    })
                    .size(160.0, 40.0);
                root = root.child(panel_a);
            }
            let panel_b = s
                .region_b
                .view("panel-b", |s: &S, _cx: &mut Cx<S>| {
                    el().key("panel-b-body")
                        .w_full()
                        .h_full()
                        .child(text(format!("b-p{}", s.phase)).key("b-lbl"))
                })
                .size(160.0, 40.0);
            root.child(panel_b)
        },
        (200.0, 120.0),
        Env::default(),
    );

    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(!rt.core().blur_allowed_read());

    // Retained splice in region_a reading cx.blur_allowed() inside a memo latches.
    rt.update_retained(|s, tx| {
        s.a_read = true;
        s.phase = 1;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1, "must take CommitKind::Retained");
    assert_eq!(rt.retained_stats().splices, 1);
    assert!(rt.core().blur_allowed_read());

    // Unrelated splice in region_b keeps region_a's subscription.
    rt.update_retained(|s, tx| {
        s.phase = 2;
        tx.instant();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 2);
    assert!(rt.core().blur_allowed_read(), "unrelated retained splice must keep latch");

    // Re-splicing region_a while its memo is reused preserves the subscription.
    rt.update_retained(|s, tx| {
        s.phase = 3;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 3);
    assert!(rt.core().blur_allowed_read());

    // Removing the last reader in region_a clears the subscription cleanly on CommitKind::Retained.
    rt.update_retained(|s, tx| {
        s.a_read = false;
        s.phase = 4;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.retained_stats().splices, 4);
    assert!(!rt.core().blur_allowed_read());

    // Policy flip after removing the last reader requests repaint without rebuilding the view.
    assert!(rt.set_blur_policy(BlurPolicy::Disabled));
    assert!(!rt.needs_commit());
    assert!(rt.stale());
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.set_blur_policy(BlurPolicy::Always));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);

    // Simultaneous splice of region_a (reading) and region_b (not reading) must not leak into region_b.
    rt.update_retained(|s, tx| {
        s.a_read = true;
        s.phase = 5;
        tx.instant();
        s.region_a.invalidate();
        s.region_b.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(rt.core().blur_allowed_read());

    rt.update_retained(|s, tx| {
        s.a_read = false;
        s.phase = 6;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!(
        !rt.core().blur_allowed_read(),
        "sibling retained region must not inherit blur_allowed_read during multi-region splice",
    );

    // While region_a reads, a policy flip marks needs_commit and updates the memoized region.
    rt.update_retained(|s, tx| {
        s.a_read = true;
        s.phase = 7;
        tx.instant();
        s.region_a.invalidate();
    });
    rt.frame(0.0);
    assert!(rt.core().blur_allowed_read());
    assert!(rt.set_blur_policy(BlurPolicy::Disabled));
    assert!(rt.needs_commit());
    assert!(rt.stale());
    rt.frame(1.0 / 60.0);
    assert!(rt.core().blur_allowed_read());
    let els_after = rt.elements();
    assert_eq!(info(&els_after, "a-lbl").text.as_deref(), Some("a-off"));

    // Unmounting region_a while it reads releases on the outer rebuild.
    rt.update(|s, _| s.mount_a = false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.core().blur_allowed_read());
}

#[test]
fn app_and_window_options_backdrop_blur_batching_defaults_and_overrides() {
    assert_eq!(BackdropBlurBatching::default(), BackdropBlurBatching::Exact);
    assert!(!BackdropBlurBatching::Exact.uses_element_bounds(true));
    assert!(!BackdropBlurBatching::Auto.uses_element_bounds(false));
    assert!(BackdropBlurBatching::Auto.uses_element_bounds(true));
    assert!(BackdropBlurBatching::ElementBounds.uses_element_bounds(false));

    let default_opts = WindowOptions::default();
    assert!(default_opts.extra.is_none());
    assert_eq!(default_opts.backdrop_blur_batching_override(), None);

    let mut opts = WindowOptions::default().backdrop_blur_batching(BackdropBlurBatching::Auto);
    assert_eq!(opts.backdrop_blur_batching_override(), Some(BackdropBlurBatching::Auto));
    let (mut mac, mut win, mut linux, mut edges, mut tr) = Default::default();
    opts.apply_pending_extra(&mut mac, &mut win, &mut linux, &mut edges, &mut tr);
    assert_eq!(
        opts.backdrop_blur_batching_override(),
        Some(BackdropBlurBatching::Auto),
        "backdrop_blur_batching must survive apply_pending_extra",
    );

    let make_spec = || AppSpec::new("BlurBatch", (120.0, 80.0), || (), unit_view);
    let (_, _, _, default_cfg) = App::new(make_spec()).into_parts(None);
    assert_eq!(default_cfg.backdrop_blur_batching, BackdropBlurBatching::Exact);

    let overridden = App::new(make_spec())
        .backdrop_blur_batching(BackdropBlurBatching::Auto)
        .window_options(WindowOptions::default().backdrop_blur_batching(BackdropBlurBatching::ElementBounds));
    let shared_defaults = SharedWindowDefaults::from_app(&overridden);
    assert_eq!(shared_defaults.backdrop_blur_batching, BackdropBlurBatching::Auto);
    let (_, _, _, overridden_cfg) = overridden.into_parts(None);
    assert_eq!(overridden_cfg.backdrop_blur_batching, BackdropBlurBatching::ElementBounds);

    let window_first = App::new(make_spec())
        .window_options(WindowOptions::default().backdrop_blur_batching(BackdropBlurBatching::Exact))
        .backdrop_blur_batching(BackdropBlurBatching::ElementBounds);
    let (_, _, _, window_first_cfg) = window_first.into_parts(None);
    assert_eq!(window_first_cfg.backdrop_blur_batching, BackdropBlurBatching::Exact);

    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let inherited_spec = SharedWindowSpec::new("b1", "B1", (100.0, 80.0), unit_view);
    let (inherited_core, _) = shared_window_parts(
        &inherited_spec,
        &shared_defaults,
        None,
        (100.0, 80.0),
        Env::default(),
        Arc::clone(&wake),
        None,
        false,
    );
    assert_eq!(inherited_core.backdrop_blur_batching(), BackdropBlurBatching::Auto);

    let override_spec = SharedWindowSpec::new("b2", "B2", (100.0, 80.0), unit_view)
        .options(WindowOptions::default().backdrop_blur_batching(BackdropBlurBatching::Exact));
    let (override_core, _) = shared_window_parts(
        &override_spec,
        &shared_defaults,
        None,
        (100.0, 80.0),
        Env::default(),
        wake,
        None,
        false,
    );
    assert_eq!(override_core.backdrop_blur_batching(), BackdropBlurBatching::Exact);

    let mut rt = Runtime::new((), unit_view, (100.0, 80.0), Env::default());
    assert_eq!(rt.backdrop_blur_batching(), BackdropBlurBatching::Exact);
    assert!(!rt.set_backdrop_blur_batching(BackdropBlurBatching::Exact));
    assert!(rt.set_backdrop_blur_batching(BackdropBlurBatching::Auto));
    assert_eq!(rt.backdrop_blur_batching(), BackdropBlurBatching::Auto);
}
