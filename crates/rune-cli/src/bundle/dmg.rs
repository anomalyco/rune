//! macOS `.dmg` configuration (`[bundle.dmg]`), staging, Finder layout scripting, HiDPI background
//! assembly, and testable command-spec builders for `hdiutil`, `tiffutil`, `osascript`, `SetFile`,
//! and `.dmg` `codesign`.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use rune_toml::Value;

use crate::CliError;
use crate::args::{error_fmt, usage_fmt};
use crate::bundle::CommandSpec;
use crate::bundle::config::{
    ResolvedBundleConfig, expect_bool, expect_string, invalid_field, resolve_relative,
};
use crate::bundle::macos::MacSignMode;
use crate::bundle::pipeline::run_command_spec;
use crate::fs_safe::PrivateTempDir;

/// Default Finder window size `(width, height)` in points when a custom DMG layout is enabled.
pub const DEFAULT_DMG_WINDOW_SIZE: (u32, u32) = (600, 400);
/// Default Finder icon size in points when a custom DMG layout is enabled.
pub const DEFAULT_DMG_ICON_SIZE: u32 = 128;
/// Default `(x, y)` position of `<App>.app` inside a styled DMG window.
pub const DEFAULT_APP_POSITION: (u32, u32) = (160, 200);
/// Default `(x, y)` position of the `Applications` symlink inside a styled DMG window.
pub const DEFAULT_APPLICATIONS_POSITION: (u32, u32) = (440, 200);

/// Compression format passed to `hdiutil` for the final `.dmg` image.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DmgFormat {
    /// zlib-compressed read-only image (widest macOS compatibility).
    #[default]
    Udzo,
    /// LZMA-compressed read-only image (smaller downloads, macOS 10.15+).
    Ulmo,
}

impl DmgFormat {
    pub fn parse(raw: &str) -> Result<Self, CliError> {
        match raw.trim().to_ascii_uppercase().as_str() {
            "UDZO" => Ok(Self::Udzo),
            "ULMO" => Ok(Self::Ulmo),
            _ => Err(usage_fmt(format_args!(
                "unsupported `bundle.dmg.format` '{raw}'; expected \"UDZO\" or \"ULMO\""
            ))),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Udzo => "UDZO",
            Self::Ulmo => "ULMO",
        }
    }
}

/// Optional `[bundle.dmg]` settings loaded from `Cargo.toml` or `rune.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDmgConfig {
    pub format: Option<DmgFormat>,
    pub applications_link: Option<bool>,
    pub background: Option<PathBuf>,
    pub background_hidpi: Option<PathBuf>,
    pub volume_icon: Option<PathBuf>,
    pub window_size: Option<(u32, u32)>,
    pub icon_size: Option<u32>,
    pub app_position: Option<(u32, u32)>,
    pub applications_position: Option<(u32, u32)>,
}

/// Resolved macOS `.dmg` packaging settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DmgConfig {
    pub format: DmgFormat,
    pub applications_link: bool,
    pub background: Option<PathBuf>,
    pub background_hidpi: Option<PathBuf>,
    pub volume_icon: Option<PathBuf>,
    pub window_size: Option<(u32, u32)>,
    pub icon_size: Option<u32>,
    pub app_position: Option<(u32, u32)>,
    pub applications_position: Option<(u32, u32)>,
}

impl Default for DmgConfig {
    fn default() -> Self {
        Self {
            format: DmgFormat::Udzo,
            applications_link: true,
            background: None,
            background_hidpi: None,
            volume_icon: None,
            window_size: None,
            icon_size: None,
            app_position: None,
            applications_position: None,
        }
    }
}

impl FileDmgConfig {
    /// Parses the optional `[bundle.dmg]` subtable from a `[bundle]` TOML table.
    pub fn parse(bundle_table: &Value, path: &Path, base_dir: &Path) -> Result<Self, CliError> {
        let Some(item) = bundle_table.get("dmg") else {
            return Ok(Self::default());
        };
        let entries = item
            .as_table()
            .ok_or_else(|| invalid_field(path, "dmg", "must be a table"))?;
        let mut cfg = Self::default();
        for (key, val) in entries {
            match key.as_str() {
                "format" => {
                    let s = expect_string(val, "dmg.format", path)?;
                    cfg.format = Some(DmgFormat::parse(&s)?);
                }
                "applications_link" => {
                    cfg.applications_link = Some(expect_bool(val, "dmg.applications_link", path)?);
                }
                "background" => {
                    let s = expect_string(val, "dmg.background", path)?;
                    cfg.background = Some(resolve_relative(base_dir, Path::new(&s)));
                }
                "background_hidpi" => {
                    let s = expect_string(val, "dmg.background_hidpi", path)?;
                    cfg.background_hidpi = Some(resolve_relative(base_dir, Path::new(&s)));
                }
                "volume_icon" => {
                    let s = expect_string(val, "dmg.volume_icon", path)?;
                    cfg.volume_icon = Some(resolve_relative(base_dir, Path::new(&s)));
                }
                "window_size" => {
                    let (w, h) = expect_u32_pair(val, "dmg.window_size", path)?;
                    if w == 0 || h == 0 {
                        return Err(invalid_field(
                            path,
                            "dmg.window_size",
                            "width and height must be greater than 0",
                        ));
                    }
                    cfg.window_size = Some((w, h));
                }
                "icon_size" => {
                    let sz = expect_u32(val, "dmg.icon_size", path)?;
                    if !(16..=512).contains(&sz) {
                        return Err(invalid_field(
                            path,
                            "dmg.icon_size",
                            "must be an integer between 16 and 512",
                        ));
                    }
                    cfg.icon_size = Some(sz);
                }
                "app_position" => {
                    cfg.app_position = Some(expect_u32_pair(val, "dmg.app_position", path)?);
                }
                "applications_position" => {
                    cfg.applications_position =
                        Some(expect_u32_pair(val, "dmg.applications_position", path)?);
                }
                other => {
                    return Err(invalid_field(
                        path,
                        &format!("dmg.{other}"),
                        "is not a recognized [bundle.dmg] key",
                    ));
                }
            }
        }
        Ok(cfg)
    }

    pub fn apply_overlay(&mut self, other: Self) {
        macro_rules! ov {
            ($f:ident) => {
                if other.$f.is_some() {
                    self.$f = other.$f;
                }
            };
        }
        ov!(format);
        ov!(applications_link);
        ov!(background);
        ov!(background_hidpi);
        ov!(volume_icon);
        ov!(window_size);
        ov!(icon_size);
        ov!(app_position);
        ov!(applications_position);
    }

    pub fn resolve(self) -> DmgConfig {
        DmgConfig {
            format: self.format.unwrap_or_default(),
            applications_link: self.applications_link.unwrap_or(true),
            background: self.background,
            background_hidpi: self.background_hidpi,
            volume_icon: self.volume_icon,
            window_size: self.window_size,
            icon_size: self.icon_size,
            app_position: self.app_position,
            applications_position: self.applications_position,
        }
    }
}

impl DmgConfig {
    /// Whether Finder scripting (`osascript`) is needed to apply window geometry, icon layout, or
    /// a background picture.
    pub const fn needs_finder_script(&self) -> bool {
        self.background.is_some()
            || self.background_hidpi.is_some()
            || self.window_size.is_some()
            || self.icon_size.is_some()
            || self.app_position.is_some()
            || self.applications_position.is_some()
    }

    /// Whether the DMG must be created read-write (`UDRW`), mounted, customized, and converted.
    pub const fn needs_rw_mount(&self) -> bool {
        self.needs_finder_script() || self.volume_icon.is_some()
    }

    /// Whether a staging directory is required instead of pointing `hdiutil` straight at `.app`.
    pub const fn needs_staging(&self) -> bool {
        self.applications_link || self.needs_rw_mount()
    }
}

fn expect_u32(item: &Value, key: &str, path: &Path) -> Result<u32, CliError> {
    match item {
        Value::Integer(n) => u32::try_from(*n)
            .map_err(|_| invalid_field(path, key, "must be a non-negative 32-bit integer")),
        _ => Err(invalid_field(path, key, "must be an integer")),
    }
}

fn expect_u32_pair(item: &Value, key: &str, path: &Path) -> Result<(u32, u32), CliError> {
    let arr = item
        .as_array()
        .ok_or_else(|| invalid_field(path, key, "must be a two-element [x, y] integer array"))?;
    if arr.len() != 2 {
        return Err(invalid_field(path, key, "must contain exactly two integers"));
    }
    Ok((expect_u32(&arr[0], key, path)?, expect_u32(&arr[1], key, path)?))
}

/// Returns the conventional `<stem>@2x.<ext>` sibling path for a 1x background image, if present.
pub fn hidpi_sibling_path(bg: &Path) -> Option<PathBuf> {
    let stem = bg.file_stem()?.to_str()?;
    if stem.ends_with("@2x") {
        return None;
    }
    let name = match bg.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}@2x.{ext}"),
        _ => format!("{stem}@2x"),
    };
    Some(bg.with_file_name(name))
}

/// Builds `hdiutil create` for a source directory and explicit image format (`UDZO`, `ULMO`, `UDRW`).
pub fn build_hdiutil_create_command(
    src_dir: &Path,
    volume_name: &str,
    format: &str,
    dmg_path: &Path,
) -> CommandSpec {
    CommandSpec::new(
        "hdiutil",
        vec![
            "create".to_string(),
            "-volname".to_string(),
            volume_name.to_string(),
            "-srcfolder".to_string(),
            src_dir.to_string_lossy().into_owned(),
            "-ov".to_string(),
            "-format".to_string(),
            format.to_string(),
            dmg_path.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `hdiutil attach` for mounting a temporary `UDRW` DMG at `mount_point`.
pub fn build_hdiutil_attach_command(rw_dmg: &Path, mount_point: &Path) -> CommandSpec {
    CommandSpec::new(
        "hdiutil",
        vec![
            "attach".to_string(),
            "-readwrite".to_string(),
            "-noverify".to_string(),
            "-noautoopen".to_string(),
            "-mountpoint".to_string(),
            mount_point.to_string_lossy().into_owned(),
            rw_dmg.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `hdiutil detach` for unmounting a temporary DMG mount point.
pub fn build_hdiutil_detach_command(mount_point: &Path) -> CommandSpec {
    CommandSpec::new(
        "hdiutil",
        vec!["detach".to_string(), mount_point.to_string_lossy().into_owned()],
    )
}

/// Builds `hdiutil convert` to compress a customized `UDRW` DMG into `format`.
pub fn build_hdiutil_convert_command(
    rw_dmg: &Path,
    format: DmgFormat,
    out_dmg: &Path,
) -> CommandSpec {
    CommandSpec::new(
        "hdiutil",
        vec![
            "convert".to_string(),
            rw_dmg.to_string_lossy().into_owned(),
            "-ov".to_string(),
            "-format".to_string(),
            format.as_str().to_string(),
            "-o".to_string(),
            out_dmg.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `tiffutil -cathidpicheck` to combine 1x and 2x background images into a multi-DPI TIFF.
pub fn build_tiffutil_hidpi_command(bg_1x: &Path, bg_2x: &Path, out_tiff: &Path) -> CommandSpec {
    CommandSpec::new(
        "tiffutil",
        vec![
            "-cathidpicheck".to_string(),
            bg_1x.to_string_lossy().into_owned(),
            bg_2x.to_string_lossy().into_owned(),
            "-out".to_string(),
            out_tiff.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `SetFile -a C` to mark a mounted volume as carrying a custom `.VolumeIcon.icns`.
pub fn build_setfile_icon_command(mount_point: &Path) -> CommandSpec {
    CommandSpec::new(
        "SetFile",
        vec![
            "-a".to_string(),
            "C".to_string(),
            mount_point.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `codesign` for signing a finished `.dmg` with an explicit Developer ID identity.
pub fn build_dmg_codesign_command(dmg_path: &Path, identity: &str) -> CommandSpec {
    CommandSpec::new(
        "codesign",
        vec![
            "--force".to_string(),
            "--timestamp".to_string(),
            "--sign".to_string(),
            identity.to_string(),
            dmg_path.to_string_lossy().into_owned(),
        ],
    )
}

/// Builds `osascript -e <script>` for applying Finder window layout to a mounted DMG.
pub fn build_osascript_command(script: &str) -> CommandSpec {
    CommandSpec::new("osascript", vec!["-e".to_string(), script.to_string()])
}

fn escape_applescript(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

/// Renders the AppleScript that configures the mounted DMG's Finder window, icon size, optional
/// background image (inside `.background/`), and item positions.
pub fn render_finder_applescript(
    volume_name: &str,
    app_entry: &str,
    dmg: &DmgConfig,
    bg_file_name: Option<&str>,
) -> String {
    let (w, h) = dmg.window_size.unwrap_or(DEFAULT_DMG_WINDOW_SIZE);
    let icon_size = dmg.icon_size.unwrap_or(DEFAULT_DMG_ICON_SIZE);
    let (app_x, app_y) = dmg.app_position.unwrap_or(DEFAULT_APP_POSITION);
    let (apps_x, apps_y) = dmg
        .applications_position
        .unwrap_or(DEFAULT_APPLICATIONS_POSITION);
    let left = 200u32;
    let top = 120u32;
    let right = left.saturating_add(w);
    let bottom = top.saturating_add(h);
    let vol = escape_applescript(volume_name);
    let app = escape_applescript(app_entry);

    let mut s = String::new();
    writeln!(s, "tell application \"Finder\"").ok();
    writeln!(s, "  tell disk \"{vol}\"").ok();
    writeln!(s, "    open").ok();
    writeln!(s, "    set current view of container window to icon view").ok();
    writeln!(s, "    set toolbar visible of container window to false").ok();
    writeln!(s, "    set statusbar visible of container window to false").ok();
    writeln!(s, "    set the bounds of container window to {{{left}, {top}, {right}, {bottom}}}").ok();
    writeln!(s, "    set viewOpts to the icon view options of container window").ok();
    writeln!(s, "    set arrangement of viewOpts to not arranged").ok();
    writeln!(s, "    set icon size of viewOpts to {icon_size}").ok();
    if let Some(bg_name) = bg_file_name {
        let bg = escape_applescript(bg_name);
        writeln!(
            s,
            "    set background picture of viewOpts to file \".background:{bg}\""
        )
        .ok();
    }
    writeln!(s, "    set position of item \"{app}\" of container window to {{{app_x}, {app_y}}}").ok();
    if dmg.applications_link {
        writeln!(
            s,
            "    set position of item \"Applications\" of container window to {{{apps_x}, {apps_y}}}"
        )
        .ok();
    }
    writeln!(s, "    update without registering applications").ok();
    writeln!(s, "    delay 1").ok();
    writeln!(s, "    close").ok();
    writeln!(s, "  end tell").ok();
    writeln!(s, "end tell").ok();
    s
}

fn stage_background(dmg: &DmgConfig, stage_dir: &Path) -> Result<Option<String>, CliError> {
    let Some(bg_1x) = dmg.background.as_deref() else {
        if dmg.background_hidpi.is_some() {
            return Err(CliError::usage(
                "`bundle.dmg.background_hidpi` requires `bundle.dmg.background`",
            ));
        }
        return Ok(None);
    };
    if !bg_1x.is_file() {
        return Err(error_fmt(format_args!(
            "DMG background image not found: {}",
            bg_1x.display()
        )));
    }
    let bg_dir = stage_dir.join(".background");
    fs::create_dir_all(&bg_dir)
        .map_err(|err| error_fmt(format_args!("failed to create DMG .background dir: {err}")))?;

    let explicit_2x = dmg.background_hidpi.clone();
    if let Some(ref p) = explicit_2x
        && !p.is_file()
    {
        return Err(error_fmt(format_args!(
            "DMG HiDPI background image not found: {}",
            p.display()
        )));
    }
    let bg_2x = explicit_2x.or_else(|| hidpi_sibling_path(bg_1x).filter(|p| p.is_file()));
    if let Some(bg_2x) = bg_2x {
        let out_name = "background.tiff".to_string();
        let out_tiff = bg_dir.join(&out_name);
        run_command_spec(&build_tiffutil_hidpi_command(bg_1x, &bg_2x, &out_tiff), "tiffutil")?;
        return Ok(Some(out_name));
    }

    let file_name = bg_1x
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("background.png")
        .to_string();
    fs::copy(bg_1x, bg_dir.join(&file_name)).map_err(|err| {
        error_fmt(format_args!(
            "failed to copy DMG background {}: {err}",
            bg_1x.display()
        ))
    })?;
    Ok(Some(file_name))
}

fn create_applications_symlink(stage_dir: &Path) -> Result<(), CliError> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/Applications", stage_dir.join("Applications")).map_err(
            |err| error_fmt(format_args!("failed to create Applications symlink: {err}")),
        )
    }
    #[cfg(not(unix))]
    {
        let _ = stage_dir;
        Err(CliError::new(
            "creating a macOS DMG Applications symlink requires a macOS host",
        ))
    }
}

/// Builds (and, when an explicit signing identity is provided, codesigns) the `.dmg` for `app_dir`.
pub fn build_dmg(
    cfg: &ResolvedBundleConfig,
    app_dir: &Path,
    dmg_path: &Path,
    sign_mode: Option<&MacSignMode>,
) -> Result<(), CliError> {
    let dmg = &cfg.dmg;
    if !dmg.needs_staging() {
        run_command_spec(
            &build_hdiutil_create_command(app_dir, &cfg.name, dmg.format.as_str(), dmg_path),
            "hdiutil",
        )?;
    } else {
        let tmp = PrivateTempDir::new("rune-dmg").map_err(|err| {
            error_fmt(format_args!("failed to create DMG staging directory: {err}"))
        })?;
        let stage_dir = tmp.path().join("stage");
        fs::create_dir_all(&stage_dir).map_err(|err| {
            error_fmt(format_args!("failed to create DMG staging directory: {err}"))
        })?;
        let app_entry = format!("{}.app", cfg.name);
        let staged_app = stage_dir.join(&app_entry);
        // Use `ditto` so framework symlinks, extended attributes, and code signatures stay intact.
        run_command_spec(
            &CommandSpec::new(
                "ditto",
                vec![
                    app_dir.to_string_lossy().into_owned(),
                    staged_app.to_string_lossy().into_owned(),
                ],
            ),
            "ditto",
        )?;
        if dmg.applications_link {
            create_applications_symlink(&stage_dir)?;
        }
        if let Some(vol_icon) = &dmg.volume_icon {
            if !vol_icon.is_file() {
                return Err(error_fmt(format_args!(
                    "DMG volume icon not found: {}",
                    vol_icon.display()
                )));
            }
            fs::copy(vol_icon, stage_dir.join(".VolumeIcon.icns")).map_err(|err| {
                error_fmt(format_args!(
                    "failed to copy DMG volume icon {}: {err}",
                    vol_icon.display()
                ))
            })?;
        }
        let bg_name = stage_background(dmg, &stage_dir)?;

        if dmg.needs_rw_mount() {
            let rw_dmg = tmp.path().join("rw.dmg");
            let mount_point = tmp.path().join("mnt");
            fs::create_dir_all(&mount_point).map_err(|err| {
                error_fmt(format_args!("failed to create DMG mount directory: {err}"))
            })?;
            run_command_spec(
                &build_hdiutil_create_command(&stage_dir, &cfg.name, "UDRW", &rw_dmg),
                "hdiutil",
            )?;
            run_command_spec(&build_hdiutil_attach_command(&rw_dmg, &mount_point), "hdiutil")?;
            let customize = (|| -> Result<(), CliError> {
                if dmg.volume_icon.is_some() {
                    run_command_spec(&build_setfile_icon_command(&mount_point), "SetFile")?;
                }
                if dmg.needs_finder_script() {
                    let script =
                        render_finder_applescript(&cfg.name, &app_entry, dmg, bg_name.as_deref());
                    run_command_spec(&build_osascript_command(&script), "osascript")?;
                }
                Ok(())
            })();
            let detach = run_command_spec(&build_hdiutil_detach_command(&mount_point), "hdiutil");
            customize?;
            detach?;
            run_command_spec(
                &build_hdiutil_convert_command(&rw_dmg, dmg.format, dmg_path),
                "hdiutil",
            )?;
        } else {
            run_command_spec(
                &build_hdiutil_create_command(&stage_dir, &cfg.name, dmg.format.as_str(), dmg_path),
                "hdiutil",
            )?;
        }
    }

    if let Some(MacSignMode::Identity { identity, .. }) = sign_mode {
        run_command_spec(&build_dmg_codesign_command(dmg_path, identity), "codesign")?;
    }
    Ok(())
}
