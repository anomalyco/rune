use crate::render::{GpuResourceKind, GpuResourceUsage};
use crate::{
    AppHandle, Env, IslandHandle, IslandMemory, IslandMemorySharing, Runtime, RuntimeMemory,
    SharedIslandMemory, SurfaceConfigSummary, WindowHandle, col, el, text,
};

fn make_surface_config(
    width: u32,
    height: u32,
    format: rune_gpu::TextureFormat,
    usage: rune_gpu::TextureUsages,
) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage,
        format,
        width,
        height,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: Vec::new(),
        color_space: Default::default(),
    }
}

fn sample_gpu(epoch: u64, wid: u64, damage: u64, glyph: u64, layers: u64) -> GpuResourceUsage {
    let mut gpu = GpuResourceUsage::new(epoch, wid);
    gpu.kind_mut(GpuResourceKind::DamageCopy).add(damage, 1);
    gpu.kind_mut(GpuResourceKind::GlyphAtlas).add(glyph, 1);
    gpu.kind_mut(GpuResourceKind::LayerTargetsRetained)
        .add(layers, 2);
    gpu
}

#[test]
fn memory_types_and_handles_remain_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SurfaceConfigSummary>();
    assert_send_sync::<RuntimeMemory>();
    assert_send_sync::<IslandMemorySharing>();
    assert_send_sync::<SharedIslandMemory>();
    assert_send_sync::<IslandMemory>();
    assert_send_sync::<IslandHandle>();
    assert_send_sync::<AppHandle<()>>();
}

#[test]
fn surface_config_summary_single_buffer_bytes_and_swap_pool_estimates() {
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    let cfg = make_surface_config(1800, 2072, rune_gpu::TextureFormat::Bgra8Unorm, usage);
    let summary = SurfaceConfigSummary::from_config(&cfg);
    assert_eq!(summary.width, 1800);
    assert_eq!(summary.height, 2072);
    assert_eq!(summary.format, rune_gpu::TextureFormat::Bgra8Unorm);
    assert_eq!(summary.bytes_per_pixel, 4);
    assert_eq!(summary.usage, usage);
    assert_eq!(summary.single_buffer_bytes(), 1800 * 2072 * 4);
    assert_eq!(summary.estimated_swap_pool_bytes(3), 1800 * 2072 * 4 * 3);
    assert_eq!(summary.estimated_swap_pool_bytes(4), 1800 * 2072 * 4 * 4);

    let f16 = SurfaceConfigSummary::new(
        640,
        480,
        rune_gpu::TextureFormat::Rgba16Float,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert_eq!(f16.bytes_per_pixel, 8);
    assert_eq!(f16.single_buffer_bytes(), 640 * 480 * 8);

    let zero = SurfaceConfigSummary::new(
        0,
        480,
        rune_gpu::TextureFormat::Rgba8Unorm,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert_eq!(zero.single_buffer_bytes(), 0);
    assert_eq!(zero.estimated_swap_pool_bytes(4), 0);

    let huge = SurfaceConfigSummary::new(
        u32::MAX,
        u32::MAX,
        rune_gpu::TextureFormat::Rgba16Float,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    assert_eq!(huge.single_buffer_bytes(), u64::MAX);
    assert_eq!(huge.estimated_swap_pool_bytes(4), u64::MAX);
}

#[test]
fn runtime_memory_total_bytes_sums_all_buckets_with_saturation() {
    let rm = RuntimeMemory {
        retained_tree_bytes: 1_000,
        layout_bytes: 2_000,
        paint_interaction_bytes: 3_000,
        text_caches_bytes: 4_000,
        cpu_glyph_atlas_bytes: 5_000,
    };
    assert_eq!(rm.total_bytes(), 15_000);

    let sat = RuntimeMemory {
        retained_tree_bytes: u64::MAX,
        layout_bytes: 10,
        ..RuntimeMemory::default()
    };
    assert_eq!(sat.total_bytes(), u64::MAX);
}

#[test]
fn compose_per_island_surfaces_counts_shared_fonts_once_without_double_counting() {
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC;
    let p_surf = SurfaceConfigSummary::new(1800, 2072, rune_gpu::TextureFormat::Bgra8Unorm, usage);
    let s1_surf = SurfaceConfigSummary::new(900, 1000, rune_gpu::TextureFormat::Bgra8Unorm, usage);
    let s2_surf = SurfaceConfigSummary::new(600, 800, rune_gpu::TextureFormat::Bgra8Unorm, usage);

    let sharing = IslandMemorySharing {
        device: true,
        fonts: true,
        surface: false,
    };
    let shared_fonts = 512_000;

    let p_rt = RuntimeMemory {
        retained_tree_bytes: 100_000,
        layout_bytes: 50_000,
        paint_interaction_bytes: 30_000,
        text_caches_bytes: 200_000,
        cpu_glyph_atlas_bytes: 262_144,
    };
    let s1_rt = RuntimeMemory {
        retained_tree_bytes: 80_000,
        layout_bytes: 40_000,
        paint_interaction_bytes: 20_000,
        text_caches_bytes: 150_000,
        cpu_glyph_atlas_bytes: 262_144,
    };
    let s2_rt = RuntimeMemory {
        retained_tree_bytes: 60_000,
        layout_bytes: 25_000,
        paint_interaction_bytes: 15_000,
        text_caches_bytes: 90_000,
        cpu_glyph_atlas_bytes: 0,
    };

    let primary = IslandMemory::compose(
        Some(sample_gpu(7, 1, 14_918_400, 524_288, 1_000_000)),
        Some(p_surf),
        p_rt,
        sharing,
        shared_fonts,
        true,
    );
    let sib1 = IslandMemory::compose(
        Some(sample_gpu(7, 2, 3_600_000, 524_288, 0)),
        Some(s1_surf),
        s1_rt,
        sharing,
        shared_fonts,
        false,
    );
    let sib2 = IslandMemory::compose(
        Some(sample_gpu(7, 3, 1_920_000, 262_144, 250_000)),
        Some(s2_surf),
        s2_rt,
        sharing,
        shared_fonts,
        false,
    );

    assert_eq!(primary.surface, Some(p_surf));
    assert_eq!(sib1.surface, Some(s1_surf));
    assert_eq!(sib2.surface, Some(s2_surf));

    let shared = primary.shared.expect("primary carries shared memory once");
    assert_eq!(shared.device_epoch, 7);
    assert!(shared.device_shared);
    assert_eq!(shared.font_collection_bytes, shared_fonts);
    assert_eq!(shared.surface, None);
    assert_eq!(sib1.shared, None);
    assert_eq!(sib2.shared, None);

    let all = [primary, sib1, sib2];
    let total_cpu: u64 = all.iter().map(IslandMemory::total_cpu_bytes).sum();
    let expected_cpu = p_rt.total_bytes() + s1_rt.total_bytes() + s2_rt.total_bytes() + shared_fonts;
    assert_eq!(
        total_cpu, expected_cpu,
        "summing primary + siblings must count shared font collection exactly once"
    );

    let total_surface: u64 = all
        .iter()
        .map(IslandMemory::surface_single_buffer_bytes)
        .sum();
    assert_eq!(
        total_surface,
        p_surf.single_buffer_bytes() + s1_surf.single_buffer_bytes() + s2_surf.single_buffer_bytes()
    );

    let total_gpu: u64 = all.iter().map(IslandMemory::gpu_bytes).sum();
    assert_eq!(
        total_gpu,
        (14_918_400 + 524_288 + 1_000_000)
            + (3_600_000 + 524_288)
            + (1_920_000 + 262_144 + 250_000)
    );
}

#[test]
fn compose_shared_surface_reports_surface_only_once_on_primary() {
    let shared_surf = SurfaceConfigSummary::new(
        2560,
        1440,
        rune_gpu::TextureFormat::Bgra8UnormSrgb,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let sharing = IslandMemorySharing {
        device: true,
        fonts: true,
        surface: true,
    };

    let primary = IslandMemory::compose(
        Some(sample_gpu(3, 1, 0, 524_288, 0)),
        Some(shared_surf),
        RuntimeMemory::default(),
        sharing,
        128_000,
        true,
    );
    let sibling = IslandMemory::compose(
        Some(sample_gpu(3, 2, 0, 524_288, 0)),
        Some(shared_surf),
        RuntimeMemory::default(),
        sharing,
        128_000,
        false,
    );

    assert_eq!(primary.surface, None);
    assert_eq!(sibling.surface, None);
    assert_eq!(primary.shared.and_then(|s| s.surface), Some(shared_surf));
    assert_eq!(sibling.shared, None);

    let summed_surface =
        primary.surface_single_buffer_bytes() + sibling.surface_single_buffer_bytes();
    assert_eq!(summed_surface, shared_surf.single_buffer_bytes());
}

#[test]
fn compose_private_fonts_and_clear_gpu_preserve_cpu_accounting() {
    let surf = SurfaceConfigSummary::new(
        800,
        600,
        rune_gpu::TextureFormat::Bgra8Unorm,
        rune_gpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let rt = RuntimeMemory {
        retained_tree_bytes: 12_000,
        text_caches_bytes: 45_000,
        ..RuntimeMemory::default()
    };

    let private_fonts = IslandMemory::compose(
        None,
        None,
        rt,
        IslandMemorySharing {
            device: false,
            fonts: false,
            surface: false,
        },
        999_999,
        true,
    );
    assert_eq!(private_fonts.gpu_bytes(), 0);
    assert_eq!(private_fonts.surface_single_buffer_bytes(), 0);
    assert_eq!(
        private_fonts.shared.map(|s| s.font_collection_bytes),
        Some(0),
        "private fonts are already inside runtime.text_caches_bytes"
    );

    let mut snap = IslandMemory::compose(
        Some(sample_gpu(9, 1, 4_000_000, 524_288, 0)),
        Some(surf),
        rt,
        IslandMemorySharing {
            device: true,
            fonts: true,
            surface: true,
        },
        256_000,
        true,
    );
    snap.clear_gpu();
    assert_eq!(snap.gpu, None);
    assert_eq!(snap.surface, None);
    assert!(!snap.sharing.device);
    assert!(!snap.sharing.surface);
    assert!(snap.sharing.fonts);
    assert_eq!(snap.runtime, rt);
    let shared = snap.shared.expect("primary shared slot stays present");
    assert_eq!(shared.device_epoch, 0);
    assert!(!shared.device_shared);
    assert_eq!(shared.surface, None);
    assert_eq!(shared.font_collection_bytes, 256_000);
}

#[test]
fn runtime_memory_estimate_grows_with_rows_and_tracks_shared_vs_isolated_fonts() {
    let mut empty_rt = Runtime::new((), |_, _| el(), (600.0, 400.0), Env::new(true, 1.0));
    empty_rt.frame(0.0);
    let (empty_mem, empty_shared_fonts, empty_font_bytes) = empty_rt.core_mut().memory_estimate();

    let mut rich_rt = Runtime::new(
        (),
        |_, _| {
            let mut list = col();
            for i in 0..64 {
                list = list.child(text(format!(
                    "Row {i}: inspecting per-island retained tree and text layout memory"
                )));
            }
            list
        },
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rich_rt.frame(0.0);
    let (rich_mem, rich_shared_fonts, rich_font_bytes) = rich_rt.core_mut().memory_estimate();

    assert!(empty_shared_fonts, "default TextSystem shares fonts");
    assert!(rich_shared_fonts, "default TextSystem shares fonts");
    assert!(
        rich_font_bytes > 0 && empty_font_bytes > 0,
        "shared default font collection must report non-zero metadata bytes"
    );
    assert!(
        rich_mem.retained_tree_bytes > empty_mem.retained_tree_bytes,
        "64 text rows must grow retained_tree_bytes ({} vs {})",
        rich_mem.retained_tree_bytes,
        empty_mem.retained_tree_bytes,
    );
    assert!(
        rich_mem.layout_bytes > empty_mem.layout_bytes,
        "64 text rows must grow layout_bytes ({} vs {})",
        rich_mem.layout_bytes,
        empty_mem.layout_bytes,
    );
    assert!(
        rich_mem.text_caches_bytes > empty_mem.text_caches_bytes,
        "64 text rows must grow text_caches_bytes ({} vs {})",
        rich_mem.text_caches_bytes,
        empty_mem.text_caches_bytes,
    );
    assert!(rich_mem.total_bytes() > empty_mem.total_bytes());

    let mut isolated_rt = Runtime::with_text(
        (),
        |_, _| el(),
        (300.0, 200.0),
        Env::new(true, 1.0),
        crate::text::TextSystem::with_config(
            crate::text::FontConfig::new()
                .bundled_fonts(false)
                .system_fonts(false),
        ),
    );
    isolated_rt.frame(0.0);
    let (_, isolated_shared, isolated_shared_bytes) = isolated_rt.core_mut().memory_estimate();
    assert!(!isolated_shared);
    assert_eq!(isolated_shared_bytes, 0);
}

#[test]
fn window_handle_and_runtime_residency_sync_round_trip() {
    let mut rt = Runtime::new(
        (),
        |_, _| text("Residency sync probe"),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let usage = sample_gpu(4, rt.core().residency_window_id(), 1_048_576, 524_288, 0);
    rt.core().set_gpu_resource_usage(Some(usage));
    assert_eq!(rt.gpu_resource_usage(), Some(usage));

    let handle = WindowHandle::new("pane-a");
    assert_eq!(handle.residency(), None);
    assert_eq!(handle.gpu_resource_usage(), None);

    handle.sync_runtime_residency(rt.core(), None);
    assert!(handle.residency().is_some());
    assert_eq!(handle.gpu_resource_usage(), Some(usage));

    handle.sync_gpu_snapshots(None, None);
    assert_eq!(handle.residency(), None);
    assert_eq!(handle.gpu_resource_usage(), None);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn handles_return_none_on_native() {
    use crate::{App, AppSpec, WebIsland};
    let app = App::new(AppSpec::new("mem-test", (320.0, 240.0), || (), |_, _| el()));
    let app_handle = app.handle();
    let island_handle = app_handle.mount_web_island(WebIsland::new("pane-native", |_, _| el()));
    assert_eq!(app_handle.memory(), None);
    assert_eq!(island_handle.memory(), None);
}