use super::*;
use crate::RendererKind;
use crate::pixels::{Backing, Pixels};

struct State {
    first: Pixels,
    second: Pixels,
    show_second: bool,
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut root = col().size(64.0, 64.0).child(el().key("first").size(16.0, 16.0).pixels(&s.first));
    if s.show_second {
        root = root.child(el().key("second").size(16.0, 16.0).pixels(&s.second));
    }
    root
}

fn solid(rgba: [u8; 4]) -> Pixels {
    let px = Pixels::new();
    px.set(16, 16, rgba.repeat(16 * 16));
    px
}

/// The pixel at the top-left of each drawn image's atlas slot, read from the atlas's own CPU copy
/// of its page (what the CPU painter reads), in paint order.
fn cpu_pixels<S>(rt: &Runtime<S>) -> Vec<[u8; 4]> {
    rt.instances
        .iter()
        .filter(|q| q.params[1] == KIND_IMAGE)
        .map(|q| {
            let page = &rt.images.pages[q.params[0] as usize];
            let at = ((q.uv[1] as u32 * page.width + q.uv[0] as u32) * 4) as usize;
            page.data().get(at..at + 4).map_or([0; 4], |p| p.try_into().unwrap())
        })
        .collect()
}

#[test]
fn renderer_kind_sets_the_image_atlas_backing_so_cpu_frames_keep_their_pixels() {
    let (red, green) = ([220, 40, 30, 255], [30, 210, 60, 255]);
    let state = State { first: solid(red), second: solid(green), show_second: false };
    let mut rt = Runtime::new(state, view, (64.0, 64.0), Env::new(true, 1.0));

    // A GPU window: the atlas keeps no CPU copy of its pages.
    rt.set_renderer_kind(RendererKind::Gpu);
    assert_eq!(rt.images.backing(), Backing::Gpu);
    rt.frame(0.0);
    assert_eq!(rt.images.cpu_bytes(), 0, "a GPU-backed atlas places its images without CPU page copies");

    // Back on the CPU (a failed hand-over, a window reopened CPU-first): the images it already
    // placed get their pixels again, and the CPU painter doesn't draw them blank.
    rt.set_renderer_kind(RendererKind::Cpu);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    rt.frame(0.0);
    assert_eq!(cpu_pixels(&rt), vec![red]);

    // An image decoded and placed while on the CPU keeps its pixels too.
    rt.update(|s, _| s.show_second = true);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    assert_eq!(cpu_pixels(&rt), vec![red, green]);

    // Asking for the CPU again changes nothing.
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    assert_eq!(rt.images.backing(), Backing::Cpu);
    assert_eq!(cpu_pixels(&rt), vec![red, green]);

    // To the GPU again: the CPU copies go.
    rt.set_renderer_kind(RendererKind::Gpu);
    assert_eq!(rt.images.backing(), Backing::Gpu);
    assert_eq!(rt.images.cpu_bytes(), 0);
}

#[test]
fn render_tier_defaults_pending_and_transitions_fire_exactly_one_memo_invalidation() {
    use std::cell::Cell;
    use crate::color::Color;
    use crate::memo::memo;
    use crate::RenderTier;

    struct TierState {
        seen_tier: Cell<Option<RenderTier>>,
        seen_kind: Cell<RendererKind>,
        cleared_tier: Cell<Option<RenderTier>>,
        cleared_kind: Cell<RendererKind>,
        view_runs: Cell<u32>,
        memo_runs: Cell<u32>,
    }

    fn tier_view(s: &TierState, cx: &mut Cx<TierState>) -> El {
        s.view_runs.set(s.view_runs.get() + 1);
        let tier = cx.render_tier();
        let kind = cx.renderer_kind();
        s.seen_tier.set(tier);
        s.seen_kind.set(kind);
        let mut sub = cx.core.clone();
        sub.clear_chrome();
        s.cleared_tier.set(sub.render_tier());
        s.cleared_kind.set(sub.renderer_kind());
        memo("tier-card", (), || {
            s.memo_runs.set(s.memo_runs.get() + 1);
            if tier.is_some_and(RenderTier::is_software) {
                el().size(40.0, 20.0).fill(Color::WHITE)
            } else {
                el().size(40.0, 20.0).fill(Color::WHITE).blur(6.0)
            }
        })
    }

    let mut rt = Runtime::new(
        TierState {
            seen_tier: Cell::new(Some(RenderTier::SoftwareCpu)),
            seen_kind: Cell::new(RendererKind::Cpu),
            cleared_tier: Cell::new(Some(RenderTier::SoftwareCpu)),
            cleared_kind: Cell::new(RendererKind::Cpu),
            view_runs: Cell::new(0),
            memo_runs: Cell::new(0),
        },
        tier_view,
        (120.0, 60.0),
        Env::default(),
    );

    // Unclassified / headless default: pending `None`, while `RendererKind` stays `Gpu`.
    assert_eq!(rt.render_tier(), None);
    rt.frame(0.0);
    assert_eq!(rt.state.seen_tier.get(), None);
    assert_eq!(rt.state.seen_kind.get(), RendererKind::Gpu);
    assert_eq!(rt.state.cleared_tier.get(), None);
    assert_eq!(rt.state.cleared_kind.get(), RendererKind::Gpu);
    assert_eq!(rt.state.view_runs.get(), 1);
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Re-setting `None` is a strict no-op: no dirty flag, no rebuild, no memo invalidation.
    assert!(!rt.core_mut().set_render_tier(None));
    assert!(!rt.core().stale());
    rt.frame(0.0);
    assert_eq!(rt.state.view_runs.get(), 1);
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Each real transition (handover, GPU loss -> software reattach, CPU fallback, give-up)
    // fires exactly one view rebuild and one memo invalidation; repeating the same tier fires zero.
    let sequence = [
        Some(RenderTier::HardwareGpu),
        Some(RenderTier::SoftwareGpu),
        Some(RenderTier::SoftwareCpu),
        Some(RenderTier::SoftwareGpu),
        None,
    ];
    let mut expected_runs = 1_u32;
    for next in sequence {
        assert!(rt.core_mut().set_render_tier(next));
        assert!(rt.core().stale());
        assert_eq!(rt.render_tier(), next);
        rt.frame(0.0);
        expected_runs += 1;
        assert_eq!(rt.state.seen_tier.get(), next);
        assert_eq!(rt.state.cleared_tier.get(), None, "clear_chrome resets render_tier to None");
        assert_eq!(rt.state.view_runs.get(), expected_runs);
        assert_eq!(rt.state.memo_runs.get(), expected_runs);

        // Repeating the identical tier is a complete no-op.
        assert!(!rt.core_mut().set_render_tier(next));
        assert!(!rt.core().stale());
        rt.frame(0.0);
        assert_eq!(rt.state.view_runs.get(), expected_runs);
        assert_eq!(rt.state.memo_runs.get(), expected_runs);
    }

    // Legacy `RendererKind` updates stay decoupled from `RenderTier`.
    rt.set_render_tier(Some(RenderTier::SoftwareGpu));
    rt.frame(0.0);
    expected_runs += 1;
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    expected_runs += 1;
    assert_eq!(rt.state.seen_kind.get(), RendererKind::Cpu);
    assert_eq!(rt.state.seen_tier.get(), Some(RenderTier::SoftwareGpu));
    assert_eq!(rt.state.view_runs.get(), expected_runs);
}

#[test]
fn render_tier_is_strictly_window_scoped_across_independent_runtimes() {
    use std::cell::Cell;
    use crate::memo::memo;
    use crate::RenderTier;

    struct WinState {
        seen: Cell<Option<RenderTier>>,
        memo_runs: Cell<u32>,
    }

    fn win_view(s: &WinState, cx: &mut Cx<WinState>) -> El {
        let tier = cx.render_tier();
        s.seen.set(tier);
        memo("win-tier", (), || {
            s.memo_runs.set(s.memo_runs.get() + 1);
            el().size(20.0, 20.0)
        })
    }

    let make = || {
        Runtime::new(
            WinState { seen: Cell::new(None), memo_runs: Cell::new(0) },
            win_view,
            (80.0, 80.0),
            Env::default(),
        )
    };
    let mut win_a = make();
    let mut win_b = make();

    win_a.frame(0.0);
    win_b.frame(0.0);
    assert_eq!(win_a.render_tier(), None);
    assert_eq!(win_b.render_tier(), None);
    assert_eq!(win_a.state.memo_runs.get(), 1);
    assert_eq!(win_b.state.memo_runs.get(), 1);

    // Settling window A on SoftwareCpu must never leak into or dirty window B.
    win_a.set_render_tier(Some(RenderTier::SoftwareCpu));
    assert!(win_a.core().stale());
    assert!(!win_b.core().stale());
    win_a.frame(0.0);
    win_b.frame(0.0);
    assert_eq!(win_a.state.seen.get(), Some(RenderTier::SoftwareCpu));
    assert_eq!(win_b.state.seen.get(), None);
    assert_eq!(win_a.state.memo_runs.get(), 2);
    assert_eq!(win_b.state.memo_runs.get(), 1);

    // Settling window B on HardwareGpu leaves window A on SoftwareCpu untouched.
    win_b.set_render_tier(Some(RenderTier::HardwareGpu));
    assert!(!win_a.core().stale());
    assert!(win_b.core().stale());
    win_a.frame(0.0);
    win_b.frame(0.0);
    assert_eq!(win_a.state.seen.get(), Some(RenderTier::SoftwareCpu));
    assert_eq!(win_b.state.seen.get(), Some(RenderTier::HardwareGpu));
    assert_eq!(win_a.state.memo_runs.get(), 2);
    assert_eq!(win_b.state.memo_runs.get(), 2);

    // GPU loss -> SoftwareGpu reattach on window B leaves window A untouched.
    win_b.set_render_tier(Some(RenderTier::SoftwareGpu));
    assert!(!win_a.core().stale());
    assert!(win_b.core().stale());
    win_a.frame(0.0);
    win_b.frame(0.0);
    assert_eq!(win_a.state.seen.get(), Some(RenderTier::SoftwareCpu));
    assert_eq!(win_b.state.seen.get(), Some(RenderTier::SoftwareGpu));
    assert_eq!(win_a.state.memo_runs.get(), 2);
    assert_eq!(win_b.state.memo_runs.get(), 3);
}

#[test]
fn render_tier_adapter_classification_and_abi_invariants() {
    use crate::RenderTier;
    use crate::render::render_tier_for_adapter;

    // RendererKind ABI and defaults remain 100% unchanged.
    assert_eq!(RendererKind::default(), RendererKind::Gpu);
    assert_eq!(RendererKind::Gpu.to_u8(), 0);
    assert_eq!(RendererKind::Cpu.to_u8(), 1);

    // RenderTier predicates and encodings.
    assert!(RenderTier::HardwareGpu.is_hardware());
    assert!(!RenderTier::HardwareGpu.is_software());
    assert!(!RenderTier::HardwareGpu.is_cpu());
    assert!(!RenderTier::HardwareGpu.is_software_gpu());
    assert!(RenderTier::SoftwareCpu.is_software());
    assert!(RenderTier::SoftwareCpu.is_cpu());
    assert!(!RenderTier::SoftwareCpu.is_hardware());
    assert!(!RenderTier::SoftwareCpu.is_software_gpu());
    assert!(RenderTier::SoftwareGpu.is_software());
    assert!(RenderTier::SoftwareGpu.is_software_gpu());
    assert!(!RenderTier::SoftwareGpu.is_hardware());
    assert!(!RenderTier::SoftwareGpu.is_cpu());
    assert_eq!(RenderTier::encode_opt(None), 0);
    assert_eq!(RenderTier::encode_opt(Some(RenderTier::HardwareGpu)), 1);
    assert_eq!(RenderTier::encode_opt(Some(RenderTier::SoftwareCpu)), 2);
    assert_eq!(RenderTier::encode_opt(Some(RenderTier::SoftwareGpu)), 3);

    // Hardware adapters (including paravirtualized / remote-session hardware GPUs).
    for (backend, dev_type, name) in [
        (wgpu::Backend::Dx12, wgpu::DeviceType::DiscreteGpu, "NVIDIA GeForce RTX"),
        (wgpu::Backend::Dx12, wgpu::DeviceType::IntegratedGpu, "Intel Iris Xe"),
        (wgpu::Backend::Vulkan, wgpu::DeviceType::VirtualGpu, "Virtio-GPU Venus"),
        (wgpu::Backend::Metal, wgpu::DeviceType::IntegratedGpu, "Apple Paravirtual device"),
        (wgpu::Backend::Gl, wgpu::DeviceType::DiscreteGpu, "AMD Radeon RX"),
    ] {
        let info = wgpu::AdapterInfo { name: name.into(), ..wgpu::AdapterInfo::new(dev_type, backend) };
        assert_eq!(render_tier_for_adapter(&info), RenderTier::HardwareGpu, "{name} should classify as HardwareGpu");
    }

    // Software GPU adapters (DX12 WARP via DeviceType::Cpu or PCI ID 0x1414:0x008C, lavapipe, software GL).
    let warp_cpu = wgpu::AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Dx12)
    };
    let warp_pci = wgpu::AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        vendor: 0x1414,
        device: 0x008C,
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::Other, wgpu::Backend::Dx12)
    };
    let lavapipe = wgpu::AdapterInfo {
        name: "llvmpipe (LLVM 19.1.0, 256 bits)".into(),
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan)
    };
    let softpipe_gl = wgpu::AdapterInfo {
        name: "softpipe".into(),
        ..wgpu::AdapterInfo::new(wgpu::DeviceType::Other, wgpu::Backend::Gl)
    };
    for info in [warp_cpu, warp_pci, lavapipe, softpipe_gl] {
        assert_eq!(render_tier_for_adapter(&info), RenderTier::SoftwareGpu, "{info:?} should classify as SoftwareGpu");
    }

    // Core layout size invariants remain pinned.
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(std::mem::size_of::<Node>(), 144);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn initial_cpu_render_tier_distinguishes_pending_auto_from_settled_cpu() {
    use crate::{CpuFirst, RenderTier};
    use crate::window::cpu_first::frame_host::initial_cpu_render_tier;

    // Windows / Linux CpuFirst::Auto starts pending (`None`) while awaiting idle GPU handover.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, false, true), None);
    // CpuFirst::Only settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Only, false, true), Some(RenderTier::SoftwareCpu));
    // Linux transparent fallback (`GpuJob::Failed`) settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, true, true), Some(RenderTier::SoftwareCpu));
    // macOS CPU-open (no Metal or CpuFirst::Only; no handover path) settles immediately on SoftwareCpu.
    assert_eq!(initial_cpu_render_tier(CpuFirst::Auto, false, false), Some(RenderTier::SoftwareCpu));
}