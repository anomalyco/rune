//! Deterministic `LaunchDaemon` property list generator for `SMAppService.daemonServiceWithPlistName:`.

#![forbid(unsafe_code)]

use super::config::{validate_bundle_program, validate_mac_identifier};

/// Renders `Contents/Library/LaunchDaemons/<identifier>.plist` for an on-demand privileged helper.
///
/// Emits strictly `Label`, `BundleProgram`, and `MachServices` (`<identifier> = true`), omitting
/// `RunAtLoad` and `KeepAlive` so `launchd` starts the daemon only on demand and lets it exit when
/// idle. Both arguments are validated against strict ASCII character sets (no XML metacharacters).
pub fn render_launch_daemon_plist(identifier: &str, bundle_program: &str) -> Result<String, String> {
    let id = validate_mac_identifier(identifier)?;
    let prog = validate_bundle_program(bundle_program)?;
    Ok(format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n",
            "<dict>\n",
            "  <key>Label</key>\n",
            "  <string>{id}</string>\n",
            "  <key>BundleProgram</key>\n",
            "  <string>{prog}</string>\n",
            "  <key>MachServices</key>\n",
            "  <dict>\n",
            "    <key>{id}</key>\n",
            "    <true/>\n",
            "  </dict>\n",
            "</dict>\n",
            "</plist>\n",
        ),
        id = id,
        prog = prog,
    ))
}
