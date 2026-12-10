//! Collects the git and path dependency entries a manifest declares.

use toml_edit::{DocumentMut, Item, TableLike};

use super::{DEP_TABLES, DepEntry, norm_url};

pub(crate) fn collect_dep_entries(doc: &DocumentMut) -> Vec<DepEntry> {
    let mut entries = Vec::new();
    for table_name in DEP_TABLES {
        if let Some(tbl) = doc.get(table_name).and_then(Item::as_table_like) {
            push_table_entries(&mut entries, table_name, tbl);
        }
    }
    if let Some(ws_deps) = doc
        .get("workspace")
        .and_then(Item::as_table_like)
        .and_then(|w| w.get("dependencies"))
        .and_then(Item::as_table_like)
    {
        push_table_entries(&mut entries, "workspace.dependencies", ws_deps);
    }
    if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
        for (cfg, item) in targets.iter() {
            if let Some(target_tbl) = item.as_table_like() {
                for dep_table in DEP_TABLES {
                    if let Some(tbl) = target_tbl.get(dep_table).and_then(Item::as_table_like) {
                        push_table_entries(&mut entries, &["target.", cfg, ".", *dep_table].concat(), tbl);
                    }
                }
            }
        }
    }
    if let Some(patches) = doc.get("patch").and_then(Item::as_table_like) {
        for (source, item) in patches.iter() {
            if let Some(tbl) = item.as_table_like() {
                push_table_entries(&mut entries, &["patch.", source].concat(), tbl);
            }
        }
    }
    entries
}

fn push_table_entries(entries: &mut Vec<DepEntry>, where_key: &str, tbl: &dyn TableLike) {
    for (key, item) in tbl.iter() {
        let Some(spec) = item.as_table_like() else {
            continue;
        };
        let crate_name = spec
            .get("package")
            .and_then(Item::as_str)
            .unwrap_or(key)
            .to_string();
        let git_url = spec
            .get("git")
            .and_then(Item::as_str)
            .map(|url| norm_url(url).to_string());
        let rev = spec.get("rev").and_then(Item::as_str).map(ToString::to_string);
        let is_path = spec.get("path").and_then(Item::as_str).is_some();
        if git_url.is_some() || is_path {
            entries.push(DepEntry {
                where_key: where_key.to_string(),
                crate_name,
                git_url,
                rev,
                is_path,
            });
        }
    }
}
