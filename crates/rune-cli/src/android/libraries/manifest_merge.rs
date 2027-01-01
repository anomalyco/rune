//! Lightweight, pure-Rust `AndroidManifest.xml` merger for unpacked `.aar` libraries.
//!
//! Merges top-level `<manifest>` declarations (permissions, features, queries, screen support)
//! and `<application>` components (activities, services, receivers, providers, `meta-data`,
//! `uses-library`, `uses-native-library`, `property`, `profileable`) from each `.aar` into the
//! app's manifest:
//! - App declarations win over library declarations; earlier libraries win over later ones.
//! - Shorthand component names (`.Foo` or `Foo`) are resolved against the library's `package`.
//! - `${applicationId}` placeholders in merged attribute values are replaced with the app's
//!   package ID.
//! - `tools:*` attributes (and `xmlns:tools`) are stripped from merged elements so `aapt2 link`
//!   does not fail on an unbound prefix; elements with `tools:node="remove"` / `"removeAll"` are
//!   skipped. Full AGP manifest-merger directives (such as `tools:replace` or deep attribute-level
//!   merging) and custom placeholders beyond `${applicationId}` are intentionally out of scope.

use std::collections::BTreeSet;

use crate::CliError;
use crate::android::manifest::{
    extract_attr, find_opening_tag_span, find_tag_end, iter_tag_attrs, resolve_activity_name,
    strip_xml_comments, validate_android_package_id,
};
use crate::args::error_fmt;

const TOOLS_NS_URI: &str = "http://schemas.android.com/tools";

const MANIFEST_CHILD_TAGS: &[&str] = &[
    "uses-permission",
    "uses-permission-sdk-23",
    "permission",
    "permission-group",
    "permission-tree",
    "uses-feature",
    "queries",
    "supports-screens",
];

const APPLICATION_CHILD_TAGS: &[&str] = &[
    "activity",
    "activity-alias",
    "service",
    "receiver",
    "provider",
    "meta-data",
    "uses-library",
    "uses-native-library",
    "property",
    "profileable",
];

const COMPONENT_TAGS: &[&str] = &[
    "activity",
    "activity-alias",
    "service",
    "receiver",
    "provider",
];

/// Parsed metadata and comment-stripped XML of an `.aar` library's `AndroidManifest.xml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryManifest {
    pub label: String,
    pub package: Option<String>,
    pub min_sdk: Option<u32>,
    pub xml: String,
}

/// Parses an `.aar` library's `AndroidManifest.xml`.
pub fn parse_library_manifest(label: &str, xml: &str) -> Result<LibraryManifest, CliError> {
    let clean = strip_xml_comments(xml);
    let Some((start, end)) = find_opening_tag_span(&clean, "manifest") else {
        return Err(error_fmt(format_args!(
            "invalid AndroidManifest.xml in library `{label}`: missing `<manifest>` element"
        )));
    };
    let manifest_tag = &clean[start..end];
    let package = match extract_attr(manifest_tag, "package").map(str::trim) {
        Some(p) if !p.is_empty() => {
            validate_android_package_id(p).map_err(|err| {
                error_fmt(format_args!(
                    "invalid AndroidManifest.xml in library `{label}`: {}",
                    err.message
                ))
            })?;
            Some(p.to_string())
        }
        _ => None,
    };
    let min_sdk = find_opening_tag_span(&clean, "uses-sdk")
        .and_then(|(s, e)| extract_attr(&clean[s..e], "android:minSdkVersion"))
        .and_then(|v| v.trim().parse::<u32>().ok())
        .filter(|&v| v > 0);

    Ok(LibraryManifest {
        label: label.to_string(),
        package,
        min_sdk,
        xml: clean,
    })
}

/// Merges `libraries` into `app_xml`, returning `Ok(None)` when no new elements need to be added
/// (so callers can keep the original manifest file untouched).
pub fn merge_library_manifests(
    app_xml: &str,
    app_package: &str,
    libraries: &[LibraryManifest],
) -> Result<Option<String>, CliError> {
    if libraries.is_empty() {
        return Ok(None);
    }

    let app_clean = strip_xml_comments(app_xml);
    let mut seen_manifest: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seen_app: BTreeSet<(String, String)> = BTreeSet::new();

    if let Some(ElementSpan::Open {
        open_end,
        close_start,
        ..
    }) = find_element_span(&app_clean, "manifest")?
    {
        for child in parse_direct_children(&app_clean, open_end, close_start, "app manifest")? {
            if MANIFEST_CHILD_TAGS.contains(&child.name) {
                let key = element_key(child.name, child.open_tag, child.full, None);
                seen_manifest.insert((child.name.to_string(), key));
            }
        }
    } else {
        return Err(CliError::new(
            "app AndroidManifest.xml is missing a non-empty `<manifest>` element",
        ));
    }

    if let Some(ElementSpan::Open {
        open_end,
        close_start,
        ..
    }) = find_element_span(&app_clean, "application")?
    {
        for child in parse_direct_children(&app_clean, open_end, close_start, "app manifest")? {
            if APPLICATION_CHILD_TAGS.contains(&child.name) {
                let key = element_key(child.name, child.open_tag, child.full, Some(app_package));
                seen_app.insert((child.name.to_string(), key));
            }
        }
    }

    let mut new_manifest_children: Vec<String> = Vec::new();
    let mut new_app_children: Vec<String> = Vec::new();

    for lib in libraries {
        let Some(ElementSpan::Open {
            open_start,
            open_end,
            close_start,
            ..
        }) = find_element_span(&lib.xml, "manifest")?
        else {
            continue;
        };
        let manifest_tag = &lib.xml[open_start..open_end];
        let tools_prefix = find_tools_prefix(manifest_tag).unwrap_or("tools");

        for child in parse_direct_children(&lib.xml, open_end, close_start, &lib.label)? {
            if MANIFEST_CHILD_TAGS.contains(&child.name) {
                if let Some((key, rendered)) =
                    rewrite_library_element(&child, lib.package.as_deref(), app_package, tools_prefix)
                    && seen_manifest.insert((child.name.to_string(), key))
                {
                    new_manifest_children.push(rendered);
                }
            } else if child.name == "application"
                && !child.open_tag.ends_with("/>")
                && let Some(ElementSpan::Open {
                    open_end: app_open_end,
                    close_start: app_close_start,
                    ..
                }) = find_element_span(child.full, "application")?
            {
                let app_tools = find_tools_prefix(child.open_tag).unwrap_or(tools_prefix);
                for app_child in
                    parse_direct_children(child.full, app_open_end, app_close_start, &lib.label)?
                {
                    if APPLICATION_CHILD_TAGS.contains(&app_child.name)
                        && let Some((key, rendered)) = rewrite_library_element(
                            &app_child,
                            lib.package.as_deref(),
                            app_package,
                            app_tools,
                        )
                        && seen_app.insert((app_child.name.to_string(), key))
                    {
                        new_app_children.push(rendered);
                    }
                }
            }
        }
    }

    if new_manifest_children.is_empty() && new_app_children.is_empty() {
        return Ok(None);
    }

    let mut out = app_xml.to_string();
    if !new_app_children.is_empty() {
        let block = format_indented_block(&new_app_children, "        ");
        match find_element_span(&out, "application")? {
            Some(ElementSpan::Open { close_start, .. }) => {
                let mut insertion = String::new();
                if !out[..close_start].ends_with('\n') {
                    insertion.push('\n');
                }
                insertion.push_str(&block);
                insertion.push_str("    ");
                out.insert_str(close_start, &insertion);
            }
            Some(ElementSpan::SelfClosing { open_end, .. }) => {
                let close_slash = open_end - 2;
                let replacement = format!(">\n{block}    </application>");
                out.replace_range(close_slash..open_end, &replacement);
            }
            None => {
                return Err(CliError::new(
                    "app AndroidManifest.xml is missing `<application>` required to merge `.aar` components",
                ));
            }
        }
    }

    if !new_manifest_children.is_empty() {
        let block = format_indented_block(&new_manifest_children, "    ");
        let insert_at = match find_element_span(&out, "application")? {
            Some(ElementSpan::Open { open_start, .. })
            | Some(ElementSpan::SelfClosing { open_start, .. }) => open_start,
            None => match find_element_span(&out, "manifest")? {
                Some(ElementSpan::Open { close_start, .. }) => close_start,
                _ => {
                    return Err(CliError::new(
                        "app AndroidManifest.xml is missing closing `</manifest>`",
                    ));
                }
            },
        };
        let line_start = out[..insert_at].rfind('\n').map_or(insert_at, |nl| {
            if out[nl + 1..insert_at]
                .bytes()
                .all(|b| b == b' ' || b == b'\t')
            {
                nl + 1
            } else {
                insert_at
            }
        });
        let mut insertion = String::new();
        if line_start == insert_at && !out[..insert_at].ends_with('\n') {
            insertion.push('\n');
        }
        insertion.push_str(&block);
        out.insert_str(line_start, &insertion);
    }

    Ok(Some(out))
}

enum ElementSpan {
    SelfClosing {
        open_start: usize,
        open_end: usize,
    },
    Open {
        open_start: usize,
        open_end: usize,
        close_start: usize,
    },
}

struct XmlElement<'a> {
    name: &'a str,
    open_tag: &'a str,
    full: &'a str,
}

fn find_tools_prefix(tag: &str) -> Option<&str> {
    for (name, val) in iter_tag_attrs(tag) {
        if let Some(prefix) = name.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && val.trim() == TOOLS_NS_URI
        {
            return Some(prefix);
        }
    }
    None
}

fn find_element_span(xml: &str, tag_name: &str) -> Result<Option<ElementSpan>, CliError> {
    let Some((open_start, open_end)) = find_opening_tag_span(xml, tag_name) else {
        return Ok(None);
    };
    if xml[open_start..open_end].ends_with("/>") {
        return Ok(Some(ElementSpan::SelfClosing {
            open_start,
            open_end,
        }));
    }
    let Some((close_start, _close_end)) = find_matching_close(xml, open_end, tag_name) else {
        return Err(error_fmt(format_args!(
            "unclosed `<{tag_name}>` element in AndroidManifest.xml"
        )));
    };
    Ok(Some(ElementSpan::Open {
        open_start,
        open_end,
        close_start,
    }))
}

fn find_matching_close(xml: &str, mut idx: usize, tag_name: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut depth = 1usize;
    while idx < bytes.len() {
        if bytes[idx] != b'<' {
            idx += 1;
            continue;
        }
        if bytes[idx..].starts_with(b"<!--") {
            let end_rel = xml[idx + 4..].find("-->")?;
            idx += 4 + end_rel + 3;
            continue;
        }
        if bytes[idx..].starts_with(b"<![CDATA[") {
            let end_rel = xml[idx + 9..].find("]]>")?;
            idx += 9 + end_rel + 3;
            continue;
        }
        if bytes[idx..].starts_with(b"<?") || bytes[idx..].starts_with(b"<!") {
            let end_rel = find_tag_end(&xml[idx..])?;
            idx += end_rel + 1;
            continue;
        }
        let end_rel = find_tag_end(&xml[idx..])?;
        let tag_end = idx + end_rel + 1;
        let tag = &xml[idx..tag_end];
        if let Some(rest) = tag.strip_prefix("</") {
            let name = rest
                .trim_end_matches('>')
                .trim();
            if name == tag_name {
                depth -= 1;
                if depth == 0 {
                    return Some((idx, tag_end));
                }
            }
        } else if !tag.ends_with("/>") && tag_name_of(tag) == Some(tag_name) {
            depth += 1;
        }
        idx = tag_end;
    }
    None
}

fn parse_direct_children<'a>(
    xml: &'a str,
    start: usize,
    end: usize,
    label: &str,
) -> Result<Vec<XmlElement<'a>>, CliError> {
    let slice = &xml[start..end];
    let bytes = slice.as_bytes();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while idx < bytes.len() {
        if bytes[idx] != b'<' {
            idx += 1;
            continue;
        }
        if bytes[idx..].starts_with(b"<![CDATA[") {
            let Some(rel) = slice[idx + 9..].find("]]>") else {
                break;
            };
            idx += 9 + rel + 3;
            continue;
        }
        if bytes[idx..].starts_with(b"<?")
            || bytes[idx..].starts_with(b"<!")
            || bytes[idx..].starts_with(b"</")
        {
            let Some(rel) = find_tag_end(&slice[idx..]) else {
                break;
            };
            idx += rel + 1;
            continue;
        }
        let Some(end_rel) = find_tag_end(&slice[idx..]) else {
            return Err(error_fmt(format_args!(
                "malformed XML tag in AndroidManifest.xml ({label})"
            )));
        };
        let open_end = idx + end_rel + 1;
        let open_tag = &slice[idx..open_end];
        let Some(name) = tag_name_of(open_tag) else {
            idx = open_end;
            continue;
        };
        if open_tag.ends_with("/>") {
            out.push(XmlElement {
                name,
                open_tag,
                full: open_tag,
            });
            idx = open_end;
        } else {
            let Some((_close_start, close_end)) = find_matching_close(slice, open_end, name) else {
                return Err(error_fmt(format_args!(
                    "unclosed `<{name}>` element in AndroidManifest.xml ({label})"
                )));
            };
            out.push(XmlElement {
                name,
                open_tag,
                full: &slice[idx..close_end],
            });
            idx = close_end;
        }
    }
    Ok(out)
}

fn tag_name_of(tag: &str) -> Option<&str> {
    let rest = tag.strip_prefix('<')?;
    let len = rest
        .bytes()
        .take_while(|b| !b.is_ascii_whitespace() && *b != b'>' && *b != b'/')
        .count();
    (len > 0).then_some(&rest[..len])
}

fn element_key(tag_name: &str, open_tag: &str, full: &str, pkg: Option<&str>) -> String {
    if let Some(raw_name) = extract_attr(open_tag, "android:name").map(str::trim)
        && !raw_name.is_empty()
    {
        if let Some(pkg) = pkg
            && COMPONENT_TAGS.contains(&tag_name)
        {
            return resolve_activity_name(pkg, raw_name);
        }
        return raw_name.to_string();
    }
    if tag_name == "uses-feature"
        && let Some(gl) = extract_attr(open_tag, "android:glEsVersion").map(str::trim)
        && !gl.is_empty()
    {
        return format!("glEsVersion={gl}");
    }
    collapse_ws(full)
}

fn rewrite_library_element(
    elem: &XmlElement<'_>,
    lib_package: Option<&str>,
    app_package: &str,
    tools_prefix: &str,
) -> Option<(String, String)> {
    let tools_node_attr = format!("{tools_prefix}:node");
    if let Some(node) = extract_attr(elem.open_tag, &tools_node_attr).map(str::trim)
        && (node == "remove" || node == "removeAll")
    {
        return None;
    }

    let bytes = elem.full.as_bytes();
    let mut out = String::with_capacity(elem.full.len() + 32);
    let mut idx = 0usize;
    let mut is_root = true;
    let mut root_open_end = 0usize;

    while idx < bytes.len() {
        let Some(rel) = elem.full[idx..].find('<') else {
            out.push_str(&elem.full[idx..]);
            break;
        };
        out.push_str(&elem.full[idx..idx + rel]);
        idx += rel;

        if bytes[idx..].starts_with(b"<![CDATA[") {
            if let Some(end_rel) = elem.full[idx + 9..].find("]]>") {
                let end = idx + 9 + end_rel + 3;
                out.push_str(&elem.full[idx..end]);
                idx = end;
                continue;
            }
            out.push_str(&elem.full[idx..]);
            break;
        }
        let Some(end_rel) = find_tag_end(&elem.full[idx..]) else {
            out.push_str(&elem.full[idx..]);
            break;
        };
        let tag_end = idx + end_rel + 1;
        let tag = &elem.full[idx..tag_end];
        if tag.starts_with("</") || tag.starts_with("<?") || tag.starts_with("<!") {
            out.push_str(tag);
        } else {
            let rewritten = rewrite_open_tag(
                tag,
                if is_root { lib_package } else { None },
                app_package,
                tools_prefix,
            );
            out.push_str(&rewritten);
            if is_root {
                root_open_end = out.len();
                is_root = false;
            }
        }
        idx = tag_end;
    }

    let root_open = &out[..root_open_end];
    let key = element_key(elem.name, root_open, &out, None);
    Some((key, out))
}

fn rewrite_open_tag(
    tag: &str,
    resolve_pkg: Option<&str>,
    app_package: &str,
    tools_prefix: &str,
) -> String {
    let Some(name) = tag_name_of(tag) else {
        return tag.to_string();
    };
    let self_closing = tag.ends_with("/>");
    let local_tools = find_tools_prefix(tag).unwrap_or(tools_prefix);
    let is_component = COMPONENT_TAGS.contains(&name);

    let mut out = String::with_capacity(tag.len());
    out.push('<');
    out.push_str(name);
    for (attr, raw_val) in iter_tag_attrs(tag) {
        if is_tools_attr(attr, local_tools) || is_tools_attr(attr, tools_prefix) {
            continue;
        }
        let mut val = raw_val.replace("${applicationId}", app_package);
        if let Some(pkg) = resolve_pkg
            && ((is_component && attr == "android:name")
                || (name == "activity-alias" && attr == "android:targetActivity"))
        {
            val = resolve_activity_name(pkg, val.trim());
        }
        out.push(' ');
        out.push_str(attr);
        out.push('=');
        push_quoted_xml_attr(&mut out, &val);
    }
    if self_closing {
        out.push_str(" />");
    } else {
        out.push('>');
    }
    out
}

fn is_tools_attr(attr: &str, prefix: &str) -> bool {
    if let Some(rest) = attr.strip_prefix("xmlns:") {
        return rest == prefix;
    }
    attr.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with(':'))
}

fn push_quoted_xml_attr(out: &mut String, val: &str) {
    if !val.contains('"') {
        out.push('"');
        out.push_str(val);
        out.push('"');
    } else if !val.contains('\'') {
        out.push('\'');
        out.push_str(val);
        out.push('\'');
    } else {
        out.push('"');
        out.push_str(&val.replace('"', "&quot;"));
        out.push('"');
    }
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() {
            if !in_ws && !out.is_empty() {
                out.push(' ');
            }
            in_ws = true;
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn format_indented_block(elements: &[String], indent: &str) -> String {
    let mut out = String::new();
    for elem in elements {
        for line in elem.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            out.push_str(indent);
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}
