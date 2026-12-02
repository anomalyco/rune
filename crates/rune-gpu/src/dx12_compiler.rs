//! Windows DX12 shader compiler selection: dynamic DXC by explicit full path when the app names
//! its `dxcompiler.dll` (`set_dxc_path`) or ships it beside its executable, and FXC
//! (`d3dcompiler_47.dll`) otherwise.
//!
//! Passing a bare DLL name lets Windows' DLL search order (including `PATH` and the current
//! working directory) load an unrelated app's incompatible `dxcompiler.dll` and crash the first
//! shader compile. Resolving only an absolute path to a file (the app's, or inside the running
//! executable's directory) prevents `PATH` lookups, leaves apps that do not ship DXC on FXC
//! unchanged, and probes the filesystem at most once per process during GPU initialization
//! (never in the frame loop).

/// File name of the redistributable DirectX Shader Compiler DLL looked up beside the executable.
pub const DXC_DLL: &str = "dxcompiler.dll";

/// The compiler [`pick`] chose, once.
#[cfg(target_os = "windows")]
static COMPILER: std::sync::OnceLock<wgpu::Dx12Compiler> = std::sync::OnceLock::new();

/// The `dxcompiler.dll` the app named with [`set_dxc_path`], or none once [`pick`] looked first:
/// whichever sets it first wins, so a path `set_dxc_path` accepted is the one `pick` uses.
#[cfg(target_os = "windows")]
static APP_DXC: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();

/// Names the `dxcompiler.dll` to compile DX12 shaders with, for an app that keeps it somewhere
/// other than beside its executable (a single-file app that unpacks it into its cache folder).
/// It's used instead of the one beside the executable, under the same rules: an absolute path to
/// a file, else FXC. Call it before the GPU starts: once [`pick`] has chosen, or after a first
/// call, it changes nothing and returns `false`.
#[cfg(target_os = "windows")]
pub fn set_dxc_path(path: impl Into<std::path::PathBuf>) -> bool {
    APP_DXC.set(Some(path.into())).is_ok()
}

/// Picks the DX12 shader compiler once for the current process.
///
/// On Windows, returns `wgpu::Dx12Compiler::DynamicDxc` with the explicit full path to
/// `dxcompiler.dll` when the app named it with `set_dxc_path` or, without one, when that file
/// sits directly in the running executable's directory, and `wgpu::Dx12Compiler::Fxc` otherwise.
/// The filesystem check is cached per process via `OnceLock` so GPU re-creation never re-stats
/// disk and the frame loop performs no file I/O.
///
/// Outside Windows, always returns `wgpu::Dx12Compiler::Fxc` with no filesystem access.
pub fn pick() -> wgpu::Dx12Compiler {
    #[cfg(target_os = "windows")]
    {
        COMPILER
            .get_or_init(|| match APP_DXC.get_or_init(|| None) {
                Some(dll) => from_dll(dll),
                None => from_exe(std::env::current_exe().ok().as_deref()),
            })
            .clone()
    }
    #[cfg(not(target_os = "windows"))]
    {
        wgpu::Dx12Compiler::Fxc
    }
}

/// Resolves the DX12 shader compiler for a given executable path without consulting `PATH` or the
/// current working directory.
///
/// Returns `wgpu::Dx12Compiler::DynamicDxc` only when `exe` has an absolute parent directory
/// containing a regular file named `dxcompiler.dll` whose full path is valid UTF-8. In every
/// other case (missing `exe`, relative path, missing DLL, or directory named `dxcompiler.dll`)
/// returns `wgpu::Dx12Compiler::Fxc`.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_exe(exe: Option<&std::path::Path>) -> wgpu::Dx12Compiler {
    let Some(exe_dir) = exe.and_then(std::path::Path::parent) else {
        return wgpu::Dx12Compiler::Fxc;
    };
    from_exe_dir(exe_dir)
}

/// Resolves the DX12 shader compiler for a given executable directory.
///
/// Rejects any non-absolute directory so `wgpu-hal` is never handed a bare DLL name or relative
/// path that Windows' loader could satisfy from `PATH` or the current working directory.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_exe_dir(exe_dir: &std::path::Path) -> wgpu::Dx12Compiler {
    if !exe_dir.is_absolute() {
        return wgpu::Dx12Compiler::Fxc;
    }
    from_dll(&exe_dir.join(DXC_DLL))
}

/// Resolves the DX12 shader compiler for a `dxcompiler.dll` path: `DynamicDxc` only for an
/// absolute path to a regular file that is valid UTF-8, `Fxc` otherwise.
#[cfg(not(target_arch = "wasm32"))]
pub fn from_dll(dll: &std::path::Path) -> wgpu::Dx12Compiler {
    if !dll.is_absolute() || !dll.is_file() {
        return wgpu::Dx12Compiler::Fxc;
    }
    match dll.to_str() {
        Some(dxc_path) => wgpu::Dx12Compiler::DynamicDxc {
            dxc_path: dxc_path.to_owned(),
        },
        None => wgpu::Dx12Compiler::Fxc,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "dx12_compiler_tests.rs"]
mod tests;
