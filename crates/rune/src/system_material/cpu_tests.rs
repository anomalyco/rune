//! Clean-room tests for macOS native `El::system_material` under `CpuFirst::Only` / CPU `CALayer`
//! rendering: punch-through eligibility, `CpuPainter` transparent interior and shadow hole vs
//! opaque fallback, `MacFrames` BGRA8 upload, and (on macOS) AppKit `NSView`/`CALayer` lifecycle
//! and CPU-to-Metal handover without duplicating views.

use super::{
    CONTENT_LAYER_Z_POSITION, CpuMaterialUpdate, MAX_NATIVE_MATERIALS, Mode, SystemMaterial,
    cpu_material_update,
};
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{Color, Cx, El, Env, Runtime, el};

const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const SHADOW: Color = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.6 };

fn px_at(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

#[test]
fn cpu_material_update_covers_activation_steady_unmount_opaque_and_off() {
    for mode in [Mode::Synced, Mode::Legacy, Mode::Unsynced] {
        // First activation in a transparent window with materials triggers a native rebuild.
        assert_eq!(
            cpu_material_update(false, true, true, mode),
            CpuMaterialUpdate { active: true, rebuild: true },
            "mode={mode:?}: first activation must rebuild with native_materials = true"
        );
        // Steady state while active and still transparent needs no rebuild.
        assert_eq!(
            cpu_material_update(true, true, true, mode),
            CpuMaterialUpdate { active: true, rebuild: false },
            "mode={mode:?}: steady active frame skips rebuild"
        );
        // Unmounting all materials deactivates cleanly without rebuilding (zero material elements).
        assert_eq!(
            cpu_material_update(true, true, false, mode),
            CpuMaterialUpdate { active: false, rebuild: false },
            "mode={mode:?}: unmount deactivates without rebuild"
        );
        // Losing transparency while material elements stay mounted rebuilds to restore fallbacks.
        assert_eq!(
            cpu_material_update(true, false, true, mode),
            CpuMaterialUpdate { active: false, rebuild: true },
            "mode={mode:?}: opaque transition with mounted materials must rebuild fallback fill"
        );
        // Opaque window starting with materials stays inactive and draws fallback directly.
        assert_eq!(
            cpu_material_update(false, false, true, mode),
            CpuMaterialUpdate { active: false, rebuild: false },
            "mode={mode:?}: opaque window stays inactive"
        );
        // Transparent window with no materials stays inactive.
        assert_eq!(
            cpu_material_update(false, true, false, mode),
            CpuMaterialUpdate { active: false, rebuild: false },
            "mode={mode:?}: material-free window stays inactive"
        );
    }

    // Mode::Off never activates, and deactivates with rebuild if a material is still mounted.
    assert_eq!(
        cpu_material_update(false, true, true, Mode::Off),
        CpuMaterialUpdate { active: false, rebuild: false }
    );
    assert_eq!(
        cpu_material_update(true, true, true, Mode::Off),
        CpuMaterialUpdate { active: false, rebuild: true }
    );
    assert_eq!(
        cpu_material_update(true, true, false, Mode::Off),
        CpuMaterialUpdate { active: false, rebuild: false }
    );
    assert_eq!(CONTENT_LAYER_Z_POSITION, 1.0);
}

#[test]
fn cpu_painter_punches_transparent_glass_interior_and_restores_fallback_when_inactive() {
    #[derive(Clone, Copy)]
    struct State {
        show_glass: bool,
    }

    fn view(state: &State, _: &mut Cx<State>) -> El {
        let mut root = el().size(120.0, 100.0);
        if state.show_glass {
            root = root.child(
                el().key("glass")
                    .absolute(20.0, 20.0)
                    .size(80.0, 60.0)
                    .radius(12.0)
                    .fill(WHITE)
                    .shadow(6.0, 12.0, SHADOW)
                    .system_material(SystemMaterial::Glass)
                    .child(el().key("badge").absolute(30.0, 20.0).size(16.0, 16.0).fill(RED)),
            );
        }
        root
    }

    let mut rt = Runtime::new(State { show_glass: true }, view, (120.0, 100.0), Env::new(true, 1.0));
    rt.set_transparent(true);
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 120 * 100 * 4];

    // Step 1: initial build before native activation draws the opaque fallback fill.
    rt.frame(0.0);
    assert_eq!(rt.system_materials().len(), 1);
    let u1 = cpu_material_update(false, rt.transparent(), !rt.system_materials().is_empty(), Mode::Synced);
    assert_eq!(u1, CpuMaterialUpdate { active: true, rebuild: true });
    let scene_fallback = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (120, 100), rt.clear_color())
        .lcd(false);
    painter
        .paint(&scene_fallback, &mut Target::new(&mut buf, 120, 100))
        .expect("fallback frame paints on CPU");
    assert_eq!(
        px_at(&buf, 120, 32, 32),
        [255, 255, 255, 255],
        "before native activation, glass interior paints its white fallback fill"
    );

    // Step 2: activate native materials and rebuild (matching MacCpuFrame::before_sync_platform).
    rt.paint.set_native_materials(u1.active);
    rt.frame(0.0);
    let scene_native = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (120, 100), rt.clear_color())
        .lcd(false);
    painter
        .paint(&scene_native, &mut Target::new(&mut buf, 120, 100))
        .expect("native glass frame paints on CPU");
    // Uncovered glass interior must punch through to zero alpha so NSGlassEffectView shows through.
    assert_eq!(
        px_at(&buf, 120, 32, 32),
        [0, 0, 0, 0],
        "active native glass interior must be transparent zero alpha (no fallback fill or interior shadow)"
    );
    // Child badge on top of the glass still renders opaque red (BGRA: [0, 0, 255, 255]).
    assert_eq!(
        px_at(&buf, 120, 56, 46),
        [0, 0, 255, 255],
        "child content above native glass must paint crisply on CPU"
    );
    // Outer shadow below the glass card (y = 84, outside [20..80]) still paints non-zero alpha.
    assert!(
        px_at(&buf, 120, 60, 84)[3] > 0,
        "outer box-shadow outside the glass cutout hole must remain visible"
    );
    // Window margin far from the shadow stays fully transparent.
    assert_eq!(px_at(&buf, 120, 2, 2), [0, 0, 0, 0]);

    // Step 3: steady frame requires no rebuild.
    let u2 = cpu_material_update(true, rt.transparent(), !rt.system_materials().is_empty(), Mode::Synced);
    assert_eq!(u2, CpuMaterialUpdate { active: true, rebuild: false });

    // Step 4: switching to Mode::Off (or opaque) triggers rebuild and restores fallback fill.
    let u_off = cpu_material_update(true, rt.transparent(), !rt.system_materials().is_empty(), Mode::Off);
    assert_eq!(u_off, CpuMaterialUpdate { active: false, rebuild: true });
    rt.paint.set_native_materials(u_off.active);
    rt.frame(0.0);
    let scene_restored = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (120, 100), rt.clear_color())
        .lcd(false);
    painter
        .paint(&scene_restored, &mut Target::new(&mut buf, 120, 100))
        .expect("fallback-restored frame paints on CPU");
    assert_eq!(
        px_at(&buf, 120, 32, 32),
        [255, 255, 255, 255],
        "disabling native materials restores the flat fallback fill"
    );

    // Step 5: unmounting the glass element while active deactivates cleanly without rebuild.
    rt.paint.set_native_materials(true);
    rt.update(|s, tx| {
        s.show_glass = false;
        tx.instant();
    });
    rt.frame(0.016);
    assert!(rt.system_materials().is_empty());
    let u_unmount = cpu_material_update(true, rt.transparent(), !rt.system_materials().is_empty(), Mode::Synced);
    assert_eq!(u_unmount, CpuMaterialUpdate { active: false, rebuild: false });
}

#[test]
fn cpu_painter_overflow_material_past_cap_keeps_fallback_while_native_slots_punch_through() {
    fn many(_: &(), _: &mut Cx<()>) -> El {
        el().size(160.0, 40.0).children((0..=MAX_NATIVE_MATERIALS).map(|k| {
            el().key(format!("m-{k}"))
                .absolute(k as f32 * 28.0 + 4.0, 6.0)
                .size(20.0, 20.0)
                .fill(WHITE)
                .system_material(SystemMaterial::Glass)
        }))
    }

    let mut rt = Runtime::new((), many, (160.0, 40.0), Env::new(true, 1.0));
    rt.set_transparent(true);
    rt.paint.set_native_materials(true);
    rt.frame(0.0);
    assert_eq!(rt.system_materials().len(), MAX_NATIVE_MATERIALS);

    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 160 * 40 * 4];
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (160, 40), rt.clear_color())
        .lcd(false);
    painter.paint(&scene, &mut Target::new(&mut buf, 160, 40)).expect("paint overflow");

    // First MAX_NATIVE_MATERIALS cards punch through to zero alpha.
    for k in 0..MAX_NATIVE_MATERIALS {
        let cx = (k as u32) * 28 + 14;
        assert_eq!(px_at(&buf, 160, cx, 16), [0, 0, 0, 0], "slot {k} must punch through");
    }
    // Overflow card past the cap keeps its opaque fallback fill.
    let overflow_x = (MAX_NATIVE_MATERIALS as u32) * 28 + 14;
    assert_eq!(
        px_at(&buf, 160, overflow_x, 16),
        [255, 255, 255, 255],
        "overflow element past max_native_materials must draw its fallback fill"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_cpu_frames_uploads_premultiplied_transparent_glass_punch_through() {
    use crate::ResizeAnchor;
    use crate::platform::cpu_frames::Put;
    use crate::platform::cpu_frames::macos::{FrameUpload, LayerSink, MacFrames, bitmap_info_bits};

    struct CaptureSink {
        uploads: Vec<(Vec<u8>, u32, bool)>,
    }

    impl LayerSink for CaptureSink {
        fn set_scale(&mut self, _: f64) {}
        fn set_anchor(&mut self, _: ResizeAnchor) {}
        fn set_alpha(&mut self, _: bool) {}
        fn present(&mut self, upload: FrameUpload<'_>) -> bool {
            self.uploads.push((upload.bytes.to_vec(), upload.bitmap_info, upload.alpha));
            true
        }
        fn teardown(&mut self) {}
    }

    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(64.0, 48.0).child(
            el().absolute(8.0, 8.0)
                .size(48.0, 32.0)
                .radius(10.0)
                .fill(WHITE)
                .system_material(SystemMaterial::Glass),
        )
    }

    let mut rt = Runtime::new((), view, (64.0, 48.0), Env::new(true, 1.0));
    rt.set_transparent(true);
    rt.paint.set_native_materials(true);
    rt.frame(0.0);

    let mut frames = MacFrames::with_sink(CaptureSink { uploads: Vec::new() }, true, 2.0, ResizeAnchor::TopLeft);
    let mut painter = CpuPainter::new(1);
    let canvas = frames.begin((64, 48)).expect("64x48 buffer");
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 48), rt.clear_color())
        .lcd(false);
    painter
        .paint(&scene, &mut Target::with_stride(canvas.bytes, 64, 48, canvas.stride))
        .expect("paint transparent glass frame");
    assert!(frames.present(Put::All));

    assert_eq!(frames.sink().uploads.len(), 1);
    let (bytes, bitmap_info, alpha) = &frames.sink().uploads[0];
    assert!(*alpha);
    assert_eq!(*bitmap_info, bitmap_info_bits(true));
    assert_eq!(px_at(bytes, 64, 32, 24), [0, 0, 0, 0], "uploaded CGImage bytes must punch through");
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_live {
    use rune_motion::NodeId;
    use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, NO, Retained, YES, lookup_class, msg_send};

    use super::super::macos::Materials;
    use super::super::{CONTENT_LAYER_Z_POSITION, MaterialDraw, MaterialParams, Mode, SystemMaterial};

    fn make_offwindow_view_and_cpu_layer() -> (Retained<AnyObject>, Retained<AnyObject>) {
        let ns_view = lookup_class(c"NSView").expect("AppKit NSView");
        // SAFETY: creates an off-window NSView in memory without any NSWindow or Metal.
        let view: Retained<AnyObject> = unsafe {
            let alloc: *mut AnyObject = msg_send![ns_view, alloc];
            let raw: *mut AnyObject = msg_send![
                alloc,
                initWithFrame: CGRect {
                    origin: CGPoint { x: 0.0, y: 0.0 },
                    size: CGSize { width: 200.0, height: 120.0 },
                }
            ];
            let view = Retained::from_retained(raw).expect("NSView init");
            let (): () = msg_send![&view, setWantsLayer: YES];
            view
        };
        let ca_layer = lookup_class(c"CALayer").expect("QuartzCore CALayer");
        // SAFETY: allocates a plain CALayer without Metal and attaches it to `view`'s root layer.
        let cpu_layer: Retained<AnyObject> = unsafe {
            let raw: *mut AnyObject = msg_send![ca_layer, new];
            let layer = Retained::from_retained(raw).expect("CALayer new");
            let root: *mut AnyObject = msg_send![&view, layer];
            let root = root.as_ref().expect("content view backing layer");
            let (): () = msg_send![&layer, setOpaque: NO];
            let (): () = msg_send![&layer, setZPosition: CONTENT_LAYER_Z_POSITION];
            let (): () = msg_send![root, addSublayer: layer.as_ptr()];
            layer
        };
        (view, cpu_layer)
    }

    fn subviews_count(view: &AnyObject) -> usize {
        // SAFETY: `view` is a live `NSView`; `subviews` returns an `NSArray`.
        unsafe {
            let subviews: *mut AnyObject = msg_send![view, subviews];
            subviews.as_ref().map_or(0, |a| msg_send![a, count])
        }
    }

    fn draw_of(id: u64, material: SystemMaterial, rect: [f32; 4], radius: f32, opacity: f32) -> MaterialDraw {
        MaterialDraw {
            id: NodeId(id),
            material,
            rect,
            radius,
            continuous: true,
            opacity,
            params: MaterialParams::new(),
        }
    }

    #[test]
    fn macos_cpu_materials_attach_update_hide_and_handover_to_metal_without_duplicates() {
        crate::testing::on_main();
    }

    // TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
    fn macos_cpu_materials_attach_update_hide_and_handover_to_metal_without_duplicates_body(
        _mtm: objc2::MainThreadMarker,
    ) {
        let (view, cpu_layer) = make_offwindow_view_and_cpu_layer();
        let mut materials = Materials::new_with_mode(Mode::Synced);

        // 1. Opaque window refuses native materials without attaching a host view.
        assert!(!materials.update_cpu_for_view(false, true, &view, &cpu_layer));
        assert!(!materials.native());
        assert!(materials.host_view().is_none());
        assert_eq!(subviews_count(&view), 0);

        // 2. Transparent window activates on CPU with zero Metal involvement.
        assert!(materials.update_cpu_for_view(true, true, &view, &cpu_layer));
        assert!(materials.native());
        assert!(!materials.has_metal());
        assert!(std::ptr::eq(
            materials.content_layer().expect("cpu layer bound"),
            &*cpu_layer
        ));

        let d1 = [draw_of(1, SystemMaterial::Glass, [20.0, 40.0, 160.0, 80.0], 24.0, 1.0)];
        let presented = materials.present(&d1, 2.0, || true);
        assert!(presented);
        assert_eq!(subviews_count(&view), 1, "one RuneMaterialHost subview attached");
        assert_eq!(materials.slot_count(), 1);
        assert_eq!(materials.shown_slot_count(), 1);
        let host_ptr = materials.host_view().expect("host view") as *const AnyObject as usize;
        let host_live = materials.host_view().expect("host view");

        // Verify z-ordering (CPU CALayer above RuneMaterialHost) and slot geometry/radius/alpha.
        // SAFETY: reads properties from live AppKit views and CALayers on the main thread.
        unsafe {
            let cpu_z: f64 = msg_send![&*cpu_layer, zPosition];
            let host_layer: *mut AnyObject = msg_send![host_live, layer];
            let host_z: f64 = msg_send![host_layer.as_ref().expect("host layer"), zPosition];
            assert_eq!(cpu_z, CONTENT_LAYER_Z_POSITION);
            assert!(cpu_z > host_z, "CPU CALayer ({cpu_z}) must composite above material host ({host_z})");

            let slot = materials.slot_view(0).expect("slot 0");
            let frame: CGRect = msg_send![slot, frame];
            assert_eq!(
                (frame.origin.x, frame.origin.y, frame.size.width, frame.size.height),
                (10.0, 20.0, 80.0, 40.0)
            );
            let alpha: f64 = msg_send![slot, alphaValue];
            assert!((alpha - 1.0).abs() < 1e-6);
            let radius: f64 = if materials.slot_is_glass(0) == Some(true) {
                msg_send![slot, cornerRadius]
            } else {
                let layer: *mut AnyObject = msg_send![slot, layer];
                msg_send![layer.as_ref().expect("slot layer"), cornerRadius]
            };
            assert!((radius - 12.0).abs() < 1e-6);
        }

        // 3. Steady frame skips rebuild; updating geometry, radius, and opacity reuses the same slot.
        assert!(!materials.update_cpu_for_view(true, true, &view, &cpu_layer));
        let d2 = [draw_of(1, SystemMaterial::Glass, [40.0, 60.0, 200.0, 100.0], 32.0, 0.75)];
        assert!(materials.present(&d2, 2.0, || true));
        assert_eq!(materials.slot_count(), 1, "geometry/radius/opacity update must reuse existing slot");
        assert_eq!(materials.shown_slot_count(), 1);
        // SAFETY: reads updated NSView frame and alphaValue.
        unsafe {
            let slot = materials.slot_view(0).expect("slot 0");
            let frame: CGRect = msg_send![slot, frame];
            assert_eq!(
                (frame.origin.x, frame.origin.y, frame.size.width, frame.size.height),
                (20.0, 30.0, 100.0, 50.0)
            );
            let alpha: f64 = msg_send![slot, alphaValue];
            assert!((alpha - 0.75).abs() < 1e-6);
        }

        // 4. Switching variant (Glass -> Sidebar) updates cleanly with 1 shown slot.
        let d_sidebar = [draw_of(1, SystemMaterial::Sidebar, [0.0, 0.0, 120.0, 240.0], 16.0, 1.0)];
        assert!(materials.present(&d_sidebar, 2.0, || true));
        assert_eq!(materials.shown_slot_count(), 1);

        // 5. Unmount hides all shown slots without destroying the host view.
        assert!(!materials.update_cpu_for_view(true, false, &view, &cpu_layer));
        assert!(!materials.native());
        assert!(materials.present(&[], 2.0, || true));
        assert_eq!(materials.shown_slot_count(), 0);
        // SAFETY: hidden slot stays at zero alpha.
        unsafe {
            let slot = materials.slot_view(0).expect("retained spare slot");
            let alpha: f64 = msg_send![slot, alphaValue];
            assert_eq!(alpha, 0.0);
        }

        // 6. Re-activate on CPU, then hand over to a CAMetalLayer: host and slot are reused with
        // zero duplicate views and CAMetalLayer is ordered above RuneMaterialHost at zPosition 1.0.
        assert!(materials.update_cpu_for_view(true, true, &view, &cpu_layer));
        assert!(materials.present(&d1, 2.0, || true));
        assert_eq!(materials.shown_slot_count(), 1);

        let metal_cls = lookup_class(c"CAMetalLayer").expect("QuartzCore CAMetalLayer");
        // SAFETY: allocates a bare off-screen CAMetalLayer (no MTLDevice or wgpu::Surface).
        let metal_layer: Retained<AnyObject> = unsafe {
            let raw: *mut AnyObject = msg_send![metal_cls, new];
            Retained::from_retained(raw).expect("CAMetalLayer new")
        };
        assert!(
            materials.attach_metal_layer_for_test(&view, &metal_layer),
            "handover from CPU CALayer to CAMetalLayer must report new attachment"
        );
        assert!(
            !materials.attach_metal_layer_for_test(&view, &metal_layer),
            "re-attaching the same CAMetalLayer must be idempotent"
        );
        assert!(materials.has_metal());
        assert!(std::ptr::eq(
            materials.content_layer().expect("metal layer bound"),
            &*metal_layer
        ));
        assert_eq!(
            materials.host_view().expect("host view") as *const AnyObject as usize,
            host_ptr,
            "handover must reuse existing RuneMaterialHost without duplicating it"
        );
        assert_eq!(subviews_count(&view), 1, "handover must not duplicate host subviews");
        assert_eq!(materials.shown_slot_count(), 1, "handover keeps existing shown material view");
        // SAFETY: checks `metal_layer` was inserted into `view`'s root layer at zPosition 1.0.
        unsafe {
            let root: *mut AnyObject = msg_send![&*view, layer];
            let superlayer: *const AnyObject = msg_send![&*metal_layer, superlayer];
            assert_eq!(superlayer, root.cast_const());
            let mz: f64 = msg_send![&*metal_layer, zPosition];
            assert_eq!(mz, CONTENT_LAYER_Z_POSITION);
        }

        // 7. Dropping Materials removes RuneMaterialHost from the view.
        drop(materials);
        assert_eq!(subviews_count(&view), 0, "dropping Materials removes RuneMaterialHost");
    }

    #[test]
    fn macos_cpu_materials_respects_mode_off() {
        crate::testing::on_main();
    }

    // TODO(rune-objc): drop `MainThreadMarker` once `crate::testing` migrates.
    fn macos_cpu_materials_respects_mode_off_body(_mtm: objc2::MainThreadMarker) {
        let (view, cpu_layer) = make_offwindow_view_and_cpu_layer();
        let mut materials = Materials::new_with_mode(Mode::Off);
        assert!(!materials.update_cpu_for_view(true, true, &view, &cpu_layer));
        assert!(!materials.native());
        assert!(materials.host_view().is_none());
        assert_eq!(subviews_count(&view), 0);
    }

    crate::testing::register_main_thread_tests! {
        macos_cpu_materials_attach_update_hide_and_handover_to_metal_without_duplicates
            => macos_cpu_materials_attach_update_hide_and_handover_to_metal_without_duplicates_body,
        macos_cpu_materials_respects_mode_off
            => macos_cpu_materials_respects_mode_off_body,
    }
}
