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
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use rune::Icon;

use crate::IconPackError;
use crate::pack::{
    JsonScanner, MAX_DYNAMIC_ICONS, MAX_DYNAMIC_MAPPINGS, MAX_LEAKED_BYTES, check_pack_size, icon_leak_bytes,
    validate_name,
};

struct DynamicFileIcons {
    icons: HashMap<&'static str, &'static Icon>,
    file_names: HashMap<Box<str>, &'static Icon>,
    extensions: HashMap<Box<str>, &'static Icon>,
    folder_names: HashMap<Box<str>, (&'static Icon, &'static Icon)>,
    leaked_bytes: usize,
}

impl DynamicFileIcons {
    fn new() -> Self {
        Self {
            icons: HashMap::new(),
            file_names: HashMap::new(),
            extensions: HashMap::new(),
            folder_names: HashMap::new(),
            leaked_bytes: 0,
        }
    }

    fn total_mappings(&self) -> usize {
        self.file_names.len().saturating_add(self.extensions.len()).saturating_add(self.folder_names.len())
    }
}

struct ParsedFilePack<'a> {
    icons: HashMap<Cow<'a, str>, (f32, Cow<'a, str>)>,
    file_names: HashMap<Box<str>, Cow<'a, str>>,
    extensions: HashMap<Box<str>, Cow<'a, str>>,
    folder_names: HashMap<Box<str>, (Cow<'a, str>, Cow<'a, str>)>,
}

const STACK_NAME_BYTES: usize = 128;
const STACK_VARIANT_BYTES: usize = STACK_NAME_BYTES + 4;
const FOLDER_WRAPS: [(&str, &str); 3] = [(".", ""), ("_", ""), ("__", "__")];

static HAS_DYNAMIC: AtomicBool = AtomicBool::new(false);
static DYNAMIC: OnceLock<RwLock<DynamicFileIcons>> = OnceLock::new();

/// The badge for a file at `path` (`/` or `\` separated, or just a name): its whole name first
/// (`package.json`, `Dockerfile`), then its dotted suffixes longest first (`d.ts` before `ts`), else
/// the plain document.
pub fn file(path: &str) -> &'static Icon {
    let mut stack = [0u8; STACK_NAME_BYTES];
    let name = lower_name(basename(path), &mut stack);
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
    let mut stack = [0u8; STACK_NAME_BYTES];
    let name = lower_name(basename(path), &mut stack);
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
    if let Some(pair) = lookup(name) {
        return Some(pair);
    }
    if name.len() <= STACK_NAME_BYTES {
        let mut stack = [0u8; STACK_VARIANT_BYTES];
        let bytes = name.as_bytes();
        return FOLDER_WRAPS.into_iter().find_map(|(pre, post)| {
            let pre = pre.as_bytes();
            let post = post.as_bytes();
            let mid = pre.len() + bytes.len();
            let end = mid + post.len();
            stack[..pre.len()].copy_from_slice(pre);
            stack[pre.len()..mid].copy_from_slice(bytes);
            stack[mid..end].copy_from_slice(post);
            core::str::from_utf8(&stack[..end]).ok().and_then(&mut lookup)
        });
    }
    let mut buf = String::with_capacity(name.len() + 4);
    FOLDER_WRAPS.into_iter().find_map(|(pre, post)| {
        buf.clear();
        buf.extend([pre, name, post]);
        lookup(&buf)
    })
}

/// Every badge and folder icon embedded inline, for a gallery.
pub fn all() -> &'static [&'static Icon] {
    catalog::ALL
}

/// Returns `true` once a file icon pack has registered at least one dynamic icon or mapping via
/// [`register_file_icons_json`].
pub fn has_registered_pack() -> bool {
    HAS_DYNAMIC.load(Ordering::Acquire)
}

/// Registers additional file-type badges and path/extension/folder mappings at runtime from a JSON
/// object with optional keys:
///
/// - `"icons"`: `{"<name>": {"view": <positive number <= 16384>, "body": "<svg fragment>"}}`
/// - `"fileNames"`: `{"<lower-file-name>": "<icon-name>"}`
/// - `"fileExtensions"`: `{"<lower-suffix>": "<icon-name>"}`
/// - `"folderNames"`: `{"<lower-folder-name>": ["<closed-icon-name>", "<open-icon-name>"]}`
///
/// Mapping targets may reference icons defined in `"icons"`, icons registered in an earlier call,
/// or inline icons (`"document"`, `"folder"`, `"folder-open"`, and all embedded icons when
/// `slim-web-icons` is off).
///
/// Validation and cumulative memory/count caps are enforced atomically before any allocation or
/// insertion: if any entry is malformed, exceeds limits, or references an unknown icon, nothing is
/// registered and an [`IconPackError`] is returned. Icons and mappings already present inline or
/// previously registered are skipped idempotently. Returns the count of newly registered icons.
pub fn register_file_icons_json(json: &str) -> Result<usize, IconPackError> {
    let pack = parse_file_pack(json)?;
    let lock = DYNAMIC.get_or_init(|| RwLock::new(DynamicFileIcons::new()));
    let mut guard = lock.write().map_err(|_| IconPackError::new("file icon registry lock poisoned"))?;
    let (added, mapped) = apply_file_pack(&mut guard, pack)?;
    if added > 0 || mapped > 0 {
        HAS_DYNAMIC.store(true, Ordering::Release);
    }
    Ok(added)
}

#[cfg(test)]
fn register_into(state: &mut DynamicFileIcons, json: &str) -> Result<(usize, usize), IconPackError> {
    let pack = parse_file_pack(json)?;
    apply_file_pack(state, pack)
}

fn parse_file_pack<'a>(json: &'a str) -> Result<ParsedFilePack<'a>, IconPackError> {
    check_pack_size("file", json)?;
    let mut scanner = JsonScanner::new("file", json);
    if scanner.peek() != Some(b'{') {
        return Err(IconPackError::new("file icon pack JSON root must be an object"));
    }
    let mut icons: HashMap<Cow<'a, str>, (f32, Cow<'a, str>)> = HashMap::new();
    let mut file_names: HashMap<Box<str>, Cow<'a, str>> = HashMap::new();
    let mut extensions: HashMap<Box<str>, Cow<'a, str>> = HashMap::new();
    let mut folder_names: HashMap<Box<str>, (Cow<'a, str>, Cow<'a, str>)> = HashMap::new();

    scanner.parse_object(|s, section| match section.as_ref() {
        "icons" => {
            if s.peek() != Some(b'{') {
                return Err(IconPackError::new("file icon pack \"icons\" must be an object"));
            }
            icons.clear();
            s.parse_object(|s, name| {
                validate_name("file icon name", &name)?;
                if s.peek() != Some(b'{') {
                    return Err(IconPackError::new(format!("file icon {name:?} must be an object")));
                }
                let (view, body) = s.parse_icon_spec(&name)?;
                icons.insert(name, (view, body));
                Ok(())
            })
        }
        "fileNames" => {
            file_names = parse_string_map(s, "fileNames")?;
            Ok(())
        }
        "fileExtensions" => {
            extensions = parse_string_map(s, "fileExtensions")?;
            Ok(())
        }
        "folderNames" => {
            folder_names = parse_folder_map(s)?;
            Ok(())
        }
        _ => s.skip_value(),
    })?;
    scanner.finish()?;

    Ok(ParsedFilePack { icons, file_names, extensions, folder_names })
}

fn apply_file_pack(state: &mut DynamicFileIcons, pack: ParsedFilePack<'_>) -> Result<(usize, usize), IconPackError> {
    let ParsedFilePack { icons, file_names, extensions, folder_names } = pack;

    let is_known = |icon_name: &str, state: &DynamicFileIcons| -> bool {
        icons.contains_key(icon_name) || inline_by_icon_name(icon_name).is_some() || state.icons.contains_key(icon_name)
    };

    for (key, target) in &file_names {
        let target = target.as_ref();
        if !is_known(target, state) {
            return Err(IconPackError::new(format!("fileNames[{key:?}] references unknown icon {target:?}")));
        }
    }
    for (key, target) in &extensions {
        let target = target.as_ref();
        if !is_known(target, state) {
            return Err(IconPackError::new(format!("fileExtensions[{key:?}] references unknown icon {target:?}")));
        }
    }
    for (key, (closed, open)) in &folder_names {
        let (closed, open) = (closed.as_ref(), open.as_ref());
        if !is_known(closed, state) {
            return Err(IconPackError::new(format!("folderNames[{key:?}][0] references unknown icon {closed:?}")));
        }
        if !is_known(open, state) {
            return Err(IconPackError::new(format!("folderNames[{key:?}][1] references unknown icon {open:?}")));
        }
    }

    // Filter to genuinely new icons & mappings (skipping inline and already-registered keys).
    let mut new_defs: Vec<(&str, f32, &str)> = Vec::new();
    let mut planned_leaked = 0usize;
    for (name, (view, body)) in &icons {
        let name = name.as_ref();
        if inline_by_icon_name(name).is_some() || state.icons.contains_key(name) {
            continue;
        }
        planned_leaked = planned_leaked.saturating_add(icon_leak_bytes(name.len(), body.len()));
        new_defs.push((name, *view, body.as_ref()));
    }

    let new_file_names: Vec<(Box<str>, Cow<'_, str>)> = file_names
        .into_iter()
        .filter(|(lower, _)| {
            let key: &str = lower;
            catalog::by_file_name(key).is_none() && !state.file_names.contains_key(key)
        })
        .collect();
    let new_extensions: Vec<(Box<str>, Cow<'_, str>)> = extensions
        .into_iter()
        .filter(|(lower, _)| {
            let key: &str = lower;
            catalog::by_extension(key).is_none() && !state.extensions.contains_key(key)
        })
        .collect();
    let new_folder_names: Vec<(Box<str>, (Cow<'_, str>, Cow<'_, str>))> = folder_names
        .into_iter()
        .filter(|(lower, _)| {
            let key: &str = lower;
            catalog::by_folder_name(key).is_none() && !state.folder_names.contains_key(key)
        })
        .collect();

    let planned_mappings =
        new_file_names.len().saturating_add(new_extensions.len()).saturating_add(new_folder_names.len());
    if state.icons.len().saturating_add(new_defs.len()) > MAX_DYNAMIC_ICONS {
        return Err(IconPackError::new(format!(
            "file icon registry exceeds maximum of {MAX_DYNAMIC_ICONS} dynamic icons"
        )));
    }
    if state.leaked_bytes.saturating_add(planned_leaked) > MAX_LEAKED_BYTES {
        return Err(IconPackError::new(format!(
            "file icon registry exceeds maximum of {MAX_LEAKED_BYTES} dynamic bytes"
        )));
    }
    if state.total_mappings().saturating_add(planned_mappings) > MAX_DYNAMIC_MAPPINGS {
        return Err(IconPackError::new(format!(
            "file icon registry exceeds maximum of {MAX_DYNAMIC_MAPPINGS} dynamic mappings"
        )));
    }

    let mut added = 0usize;
    for (name, view, body) in new_defs {
        let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
        let body: &'static str = Box::leak(body.to_owned().into_boxed_str());
        let icon: &'static Icon = Box::leak(Box::new(Icon { name, view, body }));
        state.icons.insert(name, icon);
        state.leaked_bytes = state.leaked_bytes.saturating_add(icon_leak_bytes(name.len(), body.len()));
        added += 1;
    }

    let resolve = |icon_name: &str, icons: &HashMap<&'static str, &'static Icon>| -> Option<&'static Icon> {
        inline_by_icon_name(icon_name).or_else(|| icons.get(icon_name).copied())
    };

    let mut mapped = 0usize;
    for (lower, target) in new_file_names {
        if let Some(icon) = resolve(&target, &state.icons) {
            state.file_names.insert(lower, icon);
            mapped += 1;
        }
    }
    for (lower, target) in new_extensions {
        if let Some(icon) = resolve(&target, &state.icons) {
            state.extensions.insert(lower, icon);
            mapped += 1;
        }
    }
    for (lower, (closed, open)) in new_folder_names {
        if let (Some(c), Some(o)) = (resolve(&closed, &state.icons), resolve(&open, &state.icons)) {
            state.folder_names.insert(lower, (c, o));
            mapped += 1;
        }
    }

    Ok((added, mapped))
}

/// Serializes all non-core file-type badges and the full filename, extension, and folder lookup
/// tables into the JSON pack format accepted by [`register_file_icons_json`].
#[cfg(not(feature = "slim-web-icons"))]
pub fn export_extra_json() -> String {
    let mut out = String::new();
    write_extra_json(&mut out).expect("file icon pack JSON");
    out
}

#[cfg(not(feature = "slim-web-icons"))]
fn packed_key(keys: &'static [u8], offs: &[u16], index: usize) -> Option<&'static str> {
    let start = usize::from(*offs.get(index)?);
    let end = usize::from(*offs.get(index + 1)?);
    core::str::from_utf8(keys.get(start..end)?).ok()
}

#[cfg(not(feature = "slim-web-icons"))]
fn write_extra_json(out: &mut String) -> Result<(), rune_json::JsonError> {
    let mut extra_icons: Vec<&Icon> = catalog::ALL
        .iter()
        .copied()
        .filter(|icon| !matches!(icon.name, "document" | "folder" | "folder-open"))
        .collect();
    extra_icons.sort_unstable_by_key(|icon| icon.name);

    let mut w = rune_json::JsonWriter::compact(out);
    w.begin_object()?;
    w.key("fileExtensions")?;
    w.begin_object()?;
    for (index, &icon_idx) in catalog::EXTENSION_ICONS.iter().enumerate() {
        if let (Some(key), Some(icon)) = (
            packed_key(&catalog::EXTENSION_KEYS, &catalog::EXTENSION_OFFS, index),
            catalog::ALL.get(usize::from(icon_idx)).copied(),
        ) {
            w.field_str(key, icon.name)?;
        }
    }
    w.end_object()?;
    w.key("fileNames")?;
    w.begin_object()?;
    for (index, &icon_idx) in catalog::FILE_NAME_ICONS.iter().enumerate() {
        if let (Some(key), Some(icon)) = (
            packed_key(&catalog::FILE_NAME_KEYS, &catalog::FILE_NAME_OFFS, index),
            catalog::ALL.get(usize::from(icon_idx)).copied(),
        ) {
            w.field_str(key, icon.name)?;
        }
    }
    w.end_object()?;
    w.key("folderNames")?;
    w.begin_object()?;
    for (index, &(closed_idx, open_idx)) in catalog::FOLDER_NAME_ICONS.iter().enumerate() {
        if let (Some(key), Some(closed), Some(open)) = (
            packed_key(&catalog::FOLDER_NAME_KEYS, &catalog::FOLDER_NAME_OFFS, index),
            catalog::ALL.get(usize::from(closed_idx)).copied(),
            catalog::ALL.get(usize::from(open_idx)).copied(),
        ) {
            w.key(key)?;
            w.begin_array()?;
            w.str(closed.name)?;
            w.str(open.name)?;
            w.end_array()?;
        }
    }
    w.end_object()?;
    w.key("icons")?;
    w.begin_object()?;
    for icon in extra_icons {
        w.key(icon.name)?;
        w.begin_object()?;
        w.field_str("body", icon.body)?;
        w.field_f64("view", f64::from(icon.view))?;
        w.end_object()?;
    }
    w.end_object()?;
    w.end_object()?;
    w.finish()
}

fn parse_string_map<'a>(
    scanner: &mut JsonScanner<'a>,
    field: &str,
) -> Result<HashMap<Box<str>, Cow<'a, str>>, IconPackError> {
    if scanner.peek() != Some(b'{') {
        return Err(IconPackError::new(format!("file icon pack \"{field}\" must be an object")));
    }
    let mut out = HashMap::new();
    scanner.parse_object(|s, k| {
        validate_name(field, &k)?;
        let lower = k.to_lowercase().into_boxed_str();
        validate_name(field, &lower)?;
        if s.peek() != Some(b'"') {
            return Err(IconPackError::new(format!(
                "file icon pack {field}[{k:?}] must be a non-empty icon name string"
            )));
        }
        let target = s.parse_string()?;
        if target.is_empty() {
            return Err(IconPackError::new(format!(
                "file icon pack {field}[{k:?}] must be a non-empty icon name string"
            )));
        }
        validate_name("file icon target", &target)?;
        out.insert(lower, target);
        Ok(())
    })?;
    Ok(out)
}

fn parse_folder_map<'a>(
    scanner: &mut JsonScanner<'a>,
) -> Result<HashMap<Box<str>, (Cow<'a, str>, Cow<'a, str>)>, IconPackError> {
    if scanner.peek() != Some(b'{') {
        return Err(IconPackError::new("file icon pack \"folderNames\" must be an object"));
    }
    let mut out = HashMap::new();
    scanner.parse_object(|s, k| {
        validate_name("folderNames", &k)?;
        let lower = k.to_lowercase().into_boxed_str();
        validate_name("folderNames", &lower)?;
        if s.peek() != Some(b'[') {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}] must be a [closed, open] array"
            )));
        }
        let mut closed: Option<Cow<'a, str>> = None;
        let mut open: Option<Cow<'a, str>> = None;
        s.parse_array(|s, idx| {
            if idx >= 2 {
                return Err(IconPackError::new(format!(
                    "file icon pack folderNames[{k:?}] must have exactly 2 icon names"
                )));
            }
            if s.peek() != Some(b'"') {
                return Err(IconPackError::new(format!(
                    "file icon pack folderNames[{k:?}][{idx}] must be a non-empty icon name string"
                )));
            }
            let target = s.parse_string()?;
            if target.is_empty() {
                return Err(IconPackError::new(format!(
                    "file icon pack folderNames[{k:?}][{idx}] must be a non-empty icon name string"
                )));
            }
            validate_name("folderNames icon target", &target)?;
            if idx == 0 {
                closed = Some(target);
            } else {
                open = Some(target);
            }
            Ok(())
        })?;
        let (Some(closed), Some(open)) = (closed, open) else {
            return Err(IconPackError::new(format!(
                "file icon pack folderNames[{k:?}] must have exactly 2 icon names"
            )));
        };
        out.insert(lower, (closed, open));
        Ok(())
    })?;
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

fn lower_name<'a>(raw: &'a str, stack: &'a mut [u8; STACK_NAME_BYTES]) -> Cow<'a, str> {
    if raw.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        return Cow::Borrowed(raw);
    }
    if raw.is_ascii() {
        // Same result as `to_lowercase` on ASCII, without the per-char Unicode case table walk.
        let len = raw.len();
        if len <= stack.len() {
            stack[..len].copy_from_slice(raw.as_bytes());
            stack[..len].make_ascii_lowercase();
            if let Ok(lower) = core::str::from_utf8(&stack[..len]) {
                return Cow::Borrowed(lower);
            }
        }
        return Cow::Owned(raw.to_ascii_lowercase());
    }
    Cow::Owned(raw.to_lowercase())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod stack_fold_tests {
    use std::borrow::Cow;

    use super::{STACK_NAME_BYTES, catalog, lookup_folder_variants, lower_name};

    #[test]
    fn lower_name_folds_ascii_on_stack_and_falls_back_for_long_or_unicode() {
        let mut stack = [0u8; STACK_NAME_BYTES];
        let stack_ptr = stack.as_ptr();
        let plain = "readme.md";
        assert!(matches!(lower_name(plain, &mut stack), Cow::Borrowed(s) if std::ptr::eq(s.as_ptr(), plain.as_ptr())));
        assert!(matches!(lower_name("", &mut stack), Cow::Borrowed("")));

        assert!(matches!(
            lower_name("README.MD", &mut stack),
            Cow::Borrowed("readme.md")
        ));
        assert!(matches!(
            lower_name("Dockerfile", &mut stack),
            Cow::Borrowed(s) if s == "dockerfile" && std::ptr::eq(s.as_ptr(), stack_ptr)
        ));

        let exact = format!("{}Z", "a".repeat(STACK_NAME_BYTES - 1));
        let exact_low = exact.to_ascii_lowercase();
        assert!(matches!(
            lower_name(&exact, &mut stack),
            Cow::Borrowed(s) if s == exact_low && std::ptr::eq(s.as_ptr(), stack_ptr)
        ));

        let over = format!("{}Z", "a".repeat(STACK_NAME_BYTES));
        let over_low = over.to_ascii_lowercase();
        let got_over = lower_name(&over, &mut stack);
        assert!(matches!(got_over, Cow::Owned(_)));
        assert_eq!(got_over.as_ref(), over_low);

        for raw in ["CAFÉ.TXT", "Über.rs", "İ.txt"] {
            let got = lower_name(raw, &mut stack);
            assert!(matches!(got, Cow::Owned(_)));
            assert_eq!(got.as_ref(), raw.to_lowercase());
        }
    }

    #[test]
    fn lookup_folder_variants_probes_exact_order_and_handles_boundaries() {
        let pair = (&catalog::FOLDER, &catalog::FOLDER_OPEN);
        let mut seen = Vec::new();
        assert!(lookup_folder_variants("plain", |k| {
            seen.push(k.to_owned());
            None
        })
        .is_none());
        assert_eq!(seen, ["plain", ".plain", "_plain", "__plain__"]);

        for (target, expected_probes) in [("plain", 1), (".plain", 2), ("_plain", 3), ("__plain__", 4)] {
            let mut probes = 0usize;
            let got = lookup_folder_variants("plain", |k| {
                probes += 1;
                (k == target).then_some(pair)
            });
            assert!(got.is_some());
            assert_eq!(probes, expected_probes);
        }

        for name in [
            "a".repeat(STACK_NAME_BYTES),
            "a".repeat(STACK_NAME_BYTES + 1),
            "café".to_owned(),
            "İ".repeat(45).to_lowercase(),
        ] {
            let mut probes = Vec::new();
            assert!(lookup_folder_variants(&name, |k| {
                probes.push(k.to_owned());
                None
            })
            .is_none());
            assert_eq!(probes, [name.clone(), format!(".{name}"), format!("_{name}"), format!("__{name}__")]);
        }
    }

    #[cfg(not(feature = "slim-web-icons"))]
    #[test]
    fn mixed_case_long_and_unicode_paths_match_lowercase_catalog() {
        use super::{file, folder};
        assert_eq!(file("SRC/MAIN.RS").name, file("src/main.rs").name);
        assert_eq!(file("a/b/TYPES.D.TS").name, file("a/b/types.d.ts").name);
        assert_eq!(file("SRC/README.MD").name, file("src/readme.md").name);
        assert_eq!(file("DOCKERFILE").name, file("dockerfile").name);
        assert_eq!(file("CAFÉ.RS").name, file("café.rs").name);
        let long = format!("{}.RS", "A".repeat(STACK_NAME_BYTES + 12));
        assert_eq!(file(&long).name, file("a.rs").name);
        assert_eq!(folder("SRC", false).name, folder("src", false).name);
        assert_eq!(folder("GITHUB", false).name, folder(".github", false).name);
        assert_eq!(folder("GITHUB", true).name, folder(".github", true).name);
        assert_eq!(folder("TESTS", false).name, folder("__tests__", false).name);
    }
}
