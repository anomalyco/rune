use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use super::{
    DXC_DLL, create_with_fxc_fallback, emit_fxc_fallback_notice, flush_fallback_notice_in,
    from_dll, from_exe, from_exe_dir, pick, pick_with_latch, record_fxc_fallback_in,
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("rune-gpu-dx12-compiler-{tag}-{pid}-{id}"));
        std::fs::remove_dir_all(&path).ok();
        if let Err(err) = std::fs::create_dir_all(&path) {
            panic!("create temp test dir: {err}");
        }
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.path).ok();
    }
}

#[test]
fn dx12_compiler_is_dxc_only_by_full_path_beside_the_executable() {
    let root = TempDir::new("beside-exe");
    let app_dir = root.path().join("app");
    let other_dir = root.path().join("other");
    std::fs::create_dir_all(&app_dir).unwrap();
    std::fs::create_dir_all(&other_dir).unwrap();

    let app_exe = app_dir.join("app.exe");
    // A dxcompiler.dll in an unrelated directory (such as one on PATH) must never be picked up.
    std::fs::write(other_dir.join(DXC_DLL), b"other").unwrap();
    // Shipping dxil.dll alone without dxcompiler.dll must still fall back to FXC.
    std::fs::write(app_dir.join("dxil.dll"), b"dxil").unwrap();

    assert!(
        matches!(from_exe(Some(&app_exe)), crate::Dx12Compiler::Fxc),
        "absent dxcompiler.dll beside the executable must fall back to FXC",
    );

    // A directory named dxcompiler.dll is not a DLL file and must fall back to FXC.
    let dir_named_dll = app_dir.join(DXC_DLL);
    std::fs::create_dir(&dir_named_dll).unwrap();
    assert!(
        matches!(from_exe(Some(&app_exe)), crate::Dx12Compiler::Fxc),
        "directory named dxcompiler.dll must fall back to FXC",
    );
    std::fs::remove_dir(&dir_named_dll).unwrap();

    // Remove dxil.dll to confirm modern DXC (1.8.2502+) does not require dxil.dll alongside it.
    std::fs::remove_file(app_dir.join("dxil.dll")).unwrap();

    // Placing dxcompiler.dll directly beside the executable selects DynamicDxc by exact full path.
    let expected = app_dir.join(DXC_DLL);
    std::fs::write(&expected, b"dxc").unwrap();
    match from_exe(Some(&app_exe)) {
        crate::Dx12Compiler::DynamicDxc { dxc_path } => {
            let resolved = Path::new(&dxc_path);
            assert_eq!(resolved, expected.as_path());
            assert!(resolved.is_absolute(), "dxc_path must be absolute: {dxc_path}");
            assert_ne!(dxc_path, DXC_DLL, "dxc_path must never be a bare DLL name");
            assert_eq!(resolved.parent(), Some(app_dir.as_path()));
            assert_eq!(resolved.file_name(), Some(OsStr::new(DXC_DLL)));
        }
        other => panic!("expected DynamicDxc with full path, got {other:?}"),
    }

    // Removing dxcompiler.dll restores clean FXC fallback.
    std::fs::remove_file(&expected).unwrap();
    assert!(
        matches!(from_exe(Some(&app_exe)), crate::Dx12Compiler::Fxc),
        "removing dxcompiler.dll beside the executable must fall back to FXC",
    );
}

#[test]
fn dx12_compiler_rejects_none_and_relative_paths() {
    assert!(matches!(from_exe(None), crate::Dx12Compiler::Fxc));
    assert!(matches!(from_exe(Some(Path::new("app.exe"))), crate::Dx12Compiler::Fxc));
    assert!(matches!(from_exe(Some(Path::new("sub/app.exe"))), crate::Dx12Compiler::Fxc));
    assert!(matches!(from_exe_dir(Path::new("")), crate::Dx12Compiler::Fxc));
    assert!(matches!(from_exe_dir(Path::new(".")), crate::Dx12Compiler::Fxc));
    assert!(matches!(from_dll(Path::new(DXC_DLL)), crate::Dx12Compiler::Fxc));

    #[cfg(target_os = "windows")]
    {
        // Drive-relative and root-relative paths are not absolute on Windows and must be rejected.
        assert!(matches!(from_exe(Some(Path::new(r"X:app.exe"))), crate::Dx12Compiler::Fxc));
        assert!(matches!(from_exe(Some(Path::new(r"\dir\app.exe"))), crate::Dx12Compiler::Fxc));
        assert!(matches!(from_exe_dir(Path::new(r"X:relative")), crate::Dx12Compiler::Fxc));
        assert!(matches!(from_exe_dir(Path::new(r"\root-relative")), crate::Dx12Compiler::Fxc));
    }
}

#[test]
fn pick_is_cached_and_never_returns_bare_dll_name() {
    let first = pick();
    let second = pick();
    match (&first, &second) {
        (crate::Dx12Compiler::Fxc, crate::Dx12Compiler::Fxc) => {}
        (
            crate::Dx12Compiler::DynamicDxc { dxc_path: a },
            crate::Dx12Compiler::DynamicDxc { dxc_path: b },
        ) => {
            assert_eq!(a, b);
            assert!(Path::new(a).is_absolute(), "picked dxc_path must be absolute: {a}");
            assert_ne!(a, DXC_DLL, "picked dxc_path must never be a bare DLL name");
        }
        other => panic!("pick() must return a consistent, safe compiler choice: {other:?}"),
    }

    // Unless a test environment placed dxcompiler.dll beside the test binary, Windows defaults
    // cleanly to FXC.
    let exe_has_dxc = cfg!(target_os = "windows")
        && std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.join(DXC_DLL).is_file()))
            .unwrap_or(false);
    if !exe_has_dxc {
        assert!(
            matches!(first, crate::Dx12Compiler::Fxc),
            "expected FXC when no dxcompiler.dll sits beside the test binary, got {first:?}",
        );
    }
}

#[test]
fn create_with_fxc_fallback_keeps_dynamic_dxc_when_instance_initializes() {
    let mut attempts = Vec::new();
    let mut fallbacks = Vec::new();
    let compiler = crate::Dx12Compiler::DynamicDxc {
        dxc_path: r"C:\app\dxcompiler.dll".to_owned(),
    };

    let chosen = create_with_fxc_fallback(
        compiler,
        |c| {
            let tag = match c {
                crate::Dx12Compiler::DynamicDxc { dxc_path } => format!("dxc:{dxc_path}"),
                crate::Dx12Compiler::Fxc => "fxc".to_owned(),
                other => format!("other:{other:?}"),
            };
            attempts.push(tag.clone());
            (true, tag)
        },
        |(ready, _)| *ready,
        |path| fallbacks.push(path.to_owned()),
    );

    assert_eq!(chosen, (true, r"dxc:C:\app\dxcompiler.dll".to_owned()));
    assert_eq!(attempts, vec![r"dxc:C:\app\dxcompiler.dll"]);
    assert!(fallbacks.is_empty(), "healthy DynamicDxc must never fall back");
}

#[test]
fn create_with_fxc_fallback_retries_fxc_when_dynamic_dxc_fails_init() {
    let mut attempts = Vec::new();
    let mut fallbacks = Vec::new();
    let compiler = crate::Dx12Compiler::DynamicDxc {
        dxc_path: r"C:\app\dxcompiler.dll".to_owned(),
    };

    let chosen = create_with_fxc_fallback(
        compiler,
        |c| {
            let (ready, tag) = match c {
                crate::Dx12Compiler::DynamicDxc { dxc_path } => (false, format!("dxc:{dxc_path}")),
                crate::Dx12Compiler::Fxc => (true, "fxc".to_owned()),
                other => (false, format!("other:{other:?}")),
            };
            attempts.push(tag.clone());
            (ready, tag)
        },
        |(ready, _)| *ready,
        |path| fallbacks.push(path.to_owned()),
    );

    assert_eq!(chosen, (true, "fxc".to_owned()));
    assert_eq!(attempts, vec![r"dxc:C:\app\dxcompiler.dll", "fxc"]);
    assert_eq!(fallbacks, vec![r"C:\app\dxcompiler.dll"]);
}

#[test]
fn create_with_fxc_fallback_does_not_latch_when_fxc_retry_also_fails() {
    let mut attempts = Vec::new();
    let latch = AtomicBool::new(false);
    let notice = OnceLock::new();
    let reported = AtomicBool::new(false);
    let dxc_path = r"C:\app\dxcompiler.dll".to_owned();
    let compiler = crate::Dx12Compiler::DynamicDxc {
        dxc_path: dxc_path.clone(),
    };

    let chosen = create_with_fxc_fallback(
        compiler,
        |c| {
            let tag = match c {
                crate::Dx12Compiler::DynamicDxc { dxc_path } => format!("dxc:{dxc_path}"),
                crate::Dx12Compiler::Fxc => "fxc".to_owned(),
                other => format!("other:{other:?}"),
            };
            attempts.push(tag.clone());
            (false, tag)
        },
        |(ready, _)| *ready,
        |path| {
            record_fxc_fallback_in(&latch, &notice, path);
        },
    );

    assert_eq!(chosen, (false, "fxc".to_owned()));
    assert_eq!(attempts, vec![format!("dxc:{dxc_path}"), "fxc".to_owned()]);
    assert!(
        !latch.load(Ordering::Acquire),
        "unrelated DX12 init failure where FXC also fails must not latch FXC_FALLBACK",
    );
    assert!(
        matches!(
            pick_with_latch(&latch, || crate::Dx12Compiler::DynamicDxc {
                dxc_path: dxc_path.clone(),
            }),
            crate::Dx12Compiler::DynamicDxc { .. }
        ),
        "effective compiler must remain DynamicDxc when FXC retry also failed",
    );
    assert!(
        !flush_fallback_notice_in(&notice, &reported, |_| {
            panic!("must not emit fallback diagnostic when FXC retry also failed")
        }),
        "no fallback diagnostic may be queued when FXC retry did not recover DX12",
    );
}

#[test]
fn create_with_fxc_fallback_does_not_retry_when_fxc_already_requested() {
    let mut attempts = 0usize;
    let mut fallbacks = 0usize;

    let chosen = create_with_fxc_fallback(
        crate::Dx12Compiler::Fxc,
        |_| {
            attempts += 1;
            false
        },
        |&ready| ready,
        |_| fallbacks += 1,
    );

    assert!(!chosen);
    assert_eq!(attempts, 1, "FXC must not retry with FXC again");
    assert_eq!(fallbacks, 0);
}

#[test]
fn record_and_flush_fxc_fallback_latches_and_emits_diagnostic_once() {
    use rune_core::diagnostic::{
        DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics,
    };

    let latch = AtomicBool::new(false);
    let notice = OnceLock::new();
    let reported = AtomicBool::new(false);

    assert!(!flush_fallback_notice_in(&notice, &reported, |_| panic!("must not emit before record")));
    assert!(record_fxc_fallback_in(&latch, &notice, r"C:\app\dxcompiler.dll"));
    assert!(latch.load(Ordering::Acquire));
    assert!(!record_fxc_fallback_in(&latch, &notice, r"C:\other\dxcompiler.dll"));

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push((
                diag.subsystem(),
                diag.severity(),
                diag.code(),
                diag.window().map(str::to_owned),
                diag.message().to_owned(),
            ));
        }
    });

    assert!(flush_fallback_notice_in(&notice, &reported, emit_fxc_fallback_notice));
    assert!(!flush_fallback_notice_in(&notice, &reported, emit_fxc_fallback_notice));

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, DiagnosticSubsystem::Shader);
    assert_eq!(list[0].1, DiagnosticSeverity::Degraded);
    assert_eq!(list[0].2, DiagnosticCode::ShaderPrecompiledFallback);
    assert_eq!(list[0].3, None);
    assert!(list[0].4.contains("dxcompiler.dll"), "got: {}", list[0].4);
    assert!(list[0].4.contains("d3dcompiler_47.dll"), "got: {}", list[0].4);
}

#[test]
fn vendored_dx12_compiler_defers_fallback_to_rune_and_keeps_dll_defense() {
    let instance_rs =
        include_str!("../../../vendor/wgpu-hal/src/dx12/instance.rs").replace("\r\n", "\n");
    let shader_rs =
        include_str!("../../../vendor/wgpu-hal/src/dx12/shader_compilation.rs").replace("\r\n", "\n");
    let mod_rs =
        include_str!("../../../vendor/wgpu-hal/src/dx12/mod.rs").replace("\r\n", "\n");
    let patch = include_str!("../../../vendor/wgpu-hal.patch").replace("\r\n", "\n");

    let compiler_start = instance_rs
        .find("let compiler_container = match desc.backend_options.dx12.shader_compiler.clone()")
        .expect("shader compiler init present in dx12/instance.rs");
    let compiler_end = instance_rs[compiler_start..]
        .find("match compiler_container {")
        .expect("compiler_container log follows init");
    let compiler_block = &instance_rs[compiler_start..compiler_start + compiler_end];
    assert!(
        compiler_block.contains("CompilerContainer::new_dynamic_dxc(dxc_path.into())")
            && compiler_block.contains(r#"String::from("Failed to load dynamic DXC")"#),
        "DynamicDxc must surface init errors to Rune's create_with_fxc_fallback:\n{compiler_block}"
    );
    assert!(
        !compiler_block.contains("log::warn!") && !compiler_block.contains("falling back to FXC"),
        "dx12/instance.rs must neither silently bypass Rune's FXC latch nor log under init locks:\n{compiler_block}"
    );

    let new_dxc_start = shader_rs
        .find("pub(super) fn new_dynamic_dxc(")
        .expect("new_dynamic_dxc present in dx12/shader_compilation.rs");
    let new_dxc_end = shader_rs[new_dxc_start..]
        .find("pub(super) fn new_static_dxc(")
        .expect("new_static_dxc follows new_dynamic_dxc");
    let new_dxc_block = &shader_rs[new_dxc_start..new_dxc_start + new_dxc_end];
    assert!(
        !new_dxc_block.contains("log::warn!"),
        "new_dynamic_dxc must not invoke loggers while GPU init locks may be held:\n{new_dxc_block}"
    );

    assert!(
        shader_rs.contains("crate::dx12::DynLib::new_system(Self::PATH)"),
        "FxcLib must keep System32-only loading (LOAD_LIBRARY_SEARCH_SYSTEM32) for d3dcompiler_47.dll"
    );
    assert!(
        shader_rs.contains("fxc: std::sync::OnceLock<FxcLib>")
            && !shader_rs.contains("OnceLock<Result<FxcLib, String>>"),
        "CompilerFxc must not permanently latch failed d3dcompiler_47.dll loads"
    );
    assert!(
        !shader_rs.contains("version_info.GetVersion(&mut major, &mut minor).unwrap()")
            && shader_rs.contains("if unsafe { version_info.GetVersion(&mut major, &mut minor) }.is_err()"),
        "new_dynamic_dxc must fall back to DXC 1.0 without panicking on IDxcVersionInfo::GetVersion failure"
    );
    assert!(
        shader_rs.contains("crate::dx12::DynLib::new_from_path(lib_path)"),
        "DxcLib must use DynLib::new_from_path for absolute dxcompiler.dll paths"
    );
    assert!(
        mod_rs.contains("unsafe fn new_from_path<P>")
            && mod_rs.contains("LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR")
            && mod_rs.contains("LOAD_LIBRARY_SEARCH_APPLICATION_DIR")
            && mod_rs.contains("LOAD_LIBRARY_SEARCH_SYSTEM32"),
        "DynLib::new_from_path must restrict dependency lookup to DLL dir, app dir, and System32"
    );

    assert!(
        patch.contains("+    unsafe fn new_from_path<P>(filename: P)")
            && patch.contains("+    fxc: std::sync::OnceLock<FxcLib>,")
            && patch.contains(
                "+            if unsafe { version_info.GetVersion(&mut major, &mut minor) }.is_err() {",
            )
            && !patch.contains("falling back to FXC")
            && !patch.contains("DXC IDxcVersionInfo::GetVersion failed"),
        "vendor/wgpu-hal.patch must stay in sync with vendored DX12 compiler fixes"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn corrupt_dynamic_dxc_falls_back_to_fxc_and_initializes_dx12() {
    #[cfg(not(direct_dx12))]
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem};
    use rune_core::diagnostic::tap_diagnostics;

    let root = TempDir::new("corrupt-dxc");
    let corrupt_dll = root.path().join(DXC_DLL);
    std::fs::write(&corrupt_dll, b"not-a-valid-pe-dll").unwrap();

    let latch = AtomicBool::new(false);
    let notice = OnceLock::new();
    let reported = AtomicBool::new(false);

    let initial = pick_with_latch(&latch, || from_dll(&corrupt_dll));
    assert!(
        matches!(initial, crate::Dx12Compiler::DynamicDxc { .. }),
        "expected DynamicDxc for explicit full path to test file, got {initial:?}",
    );

    // Unrelated DX12 init failure (both DynamicDxc and FXC fail to bring up DX12) must not latch
    // FXC fallback or queue a diagnostic.
    let mut unrelated_attempts = Vec::new();
    let unrelated = create_with_fxc_fallback(
        initial,
        |shader_compiler| {
            unrelated_attempts.push(shader_compiler.clone());
            let mut desc = crate::InstanceDescriptor::new_without_display_handle();
            desc.backends = crate::Backends::empty();
            desc.backend_options.dx12.shader_compiler = shader_compiler;
            crate::Instance::new(desc)
        },
        super::instance_has_dx12,
        |path| {
            record_fxc_fallback_in(&latch, &notice, path);
        },
    );
    assert!(!super::instance_has_dx12(&unrelated));
    assert_eq!(unrelated_attempts.len(), 2);
    assert!(matches!(unrelated_attempts[0], crate::Dx12Compiler::DynamicDxc { .. }));
    assert!(matches!(unrelated_attempts[1], crate::Dx12Compiler::Fxc));
    assert!(
        !latch.load(Ordering::Acquire),
        "unrelated DX12 init failure must not latch FXC fallback",
    );
    assert!(
        matches!(
            pick_with_latch(&latch, || from_dll(&corrupt_dll)),
            crate::Dx12Compiler::DynamicDxc { .. }
        ),
        "effective compiler must stay DynamicDxc after an unrelated failure",
    );
    assert!(!flush_fallback_notice_in(&notice, &reported, |_| {
        panic!("unrelated failure must not queue a fallback diagnostic")
    }));

    // Confirmed corrupt-DLL recovery: DynamicDxc fails in wgpu-hal, create_with_fxc_fallback
    // retries with FXC, verifies DX12 initialized, latches FXC, and emits the diagnostic once.
    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap().push((
                diag.subsystem(),
                diag.severity(),
                diag.code(),
                diag.window().map(str::to_owned),
                diag.message().to_owned(),
            ));
        }
    });

    let mut attempts = Vec::new();
    let instance = create_with_fxc_fallback(
        pick_with_latch(&latch, || from_dll(&corrupt_dll)),
        |shader_compiler| {
            attempts.push(shader_compiler.clone());
            let mut desc = crate::InstanceDescriptor::new_without_display_handle();
            desc.backends = crate::Backends::DX12;
            desc.backend_options.dx12.shader_compiler = shader_compiler;
            crate::Instance::new(desc)
        },
        super::instance_has_dx12,
        |path| {
            record_fxc_fallback_in(&latch, &notice, path);
        },
    );

    #[cfg(direct_dx12)]
    {
        // Direct DX12 never loads `dxcompiler.dll` at instance creation, so the first attempt
        // succeeds directly even when a corrupt `dxcompiler.dll` sits beside the executable.
        assert_eq!(attempts.len(), 1);
        assert!(
            super::instance_has_dx12(&instance),
            "direct DX12 initializes cleanly without loading dxcompiler.dll",
        );
        let _ = (&latch, &notice, &reported, &seen);
    }
    #[cfg(not(direct_dx12))]
    {
    assert_eq!(
        attempts.len(),
        2,
        "DynamicDxc failure must surface to create_with_fxc_fallback and retry with FXC",
    );
    assert!(matches!(attempts[0], crate::Dx12Compiler::DynamicDxc { .. }));
    assert!(matches!(attempts[1], crate::Dx12Compiler::Fxc));
    assert!(
        super::instance_has_dx12(&instance),
        "a corrupt dxcompiler.dll must fall back to FXC and still initialize a DX12 instance",
    );
    assert!(
        latch.load(Ordering::Acquire),
        "confirmed FXC recovery must latch FXC fallback",
    );
    assert!(
        matches!(pick_with_latch(&latch, || from_dll(&corrupt_dll)), crate::Dx12Compiler::Fxc),
        "effective compiler must return FXC after confirmed recovery",
    );
    assert!(
        flush_fallback_notice_in(&notice, &reported, emit_fxc_fallback_notice),
        "confirmed FXC recovery must emit the fallback diagnostic once",
    );
    assert!(
        !flush_fallback_notice_in(&notice, &reported, emit_fxc_fallback_notice),
        "subsequent flushes must not duplicate the fallback diagnostic",
    );

    let list = seen.lock().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, DiagnosticSubsystem::Shader);
    assert_eq!(list[0].1, DiagnosticSeverity::Degraded);
    assert_eq!(list[0].2, DiagnosticCode::ShaderPrecompiledFallback);
    assert_eq!(list[0].3, None);
    assert!(list[0].4.contains(DXC_DLL), "got: {}", list[0].4);
    assert!(list[0].4.contains("d3dcompiler_47.dll"), "got: {}", list[0].4);

    let adapters = rune_core::task::block_on(instance.enumerate_adapters(crate::Backends::DX12));
    assert!(
        !adapters.is_empty(),
        "DX12 instance recovered from corrupt dxcompiler.dll must enumerate adapters (at least WARP)",
    );
    }
}
