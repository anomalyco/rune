//! Cross-platform `rune dev` orchestration: opt-in native `cdylib` hot reload, guarded `dx`
//! patching, and watch-and-restart fallback.

pub mod cdylib;
pub mod fingerprint;
pub mod hot;
pub mod mirror;
pub mod proc;
pub mod restart;
pub mod state;

use std::path::PathBuf;

use crate::CliError;
use crate::args::{DevArgs, DevMode, error_fmt};
use crate::config::{ResolvedDevConfig, resolve_dev_config};
use crate::dx::{self, DxStatus};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectedMode {
    Cdylib {
        lib_name: String,
    },
    Hot {
        dx_path: PathBuf,
        windows_opt_in_notice: bool,
    },
    Restart {
        reason: Option<String>,
    },
}

/// Decides whether `rune dev` runs opt-in native `cdylib` hot reload, guarded `dx` hot patching,
/// or watch-and-restart `cargo run`.
///
/// - `DevMode::Cdylib` (`--cdylib` / `--mode cdylib`) selects [`SelectedMode::Cdylib`] whenever
///   the package declares `[lib] crate-type = ["cdylib"]`.
/// - `DevMode::Auto` selects [`SelectedMode::Cdylib`] ONLY when the package explicitly opts in
///   via `[package.metadata.rune] hot = "cdylib"` AND declares a `cdylib` target (preserving
///   100% compatibility for dual-target `cdylib` crates such as `examples/kit-gallery`).
/// - Otherwise `Auto`, `Hot`, and `Restart` preserve existing behavior across platforms.
pub fn select_mode_with_cdylib(
    requested: DevMode,
    is_windows: bool,
    has_hot_feature: bool,
    cdylib_lib: Option<&str>,
    cdylib_opted_in: bool,
    dx_status: &DxStatus,
) -> Result<SelectedMode, CliError> {
    match requested {
        DevMode::Restart => Ok(SelectedMode::Restart { reason: None }),
        DevMode::Cdylib => match cdylib_lib {
            Some(lib_name) => Ok(SelectedMode::Cdylib {
                lib_name: lib_name.to_string(),
            }),
            None => Err(CliError::new(
                "native cdylib hot reload requires a `[lib]` target with `crate-type = [\"cdylib\"]` in Cargo.toml (or run `rune dev --mode restart`)",
            )),
        },
        DevMode::Hot => {
            if !has_hot_feature {
                return Err(CliError::new(
                    "live hot patching requires `hot = [\"rune/hot\"]` under [features] in Cargo.toml (or run `rune dev --mode restart`)",
                ));
            }
            match dx_status {
                DxStatus::Ready { path, .. } => Ok(SelectedMode::Hot {
                    dx_path: path.clone(),
                    windows_opt_in_notice: is_windows,
                }),
                DxStatus::WrongVersion { path, version } => Err(error_fmt(format_args!(
                    "expected dioxus-cli {} for `--mode hot`, found '{}' at {} (the Deno `dx` command is unrelated). Install with: {} (or set RUNE_DX / RUNE_DX_UNPINNED=1 for a custom/newer dx build)",
                    crate::REQUIRED_DX_VERSION,
                    version,
                    path.display(),
                    DxStatus::install_hint()
                ))),
                DxStatus::Missing => Err(error_fmt(format_args!(
                    "dioxus-cli {} is required for `--mode hot`. Install with: {}",
                    crate::REQUIRED_DX_VERSION,
                    DxStatus::install_hint()
                ))),
            }
        }
        DevMode::Auto => {
            if cdylib_opted_in && let Some(lib_name) = cdylib_lib {
                return Ok(SelectedMode::Cdylib {
                    lib_name: lib_name.to_string(),
                });
            }
            if is_windows {
                return Ok(SelectedMode::Restart {
                    reason: Some(
                        "running in watch-and-restart mode on Windows (pass --cdylib or set `[package.metadata.rune] hot = \"cdylib\"` for opt-in native cdylib hot reload without dx, or pass --mode hot with a patched/newer dx via RUNE_DX / RUNE_DX_UNPINNED=1)".to_string(),
                    ),
                });
            }
            if !has_hot_feature {
                return Ok(SelectedMode::Restart {
                    reason: Some(
                        "no `hot` feature in Cargo.toml; running in watch-and-restart mode (pass --cdylib for opt-in native cdylib hot reload, or add `hot = [\"rune/hot\"]` under [features] for live fn-body patching)".to_string(),
                    ),
                });
            }
            match dx_status {
                DxStatus::Ready { path, .. } => Ok(SelectedMode::Hot {
                    dx_path: path.clone(),
                    windows_opt_in_notice: false,
                }),
                DxStatus::WrongVersion { path, version } => Ok(SelectedMode::Restart {
                    reason: Some(format!(
                        "found '{}' at {} instead of dioxus-cli {}; running in watch-and-restart mode (install with: {}, or set RUNE_DX / RUNE_DX_UNPINNED=1)",
                        version,
                        path.display(),
                        crate::REQUIRED_DX_VERSION,
                        DxStatus::install_hint()
                    )),
                }),
                DxStatus::Missing => Ok(SelectedMode::Restart {
                    reason: Some(format!(
                        "dioxus-cli {} not found; running in watch-and-restart mode (pass --cdylib for opt-in native cdylib hot reload without dx, or for dx fn-body patching: {})",
                        crate::REQUIRED_DX_VERSION,
                        DxStatus::install_hint()
                    )),
                }),
            }
        }
    }
}

/// Decides whether `rune dev` runs guarded `dx` hot patching or watch-and-restart `cargo run`
/// for crates without `cdylib` hot-reload opt-in.
pub fn select_mode(
    requested: DevMode,
    is_windows: bool,
    has_hot_feature: bool,
    dx_status: &DxStatus,
) -> Result<SelectedMode, CliError> {
    select_mode_with_cdylib(requested, is_windows, has_hot_feature, None, false, dx_status)
}

/// Hot mode hands the app's arguments to `dx`, which can't carry every one (see
/// [`hot::dx_unsplittable_arg`]). For one it can't, an explicit `--mode hot` stops with why, and
/// auto mode runs watch-and-restart, which passes arguments to `cargo run` as given.
fn fit_app_args(
    selected: SelectedMode,
    requested: DevMode,
    app_args: &[String],
) -> Result<SelectedMode, CliError> {
    let SelectedMode::Hot { .. } = selected else {
        return Ok(selected);
    };
    let Some(arg) = hot::dx_unsplittable_arg(app_args) else {
        return Ok(selected);
    };
    let mut why = format!(
        "dx {} splits app arguments on whitespace, so {arg:?} can't reach the app as given",
        crate::REQUIRED_DX_VERSION
    );
    if requested == DevMode::Hot {
        why.push_str("; run `rune dev --mode restart` to pass it intact");
        return Err(CliError::new(why));
    }
    why.push_str("; running in watch-and-restart mode");
    Ok(SelectedMode::Restart { reason: Some(why) })
}

#[cold]
#[inline(never)]
fn cwd_err(err: std::io::Error) -> CliError {
    CliError::new(format!("cannot read current directory: {err}"))
}

/// Resolves project config and runs `rune dev`.
pub fn run(args: &DevArgs) -> Result<(), CliError> {
    let cwd = std::env::current_dir().map_err(cwd_err)?;
    let cfg: ResolvedDevConfig = resolve_dev_config(args, &cwd)?;
    let cdylib_target = cdylib::detect_cdylib_target(&cfg.meta.manifest_path, &cfg.package);
    let cdylib_opted_in = cdylib::has_cdylib_opt_in(&cfg.meta.manifest_path, &cfg.package);
    let needs_dx = match cfg.mode {
        DevMode::Restart | DevMode::Cdylib => false,
        DevMode::Auto => !(cdylib_opted_in && cdylib_target.is_some()),
        DevMode::Hot => true,
    };
    let dx_status = if needs_dx {
        dx::detect()
    } else {
        DxStatus::Missing
    };

    let selected = select_mode_with_cdylib(
        cfg.mode,
        cfg!(windows),
        cfg.meta.has_hot_feature,
        cdylib_target.as_deref(),
        cdylib_opted_in,
        &dx_status,
    )?;
    match fit_app_args(selected, cfg.mode, &cfg.app_args)? {
        SelectedMode::Cdylib { lib_name } => {
            cdylib::run_cdylib_with_reloader(cfg, &lib_name, || resolve_dev_config(args, &cwd))
        }
        SelectedMode::Hot {
            dx_path,
            windows_opt_in_notice,
        } => {
            if windows_opt_in_notice {
                eprintln!(
                    "rune dev: --mode hot on Windows is opt-in while stock upstream dx {} has known Windows patching bugs (set RUNE_DX or RUNE_DX_UNPINNED=1 to use a patched/newer dx)",
                    crate::REQUIRED_DX_VERSION
                );
            }
            hot::run_hot_with_reloader(cfg, &dx_path, || resolve_dev_config(args, &cwd))
        }
        SelectedMode::Restart { reason } => {
            if let Some(msg) = reason {
                eprintln!("rune dev: {msg}");
            }
            restart::run_restart_with_reloader(cfg, || resolve_dev_config(args, &cwd))
        }
    }
}

#[cfg(test)]
mod tests;