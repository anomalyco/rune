//! Cross-platform Android SDK, NDK, build-tools, JDK, and Kotlin toolchain discovery.

use std::cmp::Ordering;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::android::{AndroidAbi, HostOs};
use crate::args::error_fmt;
use crate::config::strip_windows_verbatim;

/// Snapshot of environment variables used to discover Android, JDK, and Kotlin tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolEnv {
    pub android_home: Option<PathBuf>,
    pub android_sdk_root: Option<PathBuf>,
    pub android_ndk_latest_home: Option<PathBuf>,
    pub android_ndk_home: Option<PathBuf>,
    pub java_home: Option<PathBuf>,
    pub kotlin_home: Option<PathBuf>,
    pub path_dirs: Vec<PathBuf>,
}

impl ToolEnv {
    pub fn from_env() -> Self {
        let path_dirs = env::var_os("PATH")
            .map(|raw| env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()).collect())
            .unwrap_or_default();
        Self {
            android_home: env_path("ANDROID_HOME"),
            android_sdk_root: env_path("ANDROID_SDK_ROOT"),
            android_ndk_latest_home: env_path("ANDROID_NDK_LATEST_HOME"),
            android_ndk_home: env_path("ANDROID_NDK_HOME"),
            java_home: env_path("JAVA_HOME"),
            kotlin_home: env_path("KOTLIN_HOME"),
            path_dirs,
        }
    }
}

/// Discovered Android SDK/NDK, Kotlin, and JDK tool paths for a specific host OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidToolchain {
    pub host: HostOs,
    pub sdk_dir: PathBuf,
    pub ndk_dir: PathBuf,
    pub ndk_bin_dir: PathBuf,
    pub android_jar: PathBuf,
    pub platform_api: u32,
    pub build_tools_dir: PathBuf,
    pub build_tools_version: String,
    pub aapt2: PathBuf,
    pub d8: PathBuf,
    pub d8_jar: Option<PathBuf>,
    pub zipalign: PathBuf,
    pub apksigner: PathBuf,
    pub adb: Option<PathBuf>,
    pub llvm_ar: PathBuf,
    pub llvm_nm: PathBuf,
    pub llvm_readelf: PathBuf,
    pub llvm_strip: Option<PathBuf>,
    pub kotlinc: PathBuf,
    pub kotlin_stdlib_jar: PathBuf,
    pub java: Option<PathBuf>,
    pub javac: Option<PathBuf>,
    pub keytool: Option<PathBuf>,
}

/// Target-specific NDK compiler and archiver paths for one `AndroidAbi`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NdkAbiTools {
    pub abi: AndroidAbi,
    pub clang: PathBuf,
    pub clang_api: u32,
    pub ar: PathBuf,
}

impl AndroidToolchain {
    /// Resolves the NDK clang wrapper for `(abi, min_sdk)` inside `ndk_bin_dir`.
    ///
    /// Selection preference:
    /// 1. Exact API match `api == min_sdk` (lowest filename extension rank on Windows).
    /// 2. Highest API `< min_sdk` (guarantees no symbols newer than `min_sdk`).
    /// 3. Lowest available API `> min_sdk`.
    pub fn resolve_ndk_abi_tools(
        &self,
        abi: AndroidAbi,
        min_sdk: u32,
    ) -> Result<NdkAbiTools, CliError> {
        let prefix = abi.ndk_clang_prefix();
        let entries = fs::read_dir(&self.ndk_bin_dir).map_err(|err| {
            error_fmt(format_args!(
                "failed to read NDK bin directory {}: {err}",
                self.ndk_bin_dir.display()
            ))
        })?;

        let mut candidates: Vec<(u32, u8, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            if let Some((api, rank)) = self.host.parse_ndk_clang_filename(&name, prefix) {
                candidates.push((api, rank, path));
            }
        }

        if candidates.is_empty() {
            return Err(error_fmt(format_args!(
                "Android NDK clang wrapper not found for {abi} (`{prefix}*-clang`) in {}",
                self.ndk_bin_dir.display()
            )));
        }

        // Exact match first, then highest <= min_sdk, then lowest > min_sdk.
        let picked = candidates
            .iter()
            .filter(|(api, _, _)| *api == min_sdk)
            .min_by_key(|(_, rank, path)| (*rank, path.clone()))
            .or_else(|| {
                candidates
                    .iter()
                    .filter(|(api, _, _)| *api < min_sdk)
                    .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .min_by_key(|(api, rank, path)| (*api, *rank, path.clone()))
            })
            .cloned()
            .ok_or_else(|| {
                error_fmt(format_args!(
                    "Android NDK clang wrapper not found for {abi} in {}",
                    self.ndk_bin_dir.display()
                ))
            })?;

        Ok(NdkAbiTools {
            abi,
            clang: picked.2,
            clang_api: picked.0,
            ar: self.llvm_ar.clone(),
        })
    }

    pub fn require_adb(&self) -> Result<&Path, CliError> {
        self.adb.as_deref().ok_or_else(|| {
            error_fmt(format_args!(
                "`adb` not found in {}/platform-tools or PATH (install Android SDK Platform-Tools)",
                self.sdk_dir.display()
            ))
        })
    }

    pub fn require_javac(&self) -> Result<&Path, CliError> {
        self.javac.as_deref().ok_or_else(|| {
            CliError::new(
                "`javac` not found in JAVA_HOME/bin or PATH (required to compile Java sources / generated R.java; install a JDK 11+)",
            )
        })
    }

    pub fn require_keytool(&self) -> Result<&Path, CliError> {
        self.keytool.as_deref().ok_or_else(|| {
            CliError::new(
                "`keytool` not found in JAVA_HOME/bin or PATH (required to create a debug keystore; install a JDK or pass an existing `--keystore`)",
            )
        })
    }
}

/// Discovers the full Android build toolchain for `host`.
pub fn discover_toolchain(
    host: HostOs,
    sdk_override: Option<&Path>,
    ndk_override: Option<&Path>,
    compile_sdk: Option<u32>,
    env: &ToolEnv,
) -> Result<AndroidToolchain, CliError> {
    let sdk_dir = resolve_sdk_dir(sdk_override, env)?;
    let ndk_dir = resolve_ndk_dir(ndk_override, &sdk_dir, env)?;
    let ndk_bin_dir = resolve_ndk_bin_dir(host, &ndk_dir)?;

    let llvm_ar = find_required_tool(&ndk_bin_dir, &host.exe_candidates("llvm-ar"), "Android NDK")?;
    let llvm_nm = find_required_tool(&ndk_bin_dir, &host.exe_candidates("llvm-nm"), "Android NDK")?;
    let llvm_readelf =
        find_required_tool(&ndk_bin_dir, &host.exe_candidates("llvm-readelf"), "Android NDK")?;
    let llvm_strip = find_tool_in_dir(&ndk_bin_dir, &host.exe_candidates("llvm-strip"));

    let (platform_api, android_jar) = resolve_platform_jar(&sdk_dir, compile_sdk)?;
    let bt = resolve_build_tools(host, &sdk_dir)?;

    let adb_candidates = host.exe_candidates("adb");
    let adb = find_tool_in_dir(&sdk_dir.join("platform-tools"), &adb_candidates)
        .or_else(|| find_tool_in_dirs(&env.path_dirs, &adb_candidates));

    let kotlinc = resolve_kotlinc(host, env)?;
    let kotlin_stdlib_jar = resolve_kotlin_stdlib(&kotlinc, env).ok_or_else(|| {
        error_fmt(format_args!(
            "`kotlin-stdlib.jar` not found for `kotlinc` at {} (checked `KOTLIN_HOME/lib/kotlin-stdlib.jar`, `KOTLIN_HOME/libexec/lib/kotlin-stdlib.jar`, and relative to `kotlinc`); set `KOTLIN_HOME` or install a complete Kotlin compiler distribution",
            kotlinc.display()
        ))
    })?;

    let java = resolve_jdk_tool(host, "java", env);
    let javac = resolve_jdk_tool(host, "javac", env);
    let keytool = resolve_jdk_tool(host, "keytool", env);

    Ok(AndroidToolchain {
        host,
        sdk_dir,
        ndk_dir,
        ndk_bin_dir,
        android_jar,
        platform_api,
        build_tools_dir: bt.dir,
        build_tools_version: bt.version,
        aapt2: bt.aapt2,
        d8: bt.d8,
        d8_jar: bt.d8_jar,
        zipalign: bt.zipalign,
        apksigner: bt.apksigner,
        adb,
        llvm_ar,
        llvm_nm,
        llvm_readelf,
        llvm_strip,
        kotlinc,
        kotlin_stdlib_jar,
        java,
        javac,
        keytool,
    })
}

fn resolve_sdk_dir(sdk_override: Option<&Path>, env: &ToolEnv) -> Result<PathBuf, CliError> {
    let candidate = sdk_override
        .map(Path::to_path_buf)
        .or_else(|| env.android_home.clone())
        .or_else(|| env.android_sdk_root.clone())
        .ok_or_else(|| {
            CliError::new(
                "Android SDK not found: set `ANDROID_HOME` (or `ANDROID_SDK_ROOT`) or pass `--sdk <dir>`",
            )
        })?;
    if !candidate.is_dir() {
        return Err(error_fmt(format_args!(
            "Android SDK directory does not exist: {}",
            candidate.display()
        )));
    }
    Ok(candidate)
}

fn resolve_ndk_dir(
    ndk_override: Option<&Path>,
    sdk_dir: &Path,
    env: &ToolEnv,
) -> Result<PathBuf, CliError> {
    if let Some(explicit) = ndk_override
        .map(Path::to_path_buf)
        .or_else(|| env.android_ndk_latest_home.clone())
        .or_else(|| env.android_ndk_home.clone())
    {
        if !explicit.is_dir() {
            return Err(error_fmt(format_args!(
                "Android NDK directory does not exist: {}",
                explicit.display()
            )));
        }
        return Ok(explicit);
    }

    let ndk_parent = sdk_dir.join("ndk");
    if ndk_parent.is_dir() {
        let mut versions: Vec<(String, PathBuf, usize)> = Vec::new();
        if let Ok(entries) = fs::read_dir(&ndk_parent) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir()
                    && let Some(name) = entry.file_name().to_str()
                {
                    let idx = versions.len();
                    versions.push((name.to_string(), path, idx));
                }
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut versions, |a, b| {
            cmp_version_str(&a.0, &b.0)
                .then_with(|| a.2.cmp(&b.2))
                .is_lt()
        });
        if let Some((_, latest, _)) = versions.pop() {
            return Ok(latest);
        }
    }

    Err(error_fmt(format_args!(
        "Android NDK not found under {}/ndk (set `ANDROID_NDK_LATEST_HOME`, `ANDROID_NDK_HOME`, or pass `--ndk <dir>`)",
        sdk_dir.display()
    )))
}

fn resolve_ndk_bin_dir(host: HostOs, ndk_dir: &Path) -> Result<PathBuf, CliError> {
    let prebuilt_root = ndk_dir.join("toolchains").join("llvm").join("prebuilt");
    for tag in host.ndk_prebuilt_tags() {
        let candidate = prebuilt_root.join(tag).join("bin");
        if candidate.is_dir() {
            return Ok(candidate);
        }
    }
    Err(error_fmt(format_args!(
        "Android NDK LLVM prebuilt toolchain not found for {} under {} (expected one of: {})",
        host.as_str(),
        prebuilt_root.display(),
        host.ndk_prebuilt_tags().join(", ")
    )))
}

fn resolve_platform_jar(sdk_dir: &Path, compile_sdk: Option<u32>) -> Result<(u32, PathBuf), CliError> {
    let platforms_dir = sdk_dir.join("platforms");
    if let Some(api) = compile_sdk {
        let jar = platforms_dir.join(format!("android-{api}")).join("android.jar");
        if jar.is_file() {
            return Ok((api, jar));
        }
        return Err(error_fmt(format_args!(
            "Android SDK platform android-{api} (`android.jar`) not found under {}",
            platforms_dir.display()
        )));
    }

    let mut found: Vec<(u32, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&platforms_dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
                continue;
            };
            let Some(api_str) = name.strip_prefix("android-") else {
                continue;
            };
            let Ok(api) = api_str.parse::<u32>() else {
                continue;
            };
            let jar = entry.path().join("android.jar");
            if jar.is_file() {
                found.push((api, jar));
            }
        }
    }

    rune_core::sort::sort_by_u64_key_stable(&mut found, |(api, _)| u64::from(*api));
    found.pop().ok_or_else(|| {
        error_fmt(format_args!(
            "no Android SDK platform (`platforms/android-*/android.jar`) found under {}",
            sdk_dir.display()
        ))
    })
}

struct DiscoveredBuildTools {
    dir: PathBuf,
    version: String,
    aapt2: PathBuf,
    d8: PathBuf,
    d8_jar: Option<PathBuf>,
    zipalign: PathBuf,
    apksigner: PathBuf,
}

fn resolve_build_tools(host: HostOs, sdk_dir: &Path) -> Result<DiscoveredBuildTools, CliError> {
    let bt_root = sdk_dir.join("build-tools");
    let mut dirs: Vec<(String, PathBuf, usize)> = Vec::new();
    if let Ok(entries) = fs::read_dir(&bt_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir()
                && let Some(name) = entry.file_name().to_str()
            {
                let idx = dirs.len();
                dirs.push((name.to_string(), path, idx));
            }
        }
    }

    if dirs.is_empty() {
        return Err(error_fmt(format_args!(
            "no Android SDK build-tools found under {} (install e.g. `build-tools;35.0.0`)",
            bt_root.display()
        )));
    }

    rune_core::sort::small_sort_unstable_by(&mut dirs, |a, b| {
        cmp_version_str(&a.0, &b.0)
            .then_with(|| a.2.cmp(&b.2))
            .is_lt()
    });

    let aapt2_names = host.exe_candidates("aapt2");
    let d8_names = host.script_candidates("d8");
    let zipalign_names = host.exe_candidates("zipalign");
    let apksigner_names = host.script_candidates("apksigner");

    let mut newest_missing: Option<(String, Vec<&'static str>)> = None;
    for (version, dir, _) in dirs.into_iter().rev() {
        let aapt2 = find_tool_in_dir(&dir, &aapt2_names);
        let d8 = find_tool_in_dir(&dir, &d8_names);
        let zipalign = find_tool_in_dir(&dir, &zipalign_names);
        let apksigner = find_tool_in_dir(&dir, &apksigner_names);
        if let (Some(aapt2), Some(d8), Some(zipalign), Some(apksigner)) =
            (aapt2, d8, zipalign, apksigner)
        {
            let d8_jar_candidate = dir.join("lib").join("d8.jar");
            let d8_jar = d8_jar_candidate.is_file().then_some(d8_jar_candidate);
            return Ok(DiscoveredBuildTools {
                dir,
                version,
                aapt2,
                d8,
                d8_jar,
                zipalign,
                apksigner,
            });
        }
        if newest_missing.is_none() {
            let mut missing = Vec::new();
            if find_tool_in_dir(&dir, &aapt2_names).is_none() { missing.push("aapt2"); }
            if find_tool_in_dir(&dir, &d8_names).is_none() { missing.push("d8"); }
            if find_tool_in_dir(&dir, &zipalign_names).is_none() { missing.push("zipalign"); }
            if find_tool_in_dir(&dir, &apksigner_names).is_none() { missing.push("apksigner"); }
            newest_missing = Some((version, missing));
        }
    }

    let (ver, missing) = newest_missing.unwrap_or_else(|| ("unknown".to_string(), vec!["aapt2"]));
    Err(error_fmt(format_args!(
        "Android SDK build-tools {ver} under {} is missing required tool(s): {}",
        bt_root.display(),
        missing.join(", ")
    )))
}

fn resolve_kotlinc(host: HostOs, env: &ToolEnv) -> Result<PathBuf, CliError> {
    let candidates = host.script_candidates("kotlinc");
    if let Some(kotlin_home) = &env.kotlin_home {
        for sub in ["bin", "libexec/bin"] {
            if let Some(found) = find_tool_in_dir(&kotlin_home.join(sub), &candidates) {
                return Ok(found);
            }
        }
    }
    find_tool_in_dirs(&env.path_dirs, &candidates).ok_or_else(|| {
        CliError::new(
            "`kotlinc` not found in KOTLIN_HOME or PATH (install the Kotlin command-line compiler)",
        )
    })
}

/// Locates `kotlin-stdlib.jar` from `KOTLIN_HOME` or relative to `kotlinc` (following symlinks).
pub fn resolve_kotlin_stdlib(kotlinc: &Path, env: &ToolEnv) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = &env.kotlin_home {
        roots.push(home.clone());
    }
    if let Some(parent_root) = kotlinc.parent().and_then(Path::parent) {
        roots.push(parent_root.to_path_buf());
    }
    if let Ok(canon) = fs::canonicalize(kotlinc) {
        let canon = strip_windows_verbatim(canon);
        if let Some(parent_root) = canon.parent().and_then(Path::parent) {
            let root = parent_root.to_path_buf();
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }

    for root in roots {
        for rel in ["lib/kotlin-stdlib.jar", "libexec/lib/kotlin-stdlib.jar"] {
            let candidate = root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn resolve_jdk_tool(host: HostOs, base: &str, env: &ToolEnv) -> Option<PathBuf> {
    let candidates = host.exe_candidates(base);
    if let Some(java_home) = &env.java_home {
        if let Some(found) = find_tool_in_dir(&java_home.join("bin"), &candidates) {
            return Some(found);
        }
    }
    find_tool_in_dirs(&env.path_dirs, &candidates)
}

fn find_required_tool(dir: &Path, candidates: &[String], owner: &str) -> Result<PathBuf, CliError> {
    find_tool_in_dir(dir, candidates).ok_or_else(|| {
        let first = candidates.first().map(String::as_str).unwrap_or("tool");
        error_fmt(format_args!(
            "{owner} tool `{first}` not found in {}",
            dir.display()
        ))
    })
}

fn find_tool_in_dir(dir: &Path, candidates: &[String]) -> Option<PathBuf> {
    for name in candidates {
        let path = dir.join(name);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

fn find_tool_in_dirs(dirs: &[PathBuf], candidates: &[String]) -> Option<PathBuf> {
    for dir in dirs {
        if let Some(found) = find_tool_in_dir(dir, candidates) {
            return Some(found);
        }
    }
    None
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Compares dotted SDK/NDK version strings naturally (`35.0.0` > `35.0.0-rc3` > `34.0.0` > `9.0.0`).
pub fn cmp_version_str(a: &str, b: &str) -> Ordering {
    let (a_main, a_pre) = split_prerelease(a);
    let (b_main, b_pre) = split_prerelease(b);

    let a_nums: Vec<VersionPart<'_>> = a_main.split('.').map(parse_version_part).collect();
    let b_nums: Vec<VersionPart<'_>> = b_main.split('.').map(parse_version_part).collect();
    let len = a_nums.len().max(b_nums.len());
    for i in 0..len {
        let pa = a_nums.get(i).copied().unwrap_or(VersionPart::Num(0));
        let pb = b_nums.get(i).copied().unwrap_or(VersionPart::Num(0));
        let ord = cmp_version_part(pa, pb);
        if ord != Ordering::Equal {
            return ord;
        }
    }

    match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(ap), Some(bp)) => ap.cmp(bp),
    }
}

#[derive(Clone, Copy)]
enum VersionPart<'a> {
    Num(u64),
    Text(&'a str),
}

fn parse_version_part(part: &str) -> VersionPart<'_> {
    match part.parse::<u64>() {
        Ok(n) => VersionPart::Num(n),
        Err(_) => VersionPart::Text(part),
    }
}

fn cmp_version_part(a: VersionPart<'_>, b: VersionPart<'_>) -> Ordering {
    match (a, b) {
        (VersionPart::Num(x), VersionPart::Num(y)) => x.cmp(&y),
        (VersionPart::Num(_), VersionPart::Text(_)) => Ordering::Greater,
        (VersionPart::Text(_), VersionPart::Num(_)) => Ordering::Less,
        (VersionPart::Text(x), VersionPart::Text(y)) => x.cmp(y),
    }
}

fn split_prerelease(s: &str) -> (&str, Option<&str>) {
    match s.split_once('-') {
        Some((main, pre)) => (main, Some(pre)),
        None => (s, None),
    }
}