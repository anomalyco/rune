use crate::CpuFirst;

use super::{
    AndroidRenderMode, AttachBackend, GpuFailureAction, MAX_RENDER_ERROR_BYTES,
    RenderFallbackState, format_terminal_error, resolve_android_render_mode,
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
