//! Per-user installer receipt (`<root>\install.json`).
//!
//! Records `{"app", "artifact", "channel", "method": "direct", "root"}` atomically, along with
//! optional `"app_id"`, `"shortcut_basename"`, `"scheme"`, `"extra_schemes"`, and `"file_types"`
//! entries (omitted when empty for
//! backwards compatibility) so `--uninstall` without an explicit host [`ProductSpec`] can still
//! remove every registered custom scheme and file association. Verification accepts
//! `channel == spec.feed_channel || channel == spec.build_channel` so prerelease channels (such
//! as `beta` tracking the `dev` feed) validate cleanly.

#![forbid(unsafe_code)]

use std::path::Path;

use rune_json::{JsonSink, JsonWriter, Node};

use crate::json::{JsonDecode, JsonEncode, Obj, field, field_opt, field_slice, jerr};

use super::product::{ProductSpec, WinFileAssoc};
use super::registry;
use super::scheme::same_path;

/// Filename of the installer receipt inside the install root.
pub const RECEIPT: &str = "install.json";

/// Foreign-installer adoption state persisted in `<root>\install.json` for crash recovery,
/// deferred leftover cleanup after the first successful update, and empty-parent removal on
/// `--uninstall`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdoptedInstall {
    pub(crate) uninstall_key: String,
    pub(crate) parent: Option<String>,
    pub(crate) leftovers: Vec<String>,
    pub(crate) pending: bool,
    pub(crate) preserved_aumids: Vec<String>,
}

impl JsonEncode for AdoptedInstall {
    fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
        w.begin_object().map_err(jerr)?;
        field(w, "uninstall_key", &self.uninstall_key)?;
        field_opt(w, "parent", &self.parent)?;
        field_slice(w, "leftovers", &self.leftovers)?;
        if self.pending {
            field(w, "pending", &self.pending)?;
        }
        field_slice(w, "preserved_aumids", &self.preserved_aumids)?;
        w.end_object().map_err(jerr)
    }
}

impl JsonDecode for AdoptedInstall {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let obj = Obj::from_node(node, "AdoptedInstall")?;
        Ok(Self {
            uninstall_key: obj.req("uninstall_key")?,
            parent: obj.opt("parent")?,
            leftovers: obj.def("leftovers")?,
            pending: obj.def("pending")?,
            preserved_aumids: obj.def("preserved_aumids")?,
        })
    }
}

#[derive(Clone, Debug)]
struct InstallReceiptDoc {
    app: String,
    app_id: Option<String>,
    artifact: String,
    channel: String,
    method: String,
    root: String,
    shortcut_basename: Option<String>,
    scheme: Option<String>,
    extra_schemes: Vec<String>,
    file_types: Vec<WinFileAssoc>,
    adopted: Option<AdoptedInstall>,
}

impl JsonEncode for InstallReceiptDoc {
    fn encode(&self, w: &mut JsonWriter<'_, dyn JsonSink>) -> Result<(), String> {
        w.begin_object().map_err(jerr)?;
        field(w, "app", &self.app)?;
        field_opt(w, "app_id", &self.app_id)?;
        field(w, "artifact", &self.artifact)?;
        field(w, "channel", &self.channel)?;
        field(w, "method", &self.method)?;
        field(w, "root", &self.root)?;
        field_opt(w, "shortcut_basename", &self.shortcut_basename)?;
        field_opt(w, "scheme", &self.scheme)?;
        field_slice(w, "extra_schemes", &self.extra_schemes)?;
        field_slice(w, "file_types", &self.file_types)?;
        field_opt(w, "adopted", &self.adopted)?;
        w.end_object().map_err(jerr)
    }
}

impl JsonDecode for InstallReceiptDoc {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let obj = Obj::from_node(node, "InstallReceiptDoc")?;
        Ok(Self {
            app: obj.req("app")?,
            app_id: obj.opt("app_id")?,
            artifact: obj.req("artifact")?,
            channel: obj.req("channel")?,
            method: obj.req("method")?,
            root: obj.req("root")?,
            shortcut_basename: obj.opt("shortcut_basename")?,
            scheme: obj.opt("scheme")?,
            extra_schemes: obj.def("extra_schemes")?,
            file_types: obj.def("file_types")?,
            adopted: obj.opt("adopted")?,
        })
    }
}

/// Optional shortcut name, URL-scheme, and file-type metadata persisted inside `<root>\install.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptAssociations {
    pub shortcut_basename: Option<String>,
    pub scheme: Option<String>,
    pub extra_schemes: Vec<String>,
    pub file_types: Vec<WinFileAssoc>,
}

/// Atomically writes `install.json` into `root` for `spec`.
pub fn write_receipt(spec: &ProductSpec, root: &Path) -> Result<(), String> {
    write_receipt_with_adoption(spec, root, None)
}

/// Atomically writes `install.json` into `root` for `spec`, including optional foreign-installer
/// adoption metadata (omitted when `None`).
pub(crate) fn write_receipt_with_adoption(
    spec: &ProductSpec,
    root: &Path,
    adopted: Option<&AdoptedInstall>,
) -> Result<(), String> {
    let doc = InstallReceiptDoc {
        app: spec.app.clone(),
        app_id: (!spec.app_id.trim().is_empty()).then(|| spec.app_id.clone()),
        artifact: spec.artifact.clone(),
        channel: spec.feed_channel.clone(),
        method: "direct".to_owned(),
        root: root.to_string_lossy().into_owned(),
        shortcut_basename: spec
            .shortcut_basename
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        scheme: (!spec.scheme.is_empty()).then(|| spec.scheme.clone()),
        extra_schemes: spec.extra_schemes.clone(),
        file_types: spec.file_types.clone(),
        adopted: adopted.cloned(),
    };
    write_receipt_doc(root, &doc)
}

fn write_receipt_doc(root: &Path, doc: &InstallReceiptDoc) -> Result<(), String> {
    let json = crate::json::to_string(doc)
        .map_err(|e| format!("couldn't serialize {RECEIPT}: {e}"))?;
    let path = root.join(RECEIPT);
    let partial = root.join(format!("{RECEIPT}.partial"));
    std::fs::write(&partial, json)
        .and_then(|()| std::fs::rename(&partial, &path))
        .map_err(|e| {
            std::fs::remove_file(&partial).ok();
            format!("couldn't write {}: {e}", path.display())
        })
}

/// Reads optional foreign-installer adoption metadata from `<root>\install.json`.
pub(crate) fn read_receipt_adoption(root: &Path) -> Option<AdoptedInstall> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let doc: InstallReceiptDoc = crate::json::from_slice(&bytes).ok()?;
    doc.adopted
}

/// Replaces only the `adopted` field in an existing `<root>\install.json` atomically.
#[cfg(any(test, feature = "in-app"))]
pub(crate) fn update_receipt_adoption(
    root: &Path,
    adopted: Option<&AdoptedInstall>,
) -> Result<(), String> {
    let path = root.join(RECEIPT);
    let bytes = std::fs::read(&path).map_err(|e| format!("couldn't read {}: {e}", path.display()))?;
    let mut doc: InstallReceiptDoc = crate::json::from_slice(&bytes)
        .map_err(|e| format!("couldn't parse {}: {e}", path.display()))?;
    doc.adopted = adopted.cloned();
    write_receipt_doc(root, &doc)
}

/// Returns `true` when `root\install.json` matches `spec` (`app`, `artifact`, `channel` matching
/// `feed_channel` or `build_channel`, `method == "direct"`, `root`, and—when present—`app_id`
/// matching `spec.app_id` or an explicit `spec.family_ids` entry, never `family_prefix`). Legacy
/// receipts that omit `app_id` remain accepted for backwards compatibility; present but empty or
/// non-string `app_id` values are rejected.
pub fn has_receipt(spec: &ProductSpec, root: &Path) -> bool {
    check_receipt(spec, root).is_some()
}

/// Validates `root\install.json` in a single read, returning `Some(true)` when an explicit `app_id`
/// matched, `Some(false)` for a matching legacy receipt that omitted `app_id`, or `None` otherwise.
pub(crate) fn check_receipt(spec: &ProductSpec, root: &Path) -> Option<bool> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let doc = rune_json::parse(text).ok()?;
    let receipt = doc.root();
    let field = |name: &str| receipt.get(name).and_then(Node::as_str);
    let has_app_id = match receipt.get("app_id") {
        None => false,
        Some(node) => {
            let id = node.as_str()?;
            let owned = !id.is_empty()
                && (id == spec.app_id || spec.family_ids.iter().any(|alt| alt == id));
            if !owned {
                return None;
            }
            true
        }
    };
    let channel_ok =
        field("channel").is_some_and(|ch| ch == spec.feed_channel || ch == spec.build_channel);
    let artifact_ok = field("artifact").is_some_and(|art| {
        art == spec.artifact || spec.accepted_artifacts.iter().any(|alt| alt == art)
    });
    let ok = field("app") == Some(spec.app.as_str())
        && artifact_ok
        && channel_ok
        && field("method") == Some("direct")
        && field("root").is_some_and(|r| same_path(Path::new(r), root));
    ok.then_some(has_app_id)
}

/// Reads `(app, artifact, channel)` from `<root>\install.json` when present and well-formed.
pub fn read_receipt_fields(root: &Path) -> Option<(String, String, String)> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let doc = rune_json::parse(text).ok()?;
    let receipt = doc.root();
    let field = |name: &str| {
        receipt
            .get(name)
            .and_then(Node::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some((field("app")?, field("artifact")?, field("channel")?))
}

/// Reads optional `scheme`, `extra_schemes`, and `file_types` recorded in `<root>\install.json`.
pub fn read_receipt_associations(root: &Path) -> Option<ReceiptAssociations> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let doc: InstallReceiptDoc = crate::json::from_slice(&bytes).ok()?;
    Some(ReceiptAssociations {
        shortcut_basename: doc.shortcut_basename.filter(|s| !s.trim().is_empty()),
        scheme: doc.scheme.filter(|s| !s.trim().is_empty()),
        extra_schemes: doc.extra_schemes,
        file_types: doc.file_types,
    })
}

/// Returns `true` when an `HKCU\...\Uninstall` entry for `spec`'s family points at `root`.
pub fn installed_by_setup(spec: &ProductSpec, root: &Path) -> bool {
    registry::entry_at(spec, root)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{RECEIPT, check_receipt, has_receipt, write_receipt};
    use crate::win_install::ProductSpec;

    struct DirGuard(PathBuf);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }

    #[test]
    fn receipt_validates_app_id_and_allows_legacy_omission() {
        let dir = std::env::temp_dir().join(format!("rune-update-receipt-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = DirGuard(dir.clone());

        // Identical display name, app, artifact, and channel — differing only by `.test` app_id.
        let stable = ProductSpec::new("Demo", "com.example.demo", "demo.exe", "1.0.0");
        let test_ch = stable.clone().with_app_id("com.example.demo.test");
        let prefixed = stable.clone().with_family("com.example.demo", Vec::new());
        let explicit = stable
            .clone()
            .with_family("", vec!["com.example.demo.test".to_owned()]);

        write_receipt(&test_ch, &dir).unwrap();
        assert_eq!(check_receipt(&test_ch, &dir), Some(true));
        assert!(!has_receipt(&stable, &dir));
        assert!(!has_receipt(&prefixed, &dir));
        assert_eq!(check_receipt(&explicit, &dir), Some(true));

        write_receipt(&stable, &dir).unwrap();
        assert_eq!(check_receipt(&stable, &dir), Some(true));
        assert!(!has_receipt(&test_ch, &dir));

        let root_str = dir.to_string_lossy().into_owned();
        let legacy = rune_json::json!({
            "app": "demo",
            "artifact": "demo",
            "channel": "stable",
            "method": "direct",
            "root": root_str.as_str(),
        });
        std::fs::write(dir.join(RECEIPT), rune_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(check_receipt(&stable, &dir), Some(false));

        for bad_id in [
            rune_json::json!(""),
            rune_json::json!(null),
            rune_json::json!(123),
        ] {
            let bad = rune_json::json!({
                "app": "demo",
                "app_id": bad_id,
                "artifact": "demo",
                "channel": "stable",
                "method": "direct",
                "root": root_str.as_str(),
            });
            std::fs::write(dir.join(RECEIPT), rune_json::to_vec(&bad).unwrap()).unwrap();
            assert!(!has_receipt(&stable, &dir), "bad app_id must be rejected");
        }
    }
}
