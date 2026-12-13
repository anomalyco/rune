//! Per-user installer receipt (`<root>\install.json`).
//!
//! Records `{"app", "artifact", "channel", "method": "direct", "root"}` atomically. Verification
//! accepts `channel == spec.feed_channel || channel == spec.build_channel` so prerelease channels
//! (such as `beta` tracking the `dev` feed) validate cleanly.

#![forbid(unsafe_code)]

use std::path::Path;

use super::product::ProductSpec;
use super::registry;
use super::scheme::same_path;

/// Filename of the installer receipt inside the install root.
pub const RECEIPT: &str = "install.json";

/// Atomically writes `install.json` into `root` for `spec`.
pub fn write_receipt(spec: &ProductSpec, root: &Path) -> Result<(), String> {
    let receipt = serde_json::json!({
        "app": spec.app,
        "artifact": spec.artifact,
        "channel": spec.feed_channel,
        "method": "direct",
        "root": root.to_string_lossy(),
    });
    let path = root.join(RECEIPT);
    let partial = root.join(format!("{RECEIPT}.partial"));
    std::fs::write(&partial, receipt.to_string())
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

/// Returns `true` when an `HKCU\...\Uninstall` entry for `spec`'s family points at `root`.
pub fn installed_by_setup(spec: &ProductSpec, root: &Path) -> bool {
    registry::entry_at(spec, root)
}
