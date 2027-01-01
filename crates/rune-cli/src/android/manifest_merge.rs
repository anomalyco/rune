//! Pure-Rust Android `AndroidManifest.xml` merger for `.aar` library packaging.
//!
//! Follows Android Gradle Plugin's `ManifestMerger2` conventions:
//! - checks library `<uses-sdk android:minSdkVersion>` against the app's effective `min_sdk`
//!   (respecting `tools:overrideLibrary`);
//! - expands `${applicationId}` and `${packageName}` placeholders across attribute values and
//!   fails closed on any other unresolved `${...}` placeholder (naming the library and placeholder);
//! - qualifies relative library component class names (`.Foo`, `Foo`) against each AAR's `package`;
//! - merges top-level permissions (widening `maxSdkVersion` to unbounded or `max`), features
//!   (preserving implicit `required="true"`), and `<queries>` elements, plus `<application>`
//!   components (`<activity>`, `<activity-alias>`, `<service>`, `<receiver>`, `<provider>`,
//!   `<meta-data>`, `<uses-library>`, `<uses-native-library>`, `<property>`, `<profileable>`) and
//!   their nested children (such as `<meta-data>` inside `androidx.startup.InitializationProvider`);
//! - resolves scoped `xmlns:tools` per element, honors `tools:node="remove"` and
//!   `tools:node="replace"` across top-level, component, and nested elements (including higher-
//!   priority libraries suppressing lower-priority ones), lifts non-tools `xmlns:*` declarations,
//!   and strips all `tools:*` attributes before `aapt2 link`.

use std::collections::BTreeSet;

use crate::CliError;
use crate::android::manifest::{
    ANDROID_NS_URI, resolve_activity_name, validate_android_package_id,
};
use crate::android::xml::{XmlElement, XmlNode, parse_xml_document, serialize_xml_document};
use crate::args::error_fmt;

const TOOLS_NS_URI: &str = "http://schemas.android.com/tools";

const MERGEABLE_TOP_LEVEL_TAGS: &[&str] = &[
    "uses-permission", "uses-permission-sdk-23", "permission", "permission-group",
    "permission-tree", "uses-feature", "uses-configuration", "supports-gl-texture",
];

const MERGEABLE_APP_CHILD_TAGS: &[&str] = &[
    "activity", "activity-alias", "service", "receiver", "provider",
    "meta-data", "uses-library", "uses-native-library", "property", "profileable",
];

const COMPONENT_CLASS_TAGS: &[&str] = &[
    "activity", "activity-alias", "service", "receiver", "provider",
];

#[derive(Default)]
struct MergeDirectives {
    removed_top: BTreeSet<(String, String)>,
    replaced_top: BTreeSet<(String, String)>,
    removed_app: BTreeSet<(String, String)>,
    replaced_app: BTreeSet<(String, String)>,
    removed_nested: BTreeSet<(String, String, String, String)>,
    replaced_nested: BTreeSet<(String, String, String, String)>,
}

/// Extracts and validates the `package` attribute from an AAR's `AndroidManifest.xml`, if present.
pub fn parse_aar_manifest_package(xml: &str) -> Result<Option<String>, CliError> {
    let root = parse_xml_document(xml)?;
    if root.name != "manifest" {
        return Err(error_fmt(format_args!(
            "expected `<manifest>` root element, found `<{}>`",
            root.name
        )));
    }
    match root.attr("package").map(str::trim).filter(|s| !s.is_empty()) {
        Some(pkg) => {
            validate_android_package_id(pkg)?;
            Ok(Some(pkg.to_string()))
        }
        None => Ok(None),
    }
}

/// Merges one or more AAR `AndroidManifest.xml` documents into the app's `AndroidManifest.xml`.
///
/// `lib_manifests` entries are `(display_label, xml_text)` in library priority order (earlier
/// libraries take precedence over later libraries; the app manifest always takes highest
/// precedence).
pub fn merge_android_manifests(
    app_xml: &str,
    app_package: &str,
    app_min_sdk: u32,
    lib_manifests: &[(String, String)],
) -> Result<String, CliError> {
    let mut app_root = parse_xml_document(app_xml).map_err(|err| {
        error_fmt(format_args!(
            "failed to parse app AndroidManifest.xml: {}",
            err.message
        ))
    })?;
    if app_root.name != "manifest" {
        return Err(error_fmt(format_args!(
            "app AndroidManifest.xml root element must be `<manifest>`, found `<{}>`",
            app_root.name
        )));
    }

    let app_android_prefix = find_ns_prefix(&app_root, ANDROID_NS_URI)
        .unwrap_or("android")
        .to_string();
    if find_ns_prefix(&app_root, ANDROID_NS_URI).is_none() {
        app_root.set_attr_if_missing(
            format!("xmlns:{app_android_prefix}"),
            ANDROID_NS_URI.to_string(),
        );
    }

    expand_placeholders_in_element(&mut app_root, app_package);
    let app_root_tools = scoped_tools_prefixes(&app_root, &[]);
    let override_libraries = collect_override_libraries(&app_root, &app_root_tools);

    let mut directives = MergeDirectives::default();
    collect_and_prune_app_directives(
        &mut app_root,
        &app_android_prefix,
        &app_root_tools,
        &mut directives,
    );
    check_no_unresolved_placeholders(&app_root, "app AndroidManifest.xml")?;

    for (label, lib_xml) in lib_manifests {
        let mut lib_root = parse_xml_document(lib_xml).map_err(|err| {
            error_fmt(format_args!(
                "failed to parse AndroidManifest.xml in library {label}: {}",
                err.message
            ))
        })?;
        if lib_root.name != "manifest" {
            return Err(error_fmt(format_args!(
                "AndroidManifest.xml in library {label} must have `<manifest>` root, found `<{}>`",
                lib_root.name
            )));
        }

        let lib_package = lib_root
            .attr("package")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let lib_android_prefix = find_ns_prefix(&lib_root, ANDROID_NS_URI)
            .unwrap_or("android")
            .to_string();
        let lib_root_tools = scoped_tools_prefixes(&lib_root, &[]);

        lift_extra_namespaces(&mut app_root, &lib_root.attrs);

        normalize_android_prefix(&mut lib_root, Some(&lib_android_prefix), &app_android_prefix);
        expand_placeholders_in_element(&mut lib_root, app_package);
        if let Some(pkg) = lib_package.as_deref() {
            qualify_library_component_names(&mut lib_root, &app_android_prefix, pkg);
        }

        check_library_min_sdk(
            &lib_root,
            &app_android_prefix,
            app_min_sdk,
            label,
            lib_package.as_deref(),
            &override_libraries,
        )?;

        merge_library_into_app(
            &mut app_root,
            &lib_root,
            label,
            &app_android_prefix,
            &lib_root_tools,
            &mut directives,
        )?;
    }

    strip_tools_attrs(&mut app_root, &[]);
    Ok(serialize_xml_document(&app_root))
}

fn find_ns_prefix<'a>(el: &'a XmlElement, uri: &str) -> Option<&'a str> {
    el.attrs.iter().find_map(|(k, v)| {
        k.strip_prefix("xmlns:")
            .filter(|p| !p.is_empty() && v.trim() == uri)
    })
}

fn scoped_tools_prefixes(el: &XmlElement, inherited: &[String]) -> Vec<String> {
    let mut active = Vec::with_capacity(inherited.len() + 1);
    for prev in inherited {
        let xmlns_key = format!("xmlns:{prev}");
        let shadowed = el
            .attrs
            .iter()
            .any(|(k, v)| k == &xmlns_key && v.trim() != TOOLS_NS_URI);
        if !shadowed {
            active.push(prev.clone());
        }
    }
    for (k, v) in &el.attrs {
        if let Some(prefix) = k.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && v.trim() == TOOLS_NS_URI
            && !active.iter().any(|p| p == prefix)
        {
            active.push(prefix.to_string());
        }
    }
    active
}

fn tools_attr_value<'a>(
    el: &'a XmlElement,
    local_name: &str,
    tools_prefixes: &[String],
) -> Option<&'a str> {
    for p in tools_prefixes {
        let attr_name = format!("{p}:{local_name}");
        if let Some(val) = el.attr(&attr_name) {
            return Some(val);
        }
    }
    None
}

fn lift_extra_namespaces(app_root: &mut XmlElement, attrs: &[(String, String)]) {
    for (k, v) in attrs {
        if let Some(prefix) = k.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && v.trim() != ANDROID_NS_URI
            && v.trim() != TOOLS_NS_URI
        {
            app_root.set_attr_if_missing(k.clone(), v.clone());
        }
    }
}

fn collect_override_libraries(app_root: &XmlElement, root_tools: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for child in app_root.child_elements() {
        if child.name == "uses-sdk" {
            let child_tools = scoped_tools_prefixes(child, root_tools);
            if let Some(raw) = tools_attr_value(child, "overrideLibrary", &child_tools) {
                for pkg in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    out.insert(pkg.to_string());
                }
            }
        }
    }
    out
}

fn check_library_min_sdk(
    lib_root: &XmlElement,
    android_prefix: &str,
    app_min_sdk: u32,
    label: &str,
    lib_package: Option<&str>,
    override_libraries: &BTreeSet<String>,
) -> Result<(), CliError> {
    let min_attr = format!("{android_prefix}:minSdkVersion");
    for child in lib_root.child_elements() {
        if child.name == "uses-sdk"
            && let Some(raw) = child.attr(&min_attr)
            && let Ok(lib_min) = raw.trim().parse::<u32>()
            && lib_min > app_min_sdk
        {
            if let Some(pkg) = lib_package
                && override_libraries.contains(pkg)
            {
                return Ok(());
            }
            let pkg_hint = lib_package.unwrap_or(label);
            return Err(error_fmt(format_args!(
                "library {label} ({pkg_hint}) declares `minSdkVersion={lib_min}`, which is higher than the app's `min_sdk={app_min_sdk}`; raise `--min-sdk` / `min_sdk` or add `tools:overrideLibrary=\"{pkg_hint}\"` on `<uses-sdk>`"
            )));
        }
    }
    Ok(())
}

fn collect_and_prune_app_directives(
    app_root: &mut XmlElement,
    android_prefix: &str,
    root_tools: &[String],
    directives: &mut MergeDirectives,
) {
    app_root.children.retain_mut(|node| {
        let XmlNode::Element(el) = node else {
            return true;
        };
        let el_tools = scoped_tools_prefixes(el, root_tools);
        if el.name == "application" {
            el.children.retain_mut(|child_node| {
                let XmlNode::Element(child) = child_node else {
                    return true;
                };
                let child_tools = scoped_tools_prefixes(child, &el_tools);
                let Some(key) = element_merge_key(child, android_prefix) else {
                    return true;
                };
                if let Some(directive) = tools_attr_value(child, "node", &child_tools).map(str::trim)
                {
                    if directive == "remove" {
                        directives.removed_app.insert((child.name.clone(), key));
                        return false;
                    }
                    if directive == "replace" {
                        directives.replaced_app.insert((child.name.clone(), key));
                        return true;
                    }
                }
                prune_nested_component_directives(
                    child,
                    &key,
                    android_prefix,
                    &child_tools,
                    directives,
                    true,
                );
                true
            });
            return true;
        }
        if let Some(key) = element_merge_key(el, android_prefix)
            && let Some(directive) = tools_attr_value(el, "node", &el_tools).map(str::trim)
        {
            if directive == "remove" {
                directives.removed_top.insert((el.name.clone(), key));
                return false;
            }
            if directive == "replace" {
                directives.replaced_top.insert((el.name.clone(), key));
            }
        }
        true
    });
}

fn prune_nested_component_directives(
    component: &mut XmlElement,
    parent_key: &str,
    android_prefix: &str,
    parent_tools: &[String],
    directives: &mut MergeDirectives,
    record_replace: bool,
) {
    let parent_tag = component.name.clone();
    component.children.retain(|nested_node| {
        let XmlNode::Element(nested) = nested_node else {
            return true;
        };
        if !matches!(nested.name.as_str(), "meta-data" | "property") {
            return true;
        }
        let Some(child_key) = element_merge_key(nested, android_prefix) else {
            return true;
        };
        let tuple = (
            parent_tag.clone(),
            parent_key.to_string(),
            nested.name.clone(),
            child_key,
        );
        if directives.removed_nested.contains(&tuple) {
            return false;
        }
        let nested_tools = scoped_tools_prefixes(nested, parent_tools);
        if let Some(directive) = tools_attr_value(nested, "node", &nested_tools).map(str::trim) {
            if directive == "remove" {
                directives.removed_nested.insert(tuple);
                return false;
            }
            if record_replace && directive == "replace" {
                directives.replaced_nested.insert(tuple);
            }
        }
        true
    });
}

fn merge_library_into_app(
    app_root: &mut XmlElement,
    lib_root: &XmlElement,
    label: &str,
    android_prefix: &str,
    lib_root_tools: &[String],
    directives: &mut MergeDirectives,
) -> Result<(), CliError> {
    let source_name = format!("library {label}");

    for child in lib_root.child_elements() {
        let child_tools = scoped_tools_prefixes(child, lib_root_tools);
        if tools_attr_value(child, "node", &child_tools).is_some_and(|v| v.trim() == "remove") {
            if let Some(key) = element_merge_key(child, android_prefix) {
                directives.removed_top.insert((child.name.clone(), key));
            }
            continue;
        }

        if child.name == "queries" {
            let mut clean_queries = child.clone();
            strip_tools_attrs(&mut clean_queries, lib_root_tools);
            check_no_unresolved_placeholders(&clean_queries, &source_name)?;
            merge_queries_element(app_root, &clean_queries);
            continue;
        }

        if MERGEABLE_TOP_LEVEL_TAGS.contains(&child.name.as_str()) {
            let mut clean = child.clone();
            strip_tools_attrs(&mut clean, lib_root_tools);
            merge_child_into_parent(
                app_root,
                clean,
                &source_name,
                android_prefix,
                directives,
                true,
            )?;
            continue;
        }

        if child.name == "application" {
            merge_application_element(
                app_root,
                child,
                &source_name,
                android_prefix,
                &child_tools,
                directives,
            )?;
        }
    }

    Ok(())
}

fn merge_queries_element(app_root: &mut XmlElement, lib_queries: &XmlElement) {
    let existing = app_root
        .child_elements_mut()
        .find(|el| el.name == "queries");
    if let Some(target) = existing {
        for qchild in lib_queries.child_elements() {
            if !target.child_elements().any(|e| e == qchild) {
                target.children.push(XmlNode::Element(qchild.clone()));
            }
        }
    } else if !lib_queries.children.is_empty() {
        app_root.children.push(XmlNode::Element(lib_queries.clone()));
    }
}

fn merge_application_element(
    app_root: &mut XmlElement,
    lib_app: &XmlElement,
    source_name: &str,
    android_prefix: &str,
    lib_app_tools: &[String],
    directives: &mut MergeDirectives,
) -> Result<(), CliError> {
    // Lift non-android/non-tools xmlns declarations from library `<application>` onto `app_root`
    // when unbound, keeping conflicting bindings scoped on `<application>` instead of dropping them.
    let mut scoped_extra_xmlns: Vec<(String, String)> = Vec::new();
    for (k, v) in &lib_app.attrs {
        if let Some(prefix) = k.strip_prefix("xmlns:")
            && !prefix.is_empty()
            && v.trim() != ANDROID_NS_URI
            && v.trim() != TOOLS_NS_URI
        {
            match app_root.attr(k) {
                None => app_root.attrs.push((k.clone(), v.clone())),
                Some(existing_uri) if existing_uri.trim() != v.trim() => {
                    scoped_extra_xmlns.push((k.clone(), v.clone()));
                }
                Some(_) => {}
            }
        }
    }

    let app_idx = match app_root
        .children
        .iter()
        .position(|n| matches!(n, XmlNode::Element(el) if el.name == "application"))
    {
        Some(idx) => idx,
        None => {
            let idx = app_root.children.len();
            app_root.children.push(XmlNode::Element(XmlElement {
                name: "application".to_string(),
                attrs: Vec::new(),
                children: Vec::new(),
            }));
            idx
        }
    };
    let XmlNode::Element(app_el) = &mut app_root.children[app_idx] else {
        return Err(CliError::new("failed to initialize `<application>` element"));
    };

    for (k, v) in scoped_extra_xmlns {
        app_el.set_attr_if_missing(k, v);
    }

    let ignored_app_attrs = [
        format!("{android_prefix}:debuggable"),
        format!("{android_prefix}:testOnly"),
        format!("{android_prefix}:extractNativeLibs"),
    ];
    for (k, v) in &lib_app.attrs {
        if is_tools_attr(k, lib_app_tools) || k.starts_with("xmlns:") {
            continue;
        }
        if ignored_app_attrs.iter().any(|ign| ign == k) {
            continue;
        }
        if app_el.attr(k).is_none() {
            check_attr_no_unresolved_placeholder(v, source_name)?;
            app_el.attrs.push((k.clone(), v.clone()));
        }
    }

    for child in lib_app.child_elements() {
        let child_tools = scoped_tools_prefixes(child, lib_app_tools);
        if tools_attr_value(child, "node", &child_tools).is_some_and(|v| v.trim() == "remove") {
            if let Some(key) = element_merge_key(child, android_prefix) {
                directives.removed_app.insert((child.name.clone(), key));
            }
            continue;
        }
        if !MERGEABLE_APP_CHILD_TAGS.contains(&child.name.as_str()) {
            continue;
        }
        let mut clean = child.clone();
        if let Some(key) = element_merge_key(&clean, android_prefix) {
            prune_nested_component_directives(
                &mut clean,
                &key,
                android_prefix,
                &child_tools,
                directives,
                false,
            );
        }
        strip_tools_attrs(&mut clean, lib_app_tools);
        merge_child_into_parent(app_el, clean, source_name, android_prefix, directives, false)?;
    }

    Ok(())
}

fn merge_child_into_parent(
    parent: &mut XmlElement,
    incoming: XmlElement,
    source_name: &str,
    android_prefix: &str,
    directives: &MergeDirectives,
    is_top_level: bool,
) -> Result<(), CliError> {
    let (removed, replaced) = if is_top_level {
        (&directives.removed_top, &directives.replaced_top)
    } else {
        (&directives.removed_app, &directives.replaced_app)
    };
    if let Some(key) = element_merge_key(&incoming, android_prefix) {
        let pair = (incoming.name.clone(), key.clone());
        if removed.contains(&pair) || replaced.contains(&pair) {
            return Ok(());
        }
        check_no_unresolved_placeholders(&incoming, source_name)?;
        if let Some(existing) = parent.child_elements_mut().find(|el| {
            el.name == incoming.name
                && element_merge_key(el, android_prefix).as_deref() == Some(key.as_str())
        }) {
            merge_matching_elements(existing, incoming, &key, android_prefix, directives);
            return Ok(());
        }
    } else {
        check_no_unresolved_placeholders(&incoming, source_name)?;
        if parent.child_elements().any(|el| el == &incoming) {
            return Ok(());
        }
    }
    parent.children.push(XmlNode::Element(incoming));
    Ok(())
}

fn merge_matching_elements(
    existing: &mut XmlElement,
    incoming: XmlElement,
    parent_key: &str,
    android_prefix: &str,
    directives: &MergeDirectives,
) {
    let max_sdk_attr = format!("{android_prefix}:maxSdkVersion");
    let required_attr = format!("{android_prefix}:required");
    let is_permission = matches!(
        existing.name.as_str(),
        "uses-permission" | "uses-permission-sdk-23"
    );
    let is_feature = existing.name == "uses-feature";

    if is_permission {
        merge_permission_max_sdk(existing, &incoming, &max_sdk_attr);
    }

    for (k, v) in incoming.attrs {
        if is_permission && k == max_sdk_attr {
            continue;
        }
        // Omitted `android:required` on `<uses-feature>` defaults to `"true"`; never let a
        // lower-priority library downgrade an implicit `"true"` to `"false"`.
        if is_feature && k == required_attr {
            continue;
        }
        existing.set_attr_if_missing(k, v);
    }

    let parent_tag = existing.name.clone();
    for node in incoming.children {
        let XmlNode::Element(child) = node else { continue };
        if matches!(child.name.as_str(), "meta-data" | "property")
            && let Some(key) = element_merge_key(&child, android_prefix)
        {
            let tuple = (parent_tag.clone(), parent_key.to_string(), child.name.clone(), key.clone());
            if directives.removed_nested.contains(&tuple)
                || directives.replaced_nested.contains(&tuple)
            {
                continue;
            }
            if let Some(prev) = existing.child_elements_mut().find(|el| {
                el.name == child.name
                    && element_merge_key(el, android_prefix).as_deref() == Some(key.as_str())
            }) {
                for (k, v) in child.attrs {
                    prev.set_attr_if_missing(k, v);
                }
            } else {
                existing.children.push(XmlNode::Element(child));
            }
        } else if !existing.child_elements().any(|el| el == &child) {
            existing.children.push(XmlNode::Element(child));
        }
    }
}

fn merge_permission_max_sdk(existing: &mut XmlElement, incoming: &XmlElement, max_sdk_attr: &str) {
    let existing_pos = existing.attrs.iter().position(|(k, _)| k == max_sdk_attr);
    let incoming_val = incoming.attr(max_sdk_attr).map(str::trim);
    match (existing_pos, incoming_val) {
        (None, _) => {
            // Existing permission is unbounded; keep it unbounded.
        }
        (Some(idx), None) => {
            // Incoming permission is unbounded; widen merged permission to unbounded.
            existing.attrs.remove(idx);
        }
        (Some(idx), Some(inc_raw)) => {
            let ex_num = existing.attrs[idx].1.trim().parse::<u32>().ok();
            let inc_num = inc_raw.parse::<u32>().ok();
            if let (Some(a), Some(b)) = (ex_num, inc_num) {
                existing.attrs[idx].1 = a.max(b).to_string();
            }
        }
    }
}

fn element_merge_key(el: &XmlElement, android_prefix: &str) -> Option<String> {
    let name_attr = format!("{android_prefix}:name");
    if let Some(name) = el.attr(&name_attr).map(str::trim).filter(|s| !s.is_empty()) {
        return Some(name.to_string());
    }
    if el.name == "uses-feature" {
        let gles_attr = format!("{android_prefix}:glEsVersion");
        if let Some(v) = el.attr(&gles_attr).map(str::trim).filter(|s| !s.is_empty()) {
            return Some(format!("glEsVersion:{v}"));
        }
    }
    None
}

fn normalize_android_prefix(el: &mut XmlElement, inherited_from: Option<&str>, to_prefix: &str) {
    let local_from = find_ns_prefix(el, ANDROID_NS_URI).map(ToString::to_string);
    let active_from = local_from.as_deref().or(inherited_from);
    if let Some(from_prefix) = active_from
        && from_prefix != to_prefix
    {
        let old_prefix = format!("{from_prefix}:");
        let new_prefix = format!("{to_prefix}:");
        for (k, _) in &mut el.attrs {
            if let Some(rest) = k.strip_prefix(&old_prefix) {
                *k = format!("{new_prefix}{rest}");
            }
        }
    }
    el.attrs
        .retain(|(k, v)| !(k.starts_with("xmlns:") && v.trim() == ANDROID_NS_URI));
    let next_inherited = active_from.map(ToString::to_string);
    for child in el.child_elements_mut() {
        normalize_android_prefix(child, next_inherited.as_deref(), to_prefix);
    }
}

fn expand_placeholders_in_element(el: &mut XmlElement, app_package: &str) {
    for (_, v) in &mut el.attrs {
        if v.contains("${applicationId}") {
            *v = v.replace("${applicationId}", app_package);
        }
        if v.contains("${packageName}") {
            *v = v.replace("${packageName}", app_package);
        }
    }
    for child in el.child_elements_mut() {
        expand_placeholders_in_element(child, app_package);
    }
}

fn check_no_unresolved_placeholders(el: &XmlElement, source_name: &str) -> Result<(), CliError> {
    for (_, v) in &el.attrs {
        check_attr_no_unresolved_placeholder(v, source_name)?;
    }
    for child in el.child_elements() {
        check_no_unresolved_placeholders(child, source_name)?;
    }
    Ok(())
}

fn check_attr_no_unresolved_placeholder(value: &str, source_name: &str) -> Result<(), CliError> {
    if let Some(placeholder) = find_unresolved_placeholder(value) {
        return Err(error_fmt(format_args!(
            "unresolved manifest placeholder `{placeholder}` in {source_name}; only `${{applicationId}}` and `${{packageName}}` are substituted automatically"
        )));
    }
    Ok(())
}

fn find_unresolved_placeholder(value: &str) -> Option<&str> {
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let end = after.find('}')?;
        let inner = &after[..end];
        if !inner.is_empty() && !inner.contains(['{', '}']) && !inner.chars().any(char::is_whitespace)
        {
            return Some(&rest[start..start + 2 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    None
}

fn qualify_library_component_names(el: &mut XmlElement, android_prefix: &str, lib_package: &str) {
    let name_attr = format!("{android_prefix}:name");
    if COMPONENT_CLASS_TAGS.contains(&el.name.as_str()) {
        qualify_attr(el, &name_attr, lib_package);
        if el.name == "activity-alias" {
            let target_attr = format!("{android_prefix}:targetActivity");
            qualify_attr(el, &target_attr, lib_package);
        }
    } else if el.name == "application" {
        qualify_attr(el, &name_attr, lib_package);
        let backup_attr = format!("{android_prefix}:backupAgent");
        qualify_attr(el, &backup_attr, lib_package);
        let factory_attr = format!("{android_prefix}:appComponentFactory");
        qualify_attr(el, &factory_attr, lib_package);
    }

    for child in el.child_elements_mut() {
        qualify_library_component_names(child, android_prefix, lib_package);
    }
}

fn qualify_attr(el: &mut XmlElement, attr_name: &str, lib_package: &str) {
    if let Some((_, val)) = el.attrs.iter_mut().find(|(k, _)| k == attr_name) {
        let trimmed = val.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('$') {
            *val = resolve_activity_name(lib_package, trimmed);
        }
    }
}

fn is_tools_attr(attr_name: &str, tools_prefixes: &[String]) -> bool {
    tools_prefixes.iter().any(|tp| {
        attr_name
            .strip_prefix(tp.as_str())
            .is_some_and(|rest| rest.starts_with(':'))
    })
}

fn strip_tools_attrs(el: &mut XmlElement, inherited_tools: &[String]) {
    let active = scoped_tools_prefixes(el, inherited_tools);
    el.attrs.retain(|(k, v)| {
        if k.starts_with("xmlns:") && v.trim() == TOOLS_NS_URI {
            return false;
        }
        !is_tools_attr(k, &active)
    });
    for child in el.child_elements_mut() {
        strip_tools_attrs(child, &active);
    }
}
