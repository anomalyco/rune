use crate::CpuFirst;

use crate::platform::target_hooks::AndroidRenderPolicy;
use crate::windows::{AnyWindowSpec, WindowSpec};
use crate::{App, AppSpec, GpuLossPolicy, el};

use super::{
    AndroidRenderMode, AttachBackend, GpuFailureAction, MAX_RENDER_ERROR_BYTES,
    RenderFallbackState, flatten_and_resolve_android_render_mode, format_terminal_error,
    resolve_android_render_mode, resolve_android_render_mode_for_specs,
    resolve_android_render_policy,
};

#[test]
fn resolve_mode_follows_cpu_first_and_feature_gates() {
    use AndroidRenderMode::{GpuOnly, OpenOnCpu, VulkanThenCpu};

    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, None, true, false, false, false),
        VulkanThenCpu
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Gpu, None, true, false, false, false),
        VulkanThenCpu
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Only, None, true, false, false, false),
        OpenOnCpu
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Off, None, true, false, false, false),
        GpuOnly
    );

    // Environment overrides take precedence over builder value.
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, Some("only"), true, false, false, false),
        OpenOnCpu
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, Some("off"), true, false, false, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, Some("0"), true, false, false, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Off, Some("auto"), true, false, false, false),
        VulkanThenCpu
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Off, Some("gpu"), true, false, false, false),
        VulkanThenCpu
    );

    // Disabling `cpu-boot` or supplying an explicit GPU forces GPU-only.
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, None, false, false, false, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Only, None, false, false, false, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, None, true, true, false, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Only, None, true, true, false, false),
        GpuOnly
    );

    // Pinned adapter or `GpuLossPolicy::Terminal` forbids automatic fallback, while `Only` stays CPU.
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Auto, None, true, false, true, false),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Gpu, None, true, false, false, true),
        GpuOnly
    );
    assert_eq!(
        resolve_android_render_mode(CpuFirst::Only, None, true, false, true, true),
        OpenOnCpu
    );
}

#[test]
fn vulkan_then_cpu_falls_back_once_and_stays_on_cpu_across_surfaces() {
    let mut state = RenderFallbackState::new(AndroidRenderMode::VulkanThenCpu);
    assert_eq!(state.attach_backend(), AttachBackend::Gpu);
    assert!(!state.is_failed());
    assert!(!state.is_vulkan_failed());

    let action = state.on_gpu_failure("vkCreateGraphicsPipelines failed: Result(5)".into());
    assert_eq!(
        action,
        GpuFailureAction::FallbackToCpu("vkCreateGraphicsPipelines failed: Result(5)".into())
    );
    assert!(state.is_vulkan_failed());
    assert!(!state.is_failed());
    assert_eq!(state.attach_backend(), AttachBackend::Cpu);
    assert!(state.take_cpu_fallback_report());
    assert!(!state.take_cpu_fallback_report());

    // Subsequent surfaces stay on CPU without retrying the broken Vulkan driver.
    state.on_surface_destroyed();
    state.on_surface_created();
    assert!(state.is_vulkan_failed());
    assert_eq!(state.attach_backend(), AttachBackend::Cpu);
}

#[test]
fn gpu_only_latches_once_and_resists_surface_recreation_storm() {
    let mut state = RenderFallbackState::new(AndroidRenderMode::GpuOnly);
    assert_eq!(state.attach_backend(), AttachBackend::Gpu);

    let first = state.on_gpu_failure("vkCreateGraphicsPipelines failed: Result(5)".into());
    assert_eq!(
        first,
        GpuFailureAction::Latched {
            newly_latched: true,
            message: "vkCreateGraphicsPipelines failed: Result(5)".into(),
        }
    );
    assert!(state.is_failed());
    assert_eq!(state.attach_backend(), AttachBackend::SkipFailed);
    assert!(state.has_pending_view_notification());
    assert_eq!(
        state.take_view_notification(),
        Some("vkCreateGraphicsPipelines failed: Result(5)")
    );
    assert_eq!(state.take_view_notification(), None);

    // Repeated GPU failure does not re-latch or re-notify.
    let second = state.on_gpu_failure("another error".into());
    assert_eq!(
        second,
        GpuFailureAction::Latched {
            newly_latched: false,
            message: "vkCreateGraphicsPipelines failed: Result(5)".into(),
        }
    );
    assert!(!state.has_pending_view_notification());

    // Even after a brand-new surface, GPU-only does not retry the broken Vulkan device.
    state.on_surface_destroyed();
    state.on_surface_created();
    assert!(state.is_failed());
    assert_eq!(state.attach_backend(), AttachBackend::SkipFailed);

    // Config-change reattach re-arms notification so the recreated RuneView shows the error.
    state.reset_view_notification();
    assert!(state.has_pending_view_notification());
    assert_eq!(
        state.take_view_notification(),
        Some("vkCreateGraphicsPipelines failed: Result(5)")
    );
}

#[test]
fn cpu_fallback_failure_latches_on_same_surface_and_resets_only_after_real_destroy() {
    let mut state = RenderFallbackState::new(AndroidRenderMode::VulkanThenCpu);
    assert!(matches!(
        state.on_gpu_failure("pipeline rejected".into()),
        GpuFailureAction::FallbackToCpu(_)
    ));

    let latch = state.on_cpu_failure("ANativeWindow_lock failed with status -22".into());
    assert!(latch.newly_latched);
    assert_eq!(
        latch.message,
        "pipeline rejected; CPU fallback failed: ANativeWindow_lock failed with status -22"
    );
    assert!(state.is_failed());
    assert_eq!(state.attach_backend(), AttachBackend::SkipFailed);
    assert_eq!(state.terminal_error(), Some(latch.message.as_str()));

    // Duplicate attach retry on the SAME failed Surface (e.g. surfaceChanged/onResume) does NOT reset.
    state.on_surface_created();
    assert!(state.is_failed());
    assert_eq!(state.attach_backend(), AttachBackend::SkipFailed);

    // Repeated CPU error does not re-latch.
    let dup = state.on_cpu_failure("second lock failure".into());
    assert!(!dup.newly_latched);
    assert_eq!(dup.message, latch.message);

    // After a real surfaceDestroyed, a fresh Surface resets only the CPU error and skips Vulkan.
    state.on_surface_destroyed();
    state.on_surface_created();
    assert!(!state.is_failed());
    assert!(state.is_vulkan_failed());
    assert_eq!(state.attach_backend(), AttachBackend::Cpu);
}

#[test]
fn open_on_cpu_reports_cpu_error_without_vulkan_prefix() {
    let mut state = RenderFallbackState::default();
    state.set_mode(AndroidRenderMode::OpenOnCpu);
    assert_eq!(state.attach_backend(), AttachBackend::Cpu);
    let latch = state.on_cpu_failure("ANativeWindow_lock failed with status -12".into());
    assert!(latch.newly_latched);
    assert_eq!(latch.message, "ANativeWindow_lock failed with status -12");
}

#[test]
fn format_terminal_error_trims_defaults_and_truncates_on_utf8_boundary() {
    assert_eq!(format_terminal_error("   "), "graphics rendering failed");
    assert_eq!(format_terminal_error("  boom \n"), "boom");
    let wide = "é".repeat(MAX_RENDER_ERROR_BYTES);
    let formatted = format_terminal_error(&wide);
    assert!(formatted.len() <= MAX_RENDER_ERROR_BYTES);
    assert!(formatted.ends_with("..."));
    assert!(formatted.is_char_boundary(formatted.len()));
}

#[test]
fn kotlin_and_jni_wire_on_render_error_outside_host_borrow_with_plain_text() {
    let view_src = include_str!("../../../../android/src/main/java/dev/rune/RuneView.kt");
    let activity_src = include_str!("../../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let host_mod_src = include_str!("../host/mod.rs");
    let host_emit_src = include_str!("../host/emit.rs");
    let host_err_src = include_str!("../host/render_error.rs");

    assert!(view_src.contains("var onRenderError: ((String) -> Unit)? = null"));
    assert!(view_src.contains("fun onRenderErrorReported(message: String)"));
    assert!(view_src.contains("mainHandler.post { onRenderErrorReported(message) }"));

    assert!(activity_src.contains("runeView.onRenderErrorInternal = {"));
    assert!(activity_src.contains("textView.text ="));
    assert!(!activity_src.contains("Html.fromHtml"));
    assert!(
        activity_src
            .matches("runeView.onRenderError = null")
            .count()
            >= 2
    );
    assert!(
        activity_src
            .matches("runeView.onRenderErrorInternal = null")
            .count()
            >= 2
    );

    assert!(host_err_src.contains(r#"c"onRenderErrorReported", c"(Ljava/lang/String;)V""#));
    assert!(host_mod_src.contains("render_error::lookup_method(env, cls)"));
    assert!(host_mod_src.contains("self.stack.render_fallback.reset_view_notification()"));

    let host_borrow_end = host_emit_src
        .find("    if let Some(sync) = pending_exclude_from_capture")
        .expect("end of HOST.with borrow in host/emit.rs");
    let invoke_pos = host_emit_src
        .find("super::render_error::invoke_render_error(env, pending_render_error)")
        .expect("invoke_render_error call in host/emit.rs");
    assert!(
        invoke_pos > host_borrow_end,
        "onRenderErrorReported() MUST run strictly AFTER releasing the HOST RefCell borrow",
    );
}

#[test]
fn resolve_policy_and_specs_preserve_builder_mode_explicit_gpu_and_terminal_loss() {
    use AndroidRenderMode::{GpuOnly, OpenOnCpu, VulkanThenCpu};

    let make_spec = || AppSpec::new("Test", (360.0, 640.0), || (), |_, _| el());
    let win = |key: &str, mode: CpuFirst| -> AnyWindowSpec {
        WindowSpec::new(key, make_spec()).cpu_first(mode).into()
    };

    let from_only = AndroidRenderPolicy::from_app(&App::new(make_spec()).cpu_first(CpuFirst::Only));
    let from_off = AndroidRenderPolicy::from_app(&App::new(make_spec()).cpu_first(CpuFirst::Off));
    let from_term = AndroidRenderPolicy::from_app(
        &App::new(make_spec()).gpu_loss_policy(GpuLossPolicy::Terminal),
    );
    let from_default = AndroidRenderPolicy::from_app(&App::new(make_spec()));
    let explicit_gpu = AndroidRenderPolicy {
        cpu_first: CpuFirst::Only,
        has_explicit_gpu: true,
        gpu_loss_policy: GpuLossPolicy::Recover,
    };

    assert_eq!(from_default, AndroidRenderPolicy::default());
    assert_eq!(resolve_android_render_policy(from_default, None, true, false), VulkanThenCpu);
    assert_eq!(resolve_android_render_policy(from_only, None, true, false), OpenOnCpu);
    assert_eq!(resolve_android_render_policy(from_off, None, true, false), GpuOnly);
    assert_eq!(resolve_android_render_policy(from_term, None, true, false), GpuOnly);
    assert_eq!(resolve_android_render_policy(explicit_gpu, None, true, false), GpuOnly);
    assert_eq!(resolve_android_render_policy(from_default, None, true, true), GpuOnly);
    assert_eq!(resolve_android_render_policy(from_only, None, false, false), GpuOnly);
    assert_eq!(resolve_android_render_policy(from_only, Some("off"), true, false), GpuOnly);

    // `WindowSpec::from_app` (used by `android_try_run`) and `run_windows` preserve policy.
    let from_app_only: AnyWindowSpec =
        WindowSpec::from_app("main", App::new(make_spec()).cpu_first(CpuFirst::Only)).into();
    let from_app_term: AnyWindowSpec = WindowSpec::from_app(
        "main",
        App::new(make_spec()).gpu_loss_policy(GpuLossPolicy::Terminal),
    )
    .into();
    let win_term: AnyWindowSpec = WindowSpec::new("term", make_spec())
        .gpu_loss_policy(GpuLossPolicy::Terminal)
        .into();

    assert_eq!(resolve_android_render_mode_for_specs(&[], None, true, false), VulkanThenCpu);
    assert_eq!(
        resolve_android_render_mode_for_specs(&[from_app_only], None, true, false),
        OpenOnCpu,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(&[from_app_term], None, true, false),
        GpuOnly,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(
            &[win("a", CpuFirst::Only), win("b", CpuFirst::Only)],
            None,
            true,
            false,
        ),
        OpenOnCpu,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(
            &[win("a", CpuFirst::Only), win("b", CpuFirst::Auto)],
            None,
            true,
            false,
        ),
        VulkanThenCpu,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(
            &[win("a", CpuFirst::Only), win("b", CpuFirst::Off)],
            None,
            true,
            false,
        ),
        GpuOnly,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(
            &[win("a", CpuFirst::Auto), win_term],
            None,
            true,
            false,
        ),
        GpuOnly,
    );
    assert_eq!(
        resolve_android_render_mode_for_specs(&[win("a", CpuFirst::Off)], Some("only"), true, false),
        OpenOnCpu,
    );
}

#[test]
fn nested_app_window_specs_resolve_strictest_mode_across_complete_tree() {
    use AndroidRenderMode::{GpuOnly, OpenOnCpu, VulkanThenCpu};
    use GpuLossPolicy::{Recover, Terminal};

    let make_spec = || AppSpec::new("Test", (360.0, 640.0), || (), |_, _| el());
    let make_app = |cpu: CpuFirst, loss: GpuLossPolicy| {
        App::new(make_spec()).cpu_first(cpu).gpu_loss_policy(loss)
    };
    let resolve_pair = |parent_cpu: CpuFirst,
                        parent_loss: GpuLossPolicy,
                        child_cpu: CpuFirst,
                        child_loss: GpuLossPolicy,
                        forward_policy: bool| {
        let mut parent = make_app(parent_cpu, parent_loss);
        let _ = parent.window(WindowSpec::from_app("child", make_app(child_cpu, child_loss)));
        let policy = forward_policy.then(|| AndroidRenderPolicy::from_app(&parent));
        let (flat, mode) = flatten_and_resolve_android_render_mode(
            vec![WindowSpec::from_app("main", parent).into()],
            policy,
            None,
            true,
            false,
        );
        let keys: Vec<&str> = flat.iter().map(AnyWindowSpec::key).collect();
        assert_eq!(keys, ["main", "child"]);
        mode
    };

    for forward_policy in [false, true] {
        // Auto parent + Off/Terminal child -> GpuOnly, and vice versa.
        assert_eq!(resolve_pair(CpuFirst::Auto, Recover, CpuFirst::Off, Recover, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Auto, Recover, CpuFirst::Auto, Terminal, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Off, Recover, CpuFirst::Auto, Recover, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Auto, Terminal, CpuFirst::Auto, Recover, forward_policy), GpuOnly);

        // Only parent + Off/Terminal child -> GpuOnly, and vice versa.
        assert_eq!(resolve_pair(CpuFirst::Only, Recover, CpuFirst::Off, Recover, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Only, Recover, CpuFirst::Auto, Terminal, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Off, Recover, CpuFirst::Only, Recover, forward_policy), GpuOnly);
        assert_eq!(resolve_pair(CpuFirst::Auto, Terminal, CpuFirst::Only, Recover, forward_policy), GpuOnly);

        // VulkanThenCpu dominates OpenOnCpu in both directions; OpenOnCpu requires every window.
        assert_eq!(resolve_pair(CpuFirst::Only, Recover, CpuFirst::Auto, Recover, forward_policy), VulkanThenCpu);
        assert_eq!(resolve_pair(CpuFirst::Auto, Recover, CpuFirst::Only, Recover, forward_policy), VulkanThenCpu);
        assert_eq!(resolve_pair(CpuFirst::Only, Recover, CpuFirst::Only, Recover, forward_policy), OpenOnCpu);
    }

    // Multi-level descendants are flattened depth-first and folded into the shared mode.
    for (grand_cpu, grand_loss, expected) in [
        (CpuFirst::Only, Recover, OpenOnCpu),
        (CpuFirst::Auto, Recover, VulkanThenCpu),
        (CpuFirst::Off, Recover, GpuOnly),
        (CpuFirst::Auto, Terminal, GpuOnly),
    ] {
        let mut parent = make_app(CpuFirst::Only, Recover);
        let mut child = make_app(CpuFirst::Only, Recover);
        let _ = child.window(WindowSpec::from_app("grandchild", make_app(grand_cpu, grand_loss)));
        let _ = parent.window(WindowSpec::from_app("child", child));
        let (flat, mode) = flatten_and_resolve_android_render_mode(
            vec![WindowSpec::from_app("main", parent).into()],
            None,
            None,
            true,
            false,
        );
        let keys: Vec<&str> = flat.iter().map(AnyWindowSpec::key).collect();
        assert_eq!(keys, ["main", "child", "grandchild"]);
        assert_eq!(mode, expected);
    }

    // Multiple top-level roots: a stricter child nested under a later root still yields GpuOnly.
    let mut second = make_app(CpuFirst::Auto, Recover);
    let _ = second.window(WindowSpec::from_app("nested-off", make_app(CpuFirst::Off, Recover)));
    let (flat, mode) = flatten_and_resolve_android_render_mode(
        vec![
            WindowSpec::from_app("first", make_app(CpuFirst::Only, Recover)).into(),
            WindowSpec::from_app("second", second).into(),
        ],
        None,
        None,
        true,
        false,
    );
    let keys: Vec<&str> = flat.iter().map(AnyWindowSpec::key).collect();
    assert_eq!(keys, ["first", "second", "nested-off"]);
    assert_eq!(mode, GpuOnly);

    // Explicit env override, forwarded stricter policy, and empty-specs edge cases.
    let mut env_parent = make_app(CpuFirst::Auto, Recover);
    let _ = env_parent.window(WindowSpec::from_app("child", make_app(CpuFirst::Off, Recover)));
    let (_, env_mode) = flatten_and_resolve_android_render_mode(
        vec![WindowSpec::from_app("main", env_parent).into()],
        None,
        Some("only"),
        true,
        false,
    );
    assert_eq!(env_mode, OpenOnCpu);

    let explicit_gpu = AndroidRenderPolicy {
        cpu_first: CpuFirst::Only,
        has_explicit_gpu: true,
        gpu_loss_policy: Recover,
    };
    let (_, gpu_mode) = flatten_and_resolve_android_render_mode(
        vec![WindowSpec::from_app("main", make_app(CpuFirst::Only, Recover)).into()],
        Some(explicit_gpu),
        None,
        true,
        false,
    );
    assert_eq!(gpu_mode, GpuOnly);

    let from_only = AndroidRenderPolicy::from_app(&make_app(CpuFirst::Only, Recover));
    assert_eq!(
        flatten_and_resolve_android_render_mode(vec![], Some(from_only), None, true, false).1,
        OpenOnCpu,
    );
    assert_eq!(
        flatten_and_resolve_android_render_mode(vec![], None, None, true, false).1,
        VulkanThenCpu,
    );
}

#[test]
fn host_run_windows_fallback_capture_exclusion_and_draw_order_are_guarded() {
    let host_mod_src = include_str!("../host/mod.rs");
    let host_emit_src = include_str!("../host/emit.rs");
    let host_err_src = include_str!("../host/render_error.rs");
    let stack_src = include_str!("../stack.rs");
    let stack_err_src = include_str!("render_error.rs");
    let cpu_native_src = include_str!("../surface/cpu/native.rs");

    // 1. `host::run` and `host::run_windows` flatten and resolve the full initial window tree
    //    (plus forwarded `render_policy`) before prewarming/installing, never `default_render_mode()`.
    let run_start = host_mod_src.find("pub(crate) fn run<S: 'static>(").expect("run");
    let rw_start = host_mod_src.find("pub(crate) fn run_windows(").expect("run_windows");
    let rw_end = host_mod_src[rw_start..]
        .find("static NOTIFY_OPENED")
        .expect("run_windows end");
    let run_slice = &host_mod_src[run_start..rw_start];
    let rw_slice = &host_mod_src[rw_start..rw_start + rw_end];
    assert!(run_slice.contains("render_error::resolve_render_mode_for_initial_specs("));
    assert!(rw_slice.contains("render_policy: Option<crate::platform::target_hooks::AndroidRenderPolicy>"));
    let resolve_pos = rw_slice
        .find("render_error::resolve_render_mode_for_initial_specs(specs, render_policy)")
        .expect("resolve_render_mode_for_initial_specs call");
    let prewarm_pos = rw_slice
        .find("should_auto_prewarm_specs(&specs, cached_cpu_first_env())")
        .expect("should_auto_prewarm_specs call");
    let install_pos = rw_slice
        .find("install_initial_specs(specs, render_mode)")
        .expect("install_initial_specs call");
    assert!(resolve_pos < prewarm_pos && prewarm_pos < install_pos);
    assert!(!rw_slice.contains("default_render_mode()"));

    // 2. `handle_gpu_draw_error` rechecks capture exclusion after `stack.pump()` before CPU draw,
    //    and `host/emit.rs` syncs + defers when fallback awaits `setExcludeFromCapture`.
    let err_fn_start = host_err_src
        .find("pub(super) fn handle_gpu_draw_error(")
        .expect("handle_gpu_draw_error");
    let err_fn_end = host_err_src[err_fn_start..]
        .find("pub(super) fn draw_top_cpu(")
        .expect("handle_gpu_draw_error end");
    let err_fn_slice = &host_err_src[err_fn_start..err_fn_start + err_fn_end];
    let pump_pos = err_fn_slice.find("self.stack.pump()").expect("fallback pump");
    let guard_pos = err_fn_slice
        .find("self.stack.exclude_from_capture() && !self.exclude_from_capture")
        .expect("fallback capture exclusion guard");
    let cpu_draw_pos = err_fn_slice.find("self.draw_top_cpu(").expect("fallback cpu draw");
    assert!(pump_pos < guard_pos && guard_pos < cpu_draw_pos);

    let err_arm_start = host_emit_src
        .find("DrawTopOutcome::Error { window_key, message } =>")
        .expect("DrawTopOutcome::Error arm");
    let err_arm_end = host_emit_src[err_arm_start..]
        .find("else if host.has_cpu_surface()")
        .expect("DrawTopOutcome::Error arm end");
    let err_arm_slice = &host_emit_src[err_arm_start..err_arm_start + err_arm_end];
    assert!(err_arm_slice.contains("host.stack.exclude_from_capture()"));
    assert!(err_arm_slice.contains("!host.exclude_from_capture"));
    assert!(err_arm_slice.contains("host.take_exclude_from_capture_sync(env)"));
    assert!(err_arm_slice.contains("Event::Wake"));

    // 3. `ANativeWindow_lock` slice uses `MaybeUninit<u8>` rather than `u8`.
    assert!(cpu_native_src.contains("buf.bits.cast::<MaybeUninit<u8>>()"));
    assert!(!cpu_native_src.contains("buf.bits.cast::<u8>()"));

    // 4. `draw_top` / `draw_top_cpu` return `Error` before draining picker/presence requests.
    for (label, src, fn_head) in [
        ("stack::draw_top", stack_src, "pub(crate) fn draw_top("),
        ("stack::draw_top_cpu", stack_err_src, "pub(crate) fn draw_top_cpu("),
    ] {
        let start = src.find(fn_head).expect(label);
        let slice = &src[start..start + src[start..].find("self.finish_draw_top(").expect(label)];
        let err_pos = slice.find("DrawTopOutcome::Error").expect(label);
        let pick_pos = slice.find("page.take_file_pick()").expect(label);
        let pres_pos = slice.find("page.take_user_presence()").expect(label);
        assert!(err_pos < pick_pos && err_pos < pres_pos, "{label} must drain requests after Ok draw");
    }
}
