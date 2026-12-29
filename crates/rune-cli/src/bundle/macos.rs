//! macOS `.app`, `.app.zip`, and `.dmg` packaging, deterministic XML 1.0 `Info.plist`
//! generation, and testable command-spec builders for `actool`, `codesign`, `ditto`,
//! `notarytool`, `stapler`, and `hdiutil`.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use crate::CliError;
use crate::args::error_fmt;
use crate::bundle::archive::{
    collect_dir_entries, copy_path_recursive, set_executable_permissions, write_bundle_zip,
};
use crate::bundle::config::{BundleEnv, ResolvedBundleConfig, validate_xml_text};
use crate::bundle::pipeline::run_command_spec;
use crate::bundle::{BundleFormat, BundleTargetOs, CommandSpec};
use crate::fs_safe::PrivateTempDir;

/// macOS codesigning mode resolved from explicit identity, `--sign`, `--notarize`, and host OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacSignMode {
    /// Local ad-hoc signature (`codesign --force --deep --sign -`).
    AdHoc,
    /// Developer ID / explicit identity with hardened runtime and secure timestamp.
    Identity {
        identity: String,
        entitlements: Option<PathBuf>,
    },
}

/// Apple notarization authentication credentials sourced from environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotaryAuth {
    KeychainProfile(String),
    ApiKey {
        key_path: PathBuf,
        key_id: String,
        issuer_id: String,
    },
}

/// Returns the icon stem when `path` points to an Apple Icon Composer `.icon` bundle.
pub fn icon_composer_stem(path: &Path) -> Option<&str> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("icon") {
        return None;
    }
    path.file_stem()?.to_str().filter(|s| !s.is_empty())
}

/// Output produced by [`package_macos`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacOsOutcome {
    pub artifacts: Vec<(BundleFormat, PathBuf)>,
    pub signed: bool,
    pub notarized: bool,
}

/// Escapes XML 1.0 character data and attribute values.
pub fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn push_plist_kv(out: &mut String, indent: &str, key: &str, value: &str) -> Result<(), CliError> {
    validate_xml_text("plist key", key)?;
    validate_xml_text(key, value)?;
    writeln!(out, "{indent}<key>{}</key>", escape_xml(key)).ok();
    writeln!(out, "{indent}<string>{}</string>", escape_xml(value)).ok();
    Ok(())
}

/// Renders a deterministic XML 1.0 macOS `Info.plist`.
pub fn render_info_plist(cfg: &ResolvedBundleConfig) -> Result<String, CliError> {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n\
<dict>\n",
    );

    push_plist_kv(&mut out, "  ", "CFBundleDevelopmentRegion", "en")?;
    push_plist_kv(&mut out, "  ", "CFBundleDisplayName", &cfg.name)?;
    push_plist_kv(&mut out, "  ", "CFBundleExecutable", &cfg.bin)?;
    push_plist_kv(&mut out, "  ", "CFBundleIdentifier", &cfg.app_id)?;
    push_plist_kv(&mut out, "  ", "CFBundleInfoDictionaryVersion", "6.0")?;
    push_plist_kv(&mut out, "  ", "CFBundleName", &cfg.name)?;
    push_plist_kv(&mut out, "  ", "CFBundlePackageType", "APPL")?;
    push_plist_kv(&mut out, "  ", "CFBundleShortVersionString", &cfg.version)?;
    push_plist_kv(&mut out, "  ", "CFBundleVersion", &cfg.build_version)?;
    push_plist_kv(&mut out, "  ", "LSMinimumSystemVersion", &cfg.min_macos)?;
    out.push_str("  <key>NSHighResolutionCapable</key>\n  <true/>\n");
    out.push_str("  <key>NSSupportsAutomaticGraphicsSwitching</key>\n  <true/>\n");

    if let Some(stem) = cfg.icon.as_deref().and_then(icon_composer_stem) {
        push_plist_kv(&mut out, "  ", "CFBundleIconFile", stem)?;
        push_plist_kv(&mut out, "  ", "CFBundleIconName", stem)?;
    } else if let Some(icon) = &cfg.icon
        && let Some(file_name) = icon.file_name().and_then(|s| s.to_str())
    {
        push_plist_kv(&mut out, "  ", "CFBundleIconFile", file_name)?;
    }
    if let Some(cat) = &cfg.category {
        push_plist_kv(&mut out, "  ", "LSApplicationCategoryType", cat)?;
    }
    if let Some(copy) = &cfg.copyright {
        push_plist_kv(&mut out, "  ", "NSHumanReadableCopyright", copy)?;
    }

    if !cfg.schemes.is_empty() {
        out.push_str("  <key>CFBundleURLTypes</key>\n  <array>\n    <dict>\n");
        push_plist_kv(&mut out, "      ", "CFBundleURLName", &cfg.app_id)?;
        out.push_str("      <key>CFBundleURLSchemes</key>\n      <array>\n");
        for scheme in &cfg.schemes {
            validate_xml_text("scheme", scheme)?;
            writeln!(out, "        <string>{}</string>", escape_xml(scheme)).ok();
        }
        out.push_str("      </array>\n    </dict>\n  </array>\n");
    }

    if !cfg.file_types.is_empty() {
        out.push_str("  <key>CFBundleDocumentTypes</key>\n  <array>\n");
        for ft in &cfg.file_types {
            out.push_str("    <dict>\n");
            let type_name = format!("{} Document", ft.ext.to_ascii_uppercase());
            push_plist_kv(&mut out, "      ", "CFBundleTypeName", &type_name)?;
            push_plist_kv(&mut out, "      ", "CFBundleTypeRole", &ft.role)?;
            out.push_str("      <key>CFBundleTypeExtensions</key>\n      <array>\n");
            writeln!(out, "        <string>{}</string>", escape_xml(&ft.ext)).ok();
            out.push_str("      </array>\n");
            out.push_str("      <key>CFBundleTypeMIMETypes</key>\n      <array>\n");
            writeln!(out, "        <string>{}</string>", escape_xml(&ft.mime)).ok();
            out.push_str("      </array>\n");
            if let Some(uti) = &ft.uti {
                out.push_str("      <key>LSItemContentTypes</key>\n      <array>\n");
                writeln!(out, "        <string>{}</string>", escape_xml(uti)).ok();
                out.push_str("      </array>\n");
            }
            out.push_str("    </dict>\n");
        }
        out.push_str("  </array>\n");

        let utis: Vec<_> = cfg
            .file_types
            .iter()
            .filter_map(|ft| ft.uti.as_deref().map(|u| (u, ft)))
            .collect();
        if !utis.is_empty() {
            out.push_str("  <key>UTExportedTypeDeclarations</key>\n  <array>\n");
            for (uti, ft) in utis {
                out.push_str("    <dict>\n");
                push_plist_kv(&mut out, "      ", "UTTypeIdentifier", uti)?;
                let desc = format!("{} Document", ft.ext.to_ascii_uppercase());
                push_plist_kv(&mut out, "      ", "UTTypeDescription", &desc)?;
                out.push_str("      <key>UTTypeConformsTo</key>\n      <array>\n        <string>public.data</string>\n      </array>\n");
                out.push_str("      <key>UTTypeTagSpecification</key>\n      <dict>\n");
                out.push_str("        <key>public.filename-extension</key>\n        <array>\n");
                writeln!(out, "          <string>{}</string>", escape_xml(&ft.ext)).ok();
                out.push_str("        </array>\n");
                push_plist_kv(&mut out, "        ", "public.mime-type", &ft.mime)?;
                out.push_str("      </dict>\n    </dict>\n");
            }
            out.push_str("  </array>\n");
        }
    }

    for (key, desc) in &cfg.usage_descriptions {
        push_plist_kv(&mut out, "  ", key, desc)?;
    }

    out.push_str("</dict>\n</plist>\n");
    Ok(out)
}

/// Resolves macOS codesigning mode without ever silently downgrading an explicit identity to `-`.
pub fn resolve_sign_mode(
    cfg: &ResolvedBundleConfig,
    host_os: BundleTargetOs,
) -> Result<Option<MacSignMode>, CliError> {
    if let Some(raw_id) = cfg.sign_identity.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if raw_id == "-" {
            if cfg.notarize {
                return Err(CliError::new(
                    "macOS notarization requires a Developer ID signing identity, not ad-hoc `-`",
                ));
            }
            return Ok(Some(MacSignMode::AdHoc));
        }
        return Ok(Some(MacSignMode::Identity {
            identity: raw_id.to_string(),
            entitlements: cfg.entitlements.clone(),
        }));
    }

    if cfg.notarize {
        return Err(CliError::new(
            "macOS notarization requires `--sign-identity <Developer ID>` or `APPLE_SIGN_IDENTITY`",
        ));
    }
    if cfg.sign {
        return Err(CliError::new(
            "`--sign` on macOS requires `--sign-identity <id>` or `APPLE_SIGN_IDENTITY`",
        ));
    }
    if host_os == BundleTargetOs::MacOs {
        return Ok(Some(MacSignMode::AdHoc));
    }
    Ok(None)
}

/// Builds the `xcrun actool` command spec for compiling an Icon Composer `.icon` bundle.
pub fn build_actool_command(
    icon_bundle: &Path,
    resources_dir: &Path,
    app_icon: &str,
    min_macos: &str,
    partial_plist: &Path,
) -> CommandSpec {
    CommandSpec::new(
        "xcrun",
        vec![
            "actool".to_string(),
            icon_bundle.to_string_lossy().into_owned(),
            "--compile".to_string(),
            resources_dir.to_string_lossy().into_owned(),
            "--platform".to_string(),
            "macosx".to_string(),
            "--minimum-deployment-target".to_string(),
            min_macos.to_string(),
            "--app-icon".to_string(),
            app_icon.to_string(),
            "--include-all-app-icons".to_string(),
            "--output-partial-info-plist".to_string(),
            partial_plist.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds the `codesign` command spec. Explicit identities ALWAYS use `--options runtime --timestamp`.
pub fn build_codesign_command(app_dir: &Path, mode: &MacSignMode) -> CommandSpec {
    let mut args = vec!["--force".to_string(), "--deep".to_string()];
    match mode {
        MacSignMode::AdHoc => {
            args.push("--sign".to_string());
            args.push("-".to_string());
        }
        MacSignMode::Identity {
            identity,
            entitlements,
        } => {
            args.push("--options".to_string());
            args.push("runtime".to_string());
            args.push("--timestamp".to_string());
            args.push("--sign".to_string());
            args.push(identity.clone());
            if let Some(ent) = entitlements {
                args.push("--entitlements".to_string());
                args.push(ent.to_string_lossy().into_owned());
            }
        }
    }
    args.push(app_dir.to_string_lossy().into_owned());
    CommandSpec::new("codesign", args)
}

/// Builds the `ditto` command spec for creating a macOS notarization/distribution `.zip`.
pub fn build_ditto_zip_command(app_dir: &Path, zip_path: &Path) -> CommandSpec {
    CommandSpec::new(
        "ditto",
        vec![
            "-c".to_string(),
            "-k".to_string(),
            "--sequesterRsrc".to_string(),
            "--keepParent".to_string(),
            app_dir.to_string_lossy().into_owned(),
            zip_path.to_string_lossy().into_owned(),
        ],
    )
}

/// Resolves `xcrun notarytool` authentication from environment variables.
pub fn resolve_notary_auth(env: &BundleEnv) -> Result<NotaryAuth, CliError> {
    if let Some(profile) = &env.apple_notary_profile {
        return Ok(NotaryAuth::KeychainProfile(profile.clone()));
    }
    match (
        &env.apple_notary_key,
        &env.apple_notary_key_id,
        &env.apple_notary_issuer_id,
    ) {
        (Some(key_path), Some(key_id), Some(issuer_id)) => Ok(NotaryAuth::ApiKey {
            key_path: key_path.clone(),
            key_id: key_id.clone(),
            issuer_id: issuer_id.clone(),
        }),
        _ => Err(CliError::new(
            "macOS notarization requires `APPLE_NOTARY_PROFILE` or all three of `APPLE_NOTARY_KEY`, `APPLE_NOTARY_KEY_ID`, and `APPLE_NOTARY_ISSUER_ID`",
        )),
    }
}

/// Builds the `xcrun notarytool submit --wait` command spec.
pub fn build_notarytool_command(archive_path: &Path, auth: &NotaryAuth) -> CommandSpec {
    let mut args = vec![
        "notarytool".to_string(),
        "submit".to_string(),
        archive_path.to_string_lossy().into_owned(),
        "--wait".to_string(),
    ];
    match auth {
        NotaryAuth::KeychainProfile(profile) => {
            args.push("--keychain-profile".to_string());
            args.push(profile.clone());
        }
        NotaryAuth::ApiKey {
            key_path,
            key_id,
            issuer_id,
        } => {
            args.push("--key".to_string());
            args.push(key_path.to_string_lossy().into_owned());
            args.push("--key-id".to_string());
            args.push(key_id.clone());
            args.push("--issuer".to_string());
            args.push(issuer_id.clone());
        }
    }
    CommandSpec::new("xcrun", args)
}

/// Builds the `xcrun stapler staple` command spec.
pub fn build_stapler_command(target_path: &Path) -> CommandSpec {
    CommandSpec::new(
        "xcrun",
        vec![
            "stapler".to_string(),
            "staple".to_string(),
            target_path.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds the `hdiutil create` command spec for a compressed UDZO `.dmg`.
pub fn build_hdiutil_command(app_dir: &Path, volume_name: &str, dmg_path: &Path) -> CommandSpec {
    CommandSpec::new(
        "hdiutil",
        vec![
            "create".to_string(),
            "-volname".to_string(),
            volume_name.to_string(),
            "-srcfolder".to_string(),
            app_dir.to_string_lossy().into_owned(),
            "-ov".to_string(),
            "-format".to_string(),
            "UDZO".to_string(),
            dmg_path.to_string_lossy().into_owned(),
        ],
    )
}

/// Returns the planned output path for a macOS bundle format.
pub fn planned_output_path(cfg: &ResolvedBundleConfig, fmt: BundleFormat) -> PathBuf {
    let stem = cfg.artifact_stem();
    match fmt {
        BundleFormat::App => cfg.out_dir.join(format!("{}.app", cfg.name)),
        BundleFormat::AppZip => cfg.out_dir.join(format!("{stem}-macos-{}.app.zip", cfg.arch)),
        BundleFormat::Dmg => cfg.out_dir.join(format!("{stem}-macos-{}.dmg", cfg.arch)),
        _ => cfg.out_dir.join(stem),
    }
}

fn compile_icon_composer_bundle(
    cfg: &ResolvedBundleConfig,
    icon: &Path,
    stem: &str,
    res_dir: &Path,
    host_os: BundleTargetOs,
) -> Result<(), CliError> {
    if !icon.is_dir() {
        return Err(error_fmt(format_args!(
            "Icon Composer icon must be a `.icon` directory bundle: {}",
            icon.display()
        )));
    }
    let icon_json = icon.join("icon.json");
    if !icon_json.is_file() {
        return Err(error_fmt(format_args!(
            "Icon Composer bundle `{}` is missing required `icon.json`",
            icon.display()
        )));
    }
    if host_os != BundleTargetOs::MacOs {
        return Err(CliError::new(
            "compiling Icon Composer `.icon` bundles requires a macOS host with `xcrun actool`",
        ));
    }

    let tmp_dir = PrivateTempDir::new("rune-actool-partial").map_err(|err| {
        error_fmt(format_args!(
            "failed to create temp directory for `xcrun actool`: {err}"
        ))
    })?;
    let partial_plist = tmp_dir.path().join("partial.plist");
    let spec = build_actool_command(icon, res_dir, stem, &cfg.min_macos, &partial_plist);
    run_command_spec(&spec, "xcrun actool")?;

    let assets_car = res_dir.join("Assets.car");
    if !assets_car.is_file() {
        return Err(error_fmt(format_args!(
            "`xcrun actool` succeeded for `{}` but did not produce `{}`",
            icon.display(),
            assets_car.display()
        )));
    }
    Ok(())
}

/// Assembles `<out_dir>/<name>.app` with `Info.plist`, `PkgInfo`, executable, icon, and resources.
pub fn assemble_app_bundle(cfg: &ResolvedBundleConfig, binary: &Path) -> Result<PathBuf, CliError> {
    let host_os = BundleTargetOs::current().unwrap_or(BundleTargetOs::Linux);
    assemble_app_bundle_for_host(cfg, binary, host_os)
}

/// Testable `.app` bundle assembly allowing an explicit `host_os` to be injected.
pub fn assemble_app_bundle_for_host(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
) -> Result<PathBuf, CliError> {
    assemble_app_bundle_with_helper(cfg, binary, None, host_os)
}

/// Like [`assemble_app_bundle_for_host`], accepting a pre-resolved privileged updater helper
/// binary path when `[bundle.privileged_updater]` is configured.
pub fn assemble_app_bundle_with_helper(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    helper_binary: Option<&Path>,
    host_os: BundleTargetOs,
) -> Result<PathBuf, CliError> {
    let app_dir = planned_output_path(cfg, BundleFormat::App);
    if app_dir.exists() {
        fs::remove_dir_all(&app_dir).map_err(|err| {
            error_fmt(format_args!("failed to clean {}: {err}", app_dir.display()))
        })?;
    }
    let contents = app_dir.join("Contents");
    let macos_dir = contents.join("MacOS");
    let res_dir = contents.join("Resources");
    fs::create_dir_all(&macos_dir)
        .and_then(|_| fs::create_dir_all(&res_dir))
        .map_err(|err| error_fmt(format_args!("failed to create .app layout: {err}")))?;

    let plist = render_info_plist(cfg)?;
    fs::write(contents.join("Info.plist"), plist.as_bytes())
        .map_err(|err| error_fmt(format_args!("failed to write Info.plist: {err}")))?;
    fs::write(contents.join("PkgInfo"), b"APPL????")
        .map_err(|err| error_fmt(format_args!("failed to write PkgInfo: {err}")))?;

    let exe_dst = macos_dir.join(&cfg.bin);
    fs::copy(binary, &exe_dst).map_err(|err| {
        error_fmt(format_args!(
            "failed to copy binary {} -> {}: {err}",
            binary.display(),
            exe_dst.display()
        ))
    })?;
    set_executable_permissions(&exe_dst)?;

    if let Some(icon) = &cfg.icon {
        if let Some(stem) = icon_composer_stem(icon) {
            compile_icon_composer_bundle(cfg, icon, stem, &res_dir, host_os)?;
        } else if let Some(file_name) = icon.file_name() {
            copy_path_recursive(icon, &res_dir.join(file_name))?;
        }
    }
    for res in &cfg.resources {
        copy_path_recursive(&res.src, &res_dir.join(&res.dst))?;
    }
    if let Some(helper) = &cfg.privileged_updater {
        let resolved = match helper_binary {
            Some(path) => path.to_path_buf(),
            None => crate::bundle::privileged_updater::resolve_existing_helper_binary(
                helper, binary,
            )?,
        };
        crate::bundle::privileged_updater::stage_into_app_bundle(&app_dir, helper, &resolved)?;
    }
    Ok(app_dir)
}

/// Packs an assembled `.app` bundle into a deterministic pure-Rust `.app.zip`.
pub fn build_app_zip(cfg: &ResolvedBundleConfig, app_dir: &Path) -> Result<PathBuf, CliError> {
    let zip_path = planned_output_path(cfg, BundleFormat::AppZip);
    let prefix = format!("{}.app", cfg.name);
    let mut exec_paths = BTreeSet::new();
    exec_paths.insert(format!("Contents/MacOS/{}", cfg.bin));
    if let Some(helper) = &cfg.privileged_updater {
        exec_paths.insert(helper.bundle_program.clone());
    }
    let entries = collect_dir_entries(app_dir, &prefix, &exec_paths)?;
    let bytes = write_bundle_zip(&entries)?;
    fs::write(&zip_path, bytes)
        .map_err(|err| error_fmt(format_args!("failed to write {}: {err}", zip_path.display())))?;
    Ok(zip_path)
}

/// Executes macOS packaging, signing, optional notarization/stapling, and DMG creation.
pub fn package_macos(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    host_os: BundleTargetOs,
) -> Result<MacOsOutcome, CliError> {
    package_macos_with_helper(cfg, binary, None, host_os)
}

/// Like [`package_macos`], accepting a pre-resolved privileged updater helper binary path.
pub fn package_macos_with_helper(
    cfg: &ResolvedBundleConfig,
    binary: &Path,
    helper_binary: Option<&Path>,
    host_os: BundleTargetOs,
) -> Result<MacOsOutcome, CliError> {
    let sign_mode = resolve_sign_mode(cfg, host_os)?;
    crate::bundle::privileged_updater::validate_signing_gate(cfg, sign_mode.as_ref())?;
    let notary_auth = if cfg.notarize {
        Some(resolve_notary_auth(&cfg.env)?)
    } else {
        None
    };

    let app_dir = assemble_app_bundle_with_helper(cfg, binary, helper_binary, host_os)?;
    let mut signed = false;
    if let Some(mode) = &sign_mode {
        if host_os != BundleTargetOs::MacOs {
            return Err(CliError::new(
                "macOS codesigning requires a macOS host with `codesign` installed",
            ));
        }
        // Hard rule: explicit identity MUST fail hard if codesign fails; never fall back to `-`.
        // Sign nested code inside-out without `--deep` so helpers keep their own entitlements.
        let identifiers = crate::bundle::privileged_updater::codesign_identifiers(cfg);
        let sign_cmds =
            crate::bundle::nested_sign::plan_macos_codesign_commands_with_identifiers(
                &app_dir,
                &cfg.bin,
                mode,
                &cfg.signing,
                &identifiers,
            )?;
        for cmd in &sign_cmds {
            run_command_spec(cmd, "codesign")?;
        }
        signed = true;
    }

    let mut notarized = false;
    let mut artifacts = Vec::new();
    let wants_app = cfg.formats.contains(&BundleFormat::App);
    let wants_zip = cfg.formats.contains(&BundleFormat::AppZip);
    let wants_dmg = cfg.formats.contains(&BundleFormat::Dmg);

    if let Some(auth) = &notary_auth {
        if host_os != BundleTargetOs::MacOs {
            return Err(CliError::new("macOS notarization requires a macOS host with `xcrun`"));
        }
        let submit_zip = planned_output_path(cfg, BundleFormat::AppZip);
        run_command_spec(&build_ditto_zip_command(&app_dir, &submit_zip), "ditto")?;
        run_command_spec(&build_notarytool_command(&submit_zip, auth), "xcrun notarytool")?;
        run_command_spec(&build_stapler_command(&app_dir), "xcrun stapler")?;
        notarized = true;
        if wants_zip {
            run_command_spec(&build_ditto_zip_command(&app_dir, &submit_zip), "ditto")?;
        } else {
            fs::remove_file(&submit_zip).ok();
        }
    }

    if wants_app {
        artifacts.push((BundleFormat::App, app_dir.clone()));
    }
    if wants_zip {
        let zip_path = if notarized {
            planned_output_path(cfg, BundleFormat::AppZip)
        } else {
            build_app_zip(cfg, &app_dir)?
        };
        artifacts.push((BundleFormat::AppZip, zip_path));
    }
    if wants_dmg {
        if host_os != BundleTargetOs::MacOs {
            return Err(CliError::new("building `.dmg` images requires a macOS host with `hdiutil`"));
        }
        let dmg_path = planned_output_path(cfg, BundleFormat::Dmg);
        crate::bundle::dmg::build_dmg(cfg, &app_dir, &dmg_path, sign_mode.as_ref())?;
        if let Some(auth) = &notary_auth {
            run_command_spec(&build_notarytool_command(&dmg_path, auth), "xcrun notarytool")?;
            run_command_spec(&build_stapler_command(&dmg_path), "xcrun stapler")?;
        }
        artifacts.push((BundleFormat::Dmg, dmg_path));
    }

    if !wants_app {
        fs::remove_dir_all(&app_dir).ok();
    }

    Ok(MacOsOutcome {
        artifacts,
        signed,
        notarized,
    })
}