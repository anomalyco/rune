//! Tests for `wgpu::InstanceFlags` defaults and Android-only `DEBUG` opt-in parsing in
//! [`super::resolve_instance_flags`].

use super::resolve_instance_flags;

#[test]
fn android_debug_defaults_strip_debug_and_indirect_validation_but_keep_validation() {
    let flags = resolve_instance_flags(rune_gpu::InstanceFlags::debugging(), true, false, None, None);
    assert!(
        !flags.contains(rune_gpu::InstanceFlags::DEBUG),
        "Android debug APKs must not enable VK_EXT_debug_utils by default",
    );
    assert!(
        !flags.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL),
        "Rune strips VALIDATION_INDIRECT_CALL on every target",
    );
    assert!(
        flags.contains(rune_gpu::InstanceFlags::VALIDATION),
        "stripping DEBUG on Android must leave VALIDATION untouched",
    );
    assert!(!flags.contains(rune_gpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
}

#[test]
fn android_release_defaults_keep_flags_empty() {
    let flags = resolve_instance_flags(
        rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
        true,
        false,
        None,
        None,
    );
    assert_eq!(flags, rune_gpu::InstanceFlags::empty());
}

#[test]
fn desktop_and_web_defaults_stay_identical_regardless_of_android_debug_env() {
    for (wgpu_debug, wgpu_instance_flags) in [
        (None, None),
        (Some("0"), None),
        (Some("1"), None),
        (None, Some("DEBUG")),
        (Some("0"), Some("VALIDATION")),
    ] {
        let debug_flags = resolve_instance_flags(
            rune_gpu::InstanceFlags::debugging(),
            false,
            false,
            wgpu_debug,
            wgpu_instance_flags,
        );
        assert!(debug_flags.contains(rune_gpu::InstanceFlags::DEBUG));
        assert!(debug_flags.contains(rune_gpu::InstanceFlags::VALIDATION));
        assert!(!debug_flags.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
        assert!(!debug_flags.contains(rune_gpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));

        let release_flags = resolve_instance_flags(
            rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
            false,
            false,
            wgpu_debug,
            wgpu_instance_flags,
        );
        assert_eq!(release_flags, rune_gpu::InstanceFlags::empty());
    }
}

#[test]
fn android_wgpu_debug_env_opt_in_and_falsy_values() {
    for truthy in ["1", "true", "TRUE", "yes", "debug", " 1 "] {
        let debug_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::debugging(),
            true,
            false,
            Some(truthy),
            None,
        );
        assert!(
            debug_build.contains(rune_gpu::InstanceFlags::DEBUG),
            "WGPU_DEBUG={truthy:?} must opt Android debug builds into DEBUG",
        );
        assert!(debug_build.contains(rune_gpu::InstanceFlags::VALIDATION));
        assert!(!debug_build.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL));

        let release_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
            true,
            false,
            Some(truthy),
            None,
        );
        assert_eq!(
            release_build,
            rune_gpu::InstanceFlags::DEBUG,
            "WGPU_DEBUG={truthy:?} must opt Android release builds into DEBUG",
        );
    }

    for falsy in ["", "   ", "0", "false", "FALSE", "off", "no"] {
        let debug_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::debugging(),
            true,
            false,
            Some(falsy),
            None,
        );
        assert!(
            !debug_build.contains(rune_gpu::InstanceFlags::DEBUG),
            "WGPU_DEBUG={falsy:?} must keep Android DEBUG stripped",
        );
        assert!(debug_build.contains(rune_gpu::InstanceFlags::VALIDATION));
    }
}

#[test]
fn android_wgpu_instance_flags_env_token_matching() {
    for enabling in [
        "DEBUG",
        "debug",
        "DeBuG",
        "VALIDATION,DEBUG",
        "validation | debug",
        "VALIDATION DEBUG",
        "validation;debug+gpu_based_validation",
    ] {
        let debug_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::debugging(),
            true,
            false,
            None,
            Some(enabling),
        );
        assert!(
            debug_build.contains(rune_gpu::InstanceFlags::DEBUG),
            "WGPU_INSTANCE_FLAGS={enabling:?} must opt Android debug builds into DEBUG",
        );
        assert!(debug_build.contains(rune_gpu::InstanceFlags::VALIDATION));
        assert!(!debug_build.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL));

        let release_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
            true,
            false,
            None,
            Some(enabling),
        );
        assert_eq!(
            release_build,
            rune_gpu::InstanceFlags::DEBUG,
            "WGPU_INSTANCE_FLAGS={enabling:?} must opt Android release builds into DEBUG",
        );
    }

    for non_enabling in ["", "   ", "VALIDATION", "GPU_BASED_VALIDATION", "NO_DEBUG", "DEBUG_UTILS"] {
        let debug_build = resolve_instance_flags(
            rune_gpu::InstanceFlags::debugging(),
            true,
            false,
            None,
            Some(non_enabling),
        );
        assert!(
            !debug_build.contains(rune_gpu::InstanceFlags::DEBUG),
            "WGPU_INSTANCE_FLAGS={non_enabling:?} must not match DEBUG",
        );
        assert!(debug_build.contains(rune_gpu::InstanceFlags::VALIDATION));
    }
}

#[test]
fn allow_noncompliant_flag_toggles_cleanly() {
    let android_noncompliant = resolve_instance_flags(
        rune_gpu::InstanceFlags::debugging(),
        true,
        true,
        None,
        None,
    );
    assert!(android_noncompliant.contains(rune_gpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
    assert!(!android_noncompliant.contains(rune_gpu::InstanceFlags::DEBUG));
    assert!(android_noncompliant.contains(rune_gpu::InstanceFlags::VALIDATION));
    assert!(!android_noncompliant.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL));

    let desktop_noncompliant = resolve_instance_flags(
        rune_gpu::InstanceFlags::debugging(),
        false,
        true,
        None,
        None,
    );
    assert!(desktop_noncompliant.contains(rune_gpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
    assert!(desktop_noncompliant.contains(rune_gpu::InstanceFlags::DEBUG));
    assert!(desktop_noncompliant.contains(rune_gpu::InstanceFlags::VALIDATION));
    assert!(!desktop_noncompliant.contains(rune_gpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
}
