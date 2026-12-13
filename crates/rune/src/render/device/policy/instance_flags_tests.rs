//! Tests for `wgpu::InstanceFlags` defaults and `WGPU_*` environment overrides in
//! [`super::resolve_instance_flags`] and [`super::super::Gpu::instance_descriptor`].

use super::resolve_instance_flags;

#[test]
fn android_debug_defaults_strip_debug_and_indirect_validation_but_keep_validation() {
    let flags = resolve_instance_flags(wgpu::InstanceFlags::debugging(), true, false, |f| f);
    assert!(
        !flags.contains(wgpu::InstanceFlags::DEBUG),
        "Android debug APKs must not enable VK_EXT_debug_utils by default",
    );
    assert!(
        !flags.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL),
        "Rune strips VALIDATION_INDIRECT_CALL on every target",
    );
    assert!(
        flags.contains(wgpu::InstanceFlags::VALIDATION),
        "stripping DEBUG on Android must leave VALIDATION untouched",
    );
    assert!(!flags.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
}

#[test]
fn android_release_defaults_keep_flags_empty() {
    let flags = resolve_instance_flags(
        wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
        true,
        false,
        |f| f,
    );
    assert_eq!(flags, wgpu::InstanceFlags::empty());
}

#[test]
fn desktop_debug_defaults_keep_debug_and_validation_while_stripping_indirect_validation() {
    let flags = resolve_instance_flags(wgpu::InstanceFlags::debugging(), false, false, |f| f);
    assert!(flags.contains(wgpu::InstanceFlags::DEBUG));
    assert!(flags.contains(wgpu::InstanceFlags::VALIDATION));
    assert!(!flags.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
    assert!(!flags.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
}

#[test]
fn desktop_release_defaults_keep_flags_empty() {
    let flags = resolve_instance_flags(
        wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL,
        false,
        false,
        |f| f,
    );
    assert_eq!(flags, wgpu::InstanceFlags::empty());
}

#[test]
fn env_override_can_opt_android_into_debug_and_desktop_out_of_debug() {
    // Explicit WGPU_DEBUG=1 opts Android back into DEBUG while keeping VALIDATION_INDIRECT_CALL off.
    let android_opt_in = resolve_instance_flags(
        wgpu::InstanceFlags::debugging(),
        true,
        false,
        |mut f| {
            f.insert(wgpu::InstanceFlags::DEBUG);
            f
        },
    );
    assert!(android_opt_in.contains(wgpu::InstanceFlags::DEBUG));
    assert!(android_opt_in.contains(wgpu::InstanceFlags::VALIDATION));
    assert!(!android_opt_in.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));

    // Explicit WGPU_DEBUG=0 opts desktop out of DEBUG while keeping VALIDATION intact.
    let desktop_opt_out = resolve_instance_flags(
        wgpu::InstanceFlags::debugging(),
        false,
        false,
        |mut f| {
            f.remove(wgpu::InstanceFlags::DEBUG);
            f
        },
    );
    assert!(!desktop_opt_out.contains(wgpu::InstanceFlags::DEBUG));
    assert!(desktop_opt_out.contains(wgpu::InstanceFlags::VALIDATION));
    assert!(!desktop_opt_out.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
}

#[test]
fn allow_noncompliant_applies_after_env_override() {
    let forced = resolve_instance_flags(
        wgpu::InstanceFlags::debugging(),
        true,
        true,
        |mut f| {
            f.remove(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER);
            f
        },
    );
    assert!(forced.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
    assert!(!forced.contains(wgpu::InstanceFlags::DEBUG));

    let env_enabled = resolve_instance_flags(
        wgpu::InstanceFlags::debugging(),
        false,
        false,
        |mut f| {
            f.insert(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER);
            f
        },
    );
    assert!(env_enabled.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore]
fn wgpu_debug_env_child() {
    let mode = crate::env::var("RUNE_TEST_WGPU_DEBUG").expect("WGPU_DEBUG test mode");
    let desc = super::super::Gpu::instance_descriptor(wgpu::Backends::all(), false);
    let expected_debug = match mode.as_str() {
        "unset" => cfg!(debug_assertions) && !cfg!(target_os = "android"),
        "off" => false,
        "on" => true,
        other => panic!("unexpected RUNE_TEST_WGPU_DEBUG: {other}"),
    };
    assert_eq!(
        desc.flags.contains(wgpu::InstanceFlags::DEBUG),
        expected_debug,
        "mode={mode} flags={:?}",
        desc.flags,
    );
    assert!(!desc.flags.contains(wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL));
    assert!(!desc.flags.contains(wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER));
}

/// Verifies `Gpu::instance_descriptor` honors `WGPU_DEBUG` via `InstanceFlags::with_env` in
/// isolated child processes so parallel tests never race on process-wide environment variables.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn instance_descriptor_honors_wgpu_debug_env() {
    let exe = std::env::current_exe().expect("test binary path");
    for (mode, env_val) in [("unset", None), ("off", Some("0")), ("on", Some("1"))] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([
            "--exact",
            "render::device::policy::instance_flags_tests::wgpu_debug_env_child",
            "--ignored",
            "--nocapture",
        ])
        .env("RUNE_TEST_WGPU_DEBUG", mode)
        .env_remove("WGPU_VALIDATION_INDIRECT_CALL")
        .env_remove("WGPU_ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER");
        match env_val {
            Some(val) => {
                cmd.env("WGPU_DEBUG", val);
            }
            None => {
                cmd.env_remove("WGPU_DEBUG");
            }
        }
        let output = cmd.output().expect("spawn child test");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "mode={mode} failed: status={:?}\nstdout={stdout}\nstderr={stderr}",
            output.status,
        );
        assert!(
            stdout.contains("1 passed") && !stdout.contains("0 passed"),
            "mode={mode} child test did not execute (expected 1 passed)\nstdout={stdout}\nstderr={stderr}",
        );
    }
}
