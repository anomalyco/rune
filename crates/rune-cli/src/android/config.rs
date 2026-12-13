//! Configuration loading and precedence merging for `rune android`:
//! defaults < `[package.metadata.rune.android]` < `rune.toml` `[android]` < env < CLI flags.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use toml_edit::{Item, TableLike};

use crate::CliError;
use crate::android::{AndroidAbi, AndroidBuildArgs};
use crate::args::error_fmt;
use crate::config::{find_manifest, load_crate_meta, parse_toml};

/// Environment variable overrides for Android release signing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SigningEnv {
    pub keystore: Option<PathBuf>,
    pub store_pass: Option<String>,
    pub key_alias: Option<String>,
    pub key_pass: Option<String>,
}

impl SigningEnv {
    pub fn from_env() -> Self {
        Self {
            keystore: non_empty_env_path("RUNE_ANDROID_KEYSTORE"),
            store_pass: non_empty_env_string("RUNE_ANDROID_STORE_PASS")
                .or_else(|| non_empty_env_string("RUNE_ANDROID_KEYSTORE_PASS")),
            key_alias: non_empty_env_string("RUNE_ANDROID_KEY_ALIAS"),
            key_pass: non_empty_env_string("RUNE_ANDROID_KEY_PASS"),
        }
    }
}

/// Raw signing inputs before resolving default debug keystore path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RawSigningInputs {
    pub keystore: Option<PathBuf>,
    pub store_pass: Option<String>,
    pub key_alias: Option<String>,
    pub key_pass: Option<String>,
}

/// Concrete APK signing configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigningConfig {
    Debug {
        keystore: PathBuf,
    },
    Release {
        keystore: PathBuf,
        store_pass: String,
        key_alias: String,
        key_pass: String,
    },
}

impl RawSigningInputs {
    /// Resolves debug vs release signing and validates required release credentials.
    pub fn resolve(&self, default_debug_keystore: PathBuf) -> Result<SigningConfig, CliError> {
        let Some(keystore) = self.keystore.clone() else {
            if self.store_pass.is_some() || self.key_alias.is_some() || self.key_pass.is_some() {
                return Err(CliError::new(
                    "release signing credential provided without a keystore path (pass `--keystore <file>` or set `RUNE_ANDROID_KEYSTORE`)",
                ));
            }
            return Ok(SigningConfig::Debug {
                keystore: default_debug_keystore,
            });
        };

        let store_pass = self.store_pass.clone().ok_or_else(|| {
            CliError::new(
                "release signing requires a keystore password (pass `--store-pass <pass>` or set `RUNE_ANDROID_STORE_PASS`)",
            )
        })?;
        let key_alias = self.key_alias.clone().ok_or_else(|| {
            CliError::new(
                "release signing requires a key alias (pass `--key-alias <alias>` or set `RUNE_ANDROID_KEY_ALIAS`)",
            )
        })?;
        let key_pass = self.key_pass.clone().unwrap_or_else(|| store_pass.clone());

        Ok(SigningConfig::Release {
            keystore,
            store_pass,
            key_alias,
            key_pass,
        })
    }
}

/// Settings loaded from `[package.metadata.rune.android]` or `rune.toml` `[android]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileAndroidConfig {
    pub package: Option<String>,
    pub features: Option<Vec<String>>,
    pub no_default_features: Option<bool>,
    pub release: Option<bool>,
    pub compress_native_libs: Option<bool>,
    pub minify: Option<bool>,
    pub compact: Option<bool>,
    pub proguard_rules: Option<Vec<PathBuf>>,
    pub abis: Option<Vec<AndroidAbi>>,
    pub split_per_abi: Option<bool>,
    pub manifest: Option<PathBuf>,
    pub res: Option<PathBuf>,
    pub sources: Option<Vec<PathBuf>>,
    pub rune_kotlin_dir: Option<PathBuf>,
    pub min_sdk: Option<u32>,
    pub compile_sdk: Option<u32>,
    pub out_dir: Option<PathBuf>,
    pub lib_name: Option<String>,
    pub activity: Option<String>,
    pub keystore: Option<PathBuf>,
    pub key_alias: Option<String>,
}

/// Fully merged Android packaging configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAndroidConfig {
    pub manifest_path: PathBuf,
    pub crate_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub package: String,
    pub features: Vec<String>,
    pub no_default_features: bool,
    pub release: bool,
    pub compress_native_libs: bool,
    pub minify: bool,
    pub proguard_rules: Vec<PathBuf>,
    pub abis: Vec<AndroidAbi>,
    pub abis_explicit: bool,
    pub split_per_abi: bool,
    pub android_manifest: PathBuf,
    pub res_dir: Option<PathBuf>,
    pub res_explicit: bool,
    pub sources: Vec<PathBuf>,
    pub rune_kotlin_dir: Option<PathBuf>,
    pub min_sdk: Option<u32>,
    pub compile_sdk: Option<u32>,
    pub sdk_dir: Option<PathBuf>,
    pub ndk_dir: Option<PathBuf>,
    pub target_dir: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub lib_name: Option<String>,
    pub activity: Option<String>,
    pub signing: RawSigningInputs,
    pub skip_so_check: bool,
    pub require_symbols: Vec<String>,
    pub dry_run: bool,
}

/// Resolves effective Android build configuration using the current process environment.
pub fn resolve_android_config(
    args: &AndroidBuildArgs,
    cwd: &Path,
) -> Result<ResolvedAndroidConfig, CliError> {
    let signing_env = SigningEnv::from_env();
    resolve_android_config_with_env(args, cwd, &signing_env)
}

/// Resolves effective Android build configuration with an injected signing environment (testable).
pub fn resolve_android_config_with_env(
    args: &AndroidBuildArgs,
    cwd: &Path,
    signing_env: &SigningEnv,
) -> Result<ResolvedAndroidConfig, CliError> {
    let initial_manifest = find_manifest(args.manifest_path.as_deref(), cwd)?;
    let member_manifest = resolve_target_manifest(&initial_manifest, args.package.as_deref())?;
    let meta = load_crate_meta(&member_manifest)?;

    let mut merged = load_cargo_android_metadata(&meta.manifest_path, &meta.crate_dir)?;
    if let Some(rune_cfg) = load_rune_toml_android(&meta.crate_dir, &meta.workspace_root)? {
        apply_overlay(&mut merged, rune_cfg);
    }

    let package = args
        .package
        .clone()
        .or(merged.package)
        .unwrap_or_else(|| meta.package_name.clone());

    let mut features = merged.features.unwrap_or_default();
    for feat in &args.features {
        if !features.contains(feat) {
            features.push(feat.clone());
        }
    }

    let no_default_features = args.no_default_features || merged.no_default_features.unwrap_or(false);
    let release = args.release || merged.release.unwrap_or(false);
    let compress_native_libs =
        args.compress_native_libs || args.compact || merged.compress_native_libs.unwrap_or(false);
    let minify = args.minify || args.compact || merged.minify.unwrap_or(false);
    let split_per_abi = args.split_per_abi || merged.split_per_abi.unwrap_or(false);
    let mut proguard_rules = merged.proguard_rules.unwrap_or_default();
    for rules in &args.proguard_rules {
        let resolved = resolve_relative(cwd, rules);
        if !proguard_rules.contains(&resolved) {
            proguard_rules.push(resolved);
        }
    }

    let (abis, abis_explicit) = if !args.abis.is_empty() {
        (dedup_abis(&args.abis), true)
    } else if let Some(cfg_abis) = merged.abis {
        (dedup_abis(&cfg_abis), true)
    } else {
        (vec![AndroidAbi::X86_64], false)
    };

    let android_manifest = args
        .android_manifest
        .as_deref()
        .map(|p| resolve_relative(cwd, p))
        .or(merged.manifest)
        .unwrap_or_else(|| meta.crate_dir.join("AndroidManifest.xml"));

    let (res_dir, res_explicit) = if let Some(cli_res) = args.res_dir.as_deref() {
        (Some(resolve_relative(cwd, cli_res)), true)
    } else if let Some(cfg_res) = merged.res {
        (Some(cfg_res), true)
    } else {
        let default_res = meta.crate_dir.join("res");
        if default_res.is_dir() {
            (Some(default_res), false)
        } else {
            (None, false)
        }
    };

    let mut sources = merged.sources.unwrap_or_default();
    for src in &args.sources {
        let resolved = resolve_relative(cwd, src);
        if !sources.contains(&resolved) {
            sources.push(resolved);
        }
    }

    let rune_kotlin_dir = args
        .rune_kotlin_dir
        .as_deref()
        .map(|p| resolve_relative(cwd, p))
        .or(merged.rune_kotlin_dir);

    let min_sdk = args.min_sdk.or(merged.min_sdk);
    let compile_sdk = args.compile_sdk.or(merged.compile_sdk);
    let sdk_dir = args.sdk_dir.as_deref().map(|p| resolve_relative(cwd, p));
    let ndk_dir = args.ndk_dir.as_deref().map(|p| resolve_relative(cwd, p));
    let target_dir = args.target_dir.as_deref().map(|p| resolve_relative(cwd, p));
    let out_dir = args
        .out_dir
        .as_deref()
        .map(|p| resolve_relative(cwd, p))
        .or(merged.out_dir);
    let lib_name = args.lib_name.clone().or(merged.lib_name);
    let activity = merged.activity;

    let signing = RawSigningInputs {
        keystore: args
            .keystore
            .as_deref()
            .map(|p| resolve_relative(cwd, p))
            .or_else(|| signing_env.keystore.as_deref().map(|p| resolve_relative(cwd, p)))
            .or(merged.keystore),
        store_pass: args.store_pass.clone().or_else(|| signing_env.store_pass.clone()),
        key_alias: args
            .key_alias
            .clone()
            .or_else(|| signing_env.key_alias.clone())
            .or(merged.key_alias),
        key_pass: args.key_pass.clone().or_else(|| signing_env.key_pass.clone()),
    };

    let mut require_symbols = vec!["JNI_OnLoad".to_string()];
    for sym in &args.require_symbols {
        if !require_symbols.contains(sym) {
            require_symbols.push(sym.clone());
        }
    }

    Ok(ResolvedAndroidConfig {
        manifest_path: meta.manifest_path,
        crate_dir: meta.crate_dir,
        workspace_root: meta.workspace_root,
        package,
        features,
        no_default_features,
        release,
        compress_native_libs,
        minify,
        proguard_rules,
        abis,
        abis_explicit,
        split_per_abi,
        android_manifest,
        res_dir,
        res_explicit,
        sources,
        rune_kotlin_dir,
        min_sdk,
        compile_sdk,
        sdk_dir,
        ndk_dir,
        target_dir,
        out_dir,
        lib_name,
        activity,
        signing,
        skip_so_check: args.skip_so_check,
        require_symbols,
        dry_run: args.dry_run,
    })
}

/// Resolves the member crate `Cargo.toml` when `manifest_path` is a virtual workspace manifest
/// (no `[package]` table) or when `-p <package>` targets another member of the same workspace.
fn resolve_target_manifest(
    manifest_path: &Path,
    cli_package: Option<&str>,
) -> Result<PathBuf, CliError> {
    let text = fs::read_to_string(manifest_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read {}: {err}",
            manifest_path.display()
        ))
    })?;
    let doc = parse_toml(&text, manifest_path)?;
    let manifest_dir = manifest_path
        .parent()
        .ok_or_else(|| CliError::new("manifest path has no parent directory"))?;

    if let Some(pkg_name) = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("name"))
        .and_then(Item::as_str)
    {
        let Some(requested) = cli_package else {
            return Ok(manifest_path.to_path_buf());
        };
        if requested == pkg_name {
            return Ok(manifest_path.to_path_buf());
        }
        let ws_root = crate::config::find_workspace_root(manifest_dir)?;
        let ws_manifest = ws_root.join("Cargo.toml");
        if ws_manifest.is_file() {
            let ws_text = fs::read_to_string(&ws_manifest).map_err(|err| {
                error_fmt(format_args!(
                    "failed to read {}: {err}",
                    ws_manifest.display()
                ))
            })?;
            let ws_doc = parse_toml(&ws_text, &ws_manifest)?;
            if ws_doc.get("workspace").is_some() {
                if let Some(found) = find_workspace_member_by_name(&ws_root, &ws_doc, requested)? {
                    return Ok(found);
                }
            }
        }
        return Ok(manifest_path.to_path_buf());
    }

    if doc.get("workspace").is_none() {
        return Ok(manifest_path.to_path_buf());
    }

    // Virtual workspace: allow `-p <package>` or `[android].package` in workspace `rune.toml`.
    let requested = match cli_package {
        Some(p) => Some(p.to_string()),
        None => load_rune_toml_android(manifest_dir, manifest_dir)?.and_then(|cfg| cfg.package),
    };

    let members = collect_workspace_member_packages(manifest_dir, &doc)?;
    if let Some(target_pkg) = requested {
        if let Some((_, path)) = members.iter().find(|(name, _)| name == &target_pkg) {
            return Ok(path.clone());
        }
        let available: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
        return Err(error_fmt(format_args!(
            "package `{target_pkg}` not found in workspace {} (available members: {})",
            manifest_path.display(),
            if available.is_empty() {
                "none".to_string()
            } else {
                available.join(", ")
            }
        )));
    }

    if members.len() == 1 {
        return Ok(members[0].1.clone());
    }

    let available: Vec<&str> = members.iter().map(|(n, _)| n.as_str()).collect();
    Err(error_fmt(format_args!(
        "{} is a virtual workspace with no [package] table; pass `-p <package>` or `--manifest-path <crate>/Cargo.toml` (available members: {})",
        manifest_path.display(),
        if available.is_empty() {
            "none".to_string()
        } else {
            available.join(", ")
        }
    )))
}

fn find_workspace_member_by_name(
    ws_root: &Path,
    ws_doc: &toml_edit::DocumentMut,
    target_pkg: &str,
) -> Result<Option<PathBuf>, CliError> {
    let members = collect_workspace_member_packages(ws_root, ws_doc)?;
    Ok(members
        .into_iter()
        .find(|(name, _)| name == target_pkg)
        .map(|(_, path)| path))
}

fn collect_workspace_member_packages(
    ws_root: &Path,
    ws_doc: &toml_edit::DocumentMut,
) -> Result<Vec<(String, PathBuf)>, CliError> {
    let Some(ws) = ws_doc.get("workspace").and_then(Item::as_table_like) else {
        return Ok(Vec::new());
    };
    let member_patterns = match ws.get("members") {
        Some(item) => expect_string_array(item, "workspace.members", &ws_root.join("Cargo.toml"))?,
        None => Vec::new(),
    };
    let exclude_patterns = match ws.get("exclude") {
        Some(item) => expect_string_array(item, "workspace.exclude", &ws_root.join("Cargo.toml"))?,
        None => Vec::new(),
    };

    let mut manifest_paths = Vec::new();
    for pattern in &member_patterns {
        for dir in expand_ws_member_dirs(ws_root, pattern)? {
            let rel = dir
                .strip_prefix(ws_root)
                .unwrap_or(&dir)
                .to_string_lossy()
                .replace('\\', "/");
            let excluded = exclude_patterns.iter().any(|ex| {
                let norm = ex.replace('\\', "/").trim_matches('/').to_string();
                !norm.is_empty() && (rel == norm || rel.starts_with(&format!("{norm}/")))
            });
            let explicit = member_patterns.iter().any(|m| {
                let norm = m.replace('\\', "/").trim_matches('/').to_string();
                !norm.contains(['*', '?', '[']) && rel == norm
            });
            if excluded && !explicit {
                continue;
            }
            let manifest = dir.join("Cargo.toml");
            if manifest.is_file() && !manifest_paths.contains(&manifest) {
                manifest_paths.push(manifest);
            }
        }
    }

    let mut out = Vec::new();
    for path in manifest_paths {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(doc) = text.parse::<toml_edit::DocumentMut>() else {
            continue;
        };
        if let Some(name) = doc
            .get("package")
            .and_then(Item::as_table_like)
            .and_then(|p| p.get("name"))
            .and_then(Item::as_str)
        {
            out.push((name.to_string(), path));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn expand_ws_member_dirs(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, CliError> {
    let mut dirs = vec![root.to_path_buf()];
    for part in pattern
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
    {
        let mut next = Vec::new();
        for dir in dirs {
            if part.contains(['*', '?', '[']) {
                let Ok(entries) = fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if matches!(name_str.as_ref(), "target" | ".git" | "node_modules") {
                        continue;
                    }
                    if entry.file_type().is_ok_and(|ft| ft.is_dir())
                        && crate::glob::matches(&name_str, part)
                    {
                        next.push(entry.path());
                    }
                }
            } else {
                let child = dir.join(part);
                if child.is_dir() {
                    next.push(child);
                }
            }
        }
        dirs = next;
    }
    dirs.sort();
    dirs.dedup();
    Ok(dirs)
}

fn load_cargo_android_metadata(
    manifest_path: &Path,
    crate_dir: &Path,
) -> Result<FileAndroidConfig, CliError> {
    let text = fs::read_to_string(manifest_path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read {}: {err}",
            manifest_path.display()
        ))
    })?;
    let doc = parse_toml(&text, manifest_path)?;
    let Some(table) = doc
        .get("package")
        .and_then(Item::as_table_like)
        .and_then(|p| p.get("metadata"))
        .and_then(Item::as_table_like)
        .and_then(|m| m.get("rune"))
        .and_then(Item::as_table_like)
        .and_then(|r| r.get("android"))
        .and_then(Item::as_table_like)
    else {
        return Ok(FileAndroidConfig::default());
    };
    parse_android_table(table, manifest_path, crate_dir)
}

fn load_rune_toml_android(
    crate_dir: &Path,
    workspace_root: &Path,
) -> Result<Option<FileAndroidConfig>, CliError> {
    let crate_cfg = crate_dir.join("rune.toml");
    let (path, base_dir, text) = if let Some(text) = read_optional_file(&crate_cfg)? {
        (crate_cfg, crate_dir, text)
    } else if workspace_root != crate_dir {
        let ws_cfg = workspace_root.join("rune.toml");
        let Some(text) = read_optional_file(&ws_cfg)? else {
            return Ok(None);
        };
        (ws_cfg, workspace_root, text)
    } else {
        return Ok(None);
    };

    let doc = parse_toml(&text, &path)?;
    let Some(table) = doc.get("android").and_then(Item::as_table_like) else {
        return Ok(None);
    };
    parse_android_table(table, &path, base_dir).map(Some)
}

fn parse_android_table(
    table: &dyn TableLike,
    path: &Path,
    base_dir: &Path,
) -> Result<FileAndroidConfig, CliError> {
    let mut cfg = FileAndroidConfig::default();

    if let Some(item) = table.get("package") {
        cfg.package = Some(expect_string(item, "package", path)?);
    }
    if let Some(item) = table.get("features") {
        cfg.features = Some(expect_string_array(item, "features", path)?);
    }
    if let Some(item) = table.get("no_default_features") {
        cfg.no_default_features = Some(expect_bool(item, "no_default_features", path)?);
    }
    if let Some(item) = table.get("release") {
        cfg.release = Some(expect_bool(item, "release", path)?);
    }
    if let Some(item) = table.get("compress_native_libs") {
        cfg.compress_native_libs = Some(expect_bool(item, "compress_native_libs", path)?);
    }
    if let Some(item) = table.get("minify") {
        cfg.minify = Some(expect_bool(item, "minify", path)?);
    }
    if let Some(item) = table.get("compact") {
        cfg.compact = Some(expect_bool(item, "compact", path)?);
    }
    if let Some(item) = table.get("proguard_rules") {
        let raw = expect_string_array(item, "proguard_rules", path)?;
        cfg.proguard_rules = Some(raw.into_iter().map(|s| resolve_relative(base_dir, Path::new(&s))).collect());
    }
    if let Some(compact) = cfg.compact {
        cfg.compress_native_libs.get_or_insert(compact);
        cfg.minify.get_or_insert(compact);
    }
    if let Some(item) = table.get("abis") {
        let raw = expect_string_array(item, "abis", path)?;
        if raw.is_empty() {
            return Err(invalid_field(path, "abis", "must not be empty"));
        }
        let mut parsed = Vec::with_capacity(raw.len());
        for s in raw {
            let abi = AndroidAbi::parse(&s)?;
            if !parsed.contains(&abi) {
                parsed.push(abi);
            }
        }
        cfg.abis = Some(parsed);
    }
    if let Some(item) = table.get("split_per_abi") {
        cfg.split_per_abi = Some(expect_bool(item, "split_per_abi", path)?);
    }
    if let Some(item) = table.get("manifest") {
        let raw = expect_string(item, "manifest", path)?;
        cfg.manifest = Some(resolve_relative(base_dir, Path::new(&raw)));
    }
    if let Some(item) = table.get("res") {
        let raw = expect_string(item, "res", path)?;
        cfg.res = Some(resolve_relative(base_dir, Path::new(&raw)));
    }
    if let Some(item) = table.get("sources") {
        let raw = expect_string_array(item, "sources", path)?;
        cfg.sources = Some(
            raw.into_iter()
                .map(|s| resolve_relative(base_dir, Path::new(&s)))
                .collect(),
        );
    }
    if let Some(item) = table.get("rune_kotlin_dir") {
        let raw = expect_string(item, "rune_kotlin_dir", path)?;
        cfg.rune_kotlin_dir = Some(resolve_relative(base_dir, Path::new(&raw)));
    }
    if let Some(item) = table.get("min_sdk") {
        cfg.min_sdk = Some(expect_positive_u32(item, "min_sdk", path)?);
    }
    if let Some(item) = table.get("compile_sdk") {
        cfg.compile_sdk = Some(expect_positive_u32(item, "compile_sdk", path)?);
    }
    if let Some(item) = table.get("out_dir") {
        let raw = expect_string(item, "out_dir", path)?;
        cfg.out_dir = Some(resolve_relative(base_dir, Path::new(&raw)));
    }
    if let Some(item) = table.get("lib_name") {
        cfg.lib_name = Some(expect_string(item, "lib_name", path)?);
    }
    if let Some(item) = table.get("activity") {
        cfg.activity = Some(expect_string(item, "activity", path)?);
    }
    if let Some(item) = table.get("keystore") {
        let raw = expect_string(item, "keystore", path)?;
        cfg.keystore = Some(resolve_relative(base_dir, Path::new(&raw)));
    }
    if let Some(item) = table.get("key_alias") {
        cfg.key_alias = Some(expect_string(item, "key_alias", path)?);
    }

    Ok(cfg)
}

fn apply_overlay(dst: &mut FileAndroidConfig, src: FileAndroidConfig) {
    if src.package.is_some() { dst.package = src.package; }
    if src.features.is_some() { dst.features = src.features; }
    if src.no_default_features.is_some() { dst.no_default_features = src.no_default_features; }
    if src.release.is_some() { dst.release = src.release; }
    if src.compress_native_libs.is_some() { dst.compress_native_libs = src.compress_native_libs; }
    if src.minify.is_some() { dst.minify = src.minify; }
    if src.compact.is_some() { dst.compact = src.compact; }
    if src.proguard_rules.is_some() { dst.proguard_rules = src.proguard_rules; }
    if src.abis.is_some() { dst.abis = src.abis; }
    if src.split_per_abi.is_some() { dst.split_per_abi = src.split_per_abi; }
    if src.manifest.is_some() { dst.manifest = src.manifest; }
    if src.res.is_some() { dst.res = src.res; }
    if src.sources.is_some() { dst.sources = src.sources; }
    if src.rune_kotlin_dir.is_some() { dst.rune_kotlin_dir = src.rune_kotlin_dir; }
    if src.min_sdk.is_some() { dst.min_sdk = src.min_sdk; }
    if src.compile_sdk.is_some() { dst.compile_sdk = src.compile_sdk; }
    if src.out_dir.is_some() { dst.out_dir = src.out_dir; }
    if src.lib_name.is_some() { dst.lib_name = src.lib_name; }
    if src.activity.is_some() { dst.activity = src.activity; }
    if src.keystore.is_some() { dst.keystore = src.keystore; }
    if src.key_alias.is_some() { dst.key_alias = src.key_alias; }
}

fn dedup_abis(abis: &[AndroidAbi]) -> Vec<AndroidAbi> {
    let mut out = Vec::with_capacity(abis.len());
    for &abi in abis {
        if !out.contains(&abi) {
            out.push(abi);
        }
    }
    out
}

fn resolve_relative(base_dir: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base_dir.join(path)
    }
}

fn read_optional_file(path: &Path) -> Result<Option<String>, CliError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err)
            if err.kind() == io::ErrorKind::NotFound
                || err.kind() == io::ErrorKind::IsADirectory
                || (cfg!(windows)
                    && err.kind() == io::ErrorKind::PermissionDenied
                    && path.is_dir()) =>
        {
            Ok(None)
        }
        Err(err) => Err(error_fmt(format_args!(
            "failed to read {}: {err}",
            path.display()
        ))),
    }
}

#[cold]
#[inline(never)]
fn invalid_field(path: &Path, key: &str, rule: &str) -> CliError {
    error_fmt(format_args!("{}: `{key}` {rule}", path.display()))
}

fn expect_string(item: &Item, key: &str, path: &Path) -> Result<String, CliError> {
    item.as_str()
        .map(ToString::to_string)
        .ok_or_else(|| invalid_field(path, key, "must be a string"))
}

fn expect_bool(item: &Item, key: &str, path: &Path) -> Result<bool, CliError> {
    item.as_bool()
        .ok_or_else(|| invalid_field(path, key, "must be a boolean"))
}

fn expect_positive_u32(item: &Item, key: &str, path: &Path) -> Result<u32, CliError> {
    let n = item
        .as_integer()
        .ok_or_else(|| invalid_field(path, key, "must be a positive integer"))?;
    u32::try_from(n)
        .ok()
        .filter(|&v| v > 0)
        .ok_or_else(|| invalid_field(path, key, "must be a positive integer"))
}

fn expect_string_array(item: &Item, key: &str, path: &Path) -> Result<Vec<String>, CliError> {
    let arr = item
        .as_array()
        .ok_or_else(|| invalid_field(path, key, "must be an array of strings"))?;
    let mut values = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let s = elem.as_str().ok_or_else(|| {
            error_fmt(format_args!(
                "{}: every entry in `{key}` must be a string",
                path.display()
            ))
        })?;
        values.push(s.to_string());
    }
    Ok(values)
}

fn non_empty_env_string(key: &str) -> Option<String> {
    env::var_os(key)
        .and_then(|v| v.into_string().ok())
        .filter(|s| !s.is_empty())
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}