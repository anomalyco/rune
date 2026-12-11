//! `@opencode/ui`'s `FileIcon`: the colour file-type badge Desktop shows beside a path in the
//! command palette, the `@` mention list, tool rows, review headers and file tabs, chosen as its
//! `chooseIconName` does. The badges paint their own colours, so `rune::icon` draws them as they
//! are in either appearance; draw them at 16 points (`file-icon.css`).
//!
//! When built with the `slim-web-icons` feature, only the three fallback badges (`document`,
//! `folder`, `folder-open`) are embedded inline so Frame 0 stays small; the full catalog can be
//! registered lazily at runtime via [`register_file_icons_json`].
//!
//! ```
//! # use rune::{icon, row, text};
//! # use rune_theme_opencode::file_icons;
//! # let _ =
//! row().gap(8.0).child(icon(file_icons::file("src/util/format.ts"), 16.0)).child(text("format.ts"))
//! # ;
//! ```

mod catalog;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use rune::Icon;
use serde_json::Value;

use crate::IconPackError;
use crate::provider_icons::{parse_body, parse_view};

struct DynamicFileIcons {
    icons: HashMap<&'static str, &'static Icon>,
    file_names: HashMap<Box<str>, &'static Icon>,
    extensions: HashMap<Box<str>, &'static Icon>,
    folder_names: HashMap<Box<str>, (&'static Icon, &'static Icon)>,
}

impl DynamicFileIcons {
    fn new() -> Self {
        Self {
            icons: HashMap::new(),
            file_names: HashMap::new(),
            extensions: HashMap::new(),
            folder_names: HashMap::new(),
        }
    }
}

static HAS_DYNAMIC: AtomicBool = AtomicBool::new(false);
static DYNAMIC: OnceLock<RwLock<DynamicFileIcons>> = OnceLock::new();

/// The badge for a file at `path` (`/` or `\` separated, or just a name): its whole name first
/// (`package.json`, `Dockerfile`), then its dotted suffixes longest first (`d.ts` before `ts`), else
/// the plain document.
pub fn file(path: &str) -> &'static Icon {
    let name = lower_name(basename(path));
    if let Some(icon) = catalog::by_file_name(&name) {
        return icon;
    }
    if !HAS_DYNAMIC.load(Ordering::Acquire) {
        // The whole name counts as a suffix too, so `dockerfile` matches without a dot.
        return std::iter::once(0)
            .chain(name.match_indices('.').map(|(i, _)| i + 1).filter(|&i| i < name.len()))
            .find_map(|i| catalog::by_extension(&name[i..]))
            .unwrap_or(&catalog::DOCUMENT);
    }
    let guard = DYNAMIC.get().and_then(|lock| lock.read().ok());
    if let Some(icon) = guard.as_deref().and_then(|d| d.file_names.get(name.as_ref()).copied()) {
        return icon;
    }
    std::iter::once(0)
        .chain(name.match_indices('.').map(|(i, _)| i + 1).filter(|&i| i < name.len()))
        .find_map(|i| {
            let suffix = &name[i..];
            catalog::by_extension(suffix).or_else(|| guard.as_deref().and_then(|d| d.extensions.get(suffix).copied()))
        })
        .unwrap_or(&catalog::DOCUMENT)
}

/// The icon for a folder at `path`, open or closed: by its name as written, or with a leading
/// `.` or `_`, or wrapped in `__` (`src`, `.github`, `__tests__`), else the plain folder.
pub fn folder(path: &str, expanded: bool) -> &'static Icon {
    let name = lower_name(basename(path));
    let pair = if !HAS_DYNAMIC.load(Ordering::Acquire) {
        lookup_folder_variants(&name, catalog::by_folder_name)
    } else {
        let guard = DYNAMIC.get().and_then(|lock| lock.read().ok());
        lookup_folder_variants(&name, |key| {
            catalog::by_folder_name(key).or_else(|| guard.as_deref().and_then(|d| d.folder_names.get(key).copied()))
        })
    };
    let (closed, open) = pair.unwrap_or((&catalog::FOLDER, &catalog::FOLDER_OPEN));
    if expanded { open } else { closed }
}

fn lookup_folder_variants(
    name: &str,
    mut lookup: impl FnMut(&str) -> Option<(&'static Icon, &'static Icon)>,
) -> Option<(&'static Icon, &'static Icon)> {
    lookup(name).or_else(|| {
        let mut buf = String::with_capacity(name.len() + 4);
        [(".", ""), ("_", ""), ("__", "__")].into_iter().find_map(|(pre, post)| {
            buf.clear();
            buf.extend([pre, name, post]);
            lookup(&buf)
        })
    })
}

/// Every badge and folder icon embedded inline, for a gallery.
pub fn all() -> &'static [&'static Icon] {
    catalog::ALL
}

/// Returns `true` once a file icon pack has been registered via [`register_file_icons_json`].
pub fn has_registered_pack() -> bool {
    HAS_DYNAMIC.load(Ordering::Acquire)
}

/// Registers additional file-type badges and path/extension/folder mappings at runtime from a JSON
/// object with optional keys:
///
/// - `"icons"`: `{"<name>": {"view": <positive number>, "body": "<svg fragment>"}}`
/// - `"fileNames"`: `{"<lower-file-name>": "<icon-name>"}`
/// - `"fileExtensions"`: `{"<lower-suffix>": "<icon-name>"}`
/// - `"folderNames"`: `{"<lower-folder-name>": ["<closed-icon-name>", "<open-icon-name>"]}`
///
/// Mapping targets may reference icons defined in `"icons"`, icons registered in an earlier call,
/// or inline icons (`"document"`, `"folder"`, `"folder-open"`, and all embedded icons when
/// `slim-web-icons` is off).
///
/// Validation is atomic: if any entry is malformed or references an unknown icon, nothing is
/// registered and an [`IconPackError`] is returned. Already-present icons are skipped
/// idempotently. Returns the count of newly registered icons.
pub fn register_file_icons_json(json: &str) -> Result<usize, IconPackError> {
    let root: Value =
        serde_json::from_str(json).map_err(|e| IconPackError::new(format!("invalid file icon pack JSON: {e}")))?;
    let Some(obj) = root.as_object() else {
        return Err(IconPackError::new("file icon pack JSON root must be an object"));
    };

    let mut defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut def_names: HashSet<&str> = HashSet::new();
    if let Some(icons_val) = obj.get("icons") {
        let Some(icons_obj) = icons_val.as_object() else {
            return Err(IconPackError::new("file icon pack \"icons\" must be an object"));
        };
        for (name, spec) in icons_obj {
            if name.is_empty() {
                return Err(IconPackError::new("file icon name must not be empty"));
            }
            let Some(spec_obj) = spec.as_object() else {
                return Err(IconPackError::new(format!("file icon {name:?} must be an object")));
            };
            let view = parse_view(name, spec_obj.get("view"))?;
            let body = parse_body(name, spec_obj.get("body"))?;
            def_names.insert(name.as_str());
            defs.push((name.as_str(), view, body));
        }
    }

    let file_names = parse_string_map(obj.get("fileNames"), "fileNames")?;
    let extensions = parse_string_map(obj.get("fileExtensions"), "fileExtensions")?;
    let folder_names = parse_folder_map(obj.get("folderNames"))?;

    let lock = DYNAMIC.get_or_init(|| RwLock::new(DynamicFileIcons::new()));
    let mut guard = lock.write().map_err(|_| IconPackError::new("file icon registry lock poisoned"))?;
    let state = &mut *guard;

    let is_known = |icon_name: &str, state: &DynamicFileIcons| -> bool {
        def_names.contains(icon_name) || inline_by_icon_name(icon_name).is_some() || state.icons.contains_key(icon_name)
    };

    for &(key, target) in &file_names {
        if !is_known(target, state) {
            return Err(IconPackError::new(format!("fileNames[{key:?}] references unknown icon {target:?}")));
        }
    }
    for &(key, target) in &extensions {
        if !is_known(target, state) {
            return Err(IconPackError::new(format!("fileExtensions[{key:?}] references unknown icon {target:?}")));
        }
    }
    for &(key, closed, open) in &folder_names {
        if !is_known(closed, state) {
            return Err(IconPackError::new(format!("folderNames[{key:?}][0] references unknown icon {closed:?}")));
        }
        if !is_known(open, state) {
            return Err(IconPackError::new(format!("folderNames[{key:?}][1] references unknown icon {open:?}")));
        }
    }

    let mut added = 0usize;
    for (name, view, body) in defs {
        if inline_by_icon_name(name).is_some() || state.icons.contains_key(name) {
            continue;
        }
        let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
        let body: &'static str = Box::leak(body.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view, body }));
        state.icons.insert(name, icon);
        added += 1;
    }

    let resolve = |icon_name: &str, icons: &HashMap<&'static str, &'static Icon>| -> Option<&'static Icon> {
        inline_by_icon_name(icon_name).or_else(|| icons.get(icon_name).copied())
    };

    let mut mapped = false;
    for (key, target) in file_names {
        if let Some(icon) = resolve(target, &state.icons) {
            state.file_names.insert(key.to_lowercase().into_boxed_str(), icon);
            mapped = true;
        }
    }
    for (key, target) in extensions {
        if let Some(icon) = resolve(target, &state.icons) {
            state.extensions.insert(key.to_lowercase().into_boxed_str(), icon);
            mapped = true;
        }
    }
    for (key, closed, open) in folder_names {
        if let (Some(c), Some(o)) = (resolve(closed, &state.icons), resolve(open, &state.icons)) {
            state.folder_names.insert(key.to_lowercase().into_boxed_str(), (c, o));
            mapped = true;
        }
    }

    if added > 0 || mapped {
        HAS_DYNAMIC.store(true, Ordering::Release);
    }
    Ok(added)
}

/// Serializes all non-core file-type badges and the full filename, extension, and folder lookup
/// tables into the JSON pack format accepted by [`register_file_icons_json`].
#[cfg(not(feature = "slim-web-icons"))]
pub fn export_extra_json() -> String {
    let mut icons = serde_json::Map::new();
    for &icon in catalog::ALL {
        if matches!(icon.name, "document" | "folder" | "folder-open") {
            continue;
        }
        icons.insert(icon.name.to_owned(), serde_json::json!({ "view": icon.view, "body": icon.body }));
    }
    let mut file_names = serde_json::Map::new();
    for &(key, icon) in catalog::FILE_NAMES {
        file_names.insert(key.to_owned(), Value::String(icon.name.to_owned()));
    }
    let mut extensions = serde_json::Map::new();
    for &(key, icon) in catalog::EXTENSIONS {
        extensions.insert(key.to_owned(), Value::String(icon.name.to_owned()));
    }
    let mut folder_names = serde_json::Map::new();
    for &(key, closed, open) in catalog::FOLDER_NAMES {
        folder_names.insert(
            key.to_owned(),
            Value::Array(vec![Value::String(closed.name.to_owned()), Value::String(open.name.to_owned())]),
        );
    }
    let mut root = serde_json::Map::new();
    root.insert("icons".to_owned(), Value::Object(icons));
    root.insert("fileNames".to_owned(), Value::Object(file_names));
    root.insert("fileExtensions".to_owned(), Value::Object(extensions));
    root.insert("folderNames".to_owned(), Value::Object(folder_names));
    serde_json::to_string(&Value::Object(root)).expect("file icon pack JSON")
}

fn parse_string_map<'a>(section: Option<&'a Value>, field: &str) -> Result<Vec<(&'a str, &'a str)>, IconPackError> {
    let Some(val) = section else { return Ok(Vec::new()) };
    let Some(obj) = val.as_object() else {
        return Err(IconPackError::new(format!("file icon pack \"{field}\" must be an object")));
    };
    let mut out = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        if k.is_empty() {
            return Err(IconPackError::new(format!("file icon pack \"{field}\" contains an empty key")));
        }
        let Some(target) = v.as_str().filter(|s| !s.is_empty()) else {
            return Err(IconPackError::new(format!(
                "file icon pack {field}[{k:?}] must be a non-empty icon name string"
            )));
        };
        out.push((k.as_str(), target));
    }
    Ok(out)
}

fn parse_folder_map(section: Option<&Value>) -> Result<Vec<(&str, &str, &str)>, IconPackError> {
    let Some(val) = section else { return Ok(Vec::new()) };
    let Some(obj) = val.as_object() else {
        return Err(IconPackError::new("file icon pack \"folderNames\" must be an object"));
    };
    let mut out = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        if k.is_empty() {
            return Err(IconPackError::new("file icon pack \"folderNames\" contains an empty key"));
        }
        let Some(arr) = v.as_array() else {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}] must be a [closed, open] array"
            )));
        };
        if arr.len() != 2 {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}] must have exactly 2 icon names"
            )));
        }
        let Some(closed) = arr[0].as_str().filter(|s| !s.is_empty()) else {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}][0] must be a non-empty icon name string"
            )));
        };
        let Some(open) = arr[1].as_str().filter(|s| !s.is_empty()) else {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}][1] must be a non-empty icon name string"
            )));
        };
        out.push((k.as_str(), closed, open));
    }
    Ok(out)
}

fn inline_by_icon_name(name: &str) -> Option<&'static Icon> {
    match name {
        "document" => Some(&catalog::DOCUMENT),
        "folder" => Some(&catalog::FOLDER),
        "folder-open" => Some(&catalog::FOLDER_OPEN),
        #[cfg(not(feature = "slim-web-icons"))]
        other => catalog::ALL.iter().copied().find(|icon| icon.name == other),
        #[cfg(feature = "slim-web-icons")]
        _ => None,
    }
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("")
}

fn lower_name(raw: &str) -> Cow<'_, str> {
    if raw.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(raw)
    } else if raw.is_ascii() {
        // Same result as `to_lowercase` on ASCII, without the per-char Unicode case table walk.
        Cow::Owned(raw.to_ascii_lowercase())
    } else {
        Cow::Owned(raw.to_lowercase())
    }
}

#[cfg(test)]
mod tests;
