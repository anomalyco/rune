//! Generic Windows product identity (`ProductSpec`) for per-user installation, registration,
//! shortcuts, URL schemes, notification identity, and `install.json` receipts.

#![forbid(unsafe_code)]

use std::path::PathBuf;

/// Default toast icon filename shipped beside the app inside the install root.
pub const DEFAULT_NOTIFICATION_ICON: &str = "notification-icon.png";

/// Lightweight identity summary retained for callers that only carry app name, version, and
/// optional companion library name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductIdentity {
    pub app_name: String,
    pub version: String,
    pub companion_dll: Option<String>,
}

/// Windows file-type / document association registered under `HKCU\Software\Classes`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WinFileAssoc {
    /// File extension without leading dot (e.g. `"md"` or `"rune"`).
    pub ext: String,
    /// Optional MIME content type (e.g. `"text/markdown"`).
    pub mime: String,
    /// Optional ProgID written under `HKCU\Software\Classes\<prog_id>`.
    /// Defaults to `<app_id>.<ext>` when empty.
    pub prog_id: String,
    /// Optional human-readable file type description shown in Explorer.
    pub description: String,
    /// Optional document role (e.g. `"Editor"`, `"Viewer"`).
    pub role: String,
}

impl WinFileAssoc {
    /// Creates a file-type association for `ext` (leading dot optional) with an explicit `prog_id`.
    pub fn new(ext: impl Into<String>, prog_id: impl Into<String>) -> Self {
        Self {
            ext: normalize_ext(&ext.into()),
            mime: String::new(),
            prog_id: prog_id.into(),
            description: String::new(),
            role: String::new(),
        }
    }

    pub fn with_mime(mut self, mime: impl Into<String>) -> Self {
        self.mime = mime.into();
        self
    }

    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    pub fn with_role(mut self, role: impl Into<String>) -> Self {
        self.role = role.into();
        self
    }

    /// Returns the lowercased extension with any leading `.` and surrounding whitespace removed.
    pub fn normalized_ext(&self) -> String {
        normalize_ext(&self.ext)
    }

    /// Returns the effective ProgID (`self.prog_id`, or `<app_id>.<ext>` when blank).
    pub fn effective_prog_id(&self, app_id: &str) -> String {
        let trimmed = self.prog_id.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            let ext = self.normalized_ext();
            if ext.is_empty() {
                String::new()
            } else {
                format!("{app_id}.{ext}")
            }
        }
    }

    /// Returns the human-readable description (`self.description`, or `<app_name> <EXT> File`).
    pub fn effective_description(&self, app_name: &str) -> String {
        let trimmed = self.description.trim();
        if !trimmed.is_empty() {
            trimmed.to_owned()
        } else {
            let ext = self.normalized_ext().to_ascii_uppercase();
            format!("{app_name} {ext} File")
        }
    }
}

fn normalize_ext(raw: &str) -> String {
    raw.trim().trim_start_matches('.').to_ascii_lowercase()
}

fn normalize_scheme(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_sep = trimmed
        .strip_suffix("://")
        .or_else(|| trimmed.strip_suffix(':'))
        .unwrap_or(trimmed);
    without_sep.to_ascii_lowercase()
}

/// Complete, app-agnostic Windows installation specification.
///
/// Contains zero hardcoded application names, channels, or `option_env!` reads: every executable
/// name, optional thin-launcher companion DLL, AppUserModelID, URL scheme, publisher display name,
/// and channel pair is supplied explicitly by the host application or installer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductSpec {
    /// Human-readable display name (Start menu shortcut, Apps & features, toast sender).
    pub name: String,
    /// Optional custom Start menu / Desktop / Taskbar shortcut basename (without `.lnk`).
    /// Defaults to `name` when `None` or blank.
    pub shortcut_basename: Option<String>,
    /// Install folder name under `%LOCALAPPDATA%\Programs\` (e.g. `"MyApp"` or `"com.example.app"`).
    pub folder: String,
    /// AppUserModelID and `HKCU\...\Uninstall\<app_id>` registry key name.
    pub app_id: String,
    /// Optional opt-in prefix identifying sibling installs of the same application family
    /// (`<family_prefix>` or `<family_prefix>.*`). Defaults to empty (exact `app_id` only) so
    /// side-by-side `<app_id>.*` channels stay isolated unless configured via
    /// [`Self::with_family`].
    pub family_prefix: String,
    /// Additional exact uninstall key names belonging to the same application family (for example,
    /// legacy renamed IDs). Defaults to empty; configure via [`Self::with_family`].
    pub family_ids: Vec<String>,
    /// Primary URL protocol scheme name (lowercased, without `://`).
    pub scheme: String,
    /// Additional URL protocol scheme names registered alongside [`Self::scheme`].
    pub extra_schemes: Vec<String>,
    /// File-type / document associations registered under `HKCU\Software\Classes`.
    pub file_types: Vec<WinFileAssoc>,
    /// Build version string displayed in Apps & features and PE resources.
    pub version: String,
    /// Executable filename in the install root (e.g. `"my-app.exe"`).
    pub exe: String,
    /// Optional companion library filename beside `exe` for thin-launcher installs.
    pub companion_dll: Option<String>,
    /// Feed application slug recorded in `install.json`.
    pub app: String,
    /// Feed artifact slug recorded in `install.json`.
    pub artifact: String,
    /// Release feed channel recorded in `install.json` (e.g. `"stable"` or `"dev"`).
    pub feed_channel: String,
    /// Build channel accepted alongside `feed_channel` in `install.json` (e.g. `"beta"`).
    pub build_channel: String,
    /// Display publisher name for Apps & features and PE `CompanyName`.
    pub publisher: String,
    /// Homepage URL recorded under `URLInfoAbout` (omitted if empty).
    pub homepage: String,
    /// Optional toast notification icon filename inside the install root.
    pub notification_icon: String,
    /// Additional accepted `install.json` artifact names (for mixed-version or renamed artifacts).
    pub accepted_artifacts: Vec<String>,
    /// Additional executable filenames permitted to coexist inside the install root.
    pub allowed_existing_exes: Vec<String>,
    /// Application data directories that install-location validation must never overlap.
    pub protected_data_dirs: Vec<PathBuf>,
}

impl ProductSpec {
    /// Creates a specification with safe defaults derived from `name`, `app_id`, `exe`, and
    /// `version`.
    ///
    /// The default application family is the exact `app_id` (`family_prefix` and `family_ids` are
    /// empty) so side-by-side `<app_id>.*` channels (such as `.beta` or `.test`) are not treated
    /// as siblings. Opt into prefix or extra-ID matching explicitly via [`Self::with_family`].
    pub fn new(
        name: impl Into<String>,
        app_id: impl Into<String>,
        exe: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        let name = name.into();
        let app_id = app_id.into();
        let folder = folder_of(&name);
        let slug = slug_of(&name);
        Self {
            publisher: name.clone(),
            name,
            shortcut_basename: None,
            folder,
            family_prefix: String::new(),
            family_ids: Vec::new(),
            app_id,
            scheme: slug.clone(),
            extra_schemes: Vec::new(),
            file_types: Vec::new(),
            version: version.into(),
            exe: exe.into(),
            companion_dll: None,
            app: slug.clone(),
            artifact: slug,
            feed_channel: "stable".to_owned(),
            build_channel: "stable".to_owned(),
            homepage: String::new(),
            notification_icon: DEFAULT_NOTIFICATION_ICON.to_owned(),
            accepted_artifacts: Vec::new(),
            allowed_existing_exes: Vec::new(),
            protected_data_dirs: Vec::new(),
        }
    }

    pub fn with_shortcut_basename(mut self, basename: impl Into<String>) -> Self {
        self.shortcut_basename = Some(basename.into());
        self
    }

    /// Validates and returns `<shortcut_basename>.lnk` (or `<name>.lnk` when `shortcut_basename`
    /// is `None`) as a single legal Windows filename.
    pub fn shortcut_file_name(&self) -> Result<String, String> {
        let raw = self.shortcut_basename.as_deref().unwrap_or(&self.name);
        let stem = validate_windows_filename_stem(raw)?;
        Ok(format!("{stem}.lnk"))
    }

    pub fn with_folder(mut self, folder: impl Into<String>) -> Self {
        self.folder = folder.into();
        self
    }

    pub fn with_app_id(mut self, app_id: impl Into<String>) -> Self {
        self.app_id = app_id.into();
        self
    }

    /// Opts into sibling-family matching: when `prefix` is non-empty, [`Self::in_family`] also
    /// matches `<prefix>` and `<prefix>.*` (used for sibling discovery and install-root overlap
    /// checks, not self-update receipt adoption); `extra_ids` adds exact sibling or legacy IDs.
    pub fn with_family(mut self, prefix: impl Into<String>, extra_ids: Vec<String>) -> Self {
        self.family_prefix = prefix.into();
        self.family_ids = extra_ids;
        self
    }

    pub fn with_scheme(mut self, scheme: impl Into<String>) -> Self {
        self.scheme = normalize_scheme(&scheme.into());
        self
    }

    /// Sets additional URL protocol schemes registered alongside [`Self::scheme`].
    pub fn with_extra_schemes(mut self, schemes: Vec<String>) -> Self {
        self.extra_schemes = schemes
            .into_iter()
            .map(|s| normalize_scheme(&s))
            .filter(|s| !s.is_empty())
            .collect();
        self
    }

    /// Sets file-type / document associations registered under `HKCU\Software\Classes`.
    pub fn with_file_types(mut self, file_types: Vec<WinFileAssoc>) -> Self {
        self.file_types = file_types;
        self
    }

    /// Returns the deduplicated list of all non-empty URL schemes (`scheme` followed by
    /// `extra_schemes`, lowercased without `://`).
    pub fn effective_schemes(&self) -> Vec<String> {
        let mut out = Vec::new();
        for raw in std::iter::once(&self.scheme).chain(self.extra_schemes.iter()) {
            let norm = normalize_scheme(raw);
            if !norm.is_empty() && !out.iter().any(|existing: &String| existing == &norm) {
                out.push(norm);
            }
        }
        out
    }

    pub fn with_companion_dll(mut self, dll: impl Into<String>) -> Self {
        self.companion_dll = Some(dll.into());
        self
    }

    pub fn with_app_artifact(
        mut self,
        app: impl Into<String>,
        artifact: impl Into<String>,
    ) -> Self {
        self.app = app.into();
        self.artifact = artifact.into();
        self
    }

    pub fn with_channels(
        mut self,
        build_channel: impl Into<String>,
        feed_channel: impl Into<String>,
    ) -> Self {
        self.build_channel = build_channel.into();
        self.feed_channel = feed_channel.into();
        self
    }

    pub fn with_publisher(mut self, publisher: impl Into<String>) -> Self {
        self.publisher = publisher.into();
        self
    }

    pub fn with_homepage(mut self, homepage: impl Into<String>) -> Self {
        self.homepage = homepage.into();
        self
    }

    pub fn with_accepted_artifacts(mut self, artifacts: Vec<String>) -> Self {
        self.accepted_artifacts = artifacts;
        self
    }

    pub fn with_allowed_existing_exes(mut self, exes: Vec<String>) -> Self {
        self.allowed_existing_exes = exes;
        self
    }

    pub fn with_protected_data_dirs(mut self, dirs: Vec<PathBuf>) -> Self {
        self.protected_data_dirs = dirs;
        self
    }

    pub fn identity(&self) -> ProductIdentity {
        ProductIdentity {
            app_name: self.name.clone(),
            version: self.version.clone(),
            companion_dll: self.companion_dll.clone(),
        }
    }

    /// Returns `true` when `key_name` belongs to this application family (exact match, extra
    /// family ID, or `<family_prefix>` / `<family_prefix>.*`).
    pub fn in_family(&self, key_name: &str) -> bool {
        if key_name.is_empty() {
            return false;
        }
        if key_name == self.app_id || self.family_ids.iter().any(|id| id == key_name) {
            return true;
        }
        !self.family_prefix.is_empty()
            && key_name
                .strip_prefix(self.family_prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    }

    /// Deterministic COM CLSID (`{xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx}`) for the app's Windows
    /// toast activator, derived via 128-bit FNV-1a from `self.app_id`.
    pub fn toast_activator(&self) -> String {
        let hash = self
            .app_id
            .bytes()
            .fold(0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128, |h, b| {
                (h ^ u128::from(b)).wrapping_mul(0x0000_0000_0100_0000_0000_0000_0000_013b)
            });
        let h = ((hash & !(0xf << 76)) | (0x4 << 76)) & !(0x3 << 62) | (0x2 << 62);
        format!(
            "{{{:08x}-{:04x}-{:04x}-{:04x}-{:012x}}}",
            h >> 96,
            (h >> 80) & 0xffff,
            (h >> 64) & 0xffff,
            (h >> 48) & 0xffff,
            h & 0xffff_ffff_ffff
        )
    }
}

fn is_reserved_windows_device_name(stem: &str) -> bool {
    let head = stem.split('.').next().unwrap_or(stem);
    matches!(
        head.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_windows_filename_stem(raw: &str) -> Result<&str, String> {
    if raw.ends_with(' ') || raw.ends_with('.') {
        return Err(format!(
            "shortcut basename {raw:?} must not end with a space or dot"
        ));
    }
    let stem = raw.trim();
    if stem.is_empty() || stem == "." || stem == ".." {
        return Err(format!("shortcut basename {raw:?} is empty or relative"));
    }
    if stem.ends_with('.') {
        return Err(format!(
            "shortcut basename {raw:?} must not end with a trailing dot"
        ));
    }
    if stem.chars().any(|c| {
        c == '/'
            || c == '\\'
            || c == '\0'
            || (c as u32) < 0x20
            || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(format!(
            "shortcut basename {raw:?} contains illegal path or Windows filename characters"
        ));
    }
    if is_reserved_windows_device_name(stem) {
        return Err(format!(
            "shortcut basename {raw:?} uses a reserved Windows device name"
        ));
    }
    Ok(stem)
}

/// Derives a safe folder name from a display name by removing parentheses and normalizing spaces.
pub fn folder_of(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut need_space = false;
    for ch in name.chars() {
        if matches!(ch, '(' | ')') {
            continue;
        }
        if ch.is_whitespace() {
            need_space = !out.is_empty();
        } else {
            if need_space {
                out.push(' ');
                need_space = false;
            }
            out.push(ch);
        }
    }
    if out.is_empty() {
        "RuneApp".to_owned()
    } else {
        out
    }
}

fn slug_of(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_end_matches('-').to_owned();
    if trimmed.is_empty() {
        "rune-app".to_owned()
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::ProductSpec;

    #[test]
    fn default_family_matches_only_exact_app_id() {
        let spec = ProductSpec::new("App", "com.example.app", "app.exe", "1.0.0");
        assert!(spec.family_prefix.is_empty());
        assert!(spec.family_ids.is_empty());
        assert!(spec.in_family("com.example.app"));
        assert!(!spec.in_family("com.example.app.test"));
        assert!(!spec.in_family("com.example.app.beta"));
        assert!(!spec.in_family("com.example.app.dev"));
        assert!(!spec.in_family("com.example.app2"));
        assert!(!spec.in_family("com.example"));
        assert!(!spec.in_family(""));

        let empty = ProductSpec::new("App", "", "app.exe", "1.0.0");
        assert!(!empty.in_family(""));
    }

    #[test]
    fn with_family_opts_into_prefix_and_explicit_ids() {
        let explicit = ProductSpec::new("App", "com.example.app", "app.exe", "1.0.0")
            .with_family("", vec!["com.example.legacy".to_owned()]);
        assert!(explicit.in_family("com.example.app"));
        assert!(explicit.in_family("com.example.legacy"));
        assert!(!explicit.in_family("com.example.app.test"));

        let prefixed = ProductSpec::new("App", "com.example.app", "app.exe", "1.0.0")
            .with_family("com.example.app", Vec::new());
        assert!(prefixed.in_family("com.example.app"));
        assert!(prefixed.in_family("com.example.app.test"));
        assert!(prefixed.in_family("com.example.app.beta"));
        assert!(!prefixed.in_family("com.example.app2"));
        assert!(!prefixed.in_family("com.example"));
    }
}
