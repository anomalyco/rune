//! DEX compilation (`d8` default and opt-in `com.android.tools.r8.R8` shrinking with `d8` fallback).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::CliError;
use crate::android::config::ResolvedAndroidConfig;
use crate::android::plan::{
    DEFAULT_RUNE_PROGUARD_RULES, build_d8_args_with_libraries, build_r8_args_with_libraries,
    build_r8_version_probe_args,
};
use crate::android::toolchain::AndroidToolchain;
use crate::args::error_fmt;

/// Assembles the ordered list of R8/ProGuard configuration files:
/// 1. `aapt2 link --proguard` manifest-generated keep rules (when present),
/// 2. Rune's shipped `proguard-rules.pro` (or a staged fallback copy in `work_dir`),
/// 3. consumer `--proguard-rules` / `proguard_rules` files.
pub fn assemble_r8_proguard_files(
    work_dir: &Path,
    aapt2_proguard: Option<&Path>,
    rune_proguard_rules: Option<&Path>,
    user_rules: &[PathBuf],
) -> Result<Vec<PathBuf>, CliError> {
    let mut pg_files = Vec::with_capacity(2 + user_rules.len());
    if let Some(aapt2_pg) = aapt2_proguard
        && aapt2_pg.is_file()
    {
        pg_files.push(aapt2_pg.to_path_buf());
    }
    if let Some(shipped) = rune_proguard_rules {
        pg_files.push(shipped.to_path_buf());
    } else {
        let fallback_pg = work_dir.join("rune-default-proguard-rules.pro");
        fs::write(&fallback_pg, DEFAULT_RUNE_PROGUARD_RULES).map_err(|err| {
            error_fmt(format_args!(
                "failed to write {}: {err}",
                fallback_pg.display()
            ))
        })?;
        pg_files.push(fallback_pg);
    }
    pg_files.extend(user_rules.iter().cloned());
    Ok(pg_files)
}

/// Compiles `classes_jar` and `kotlin-stdlib.jar` into `classes*.dex` inside `dex_dir`.
///
/// Uses `d8` by default. When `config.minify` is enabled, probes and runs `com.android.tools.r8.R8`
/// from `<build-tools>/lib/d8.jar` via `java`, warning and falling back to `d8` if `java`,
/// `lib/d8.jar`, or the R8 entrypoint is unavailable.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_dex_compiler<F>(
    config: &ResolvedAndroidConfig,
    toolchain: &AndroidToolchain,
    min_sdk: u32,
    work_dir: &Path,
    dex_dir: &Path,
    classes_jar: &Path,
    aapt2_proguard: Option<&Path>,
    rune_proguard_rules: Option<&Path>,
    run_checked: F,
) -> Result<&'static str, CliError>
where
    F: Fn(&Path, &[OsString], &str) -> Result<(), CliError>,
{
    run_dex_compiler_with_libraries(
        config,
        toolchain,
        min_sdk,
        work_dir,
        dex_dir,
        classes_jar,
        &[],
        &[],
        aapt2_proguard,
        rune_proguard_rules,
        run_checked,
    )
}

/// Same as [`run_dex_compiler`], also dexing `library_jars` and appending `library_proguard_rules`
/// (from unpacked `.aar` `proguard.txt` files) ahead of consumer `config.proguard_rules` under R8.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_dex_compiler_with_libraries<F>(
    config: &ResolvedAndroidConfig,
    toolchain: &AndroidToolchain,
    min_sdk: u32,
    work_dir: &Path,
    dex_dir: &Path,
    classes_jar: &Path,
    library_jars: &[PathBuf],
    library_proguard_rules: &[PathBuf],
    aapt2_proguard: Option<&Path>,
    rune_proguard_rules: Option<&Path>,
    run_checked: F,
) -> Result<&'static str, CliError>
where
    F: Fn(&Path, &[OsString], &str) -> Result<(), CliError>,
{
    if config.minify {
        match (toolchain.java.as_deref(), toolchain.d8_jar.as_deref()) {
            (Some(java), Some(d8_jar)) => {
                let probe_args = build_r8_version_probe_args(d8_jar);
                match Command::new(java)
                    .args(&probe_args)
                    .stdin(Stdio::null())
                    .output()
                {
                    Ok(out) if out.status.success() => {
                        let mut extra_rules = Vec::with_capacity(
                            library_proguard_rules.len() + config.proguard_rules.len(),
                        );
                        extra_rules.extend(library_proguard_rules.iter().cloned());
                        extra_rules.extend(config.proguard_rules.iter().cloned());
                        let pg_files = assemble_r8_proguard_files(
                            work_dir,
                            aapt2_proguard,
                            rune_proguard_rules,
                            &extra_rules,
                        )?;
                        println!("Shrinking and dexing bytecode with R8...");
                        let r8_args = build_r8_args_with_libraries(
                            d8_jar,
                            &toolchain.android_jar,
                            min_sdk,
                            dex_dir,
                            &pg_files,
                            classes_jar,
                            &toolchain.kotlin_stdlib_jar,
                            library_jars,
                        );
                        run_checked(java, &r8_args, "r8")?;
                        return Ok("r8");
                    }
                    Ok(out) => {
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        let detail = stderr.lines().next().unwrap_or("non-zero exit").trim();
                        eprintln!(
                            "warning: `--minify` requested, but `com.android.tools.r8.R8` in {} is unavailable ({detail}); falling back to `d8`",
                            d8_jar.display()
                        );
                    }
                    Err(err) => {
                        eprintln!(
                            "warning: `--minify` requested, but failed to execute `{}` ({err}); falling back to `d8`",
                            java.display()
                        );
                    }
                }
            }
            (None, _) => {
                eprintln!(
                    "warning: `--minify` requested, but `java` was not found in JAVA_HOME/bin or PATH; falling back to `d8`"
                );
            }
            (_, None) => {
                eprintln!(
                    "warning: `--minify` requested, but `lib/d8.jar` was not found under {}; falling back to `d8`",
                    toolchain.build_tools_dir.display()
                );
            }
        }
    }

    let d8_args = build_d8_args_with_libraries(
        &toolchain.android_jar,
        min_sdk,
        dex_dir,
        classes_jar,
        &toolchain.kotlin_stdlib_jar,
        library_jars,
    );
    run_checked(&toolchain.d8, &d8_args, "d8")?;
    Ok("d8")
}

/// Collects `classes.dex`, `classes2.dex`, ... emitted into `dex_dir` in numeric order.
pub(crate) fn collect_dex_files(dex_dir: &Path, dex_tool: &str) -> Result<Vec<PathBuf>, CliError> {
    let mut dex: Vec<(u32, PathBuf)> = Vec::new();
    for entry in fs::read_dir(dex_dir)
        .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", dex_dir.display())))?
    {
        let entry = entry
            .map_err(|err| error_fmt(format_args!("failed to read {}: {err}", dex_dir.display())))?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Some(mid) = name
            .strip_prefix("classes")
            .and_then(|s| s.strip_suffix(".dex"))
        {
            let meta = crate::fs_safe::non_symlink_metadata(&path)?;
            if !meta.is_file() {
                continue;
            }
            let order = if mid.is_empty() {
                1
            } else {
                mid.parse::<u32>().unwrap_or(u32::MAX)
            };
            dex.push((order, path));
        }
    }
    rune_core::sort::small_sort_unstable_by(&mut dex, |a, b| (a.0, &a.1) < (b.0, &b.1));
    if dex.is_empty() {
        return Err(error_fmt(format_args!(
            "`{dex_tool}` produced no `classes*.dex` files in {}",
            dex_dir.display()
        )));
    }
    Ok(dex.into_iter().map(|(_, p)| p).collect())
}
