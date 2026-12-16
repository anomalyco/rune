//! Collects the git and path dependency entries a manifest declares.

use rune_toml::{DocumentMut, Value};

use super::{DEP_TABLES, DepEntry, norm_url};

pub(crate) fn collect_dep_entries(doc: &DocumentMut) -> Vec<DepEntry> {
    let mut entries = Vec::new();
    for table_name in DEP_TABLES {
        if let Some(tbl) = doc.get_key(table_name).and_then(Value::as_table) {
            push_table_entries(&mut entries, table_name, tbl);
        }
    }
    if let Some(ws_deps) = doc
        .get(&["workspace", "dependencies"])
        .and_then(Value::as_table)
    {
        push_table_entries(&mut entries, "workspace.dependencies", ws_deps);
    }
    if let Some(targets) = doc.get_key("target").and_then(Value::as_table) {
        for (cfg, item) in targets {
            for dep_table in DEP_TABLES {
                if let Some(tbl) = item.get(dep_table).and_then(Value::as_table) {
                    push_table_entries(
                        &mut entries,
                        &["target.", cfg.as_str(), ".", *dep_table].concat(),
                        tbl,
                    );
                }
            }
        }
    }
    if let Some(patches) = doc.get_key("patch").and_then(Value::as_table) {
        for (source, item) in patches {
            if let Some(tbl) = item.as_table() {
                push_table_entries(&mut entries, &["patch.", source.as_str()].concat(), tbl);
            }
        }
    }
    entries
}

fn push_table_entries(entries: &mut Vec<DepEntry>, where_key: &str, tbl: &[(String, Value)]) {
    for (key, item) in tbl {
        if !item.is_table() {
            continue;
        }
        let crate_name = item
            .get("package")
            .and_then(Value::as_str)
            .unwrap_or(key.as_str())
            .to_string();
        let git_url = item
            .get("git")
            .and_then(Value::as_str)
            .map(|url| norm_url(url).to_string());
        let rev = item.get("rev").and_then(Value::as_str).map(ToString::to_string);
        let is_path = item.get("path").and_then(Value::as_str).is_some();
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
