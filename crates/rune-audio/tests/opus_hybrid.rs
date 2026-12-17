#![forbid(unsafe_code)]

use rune_audio::flac::parse_stream_info;
use rune_audio::{
    AudioError, AudioFormat, DecodeLimits, EbmlCodec, OggPacketReader, OpusDecoder, decode,
    decode_flac_frame, decode_flac_packets, decode_into, decode_pcm_packet, decode_trimmed,
    decode_trimmed_with_limits, decode_with_limits, ogg_crc32, probe, probe_info,
};

const SINE_OPUS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-opus.ogg");
const SINE_OPUS_WEBM: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-opus.webm");
const SINE_VORBIS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-vorbis.ogg");
const SILENCE_M4A: &[u8] = include_bytes!("../../rune/tests/fixtures/silence.m4a");
const RGBW_MP4: &[u8] = include_bytes!("../../rune/tests/fixtures/rgbw.mp4");

fn mid_half_rms(samples: &[f32]) -> f64 {
    let mid = &samples[samples.len() / 4..samples.len() * 3 / 4];
    let energy: f64 = mid.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    (energy / mid.len() as f64).sqrt()
}

fn ogg_packets(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut reader = OggPacketReader::new(bytes);
    let mut out = Vec::new();
    while let Some(pkt) = reader.next_packet().unwrap() {
        out.push(pkt.data);
    }
    out
}

fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if (crc & 0x80) != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn make_streaminfo(sample_rate: u32, channels: u16, bps: u16, total_samples: u64) -> [u8; 34] {
    let mut out = [0u8; 34];
    out[0..2].copy_from_slice(&16u16.to_be_bytes());
    out[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed = ((u64::from(sample_rate) & 0xF_FFFF) << 44)
        | ((u64::from(channels - 1) & 0x07) << 41)
        | ((u64::from(bps - 1) & 0x1F) << 36)
        | (total_samples & 0x0F_FFFF_FFFF);
    out[10..18].copy_from_slice(&packed.to_be_bytes());
    out
}

fn make_const_flac_frame_16(coded_number: u8, value: i16) -> Vec<u8> {
    let mut frame = vec![0xFF, 0xF8, 0x60, 0x00, coded_number, 15];
    frame.push(crc8(&frame));
    frame.push(0x00); // CONSTANT subframe, 0 wasted bits
    frame.extend_from_slice(&value.to_be_bytes());
    let fcrc = crc16(&frame);
    frame.extend_from_slice(&fcrc.to_be_bytes());
    frame
}

fn ogg_page(header_type: u8, granule: u64, serial: u32, seqno: u32, body: &[u8]) -> Vec<u8> {
    assert!(body.len() < 255);
    let mut page = Vec::with_capacity(28 + body.len());
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seqno.to_le_bytes());
    page.extend_from_slice(&[0; 4]);
    page.push(1);
    page.push(body.len() as u8);
    page.extend_from_slice(body);
    let crc = ogg_crc32(&page);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn ebml_elem(id: &[u8], body: &[u8]) -> Vec<u8> {
    assert!(body.len() < 0x3FFF);
    let mut out = Vec::with_capacity(id.len() + 2 + body.len());
    out.extend_from_slice(id);
    if body.len() < 0x7F {
        out.push(0x80 | body.len() as u8);
    } else {
        out.extend_from_slice(&(0x4000 | body.len() as u16).to_be_bytes());
    }
    out.extend_from_slice(body);
    out
}

fn build_ebml_single_track(
    codec_id: &[u8],
    codec_private: &[u8],
    sample_rate: f64,
    channels: u8,
    bit_depth: Option<u8>,
    payload: &[u8],
) -> Vec<u8> {
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x86], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF7], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF2], &[4]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF3], &[8]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"matroska"));

    let info = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
    let mut audio = Vec::new();
    audio.extend_from_slice(&ebml_elem(&[0xB5], &sample_rate.to_be_bytes()));
    audio.extend_from_slice(&ebml_elem(&[0x9F], &[channels]));
    if let Some(bd) = bit_depth {
        audio.extend_from_slice(&ebml_elem(&[0x62, 0x64], &[bd]));
    }
    let mut track = Vec::new();
    track.extend_from_slice(&ebml_elem(&[0xD7], &[1]));
    track.extend_from_slice(&ebml_elem(&[0x83], &[2]));
    track.extend_from_slice(&ebml_elem(&[0x86], codec_id));
    if !codec_private.is_empty() {
        track.extend_from_slice(&ebml_elem(&[0x63, 0xA2], codec_private));
    }
    track.extend_from_slice(&ebml_elem(&[0xE1], &audio));
    let tracks = ebml_elem(&[0xAE], &track);

    let mut block = vec![0x81, 0x00, 0x00, 0x80];
    block.extend_from_slice(payload);
    let mut cluster = ebml_elem(&[0xE7], &[0]);
    cluster.extend_from_slice(&ebml_elem(&[0xA3], &block));

    let mut seg = Vec::new();
    seg.extend_from_slice(&ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info));
    seg.extend_from_slice(&ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks));
    seg.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));

    let mut file = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &hdr);
    file.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg));
    file
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut body = vec![0u8; 4 + payload.len()];
    body[4..].copy_from_slice(payload);
    mp4_box(kind, &body)
}

fn build_single_sample_mp4(
    entry_kind: &[u8; 4],
    entry_child: &[u8],
    sample_rate: u32,
    channels: u16,
    sample: &[u8],
) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"M4A \x00\x00\x00\x00isom");
    let mut mvhd_p = vec![0u8; 16];
    mvhd_p[8..12].copy_from_slice(&sample_rate.to_be_bytes());
    mvhd_p[12..16].copy_from_slice(&16u32.to_be_bytes());
    let mut mdhd_p = vec![0u8; 16];
    mdhd_p[8..12].copy_from_slice(&sample_rate.to_be_bytes());
    mdhd_p[12..16].copy_from_slice(&16u32.to_be_bytes());
    let mut hdlr_p = vec![0u8; 20];
    hdlr_p[4..8].copy_from_slice(b"soun");

    let mut ase = vec![0u8; 28];
    ase[6..8].copy_from_slice(&1u16.to_be_bytes());
    ase[16..18].copy_from_slice(&channels.to_be_bytes());
    ase[18..20].copy_from_slice(&16u16.to_be_bytes());
    ase[24..28].copy_from_slice(&(sample_rate << 16).to_be_bytes());
    ase.extend_from_slice(entry_child);
    let mut stsd_p = 1u32.to_be_bytes().to_vec();
    stsd_p.extend_from_slice(&mp4_box(entry_kind, &ase));

    let mut stts_p = 1u32.to_be_bytes().to_vec();
    stts_p.extend_from_slice(&1u32.to_be_bytes());
    stts_p.extend_from_slice(&16u32.to_be_bytes());
    let mut stsc_p = 1u32.to_be_bytes().to_vec();
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    stsc_p.extend_from_slice(&1u32.to_be_bytes());
    let mut stsz_p = (sample.len() as u32).to_be_bytes().to_vec();
    stsz_p.extend_from_slice(&1u32.to_be_bytes());

    let build_with_offset = |offset: u32| {
        let mut stco_p = 1u32.to_be_bytes().to_vec();
        stco_p.extend_from_slice(&offset.to_be_bytes());
        let mut stbl_p = Vec::new();
        stbl_p.extend_from_slice(&full_box(b"stsd", &stsd_p));
        stbl_p.extend_from_slice(&full_box(b"stts", &stts_p));
        stbl_p.extend_from_slice(&full_box(b"stsc", &stsc_p));
        stbl_p.extend_from_slice(&full_box(b"stsz", &stsz_p));
        stbl_p.extend_from_slice(&full_box(b"stco", &stco_p));
        let minf = mp4_box(b"minf", &mp4_box(b"stbl", &stbl_p));
        let mut mdia_p = full_box(b"mdhd", &mdhd_p);
        mdia_p.extend_from_slice(&full_box(b"hdlr", &hdlr_p));
        mdia_p.extend_from_slice(&minf);
        let mut moov_p = full_box(b"mvhd", &mvhd_p);
        moov_p.extend_from_slice(&mp4_box(b"trak", &mp4_box(b"mdia", &mdia_p)));
        let moov = mp4_box(b"moov", &moov_p);
        let mdat = mp4_box(b"mdat", sample);
        let mut file = Vec::with_capacity(ftyp.len() + moov.len() + mdat.len());
        file.extend_from_slice(&ftyp);
        file.extend_from_slice(&moov);
        let data_off = (file.len() + 8) as u32;
        file.extend_from_slice(&mdat);
        (file, data_off)
    };
    let (_, data_off) = build_with_offset(0);
    build_with_offset(data_off).0
}

#[test]
fn decodes_sine_opus_ogg_and_webm_fixtures_identically() {
    assert_eq!(SINE_OPUS_OGG.len(), 1_411);
    assert_eq!(SINE_OPUS_WEBM.len(), 1_886);
    assert_eq!(probe(SINE_OPUS_OGG), AudioFormat::Ogg);
    assert_eq!(probe(SINE_OPUS_WEBM), AudioFormat::Ebml);

    let ogg_info = probe_info(SINE_OPUS_OGG).unwrap();
    assert_eq!(
        (ogg_info.format, ogg_info.sample_rate, ogg_info.channels),
        (AudioFormat::Ogg, 48_000, 1)
    );
    let webm_info = probe_info(SINE_OPUS_WEBM).unwrap();
    assert_eq!(
        (webm_info.format, webm_info.sample_rate, webm_info.channels),
        (AudioFormat::Ebml, 48_000, 1)
    );

    let ogg_raw = decode(SINE_OPUS_OGG).unwrap();
    assert_eq!(
        (
            ogg_raw.sample_rate(),
            ogg_raw.channels(),
            ogg_raw.frame_count()
        ),
        (48_000, 1, 24_960)
    );
    assert!(ogg_raw.samples().iter().all(|s| s.is_finite()));

    let ogg_trim = decode_trimmed(SINE_OPUS_OGG).unwrap();
    assert_eq!(
        (
            ogg_trim.audio.frame_count(),
            ogg_trim.leading_trimmed,
            ogg_trim.trailing_trimmed
        ),
        (24_000, 312, 648)
    );
    assert_eq!(ogg_trim.audio.samples(), &ogg_raw.samples()[312..24_312]);
    let rms_ogg = mid_half_rms(ogg_trim.audio.samples());
    assert!(
        (0.05..0.6).contains(&rms_ogg),
        "sine-opus.ogg rms {rms_ogg}"
    );

    let webm_raw = decode(SINE_OPUS_WEBM).unwrap();
    assert_eq!(webm_raw.frame_count(), 24_960);
    assert_eq!(webm_raw.samples(), ogg_raw.samples());

    let webm_trim = decode_trimmed(SINE_OPUS_WEBM).unwrap();
    assert_eq!(
        (
            webm_trim.audio.frame_count(),
            webm_trim.leading_trimmed,
            webm_trim.trailing_trimmed
        ),
        (24_000, 312, 648)
    );
    assert_eq!(webm_trim.audio.samples(), ogg_trim.audio.samples());
}

#[test]
fn decodes_sine_vorbis_and_silence_m4a_and_rejects_rgbw() {
    assert_eq!(SINE_VORBIS_OGG.len(), 4_422);
    assert_eq!(SILENCE_M4A.len(), 1_005);
    assert_eq!(RGBW_MP4.len(), 1_618);

    let v_raw = decode(SINE_VORBIS_OGG).unwrap();
    assert_eq!(
        (v_raw.sample_rate(), v_raw.channels(), v_raw.frame_count()),
        (22_050, 2, 11_264)
    );
    let v_trim = decode_trimmed(SINE_VORBIS_OGG).unwrap();
    assert_eq!(
        (
            v_trim.audio.frame_count(),
            v_trim.leading_trimmed,
            v_trim.trailing_trimmed
        ),
        (11_072, 0, 192)
    );
    assert_eq!(v_trim.audio.samples(), &v_raw.samples()[..11_072 * 2]);
    let rms_v = mid_half_rms(v_trim.audio.samples());
    assert!((0.05..0.6).contains(&rms_v), "sine-vorbis.ogg rms {rms_v}");

    let m_info = probe_info(SILENCE_M4A).unwrap();
    assert_eq!(
        (m_info.format, m_info.sample_rate, m_info.channels),
        (AudioFormat::Mp4, 22_050, 1)
    );
    let m_raw = decode(SILENCE_M4A).unwrap();
    assert_eq!(m_raw.frame_count(), 23_552);
    let m_trim = decode_trimmed(SILENCE_M4A).unwrap();
    assert_eq!(
        (
            m_trim.audio.frame_count(),
            m_trim.leading_trimmed,
            m_trim.trailing_trimmed
        ),
        (22_050, 1_024, 478)
    );
    assert!(m_trim.audio.samples().iter().all(|&s| s == 0.0));

    assert_eq!(probe(RGBW_MP4), AudioFormat::Mp4);
    assert_eq!(probe_info(RGBW_MP4), Err(AudioError::MissingData));
    assert_eq!(decode(RGBW_MP4), Err(AudioError::MissingData));
}

#[test]
fn opus_decoder_headers_gain_multiframe_plc_and_transitions() {
    assert_eq!(
        OpusDecoder::new(44_100, 1).unwrap_err(),
        AudioError::UnsupportedFormat
    );
    assert_eq!(
        OpusDecoder::new(48_000, 0).unwrap_err(),
        AudioError::InvalidHeader
    );
    assert_eq!(
        OpusDecoder::new(48_000, 3).unwrap_err(),
        AudioError::UnsupportedFormat
    );

    // Big-endian dOps vs little-endian OpusHead.
    let dops = [0u8, 2, 0x01, 0x38, 0x00, 0x00, 0xBB, 0x80, 0x06, 0x00, 0];
    let dops_dec = OpusDecoder::from_dops(&dops).unwrap();
    assert_eq!(
        (
            dops_dec.sample_rate(),
            dops_dec.channels(),
            dops_dec.pre_skip()
        ),
        (48_000, 2, 312)
    );
    assert!((dops_dec.output_gain() - 1.995_262_3).abs() < 1e-4);

    let bad_ver = [1u8, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        OpusDecoder::from_dops(&bad_ver).unwrap_err(),
        AudioError::UnsupportedFormat
    );
    let mut fam1 = vec![0u8, 6, 0, 0, 0, 0, 0, 0, 0, 0, 1, 4, 2];
    fam1.extend_from_slice(&[0, 1, 2, 3, 4, 5]);
    assert_eq!(
        OpusDecoder::from_dops(&fam1).unwrap_err(),
        AudioError::UnsupportedFormat
    );

    let pkts = ogg_packets(SINE_OPUS_OGG);
    let audio = &pkts[2..];
    assert_eq!(audio[0][0], 0x78);

    // Fresh decoder PLC yields exact zeros.
    let mut fresh = OpusDecoder::new(48_000, 1).unwrap();
    let mut plc_out = Vec::new();
    assert_eq!(fresh.decode_packet(&[], &mut plc_out).unwrap(), 960);
    assert!(plc_out.iter().all(|&s| s == 0.0));
    assert_eq!(fresh.decode_plc(120, &mut plc_out).unwrap(), 120);
    assert_eq!(fresh.decode_plc(480, &mut plc_out).unwrap(), 480);
    assert_eq!(
        fresh.decode_plc(300, &mut plc_out).unwrap_err(),
        AudioError::InvalidHeader
    );

    // Output gain (+6 dB), pre_skip, and deterministic reset.
    let mut ref_dec = OpusDecoder::from_opus_head(&pkts[0]).unwrap();
    let mut ref_pcm = Vec::new();
    for pkt in audio {
        let _n = ref_dec.decode_packet(pkt, &mut ref_pcm).unwrap();
    }
    ref_dec.reset();
    let mut skip_pcm = Vec::new();
    let mut total_skipped = 0usize;
    for pkt in audio {
        let (_, skipped) = ref_dec.decode_packet_with_skip(pkt, &mut skip_pcm).unwrap();
        total_skipped += skipped;
    }
    assert_eq!(total_skipped, 312);
    assert_eq!(skip_pcm, &ref_pcm[312..]);

    let mut gain_dec = OpusDecoder::new(48_000, 1).unwrap();
    gain_dec.set_output_gain_db_q8(1_536); // +6 dB
    let mut gain_pcm = Vec::new();
    assert_eq!(
        gain_dec.decode_packet(&audio[0], &mut gain_pcm).unwrap(),
        960
    );
    let expected_gain = gain_dec.output_gain();
    for (&g, &r) in gain_pcm.iter().zip(&ref_pcm[..960]) {
        assert!((g - r * expected_gain).abs() < 1e-5);
    }

    // Multi-frame packets: code 2 (VBR 2), code 1 (CBR 2), and code 3 (VBR 3).
    let mut code2 = vec![0x7A, (audio[0].len() - 1) as u8];
    code2.extend_from_slice(&audio[0][1..]);
    code2.extend_from_slice(&audio[1][1..]);
    let mut d2 = OpusDecoder::new(48_000, 1).unwrap();
    let mut o2 = Vec::new();
    assert_eq!(d2.decode_packet(&code2, &mut o2).unwrap(), 1_920);
    assert_eq!(o2, &ref_pcm[..1_920]);

    let mut code3 = vec![
        0x7B,
        0x83,
        (audio[0].len() - 1) as u8,
        (audio[1].len() - 1) as u8,
    ];
    code3.extend_from_slice(&audio[0][1..]);
    code3.extend_from_slice(&audio[1][1..]);
    code3.extend_from_slice(&audio[2][1..]);
    let mut d3 = OpusDecoder::new(48_000, 1).unwrap();
    let mut o3 = Vec::new();
    assert_eq!(d3.decode_packet(&code3, &mut o3).unwrap(), 2_880);
    assert_eq!(o3, &ref_pcm[..2_880]);

    let mut code1 = vec![0x99];
    code1.extend_from_slice(&audio[20][1..]);
    code1.extend_from_slice(&audio[21][1..]);
    let mut d1_seq = OpusDecoder::new(48_000, 1).unwrap();
    let mut o1_seq = Vec::new();
    d1_seq.decode_packet(&audio[20], &mut o1_seq).unwrap();
    d1_seq.decode_packet(&audio[21], &mut o1_seq).unwrap();
    let mut d1_pack = OpusDecoder::new(48_000, 1).unwrap();
    let mut o1_pack = Vec::new();
    assert_eq!(d1_pack.decode_packet(&code1, &mut o1_pack).unwrap(), 1_920);
    assert_eq!(o1_pack, o1_seq);

    // 1-byte DTX, 0-byte PLC, and reverse CELT -> Hybrid transition stay finite.
    let mut td = OpusDecoder::new(48_000, 1).unwrap();
    let mut tout = Vec::new();
    assert_eq!(td.decode_packet(&audio[20], &mut tout).unwrap(), 960);
    assert_eq!(td.decode_packet(&[0x78], &mut tout).unwrap(), 960);
    assert_eq!(td.decode_packet(&[], &mut tout).unwrap(), 960);
    assert_eq!(td.decode_packet(&audio[0], &mut tout).unwrap(), 960);
    assert!(tout.iter().all(|s| s.is_finite()));
}

#[test]
fn enforces_decode_limits_across_containers() {
    for fixture in [SINE_OPUS_OGG, SINE_OPUS_WEBM, SINE_VORBIS_OGG, SILENCE_M4A] {
        let low_frames = DecodeLimits {
            max_frames: 100,
            ..DecodeLimits::default()
        };
        assert!(matches!(
            decode_with_limits(fixture, &low_frames),
            Err(AudioError::FramesExceeded { .. })
        ));

        let low_rate = DecodeLimits {
            max_sample_rate: 16_000,
            ..DecodeLimits::default()
        };
        assert!(matches!(
            decode_with_limits(fixture, &low_rate),
            Err(AudioError::SampleRateExceeded { .. })
        ));

        let low_bytes = DecodeLimits {
            max_bytes: 64,
            ..DecodeLimits::default()
        };
        assert!(matches!(
            decode_trimmed_with_limits(fixture, &low_bytes),
            Err(AudioError::MemoryLimitExceeded { .. })
        ));
    }
    let mono_only = DecodeLimits {
        max_channels: 1,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_with_limits(SINE_VORBIS_OGG, &mono_only),
        Err(AudioError::ChannelsExceeded {
            channels: 2,
            max: 1
        })
    ));
}

#[test]
fn decodes_flac_packets_adts_ebml_pcm_and_rejects_alac() {
    let si_bytes = make_streaminfo(44_100, 1, 16, 16);
    let si = parse_stream_info(&si_bytes).unwrap();
    let f0 = make_const_flac_frame_16(0, 16_384);
    let f1 = make_const_flac_frame_16(1, -16_384);

    let mut out = Vec::new();
    let mut scratch = Vec::new();
    assert_eq!(
        decode_flac_frame(&f0, &si, &DecodeLimits::default(), &mut scratch, &mut out).unwrap(),
        16
    );
    assert!(out.iter().all(|&s| (s - 0.5).abs() < 1e-6));
    let total = decode_flac_packets(
        [f0.as_slice(), f1.as_slice()],
        &si,
        &DecodeLimits::default(),
        &mut out,
    )
    .unwrap();
    assert_eq!(total, 32);
    assert!((out[0] - 0.5).abs() < 1e-6 && (out[16] + 0.5).abs() < 1e-6);

    // Ogg-FLAC
    let mut bos = b"\x7fFLAC\x01\x00\x00\x01fLaC\x00\x00\x00\x22".to_vec();
    bos.extend_from_slice(&si_bytes);
    let mut oflac = ogg_page(0x02, 0, 7, 0, &bos);
    oflac.extend_from_slice(&ogg_page(0x00, 0, 7, 1, &[0x84, 0, 0, 1, 0]));
    oflac.extend_from_slice(&ogg_page(0x04, 16, 7, 2, &f0));
    let dec_oflac = decode(&oflac).unwrap();
    assert_eq!(
        (
            dec_oflac.sample_rate(),
            dec_oflac.channels(),
            dec_oflac.frame_count()
        ),
        (44_100, 1, 16)
    );
    assert!((dec_oflac.samples()[0] - 0.5).abs() < 1e-6);

    // EBML A_FLAC
    let mut cp = b"fLaC\x80\x00\x00\x22".to_vec();
    cp.extend_from_slice(&si_bytes);
    let ebml_flac = build_ebml_single_track(b"A_FLAC", &cp, 44_100.0, 1, Some(16), &f0);
    assert_eq!(decode(&ebml_flac).unwrap().samples(), dec_oflac.samples());

    // MP4 fLaC/dfLa
    let mut dfla_p = vec![0x80, 0, 0, 34];
    dfla_p.extend_from_slice(&si_bytes);
    let mp4_flac = build_single_sample_mp4(b"fLaC", &full_box(b"dfLa", &dfla_p), 44_100, 1, &f0);
    assert_eq!(decode(&mp4_flac).unwrap().samples(), dec_oflac.samples());

    // MP4 ALAC returns UnsupportedFormat for native fallback.
    let mp4_alac =
        build_single_sample_mp4(b"alac", &full_box(b"alac", &[0u8; 24]), 44_100, 2, &[0; 4]);
    assert_eq!(probe_info(&mp4_alac), Err(AudioError::UnsupportedFormat));
    assert_eq!(decode(&mp4_alac), Err(AudioError::UnsupportedFormat));

    // ADTS AAC-LC wrapping silence.m4a frame 0 (19 bytes + 7-byte header = 26 bytes).
    let mut adts = vec![0xFF, 0xF1, 0x5C, 0x40, 0x03, 0x5F, 0xFC];
    adts.extend_from_slice(&SILENCE_M4A[898..917]);
    assert_eq!(probe(&adts), AudioFormat::Aac);
    let a_info = probe_info(&adts).unwrap();
    assert_eq!((a_info.sample_rate, a_info.channels), (22_050, 1));
    let mut a_buf = vec![1.0; 4];
    let a_dec = decode_into(&adts, &DecodeLimits::default(), &mut a_buf).unwrap();
    assert_eq!((a_dec.total_frames, a_buf.len()), (Some(1_024), 1_024));
    assert!(a_buf.iter().all(|&s| s == 0.0));

    // EBML PCM int (8/16/24/32) and IEEE float (32/64, incl. non-finite & clamp).
    let lim = DecodeLimits::default();
    let mut p = Vec::new();
    assert_eq!(
        decode_pcm_packet(
            EbmlCodec::PcmIntLit,
            &[0, 128, 192],
            1,
            Some(8),
            &lim,
            &mut p
        )
        .unwrap(),
        3
    );
    assert_eq!(p, [-1.0, 0.0, 0.5]);
    p.clear();
    let mut b16 = Vec::new();
    for v in [i16::MIN, 0, 16_384] {
        b16.extend_from_slice(&v.to_le_bytes());
    }
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmIntLit, &b16, 1, Some(16), &lim, &mut p).unwrap(),
        3
    );
    assert_eq!(p, [-1.0, 0.0, 0.5]);
    p.clear();
    let b24 = [0x00, 0x00, 0x80, 0x00, 0x00, 0x40];
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmIntLit, &b24, 2, Some(24), &lim, &mut p).unwrap(),
        1
    );
    assert_eq!(p, [-1.0, 0.5]);
    p.clear();
    let mut b32 = i32::MIN.to_le_bytes().to_vec();
    b32.extend_from_slice(&(1i32 << 30).to_le_bytes());
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmIntLit, &b32, 1, Some(32), &lim, &mut p).unwrap(),
        2
    );
    assert_eq!(p, [-1.0, 0.5]);
    p.clear();
    let mut bf32 = 2.5f32.to_le_bytes().to_vec();
    bf32.extend_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmFloatIeee, &bf32, 1, Some(32), &lim, &mut p).unwrap(),
        2
    );
    assert_eq!(p, [1.0, 0.0]);
    p.clear();
    let mut bf64 = (-2.0f64).to_le_bytes().to_vec();
    bf64.extend_from_slice(&f64::INFINITY.to_le_bytes());
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmFloatIeee, &bf64, 1, Some(64), &lim, &mut p).unwrap(),
        2
    );
    assert_eq!(p, [-1.0, 0.0]);
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmIntLit, &[0], 1, Some(12), &lim, &mut p),
        Err(AudioError::UnsupportedFormat)
    );

    let ebml_pcm = build_ebml_single_track(b"A_PCM/INT/LIT", &[], 8_000.0, 1, Some(16), &b16);
    assert_eq!(decode(&ebml_pcm).unwrap().samples(), &[-1.0, 0.0, 0.5]);
}
