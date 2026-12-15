//! Per-user installer receipt (`<root>\install.json`).
//!
//! Records `{"app", "artifact", "channel", "method": "direct", "root"}` atomically, along with
//! optional `"shortcut_basename"`, `"scheme"`, `"extra_schemes"`, and `"file_types"` entries (omitted when empty for
//! backwards compatibility) so `--uninstall` without an explicit host [`ProductSpec`] can still
//! remove every registered custom scheme and file association. Verification accepts
//! `channel == spec.feed_channel || channel == spec.build_channel` so prerelease channels (such
//! as `beta` tracking the `dev` feed) validate cleanly.

#![forbid(unsafe_code)]

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::product::{ProductSpec, WinFileAssoc};
use super::registry;
use super::scheme::same_path;

/// Filename of the installer receipt inside the install root.
pub const RECEIPT: &str = "install.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct InstallReceiptDoc {
    app: String,
    artifact: String,
    channel: String,
    method: String,
    root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shortcut_basename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    scheme: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    extra_schemes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    file_types: Vec<WinFileAssoc>,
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
    let doc = InstallReceiptDoc {
        app: spec.app.clone(),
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
    };
    let json = serde_json::to_string(&doc)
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

/// Returns `true` when `root\install.json` matches `spec` (`channel` matches `feed_channel` or
/// `build_channel`, `method == "direct"`, and `root` matches `root`).
pub fn has_receipt(spec: &ProductSpec, root: &Path) -> bool {
    let Ok(bytes) = std::fs::read(root.join(RECEIPT)) else {
        return false;
    };
    let Ok(receipt) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    let field = |name: &str| receipt.get(name).and_then(serde_json::Value::as_str);
    let channel_ok =
        field("channel").is_some_and(|ch| ch == spec.feed_channel || ch == spec.build_channel);
    let artifact_ok = field("artifact").is_some_and(|art| {
        art == spec.artifact || spec.accepted_artifacts.iter().any(|alt| alt == art)
    });
    field("app") == Some(spec.app.as_str())
        && artifact_ok
        && channel_ok
        && field("method") == Some("direct")
        && field("root").is_some_and(|r| same_path(Path::new(r), root))
}

/// Reads `(app, artifact, channel)` from `<root>\install.json` when present and well-formed.
pub fn read_receipt_fields(root: &Path) -> Option<(String, String, String)> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let receipt: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let field = |name: &str| {
        receipt
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Some((field("app")?, field("artifact")?, field("channel")?))
}

/// Reads optional `scheme`, `extra_schemes`, and `file_types` recorded in `<root>\install.json`.
pub fn read_receipt_associations(root: &Path) -> Option<ReceiptAssociations> {
    let bytes = std::fs::read(root.join(RECEIPT)).ok()?;
    let doc: InstallReceiptDoc = serde_json::from_slice(&bytes).ok()?;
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