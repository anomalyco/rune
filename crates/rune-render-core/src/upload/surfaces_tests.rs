use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rune_core::Blend;
use rune_image::place::{ImportResidency, SurfaceDraw, SurfaceFit, SurfaceRevision};

use super::{
    INLINE_SURFACE_SCOPES, changed_surfaces_in_plain_scopes, compute_surface_scopes,
    edr_headroom_for_target, sanitize_edr_headroom,
};
use crate::surface_hooks::{
    HostedSurface, SurfaceBackendHooks, SurfaceBuildingBackend, SurfaceDrawList,
    SurfaceImporterBackend, SurfaceRendererBackend, register_surface_backend_hooks,
    surface_backend_hooks,
};
use crate::{Instance, KIND_RECT, LayerSpec, NO_CLIP, PaintSurfaceDraw};

fn plain_rect(rect: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [0.0; 4],
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[derive(Clone, Default)]
struct MockSurface {
    revision: Arc<AtomicU64>,
    has_frame: Arc<AtomicBool>,
}

impl SurfaceRevision for MockSurface {
    fn surface_revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    fn has_latest_frame(&self) -> bool {
        self.has_frame.load(Ordering::Relaxed)
    }
}

struct MockBuilding;

impl SurfaceBuildingBackend for MockBuilding {
    fn try_finish(&self, _device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
        Some(Box::new(MockRenderer::default()))
    }
}

struct MockImporter {
    tag: u32,
}

impl SurfaceImporterBackend for MockImporter {
    fn import_erased(
        &mut self,
        _queue: &rune_gpu::Queue,
        _surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String> {
        Ok(None)
    }

    fn prune_stale(&mut self) {}

    fn trim_unused(&mut self) {}

    fn encode_waits(&self, _encoder: &mut rune_gpu::CommandEncoder) {}

    fn submit(
        &self,
        _queue: &rune_gpu::Queue,
        _encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        unreachable!("submit is not called in the CPU surface hook registration test")
    }

    fn has_pending_submit(&self) -> bool {
        false
    }

    fn note_frame_submitted(&self) {}

    fn residency(&self) -> ImportResidency {
        ImportResidency::default()
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}

#[derive(Default)]
struct MockRenderer {
    adopted_tag: Option<u32>,
    srgb_blend: bool,
    target_format: Option<rune_gpu::TextureFormat>,
    edr_headroom: f32,
    prepared: Arc<std::sync::Mutex<Vec<(Option<rune_gpu::TextureFormat>, bool, f32)>>>,
}

impl SurfaceRendererBackend for MockRenderer {
    fn adopt_importer(&mut self, importer: Box<dyn Any>) {
        self.adopted_tag = importer.downcast::<MockImporter>().ok().map(|imp| imp.tag);
    }

    fn set_srgb_blend(&mut self, enabled: bool) {
        self.srgb_blend = enabled;
    }

    fn set_target_format(&mut self, format: rune_gpu::TextureFormat) {
        self.target_format = Some(format);
    }

    fn set_edr_headroom(&mut self, headroom: f32) {
        self.edr_headroom = headroom;
    }

    fn set_staging(&mut self, _staging: rune_staging::Staging) {}

    fn ensure_format(&mut self, _device: &rune_gpu::Device, _format: rune_gpu::TextureFormat) {}

    fn add_format(&mut self, _device: &rune_gpu::Device, _format: rune_gpu::TextureFormat) -> bool {
        false
    }

    fn add_plus_lighter(&mut self, _device: &rune_gpu::Device, _format: rune_gpu::TextureFormat) {}

    fn prepare(
        &mut self,
        _device: &rune_gpu::Device,
        _queue: &rune_gpu::Queue,
        _draws: &dyn SurfaceDrawList,
        _viewport: (u32, u32),
    ) {
        self.prepared.lock().unwrap().push((self.target_format, self.srgb_blend, self.edr_headroom));
    }

    fn target(&self, _queue: &rune_gpu::Queue, _index: usize, _bounds: [f32; 4]) {}

    fn len(&self) -> usize {
        0
    }

    fn before_instance(&self, _index: usize) -> u32 {
        0
    }

    fn draws_nothing(&self) -> bool {
        true
    }

    fn timestamp_writes(&self) -> Option<rune_gpu::RenderPassTimestampWrites<'_>> {
        None
    }

    fn draw_main(
        &self,
        _pass: &mut rune_gpu::RenderPass<'_>,
        _index: usize,
        _format: rune_gpu::TextureFormat,
        _blend: Blend,
    ) {
    }

    fn draw_isolated(
        &self,
        _pass: &mut rune_gpu::RenderPass<'_>,
        _index: usize,
        _format: rune_gpu::TextureFormat,
        _blend: Blend,
    ) {
    }

    fn encode_waits(&self, _encoder: &mut rune_gpu::CommandEncoder) {}

    fn submit(
        &self,
        _queue: &rune_gpu::Queue,
        _encoder: rune_gpu::CommandEncoder,
    ) -> rune_gpu::SubmissionIndex {
        unreachable!("submit is not called in the CPU surface hook registration test")
    }

    fn note_frame_submitted(&self) {}

    fn trim_unused(&mut self) {}

    fn residency(&self) -> ImportResidency {
        ImportResidency::default()
    }

    fn import_erased(
        &mut self,
        _queue: &rune_gpu::Queue,
        _surface: &(dyn Any + Send + Sync),
    ) -> Result<Option<Box<dyn Any>>, String> {
        Ok(None)
    }

    fn blocks_in_place(&self) -> bool {
        false
    }

    fn active_damage_rects(&self) -> &[[u32; 4]] {
        &[]
    }

    fn removed_damage_rects(&self) -> &[[u32; 4]] {
        &[]
    }

    fn changed_before_instances(&self) -> &[u32] {
        &[]
    }

    fn any_draw_overlaps_i32(&self, _rects: &[[i32; 4]]) -> bool {
        false
    }

    fn sync_enclosing_scopes(&mut self, _scopes: &[(u64, bool)]) -> bool {
        true
    }

    #[cfg(target_os = "windows")]
    fn set_punched(&mut self, _keys: Vec<usize>) {}

    #[cfg(target_os = "windows")]
    fn punch_ready(&mut self) -> bool {
        false
    }

    #[cfg(target_os = "windows")]
    fn drew_isolated(&self, _key: usize) -> Option<bool> {
        None
    }
}

fn mock_new_renderer(
    _device: &rune_gpu::Device,
    _format: rune_gpu::TextureFormat,
) -> Box<dyn SurfaceRendererBackend> {
    Box::new(MockRenderer::default())
}

fn mock_build_renderer(
    _device: &rune_gpu::Device,
    _format: rune_gpu::TextureFormat,
    _extra: &[rune_gpu::TextureFormat],
    _done: Box<dyn FnOnce() + Send>,
) -> Box<dyn SurfaceBuildingBackend> {
    Box::new(MockBuilding)
}

fn mock_new_importer(_device: &rune_gpu::Device) -> Box<dyn SurfaceImporterBackend> {
    Box::new(MockImporter { tag: 7 })
}

fn second_new_renderer(
    _device: &rune_gpu::Device,
    _format: rune_gpu::TextureFormat,
) -> Box<dyn SurfaceRendererBackend> {
    Box::new(MockRenderer::default())
}

#[test]
fn changed_surfaces_in_plain_scopes_accepts_root_and_plain_layers_and_rejects_blurred_or_turned() {
    let plain_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            ..LayerSpec::default()
        },
    );
    let blurred_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            blur: 6.0,
            ..LayerSpec::default()
        },
    );
    let turned_open = plain_open.turned(0.25, [16.0, 16.0]);
    let close = Instance::end_layer();
    let child = plain_rect([4.0, 4.0, 16.0, 16.0], [1.0; 4]);

    let plain_scene = [plain_open, child, close];
    assert!(changed_surfaces_in_plain_scopes(
        &plain_scene,
        &[0, 1, 2, 3]
    ));

    let blur_scene = [blurred_open, child, close];
    assert!(changed_surfaces_in_plain_scopes(&blur_scene, &[0, 3]));
    assert!(!changed_surfaces_in_plain_scopes(&blur_scene, &[1]));
    assert!(!changed_surfaces_in_plain_scopes(&blur_scene, &[2]));

    let turn_scene = [turned_open, child, close];
    assert!(!changed_surfaces_in_plain_scopes(&turn_scene, &[1]));
}

#[test]
fn compute_surface_scopes_handles_inline_spilled_unsorted_and_invalid_inputs() {
    let plain_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            ..LayerSpec::default()
        },
    );
    let blur_open = Instance::begin_layer(
        [0.0, 0.0, 64.0, 64.0],
        [0.0, 0.0, 64.0, 64.0],
        LayerSpec {
            opacity: 0.8,
            blur: 6.0,
            ..LayerSpec::default()
        },
    );
    let close = Instance::end_layer();
    let rect = plain_rect([4.0, 4.0, 16.0, 16.0], [1.0; 4]);

    let empty = compute_surface_scopes(&[rect], &[]).expect("empty befores");
    assert!(empty.is_empty() && !empty.spilled());
    assert_eq!(compute_surface_scopes(&[rect], &[2]), None);
    assert_eq!(compute_surface_scopes(&[plain_open, rect], &[1]), None);
    assert_eq!(compute_surface_scopes(&[close, rect], &[0]), None);

    // Nested plain -> blur -> plain -> rect -> close -> close -> close (len = 7).
    let scene = [plain_open, blur_open, plain_open, rect, close, close, close];
    let befores = [7, 3, 1, 2, 0, 3, 6, 4];
    let scopes = compute_surface_scopes(&scene, &befores).expect("inline scopes");
    assert!(!scopes.spilled());
    assert_eq!(scopes[0], (0, true));
    assert_eq!(scopes[4], (0, true));
    assert_ne!(scopes[2].0, 0);
    assert!(scopes[2].1);
    assert_ne!(scopes[3].0, 0);
    assert!(!scopes[3].1);
    assert_ne!(scopes[1].0, 0);
    assert!(!scopes[1].1);
    assert_eq!(scopes[1], scopes[5]);
    assert_eq!(scopes[1], scopes[7]);
    assert_eq!(scopes[2], scopes[6]);
    assert_ne!(scopes[2].0, scopes[3].0);
    assert_ne!(scopes[3].0, scopes[1].0);

    // Spill both surface order/output and enclosing layer stack past inline capacity.
    let depth = INLINE_SURFACE_SCOPES + 4;
    let mut deep = Vec::with_capacity(depth * 2 + 1);
    for i in 0..depth {
        deep.push(if i == INLINE_SURFACE_SCOPES { blur_open } else { plain_open });
    }
    deep.push(rect);
    for _ in 0..depth {
        deep.push(close);
    }
    let end = deep.len() as u32;
    let deep_befores: Vec<u32> = (0..=depth as u32).rev().chain([end]).collect();
    let deep_scopes = compute_surface_scopes(&deep, &deep_befores).expect("spilled scopes");
    assert!(deep_scopes.spilled());
    assert_eq!(deep_scopes.len(), deep_befores.len());
    for (&anchor, &(sig, plain)) in deep_befores.iter().zip(deep_scopes.iter()) {
        let d = if anchor == end { 0 } else { anchor as usize };
        if d == 0 {
            assert_eq!((sig, plain), (0, true));
        } else {
            assert_ne!(sig, 0);
            assert_eq!(plain, d <= INLINE_SURFACE_SCOPES);
        }
    }
}

// Single test exercises the process-wide `OnceLock` registry so parallel unit tests never race on
// first-caller-wins ordering.
#[test]
fn register_surface_backend_hooks_and_hosted_surface_seam() {
    fn assert_send<T: Send>() {}
    assert_send::<Box<dyn SurfaceBuildingBackend>>();
    assert_send::<HostedSurface>();

    let mock = MockSurface::default();
    let hosted = HostedSurface::new(mock.clone(), 42);
    assert_eq!(hosted.key(), 42);
    assert_eq!(hosted.as_hosted().key(), 42);
    assert_eq!(hosted.surface_revision(), 0);
    assert!(!hosted.has_latest_frame());
    assert!(hosted.downcast_ref::<MockSurface>().is_some());
    assert!(format!("{hosted:?}").contains("42"));

    mock.revision.store(9, Ordering::Relaxed);
    mock.has_frame.store(true, Ordering::Relaxed);
    assert_eq!(hosted.surface_revision(), 9);
    assert!(hosted.has_latest_frame());

    let draws: [PaintSurfaceDraw; 1] = [SurfaceDraw {
        fit: SurfaceFit::Fill,
        before_instance: 3,
        ..SurfaceDraw::new(hosted, [10.0, 20.0, 30.0, 40.0])
    }];
    let slice = draws.as_slice();
    let list: &dyn SurfaceDrawList = &slice;
    assert_eq!(list.len(), 1);
    assert!(!list.is_empty());
    let erased = list.get(0);
    assert_eq!(erased.fit, SurfaceFit::Fill);
    assert_eq!(erased.before_instance, 3);
    assert_eq!(erased.rect, [10.0, 20.0, 30.0, 40.0]);
    assert!(
        erased
            .surface
            .downcast_ref::<HostedSurface>()
            .and_then(HostedSurface::downcast_ref::<MockSurface>)
            .is_some()
    );

    let mut renderer = MockRenderer::default();
    let importer: Box<dyn SurfaceImporterBackend> = Box::new(MockImporter { tag: 99 });
    renderer.adopt_importer(importer.into_any());
    renderer.set_srgb_blend(true);
    assert_eq!(renderer.adopted_tag, Some(99));
    assert!(renderer.srgb_blend);
    assert!(renderer.is_empty());
    assert!(renderer.draws_nothing());
    let mut sampled = Vec::new();
    renderer.collect_sampled_surfaces(&mut sampled);
    assert!(sampled.is_empty());
    assert_eq!(sampled.capacity(), 0);
    sampled.push(rune_core::hosted_surface::SampledSurfaceFrame {
        surface_id: rune_core::hosted_surface::NativeSurfaceId::from_non_zero(
            std::num::NonZeroU64::new(1).unwrap(),
        ),
        frame_id: 7,
    });
    renderer.collect_sampled_surfaces(&mut sampled);
    assert!(sampled.is_empty());

    register_surface_backend_hooks(SurfaceBackendHooks {
        new_renderer: mock_new_renderer,
        build_renderer: mock_build_renderer,
        new_importer: mock_new_importer,
    });
    let registered = surface_backend_hooks().expect("surface backend hooks registered");
    assert!(std::ptr::fn_addr_eq(
        registered.new_renderer,
        mock_new_renderer
            as fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> Box<dyn SurfaceRendererBackend>
    ));
    assert!(std::ptr::fn_addr_eq(
        registered.build_renderer,
        mock_build_renderer
            as fn(
                &rune_gpu::Device,
                rune_gpu::TextureFormat,
                &[rune_gpu::TextureFormat],
                Box<dyn FnOnce() + Send>,
            ) -> Box<dyn SurfaceBuildingBackend>
    ));
    assert!(std::ptr::fn_addr_eq(
        registered.new_importer,
        mock_new_importer as fn(&rune_gpu::Device) -> Box<dyn SurfaceImporterBackend>
    ));

    // Second registration is ignored (first caller wins).
    register_surface_backend_hooks(SurfaceBackendHooks {
        new_renderer: second_new_renderer,
        build_renderer: mock_build_renderer,
        new_importer: mock_new_importer,
    });
    let after = surface_backend_hooks().expect("surface backend hooks remain registered");
    assert!(std::ptr::fn_addr_eq(
        after.new_renderer,
        mock_new_renderer
            as fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> Box<dyn SurfaceRendererBackend>
    ));
}

#[test]
fn sanitize_edr_headroom_and_surface_backend_target_transitions() {
    for bad in [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -2.0, 0.0, -0.0, 0.5, 0.999] {
        assert_eq!(sanitize_edr_headroom(bad), 1.0, "bad={bad:?}");
    }
    assert_eq!(sanitize_edr_headroom(1.0), 1.0);
    assert_eq!(sanitize_edr_headroom(4.0), 4.0);
    let pq_full = 10_000.0 / 203.0;
    assert_eq!(sanitize_edr_headroom(pq_full), pq_full);

    let mut mock = MockRenderer::default();
    mock.set_target_format(rune_gpu::TextureFormat::Bgra8UnormSrgb);
    mock.set_edr_headroom(sanitize_edr_headroom(1.0));
    assert_eq!(mock.target_format, Some(rune_gpu::TextureFormat::Bgra8UnormSrgb));
    assert_eq!(mock.edr_headroom, 1.0);

    mock.set_target_format(rune_gpu::TextureFormat::Rgba16Float);
    mock.set_edr_headroom(sanitize_edr_headroom(pq_full));
    assert_eq!(mock.target_format, Some(rune_gpu::TextureFormat::Rgba16Float));
    assert_eq!(mock.edr_headroom, pq_full);

    mock.set_target_format(rune_gpu::TextureFormat::Bgra8Unorm);
    mock.set_edr_headroom(sanitize_edr_headroom(f32::NAN));
    assert_eq!(mock.target_format, Some(rune_gpu::TextureFormat::Bgra8Unorm));
    assert_eq!(mock.edr_headroom, 1.0);
}

#[test]
fn edr_headroom_for_target_clamps_sdr_and_srgb_blend_destinations() {
    use rune_gpu::TextureFormat as Tf;

    for fmt in [Tf::Bgra8Unorm, Tf::Rgba8Unorm, Tf::Bgra8UnormSrgb, Tf::Rgba8UnormSrgb, Tf::Rgb10a2Unorm] {
        assert_eq!(edr_headroom_for_target(fmt, false, 16.0), 1.0, "{fmt:?}");
        assert_eq!(edr_headroom_for_target(fmt, true, 16.0), 1.0, "{fmt:?} srgb");
    }
    for fmt in [Tf::Rgba16Float, Tf::Rgba32Float] {
        assert_eq!(edr_headroom_for_target(fmt, false, 16.0), 16.0, "{fmt:?}");
        assert_eq!(edr_headroom_for_target(fmt, true, 16.0), 1.0, "{fmt:?} srgb");
        assert_eq!(edr_headroom_for_target(fmt, false, f32::NAN), 1.0, "{fmt:?} nan");
    }
}

fn scaled_test_device() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    crate::test_gpu::picked_device_and_queue()
}

fn make_scaled_paint(mock: &MockSurface, srgb_blend: bool) -> crate::ScaledPaint {
    crate::ScaledPaint::from_parts(crate::ScaledPaintParts {
        instances: Vec::new(),
        marks: Vec::new(),
        surfaces: vec![SurfaceDraw::new(HostedSurface::new(mock.clone(), 1), [0.0, 0.0, 8.0, 8.0])],
        size: (8, 8),
        scale: 1.0,
        srgb_blend,
        fade_stops: [0.0; 2],
        grayscale_text: true,
        element_shaders: Vec::new(),
        layer_masks: Vec::new(),
        layer_motion_blurs: Vec::new(),
        layer_scroll_fade_blurs: Vec::new(),
        layer_drop_shadows: Vec::new(),
        layer_render_effects: Vec::new(),
        backdrop_filters: Vec::new(),
        effect_backdrops: Vec::new(),
        backdrop_pad: [0; 4],
    })
}

#[test]
fn prepare_scaled_forwards_sdr_format_and_headroom_on_hdr_window() {
    use rune_gpu::TextureFormat as Tf;
    use rune_image::pixels::ImageAtlas;
    use rune_text::Atlas;

    let Some((device, queue)) = scaled_test_device() else { return };
    let mut renderer = crate::Renderer::new(&device, Tf::Rgba16Float);
    renderer.set_srgb_blend(false);
    renderer.set_edr_headroom(16.0);
    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    renderer.surfaces = Some(Box::new(MockRenderer {
        prepared: prepared.clone(),
        ..MockRenderer::default()
    }));

    let mock = MockSurface::default();
    mock.has_frame.store(true, Ordering::Relaxed);
    let mut images = ImageAtlas::default();
    let mut atlas = Atlas::new();
    let linear_scaled = make_scaled_paint(&mock, false);
    let srgb_scaled = make_scaled_paint(&mock, true);

    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &linear_scaled, Tf::Rgba8UnormSrgb);
    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &srgb_scaled, Tf::Bgra8Unorm);
    renderer.prepare_scaled(&device, &queue, &mut images, &mut atlas, &linear_scaled);
    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &srgb_scaled, Tf::Rgba16Float);
    renderer.prepare_surfaces_generic::<HostedSurface>(&device, &queue, &[], (8, 8));

    assert_eq!(renderer.edr_headroom(), 16.0);
    assert!(!renderer.srgb_blend());
    assert_eq!(
        *prepared.lock().unwrap(),
        vec![
            (Some(Tf::Rgba8UnormSrgb), false, 1.0),
            (Some(Tf::Bgra8Unorm), true, 1.0),
            (Some(Tf::Rgba16Float), false, 16.0),
            (Some(Tf::Rgba16Float), true, 1.0),
            (Some(Tf::Rgba16Float), false, 16.0),
        ]
    );
}

#[test]
fn prepare_scaled_preserves_linear_hdr_headroom_from_srgb_window() {
    use rune_gpu::TextureFormat as Tf;
    use rune_image::pixels::ImageAtlas;
    use rune_text::Atlas;

    let Some((device, queue)) = scaled_test_device() else { return };
    let mut renderer = crate::Renderer::new(&device, Tf::Bgra8Unorm);
    renderer.set_srgb_blend(true);
    renderer.set_edr_headroom(16.0);
    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    renderer.surfaces = Some(Box::new(MockRenderer {
        prepared: prepared.clone(),
        ..MockRenderer::default()
    }));

    let mock = MockSurface::default();
    mock.has_frame.store(true, Ordering::Relaxed);
    let mut images = ImageAtlas::default();
    let mut atlas = Atlas::new();
    let linear_scaled = make_scaled_paint(&mock, false);
    let srgb_scaled = make_scaled_paint(&mock, true);

    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &linear_scaled, Tf::Rgba16Float);
    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &srgb_scaled, Tf::Rgba16Float);
    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &linear_scaled, Tf::Bgra8UnormSrgb);
    renderer.prepare_scaled_for_format(&device, &queue, &mut images, &mut atlas, &linear_scaled, Tf::Rgba8UnormSrgb);
    renderer.prepare_scaled(&device, &queue, &mut images, &mut atlas, &linear_scaled);
    renderer.prepare_surfaces_generic::<HostedSurface>(&device, &queue, &[], (8, 8));

    assert!(renderer.srgb_blend());
    assert_eq!(renderer.edr_headroom(), 16.0);
    assert_eq!(
        *prepared.lock().unwrap(),
        vec![
            (Some(Tf::Rgba16Float), false, 16.0),
            (Some(Tf::Rgba16Float), true, 1.0),
            (Some(Tf::Bgra8UnormSrgb), false, 1.0),
            (Some(Tf::Rgba8UnormSrgb), false, 1.0),
            (Some(Tf::Bgra8Unorm), false, 1.0),
            (Some(Tf::Bgra8Unorm), true, 1.0),
        ]
    );
}

#[test]
fn prepare_surfaces_waits_for_in_flight_build_only_when_requested() {
    use rune_gpu::TextureFormat as Tf;

    struct PendingBuilding {
        prepared: Arc<std::sync::Mutex<Vec<(Option<Tf>, bool, f32)>>>,
        waited: Arc<AtomicBool>,
    }

    impl SurfaceBuildingBackend for PendingBuilding {
        fn try_finish(&self, _device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
            None
        }

        fn wait_finish(&self, _device: &rune_gpu::Device) -> Option<Box<dyn SurfaceRendererBackend>> {
            self.waited.store(true, Ordering::Relaxed);
            Some(Box::new(MockRenderer {
                prepared: self.prepared.clone(),
                ..MockRenderer::default()
            }))
        }
    }

    let Some((device, queue)) = scaled_test_device() else { return };
    let mut renderer = crate::Renderer::new(&device, Tf::Bgra8Unorm);
    let prepared = Arc::new(std::sync::Mutex::new(Vec::new()));
    let waited = Arc::new(AtomicBool::new(false));
    renderer.surfaces_building = Some(Box::new(PendingBuilding {
        prepared: prepared.clone(),
        waited: waited.clone(),
    }));

    let mock = MockSurface::default();
    mock.has_frame.store(true, Ordering::Relaxed);
    let draws = [SurfaceDraw::new(mock, [0.0, 0.0, 8.0, 8.0])];

    // Live (non-waiting) preparation leaves the in-flight build pending.
    renderer.prepare_surfaces_for_format_generic(&device, &queue, &draws, (8, 8), Tf::Rgba8Unorm, true, 1.0, false);
    assert!(!waited.load(Ordering::Relaxed));
    assert!(renderer.surfaces.is_none());
    assert!(renderer.surfaces_building.is_some());
    assert!(prepared.lock().unwrap().is_empty());

    // Capture (waiting) preparation finishes, installs, and prepares the surface renderer.
    renderer.prepare_surfaces_for_format_generic(&device, &queue, &draws, (8, 8), Tf::Rgba8Unorm, true, 1.0, true);
    assert!(waited.load(Ordering::Relaxed));
    assert!(renderer.surfaces.is_some());
    assert!(renderer.surfaces_building.is_none());
    assert_eq!(*prepared.lock().unwrap(), vec![(Some(Tf::Rgba8Unorm), true, 1.0)]);
}
