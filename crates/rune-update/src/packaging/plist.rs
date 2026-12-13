//! Pure-Rust macOS `Info.plist` XML generator with strict XML 1.0 escaping, syntax validation,
//! duplicate/reserved key rejection, and deterministic key ordering.

#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};

use crate::model::UpdateError;

const RESERVED_PLIST_KEYS: &[&str] = &[
    "CFBundleDevelopmentRegion",
    "CFBundleInfoDictionaryVersion",
    "CFBundlePackageType",
    "CFBundleName",
    "CFBundleDisplayName",
    "CFBundleIdentifier",
    "CFBundleExecutable",
    "CFBundleVersion",
    "CFBundleShortVersionString",
    "CFBundleIconFile",
    "LSMinimumSystemVersion",
    "LSApplicationCategoryType",
    "NSHumanReadableCopyright",
    "NSHighResolutionCapable",
    "LSUIElement",
    "CFBundleURLTypes",
    "CFBundleDocumentTypes",
];

/// Custom URL scheme registration emitted under `CFBundleURLTypes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UrlScheme {
    /// Reverse-DNS identifier for this URL type (`CFBundleURLName`).
    pub name: String,
    /// Scheme prefixes handled by the app (`CFBundleURLSchemes`, e.g. `["myapp"]`).
    pub schemes: Vec<String>,
    /// Optional role (`CFBundleTypeRole`, e.g. `"Editor"` or `"Viewer"`).
    pub role: Option<String>,
}

impl UrlScheme {
    pub fn new(name: impl Into<String>, schemes: Vec<String>) -> Self {
        Self {
            name: name.into(),
            schemes,
            role: Some("Editor".to_owned()),
        }
    }
}

/// Document association emitted under `CFBundleDocumentTypes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentType {
    /// Display name for the document type (`CFBundleTypeName`).
    pub name: String,
    /// Application role (`CFBundleTypeRole`, e.g. `"Editor"` or `"Viewer"`).
    pub role: String,
    /// File extensions without leading dots (`CFBundleTypeExtensions`).
    pub extensions: Vec<String>,
    /// Uniform Type Identifiers (`LSItemContentTypes`, e.g. `["public.plain-text"]`).
    pub content_types: Vec<String>,
    /// Optional bundle icon filename (`CFBundleTypeIconFile`).
    pub icon_file: Option<String>,
}

impl DocumentType {
    pub fn new(name: impl Into<String>, role: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            role: role.into(),
            extensions: Vec::new(),
            content_types: Vec::new(),
            icon_file: None,
        }
    }
}

/// Structured macOS application bundle `Info.plist` description.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InfoPlist {
    /// Short bundle name (`CFBundleName`).
    pub bundle_name: String,
    /// Optional user-facing display name (`CFBundleDisplayName`).
    pub display_name: Option<String>,
    /// Reverse-DNS bundle identifier (`CFBundleIdentifier`).
    pub bundle_id: String,
    /// Main executable name under `Contents/MacOS/` (`CFBundleExecutable`).
    pub executable: String,
    /// Build version string (`CFBundleVersion`).
    pub version: String,
    /// Marketing version string (`CFBundleShortVersionString`).
    pub short_version: String,
    /// Optional `.icns` resource name (`CFBundleIconFile`).
    pub icon_file: Option<String>,
    /// Optional minimum macOS version (`LSMinimumSystemVersion`, e.g. `"13.0"`).
    pub minimum_system_version: Option<String>,
    /// Optional App Store / Finder category UTI (`LSApplicationCategoryType`).
    pub category: Option<String>,
    /// Optional human-readable copyright string (`NSHumanReadableCopyright`).
    pub copyright: Option<String>,
    /// Whether the app is an agent/menubar app without a Dock icon (`LSUIElement`).
    pub lsui_element: bool,
    /// Enables Retina rendering (`NSHighResolutionCapable`, defaults to `true`).
    pub high_resolution_capable: bool,
    /// Registered custom URL schemes (`CFBundleURLTypes`).
    pub url_schemes: Vec<UrlScheme>,
    /// Registered file/document types (`CFBundleDocumentTypes`).
    pub document_types: Vec<DocumentType>,
    /// Privacy usage description strings (e.g. `NSCameraUsageDescription`), sorted by key.
    pub usage_descriptions: BTreeMap<String, String>,
    /// Additional custom string keys emitted in deterministic sorted order.
    pub extra_strings: BTreeMap<String, String>,
}

impl InfoPlist {
    /// Creates a minimal valid `InfoPlist` with `short_version` initialized to `version` and
    /// `high_resolution_capable` enabled.
    pub fn new(
        bundle_name: impl Into<String>,
        bundle_id: impl Into<String>,
        executable: impl Into<String>,
        version: impl Into<String>,
    ) -> Self {
        let version = version.into();
        Self {
            bundle_name: bundle_name.into(),
            display_name: None,
            bundle_id: bundle_id.into(),
            executable: executable.into(),
            short_version: version.clone(),
            version,
            icon_file: None,
            minimum_system_version: None,
            category: None,
            copyright: None,
            lsui_element: false,
            high_resolution_capable: true,
            url_schemes: Vec::new(),
            document_types: Vec::new(),
            usage_descriptions: BTreeMap::new(),
            extra_strings: BTreeMap::new(),
        }
    }

    pub fn with_short_version(mut self, short_version: impl Into<String>) -> Self {
        self.short_version = short_version.into();
        self
    }

    pub fn with_display_name(mut self, display_name: impl Into<String>) -> Self {
        self.display_name = Some(display_name.into());
        self
    }

    pub fn with_icon_file(mut self, icon_file: impl Into<String>) -> Self {
        self.icon_file = Some(icon_file.into());
        self
    }

    pub fn with_lsui_element(mut self, lsui_element: bool) -> Self {
        self.lsui_element = lsui_element;
        self
    }

    pub fn with_url_scheme(mut self, scheme: UrlScheme) -> Self {
        self.url_schemes.push(scheme);
        self
    }

    pub fn with_document_type(mut self, doc_type: DocumentType) -> Self {
        self.document_types.push(doc_type);
        self
    }

    pub fn with_usage_description(
        mut self,
        key: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.usage_descriptions
            .insert(key.into(), description.into());
        self
    }

    /// Renders this `InfoPlist` into deterministic Apple Property List 1.0 XML.
    pub fn render(&self) -> Result<String, UpdateError> {
        render_info_plist(self)
    }
}

/// Escapes `&`, `<`, `>`, `"`, and `'` for XML text and attribute content.
pub fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Validates and renders `plist` into deterministic UTF-8 Apple Property List 1.0 XML.
pub fn render_info_plist(plist: &InfoPlist) -> Result<String, UpdateError> {
    validate_non_empty("bundle_name", &plist.bundle_name)?;
    validate_bundle_id(&plist.bundle_id)?;
    validate_non_empty("executable", &plist.executable)?;
    validate_non_empty("version", &plist.version)?;
    validate_non_empty("short_version", &plist.short_version)?;

    let mut out = String::with_capacity(1024);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str("<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ");
    out.push_str("\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n");
    out.push_str("<plist version=\"1.0\">\n<dict>\n");

    push_string(&mut out, 1, "CFBundleDevelopmentRegion", "en")?;
    push_string(&mut out, 1, "CFBundleInfoDictionaryVersion", "6.0")?;
    push_string(&mut out, 1, "CFBundlePackageType", "APPL")?;
    push_string(&mut out, 1, "CFBundleName", &plist.bundle_name)?;
    if let Some(ref display_name) = plist.display_name {
        validate_non_empty("display_name", display_name)?;
        push_string(&mut out, 1, "CFBundleDisplayName", display_name)?;
    }
    push_string(&mut out, 1, "CFBundleIdentifier", &plist.bundle_id)?;
    push_string(&mut out, 1, "CFBundleExecutable", &plist.executable)?;
    push_string(&mut out, 1, "CFBundleVersion", &plist.version)?;
    push_string(
        &mut out,
        1,
        "CFBundleShortVersionString",
        &plist.short_version,
    )?;

    if let Some(ref icon) = plist.icon_file {
        validate_non_empty("icon_file", icon)?;
        push_string(&mut out, 1, "CFBundleIconFile", icon)?;
    }
    if let Some(ref min_os) = plist.minimum_system_version {
        validate_non_empty("minimum_system_version", min_os)?;
        push_string(&mut out, 1, "LSMinimumSystemVersion", min_os)?;
    }
    if let Some(ref category) = plist.category {
        validate_non_empty("category", category)?;
        push_string(&mut out, 1, "LSApplicationCategoryType", category)?;
    }
    if let Some(ref copyright) = plist.copyright {
        validate_text("copyright", copyright)?;
        push_string(&mut out, 1, "NSHumanReadableCopyright", copyright)?;
    }

    push_bool(
        &mut out,
        1,
        "NSHighResolutionCapable",
        plist.high_resolution_capable,
    )?;
    if plist.lsui_element {
        push_bool(&mut out, 1, "LSUIElement", true)?;
    }

    if !plist.url_schemes.is_empty() {
        push_url_schemes(&mut out, &plist.url_schemes)?;
    }
    if !plist.document_types.is_empty() {
        push_document_types(&mut out, &plist.document_types)?;
    }

    let mut emitted_custom: BTreeSet<&str> = BTreeSet::new();
    for (key, value) in &plist.usage_descriptions {
        validate_custom_key("usage_description key", key, &mut emitted_custom)?;
        validate_non_empty("usage_description value", value)?;
        push_string(&mut out, 1, key, value)?;
    }
    for (key, value) in &plist.extra_strings {
        validate_custom_key("extra_strings key", key, &mut emitted_custom)?;
        validate_text("extra_strings value", value)?;
        push_string(&mut out, 1, key, value)?;
    }

    out.push_str("</dict>\n</plist>\n");
    Ok(out)
}

fn push_url_schemes(out: &mut String, schemes: &[UrlScheme]) -> Result<(), UpdateError> {
    push_indent(out, 1);
    out.push_str("<key>CFBundleURLTypes</key>\n");
    push_indent(out, 1);
    out.push_str("<array>\n");
    for entry in schemes {
        validate_non_empty("url_scheme.name", &entry.name)?;
        if entry.schemes.is_empty() {
            return Err(UpdateError::format(
                "InfoPlist URL scheme entry must contain at least one scheme",
            ));
        }
        let mut seen_schemes = BTreeSet::new();
        for scheme in &entry.schemes {
            validate_url_scheme(scheme)?;
            if !seen_schemes.insert(scheme.to_ascii_lowercase()) {
                return Err(UpdateError::format(format!(
                    "InfoPlist URL scheme '{scheme}' is duplicated"
                )));
            }
        }
        push_indent(out, 2);
        out.push_str("<dict>\n");
        if let Some(ref role) = entry.role {
            validate_non_empty("url_scheme.role", role)?;
            push_string(out, 3, "CFBundleTypeRole", role)?;
        }
        push_string(out, 3, "CFBundleURLName", &entry.name)?;
        push_string_array(out, 3, "CFBundleURLSchemes", &entry.schemes)?;
        push_indent(out, 2);
        out.push_str("</dict>\n");
    }
    push_indent(out, 1);
    out.push_str("</array>\n");
    Ok(())
}

fn push_document_types(out: &mut String, docs: &[DocumentType]) -> Result<(), UpdateError> {
    push_indent(out, 1);
    out.push_str("<key>CFBundleDocumentTypes</key>\n");
    push_indent(out, 1);
    out.push_str("<array>\n");
    for doc in docs {
        validate_non_empty("document_type.name", &doc.name)?;
        validate_non_empty("document_type.role", &doc.role)?;
        if doc.extensions.is_empty() && doc.content_types.is_empty() {
            return Err(UpdateError::format(
                "InfoPlist document type must specify extensions or content_types",
            ));
        }
        push_indent(out, 2);
        out.push_str("<dict>\n");
        push_string(out, 3, "CFBundleTypeName", &doc.name)?;
        push_string(out, 3, "CFBundleTypeRole", &doc.role)?;
        if let Some(ref icon) = doc.icon_file {
            validate_non_empty("document_type.icon_file", icon)?;
            push_string(out, 3, "CFBundleTypeIconFile", icon)?;
        }
        if !doc.extensions.is_empty() {
            push_string_array(out, 3, "CFBundleTypeExtensions", &doc.extensions)?;
        }
        if !doc.content_types.is_empty() {
            push_string_array(out, 3, "LSItemContentTypes", &doc.content_types)?;
        }
        push_indent(out, 2);
        out.push_str("</dict>\n");
    }
    push_indent(out, 1);
    out.push_str("</array>\n");
    Ok(())
}

fn push_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push('\t');
    }
}

fn push_string(out: &mut String, depth: usize, key: &str, value: &str) -> Result<(), UpdateError> {
    validate_text("plist key", key)?;
    validate_text("plist value", value)?;
    push_indent(out, depth);
    out.push_str("<key>");
    out.push_str(&escape_xml(key));
    out.push_str("</key>\n");
    push_indent(out, depth);
    out.push_str("<string>");
    out.push_str(&escape_xml(value));
    out.push_str("</string>\n");
    Ok(())
}

fn push_bool(out: &mut String, depth: usize, key: &str, value: bool) -> Result<(), UpdateError> {
    validate_text("plist key", key)?;
    push_indent(out, depth);
    out.push_str("<key>");
    out.push_str(&escape_xml(key));
    out.push_str("</key>\n");
    push_indent(out, depth);
    out.push_str(if value { "<true/>\n" } else { "<false/>\n" });
    Ok(())
}

fn push_string_array(
    out: &mut String,
    depth: usize,
    key: &str,
    items: &[String],
) -> Result<(), UpdateError> {
    push_indent(out, depth);
    out.push_str("<key>");
    out.push_str(&escape_xml(key));
    out.push_str("</key>\n");
    push_indent(out, depth);
    out.push_str("<array>\n");
    for item in items {
        validate_non_empty(key, item)?;
        push_indent(out, depth + 1);
        out.push_str("<string>");
        out.push_str(&escape_xml(item));
        out.push_str("</string>\n");
    }
    push_indent(out, depth);
    out.push_str("</array>\n");
    Ok(())
}

fn validate_bundle_id(bundle_id: &str) -> Result<(), UpdateError> {
    if bundle_id.is_empty()
        || bundle_id.starts_with('.')
        || bundle_id.ends_with('.')
        || !bundle_id.split('.').all(|seg| {
            !seg.is_empty() && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(UpdateError::format(format!(
            "InfoPlist bundle_id '{bundle_id}' must consist of dot-separated [A-Za-z0-9-]+ segments"
        )));
    }
    Ok(())
}

fn validate_url_scheme(scheme: &str) -> Result<(), UpdateError> {
    let bytes = scheme.as_bytes();
    let valid = bytes.first().is_some_and(u8::is_ascii_alphabetic)
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'));
    if !valid {
        return Err(UpdateError::format(format!(
            "InfoPlist URL scheme '{scheme}' must match RFC 3986 [A-Za-z][A-Za-z0-9+.-]*"
        )));
    }
    Ok(())
}

fn validate_custom_key<'a>(
    label: &str,
    key: &'a str,
    emitted: &mut BTreeSet<&'a str>,
) -> Result<(), UpdateError> {
    validate_non_empty(label, key)?;
    if RESERVED_PLIST_KEYS.contains(&key) {
        return Err(UpdateError::format(format!(
            "InfoPlist {label} '{key}' collides with a reserved built-in plist key"
        )));
    }
    if !emitted.insert(key) {
        return Err(UpdateError::format(format!(
            "InfoPlist {label} '{key}' is duplicated across plist sections"
        )));
    }
    Ok(())
}

fn validate_non_empty(label: &str, value: &str) -> Result<(), UpdateError> {
    if value.trim().is_empty() {
        return Err(UpdateError::format(format!(
            "InfoPlist field '{label}' must not be empty"
        )));
    }
    validate_text(label, value)
}

fn validate_text(label: &str, value: &str) -> Result<(), UpdateError> {
    for ch in value.chars() {
        let invalid_ctrl =
            (ch < '\u{0020}' && !matches!(ch, '\t' | '\n' | '\r')) || ch == '\u{007f}';
        let invalid_nonchar = matches!(ch, '\u{fffe}' | '\u{ffff}');
        if invalid_ctrl || invalid_nonchar {
            return Err(UpdateError::format(format!(
                "InfoPlist field '{label}' contains illegal XML 1.0 character U+{:04X}",
                ch as u32
            )));
        }
    }
    Ok(())
}
