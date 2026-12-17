use super::caps::{is_audio_caps_media_type, should_continue_autoplug_video_only};
use super::gpu::{
    PCI_VENDOR_NVIDIA, RenderGpuInfo, is_autoplug_continue_type_name, is_select_stream_type_name,
    prefers_playbin, select_stream_decision_video_only,
};

#[test]
fn audio_caps_media_type_matches_only_audio_prefix() {
    for audio in [
        "audio/mpeg",
        "audio/x-aac",
        "audio/x-raw",
        "audio/x-opus",
        "audio/x-vorbis",
        "audio/x-flac",
        "audio/webm",
    ] {
        assert!(is_audio_caps_media_type(audio), "expected audio caps: {audio}");
    }
    for non_audio in [
        "",
        "audio",
        "audio_mpeg",
        "video/x-h264",
        "video/quicktime",
        "video/webm",
        "application/ogg",
        "text/x-raw",
        "subpicture/x-pgs",
    ] {
        assert!(!is_audio_caps_media_type(non_audio), "expected non-audio caps: {non_audio}");
    }
}

#[test]
fn autoplug_continue_skips_only_non_empty_all_audio_caps() {
    // `ANY` / `EMPTY` caps report 0 structures and must continue autoplugging.
    assert!(should_continue_autoplug_video_only([]));
    // Single- and multi-structure pure audio caps stop autoplugging before parser/decoder load.
    assert!(!should_continue_autoplug_video_only([Some("audio/mpeg")]));
    assert!(!should_continue_autoplug_video_only([Some("audio/mpeg"), Some("audio/x-opus")]));
    // Video, containers, subtitles, mixed caps, and missing/unknown names continue autoplugging.
    assert!(should_continue_autoplug_video_only([Some("video/x-h264")]));
    assert!(should_continue_autoplug_video_only([Some("video/quicktime")]));
    assert!(should_continue_autoplug_video_only([Some("application/ogg")]));
    assert!(should_continue_autoplug_video_only([Some("audio/mpeg"), Some("video/x-h264")]));
    assert!(should_continue_autoplug_video_only([Some("audio/mpeg"), None]));
    assert!(should_continue_autoplug_video_only([Some("audio/mpeg"), Some("text/x-raw")]));
}

#[test]
fn prefers_playbin_for_known_gpu_or_video_only() {
    let sw = RenderGpuInfo { vendor_id: 0x10005, render_node: None };
    let nvidia = RenderGpuInfo {
        vendor_id: PCI_VENDOR_NVIDIA,
        render_node: Some("/dev/dri/renderD128".into()),
    };
    assert!(!prefers_playbin(None, false));
    assert!(!prefers_playbin(Some(&sw), false));
    assert!(prefers_playbin(None, true));
    assert!(prefers_playbin(Some(&sw), true));
    assert!(prefers_playbin(Some(&nvidia), false));
    assert!(prefers_playbin(Some(&nvidia), true));
}

#[test]
fn select_stream_video_only_excludes_only_pure_audio_streams() {
    const UNKNOWN: std::ffi::c_uint = 1 << 0;
    const AUDIO: std::ffi::c_uint = 1 << 1;
    const VIDEO: std::ffi::c_uint = 1 << 2;
    const CONTAINER: std::ffi::c_uint = 1 << 3;
    const TEXT: std::ffi::c_uint = 1 << 4;

    #[cfg(target_os = "linux")]
    {
        assert_eq!(AUDIO, super::abi::GST_STREAM_TYPE_AUDIO);
        assert_eq!(VIDEO, super::abi::GST_STREAM_TYPE_VIDEO);
    }

    assert_eq!(select_stream_decision_video_only(AUDIO, AUDIO, VIDEO), 0);
    assert_eq!(select_stream_decision_video_only(VIDEO, AUDIO, VIDEO), -1);
    assert_eq!(select_stream_decision_video_only(AUDIO | VIDEO, AUDIO, VIDEO), -1);
    assert_eq!(select_stream_decision_video_only(UNKNOWN, AUDIO, VIDEO), -1);
    assert_eq!(select_stream_decision_video_only(CONTAINER, AUDIO, VIDEO), -1);
    assert_eq!(select_stream_decision_video_only(TEXT, AUDIO, VIDEO), -1);
    assert_eq!(select_stream_decision_video_only(0, AUDIO, VIDEO), -1);
}

#[test]
fn signal_element_type_allowlists_reject_unrelated_elements() {
    for name in ["GstURIDecodeBin", "GstDecodeBin", "GstParseBin"] {
        assert!(is_autoplug_continue_type_name(name), "expected autoplug-continue type: {name}");
    }
    for name in ["", "GstRTSPSrc", "GstPlayBin", "GstDecodeBin3", "GstWebRTCBin"] {
        assert!(!is_autoplug_continue_type_name(name), "unexpected autoplug-continue type: {name}");
    }
    for name in ["GstURIDecodeBin3", "GstDecodeBin3", "GstPlayBin3"] {
        assert!(is_select_stream_type_name(name), "expected select-stream type: {name}");
    }
    // `GstRTSPSrc::select-stream` takes `(guint, GstCaps*)` and must never be connected.
    for name in ["", "GstRTSPSrc", "GstURIDecodeBin", "GstDecodeBin", "GstPlayBin", "GstWebRTCBin"] {
        assert!(!is_select_stream_type_name(name), "unexpected select-stream type: {name}");
    }
}
