#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
use super::AudioTrim;
use super::decode::{CodecChannelOrder, reorder_to_smpte, sanitize_and_clamp_pcm};
use super::trim::{ContainerTrim, apply_container_trim, parse_itunsmpb, parse_mp4_raw_trim};
use super::{AudioClip, AudioClipError};
use std::path::Path;

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()))
}

fn build_wav(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    for (id, payload) in chunks {
        body.extend_from_slice(*id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if !payload.len().is_multiple_of(2) {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn fmt_chunk(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
    let block_align = channels * (bits / 8);
    let byte_rate = rate * u32::from(block_align);
    let mut c = Vec::with_capacity(16);
    c.extend_from_slice(&tag.to_le_bytes());
    c.extend_from_slice(&channels.to_le_bytes());
    c.extend_from_slice(&rate.to_le_bytes());
    c.extend_from_slice(&byte_rate.to_le_bytes());
    c.extend_from_slice(&block_align.to_le_bytes());
    c.extend_from_slice(&bits.to_le_bytes());
    c
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(4 + payload.len());
    inner.extend_from_slice(&[version, 0, 0, 0]);
    inner.extend_from_slice(payload);
    mp4_box(kind, &inner)
}

#[test]
fn pcm_constructors_validate_sanitize_and_slice() {
    let clip = AudioClip::from_pcm_f32(48_000, 2, vec![0.5, f32::NAN, f32::INFINITY, -0.25]).unwrap();
    assert_eq!(clip.sample_rate(), 48_000);
    assert_eq!(clip.channels(), 2);
    assert_eq!(clip.total_frames(), 2);
    assert_eq!(clip.samples(), &[0.5, 0.0, 0.0, -0.25]);
    assert_eq!(clip.frame(1), Some(&[0.0, -0.25][..]));
    assert_eq!(clip.frame(2), None);

    let sliced = clip.slice(1..2).unwrap();
    assert_eq!(sliced.total_frames(), 1);
    assert_eq!(sliced.samples(), &[0.0, -0.25]);
    assert_eq!(sliced.trimmed_leading_frames(), 1);
    assert_eq!(sliced.trimmed_trailing_frames(), 0);
    assert!(matches!(clip.slice(1..1), Err(AudioClipError::InvalidRange(_))));
    assert!(matches!(clip.slice(0..3), Err(AudioClipError::InvalidRange(_))));

    let i16_clip = AudioClip::from_pcm_i16(44_100, 1, &[i16::MIN, 0, 16_384]).unwrap();
    assert_eq!(i16_clip.samples(), &[-1.0, 0.0, 0.5]);

    assert!(matches!(
        AudioClip::from_pcm_f32(4_000, 1, vec![0.0]),
        Err(AudioClipError::InvalidFormat(_))
    ));
    assert!(matches!(
        AudioClip::from_pcm_f32(48_000, 0, vec![0.0]),
        Err(AudioClipError::InvalidFormat(_))
    ));
    assert!(matches!(
        AudioClip::from_pcm_f32(48_000, 2, vec![0.0; 3]),
        Err(AudioClipError::InvalidFormat(_))
    ));
    assert!(matches!(
        AudioClip::from_pcm_f32(48_000, 1, vec![]),
        Err(AudioClipError::InvalidFormat(_))
    ));
}

#[test]
fn wav_decoder_supports_pcm_float_extensible_and_odd_chunks() {
    // 8-bit unsigned PCM
    let wav8 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 8_000, 8)), (b"data", &[0, 128, 192])]);
    let c8 = AudioClip::from_wav_bytes(&wav8).unwrap();
    assert_eq!(c8.samples(), &[-1.0, 0.0, 0.5]);

    // 16-bit PCM with odd-sized JUNK chunk before `data` (tests RIFF even-byte padding)
    let mut data16 = Vec::new();
    for s in [i16::MIN, 0i16, 16_384i16, -16_384i16] {
        data16.extend_from_slice(&s.to_le_bytes());
    }
    let wav16 = build_wav(&[
        (b"fmt ", &fmt_chunk(1, 2, 48_000, 16)),
        (b"JUNK", &[1, 2, 3]),
        (b"data", &data16),
    ]);
    let c16 = AudioClip::from_wav_bytes(&wav16).unwrap();
    assert_eq!((c16.sample_rate(), c16.channels(), c16.total_frames()), (48_000, 2, 2));
    assert_eq!(c16.samples(), &[-1.0, 0.0, 0.5, -0.5]);

    // 24-bit signed PCM (-8388608, 0, +4194304)
    let data24 = [0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40];
    let wav24 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 44_100, 24)), (b"data", &data24)]);
    let c24 = AudioClip::from_wav_bytes(&wav24).unwrap();
    assert_eq!(c24.samples(), &[-1.0, 0.0, 0.5]);

    // 32-bit signed PCM
    let mut data32 = Vec::new();
    for s in [i32::MIN, 0i32, 1 << 30] {
        data32.extend_from_slice(&s.to_le_bytes());
    }
    let wav32 = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 32)), (b"data", &data32)]);
    let c32 = AudioClip::from_wav_bytes(&wav32).unwrap();
    assert_eq!(c32.samples(), &[-1.0, 0.0, 0.5]);

    // 32-bit IEEE float with NaN sanitization and `data` before `fmt `
    let mut data_f32 = Vec::new();
    for s in [0.25f32, f32::NAN, -0.75f32] {
        data_f32.extend_from_slice(&s.to_le_bytes());
    }
    let wav_f32 = build_wav(&[(b"data", &data_f32), (b"fmt ", &fmt_chunk(3, 1, 48_000, 32))]);
    let cf32 = AudioClip::from_wav_bytes(&wav_f32).unwrap();
    assert_eq!(cf32.samples(), &[0.25, 0.0, -0.75]);

    // 64-bit IEEE float
    let mut data_f64 = Vec::new();
    for s in [0.5f64, -0.25f64] {
        data_f64.extend_from_slice(&s.to_le_bytes());
    }
    let wav_f64 = build_wav(&[(b"fmt ", &fmt_chunk(3, 1, 96_000, 64)), (b"data", &data_f64)]);
    let cf64 = AudioClip::from_wav_bytes(&wav_f64).unwrap();
    assert_eq!(cf64.samples(), &[0.5, -0.25]);

    // WAVE_FORMAT_EXTENSIBLE (IEEE float subtype)
    let mut ext = fmt_chunk(0xFFFE, 1, 48_000, 32);
    ext.extend_from_slice(&22u16.to_le_bytes()); // cbSize
    ext.extend_from_slice(&32u16.to_le_bytes()); // validBitsPerSample
    ext.extend_from_slice(&4u32.to_le_bytes()); // channelMask (FC)
    ext.extend_from_slice(&[
        0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b,
        0x71,
    ]);
    let wav_ext = build_wav(&[(b"fmt ", &ext), (b"data", &0.75f32.to_le_bytes())]);
    let cext = AudioClip::from_wav_bytes(&wav_ext).unwrap();
    assert_eq!(cext.samples(), &[0.75]);
}

#[test]
fn wav_decoder_tolerates_truncated_and_streaming_data_chunks() {
    // 16-bit stereo PCM (`block_align = 4`) declaring 3 frames (12 bytes), truncated to 9 bytes
    // (2 complete frames + 1 trailing partial-frame byte).
    let mut data16 = Vec::new();
    for s in [i16::MIN, 0i16, 16_384i16, -16_384i16, 8_192i16, -8_192i16] {
        data16.extend_from_slice(&s.to_le_bytes());
    }
    let mut truncated = build_wav(&[(b"fmt ", &fmt_chunk(1, 2, 48_000, 16)), (b"data", &data16)]);
    truncated.truncate(truncated.len() - 3);
    let clip = AudioClip::from_wav_bytes(&truncated).unwrap();
    assert_eq!((clip.sample_rate(), clip.channels(), clip.total_frames()), (48_000, 2, 2));
    assert_eq!(clip.samples(), &[-1.0, 0.0, 0.5, -0.5]);

    let decoded = AudioClip::decode(truncated).unwrap();
    assert_eq!(decoded.total_frames(), 2);
    assert_eq!(decoded.samples(), &[-1.0, 0.0, 0.5, -0.5]);

    // Streaming WAV writer with `0xFFFF_FFFF` for both outer `RIFF` size and `data` chunk size
    // (also avoids `payload_start + size` overflow on 32-bit targets like `wasm32`).
    let fmt_mono = fmt_chunk(1, 1, 44_100, 16);
    let mut streaming = Vec::new();
    streaming.extend_from_slice(b"RIFF");
    streaming.extend_from_slice(&u32::MAX.to_le_bytes());
    streaming.extend_from_slice(b"WAVE");
    streaming.extend_from_slice(b"fmt ");
    streaming.extend_from_slice(&(fmt_mono.len() as u32).to_le_bytes());
    streaming.extend_from_slice(&fmt_mono);
    streaming.extend_from_slice(b"data");
    streaming.extend_from_slice(&u32::MAX.to_le_bytes());
    streaming.extend_from_slice(&16_384i16.to_le_bytes());
    streaming.extend_from_slice(&(-8_192i16).to_le_bytes());
    streaming.push(0xAA); // partial trailing frame byte ignored
    let stream_clip = AudioClip::from_wav_bytes(&streaming).unwrap();
    assert_eq!(
        (stream_clip.sample_rate(), stream_clip.channels(), stream_clip.total_frames()),
        (44_100, 1, 2)
    );
    assert_eq!(stream_clip.samples(), &[0.5, -0.25]);

    // Unpatched header-only `RIFF` size (`36`) with `0xFFFF_FFFF` `data` length.
    streaming[4..8].copy_from_slice(&36u32.to_le_bytes());
    let unpatched_clip = AudioClip::from_wav_bytes(&streaming).unwrap();
    assert_eq!(unpatched_clip.total_frames(), 2);
    assert_eq!(unpatched_clip.samples(), &[0.5, -0.25]);
}

#[test]
fn wav_decoder_rejects_malformed_inputs() {
    assert!(matches!(AudioClip::from_wav_bytes(b"not wav"), Err(AudioClipError::Decode(_))));
    let no_data = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 16))]);
    assert!(matches!(AudioClip::from_wav_bytes(&no_data), Err(AudioClipError::Decode(_))));
    let empty_data = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 16)), (b"data", &[])]);
    assert!(matches!(AudioClip::from_wav_bytes(&empty_data), Err(AudioClipError::Decode(_))));
    // Truncated `data` chunk with fewer than one complete frame remaining still fails.
    let mut sub_frame = build_wav(&[(b"fmt ", &fmt_chunk(1, 2, 48_000, 16)), (b"data", &[0; 8])]);
    sub_frame.truncate(sub_frame.len() - 5); // 3 bytes left for 4-byte stereo frame
    assert!(matches!(AudioClip::from_wav_bytes(&sub_frame), Err(AudioClipError::Decode(_))));
    // Truncated `fmt ` chunk still fails.
    let mut truncated_fmt = build_wav(&[(b"fmt ", &fmt_chunk(1, 1, 48_000, 16))]);
    truncated_fmt.truncate(truncated_fmt.len() - 4);
    assert!(matches!(AudioClip::from_wav_bytes(&truncated_fmt), Err(AudioClipError::Decode(_))));
    // Truncated non-`data` chunk before `data` still fails.
    let mut truncated_junk = build_wav(&[
        (b"fmt ", &fmt_chunk(1, 1, 48_000, 16)),
        (b"JUNK", &[0; 8]),
    ]);
    truncated_junk.truncate(truncated_junk.len() - 3);
    assert!(matches!(AudioClip::from_wav_bytes(&truncated_junk), Err(AudioClipError::Decode(_))));
    // Truncated `data` before `fmt ` still fails (missing `fmt `).
    let mut data_first = build_wav(&[(b"data", &[0; 8]), (b"fmt ", &fmt_chunk(1, 1, 48_000, 16))]);
    data_first.truncate(20 + 4); // stops mid-`data`, before `fmt `
    assert!(matches!(AudioClip::from_wav_bytes(&data_first), Err(AudioClipError::Decode(_))));
    let unsupported = build_wav(&[(b"fmt ", &fmt_chunk(6, 1, 8_000, 8)), (b"data", &[0; 4])]);
    assert!(matches!(AudioClip::from_wav_bytes(&unsupported), Err(AudioClipError::Unsupported(_))));
}

#[test]
fn itunsmpb_and_mp4_trim_parsing_and_application() {
    let parsed = parse_itunsmpb(
        " 00000000 00000840 000001C0 0000000000001000 00000000 00000000 00000000 00000000",
    )
    .unwrap();
    assert_eq!(parsed, ContainerTrim::ItunSmpb { delay: 0x840, padding: 0x1C0, num_samples: 0x1000 });
    assert_eq!(parse_itunsmpb("00000000 00000000 00000000 00000000"), None);
    assert_eq!(parse_itunsmpb("not hex"), None);

    // Build synthetic MP4 containing a video track (ignored) + sound track with `elst` (2x SBR scaling).
    let mut mvhd_payload = vec![0u8; 16];
    mvhd_payload[8..12].copy_from_slice(&24_000u32.to_be_bytes()); // movie timescale
    let mvhd = full_box(b"mvhd", 0, &mvhd_payload);

    let make_trak = |handler: &[u8; 4], media_ts: u32, seg_dur: u32, media_time: i32| {
        let mut mdhd_p = vec![0u8; 16];
        mdhd_p[8..12].copy_from_slice(&media_ts.to_be_bytes());
        let mut hdlr_p = vec![0u8; 12];
        hdlr_p[4..8].copy_from_slice(handler);
        let mut mdia_p = full_box(b"mdhd", 0, &mdhd_p);
        mdia_p.extend_from_slice(&full_box(b"hdlr", 0, &hdlr_p));

        let mut elst_p = Vec::new();
        elst_p.extend_from_slice(&1u32.to_be_bytes());
        elst_p.extend_from_slice(&seg_dur.to_be_bytes());
        elst_p.extend_from_slice(&media_time.to_be_bytes());
        elst_p.extend_from_slice(&1i16.to_be_bytes());
        elst_p.extend_from_slice(&0i16.to_be_bytes());
        let edts = mp4_box(b"edts", &full_box(b"elst", 0, &elst_p));

        let mut trak_p = edts;
        trak_p.extend_from_slice(&mp4_box(b"mdia", &mdia_p));
        mp4_box(b"trak", &trak_p)
    };

    let mut moov_p = mvhd.clone();
    moov_p.extend_from_slice(&make_trak(b"vide", 90_000, 999, 999));
    moov_p.extend_from_slice(&make_trak(b"soun", 24_000, 12_000, 512));
    let mut mp4 = mp4_box(b"ftyp", b"M4A \0\0\0\0");
    mp4.extend_from_slice(&mp4_box(b"moov", &moov_p));

    let resolved = parse_mp4_raw_trim(&mp4).unwrap().resolve(48_000).unwrap();
    assert_eq!(resolved, ContainerTrim::EditList { delay: 1_024, keep: Some(24_000) });

    // `iTunSMPB` overrides `elst` when both exist.
    let name_box = full_box(b"name", 0, b"iTunSMPB");
    let mut data_p = vec![0u8; 8];
    data_p.extend_from_slice(b" 00000000 00000010 00000008 0000000000000020");
    let mut freeform = name_box;
    freeform.extend_from_slice(&mp4_box(b"data", &data_p));
    let ilst = mp4_box(b"ilst", &mp4_box(b"----", &freeform));
    let udta = mp4_box(b"udta", &full_box(b"meta", 0, &ilst));
    moov_p.extend_from_slice(&udta);
    let mut mp4_itun = mp4_box(b"ftyp", b"M4A \0\0\0\0");
    mp4_itun.extend_from_slice(&mp4_box(b"moov", &moov_p));
    let resolved_itun = parse_mp4_raw_trim(&mp4_itun).unwrap().resolve(48_000).unwrap();
    assert_eq!(
        resolved_itun,
        ContainerTrim::ItunSmpb { delay: 16, padding: 8, num_samples: 32 }
    );

    // Applying trim keeps exact middle samples and ignores bogus trims.
    let mut samples: Vec<f32> = (0..10).map(|i| i as f32).collect();
    let (lead, trail) =
        apply_container_trim(&mut samples, 1, ContainerTrim::ItunSmpb { delay: 2, padding: 3, num_samples: 5 });
    assert_eq!((lead, trail), (2, 3));
    assert_eq!(samples, vec![2.0, 3.0, 4.0, 5.0, 6.0]);

    let mut intact = vec![1.0, 2.0, 3.0];
    assert_eq!(
        apply_container_trim(&mut intact, 1, ContainerTrim::EditList { delay: 10, keep: Some(5) }),
        (0, 0)
    );
    assert_eq!(intact, vec![1.0, 2.0, 3.0]);
}

#[test]
fn decodes_silence_wav_fixture_even_without_default_features() {
    let clip = AudioClip::decode(fixture("silence.wav")).unwrap();
    assert_eq!(clip.sample_rate(), 8_000);
    assert_eq!(clip.channels(), 1);
    assert_eq!(clip.total_frames(), 4_000);
    assert_eq!(clip.trimmed_leading_frames(), 0);
    assert_eq!(clip.trimmed_trailing_frames(), 0);
}

#[cfg(any(feature = "audio-decode", feature = "ogg-audio"))]
#[test]
fn decodes_ogg_and_webm_fixtures_with_auto_and_none_trim() {
    let opus_auto = AudioClip::decode_with_hint(fixture("sine-opus.ogg"), Some("ogg"), AudioTrim::Auto).unwrap();
    assert_eq!((opus_auto.sample_rate(), opus_auto.channels()), (48_000, 1));
    assert_eq!(opus_auto.total_frames(), 24_000);
    assert!(opus_auto.trimmed_leading_frames() > 0);

    let opus_raw = AudioClip::decode_with_hint(fixture("sine-opus.ogg"), Some("ogg"), AudioTrim::None).unwrap();
    assert!(opus_raw.total_frames() > opus_auto.total_frames());
    assert_eq!((opus_raw.trimmed_leading_frames(), opus_raw.trimmed_trailing_frames()), (0, 0));

    let vorbis = AudioClip::decode_with_hint(fixture("sine-vorbis.ogg"), Some("ogg"), AudioTrim::Auto).unwrap();
    assert_eq!((vorbis.sample_rate(), vorbis.channels()), (22_050, 2));
    let dur = vorbis.total_frames() as f64 / f64::from(vorbis.sample_rate());
    assert!((dur - 0.5).abs() < 0.03, "vorbis duration {dur}");

    let webm = AudioClip::decode_with_hint(fixture("sine-opus.webm"), Some("webm"), AudioTrim::Auto).unwrap();
    assert_eq!((webm.sample_rate(), webm.channels()), (48_000, 1));
    let dur_w = webm.total_frames() as f64 / f64::from(webm.sample_rate());
    assert!((dur_w - 0.5).abs() < 0.03, "webm opus duration {dur_w}");
}

#[cfg(feature = "audio-decode")]
#[test]
fn decodes_m4a_fixture_and_trims_elst_priming_delay() {
    let auto = AudioClip::decode_with_hint(fixture("silence.m4a"), Some("m4a"), AudioTrim::Auto).unwrap();
    assert_eq!(auto.sample_rate(), 22_050);
    assert_eq!(auto.total_frames(), 22_050);
    assert_eq!(auto.trimmed_leading_frames(), 1_024);

    let raw = AudioClip::decode_with_hint(fixture("silence.m4a"), Some("m4a"), AudioTrim::None).unwrap();
    assert!(raw.total_frames() > auto.total_frames());
    assert_eq!((raw.trimmed_leading_frames(), raw.trimmed_trailing_frames()), (0, 0));
}

#[cfg(not(any(feature = "audio-decode", feature = "ogg-audio")))]
#[test]
fn non_wav_fails_clearly_when_decoders_disabled() {
    assert!(matches!(
        AudioClip::decode(fixture("sine-opus.ogg")),
        Err(AudioClipError::Unsupported(_))
    ));
}

#[cfg(all(feature = "ogg-audio", not(feature = "audio-decode")))]
#[test]
fn ogg_audio_only_rejects_non_ogg_and_non_ebml() {
    assert!(matches!(
        AudioClip::decode_with_hint(fixture("silence.m4a"), Some("m4a"), AudioTrim::Auto),
        Err(AudioClipError::Unsupported(_))
    ));
}

#[test]
fn reorders_multichannel_vorbis_and_aac_to_smpte() {
    // Vorbis 5.1: [FL, FC, FR, BL, BR, LFE] -> [FL, FR, FC, LFE, BL, BR]
    let mut v51 = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0];
    reorder_to_smpte(&mut v51, 6, CodecChannelOrder::Vorbis);
    assert_eq!(v51, vec![0.0, 2.0, 1.0, 5.0, 3.0, 4.0, 10.0, 12.0, 11.0, 15.0, 13.0, 14.0]);

    // AAC 5.1: [FC, FL, FR, BL, BR, LFE] -> [FL, FR, FC, LFE, BL, BR]
    let mut a51 = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0];
    reorder_to_smpte(&mut a51, 6, CodecChannelOrder::Aac);
    assert_eq!(a51, vec![1.0, 2.0, 0.0, 5.0, 3.0, 4.0, 11.0, 12.0, 10.0, 15.0, 13.0, 14.0]);

    let mut v40 = vec![0.0, 1.0, 2.0, 3.0];
    reorder_to_smpte(&mut v40, 4, CodecChannelOrder::Vorbis);
    assert_eq!(v40, vec![0.0, 1.0, 2.0, 3.0]);

    let mut v71 = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    reorder_to_smpte(&mut v71, 8, CodecChannelOrder::Vorbis);
    assert_eq!(v71, vec![0.0, 2.0, 1.0, 7.0, 5.0, 6.0, 3.0, 4.0]);

    let mut a30 = vec![0.0, 1.0, 2.0];
    reorder_to_smpte(&mut a30, 3, CodecChannelOrder::Aac);
    assert_eq!(a30, vec![1.0, 2.0, 0.0]);

    let mut a71 = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
    reorder_to_smpte(&mut a71, 8, CodecChannelOrder::Aac);
    assert_eq!(a71, vec![1.0, 2.0, 0.0, 7.0, 5.0, 6.0, 3.0, 4.0]);

    let mut stereo = vec![0.25, -0.25];
    reorder_to_smpte(&mut stereo, 2, CodecChannelOrder::Vorbis);
    reorder_to_smpte(&mut stereo, 2, CodecChannelOrder::Aac);
    assert_eq!(stereo, vec![0.25, -0.25]);
}

#[test]
fn sanitizes_and_clamps_decoded_pcm_to_unit_range() {
    let mut pcm =
        vec![-2.5, -1.0, -0.25, 0.0, 0.5, 1.0, 1.75, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    sanitize_and_clamp_pcm(&mut pcm);
    assert_eq!(pcm, vec![-1.0, -1.0, -0.25, 0.0, 0.5, 1.0, 1.0, 0.0, 0.0, 0.0]);
}
