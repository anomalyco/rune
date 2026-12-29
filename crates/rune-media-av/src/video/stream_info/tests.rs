use super::codec::{
    aac_profile_level_indication, audio_fourcc_profile, channel_layout_from_core_audio_tag,
    channel_layout_from_wave_mask, frame_rate_from_f64, gst_video_caps_codec, parse_av1c,
    parse_avcc, parse_clli_be, parse_dovi_config, parse_gst_colorimetry,
    parse_gst_content_light_level, parse_gst_hdr10_plus, parse_gst_mastering_display, parse_hvcc,
    parse_mdcv_be, parse_vpcc, video_fourcc_codec,
};
use super::{
    AudioStreamInfo, ColorPrimaries, ColorRange, ColorTransfer, ContentLightLevel,
    DolbyVisionInfo, HdrMetadata, MatrixCoefficients, VideoColorInfo, VideoStreamInfo,
    apply_container_streams, merge_audio_tracks, merge_video_streams, parse_bytes, publish,
    read_source_streams,
};
use crate::clock::FrameRate;
use crate::video::{AudioTrackInfo, MediaInfo, MediaSource, MediaStream, Player};
use rune_image::ColorGamut;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let size = (8 + payload.len()) as u32;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u32;
    assert!(len < 0x0FFF_FFFF);
    let mut out = Vec::with_capacity(id.len() + 4 + payload.len());
    out.extend_from_slice(id);
    // 4-byte EBML VINT size (marker bit 0x10_00_00_00).
    out.extend_from_slice(&(len | 0x1000_0000).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn build_mvhd_v0(timescale: u32, duration: u32) -> Vec<u8> {
    let mut p = vec![0u8; 100];
    p[12..16].copy_from_slice(&timescale.to_be_bytes());
    p[16..20].copy_from_slice(&duration.to_be_bytes());
    mp4_box(b"mvhd", &p)
}

fn build_tkhd_v0(track_id: u32, enabled: bool, width: u32, height: u32) -> Vec<u8> {
    let mut p = vec![0u8; 84];
    p[3] = u8::from(enabled);
    p[12..16].copy_from_slice(&track_id.to_be_bytes());
    // Identity 3x3 matrix (16.16 fixed-point a=1, d=1).
    p[40..44].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    p[56..60].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    p[72..76].copy_from_slice(&0x4000_0000u32.to_be_bytes());
    p[76..80].copy_from_slice(&(width << 16).to_be_bytes());
    p[80..84].copy_from_slice(&(height << 16).to_be_bytes());
    mp4_box(b"tkhd", &p)
}

fn build_mdhd_v0(timescale: u32, lang: [u8; 3]) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    p[12..16].copy_from_slice(&timescale.to_be_bytes());
    let packed = (u16::from(lang[0] - 0x60) << 10)
        | (u16::from(lang[1] - 0x60) << 5)
        | u16::from(lang[2] - 0x60);
    p[20..22].copy_from_slice(&packed.to_be_bytes());
    mp4_box(b"mdhd", &p)
}

fn build_hdlr(handler: &[u8; 4]) -> Vec<u8> {
    let mut p = vec![0u8; 24];
    p[8..12].copy_from_slice(handler);
    mp4_box(b"hdlr", &p)
}

fn build_hdr10_dv_mp4() -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");
    let mvhd = build_mvhd_v0(1000, 12_500);

    // Video track: HEVC Main 10, 3840x2160, 24000/1001 fps, BT.2020/PQ/BT.2020nc/limited,
    // mdcv (1000 / 0.005 nits, Display P3 primaries in G,B,R order), clli (1000/400),
    // dvvC (profile 8, level 6, RPU+BL, compat 1), btrt (25 Mbps).
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1;
    hvcc[1] = 2; // Main 10
    hvcc[17] = 0xF8 | 2; // bitDepthLumaMinus8 = 2 -> 10-bit

    let mut colr = Vec::new();
    colr.extend_from_slice(b"nclx");
    colr.extend_from_slice(&9u16.to_be_bytes()); // BT.2020
    colr.extend_from_slice(&16u16.to_be_bytes()); // PQ
    colr.extend_from_slice(&9u16.to_be_bytes()); // BT.2020 NCL
    colr.push(0x00); // limited range

    let mut mdcv = Vec::new();
    for v in [13_250u16, 34_500, 7_500, 3_000, 34_000, 16_000, 15_635, 16_450] {
        mdcv.extend_from_slice(&v.to_be_bytes());
    }
    mdcv.extend_from_slice(&10_000_000u32.to_be_bytes()); // 1000 nits
    mdcv.extend_from_slice(&50u32.to_be_bytes()); // 0.005 nits

    let mut clli = Vec::new();
    clli.extend_from_slice(&1000u16.to_be_bytes());
    clli.extend_from_slice(&400u16.to_be_bytes());

    // DV profile 8 (0b0001000), level 6 (0b000110), rpu=1, el=0, bl=1, compat=1.
    let dvvc = [1u8, 0, 8 << 1, (6 << 3) | 0b101, 1 << 4, 0, 0, 0];

    let mut btrt = Vec::new();
    btrt.extend_from_slice(&0u32.to_be_bytes());
    btrt.extend_from_slice(&40_000_000u32.to_be_bytes());
    btrt.extend_from_slice(&25_000_000u32.to_be_bytes());

    let mut hvc1 = vec![0u8; 78];
    hvc1[24..26].copy_from_slice(&3840u16.to_be_bytes());
    hvc1[26..28].copy_from_slice(&2160u16.to_be_bytes());
    hvc1.extend_from_slice(&mp4_box(b"hvcC", &hvcc));
    hvc1.extend_from_slice(&mp4_box(b"colr", &colr));
    hvc1.extend_from_slice(&mp4_box(b"mdcv", &mdcv));
    hvc1.extend_from_slice(&mp4_box(b"clli", &clli));
    hvc1.extend_from_slice(&mp4_box(b"dvvC", &dvvc));
    hvc1.extend_from_slice(&mp4_box(b"btrt", &btrt));

    let mut vstsd = vec![0u8; 8];
    vstsd[4..8].copy_from_slice(&1u32.to_be_bytes());
    vstsd.extend_from_slice(&mp4_box(b"hvc1", &hvc1));

    let mut stts = vec![0u8; 16];
    stts[4..8].copy_from_slice(&1u32.to_be_bytes());
    stts[8..12].copy_from_slice(&300u32.to_be_bytes());
    stts[12..16].copy_from_slice(&1001u32.to_be_bytes());

    let vstbl = mp4_box(b"stbl", &[mp4_box(b"stsd", &vstsd), mp4_box(b"stts", &stts)].concat());
    let vmdia = mp4_box(
        b"mdia",
        &[build_mdhd_v0(24_000, *b"und"), build_hdlr(b"vide"), mp4_box(b"minf", &vstbl)].concat(),
    );
    let vtrak = mp4_box(b"trak", &[build_tkhd_v0(1, true, 3840, 2160), vmdia].concat());

    // Audio track: AAC-LC, 6ch, 48000 Hz, 384 kbps, 5.1 `chan` box, English, title "Surround".
    let mut dc = Vec::new();
    dc.push(0x40); // MPEG-4 AAC
    dc.extend_from_slice(&[0x15, 0, 0, 0]);
    dc.extend_from_slice(&384_000u32.to_be_bytes());
    dc.extend_from_slice(&384_000u32.to_be_bytes());
    // DecoderSpecificInfo: AOT = 2 (AAC-LC) -> 0b00010_011, 0x90.
    dc.extend_from_slice(&[0x05, 0x02, 0x11, 0xB0]);
    let mut es = vec![0x00, 0x02, 0x00, 0x04, dc.len() as u8];
    es.extend_from_slice(&dc);
    let mut esds = vec![0, 0, 0, 0, 0x03, es.len() as u8];
    esds.extend_from_slice(&es);

    let mut chan = vec![0u8; 16];
    chan[4..8].copy_from_slice(&((121u32 << 16) | 6).to_be_bytes()); // MPEG_5_1_A

    let mut mp4a = vec![0u8; 28];
    mp4a[16..18].copy_from_slice(&6u16.to_be_bytes());
    mp4a[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
    mp4a.extend_from_slice(&mp4_box(b"esds", &esds));
    mp4a.extend_from_slice(&mp4_box(b"chan", &chan));

    let mut astsd = vec![0u8; 8];
    astsd[4..8].copy_from_slice(&1u32.to_be_bytes());
    astsd.extend_from_slice(&mp4_box(b"mp4a", &mp4a));

    let astbl = mp4_box(b"stbl", &mp4_box(b"stsd", &astsd));
    let amdia = mp4_box(
        b"mdia",
        &[build_mdhd_v0(48_000, *b"eng"), build_hdlr(b"soun"), mp4_box(b"minf", &astbl)].concat(),
    );
    let udta = mp4_box(b"udta", &mp4_box(b"name", b"Surround\0"));
    let atrak = mp4_box(b"trak", &[build_tkhd_v0(2, true, 0, 0), amdia, udta].concat());

    let moov = mp4_box(b"moov", &[mvhd, vtrak, atrak].concat());
    [ftyp, moov].concat()
}

#[test]
fn mp4_parses_hdr10_dolby_vision_video_and_aac_audio() {
    let bytes = build_hdr10_dv_mp4();
    let stream = MediaStream::from_bytes(Arc::from(bytes), "video/mp4", "mp4");
    let parsed = read_source_streams(&MediaSource::Stream(stream));
    assert_eq!(parsed.duration, Some(12.5));
    assert_eq!(parsed.video.len(), 1);
    assert_eq!(parsed.audio.len(), 1);

    let v = &parsed.video[0];
    assert_eq!((v.index, v.id), (0, 1));
    assert_eq!(v.codec.as_deref(), Some("hevc"));
    assert_eq!(v.profile.as_deref(), Some("main10"));
    assert_eq!(v.bit_depth, Some(10));
    assert_eq!(v.coded_size, Some((3840, 2160)));
    assert_eq!(v.display_size, Some((3840, 2160)));
    assert_eq!(v.frame_rate, Some(FrameRate::NTSC_23_976));
    assert_eq!(v.bitrate, Some(25_000_000));
    assert_eq!(v.color.primaries, Some(ColorPrimaries::Bt2020));
    assert_eq!(v.color.transfer, Some(ColorTransfer::Pq));
    assert_eq!(v.color.matrix, Some(MatrixCoefficients::Bt2020Ncl));
    assert_eq!(v.color.range, Some(ColorRange::Limited));
    assert_eq!((v.color.primaries_code, v.color.transfer_code, v.color.matrix_code), (Some(9), Some(16), Some(9)));
    assert!(v.color.is_hdr_transfer());

    let md = v.hdr.mastering_display.expect("mdcv present");
    assert_eq!(md.max_luminance_nits, Some(1000.0));
    assert_eq!(md.min_luminance_nits, Some(0.005));
    let p = md.primaries_xy.expect("primaries reordered to R,G,B");
    assert!((p[0][0] - 0.68).abs() < 1e-6 && (p[0][1] - 0.32).abs() < 1e-6);
    assert!((p[1][0] - 0.265).abs() < 1e-6 && (p[1][1] - 0.69).abs() < 1e-6);
    assert!((p[2][0] - 0.15).abs() < 1e-6 && (p[2][1] - 0.06).abs() < 1e-6);
    assert_eq!(
        v.hdr.content_light_level,
        Some(ContentLightLevel { max_cll_nits: Some(1000), max_fall_nits: Some(400) })
    );
    assert_eq!(v.hdr.hdr10_plus, None);
    assert_eq!(
        v.hdr.dolby_vision,
        Some(DolbyVisionInfo {
            profile: 8,
            level: 6,
            rpu_present: true,
            el_present: false,
            bl_present: true,
            bl_signal_compatibility_id: 1,
        })
    );

    let a = &parsed.audio[0];
    assert_eq!(a.id, 2);
    assert_eq!(a.label.as_deref(), Some("Surround"));
    assert_eq!(a.language.as_deref(), Some("eng"));
    assert_eq!(a.codec.as_deref(), Some("aac"));
    assert_eq!(a.profile.as_deref(), Some("lc"));
    assert_eq!(a.channels, Some(6));
    assert_eq!(a.channel_layout.as_deref(), Some("5.1"));
    assert_eq!(a.sample_rate, Some(48_000));
    assert_eq!(a.bitrate, Some(384_000));
    assert!(a.is_default);

    let mut info = MediaInfo::default();
    apply_container_streams(&mut info, &parsed);
    assert_eq!(info.gamut, ColorGamut::DisplayP3);
    assert_eq!(info.natural_size, Some((3840, 2160)));
    assert!(info.has_sound);
    assert_eq!(info.duration, Some(12.5));
    assert!((info.frame_duration.unwrap() - 1001.0 / 24_000.0).abs() < 1e-9);
}

#[test]
fn matroska_parses_colour_mastering_hdr10_plus_dv_and_audio() {
    let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &[]);
    let info = ebml_elem(
        &[0x15, 0x49, 0xA9, 0x66],
        &[
            ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()),
            ebml_elem(&[0x44, 0x89], &5_000.0f64.to_be_bytes()),
        ]
        .concat(),
    );
    let mastering = ebml_elem(
        &[0x55, 0xD0],
        &[
            ebml_elem(&[0x55, 0xD9], &4000.0f64.to_be_bytes()),
            ebml_elem(&[0x55, 0xDA], &0.001f64.to_be_bytes()),
            ebml_elem(&[0x55, 0xD7], &0.3127f64.to_be_bytes()),
            ebml_elem(&[0x55, 0xD8], &0.3290f64.to_be_bytes()),
        ]
        .concat(),
    );
    let colour = ebml_elem(
        &[0x55, 0xB0],
        &[
            ebml_elem(&[0x55, 0xB1], &[9]),
            ebml_elem(&[0x55, 0xB2], &[10]),
            ebml_elem(&[0x55, 0xB9], &[1]),
            ebml_elem(&[0x55, 0xBA], &[18]), // HLG
            ebml_elem(&[0x55, 0xBB], &[9]),
            ebml_elem(&[0x55, 0xBC], &1200u16.to_be_bytes()),
            ebml_elem(&[0x55, 0xBD], &300u16.to_be_bytes()),
            mastering,
        ]
        .concat(),
    );
    let video = ebml_elem(
        &[0xE0],
        &[
            ebml_elem(&[0xB0], &1920u16.to_be_bytes()),
            ebml_elem(&[0xBA], &1080u16.to_be_bytes()),
            colour,
        ]
        .concat(),
    );
    let dv_map = ebml_elem(
        &[0x41, 0xE4],
        &[
            ebml_elem(&[0x41, 0xE7], &0x6476_6343u32.to_be_bytes()),
            ebml_elem(&[0x41, 0xED], &[1, 0, 5 << 1, (7 << 3) | 0b101, 0]),
        ]
        .concat(),
    );
    let h10p_map = ebml_elem(
        &[0x41, 0xE4],
        &[
            ebml_elem(&[0x41, 0xE7], &[4]),
            ebml_elem(&[0x41, 0xED], &[0xB5, 0x00, 0x3C, 0x00, 0x01, 0x04, 0x00]),
        ]
        .concat(),
    );
    let v_entry = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[1]),
            ebml_elem(&[0x83], &[1]),
            ebml_elem(&[0x86], b"V_VP9"),
            ebml_elem(&[0x63, 0xA2], &[1, 1, 2, 3, 1, 10]), // profile 2, 10-bit
            ebml_elem(&[0x23, 0xE3, 0x83], &41_708_333u32.to_be_bytes()),
            video,
            dv_map,
            h10p_map,
        ]
        .concat(),
    );
    let a_entry = ebml_elem(
        &[0xAE],
        &[
            ebml_elem(&[0xD7], &[2]),
            ebml_elem(&[0x83], &[2]),
            ebml_elem(&[0x86], b"A_OPUS"),
            ebml_elem(&[0x22, 0xB5, 0x9D], b"ja"),
            ebml_elem(&[0x53, 0x6E], b"Japanese"),
            ebml_elem(
                &[0xE1],
                &[
                    ebml_elem(&[0xB5], &48_000.0f64.to_be_bytes()),
                    ebml_elem(&[0x9F], &[2]),
                ]
                .concat(),
            ),
        ]
        .concat(),
    );
    let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &[v_entry, a_entry].concat());
    let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[info, tracks].concat());
    let parsed = parse_bytes(&[ebml, seg].concat());

    assert_eq!(parsed.duration, Some(5.0));
    let v = &parsed.video[0];
    assert_eq!(v.codec.as_deref(), Some("vp9"));
    assert_eq!(v.profile.as_deref(), Some("2"));
    assert_eq!(v.bit_depth, Some(10));
    assert_eq!(v.frame_rate, Some(FrameRate::NTSC_23_976));
    assert_eq!(v.color.transfer, Some(ColorTransfer::Hlg));
    assert_eq!(v.hdr.hdr10_plus, Some(true));
    assert_eq!(v.hdr.dolby_vision.map(|d| (d.profile, d.level)), Some((5, 7)));
    assert_eq!(v.hdr.mastering_display.and_then(|m| m.max_luminance_nits), Some(4000.0));
    assert_eq!(v.hdr.mastering_display.and_then(|m| m.min_luminance_nits), Some(0.001));
    assert_eq!(
        v.hdr.content_light_level,
        Some(ContentLightLevel { max_cll_nits: Some(1200), max_fall_nits: Some(300) })
    );

    let a = &parsed.audio[0];
    assert_eq!(a.codec.as_deref(), Some("opus"));
    assert_eq!(a.language.as_deref(), Some("ja"));
    assert_eq!(a.label.as_deref(), Some("Japanese"));
    assert_eq!(a.channels, Some(2));
    assert_eq!(a.sample_rate, Some(48_000));
    assert_eq!(a.channel_layout, None);
}

#[test]
fn unknown_truncated_and_generic_t35_stay_none() {
    assert!(!parse_bytes(b"").has_streams());
    assert!(!parse_bytes(b"not a container").has_streams());
    assert!(!parse_bytes(&build_hdr10_dv_mp4()[..40]).has_streams());
    assert_eq!(parse_mdcv_be(&[0u8; 24]), None);
    assert_eq!(parse_clli_be(&[0u8; 4]), None);
    assert_eq!(parse_dovi_config(&[1, 0, 0]), None);
    assert!(VideoColorInfo::from_cicp(2, 2, 2, None).is_empty());
    assert_eq!(VideoColorInfo::from_cicp(2, 2, 0, None).matrix, Some(MatrixCoefficients::Identity));
    assert!(HdrMetadata::default().is_empty());

    // Generic ITU-T T.35 BlockAdditionMapping without HDR10+ prefix/name must stay `None`.
    let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &[]);
    let t35 = ebml_elem(
        &[0x41, 0xE4],
        &[ebml_elem(&[0x41, 0xE7], &[4]), ebml_elem(&[0x41, 0xED], &[0xB5, 0x00, 0x31])].concat(),
    );
    let entry = ebml_elem(
        &[0xAE],
        &[ebml_elem(&[0xD7], &[1]), ebml_elem(&[0x83], &[1]), t35].concat(),
    );
    let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &entry));
    let parsed = parse_bytes(&[ebml, seg].concat());
    assert_eq!(parsed.video[0].hdr.hdr10_plus, None);
}

#[test]
fn codec_records_layouts_and_gst_helpers() {
    // avcC High 10 with 0 SPS, 0 PPS, chroma=1, bit_depth_luma_minus8=2.
    assert_eq!(
        parse_avcc(&[1, 110, 0, 40, 0xFF, 0xE0, 0, 0xFD, 0xFA]),
        (Some("high10".into()), Some(10))
    );
    assert_eq!(parse_hvcc(&[0u8; 10]), (None, None));
    assert_eq!(parse_av1c(&[0x81, 0x00, 0x40, 0x00]), (Some("main".into()), Some(10)));
    assert_eq!(parse_av1c(&[0x81, 0x40, 0x60, 0x00]), (Some("professional".into()), Some(12)));
    let (vp_p, vp_bd, vp_c) = parse_vpcc(&[1, 0, 0, 0, 2, 40, 0xA1, 9, 16, 9, 0, 0]);
    assert_eq!((vp_p.as_deref(), vp_bd, vp_c.range), (Some("2"), Some(10), Some(ColorRange::Full)));
    assert_eq!(vp_c.transfer, Some(ColorTransfer::Pq));

    assert_eq!(
        video_fourcc_codec(u32::from_be_bytes(*b"apch")),
        (Some("prores".into()), Some("422-hq".into()))
    );
    assert_eq!(audio_fourcc_profile(u32::from_be_bytes(*b"aach")).as_deref(), Some("he-aac"));
    assert_eq!(aac_profile_level_indication(0x29).as_deref(), Some("lc"));
    assert_eq!(channel_layout_from_wave_mask(0x3F).as_deref(), Some("5.1"));
    assert_eq!(channel_layout_from_core_audio_tag(1 << 16, 0x3).as_deref(), Some("stereo"));
    assert_eq!(frame_rate_from_f64(23.976), Some(FrameRate::NTSC_23_976));
    assert_eq!(gst_video_caps_codec("video/x-h265", None).as_deref(), Some("hevc"));

    let pq = parse_gst_colorimetry("bt2100-pq");
    assert_eq!(pq.primaries, Some(ColorPrimaries::Bt2020));
    assert_eq!(pq.transfer, Some(ColorTransfer::Pq));
    assert_eq!(pq.range, Some(ColorRange::Limited));
    let num = parse_gst_colorimetry("1:6:15:11");
    assert_eq!(num.range, Some(ColorRange::Full));
    assert_eq!(num.matrix, Some(MatrixCoefficients::Bt2020Ncl));
    assert_eq!(num.transfer, Some(ColorTransfer::Hlg));
    assert_eq!(num.primaries, Some(ColorPrimaries::DisplayP3));

    let md = parse_gst_mastering_display("34000:16000:13250:34500:7500:3000:15635:16450:10000000:50")
        .expect("valid gst mastering-display-info");
    assert_eq!(md.max_luminance_nits, Some(1000.0));
    assert_eq!(md.min_luminance_nits, Some(0.005));
    assert_eq!(
        parse_gst_content_light_level("800:250"),
        Some(ContentLightLevel { max_cll_nits: Some(800), max_fall_nits: Some(250) })
    );
    assert_eq!(parse_gst_hdr10_plus("hdr10+"), Some(true));
    assert_eq!(parse_gst_hdr10_plus("hdr10"), None);
}

#[test]
fn merge_preserves_backend_ids_and_player_video_streams_wakes() {
    let mut primary = vec![VideoStreamInfo {
        index: 0,
        id: 42,
        codec: Some("hevc".into()),
        ..VideoStreamInfo::default()
    }];
    let fallback = vec![VideoStreamInfo {
        index: 0,
        id: 1,
        codec: Some("h264".into()),
        profile: Some("main10".into()),
        bit_depth: Some(10),
        ..VideoStreamInfo::default()
    }];
    merge_video_streams(&mut primary, &fallback);
    assert_eq!(primary[0].id, 42);
    assert_eq!(primary[0].codec.as_deref(), Some("hevc"));
    assert_eq!(primary[0].profile.as_deref(), Some("main10"));
    assert_eq!(primary[0].bit_depth, Some(10));

    let mut tracks = vec![AudioTrackInfo { id: 7, codec: Some("aac".into()), ..AudioTrackInfo::default() }];
    let fallback_audio = vec![AudioStreamInfo {
        id: 2,
        profile: Some("lc".into()),
        sample_rate: Some(48_000),
        ..AudioStreamInfo::default()
    }];
    merge_audio_tracks(&mut tracks, &fallback_audio);
    assert_eq!((tracks[0].id, tracks[0].profile.as_deref(), tracks[0].sample_rate), (7, Some("lc"), Some(48_000)));

    let player = Player::file("does-not-exist-video-streams.mp4");
    assert!(player.video_streams().is_empty());
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    player.set_waker(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    }));
    let before = wakes.load(Ordering::SeqCst);
    publish(&player.shared, primary.clone(), true);
    assert_eq!(player.video_streams(), primary);
    assert!(wakes.load(Ordering::SeqCst) > before);

    // Re-publishing identical metadata does not wake again.
    let after = wakes.load(Ordering::SeqCst);
    publish(&player.shared, primary, true);
    assert_eq!(wakes.load(Ordering::SeqCst), after);

    // Audio-only players never report video streams.
    let audio = Player::audio("does-not-exist-audio.mp3");
    assert!(audio.video_streams().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_media_info_probe_reads_hdr10_mp4_headers() {
    let path = std::env::temp_dir().join(format!("rune_probe_hdr10_{}.mp4", std::process::id()));
    std::fs::write(&path, build_hdr10_dv_mp4()).expect("write synthetic mp4");
    let res = MediaInfo::probe(path.as_path());
    std::fs::remove_file(&path).ok();
    let info = res.expect("linux probe succeeds from container headers");
    assert_eq!(info.natural_size, Some((3840, 2160)));
    assert_eq!(info.gamut, ColorGamut::DisplayP3);
    assert!(info.has_sound);
    assert_eq!(info.video_streams.len(), 1);
    assert_eq!(info.video_streams[0].color.transfer, Some(ColorTransfer::Pq));
    assert_eq!(info.audio_streams.len(), 1);
    assert_eq!(info.audio_streams[0].sample_rate, Some(48_000));
}
