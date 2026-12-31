use std::sync::Mutex;

use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, el};

use super::host::{
    APP_WINDOW_SCENE_ROLE, AppLaunchStep, should_assign_default_scene_delegate,
    take_for_app_launch, take_for_scene_connect,
};
use super::links::dispatch_incoming_url;

struct TestGlue;

impl Glue for TestGlue {
    fn handled_elsewhere(&self) -> bool {
        false
    }
    fn install(&self) -> bool {
        true
    }
    fn remove(&self) {}
}

#[test]
fn scene_manifest_defers_pending_app_from_app_delegate_to_scene_delegate() {
    static INBOX: Inbox<String> = Inbox::new();
    INBOX.prepare(&TestGlue);

    let spec = AppSpec::new("SceneApp", (390.0, 844.0), Vec::<String>::new, |_, _| el());
    let app = App::new(spec).on_open_url(|urls, url, _| {
        urls.push(url.to_owned());
    });
    let _guard = INBOX.listen(&app, &TestGlue);

    let pending = Mutex::new(Some("app-payload"));

    // UIKit always calls `application:didFinishLaunchingWithOptions:` first. When
    // `UIApplicationSceneManifest` is present, `PENDING_APP` must remain untouched and `INBOX`
    // must NOT be settled early.
    assert_eq!(take_for_app_launch(&pending, true), AppLaunchStep::DeferToScene);
    assert_eq!(*pending.lock().unwrap(), Some("app-payload"));

    // Non-window scenes (e.g. external / CarPlay) do not steal the main window app.
    assert_eq!(take_for_scene_connect(&pending, false, false), None);
    assert_eq!(*pending.lock().unwrap(), Some("app-payload"));

    // `RuneIosSceneDelegate::scene:willConnectToSession:options:` takes `PENDING_APP`, harvests
    // `connectionOptions.URLContexts`, and settles `INBOX`.
    assert_eq!(take_for_scene_connect(&pending, true, false), Some("app-payload"));
    assert!(pending.lock().unwrap().is_none());
    assert!(dispatch_incoming_url(&INBOX, "myapp://scene-launch?code=42"));
    INBOX.settle(&TestGlue);

    // Subsequent scene connect sees `None` cleanly without panicking.
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
}

#[test]
fn legacy_launch_without_scene_manifest_consumes_pending_app_in_app_delegate() {
    let pending = Mutex::new(Some("legacy-app"));

    assert_eq!(
        take_for_app_launch(&pending, false),
        AppLaunchStep::LegacyWindow(Some("legacy-app"))
    );
    assert!(pending.lock().unwrap().is_none());
    assert_eq!(take_for_app_launch(&pending, false), AppLaunchStep::LegacyWindow(None));
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
}

#[test]
fn already_connected_scene_delegate_does_not_overwrite_window_or_steal_pending_app() {
    let pending = Mutex::new(Some("pending-app"));

    // A scene delegate that already owns a window must leave the pending slot untouched.
    assert_eq!(take_for_scene_connect(&pending, true, true), None);
    assert_eq!(*pending.lock().unwrap(), Some("pending-app"));

    // A fresh window scene can still claim the pending app once, and a third scene sees `None`.
    assert_eq!(take_for_scene_connect(&pending, true, false), Some("pending-app"));
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
    assert_eq!(take_for_scene_connect(&pending, true, true), None);
}

#[test]
fn default_scene_delegate_assigned_only_for_unconfigured_application_window_scenes() {
    // Minimal `UIApplicationSceneManifest` with no `UISceneDelegateClassName` gets
    // `RuneIosSceneDelegate` for primary application window scenes.
    assert!(should_assign_default_scene_delegate(false, Some(APP_WINDOW_SCENE_ROLE)));

    // Explicit `Info.plist` delegate class is preserved untouched.
    assert!(!should_assign_default_scene_delegate(true, Some(APP_WINDOW_SCENE_ROLE)));

    // External display, CarPlay, or missing roles do not receive `RuneIosSceneDelegate`.
    assert!(!should_assign_default_scene_delegate(
        false,
        Some("UIWindowSceneSessionRoleExternalDisplayNonInteractive")
    ));
    assert!(!should_assign_default_scene_delegate(
        false,
        Some("CPTemplateApplicationSceneSessionRoleApplication")
    ));
    assert!(!should_assign_default_scene_delegate(false, None));
}

#[test]
fn ios_auto_prewarm_gate_respects_cpu_only_env_override_and_custom_gpu() {
    use super::host::should_auto_prewarm;
    use crate::CpuFirst;

    let cases = [
        (CpuFirst::Auto, None, false, true),
        (CpuFirst::Gpu, None, false, true),
        (CpuFirst::Off, None, false, true),
        (CpuFirst::Only, None, false, false),
        (CpuFirst::Auto, Some("only"), false, false),
        (CpuFirst::Gpu, Some("only"), false, false),
        (CpuFirst::Off, Some("ONLY"), false, false),
        (CpuFirst::Only, Some("auto"), false, true),
        (CpuFirst::Only, Some("gpu"), false, true),
        (CpuFirst::Only, Some("prefer-gpu"), false, true),
        (CpuFirst::Only, Some("off"), false, true),
        (CpuFirst::Only, Some("0"), false, true),
        (CpuFirst::Only, Some("bogus"), false, false),
        (CpuFirst::Auto, Some("bogus"), false, true),
        (CpuFirst::Gpu, Some("bogus"), false, true),
        (CpuFirst::Auto, None, true, false),
        (CpuFirst::Gpu, None, true, false),
        (CpuFirst::Off, Some("0"), true, false),
        (CpuFirst::Only, Some("auto"), true, false),
        (CpuFirst::Only, Some("gpu"), true, false),
    ];
    for (mode, env, has_gpu, expected) in cases {
        assert_eq!(
            should_auto_prewarm(mode, env, has_gpu),
            expected,
            "mode={mode:?} env={env:?} has_gpu={has_gpu}"
        );
    }
}

#[test]
fn ios_auto_prewarm_is_idempotent_after_explicit_prewarm_and_skips_when_cpu_only() {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::host::should_auto_prewarm;
    use crate::CpuFirst;

    let started = OnceLock::new();
    let count = AtomicUsize::new(0);
    let trigger = || {
        started.get_or_init(|| {
            count.fetch_add(1, Ordering::SeqCst);
        });
    };

    // CPU-only launch never triggers prewarm.
    if should_auto_prewarm(CpuFirst::Only, None, false) {
        trigger();
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);

    // Explicit prewarm followed by App::run auto-prewarm invokes startup once.
    trigger();
    if should_auto_prewarm(CpuFirst::Auto, None, false) {
        trigger();
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[test]
fn ios_surface_config_propagates_frame_latency_and_wide_color_from_app_spec() {
    use super::host::IosSurfaceConfig;
    use crate::{WideColorBlend, WideColorDepth};

    let make_spec = || AppSpec::new("IosFrameLatency", (390.0, 844.0), || (), |_, _| el());

    // Unset App keeps frame_latency = None (platform default: 3 drawables).
    let default_cfg = IosSurfaceConfig::from_app(&App::new(make_spec()));
    assert_eq!(default_cfg.frame_latency, None);
    assert!(!default_cfg.wide_color);
    assert_eq!(default_cfg.wide_color_blend, WideColorBlend::Linear);
    assert_eq!(default_cfg.wide_color_depth, WideColorDepth::Float16);
    assert_eq!(default_cfg.prewarm_effects, crate::PrewarmEffects::NONE);

    // Explicit requests clamp to 1..=2 and propagate alongside wide-color settings.
    for (input, expected) in [(0, 1), (1, 1), (2, 2), (3, 2), (u32::MAX, 2)] {
        let app = App::new(make_spec())
            .frame_latency(input)
            .wide_color(true)
            .wide_color_blend(WideColorBlend::Srgb)
            .wide_color_depth(WideColorDepth::Compact);
        let cfg = IosSurfaceConfig::from_app(&app);
        assert_eq!(cfg.frame_latency, Some(expected), "input={input}");
        assert!(cfg.wide_color);
        assert_eq!(cfg.wide_color_blend, WideColorBlend::Srgb);
        assert_eq!(cfg.wide_color_depth, WideColorDepth::Compact);
    }

    let wanted = crate::PrewarmEffects::ALL.with(crate::PrewarmEffects::SECONDARY);
    let warm_cfg = IosSurfaceConfig::from_app(&App::new(make_spec()).prewarm_effects(wanted));
    assert_eq!(warm_cfg.prewarm_effects, wanted);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn ios_frame_latency_maps_to_valid_metal_drawable_count_and_surface_config() {
    use super::host::IosSurfaceConfig;
    use crate::window::{FRAME_LATENCY, effective_frame_latency, surface_config_from_caps};

    let make_spec = || AppSpec::new("IosMetalSurface", (390.0, 844.0), || (), |_, _| el());
    let metal_caps = rune_gpu::SurfaceCapabilities {
        formats: vec![rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8UnormSrgb],
        format_capabilities: vec![
            rune_gpu::SurfaceFormatCapabilities {
                format: rune_gpu::TextureFormat::Bgra8Unorm,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
            rune_gpu::SurfaceFormatCapabilities {
                format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
                color_spaces: rune_gpu::SurfaceColorSpaces::SRGB,
            },
        ],
        present_modes: vec![rune_gpu::PresentMode::Fifo],
        alpha_modes: vec![
            rune_gpu::CompositeAlphaMode::Opaque,
            rune_gpu::CompositeAlphaMode::PreMultiplied,
        ],
        usages: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
    };

    // Unset -> default latency 2 -> 3 drawables.
    let unset = IosSurfaceConfig::from_app(&App::new(make_spec()));
    assert_eq!(unset.effective_frame_latency(), 2);
    assert_eq!(unset.metal_drawable_count(), 3);

    // Every possible raw request clamps strictly to Metal's valid 2..=3 drawable range.
    for (raw, expected_latency, expected_drawables) in [
        (None, 2u32, 3usize),
        (Some(0), 1, 2),
        (Some(1), 1, 2),
        (Some(2), 2, 3),
        (Some(3), 2, 3),
        (Some(99), 2, 3),
        (Some(u32::MAX), 2, 3),
    ] {
        let resolved = effective_frame_latency(raw, true, FRAME_LATENCY, None);
        assert_eq!(resolved, expected_latency, "raw={raw:?}");
        let drawables = resolved.clamp(1, 2) as usize + 1;
        assert_eq!(drawables, expected_drawables, "raw={raw:?}");
        assert!((2..=3).contains(&drawables), "Metal only permits 2..=3 drawables");
    }

    // End-to-end App::frame_latency(1) -> IosSurfaceConfig -> wgpu::SurfaceConfiguration on Metal,
    // preserving desired_maximum_frame_latency across resize, scale/orientation, and reattach.
    let low_cfg = IosSurfaceConfig::from_app(&App::new(make_spec()).frame_latency(1));
    assert_eq!(low_cfg.effective_frame_latency(), 1);
    assert_eq!(low_cfg.metal_drawable_count(), 2);

    let mut portrait = surface_config_from_caps(
        &metal_caps,
        rune_gpu::Backend::Metal,
        (1170, 2532),
        true,
        false,
        low_cfg.wide_color,
        low_cfg.wide_color_blend,
        true,
        low_cfg.effective_frame_latency(),
    )
    .expect("iOS portrait Metal surface config");
    assert_eq!(portrait.desired_maximum_frame_latency, 1);

    // Resize / rotation mutates only dimensions on the live config.
    (portrait.width, portrait.height) = (2532, 1170);
    assert_eq!(portrait.desired_maximum_frame_latency, 1);

    // Surface reattach rebuilds from the preserved IosSurfaceConfig and keeps latency 1.
    let reattached = surface_config_from_caps(
        &metal_caps,
        rune_gpu::Backend::Metal,
        (2532, 1170),
        true,
        false,
        low_cfg.wide_color,
        low_cfg.wide_color_blend,
        true,
        low_cfg.effective_frame_latency(),
    )
    .expect("iOS reattached Metal surface config");
    assert_eq!(reattached.desired_maximum_frame_latency, 1);

    // Default (unset) iOS Metal surface keeps desired_maximum_frame_latency = 2 (3 drawables).
    let default_surface = surface_config_from_caps(
        &metal_caps,
        rune_gpu::Backend::Metal,
        (1170, 2532),
        true,
        false,
        unset.wide_color,
        unset.wide_color_blend,
        true,
        unset.effective_frame_latency(),
    )
    .expect("iOS default Metal surface config");
    assert_eq!(default_surface.desired_maximum_frame_latency, 2);
}

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
#[test]
fn scene_delegate_class_registers_once_and_supports_extension_and_forwarding() {
    use rune_objc::runtime::class_addMethod;
    use rune_objc::{AnyObject, BOOL, Class, Imp, Retained, Sel, YES, from_objc_bool, msg_send, sel};

    type ProbeFn = extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL;
    type ContinueFn = extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject, *mut AnyObject);

    extern "C-unwind" fn custom_scene_probe(_this: *mut AnyObject, _cmd: Sel) -> BOOL {
        YES
    }
    extern "C-unwind" fn noop_continue_activity(
        _this: *mut AnyObject,
        _cmd: Sel,
        _scene: *mut AnyObject,
        _activity: *mut AnyObject,
    ) {
    }

    let raw = crate::ios::scene_delegate_class();
    assert!(!raw.is_null());
    assert_eq!(raw, crate::ios::scene_delegate_class());
    assert_ne!(raw, crate::ios::app_delegate_class());

    // SAFETY: `scene_delegate_class()` returns a registered `'static` Objective-C `Class`.
    let cls: &Class = unsafe { &*raw.cast::<Class>() };
    let owned = [
        ("init", sel!(init)),
        ("window", sel!(window)),
        ("setWindow:", sel!(setWindow:)),
        ("scene:willConnectToSession:options:", sel!(scene:willConnectToSession:options:)),
        ("sceneDidDisconnect:", sel!(sceneDidDisconnect:)),
        ("sceneDidBecomeActive:", sel!(sceneDidBecomeActive:)),
        ("sceneWillResignActive:", sel!(sceneWillResignActive:)),
        ("sceneWillEnterForeground:", sel!(sceneWillEnterForeground:)),
        ("sceneDidEnterBackground:", sel!(sceneDidEnterBackground:)),
        ("scene:openURLContexts:", sel!(scene:openURLContexts:)),
        ("scene:continueUserActivity:", sel!(scene:continueUserActivity:)),
        ("dealloc", sel!(dealloc)),
    ];
    for (name, selector) in owned {
        // SAFETY: `instancesRespondToSelector:` is a standard `NSObject` class method.
        let responds: BOOL = unsafe { msg_send![cls, instancesRespondToSelector: selector] };
        assert!(from_objc_bool(responds), "missing owned selector {name}");
    }

    // SAFETY: `class_addMethod` receives a registered class and matching ABI encoding; it must
    // return `NO` and leave Rune's existing selector implementation intact.
    let replaced_owned = unsafe {
        let imp: ContinueFn = noop_continue_activity;
        class_addMethod(
            raw.cast::<Class>().cast_mut(),
            sel!(scene:continueUserActivity:),
            core::mem::transmute::<ContinueFn, Imp>(imp),
            c"v@:@@".as_ptr(),
        )
    };
    assert!(!from_objc_bool(replaced_owned));

    // SAFETY: `class_addMethod` receives a registered class, a fresh selector, and matching ABI
    // encoding (`B@:`).
    let added_custom = unsafe {
        let imp: ProbeFn = custom_scene_probe;
        class_addMethod(
            raw.cast::<Class>().cast_mut(),
            sel!(runeTestCustomSceneProbe),
            core::mem::transmute::<ProbeFn, Imp>(imp),
            c"B@:".as_ptr(),
        )
    };
    assert!(from_objc_bool(added_custom));

    // Forwarding delegates instantiate the class via `[[cls alloc] init]` and query `window`.
    // SAFETY: `cls` is a registered `NSObject` subclass implementing `init`, `window`, `dealloc`,
    // and the probe selector added above.
    unsafe {
        let alloc: *mut AnyObject = msg_send![cls, alloc];
        let init: *mut AnyObject = msg_send![alloc, init];
        let instance = Retained::from_retained(init).expect("scene delegate init");
        let window: *mut AnyObject = msg_send![&*instance, window];
        assert!(window.is_null());
        let probed: BOOL = msg_send![&*instance, runeTestCustomSceneProbe];
        assert!(from_objc_bool(probed));
    }
}
