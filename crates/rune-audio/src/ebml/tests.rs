use alloc::vec;

use super::wire::{DEFAULT_SAMPLE_RATE, enter_depth, read_element_id, read_sint};
use super::*;
use crate::{AudioFormat, decode, probe, probe_info};

fn push_vint_size(out: &mut Vec<u8>, size: usize) {
    if size < 0x7F {
        out.push(0x80 | size as u8);
    } else if size < 0x3FFF {
        out.extend_from_slice(&(0x4000 | size as u16).to_be_bytes());
    } else {
        out.extend_from_slice(&(0x0100_0000_0000_0000u64 | size as u64).to_be_bytes());
    }
}

fn elem(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(id.len() + 8 + body.len());
    out.extend_from_slice(id);
    push_vint_size(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

fn ebml_hdr(doc_type: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&elem(&[0x42, 0x86], &[1]));
    body.extend_from_slice(&elem(&[0x42, 0xF7], &[1]));
    body.extend_from_slice(&elem(&[0x42, 0xF2], &[4]));
    body.extend_from_slice(&elem(&[0x42, 0xF3], &[8]));
    body.extend_from_slice(&elem(&[0x42, 0x82], doc_type));
    elem(&EBML_MAGIC, &body)
}

fn block_bytes(track: u8, rel_ts: i16, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(4 + body.len());
    b.push(0x80 | track);
    b.extend_from_slice(&rel_ts.to_be_bytes());
    b.push(flags);
    b.extend_from_slice(body);
    b
}

fn opus_track(num: u8) -> Vec<u8> {
    let mut audio = Vec::new();
    audio.extend_from_slice(&elem(&[0xB5], &48_000.0f64.to_be_bytes()));
    audio.extend_from_slice(&elem(&[0x9F], &[1]));
    audio.extend_from_slice(&elem(&[0x62, 0x64], &[16]));
    let mut t = Vec::new();
    t.extend_from_slice(&elem(&[0xD7], &[num]));
    t.extend_from_slice(&elem(&[0x83], &[2]));
    t.extend_from_slice(&elem(&[0x86], b"A_OPUS"));
    t.extend_from_slice(&elem(
        &[0x63, 0xA2],
        b"OpusHead\x01\x01\x38\x01\x80\xbb\x00\x00\x00\x00\x00",
    ));
    t.extend_from_slice(&elem(&[0x56, 0xAA], &[0x63, 0x2E, 0xA0]));
    t.extend_from_slice(&elem(&[0x56, 0xBB], &80_000_000u32.to_be_bytes()));
    t.extend_from_slice(&elem(&[0xE1], &audio));
    elem(&[0xAE], &t)
}

#[test]
fn demuxes_opus_simple_block_block_group_and_unknown_sizes() {
    let mut info = Vec::new();
    info.extend_from_slice(&elem(&[0x2A, 0xD7, 0xB1], &[0x0F, 0x42, 0x40]));
    info.extend_from_slice(&elem(&[0x44, 0x89], &508.0f64.to_be_bytes()));

    let mut video = Vec::new();
    video.extend_from_slice(&elem(&[0xD7], &[2]));
    video.extend_from_slice(&elem(&[0x83], &[1]));
    video.extend_from_slice(&elem(&[0x86], b"V_VP9"));

    let mut tracks_body = elem(&[0xAE], &video);
    tracks_body.extend_from_slice(&opus_track(1));

    let mut bg = Vec::new();
    bg.extend_from_slice(&elem(&[0xA1], &block_bytes(1, 20, 0x00, b"tail")));
    bg.extend_from_slice(&elem(&[0x9B], &[7]));
    bg.extend_from_slice(&elem(&[0x75, 0xA2], &[0x00, 0xCD, 0xFE, 0x60]));

    let mut c1 = vec![0x1F, 0x43, 0xB6, 0x75, 0xFF];
    c1.extend_from_slice(&elem(&[0xE7], &[100]));
    c1.extend_from_slice(&elem(&[0xA3], &block_bytes(1, 0, 0x80, b"pk0")));
    c1.extend_from_slice(&elem(&[0xA0], &bg));

    let mut c2 = elem(&[0xE7], &200u16.to_be_bytes());
    c2.extend_from_slice(&elem(&[0xA3], &block_bytes(1, -5, 0x81, b"pk2")));

    let mut file = ebml_hdr(b"webm\0");
    file.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    file.extend_from_slice(&elem(&[0x15, 0x49, 0xA9, 0x66], &info));
    file.extend_from_slice(&elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks_body));
    file.extend_from_slice(&c1);
    file.extend_from_slice(&elem(&[0x1F, 0x43, 0xB6, 0x75], &c2));

    assert_eq!(probe(&file), AudioFormat::Ebml);
    assert_eq!(decode(&file), Err(AudioError::UnsupportedFormat));
    let summary = probe_info(&file).unwrap();
    assert_eq!(
        (summary.format, summary.sample_rate, summary.channels),
        (AudioFormat::Ebml, 48_000, 1)
    );

    let mut reader = EbmlReader::new(&file).unwrap();
    assert_eq!(
        (reader.info().doc_type, reader.info().duration_ns),
        ("webm", Some(508_000_000))
    );
    assert_eq!(reader.tracks().len(), 1);
    let tr = reader.tracks()[0];
    assert_eq!(
        (tr.track_number, tr.codec, tr.codec_delay, tr.seek_pre_roll),
        (1, EbmlCodec::Opus, 6_500_000, 80_000_000)
    );
    assert_eq!(
        reader.info().default_track().map(|t| t.track_number),
        Some(1)
    );

    let p0 = reader.next_packet().unwrap().unwrap();
    assert_eq!(
        (p0.data, p0.timestamp, p0.timestamp_ns, p0.keyframe),
        (&b"pk0"[..], Some(100), Some(100_000_000), true)
    );
    let p1 = reader.next_packet().unwrap().unwrap();
    assert_eq!(
        (
            p1.data,
            p1.timestamp,
            p1.duration,
            p1.discard_padding,
            p1.keyframe
        ),
        (&b"tail"[..], Some(120), Some(7), Some(13_500_000), true)
    );
    let p2 = reader.next_packet().unwrap().unwrap();
    assert_eq!(
        (p2.data, p2.timestamp, p2.discardable),
        (&b"pk2"[..], Some(195), true)
    );
    assert_eq!(reader.next_packet(), Ok(None));
}

#[test]
fn vorbis_xiph_fixed_and_ebml_lacing() {
    let mut xiph_255 = vec![0x01, 0xFF, 0x00];
    xiph_255.extend_from_slice(&[0x11; 255]);
    xiph_255.push(0x22);
    let parts = parse_xiph_laced_headers(&xiph_255).unwrap();
    assert_eq!(
        (parts.len(), parts[0].len(), parts[1]),
        (2, 255, &b"\x22"[..])
    );

    let vorbis_priv = [
        2u8, 3, 2, b'a', b'b', b'c', b'd', b'e', b'f', b'g', b'h', b'i',
    ];
    let vh = parse_xiph_laced_headers(&vorbis_priv).unwrap();
    assert_eq!(vh, [&b"abc"[..], &b"de"[..], &b"fghi"[..]]);

    let mut vt = Vec::new();
    vt.extend_from_slice(&elem(&[0xD7], &[1]));
    vt.extend_from_slice(&elem(&[0x83], &[2]));
    vt.extend_from_slice(&elem(&[0x86], b"A_VORBIS"));
    vt.extend_from_slice(&elem(&[0x63, 0xA2], &vorbis_priv));

    let mut cluster = elem(&[0xE7], &[0]);
    cluster.extend_from_slice(&elem(
        &[0xA3],
        &block_bytes(1, 0, 0x02, b"\x02\x02\x01ABCDEF"),
    ));
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(1, 1, 0x04, b"\x02")));
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(1, 2, 0x04, b"\x02112233")));
    cluster.extend_from_slice(&elem(
        &[0xA3],
        &block_bytes(1, 3, 0x06, b"\x02\x84\xC2aaaabbbbbbbcc"),
    ));

    let mut seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &elem(&[0xAE], &vt));
    seg.extend_from_slice(&elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
    let mut file = ebml_hdr(b"matroska");
    file.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));

    let mut reader = EbmlReader::new(&file).unwrap();
    assert_eq!(reader.tracks()[0].codec, EbmlCodec::Vorbis);
    assert_eq!(reader.tracks()[0].sample_rate, DEFAULT_SAMPLE_RATE);
    let mut got = Vec::new();
    while let Some(p) = reader.next_packet().unwrap() {
        got.push(p.data);
    }
    assert_eq!(
        got,
        [
            &b"AB"[..],
            &b"C"[..],
            &b"DEF"[..],
            &b""[..],
            &b""[..],
            &b""[..],
            &b"11"[..],
            &b"22"[..],
            &b"33"[..],
            &b"aaaa"[..],
            &b"bbbbbbb"[..],
            &b"cc"[..],
        ]
    );
}

#[test]
fn rejects_malformed_truncated_and_over_limit_ebml() {
    assert_eq!(probe_ebml(b""), Err(AudioError::UnexpectedEof));
    assert_eq!(probe_ebml(b"OggS"), Err(AudioError::InvalidSignature));
    assert_eq!(
        probe_ebml(&ebml_hdr(b"other")),
        Err(AudioError::UnsupportedFormat)
    );
    assert_eq!(probe_ebml(&ebml_hdr(b"webm")), Err(AudioError::MissingData));
    assert_eq!(enter_depth(MAX_EBML_DEPTH), Err(AudioError::InvalidChunk));
    assert_eq!(read_element_id(&[0x00]), Err(AudioError::InvalidChunk));
    assert_eq!(read_element_id(&[0x08]), Err(AudioError::InvalidChunk));
    assert_eq!(read_element_id(&[0xFF]), Err(AudioError::InvalidChunk));
    assert_eq!(
        parse_xiph_laced_headers(&[]),
        Err(AudioError::UnexpectedEof)
    );
    assert_eq!(
        parse_xiph_laced_headers(&[1, 0xFF, 0xFF]),
        Err(AudioError::UnexpectedEof)
    );
    assert_eq!(
        parse_xiph_laced_headers(&[1, 10, 0, 1]),
        Err(AudioError::UnexpectedEof)
    );
    assert_eq!(read_sint(&[0xFF]), Ok(-1));
    assert_eq!(read_sint(&[]), Ok(0));

    assert_eq!(EbmlCodec::from_id("A_FLAC"), EbmlCodec::Flac);
    assert_eq!(EbmlCodec::from_id("A_PCM/INT/LIT"), EbmlCodec::PcmIntLit);
    assert_eq!(
        EbmlCodec::from_id("A_PCM/FLOAT/IEEE"),
        EbmlCodec::PcmFloatIeee
    );
    assert_eq!(EbmlCodec::from_id("A_AAC"), EbmlCodec::Unknown);

    let mut huge = ebml_hdr(b"webm");
    huge.extend_from_slice(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0x0F, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ]);
    assert_eq!(probe_ebml(&huge), Err(AudioError::UnexpectedEof));

    let seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &opus_track(1));
    let mut valid = ebml_hdr(b"webm");
    valid.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));
    for cut in 0..valid.len() {
        assert!(probe_ebml(&valid[..cut]).is_err());
    }

    // Negative EBML lacing delta (2 + (-5) = -3) and uneven fixed lacing.
    let wrap_with_track = |cluster_body: &[u8]| {
        let mut seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &opus_track(1));
        seg.extend_from_slice(&elem(&[0x1F, 0x43, 0xB6, 0x75], cluster_body));
        let mut out = ebml_hdr(b"webm");
        out.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));
        out
    };
    let bad_file = wrap_with_track(&elem(
        &[0xA3],
        &block_bytes(1, 0, 0x06, b"\x02\x82\xBA12345"),
    ));
    assert_eq!(
        EbmlReader::new(&bad_file).unwrap().next_packet(),
        Err(AudioError::InvalidChunk)
    );

    let uneven_file = wrap_with_track(&elem(&[0xA3], &block_bytes(1, 0, 0x04, b"\x021234")));
    assert_eq!(
        EbmlReader::new(&uneven_file).unwrap().next_packet(),
        Err(AudioError::InvalidChunk)
    );

    let limits = DecodeLimits {
        max_frames: 0,
        ..DecodeLimits::default()
    };
    let ok_file = wrap_with_track(&elem(&[0xA3], &block_bytes(1, 0, 0x00, b"x")));
    assert_eq!(
        EbmlReader::with_limits(&ok_file, limits)
            .unwrap()
            .next_packet(),
        Err(AudioError::FramesExceeded { frames: 1, max: 0 })
    );
}

#[test]
fn skips_non_audio_packets_without_consuming_max_frames() {
    let mut video = Vec::new();
    video.extend_from_slice(&elem(&[0xD7], &[1]));
    video.extend_from_slice(&elem(&[0x83], &[1]));
    video.extend_from_slice(&elem(&[0x86], b"V_VP9"));
    let mut tracks = elem(&[0xAE], &video);
    tracks.extend_from_slice(&opus_track(2));

    let mut cluster = elem(&[0xE7], &[0]);
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(1, 0, 0x80, b"vid0")));
    cluster.extend_from_slice(&elem(
        &[0xA0],
        &elem(&[0xA1], &block_bytes(1, 10, 0x00, b"vid1")),
    ));
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(2, 20, 0x80, b"aud0")));
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(1, 30, 0x80, b"vid2")));
    cluster.extend_from_slice(&elem(&[0xA3], &block_bytes(2, 40, 0x80, b"aud1")));

    let mut seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks);
    seg.extend_from_slice(&elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
    let mut file = ebml_hdr(b"webm");
    file.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));

    let limits = DecodeLimits {
        max_frames: 2,
        ..DecodeLimits::default()
    };
    let mut reader = EbmlReader::with_limits(&file, limits).unwrap();
    let p0 = reader.next_packet().unwrap().unwrap();
    let p1 = reader.next_packet().unwrap().unwrap();
    assert_eq!(
        (p0.track_number, p0.data, p0.timestamp),
        (2, &b"aud0"[..], Some(20))
    );
    assert_eq!(
        (p1.track_number, p1.data, p1.timestamp),
        (2, &b"aud1"[..], Some(40))
    );
    assert_eq!(reader.next_packet(), Ok(None));
}

#[test]
fn clamps_track_capacity_to_max_bytes_budget() {
    let track_size = size_of::<EbmlTrack<'_>>();
    let limits = DecodeLimits {
        max_bytes: 3 * track_size,
        ..DecodeLimits::default()
    };
    let build = |count: u8| {
        let mut tracks = Vec::new();
        for n in 1..=count {
            tracks.extend_from_slice(&opus_track(n));
        }
        let seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &tracks);
        let mut file = ebml_hdr(b"webm");
        file.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));
        file
    };

    let file3 = build(3);
    let info = probe_ebml_with_limits(&file3, &limits).unwrap();
    assert_eq!(info.tracks.len(), 3);
    assert_eq!(info.tracks.capacity(), 3);
    assert!(info.tracks.capacity() * track_size <= limits.max_bytes);
    let file4 = build(4);
    assert_eq!(
        probe_ebml_with_limits(&file4, &limits),
        Err(AudioError::MemoryLimitExceeded {
            needed: Some(4 * track_size),
            max: 3 * track_size,
        })
    );
}

#[test]
fn laced_frame_timestamps_advance_with_duration_or_return_none() {
    let build = |default_dur_ns: Option<u32>, cluster_body: &[u8]| {
        let mut t = Vec::new();
        t.extend_from_slice(&elem(&[0xD7], &[1]));
        t.extend_from_slice(&elem(&[0x83], &[2]));
        t.extend_from_slice(&elem(&[0x86], b"A_OPUS"));
        if let Some(dd) = default_dur_ns {
            t.extend_from_slice(&elem(&[0x23, 0xE3, 0x83], &dd.to_be_bytes()));
        }
        let mut cluster = elem(&[0xE7], &[100]);
        cluster.extend_from_slice(cluster_body);
        let mut seg = elem(&[0x16, 0x54, 0xAE, 0x6B], &elem(&[0xAE], &t));
        seg.extend_from_slice(&elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
        let mut file = ebml_hdr(b"webm");
        file.extend_from_slice(&elem(&[0x18, 0x53, 0x80, 0x67], &seg));
        file
    };
    let collect_ts = |file: &[u8]| {
        let mut r = EbmlReader::new(file).unwrap();
        let mut out = Vec::new();
        while let Some(p) = r.next_packet().unwrap() {
            out.push((p.timestamp, p.timestamp_ns));
        }
        out
    };

    // Known BlockDuration = 60 ticks across 3 fixed-laced frames -> 100, 120, 140.
    let mut bg = elem(&[0xA1], &block_bytes(1, 0, 0x04, b"\x02aabbcc"));
    bg.extend_from_slice(&elem(&[0x9B], &[60]));
    let expected = [
        (Some(100), Some(100_000_000)),
        (Some(120), Some(120_000_000)),
        (Some(140), Some(140_000_000)),
    ];
    assert_eq!(collect_ts(&build(None, &elem(&[0xA0], &bg))), expected);

    // Known DefaultDuration = 20 ms (20_000_000 ns) on SimpleBlock -> 100, 120, 140.
    let sb = elem(&[0xA3], &block_bytes(1, 0, 0x04, b"\x02aabbcc"));
    assert_eq!(collect_ts(&build(Some(20_000_000), &sb)), expected);

    // Unknown or non-divisible duration -> Some(100), None, None.
    let unknown = [(Some(100), Some(100_000_000)), (None, None), (None, None)];
    assert_eq!(collect_ts(&build(None, &sb)), unknown);
    let mut bg_odd = elem(&[0xA1], &block_bytes(1, 0, 0x04, b"\x02aabbcc"));
    bg_odd.extend_from_slice(&elem(&[0x9B], &[61]));
    let bg_odd_elem = elem(&[0xA0], &bg_odd);
    assert_eq!(collect_ts(&build(None, &bg_odd_elem)), unknown);
    assert_eq!(collect_ts(&build(Some(20_000_000), &bg_odd_elem)), unknown);
}
