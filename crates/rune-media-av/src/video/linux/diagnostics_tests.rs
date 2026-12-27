use super::diagnostics::{format_gst_error_with_missing, is_missing_plugin_text, record_missing_plugin};
use super::state::MISSING_GSTREAMER_HINT;

#[test]
fn hyphenated_missing_plugin_message_includes_install_hint_without_debug() {
    let msg = "Your GStreamer installation is missing a plug-in.";
    assert!(is_missing_plugin_text(msg));
    let formatted = format_gst_error_with_missing(msg, None, &[]);
    assert!(formatted.contains("missing GStreamer codec plugin"), "{formatted}");
    assert!(formatted.contains(MISSING_GSTREAMER_HINT), "{formatted}");
    assert!(formatted.contains("gst-libav"), "{formatted}");
}

#[test]
fn recorded_missing_plugin_names_are_included_deduped_and_bounded() {
    let mut missing = Vec::new();
    record_missing_plugin(&mut missing, Some(" MPEG-4 AAC decoder "), None, Some("decoder"));
    record_missing_plugin(&mut missing, Some("MPEG-4 AAC decoder"), None, Some("decoder"));
    record_missing_plugin(&mut missing, None, Some("https"), Some("urisourcehandler"));
    record_missing_plugin(&mut missing, Some("  "), None, Some("decoder"));
    assert_eq!(missing, vec!["MPEG-4 AAC decoder", "https urisourcehandler"]);

    let formatted = format_gst_error_with_missing(
        "Your GStreamer installation is missing a plug-in.",
        None,
        &missing,
    );
    assert!(formatted.contains("MPEG-4 AAC decoder, https urisourcehandler"), "{formatted}");
    assert!(formatted.contains(MISSING_GSTREAMER_HINT), "{formatted}");

    for i in 0..16 {
        record_missing_plugin(&mut missing, Some(&format!("codec-{i}")), None, None);
    }
    assert_eq!(missing.len(), 8);
}

#[test]
fn unrelated_error_stays_unchanged() {
    assert!(!is_missing_plugin_text("network timeout"));
    assert_eq!(
        format_gst_error_with_missing("network timeout", Some("souphttpsrc.c:123"), &[]),
        "network timeout"
    );
}
