use super::super::Kind;
use super::diagnostics::{
    format_gst_error_with_missing, is_missing_plugin_text, record_missing_plugin,
    should_retry_without_dmabuf,
};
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

#[test]
fn not_negotiated_debug_reason_is_preserved_without_missing_plugin_hint() {
    let formatted = format_gst_error_with_missing(
        "Internal data stream error.",
        Some("qtdemux.c:7857: streaming stopped, reason not-negotiated (-4)"),
        &[],
    );
    assert_eq!(formatted, "Internal data stream error. (not-negotiated)");
    assert!(!formatted.contains(MISSING_GSTREAMER_HINT));

    // Do not duplicate the tag when the primary message already names negotiation failure.
    assert_eq!(
        format_gst_error_with_missing("Failed to negotiate caps", Some("not-negotiated"), &[]),
        "Failed to negotiate caps"
    );
}

#[test]
fn retry_without_dmabuf_only_fires_once_for_non_live_video_negotiation_errors() {
    let msg = "Internal data stream error. (not-negotiated)";
    assert!(should_retry_without_dmabuf(Kind::Video, false, false, true, msg));
    assert!(should_retry_without_dmabuf(
        Kind::Video,
        false,
        false,
        true,
        "Internal data stream error.",
    ));

    // Already on system memory (prevents retry loops).
    assert!(!should_retry_without_dmabuf(Kind::Video, true, false, true, msg));
    // Audio-only pipelines never advertise video dmabuf caps.
    assert!(!should_retry_without_dmabuf(Kind::Audio, false, false, true, msg));
    // Live appendable byte streams cannot be cleanly reopened from offset 0.
    assert!(!should_retry_without_dmabuf(Kind::Video, false, true, true, msg));
    // Non-negotiation errors fail immediately.
    assert!(!should_retry_without_dmabuf(Kind::Video, false, false, false, "network timeout"));
    // Missing-plugin failures should not waste a dmabuf retry.
    let missing = format_gst_error_with_missing(
        "Internal data stream error.",
        Some("not-negotiated"),
        &["H.264 decoder".to_owned()],
    );
    assert!(!should_retry_without_dmabuf(Kind::Video, false, false, true, &missing));
    assert!(!should_retry_without_dmabuf(
        Kind::Video,
        false,
        false,
        true,
        "Your GStreamer installation is missing a plug-in.",
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn appsink_callbacks_matches_gstreamer_1_24_abi() {
    use super::abi::GstAppSinkCallbacks;
    use std::ffi::c_void;
    use std::mem::{offset_of, size_of};

    let ptr_size = size_of::<*mut c_void>();
    assert_eq!(size_of::<GstAppSinkCallbacks>(), 7 * ptr_size);
    assert_eq!(offset_of!(GstAppSinkCallbacks, propose_allocation), 4 * ptr_size);
}
