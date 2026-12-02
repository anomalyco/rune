use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use objc2::{
    msg_send,
    rc::Retained,
    runtime::{AnyClass, AnyObject},
};

use super::LayerHost;
use crate::compose::{Compositor, Frame};
use crate::render::KIND_EFFECT;
use crate::tooling::AppSpec;
use crate::{Cx, El, col, effect};

struct MarkProbe(Arc<AtomicU32>);

impl Compositor<()> for MarkProbe {
    fn render(&mut self, f: &mut Frame<'_, ()>) {
        for (idx, inst) in f.rt.instances.iter().enumerate() {
            if inst.params[1] == KIND_EFFECT {
                self.0.store(f.rt.marks.get(idx).copied().unwrap_or(0), Ordering::Relaxed);
            }
        }
        f.draw_ui();
    }
}

/// A fresh `CAMetalLayer` and the host core made on it, or `None` without a GPU.
#[allow(clippy::type_complexity)]
fn layer_core() -> Option<(Retained<AnyObject>, super::LayerHostCore, (f32, f32), f32, crate::time::Instant)> {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    // SAFETY: `layer` is a valid retained `CAMetalLayer` the caller keeps alive past the core.
    let made = unsafe { super::LayerHostCore::from_core_animation_layer(Retained::as_ptr(&layer) as *mut std::ffi::c_void, (120.0, 80.0), 2.0) };
    let (core, size, scale, now) = made.ok()?;
    Some((layer, core, size, scale, now))
}

#[test]
fn layer_host_keeps_srgb_blending_by_default() {
    let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El { col() };
    let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
    core.configure_runtime(rt.core_mut(), now);
    assert!(rt.srgb_blend());
    assert!(core.renderer.srgb_blend());
    let format = core.surface.as_ref().expect("attached").config.format;
    assert!(!crate::window::blend_target(format, true).is_srgb(), "sRGB blending renders through an unencoded view");
    drop(core);
    drop(layer);
}

#[test]
fn layer_host_keeps_a_runtime_that_blends_linear() {
    let Some((layer, mut core, size, scale, now)) = layer_core() else { return };
    let view = |_: &(), _: &mut Cx<()>| -> El { col() };
    let mut rt = crate::Runtime::new((), view, size, crate::Env::new(true, scale));
    // As `App::srgb_blend(false)` configures a runtime before the host readies it.
    rt.set_srgb_blend(false);
    core.configure_runtime(rt.core_mut(), now);
    assert!(!rt.srgb_blend(), "the host must not switch an app's linear blending back to sRGB");
    assert!(!core.renderer.srgb_blend());
    let format = core.surface.as_ref().expect("attached").config.format;
    assert!(format.is_srgb(), "linear blending needs an sRGB-encoding surface, got {format:?}");
    assert_eq!(crate::window::blend_target(format, false), format);
    drop(core);
    drop(layer);
}

#[test]
fn layer_host_runs_compositor_with_tracked_marks() {
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let seen = Arc::new(AtomicU32::new(0));
    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0)) };
    let spec = AppSpec::new("embed-test", (120.0, 80.0), || (), view);
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host` (dropped before `layer`).
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };
    host = host.with_compositor(MarkProbe(seen.clone()));
    let out = host.frame();
    assert!(out.drew);
    assert_eq!(seen.load(Ordering::Relaxed), 42);
}

#[test]
fn layer_host_compositor_receives_instance_and_adapter() {
    use std::sync::Mutex;
    #[derive(Default)]
    struct Seen {
        has_instance: bool,
        adapter_info: Option<wgpu::AdapterInfo>,
        device_info: Option<wgpu::AdapterInfo>,
    }
    struct HostProbe(Arc<Mutex<Seen>>);
    impl Compositor<()> for HostProbe {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let mut seen = self.0.lock().unwrap();
            seen.has_instance = f.instance().is_some();
            seen.adapter_info = f.adapter().map(wgpu::Adapter::get_info);
            seen.device_info = Some(f.device.adapter_info());
            f.restore_device_callbacks();
            f.draw_ui();
        }
    }
    // SAFETY: `CAMetalLayer` is a QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe { msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new] };
    let seen = Arc::new(Mutex::new(Seen::default()));
    let view = |_: &(), _: &mut Cx<()>| -> El { col().size(120.0, 80.0) };
    let spec = AppSpec::new("embed-host-probe", (120.0, 80.0), || (), view);
    // SAFETY: `layer` is a valid retained `CAMetalLayer` owned by this test and outlives `host`.
    let host = unsafe {
        LayerHost::from_core_animation_layer(
            Retained::as_ptr(&layer) as *mut std::ffi::c_void,
            &spec,
            (),
            (120.0, 80.0),
            2.0,
            true,
            Arc::new(|| {}),
        )
    };
    let Ok(mut host) = host else { return };
    host = host.with_compositor(HostProbe(Arc::clone(&seen)));
    let out = host.frame();
    assert!(out.drew);
    let seen = seen.lock().unwrap();
    assert!(seen.has_instance, "LayerHost Frame::instance must be Some");
    assert_eq!(
        seen.adapter_info,
        seen.device_info,
        "LayerHost Frame::adapter info must match Frame::device.adapter_info()",
    );
}
