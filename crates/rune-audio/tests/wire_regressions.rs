#![forbid(unsafe_code)]

use rune_audio::aac::{AacDecoder, AacError};
use rune_audio::flac::parse_stream_info;
use rune_audio::{
    AudioError, AudioFormat, DecodeLimits, EbmlCodec, OggCodec, OggPacketReader, OpusDecoder,
    decode, decode_flac_frame, decode_pcm_packet, decode_trimmed, decode_trimmed_with_limits,
    decode_with_limits, ogg_crc32, probe_info, probe_ogg,
};

const SINE_OPUS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-opus.ogg");
const SILENCE_M4A: &[u8] = include_bytes!("../../rune/tests/fixtures/silence.m4a");
const SINE_VORBIS_OGG: &[u8] = include_bytes!("../../rune/tests/fixtures/sine-vorbis.ogg");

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

fn block_group(flags: u8, body: &[u8], discard_padding_ns: Option<i32>) -> Vec<u8> {
    let mut blk = vec![0x81, 0x00, 0x00, flags];
    blk.extend_from_slice(body);
    let mut bg = ebml_elem(&[0xA1], &blk);
    if let Some(dp) = discard_padding_ns {
        bg.extend_from_slice(&ebml_elem(&[0x75, 0xA2], &dp.to_be_bytes()));
    }
    ebml_elem(&[0xA0], &bg)
}

fn build_ebml(
    codec_id: &[u8],
    codec_private: &[u8],
    sr: f64,
    ch: u8,
    bd: u8,
    blocks: &[u8],
) -> Vec<u8> {
    let mut hdr = Vec::new();
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x86], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF7], &[1]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF2], &[4]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0xF3], &[8]));
    hdr.extend_from_slice(&ebml_elem(&[0x42, 0x82], b"matroska"));

    let info = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
    let mut audio = Vec::new();
    audio.extend_from_slice(&ebml_elem(&[0xB5], &sr.to_be_bytes()));
    audio.extend_from_slice(&ebml_elem(&[0x9F], &[ch]));
    audio.extend_from_slice(&ebml_elem(&[0x62, 0x64], &[bd]));
    let mut track = Vec::new();
    track.extend_from_slice(&ebml_elem(&[0xD7], &[1]));
    track.extend_from_slice(&ebml_elem(&[0x83], &[2]));
    track.extend_from_slice(&ebml_elem(&[0x86], codec_id));
    if !codec_private.is_empty() {
        track.extend_from_slice(&ebml_elem(&[0x63, 0xA2], codec_private));
    }
    track.extend_from_slice(&ebml_elem(&[0xE1], &audio));
    let mut cluster = ebml_elem(&[0xE7], &[0]);
    cluster.extend_from_slice(blocks);

    let mut seg = Vec::new();
    seg.extend_from_slice(&ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info));
    seg.extend_from_slice(&ebml_elem(
        &[0x16, 0x54, 0xAE, 0x6B],
        &ebml_elem(&[0xAE], &track),
    ));
    seg.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));

    let mut file = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &hdr);
    file.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg));
    file
}

fn crc8(data: &[u8]) -> u8 {
    let mut c = 0u8;
    for &b in data {
        c ^= b;
        for _ in 0..8 {
            c = if (c & 0x80) != 0 {
                (c << 1) ^ 0x07
            } else {
                c << 1
            };
        }
    }
    c
}

fn crc16(data: &[u8]) -> u16 {
    let mut c = 0u16;
    for &b in data {
        c ^= u16::from(b) << 8;
        for _ in 0..8 {
            c = if (c & 0x8000) != 0 {
                (c << 1) ^ 0x8005
            } else {
                c << 1
            };
        }
    }
    c
}

fn make_flac_frame_16(coded: u8, channels: u8, value: i16) -> Vec<u8> {
    let mut frame = vec![0xFF, 0xF8, 0x60, (channels - 1) << 4, coded, 15];
    frame.push(crc8(&frame));
    for _ in 0..channels {
        frame.push(0x00);
        frame.extend_from_slice(&value.to_be_bytes());
    }
    frame.extend_from_slice(&crc16(&frame).to_be_bytes());
    frame
}

fn make_streaminfo(sr: u32, ch: u16, bps: u16) -> [u8; 34] {
    let mut out = [0u8; 34];
    out[0..2].copy_from_slice(&16u16.to_be_bytes());
    out[2..4].copy_from_slice(&4096u16.to_be_bytes());
    let packed = ((u64::from(sr) & 0xF_FFFF) << 44)
        | ((u64::from(ch - 1) & 0x07) << 41)
        | ((u64::from(bps - 1) & 0x1F) << 36);
    out[10..18].copy_from_slice(&packed.to_be_bytes());
    out
}

#[test]
fn opus_resets_silk_state_after_celt() {
    let mut reader = OggPacketReader::new(SINE_OPUS_OGG);
    let mut pkts = Vec::new();
    while let Some(pkt) = reader.next_packet().unwrap() {
        pkts.push(pkt.data);
    }
    let audio = &pkts[2..];
    // audio[0] is Hybrid (warms SILK), audio[20] is CELT, audio[10] is SILK.
    let mut warmed = OpusDecoder::new(48_000, 1).unwrap();
    let mut tmp = Vec::new();
    let _n = warmed.decode_packet(&audio[0], &mut tmp).unwrap();
    let _n = warmed.decode_packet(&audio[20], &mut tmp).unwrap();
    let mut out_a = Vec::new();
    let _n = warmed.decode_packet(&audio[10], &mut out_a).unwrap();

    let mut clean = OpusDecoder::new(48_000, 1).unwrap();
    let _n = clean.decode_packet(&audio[20], &mut tmp).unwrap();
    let mut out_b = Vec::new();
    let _n = clean.decode_packet(&audio[10], &mut out_b).unwrap();

    assert_eq!(out_a, out_b);
}

#[test]
fn aac_rejects_implicit_sbr_in_id_fil() {
    let mut dec = AacDecoder::from_asc(&[0x13, 0x88]).unwrap();
    let mut out = Vec::new();
    // ID_FIL (110), count=1 (0001), extension_type=0xD (EXT_SBR_DATA) / 0xE (EXT_SBR_DATA_CRC).
    assert_eq!(
        dec.decode_frame(&[0xC3, 0xA1, 0xC0], &mut out),
        Err(AacError::UnsupportedFormat)
    );
    assert_eq!(
        dec.decode_frame(&[0xC3, 0xC1, 0xC0], &mut out),
        Err(AacError::UnsupportedFormat)
    );
    let adts = [0xFF, 0xF1, 0x5C, 0x40, 0x01, 0x5F, 0xFC, 0xC3, 0xA1, 0xC0];
    assert_eq!(decode(&adts), Err(AudioError::UnsupportedFormat));
}

#[test]
fn opus_scratch_budget_rejected_before_allocation() {
    assert_eq!(OpusDecoder::scratch_bytes(1), 59_296);
    assert_eq!(OpusDecoder::scratch_bytes(2), 77_536);

    let mut reader = OggPacketReader::new(SINE_OPUS_OGG);
    let mut pkts = Vec::new();
    while let Some(pkt) = reader.next_packet().unwrap() {
        pkts.push(pkt.data);
    }
    // Single 20 ms Opus packet (960 frames = 3,840 B PCM); 50,000 B is well above PCM size
    // yet below OpusDecoder::scratch_bytes(1) (59,296 B).
    let mut one_ogg = ogg_page(0x02, 0, 9, 0, &pkts[0]);
    one_ogg.extend_from_slice(&ogg_page(0x00, 0, 9, 1, &pkts[1]));
    one_ogg.extend_from_slice(&ogg_page(0x04, 960, 9, 2, &pkts[2]));

    let below_scratch = DecodeLimits {
        max_bytes: 50_000,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_with_limits(&one_ogg, &below_scratch),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    let exact_ogg = DecodeLimits {
        max_bytes: OpusDecoder::scratch_bytes(1) + 960 * 4,
        ..DecodeLimits::default()
    };
    assert_eq!(
        decode_with_limits(&one_ogg, &exact_ogg)
            .unwrap()
            .frame_count(),
        960
    );

    // EBML keeps pkt_buf (3,840 B) live while growing out (3,840 B), so exact_ogg fails and
    // adding pkt_buf's 3,840 B succeeds.
    let one_ebml = build_ebml(
        b"A_OPUS",
        &pkts[0],
        48_000.0,
        1,
        16,
        &block_group(0x00, &pkts[2], None),
    );
    assert!(matches!(
        decode_with_limits(&one_ebml, &exact_ogg),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    let exact_ebml = DecodeLimits {
        max_bytes: OpusDecoder::scratch_bytes(1) + 960 * 4 * 2,
        ..DecodeLimits::default()
    };
    assert_eq!(
        decode_with_limits(&one_ebml, &exact_ebml)
            .unwrap()
            .frame_count(),
        960
    );
}

#[test]
fn ebml_enforces_raw_max_frames_and_multilace_discard_padding() {
    // 1000 Hz mono 16-bit PCM: 1 frame = 1 ms = 1_000_000 ns.
    let pcm16 = [0u8; 32]; // 16 frames
    let mut blocks = block_group(0x00, &pcm16, Some(16_000_000));
    blocks.extend_from_slice(&block_group(0x00, &pcm16, None));
    let ebml_pcm = build_ebml(b"A_PCM/INT/LIT", &[], 1_000.0, 1, 16, &blocks);
    let cap16 = DecodeLimits {
        max_frames: 16,
        ..DecodeLimits::default()
    };
    assert!(matches!(
        decode_trimmed_with_limits(&ebml_pcm, &cap16),
        Err(AudioError::FramesExceeded {
            frames: 32,
            max: 16
        })
    ));

    // Same check for EBML FLAC (16-frame blocks at 1000 Hz).
    let si = make_streaminfo(1_000, 1, 16);
    let mut cp = b"fLaC\x80\x00\x00\x22".to_vec();
    cp.extend_from_slice(&si);
    let f0 = make_flac_frame_16(0, 1, 16_384);
    let f1 = make_flac_frame_16(1, 1, -16_384);
    let mut fblocks = block_group(0x00, &f0, Some(16_000_000));
    fblocks.extend_from_slice(&block_group(0x00, &f1, None));
    let ebml_flac = build_ebml(b"A_FLAC", &cp, 1_000.0, 1, 16, &fblocks);
    assert!(matches!(
        decode_trimmed_with_limits(&ebml_flac, &cap16),
        Err(AudioError::FramesExceeded {
            frames: 32,
            max: 16
        })
    ));

    // Fixed-laced 2x16-frame PCM block with trailing DiscardPadding = 24 frames (spans both laces).
    let mut laced = vec![1u8]; // count - 1 = 1 -> 2 frames
    for i in 0..32i16 {
        laced.extend_from_slice(&(i * 256).to_le_bytes());
    }
    let trail_file = build_ebml(
        b"A_PCM/INT/LIT",
        &[],
        1_000.0,
        1,
        16,
        &block_group(0x04, &laced, Some(24_000_000)),
    );
    let trail = decode_trimmed(&trail_file).unwrap();
    assert_eq!((trail.audio.frame_count(), trail.trailing_trimmed), (8, 24));
    assert!((trail.audio.samples()[7] - (7.0 * 256.0 / 32_768.0)).abs() < 1e-6);

    // Negative DiscardPadding = -24 frames spans both laces; excess must not leak into next block.
    let mut lead_blocks = block_group(0x04, &laced, Some(-40_000_000));
    let next_blk = 16_384i16.to_le_bytes();
    lead_blocks.extend_from_slice(&block_group(0x00, &next_blk, None));
    let lead_file = build_ebml(b"A_PCM/INT/LIT", &[], 1_000.0, 1, 16, &lead_blocks);
    let lead = decode_trimmed(&lead_file).unwrap();
    assert_eq!((lead.audio.frame_count(), lead.leading_trimmed), (1, 32));
    assert!((lead.audio.samples()[0] - 0.5).abs() < 1e-6);
}

#[test]
fn ogg_opus_nonzero_initial_granule_empty_trim_and_bos_selection() {
    let mut reader = OggPacketReader::new(SINE_OPUS_OGG);
    let mut pkts = Vec::new();
    while let Some(pkt) = reader.next_packet().unwrap() {
        pkts.push(pkt.data);
    }
    // Nonzero initial granule offset (100_000): page 2 ends at 100_960, page 3 (EOS) at 101_500.
    // pre_skip = 312 -> keep = 1_500 - 312 = 1_188, trailing_trimmed = 1_920 - 1_500 = 420.
    let mut shifted = ogg_page(0x02, 0, 5, 0, &pkts[0]);
    shifted.extend_from_slice(&ogg_page(0x00, 0, 5, 1, &pkts[1]));
    shifted.extend_from_slice(&ogg_page(0x00, 100_960, 5, 2, &pkts[2]));
    shifted.extend_from_slice(&ogg_page(0x04, 101_500, 5, 3, &pkts[3]));
    let dec = decode_trimmed(&shifted).unwrap();
    assert_eq!(
        (
            dec.audio.frame_count(),
            dec.leading_trimmed,
            dec.trailing_trimmed
        ),
        (1_188, 312, 420)
    );

    // End granule == pre_skip (312) yields valid empty trimmed audio.
    let mut empty = ogg_page(0x02, 0, 6, 0, &pkts[0]);
    empty.extend_from_slice(&ogg_page(0x00, 0, 6, 1, &pkts[1]));
    empty.extend_from_slice(&ogg_page(0x04, 312, 6, 2, &pkts[2]));
    let dec_empty = decode_trimmed(&empty).unwrap();
    assert_eq!(
        (
            dec_empty.audio.frame_count(),
            dec_empty.leading_trimmed,
            dec_empty.trailing_trimmed
        ),
        (0, 312, 648)
    );

    // Unknown (Skeleton) BOS first, Opus BOS second -> probe_ogg and probe_info both pick Opus.
    let mut skel = ogg_page(0x02, 0, 10, 0, b"fishead\x00\x04\x00");
    skel.extend_from_slice(&ogg_page(0x02, 0, 20, 0, &pkts[0]));
    skel.extend_from_slice(&ogg_page(0x04, 0, 10, 1, b""));
    skel.extend_from_slice(&ogg_page(0x00, 0, 20, 1, &pkts[1]));
    skel.extend_from_slice(&ogg_page(0x04, 960, 20, 2, &pkts[2]));
    let probed = probe_ogg(&skel).unwrap();
    assert_eq!((probed.serial, probed.codec), (20, OggCodec::Opus));
    let info = probe_info(&skel).unwrap();
    assert_eq!(
        (info.format, info.sample_rate, info.channels),
        (AudioFormat::Ogg, 48_000, 1)
    );
    assert_eq!(decode_trimmed(&skel).unwrap().audio.frame_count(), 648);
}

#[test]
fn rejects_unaligned_output_buffers_for_stereo_flac_and_pcm() {
    let si = parse_stream_info(&make_streaminfo(44_100, 2, 16)).unwrap();
    let frame = make_flac_frame_16(0, 2, 16_384);
    let mut odd = vec![0.0f32; 3];
    let mut scratch = Vec::new();
    let lim = DecodeLimits::default();
    assert_eq!(
        decode_flac_frame(&frame, &si, &lim, &mut scratch, &mut odd),
        Err(AudioError::InvalidData)
    );
    assert_eq!(odd.len(), 3);
    assert_eq!(
        decode_pcm_packet(EbmlCodec::PcmIntLit, &[0; 4], 2, Some(16), &lim, &mut odd),
        Err(AudioError::InvalidData)
    );
}

#[test]
fn container_decode_limits_cover_mp4_tables_aac_scratch_and_vorbis_headers() {
    let mp4_atom = |kind: &[u8; 4], body: &[u8]| -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + body.len());
        out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    };
    let mp4_full = |kind: &[u8; 4], body: &[u8]| -> Vec<u8> {
        let mut full = Vec::with_capacity(4 + body.len());
        full.extend_from_slice(&[0; 4]);
        full.extend_from_slice(body);
        mp4_atom(kind, &full)
    };
    let u32_full = |kind: &[u8; 4], vals: &[u32]| -> Vec<u8> {
        let body: Vec<u8> = vals.iter().flat_map(|v| v.to_be_bytes()).collect();
        mp4_full(kind, &body)
    };

    // 1. MP4-FLAC: 1 sample => stsz(4) + stts(8) + stsc(8) + stco(8) = 28 B tables;
    //    16-frame mono FLAC => scratch(128) + out(64) = 192 B.
    let flac_frame = make_flac_frame_16(0, 1, 0);
    let si = make_streaminfo(44_100, 1, 16);
    let mut dfla_body = vec![0x80, 0x00, 0x00, 0x22];
    dfla_body.extend_from_slice(&si);
    let mut entry = vec![0u8; 28];
    entry[6..8].copy_from_slice(&1u16.to_be_bytes());
    entry[16..18].copy_from_slice(&1u16.to_be_bytes());
    entry[18..20].copy_from_slice(&16u16.to_be_bytes());
    entry[24..28].copy_from_slice(&(44_100u32 << 16).to_be_bytes());
    entry.extend_from_slice(&mp4_full(b"dfLa", &dfla_body));
    let mut stsd_body = 1u32.to_be_bytes().to_vec();
    stsd_body.extend_from_slice(&mp4_atom(b"fLaC", &entry));
    let mut stbl = mp4_full(b"stsd", &stsd_body);
    stbl.extend_from_slice(&u32_full(b"stts", &[1, 1, 16]));
    stbl.extend_from_slice(&u32_full(b"stsc", &[1, 1, 1, 1]));
    stbl.extend_from_slice(&u32_full(b"stsz", &[0, 1, flac_frame.len() as u32]));
    stbl.extend_from_slice(&u32_full(b"stco", &[1, 24]));
    let mut hdr_v0 = vec![0u8; 16];
    hdr_v0[8..12].copy_from_slice(&44_100u32.to_be_bytes());
    hdr_v0[12..16].copy_from_slice(&16u32.to_be_bytes());
    let mut hdlr_body = vec![0u8; 12];
    hdlr_body[4..8].copy_from_slice(b"soun");
    let mut mdia = mp4_full(b"mdhd", &hdr_v0);
    mdia.extend_from_slice(&mp4_full(b"hdlr", &hdlr_body));
    mdia.extend_from_slice(&mp4_atom(b"minf", &mp4_atom(b"stbl", &stbl)));
    let mut moov = mp4_full(b"mvhd", &hdr_v0);
    moov.extend_from_slice(&mp4_atom(b"trak", &mp4_atom(b"mdia", &mdia)));
    let mut mp4_flac = mp4_atom(b"ftyp", b"isom\0\0\0\0");
    mp4_flac.extend_from_slice(&mp4_atom(b"mdat", &flac_frame));
    mp4_flac.extend_from_slice(&mp4_atom(b"moov", &moov));

    let lim = |max_bytes| DecodeLimits {
        max_bytes,
        ..DecodeLimits::default()
    };
    assert_eq!(
        decode_with_limits(&mp4_flac, &lim(27)),
        Err(AudioError::MemoryLimitExceeded {
            needed: Some(28),
            max: 27,
        })
    );
    assert!(matches!(
        decode_with_limits(&mp4_flac, &lim(28 + 191)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(decode_with_limits(&mp4_flac, &lim(28 + 192)).unwrap().frame_count(), 16);

    // 2. AAC scratch in ADTS and AAC scratch + table bytes in MP4 (SILENCE_M4A: 23 mono samples).
    let aac_scratch = AacDecoder::scratch_bytes(1);
    let adts_silence = [0xff, 0xf1, 0x50, 0x40, 0x01, 0x7f, 0xfc, 0x01, 0x40, 0x00, 0x07];
    assert!(matches!(
        decode_with_limits(&adts_silence, &lim(aac_scratch - 1)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    assert!(matches!(
        decode_with_limits(&adts_silence, &lim(aac_scratch + 1024 * 4 - 1)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(
        decode_with_limits(&adts_silence, &lim(aac_scratch + 1024 * 4))
            .unwrap()
            .frame_count(),
        1024
    );
    let m4a_pcm = 23 * 1024 * 4;
    let m4a_tables = 2 * 8 + 8 + 23 * 4 + 8;
    assert!(matches!(
        decode_with_limits(SILENCE_M4A, &lim(aac_scratch + m4a_pcm + m4a_tables - 1)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(
        decode_with_limits(SILENCE_M4A, &lim(aac_scratch + m4a_pcm + m4a_tables))
            .unwrap()
            .frame_count(),
        23 * 1024
    );

    // 3. Ogg Vorbis combined ident + comment + setup byte budget (each packet alone fits).
    let mut ident = vec![0u8; 30];
    ident[..7].copy_from_slice(b"\x01vorbis");
    ident[11] = 1;
    ident[12..16].copy_from_slice(&8_000u32.to_le_bytes());
    ident[28] = 0x66;
    ident[29] = 1;
    let comment = vec![0u8; 120];
    let setup = vec![0u8; 120];
    let mut ogg_hdrs = ogg_page(0x02, 0, 7, 0, &ident);
    ogg_hdrs.extend_from_slice(&ogg_page(0x00, 0, 7, 1, &comment));
    ogg_hdrs.extend_from_slice(&ogg_page(0x04, 0, 7, 2, &setup));
    assert_eq!(
        decode_with_limits(&ogg_hdrs, &lim(149)),
        Err(AudioError::MemoryLimitExceeded {
            needed: Some(150),
            max: 149,
        })
    );
    assert_eq!(
        decode_with_limits(&ogg_hdrs, &lim(269)),
        Err(AudioError::MemoryLimitExceeded {
            needed: Some(270),
            max: 269,
        })
    );

    // 4. Ogg and EBML Vorbis reject budgets above headers/PCM yet below decoder scratch.
    assert!(matches!(
        decode_with_limits(SINE_VORBIS_OGG, &lim(20_000)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    let mut r = OggPacketReader::new(SINE_VORBIS_OGG);
    let mut vpkts = Vec::new();
    while let Some(pkt) = r.next_packet().unwrap() {
        vpkts.push(pkt.data);
    }
    let mut cp = vec![2u8, vpkts[0].len() as u8, vpkts[1].len() as u8];
    cp.extend_from_slice(&vpkts[0]);
    cp.extend_from_slice(&vpkts[1]);
    cp.extend_from_slice(&vpkts[2]);
    let mut vblocks = block_group(0x00, &vpkts[3], None);
    vblocks.extend_from_slice(&block_group(0x00, &vpkts[4], None));
    let ebml_vorbis = build_ebml(b"A_VORBIS", &cp, 22_050.0, 2, 16, &vblocks);
    assert!(matches!(
        decode_with_limits(&ebml_vorbis, &lim(20_000)),
        Err(AudioError::MemoryLimitExceeded { .. })
    ));
    assert_eq!(
        decode_with_limits(&ebml_vorbis, &DecodeLimits::default())
            .unwrap()
            .frame_count(),
        1024
    );
}

#[test]
fn skip_corrupt_packets_tolerates_truncated_trailing_adts_frame() {
    let frame = [0xff, 0xf1, 0x50, 0x40, 0x01, 0x7f, 0xfc, 0x01, 0x40, 0x00, 0x07];
    let strict = rune_audio::DecodeOptions::default();
    let tolerant = rune_audio::DecodeOptions {
        skip_corrupt_packets: true,
        ..rune_audio::DecodeOptions::default()
    };

    // 2 complete ADTS frames + truncated trailing frame body or header.
    for tail_len in [2usize, 6, 9] {
        let mut stream = Vec::new();
        stream.extend_from_slice(&frame);
        stream.extend_from_slice(&frame);
        stream.extend_from_slice(&frame[..tail_len]);

        assert_eq!(
            rune_audio::decode_with_options(&stream, &strict),
            Err(AudioError::UnexpectedEof)
        );
        let decoded = rune_audio::decode_with_options(&stream, &tolerant).unwrap();
        assert_eq!(decoded.audio.frame_count(), 2 * 1024);
    }

    // Zero decoded frames followed by truncation still returns UnexpectedEof.
    assert_eq!(
        rune_audio::decode_with_options(&frame[..9], &tolerant),
        Err(AudioError::UnexpectedEof)
    );
}
