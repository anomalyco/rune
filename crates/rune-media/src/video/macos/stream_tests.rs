use super::uti_for;

#[test]
fn container_extensions_map_to_avfoundation_utis() {
    for (ext, uti) in [
        ("mp4", "public.mpeg-4"),
        ("M4V", "public.mpeg-4"),
        ("mov", "com.apple.quicktime-movie"),
        ("qt", "com.apple.quicktime-movie"),
        ("mp3", "public.mp3"),
        ("wav", "com.microsoft.waveform-audio"),
        ("m4a", "public.mpeg-4-audio"),
        ("aiff", "public.aiff-audio"),
        ("flac", "org.xiph.flac"),
        ("caf", "com.apple.coreaudio-format"),
        ("3gp", "public.3gpp"),
    ] {
        assert_eq!(uti_for(ext, "application/octet-stream"), uti, "{ext}");
    }
}

#[test]
fn mime_types_fill_in_when_the_extension_is_unknown() {
    assert_eq!(uti_for("", "video/mp4"), "public.mpeg-4");
    assert_eq!(uti_for("bin", "video/quicktime; codecs=h264"), "com.apple.quicktime-movie");
    assert_eq!(uti_for("dat", "audio/x-wav"), "com.microsoft.waveform-audio");
    assert_eq!(uti_for("dat", "audio/mpeg"), "public.mp3");
    assert_eq!(uti_for("dat", "audio/FLAC"), "org.xiph.flac");
    assert_eq!(uti_for("dat", "application/octet-stream"), "public.data");
}

#[test]
fn a_known_extension_wins_over_a_contradicting_mime_type() {
    assert_eq!(uti_for("wav", "video/mp4"), "com.microsoft.waveform-audio");
}