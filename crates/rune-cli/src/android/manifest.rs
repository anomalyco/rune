//! Lightweight parser for `AndroidManifest.xml` (`package`, `minSdkVersion`, and launchable activity).

use std::fs;
use std::path::Path;

use crate::CliError;
use crate::args::error_fmt;

pub const DEFAULT_MIN_SDK: u32 = 26;
pub const DEFAULT_ACTIVITY: &str = "dev.rune.RuneActivity";

/// Essential fields extracted from an `AndroidManifest.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAndroidManifest {
    pub package: String,
    pub min_sdk: Option<u32>,
    pub launcher_activity: Option<String>,
}

/// Reads and parses `AndroidManifest.xml` from disk.
pub fn load_android_manifest(path: &Path) -> Result<ParsedAndroidManifest, CliError> {
    let text = fs::read_to_string(path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read AndroidManifest.xml at {}: {err}",
            path.display()
        ))
    })?;
    parse_android_manifest(&text).map_err(|err| {
        error_fmt(format_args!(
            "invalid AndroidManifest.xml ({}): {}",
            path.display(),
            err.message
        ))
    })
}

/// Parses `package`, `android:minSdkVersion`, and the MAIN/LAUNCHER activity name from XML text.
pub fn parse_android_manifest(xml: &str) -> Result<ParsedAndroidManifest, CliError> {
    let clean = strip_xml_comments(xml);

    let manifest_tag = find_opening_tag(&clean, "manifest")
        .ok_or_else(|| CliError::new("missing `<manifest>` element"))?;
    let package = extract_attr(manifest_tag, "package")
        .filter(|p| !p.trim().is_empty())
        .ok_or_else(|| CliError::new("missing `package` attribute on `<manifest>`"))?
        .trim()
        .to_string();
    validate_android_package_id(&package)?;

    let min_sdk = find_opening_tag(&clean, "uses-sdk")
        .and_then(|tag| extract_attr(tag, "android:minSdkVersion"))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v > 0);

    let launcher_activity = find_launcher_activity(&clean, &package);

    Ok(ParsedAndroidManifest {
        package,
        min_sdk,
        launcher_activity,
    })
}

/// Standard Android XML namespace URI for `android:*` attributes.
pub const ANDROID_NS_URI: &str = "http://schemas.android.com/apk/res/android";

/// Outcome of ensuring `extractNativeLibs="true"` on `<application>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtractNativeLibsPatch {
    /// The manifest already sets `extractNativeLibs="true"` in the Android namespace.
    AlreadyEnabled,
    /// Rewritten XML text with `extractNativeLibs="true"` added to `<application>`.
    Patched(String),
}

enum AndroidNs<'a> {
    Declared(&'a str),
    Undeclared { android_prefix_taken: bool },
}

/// Reads `AndroidManifest.xml` and prepares it for `--compress-native-libs`.
pub fn prepare_manifest_for_compressed_libs(
    path: &Path,
) -> Result<ExtractNativeLibsPatch, CliError> {
    let text = fs::read_to_string(path).map_err(|err| {
        error_fmt(format_args!(
            "failed to read AndroidManifest.xml at {}: {err}",
            path.display()
        ))
    })?;
    ensure_extract_native_libs_true(&text).map_err(|err| {
        error_fmt(format_args!(
            "AndroidManifest.xml ({}): {}",
            path.display(),
            err.message
        ))
    })
}

/// Ensures `<application>` in `AndroidManifest.xml` enables `extractNativeLibs="true"` in the
/// `http://schemas.android.com/apk/res/android` namespace.
///
/// Resolves any declared `xmlns:<prefix>="http://schemas.android.com/apk/res/android"` prefix
/// (falling back to declaring `xmlns:android` only if no Android namespace is present), checks
/// exact XML attributes (never substrings inside other attribute values), and fails with a clear
/// conflict error when `extractNativeLibs="false"` (or another non-`"true"` value) is explicitly set.
pub fn ensure_extract_native_libs_true(xml: &str) -> Result<ExtractNativeLibsPatch, CliError> {
    let Some((start, end)) = find_opening_tag_span(xml, "application") else {
        return Err(CliError::new(
            "missing `<application>` element required for `android:extractNativeLibs=\"true\"`",
        ));
    };
    let app_tag = &xml[start..end];
    let manifest_tag = find_opening_tag_span(xml, "manifest").map(|(s, e)| &xml[s..e]);
    let ns = resolve_android_ns_prefix(manifest_tag, app_tag);

    let (attr_name, insertion) = match ns {
        AndroidNs::Declared(prefix) => (
            format!("{prefix}:extractNativeLibs"),
            format!("{prefix}:extractNativeLibs=\"true\""),
        ),
        AndroidNs::Undeclared {
            android_prefix_taken: false,
        } => (
            "android:extractNativeLibs".to_string(),
            format!("xmlns:android=\"{ANDROID_NS_URI}\" android:extractNativeLibs=\"true\""),
        ),
        AndroidNs::Undeclared {
            android_prefix_taken: true,
        } => (
            "rune_android:extractNativeLibs".to_string(),
            format!(
                "xmlns:rune_android=\"{ANDROID_NS_URI}\" rune_android:extractNativeLibs=\"true\""
            ),
        ),
    };

    if let Some(raw_val) = extract_attr(app_tag, &attr_name) {
        let val = raw_val.trim();
        if val.eq_ignore_ascii_case("true") {
            return Ok(ExtractNativeLibsPatch::AlreadyEnabled);
        }
        if val.eq_ignore_ascii_case("false") {
            return Err(error_fmt(format_args!(
                "explicitly sets `{attr_name}=\"false\"`, which conflicts with `--compress-native-libs` / `--compact` (`compress_native_libs = true`); remove `{attr_name}=\"false\"`, set it to `\"true\"`, or disable compressed native libraries"
            )));
        }
        return Err(error_fmt(format_args!(
            "explicitly sets `{attr_name}=\"{val}\"` which cannot be combined with `--compress-native-libs` / `--compact`; set it to `\"true\"` or omit it"
        )));
    }

    let close_len = if app_tag.ends_with("/>") { 2 } else { 1 };
    let insert_at = end - close_len;
    let needs_leading_space = !xml[..insert_at].ends_with(|c: char| c.is_ascii_whitespace());
    let mut patched = String::with_capacity(xml.len() + insertion.len() + 2);
    patched.push_str(&xml[..insert_at]);
    if needs_leading_space {
        patched.push(' ');
    }
    patched.push_str(&insertion);
    if close_len == 2 && !needs_leading_space {
        patched.push(' ');
    }
    patched.push_str(&xml[insert_at..]);
    Ok(ExtractNativeLibsPatch::Patched(patched))
}

fn resolve_android_ns_prefix<'a>(
    manifest_tag: Option<&'a str>,
    app_tag: &'a str,
) -> AndroidNs<'a> {
    let mut seen_prefixes: Vec<&'a str> = Vec::new();
    let mut android_prefix_taken = false;
    // `<application>` namespace declarations shadow `<manifest>` declarations.
    for tag in std::iter::once(app_tag).chain(manifest_tag) {
        for (name, val) in iter_tag_attrs(tag) {
            if let Some(prefix) = name.strip_prefix("xmlns:")
                && !prefix.is_empty()
                && !seen_prefixes.contains(&prefix)
            {
                seen_prefixes.push(prefix);
                if val.trim() == ANDROID_NS_URI {
                    return AndroidNs::Declared(prefix);
                }
                if prefix == "android" {
                    android_prefix_taken = true;
                }
            }
        }
    }
    AndroidNs::Undeclared {
        android_prefix_taken,
    }
}

pub(super) fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 4..];
        if let Some(end) = after_start.find("-->") {
            rest = &after_start[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

pub(super) fn find_opening_tag_span(xml: &str, tag_name: &str) -> Option<(usize, usize)> {
    let needle = format!("<{tag_name}");
    let needle_bytes = needle.as_bytes();
    let bytes = xml.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx..].starts_with(b"<!--") {
            if let Some(end_rel) = xml[idx + 4..].find("-->") {
                idx += 4 + end_rel + 3;
                continue;
            }
            return None;
        }
        if bytes[idx..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = xml[idx + 9..].find("]]>") {
                idx += 9 + end_rel + 3;
                continue;
            }
            return None;
        }
        if bytes[idx..].starts_with(needle_bytes) {
            let after_name = idx + needle_bytes.len();
            let next_byte = bytes.get(after_name).copied();
            if next_byte.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
                if let Some(end_rel) = find_tag_end(&xml[idx..]) {
                    return Some((idx, idx + end_rel + 1));
                }
            }
            idx = after_name;
            continue;
        }
        idx += 1;
    }
    None
}

fn find_opening_tag<'a>(xml: &'a str, tag_name: &str) -> Option<&'a str> {
    let needle = format!("<{tag_name}");
    let mut offset = 0usize;
    while let Some(rel) = xml[offset..].find(&needle) {
        let start = offset + rel;
        let after_name = start + needle.len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        if next_byte.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
            if let Some(end_rel) = find_tag_end(&xml[start..]) {
                return Some(&xml[start..=start + end_rel]);
            }
        }
        offset = after_name;
    }
    None
}

fn find_launcher_activity(xml: &str, package: &str) -> Option<String> {
    let mut offset = 0usize;
    while let Some(rel) = xml[offset..].find("<activity") {
        let start = offset + rel;
        let after_name = start + "<activity".len();
        let next_byte = xml.as_bytes().get(after_name).copied();
        offset = after_name;
        if !next_byte.is_some_and(|b| b.is_ascii_whitespace() || b == b'>' || b == b'/') {
            continue;
        }
        let Some(open_end_rel) = find_tag_end(&xml[start..]) else {
            break;
        };
        let open_tag = &xml[start..=start + open_end_rel];
        if open_tag.ends_with("/>") {
            offset = start + open_end_rel + 1;
            continue;
        }
        let body_start = start + open_end_rel + 1;
        let Some(close_rel) = xml[body_start..].find("</activity>") else {
            break;
        };
        let body = &xml[body_start..body_start + close_rel];
        offset = body_start + close_rel + "</activity>".len();

        let has_main = body.contains("android.intent.action.MAIN");
        let has_launcher = body.contains("android.intent.category.LAUNCHER");
        if has_main && has_launcher {
            if let Some(raw_name) = extract_attr(open_tag, "android:name") {
                return Some(resolve_activity_name(package, raw_name.trim()));
            }
        }
    }
    None
}

/// Resolves shorthand Android component names (`.MainActivity` or `MainActivity`) against `package`.
pub fn resolve_activity_name(package: &str, raw_name: &str) -> String {
    if raw_name.starts_with('.') {
        format!("{package}{raw_name}")
    } else if !raw_name.contains('.') {
        format!("{package}.{raw_name}")
    } else {
        raw_name.to_string()
    }
}

/// Validates an Android application / package identifier (e.g. `dev.rune.hello`).
///
/// Requires at least two dot-separated ASCII identifier segments (`[A-Za-z][A-Za-z0-9_]*`)
/// and rejects leading dashes, whitespace, and shell metacharacters.
pub fn validate_android_package_id(app_id: &str) -> Result<(), CliError> {
    if app_id.is_empty() || app_id.starts_with('-') {
        return Err(error_fmt(format_args!(
            "invalid Android package id '{app_id}': must be a dot-separated identifier (for example `dev.rune.app`)"
        )));
    }
    let mut segments = 0usize;
    for seg in app_id.split('.') {
        let mut bytes = seg.bytes();
        let Some(first) = bytes.next() else {
            return Err(error_fmt(format_args!(
                "invalid Android package id '{app_id}': empty segment"
            )));
        };
        if !first.is_ascii_alphabetic()
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(error_fmt(format_args!(
                "invalid Android package id '{app_id}': segment '{seg}' must match [A-Za-z][A-Za-z0-9_]*"
            )));
        }
        segments += 1;
    }
    if segments < 2 {
        return Err(error_fmt(format_args!(
            "invalid Android package id '{app_id}': must contain at least one '.' separator"
        )));
    }
    Ok(())
}

/// Validates an Android activity class name (e.g. `dev.rune.RuneActivity`, `.MainActivity`, or
/// `com.example.Outer$Inner`), rejecting empty names, leading dashes, and shell metacharacters.
pub fn validate_android_activity_name(activity: &str) -> Result<(), CliError> {
    if activity.is_empty() || activity.starts_with('-') {
        return Err(error_fmt(format_args!(
            "invalid Android activity name '{activity}': must be a valid Java/Kotlin class name"
        )));
    }
    let body = activity.strip_prefix('.').unwrap_or(activity);
    if body.is_empty() {
        return Err(error_fmt(format_args!(
            "invalid Android activity name '{activity}': missing class name"
        )));
    }
    for seg in body.split('.') {
        let mut bytes = seg.bytes();
        let Some(first) = bytes.next() else {
            return Err(error_fmt(format_args!(
                "invalid Android activity name '{activity}': empty segment"
            )));
        };
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
        {
            return Err(error_fmt(format_args!(
                "invalid Android activity name '{activity}': segment '{seg}' contains disallowed characters"
            )));
        }
    }
    Ok(())
}

pub(super) fn find_tag_end(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => return Some(idx),
                _ => {}
            },
        }
    }
    None
}

pub(super) fn extract_attr<'a>(tag: &'a str, attr_name: &str) -> Option<&'a str> {
    iter_tag_attrs(tag)
        .into_iter()
        .find(|(name, _)| *name == attr_name)
        .map(|(_, val)| val)
}

pub(super) fn iter_tag_attrs(tag: &str) -> Vec<(&str, &str)> {
    let bytes = tag.as_bytes();
    let mut idx = 0usize;
    // Skip leading `<` and the element tag name itself.
    while idx < bytes.len() && (bytes[idx] == b'<' || bytes[idx].is_ascii_whitespace()) {
        idx += 1;
    }
    while idx < bytes.len()
        && !bytes[idx].is_ascii_whitespace()
        && bytes[idx] != b'>'
        && bytes[idx] != b'/'
    {
        idx += 1;
    }

    let mut attrs = Vec::new();
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx >= bytes.len() || bytes[idx] == b'>' || bytes[idx] == b'/' {
            break;
        }
        let name_start = idx;
        while idx < bytes.len()
            && !bytes[idx].is_ascii_whitespace()
            && bytes[idx] != b'='
            && bytes[idx] != b'>'
            && bytes[idx] != b'/'
        {
            idx += 1;
        }
        let name = &tag[name_start..idx];
        while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'=' {
            idx += 1;
            while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                idx += 1;
            }
            if idx < bytes.len() && (bytes[idx] == b'"' || bytes[idx] == b'\'') {
                let q = bytes[idx];
                idx += 1;
                let val_start = idx;
                while idx < bytes.len() && bytes[idx] != q {
                    idx += 1;
                }
                let val = &tag[val_start..idx];
                if idx < bytes.len() {
                    idx += 1;
                }
                if !name.is_empty() {
                    attrs.push((name, val));
                }
            }
        }
    }
    attrs
}