//! Tests for OpenGL/GLES backend option propagation in [`super::Gpu::instance_descriptor`].
#![cfg(not(target_arch = "wasm32"))]

use super::Gpu;

#[test]
#[ignore]
fn gl_fence_behavior_child() {
    let mode = crate::env::var("RUNE_TEST_GL_FENCE_BEHAVIOR").expect("GL fence test mode");
    let desc = Gpu::instance_descriptor(rune_gpu::Backends::GL, false);
    match mode.as_str() {
        "unset" | "normal" | "invalid" => {
            assert_eq!(
                desc.backend_options.gl.fence_behavior,
                rune_gpu::GlFenceBehavior::Normal,
                "mode={mode} must keep GlFenceBehavior::Normal",
            );
        }
        "autofinish" | "autofinish-lower" => {
            assert_eq!(
                desc.backend_options.gl.fence_behavior,
                rune_gpu::GlFenceBehavior::AutoFinish,
                "mode={mode} must honor WGPU_GL_FENCE_BEHAVIOR=AutoFinish",
            );
        }
        other => panic!("unexpected RUNE_TEST_GL_FENCE_BEHAVIOR: {other}"),
    }
}

/// Verifies `Gpu::instance_descriptor` honors `WGPU_GL_FENCE_BEHAVIOR` across isolated child
/// processes so parallel tests never race on process-wide environment variables.
#[test]
fn instance_descriptor_honors_wgpu_gl_fence_behavior_env() {
    let exe = std::env::current_exe().expect("test binary path");
    for (mode, env_val) in [
        ("unset", None),
        ("normal", Some("Normal")),
        ("autofinish", Some("AutoFinish")),
        ("autofinish-lower", Some("autofinish")),
        ("invalid", Some("bogus")),
    ] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args([
            "--exact",
            "render::device::gl_tests::gl_fence_behavior_child",
            "--ignored",
            "--nocapture",
        ])
        .env("RUNE_TEST_GL_FENCE_BEHAVIOR", mode);
        match env_val {
            Some(val) => {
                cmd.env("WGPU_GL_FENCE_BEHAVIOR", val);
            }
            None => {
                cmd.env_remove("WGPU_GL_FENCE_BEHAVIOR");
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
