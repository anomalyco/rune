use super::caps::{
    GstPixelFormat, NegotiatedCaps, PlaneLayout, is_audio_caps_media_type,
    should_continue_autoplug_video_only, unpack_video_frame, unpack_video_frame_pooled,
};
use super::gpu::{
    PCI_VENDOR_NVIDIA, RenderGpuInfo, is_autoplug_continue_type_name, is_select_stream_type_name,
    prefers_playbin, select_stream_decision_video_only,
};
use crate::frame::plane_pool::PlaneBufferPool;
use crate::native_surface::{ColorGamut, ColorInfo, Format, Matrix, Transfer};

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

fn scalar_odd_nv12_bgra(
    y_raw: u8,
    cb_raw: u8,
    cr_raw: u8,
    full_range: bool,
    matrix: Matrix,
) -> [u8; 4] {
    let (kr, kb) = match matrix {
        Matrix::Bt601 => (0.299_f32, 0.114_f32),
        Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
        Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
    };
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;
    let (yf, cbf, crf) = (f32::from(y_raw), f32::from(cb_raw), f32::from(cr_raw));
    let (y, cb, cr) = if full_range {
        (yf / 255.0, (cbf - 128.0) / 255.0, (crf - 128.0) / 255.0)
    } else {
        ((yf - 16.0) / 219.0, (cbf - 128.0) / 224.0, (crf - 128.0) / 224.0)
    };
    let r = (y + r_v * cr).clamp(0.0, 1.0);
    let g = (y + g_u * cb + g_v * cr).clamp(0.0, 1.0);
    let b = (y + b_u * cb).clamp(0.0, 1.0);
    [(b * 255.0).round() as u8, (g * 255.0).round() as u8, (r * 255.0).round() as u8, 255]
}

fn build_odd_nv12_buf(w: usize, h: usize, seed: usize) -> (Vec<u8>, [PlaneLayout; 2]) {
    let uv_w = w.div_ceil(2) * 2;
    let uv_h = h.div_ceil(2);
    let y_stride = w + 5;
    let uv_stride = uv_w + 3;
    let y_offset = 3;
    let uv_offset = y_offset + (h - 1) * y_stride + w + 4;
    let total = uv_offset + (uv_h - 1) * uv_stride + uv_w;
    let mut data = vec![0xA5u8; total];
    for row in 0..h {
        for col in 0..w {
            data[y_offset + row * y_stride + col] = ((row * 31 + col * 17 + seed * 13) % 256) as u8;
        }
    }
    for row in 0..uv_h {
        for col in 0..uv_w {
            data[uv_offset + row * uv_stride + col] =
                ((row * 43 + col * 23 + seed * 29 + 19) % 256) as u8;
        }
    }
    (
        data,
        [
            PlaneLayout { offset: y_offset, stride: y_stride },
            PlaneLayout { offset: uv_offset, stride: uv_stride },
        ],
    )
}

#[test]
fn odd_nv12_unpack_matches_scalar_formula_on_odd_dims_and_pool_reuse() {
    for (w, h) in [(1u32, 1u32), (3, 5), (33, 31), (65, 63)] {
        let (wu, hu) = (w as usize, h as usize);
        let (data, layouts) = build_odd_nv12_buf(wu, hu, wu + hu);
        for matrix in [Matrix::Bt601, Matrix::Bt709, Matrix::Bt2020] {
            for full_range in [false, true] {
                let caps = NegotiatedCaps {
                    width: w,
                    height: h,
                    format: GstPixelFormat::Nv12,
                    full_range,
                    color: ColorInfo { matrix, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
                    frame_duration: None,
                };
                let frame = match unpack_video_frame(&caps, &data, &layouts) {
                    Ok(frame) => frame,
                    Err(err) => panic!("odd NV12 {w}x{h} unpack failed: {err}"),
                };
                assert_eq!(frame.format, Format::Bgra);
                assert_eq!((frame.width, frame.height), (w, h));
                assert!(frame.planes[1].is_empty());
                let mut expected = Vec::with_capacity(wu * hu * 4);
                for row in 0..hu {
                    for col in 0..wu {
                        let y = data[layouts[0].offset + row * layouts[0].stride + col];
                        let uv = layouts[1].offset + (row / 2) * layouts[1].stride + (col / 2) * 2;
                        let px = scalar_odd_nv12_bgra(y, data[uv], data[uv + 1], full_range, matrix);
                        expected.extend_from_slice(&px);
                    }
                }
                assert_eq!(
                    frame.planes[0], expected,
                    "odd NV12 mismatch {w}x{h} matrix={matrix:?} full_range={full_range}"
                );
            }
        }
    }

    // Reuse a recycled pooled buffer (`len > 0`) to ensure `out.clear()` prevents stale bytes.
    let pool = PlaneBufferPool::new();
    let caps = NegotiatedCaps {
        width: 33,
        height: 31,
        format: GstPixelFormat::Nv12,
        full_range: false,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        frame_duration: None,
    };
    let (data_a, layouts_a) = build_odd_nv12_buf(33, 31, 1);
    let first = match unpack_video_frame_pooled(&caps, &data_a, &layouts_a, &pool) {
        Ok(frame) => frame,
        Err(err) => panic!("first pooled odd NV12 unpack failed: {err}"),
    };
    assert_eq!(first.as_frame().planes[0].len(), 33 * 31 * 4);
    drop(first);
    assert_eq!(pool.pooled_planes(), 1);

    let (data_b, layouts_b) = build_odd_nv12_buf(33, 31, 7);
    let second = match unpack_video_frame_pooled(&caps, &data_b, &layouts_b, &pool) {
        Ok(frame) => frame,
        Err(err) => panic!("second pooled odd NV12 unpack failed: {err}"),
    };
    let fresh = match unpack_video_frame(&caps, &data_b, &layouts_b) {
        Ok(frame) => frame,
        Err(err) => panic!("fresh odd NV12 unpack failed: {err}"),
    };
    assert_eq!(second.as_frame().planes[0], fresh.planes[0]);
}

#[test]
fn rgba_and_rgbx_swizzle_matches_across_batch_boundaries_and_pool_reuse() {
    for (format, opaque) in [(GstPixelFormat::Rgba, false), (GstPixelFormat::Rgbx, true)] {
        let pool = PlaneBufferPool::new();
        for (w, h) in [(1u32, 1u32), (63, 1), (64, 1), (65, 2)] {
            let (wu, hu) = (w as usize, h as usize);
            let row_bytes = wu * 4;
            let stride = row_bytes + 3;
            let offset = 2;
            let mut raw = vec![0x5Au8; offset + (hu - 1) * stride + row_bytes];
            let mut expected = Vec::with_capacity(row_bytes * hu);
            for row in 0..hu {
                for col in 0..wu {
                    let r = ((row * 19 + col * 5 + 1) % 256) as u8;
                    let g = ((row * 11 + col * 7 + 2) % 256) as u8;
                    let b = ((row * 13 + col * 3 + 3) % 256) as u8;
                    let a = ((row * 17 + col * 9 + 4) % 256) as u8;
                    let idx = offset + row * stride + col * 4;
                    raw[idx..idx + 4].copy_from_slice(&[r, g, b, a]);
                    expected.extend_from_slice(&[b, g, r, if opaque { 255 } else { a }]);
                }
            }
            let caps = NegotiatedCaps {
                width: w,
                height: h,
                format,
                full_range: true,
                color: ColorInfo::default(),
                frame_duration: None,
            };
            let layout = [PlaneLayout { offset, stride }];
            for _ in 0..2 {
                let frame = match unpack_video_frame_pooled(&caps, &raw, &layout, &pool) {
                    Ok(frame) => frame,
                    Err(err) => panic!("pooled {format:?} {w}x{h} unpack failed: {err}"),
                };
                assert_eq!(frame.as_frame().format, Format::Bgra);
                assert_eq!(frame.as_frame().planes[0], expected);
                assert!(frame.as_frame().planes[1].is_empty());
            }
        }
    }
}

#[test]
fn appsrc_autoplug_blocks_network_playlist_and_sdp_factories() {
    use super::autoplug::{
        AUTOPLUG_SELECT_SKIP, AUTOPLUG_SELECT_TRY, URI_TYPE_UNKNOWN,
        appsrc_autoplug_select_decision, is_blocked_appsrc_caps_media_type,
        is_blocked_appsrc_factory_klass, is_blocked_appsrc_factory_name,
        is_forbidden_appsrc_bin_type_name,
    };

    for blocked in [
        "",
        "hlsdemux",
        "hlsdemux2",
        "HLSDEMUX",
        "dashdemux",
        "dashdemux2",
        "mssdemux",
        "mssdemux2",
        "sdpdemux",
        "adaptivedemux",
        "rtspsrc",
        "rtspdemux",
        "uridecodebin",
        "uridecodebin3",
        "urisourcebin",
        "playbin",
        "playbin3",
        "avdemux_hls",
        "avdemux_applehttp",
        "avdemux_dash",
        "avdemux_sdp",
        "avdemux_rtsp",
        "avdemux_rtp",
        "avdemux_sap",
        "avdemux_concat",
        "avdemux_image2",
        "avdemux_m3u8",
        "avdemux_http",
        "avdemux_mmsh",
        "avdemux_mmst",
        "avdemux_gopher",
        "avdemux_icecast",
    ] {
        assert!(is_blocked_appsrc_factory_name(blocked), "expected blocked factory: {blocked}");
    }
    for allowed in [
        "qtdemux",
        "matroskademux",
        "oggdemux",
        "avidemux",
        "flvdemux",
        "tsdemux",
        "mpegpsdemux",
        "asfdemux",
        "mxfdemux",
        "wavparse",
        "id3demux",
        "apedemux",
        "flacparse",
        "mpegaudioparse",
        "aacparse",
        "h264parse",
        "h265parse",
        "avdec_h264",
        "dav1ddec",
        "vp9dec",
        "opusdec",
        "vorbisdec",
        "vah264dec",
        "nvh264dec",
        "typefind",
    ] {
        assert!(!is_blocked_appsrc_factory_name(allowed), "expected allowed factory: {allowed}");
    }

    for blocked in [
        "",
        "   ",
        "Codec/Demuxer/Adaptive",
        "Codec/Demuxer/Network/RTP",
        "Codec/Depayloader/Network/RTP",
        "Codec/Demuxer/Playlist",
        "Source/Network",
        "Source/File",
        "Sink/Network",
        "Sink/File",
        "Generic/Source",
    ] {
        assert!(is_blocked_appsrc_factory_klass(blocked), "expected blocked klass: {blocked}");
    }
    for allowed in [
        "Codec/Demuxer",
        "Codec/Demuxer/Audio",
        "Codec/Demuxer/Metadata",
        "Codec/Parser/Converter/Video",
        "Codec/Parser/Audio",
        "Codec/Decoder/Video",
        "Codec/Decoder/Video/Hardware",
        "Codec/Decoder/Audio",
        "Sink/Audio",
        "Sink/Video",
    ] {
        assert!(!is_blocked_appsrc_factory_klass(allowed), "expected allowed klass: {allowed}");
    }

    for blocked in [
        "",
        "application/x-hls",
        "APPLICATION/X-HLS",
        "application/vnd.apple.mpegurl",
        "audio/mpegurl",
        "audio/x-mpegurl",
        "application/dash+xml",
        "application/vnd.ms-sstr+xml",
        "application/sdp",
        "application/x-rtp",
        "application/x-rtcp",
        "application/x-srtp",
        "application/x-srtcp",
        "application/x-rtsp",
        "application/xspf+xml",
        "application/smil",
        "application/smil+xml",
        "audio/x-scpls",
        "audio/x-ms-asx",
        "video/x-ms-asx",
        "text/uri-list",
    ] {
        assert!(is_blocked_appsrc_caps_media_type(blocked), "expected blocked caps: {blocked}");
    }
    for allowed in [
        "video/quicktime",
        "video/x-matroska",
        "video/webm",
        "video/x-msvideo",
        "video/x-ms-asf",
        "video/mpegts",
        "video/x-h264",
        "video/x-h265",
        "video/x-vp9",
        "video/x-av1",
        "audio/mpeg",
        "audio/x-wav",
        "audio/x-flac",
        "audio/x-opus",
        "application/ogg",
        "application/mxf",
        "application/x-id3",
    ] {
        assert!(!is_blocked_appsrc_caps_media_type(allowed), "expected allowed caps: {allowed}");
    }

    for name in ["GstURIDecodeBin3", "GstDecodeBin3", "GstURISourceBin", "GstPlayBin3"] {
        assert!(is_forbidden_appsrc_bin_type_name(name), "expected forbidden bin: {name}");
    }
    for name in ["GstURIDecodeBin", "GstDecodeBin", "GstParseBin", "GstPlayBin"] {
        assert!(!is_forbidden_appsrc_bin_type_name(name), "expected allowed bin: {name}");
    }

    // Normal local container/decoder passes.
    assert_eq!(
        appsrc_autoplug_select_decision(
            Some("qtdemux"),
            Some("Codec/Demuxer"),
            URI_TYPE_UNKNOWN,
            [Some("video/quicktime")],
        ),
        AUTOPLUG_SELECT_TRY,
    );
    // Any URI handler (GST_URI_SINK = 1, GST_URI_SRC = 2) is rejected.
    for uri_type in [1, 2] {
        assert_eq!(
            appsrc_autoplug_select_decision(
                Some("customdemux"),
                Some("Codec/Demuxer"),
                uri_type,
                [Some("video/quicktime")],
            ),
            AUTOPLUG_SELECT_SKIP,
        );
    }
    // Missing metadata, empty caps, or mixed caps with a blocked/unknown entry fail closed.
    assert_eq!(
        appsrc_autoplug_select_decision(None, Some("Codec/Demuxer"), 0, [Some("video/quicktime")]),
        AUTOPLUG_SELECT_SKIP,
    );
    assert_eq!(
        appsrc_autoplug_select_decision(Some("qtdemux"), None, 0, [Some("video/quicktime")]),
        AUTOPLUG_SELECT_SKIP,
    );
    assert_eq!(
        appsrc_autoplug_select_decision(Some("qtdemux"), Some("Codec/Demuxer"), 0, []),
        AUTOPLUG_SELECT_SKIP,
    );
    assert_eq!(
        appsrc_autoplug_select_decision(
            Some("qtdemux"),
            Some("Codec/Demuxer"),
            0,
            [Some("video/quicktime"), None],
        ),
        AUTOPLUG_SELECT_SKIP,
    );
    assert_eq!(
        appsrc_autoplug_select_decision(
            Some("customdemux"),
            Some("Codec/Demuxer"),
            0,
            [Some("video/quicktime"), Some("application/x-hls")],
        ),
        AUTOPLUG_SELECT_SKIP,
    );
    assert_eq!(
        appsrc_autoplug_select_decision(
            Some("customdemux"),
            Some("Codec/Demuxer/Adaptive"),
            0,
            [Some("video/quicktime")],
        ),
        AUTOPLUG_SELECT_SKIP,
    );
}

#[cfg(target_os = "linux")]
#[test]
fn appsrc_rejects_hls_and_sdp_without_fetching() {
    use super::super::{Kind, MediaSource, MediaStream};
    use super::abi::gst_api;
    use super::ffi::GstElementRef;
    use super::lifecycle::PlaybinChoice;
    use super::pipeline::GstPipeline;
    use super::state::ResolvedSource;
    use super::still::StillDecoder;
    use std::io::ErrorKind;
    use std::net::TcpListener;
    use std::sync::Arc;

    let Ok(api) = gst_api() else {
        return;
    };
    if GstElementRef::make(api, c"playbin").is_err()
        || GstElementRef::make(api, c"appsink").is_err()
        || GstElementRef::make(api, c"fakesink").is_err()
    {
        return;
    }

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    listener.set_nonblocking(true).expect("set loopback listener nonblocking");
    let port = listener.local_addr().expect("loopback local_addr").port();

    let hls = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:1.0,\nhttp://127.0.0.1:{port}/seg.ts\n#EXT-X-ENDLIST\n"
    );
    let hls_stream = MediaStream::from_bytes(Arc::from(hls.as_bytes()), "video/mp4", "mp4");
    let pipe = GstPipeline::build(
        api,
        &ResolvedSource::AppSrc(hls_stream.clone()),
        &[],
        Kind::Video,
        true,
        PlaybinChoice::Default,
    )
    .expect("build restricted appsrc playbin pipeline");
    assert!(!pipe.used_playbin3, "appsrc must force playbin rather than playbin3");
    drop(pipe);

    assert!(
        StillDecoder::open(&MediaSource::Stream(hls_stream), &[], Kind::Video).is_err(),
        "HLS playlist bytes must fail to open from appsrc"
    );

    let sdp = format!(
        "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=test\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\nm=video {port} RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n"
    );
    let sdp_stream = MediaStream::from_bytes(Arc::from(sdp.as_bytes()), "video/mp4", "mp4");
    assert!(
        StillDecoder::open(&MediaSource::Stream(sdp_stream), &[], Kind::Video).is_err(),
        "SDP bytes must fail to open from appsrc"
    );

    match listener.accept() {
        Err(err) if err.kind() == ErrorKind::WouldBlock => {}
        Ok((_sock, addr)) => panic!("appsrc playlist triggered outbound connection from {addr}"),
        Err(err) => panic!("unexpected loopback accept error: {err}"),
    }
}
