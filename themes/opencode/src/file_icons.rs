//! `@opencode/ui`'s `FileIcon`: the colour file-type badge Desktop shows beside a path in the
//! command palette, the `@` mention list, tool rows, review headers and file tabs, chosen as its
//! `chooseIconName` does. The badges paint their own colours, so `rune::icon` draws them as they
//! are in either appearance; draw them at 16 points (`file-icon.css`).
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

use rune::Icon;

/// The badge for a file at `path` (`/` or `\` separated, or just a name): its whole name first
/// (`package.json`, `Dockerfile`), then its dotted suffixes longest first (`d.ts` before `ts`), else
/// the plain document.
pub fn file(path: &str) -> &'static Icon {
    let name = lower_name(basename(path));
    if let Some(icon) = catalog::by_file_name(&name) {
        return icon;
    }
    // The whole name counts as a suffix too, so `dockerfile` matches without a dot.
    std::iter::once(0)
        .chain(name.match_indices('.').map(|(i, _)| i + 1).filter(|&i| i < name.len()))
        .find_map(|i| catalog::by_extension(&name[i..]))
        .unwrap_or(&catalog::DOCUMENT)
}

/// The icon for a folder at `path`, open or closed: by its name as written, or with a leading
/// `.` or `_`, or wrapped in `__` (`src`, `.github`, `__tests__`), else the plain folder.
pub fn folder(path: &str, expanded: bool) -> &'static Icon {
    let name = lower_name(basename(path));
    let pair = catalog::by_folder_name(&name).or_else(|| {
        let mut buf = String::with_capacity(name.len() + 4);
        buf.push('.');
        buf.push_str(&name);
        if let Some(found) = catalog::by_folder_name(&buf) {
            return Some(found);
        }
        buf.clear();
        buf.push('_');
        buf.push_str(&name);
        if let Some(found) = catalog::by_folder_name(&buf) {
            return Some(found);
        }
        buf.clear();
        buf.push_str("__");
        buf.push_str(&name);
        buf.push_str("__");
        catalog::by_folder_name(&buf)
    });
    let (closed, open) = pair.unwrap_or((&catalog::FOLDER, &catalog::FOLDER_OPEN));
    if expanded { open } else { closed }
}

/// Every badge and folder icon, for a gallery.
pub fn all() -> &'static [&'static Icon] {
    catalog::ALL
}

fn basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|s| !s.is_empty()).unwrap_or("")
}

fn lower_name(raw: &str) -> Cow<'_, str> {
    if raw.bytes().all(|b| b.is_ascii() && !b.is_ascii_uppercase()) {
        Cow::Borrowed(raw)
    } else {
        Cow::Owned(raw.to_lowercase())
    }
}
