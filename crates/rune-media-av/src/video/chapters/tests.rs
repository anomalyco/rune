use super::{Chapter, normalize, parse_bytes, read_source_chapters};
use crate::video::{MediaInfo, MediaSource, MediaStream, Player};
use std::sync::Arc;

fn mp4_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    out.extend_from_slice(fourcc);
    out.extend_from_slice(payload);
    out
}

fn mp4_full_box(fourcc: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(4 + payload.len());
    body.push(version);
    body.extend_from_slice(&[0, 0, 0]);
    body.extend_from_slice(payload);
    mp4_box(fourcc, &body)
}

fn build_chpl_mp4(version: u8, entries: &[(u64, &str)]) -> Vec<u8> {
    let mut chpl = Vec::new();
    if version == 0 {
        chpl.push(entries.len() as u8);
    } else {
        chpl.push(0); // reserved
        chpl.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    }
    for &(ts_100ns, title) in entries {
        chpl.extend_from_slice(&ts_100ns.to_be_bytes());
        chpl.push(title.len() as u8);
        chpl.extend_from_slice(title.as_bytes());
    }
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isom");
    let udta = mp4_box(b"udta", &mp4_full_box(b"chpl", version, &chpl));
    let moov = mp4_box(b"moov", &udta);
    [ftyp, moov].concat()
}

fn build_qt_chapter_mp4(entries: &[(u32, &[u8])], timescale: u32) -> Vec<u8> {
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isom");
    let mut mdat_payload = Vec::new();
    let mut sizes = Vec::new();
    for &(_, text) in entries {
        let mut sample = Vec::new();
        sample.extend_from_slice(&(text.len() as u16).to_be_bytes());
        sample.extend_from_slice(text);
        sizes.push(sample.len() as u32);
        mdat_payload.extend_from_slice(&sample);
    }
    let mdat_data_offset = (ftyp.len() + 8) as u32;
    let mdat = mp4_box(b"mdat", &mdat_payload);

    let mut tkhd1 = vec![0u8; 16];
    tkhd1[8..12].copy_from_slice(&1u32.to_be_bytes());
    let tref = mp4_box(b"tref", &mp4_box(b"chap", &2u32.to_be_bytes()));
    let trak1 = mp4_box(b"trak", &[mp4_full_box(b"tkhd", 0, &tkhd1), tref].concat());

    let mut tkhd2 = vec![0u8; 16];
    tkhd2[8..12].copy_from_slice(&2u32.to_be_bytes());
    let mut mdhd = vec![0u8; 20];
    mdhd[8..12].copy_from_slice(&timescale.to_be_bytes());

    let mut stts = (entries.len() as u32).to_be_bytes().to_vec();
    for &(delta, _) in entries {
        stts.extend_from_slice(&1u32.to_be_bytes());
        stts.extend_from_slice(&delta.to_be_bytes());
    }
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
    for sz in sizes {
        stsz.extend_from_slice(&sz.to_be_bytes());
    }
    let mut stsc = 1u32.to_be_bytes().to_vec();
    stsc.extend_from_slice(&1u32.to_be_bytes());
    stsc.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    stsc.extend_from_slice(&1u32.to_be_bytes());
    let mut stco = 1u32.to_be_bytes().to_vec();
    stco.extend_from_slice(&mdat_data_offset.to_be_bytes());

    let stbl = mp4_box(
        b"stbl",
        &[
            mp4_full_box(b"stts", 0, &stts),
            mp4_full_box(b"stsz", 0, &stsz),
            mp4_full_box(b"stsc", 0, &stsc),
            mp4_full_box(b"stco", 0, &stco),
        ]
        .concat(),
    );
    let minf = mp4_box(b"minf", &stbl);
    let mdia = mp4_box(b"mdia", &[mp4_full_box(b"mdhd", 0, &mdhd), minf].concat());
    let trak2 = mp4_box(b"trak", &[mp4_full_box(b"tkhd", 0, &tkhd2), mdia].concat());

    let moov = mp4_box(b"moov", &[trak1, trak2].concat());
    [ftyp, mdat, moov].concat()
}

fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(id);
    let len = payload.len() as u16;
    assert!(len < 0x3FFF);
    out.extend_from_slice(&(0x4000 | len).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn mkv_atom(start_ns: u64, end_ns: Option<u64>, title: &str, hidden: bool) -> Vec<u8> {
    let mut body = ebml_elem(&[0x91], &start_ns.to_be_bytes());
    if let Some(end) = end_ns {
        body.extend_from_slice(&ebml_elem(&[0x92], &end.to_be_bytes()));
    }
    if hidden {
        body.extend_from_slice(&ebml_elem(&[0x98], &[1]));
    }
    let disp = ebml_elem(&[0x80], &ebml_elem(&[0x85], title.as_bytes()));
    body.extend_from_slice(&disp);
    ebml_elem(&[0xB6], &body)
}

fn ogg_page(serial: u32, packet: &[u8]) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut rem = packet.len();
    while rem >= 255 {
        lacing.push(255);
        rem -= 255;
    }
    lacing.push(rem as u8);
    let mut page = Vec::new();
    page.extend_from_slice(b"OggS");
    page.push(0);
    page.push(0);
    page.extend_from_slice(&0u64.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes());
    page.push(lacing.len() as u8);
    page.extend_from_slice(&lacing);
    page.extend_from_slice(packet);
    page
}

#[test]
fn mp4_nero_chpl_v0_and_v1_parse_and_sort() {
    let entries = [
        (300_000_000, "Credits"),
        (0, "Intro"),
        (125_000_000, "Main"),
    ];
    for version in [0, 1] {
        let bytes = build_chpl_mp4(version, &entries);
        let chapters = parse_bytes(&bytes);
        assert_eq!(chapters.len(), 3, "version {version}");
        assert_eq!((chapters[0].start, chapters[0].end, chapters[0].title.as_str()), (0.0, None, "Intro"));
        assert_eq!((chapters[1].start, chapters[1].end, chapters[1].title.as_str()), (12.5, None, "Main"));
        assert_eq!((chapters[2].start, chapters[2].end, chapters[2].title.as_str()), (30.0, None, "Credits"));
    }
}

#[test]
fn mp4_quicktime_chapter_track_parses_ranges_and_utf16_bom() {
    let utf16_be = [0xFE, 0xFF, 0x00, b'E', 0x00, b'n', 0x00, b'd'];
    let bytes = build_qt_chapter_mp4(
        &[(5000, b"Opening"), (10_000, b"Middle"), (2500, &utf16_be)],
        1000,
    );
    let stream = MediaStream::from_bytes(Arc::<[u8]>::from(bytes), "video/mp4", "mp4");
    let chapters = read_source_chapters(&MediaSource::Stream(stream));
    assert_eq!(chapters.len(), 3);
    assert_eq!((chapters[0].start, chapters[0].end, chapters[0].title.as_str()), (0.0, Some(5.0), "Opening"));
    assert_eq!((chapters[1].start, chapters[1].end, chapters[1].title.as_str()), (5.0, Some(15.0), "Middle"));
    assert_eq!((chapters[2].start, chapters[2].end, chapters[2].title.as_str()), (15.0, Some(17.5), "End"));
}

#[test]
fn mp4_without_chapters_and_truncated_input_return_empty() {
    let ftyp = mp4_box(b"ftyp", b"isom\0\0\x02\0isom");
    let moov = mp4_box(b"moov", &mp4_box(b"free", b"1234"));
    assert!(parse_bytes(&[ftyp, moov].concat()).is_empty());
    assert!(parse_bytes(b"").is_empty());
    assert!(parse_bytes(b"not a container").is_empty());
    assert!(parse_bytes(&[0, 0, 0, 4, b'f', b't', b'y', b'p']).is_empty());
}

#[test]
fn matroska_chapters_via_seek_head_and_default_edition() {
    let hidden_edition = ebml_elem(
        &[0x45, 0xB9],
        &[ebml_elem(&[0x45, 0xBD], &[1]), mkv_atom(0, None, "Secret", false)].concat(),
    );
    let alt_edition = ebml_elem(&[0x45, 0xB9], &mkv_atom(0, None, "Alt", false));
    let default_edition = ebml_elem(
        &[0x45, 0xB9],
        &[
            ebml_elem(&[0x45, 0xDB], &[1]),
            mkv_atom(10_000_000_000, Some(25_500_000_000), "Part 2", false),
            mkv_atom(5_000_000_000, None, "Hidden", true),
            mkv_atom(0, Some(10_000_000_000), "Part 1", false),
        ]
        .concat(),
    );
    let chapters_elem = ebml_elem(&[0x10, 0x43, 0xA7, 0x70], &[hidden_edition, alt_edition, default_edition].concat());
    let cluster = ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], b"media-bytes");

    let dummy_seek = ebml_elem(
        &[0x11, 0x4D, 0x9B, 0x74],
        &ebml_elem(
            &[0x4D, 0xBB],
            &[
                ebml_elem(&[0x53, 0xAB], &[0x10, 0x43, 0xA7, 0x70]),
                ebml_elem(&[0x53, 0xAC], &0u32.to_be_bytes()),
            ]
            .concat(),
        ),
    );
    let chapters_rel = (dummy_seek.len() + cluster.len()) as u32;
    let seek_head = ebml_elem(
        &[0x11, 0x4D, 0x9B, 0x74],
        &ebml_elem(
            &[0x4D, 0xBB],
            &[
                ebml_elem(&[0x53, 0xAB], &[0x10, 0x43, 0xA7, 0x70]),
                ebml_elem(&[0x53, 0xAC], &chapters_rel.to_be_bytes()),
            ]
            .concat(),
        ),
    );
    let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &[]);
    let seg = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[seek_head, cluster, chapters_elem].concat());
    let chapters = parse_bytes(&[ebml, seg].concat());
    assert_eq!(chapters.len(), 2);
    assert_eq!((chapters[0].start, chapters[0].end, chapters[0].title.as_str()), (0.0, Some(10.0), "Part 1"));
    assert_eq!((chapters[1].start, chapters[1].end, chapters[1].title.as_str()), (10.0, Some(25.5), "Part 2"));
}

#[test]
fn ogg_opus_tags_chapters_parse() {
    let comments = [
        "TITLE=Podcast",
        "CHAPTER002=00:01:30.250",
        "CHAPTER002NAME=Interview",
        "chapter001=00:00:00.000",
        "chapter001name=Cold Open",
        "CHAPTER003=01:02:03",
    ];
    let mut pkt = b"OpusTags".to_vec();
    let vendor = b"rune-test";
    pkt.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    pkt.extend_from_slice(vendor);
    pkt.extend_from_slice(&(comments.len() as u32).to_le_bytes());
    for c in comments {
        pkt.extend_from_slice(&(c.len() as u32).to_le_bytes());
        pkt.extend_from_slice(c.as_bytes());
    }
    let bytes = [ogg_page(7, b"OpusHead\x01"), ogg_page(7, &pkt)].concat();
    let chapters = parse_bytes(&bytes);
    assert_eq!(chapters.len(), 3);
    assert_eq!((chapters[0].start, chapters[0].title.as_str()), (0.0, "Cold Open"));
    assert_eq!((chapters[1].start, chapters[1].title.as_str()), (90.25, "Interview"));
    assert_eq!((chapters[2].start, chapters[2].title.as_str()), (3723.0, ""));
}

#[test]
fn normalize_and_defaults_are_clean() {
    assert!(MediaInfo::default().chapters.is_empty());
    let player = Player::file("does-not-exist-chapters-test.mp4");
    assert!(player.chapters().is_empty());

    let out = normalize(vec![
        Chapter { start: f64::NAN, end: None, title: "bad".into() },
        Chapter { start: -1.0, end: None, title: "neg".into() },
        Chapter { start: 5.0, end: Some(2.0), title: "inverted".into() },
        Chapter { start: -0.0, end: Some(f64::INFINITY), title: "zero".into() },
    ]);
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].start.to_bits(), 0.0f64.to_bits());
    assert_eq!(out[0].end, None);
    assert_eq!(out[1].start, 5.0);
    assert_eq!(out[1].end, None);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn read_source_chapters_reads_local_file_and_file_url() {
    let bytes = build_chpl_mp4(1, &[(0, "One"), (10_000_000, "Two"), (20_000_000, "Three")]);
    let path = std::env::temp_dir().join(format!("rune-chapters-test-{}.mp4", std::process::id()));
    std::fs::write(&path, &bytes).unwrap();
    let from_file = read_source_chapters(&MediaSource::File(path.clone()));
    let slash = path.to_string_lossy().replace('\\', "/");
    let url = if slash.starts_with('/') { format!("file://{slash}") } else { format!("file:///{slash}") };
    let from_url = read_source_chapters(&MediaSource::Url(url));
    let _ = std::fs::remove_file(&path);
    assert_eq!(from_file.len(), 3);
    assert_eq!(from_file, from_url);
    assert!(read_source_chapters(&MediaSource::Url("https://example.com/clip.mp4".into())).is_empty());
}
