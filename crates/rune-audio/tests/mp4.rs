#![forbid(unsafe_code)]

extern crate alloc;

#[path = "../src/mp4/mod.rs"]
mod mp4;

use alloc::format;
use alloc::vec;
use alloc::vec::Vec;
use core::error::Error;
use core::fmt;

use mp4::{
    MAX_BOX_DEPTH, MAX_SAMPLES, MAX_TABLE_ENTRIES, Mp4AudioInfo, Mp4AudioReader, Mp4Codec,
    Mp4Error, Mp4Sample, Mp4Trim, probe_mp4,
};

const SILENCE_M4A: &[u8] = include_bytes!("../../rune/tests/fixtures/silence.m4a");
const RGBW_MP4: &[u8] = include_bytes!("../../rune/tests/fixtures/rgbw.mp4");

fn ok<T, E: fmt::Debug>(res: Result<T, E>, ctx: &str) -> T {
    match res {
        Ok(val) => val,
        Err(err) => panic!("{ctx}: {err:?}"),
    }
}

fn assert_error_trait<E: Error>(_: &E) {}

fn atom(k: &[u8; 4], p: &[u8]) -> Vec<u8> {
    concat(&[&((8 + p.len()) as u32).to_be_bytes(), k, p])
}

fn atom_parts(k: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    atom(k, &concat(parts))
}

fn full_atom(k: &[u8; 4], ver: u8, body: &[u8]) -> Vec<u8> {
    atom_parts(k, &[&[ver, 0, 0, 0], body])
}

fn ftyp(brand: &[u8; 4]) -> Vec<u8> {
    atom_parts(b"ftyp", &[brand, &[0; 4]])
}

fn hdr_v0(k: &[u8; 4], ts: u32, dur: u32) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[8..12].copy_from_slice(&ts.to_be_bytes());
    b[12..16].copy_from_slice(&dur.to_be_bytes());
    full_atom(k, 0, &b)
}

fn hdr_v1(k: &[u8; 4], ts: u32, dur: u64) -> Vec<u8> {
    let mut b = vec![0u8; 28];
    b[16..20].copy_from_slice(&ts.to_be_bytes());
    b[20..28].copy_from_slice(&dur.to_be_bytes());
    full_atom(k, 1, &b)
}

fn hdlr(handler: &[u8; 4]) -> Vec<u8> {
    atom_parts(b"hdlr", &[&[0; 8], handler, &[0; 4]])
}

fn ae0(cc: &[u8; 4], ch: u16, bits: u16, sr: u32, kids: &[u8]) -> Vec<u8> {
    let mut p = vec![0u8; 28];
    p[6..8].copy_from_slice(&1u16.to_be_bytes());
    p[16..18].copy_from_slice(&ch.to_be_bytes());
    p[18..20].copy_from_slice(&bits.to_be_bytes());
    p[24..28].copy_from_slice(&(sr << 16).to_be_bytes());
    p.extend_from_slice(kids);
    atom(cc, &p)
}

fn stsd_box(ver: u8, entry: &[u8]) -> Vec<u8> {
    full_atom(b"stsd", ver, &concat(&[&1u32.to_be_bytes(), entry]))
}

fn u32_full(k: &[u8; 4], ver: u8, vals: &[u32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(vals.len() * 4);
    for &v in vals {
        b.extend_from_slice(&v.to_be_bytes());
    }
    full_atom(k, ver, &b)
}

fn u32_table(k: &[u8; 4], count: u32, vals: &[u32]) -> Vec<u8> {
    let mut all = vec![count];
    all.extend_from_slice(vals);
    u32_full(k, 0, &all)
}

fn stts_box(entries: &[(u32, u32)]) -> Vec<u8> {
    let mut v = Vec::with_capacity(entries.len() * 2);
    for &(c, d) in entries {
        v.extend_from_slice(&[c, d]);
    }
    u32_table(b"stts", entries.len() as u32, &v)
}

fn stsc_box(entries: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut v = Vec::with_capacity(entries.len() * 3);
    for &(f, s, i) in entries {
        v.extend_from_slice(&[f, s, i]);
    }
    u32_table(b"stsc", entries.len() as u32, &v)
}

fn stsz_box(fixed: u32, count: u32, sizes: &[u32]) -> Vec<u8> {
    let mut v = vec![fixed, count];
    v.extend_from_slice(sizes);
    u32_full(b"stsz", 0, &v)
}

fn stz2_box(fs: u8, count: u32, packed: &[u8]) -> Vec<u8> {
    full_atom(
        b"stz2",
        0,
        &concat(&[&[0, 0, 0, fs], &count.to_be_bytes(), packed]),
    )
}

fn elst_v0(entries: &[(u32, i32, i16)]) -> Vec<u8> {
    let mut b = (entries.len() as u32).to_be_bytes().to_vec();
    for &(seg, mt, rate) in entries {
        b.extend_from_slice(&concat(&[
            &seg.to_be_bytes(),
            &mt.to_be_bytes(),
            &rate.to_be_bytes(),
            &[0, 0],
        ]));
    }
    full_atom(b"elst", 0, &b)
}

fn itun_udta(mean: Option<&[u8]>, value: &[u8]) -> Vec<u8> {
    let m = mean.map_or_else(Vec::new, |d| full_atom(b"mean", 0, d));
    let n = full_atom(b"name", 0, b"iTunSMPB");
    let d = atom_parts(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], value]);
    atom(
        b"udta",
        &full_atom(
            b"meta",
            0,
            &atom(b"ilst", &atom_parts(b"----", &[&m, &n, &d])),
        ),
    )
}

fn esds_box(asc: &[u8], flags: u8, url: &[u8]) -> Vec<u8> {
    let dsi = concat(&[&[0x05, asc.len() as u8], asc]);
    let mut dcd = vec![0u8; 13];
    dcd[0] = 0x40;
    dcd[1] = 0x15;
    dcd.extend_from_slice(&dsi);
    let mut es = vec![0, 1, flags];
    if (flags & 0x80) != 0 {
        es.extend_from_slice(&7u16.to_be_bytes());
    }
    if (flags & 0x40) != 0 {
        es.push(url.len() as u8);
        es.extend_from_slice(url);
    }
    if (flags & 0x20) != 0 {
        es.extend_from_slice(&9u16.to_be_bytes());
    }
    es.extend_from_slice(&[0x04, dcd.len() as u8]);
    es.extend_from_slice(&dcd);
    full_atom(b"esds", 0, &concat(&[&[0x03, es.len() as u8], &es]))
}

fn sound_trak(mdhd: &[u8], stbl_kids: &[u8], edts: Option<&[u8]>) -> Vec<u8> {
    let minf = atom(b"minf", &atom(b"stbl", stbl_kids));
    let mdia = atom_parts(b"mdia", &[mdhd, &hdlr(b"soun"), &minf]);
    if let Some(e) = edts {
        atom_parts(b"trak", &[e, &mdia])
    } else {
        atom(b"trak", &mdia)
    }
}

fn concat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(part);
    }
    out
}

fn collect_all<'a>(reader: &mut Mp4AudioReader<'a>) -> Vec<Mp4Sample<'a>> {
    let mut out = Vec::new();
    while let Some(s) = ok(reader.next_sample(), "next_sample") {
        out.push(s);
    }
    out
}

#[test]
fn parses_and_streams_silence_m4a_fixture() {
    assert_eq!(SILENCE_M4A.len(), 1_005);
    let expected_asc = [0x13u8, 0x88, 0x56, 0xe5, 0x00];
    let info = ok(probe_mp4(SILENCE_M4A), "probe silence.m4a");
    let want = Mp4AudioInfo {
        major_brand: *b"M4A ",
        movie_timescale: 22_050,
        movie_duration: 22_050,
        media_timescale: 22_050,
        media_duration: 23_074,
        codec: Mp4Codec::Aac { asc: &expected_asc },
        sample_rate: 22_050,
        channels: 1,
        sample_size: 16,
        sample_count: 23,
        trim: Mp4Trim {
            encoder_delay: 0,
            encoder_padding: 0,
            total_samples: None,
            elst_media_time: Some(1_024),
            elst_segment_duration: Some(22_050),
        },
    };
    assert_eq!(info, want);
    assert!(!info.trim.is_empty() && !info.trim.has_itunsmpb());

    let mut reader = ok(Mp4AudioReader::new(SILENCE_M4A), "reader silence.m4a");
    assert_eq!(reader.info(), &info);
    assert_eq!((reader.sample_count(), reader.sample_index()), (23, 0));

    let samples = collect_all(&mut reader);
    assert_eq!((samples.len(), reader.sample_index()), (23, 23));
    assert_eq!(ok(reader.next_sample(), "eof repeat"), None);

    let first_expected = &SILENCE_M4A[898..917];
    let rest_expected = [0x01u8, 0x18, 0x20, 0x07];
    let mut total_bytes = 0usize;
    let mut total_ticks = 0u64;
    for (idx, s) in samples.iter().enumerate() {
        assert_eq!(s.duration, if idx < 22 { 1_024 } else { 546 });
        assert_eq!(s.pts, (idx as u64) * 1_024);
        assert_eq!(
            s.data,
            if idx == 0 {
                first_expected
            } else {
                &rest_expected
            }
        );
        total_bytes += s.data.len();
        total_ticks += u64::from(s.duration);
    }
    assert_eq!((total_bytes, total_ticks), (107, 23_074));

    reader.reset();
    assert_eq!(reader.sample_index(), 0);
    let via_iter: Vec<Mp4Sample<'_>> = (&mut reader).map(|r| ok(r, "iter item")).collect();
    assert_eq!(via_iter, samples);
    assert_eq!(reader.next(), None);
}

#[test]
fn rejects_video_only_rgbw_and_selects_first_audio_track() {
    assert_eq!(probe_mp4(RGBW_MP4), Err(Mp4Error::NoAudioTrack));
    assert!(matches!(
        Mp4AudioReader::new(RGBW_MP4),
        Err(Mp4Error::NoAudioTrack)
    ));

    let vide = atom(b"trak", &atom(b"mdia", &hdlr(b"vide")));
    let asc1 = [0x12u8, 0x10];
    let asc2 = [0x11u8, 0x90];
    let empty_tbl = concat(&[
        &stts_box(&[]),
        &stsc_box(&[]),
        &stsz_box(0, 0, &[]),
        &u32_table(b"stco", 0, &[]),
    ]);
    let s1 = stsd_box(0, &ae0(b"mp4a", 2, 16, 44_100, &esds_box(&asc1, 0, &[])));
    let s2 = stsd_box(0, &ae0(b"mp4a", 1, 16, 48_000, &esds_box(&asc2, 0, &[])));
    let t1 = sound_trak(
        &hdr_v0(b"mdhd", 44_100, 0),
        &concat(&[&s1, &empty_tbl]),
        None,
    );
    let t2 = sound_trak(
        &hdr_v0(b"mdhd", 48_000, 0),
        &concat(&[&s2, &empty_tbl]),
        None,
    );
    let file = concat(&[
        &ftyp(b"mp42"),
        &atom_parts(b"moov", &[&hdr_v0(b"mvhd", 44_100, 0), &vide, &t1, &t2]),
    ]);

    let info = ok(probe_mp4(&file), "first soun");
    assert_eq!(
        (info.sample_rate, info.channels, info.sample_count),
        (44_100, 2, 0)
    );
    assert_eq!(info.codec, Mp4Codec::Aac { asc: &asc1 });
    let mut reader = ok(Mp4AudioReader::new(&file), "empty track");
    assert_eq!(ok(reader.next_sample(), "empty eof"), None);
}

#[test]
fn parses_opus_dops_v1_headers_and_co64_multichunk() {
    let dops = [0x00u8, 0x02, 0x01, 0x38, 0x00, 0x00, 0xbb, 0x80, 0, 0, 0];
    let stsd = stsd_box(0, &ae0(b"Opus", 0, 16, 48_000, &atom(b"dOps", &dops)));
    let stts = stts_box(&[(0, 999), (2, 960), (2, 480)]);
    let stsc = stsc_box(&[(1, 2, 1), (2, 1, 1)]);
    let stsz = stsz_box(0, 4, &[2, 3, 1, 2]);
    let mvhd = hdr_v1(b"mvhd", 48_000, 5_000_000_000);
    let mdhd = hdr_v1(b"mdhd", 48_000, 5_000_000_312);
    let elst_body = concat(&[
        &1u32.to_be_bytes(),
        &5_000_000_000u64.to_be_bytes(),
        &312i64.to_be_bytes(),
        &1i16.to_be_bytes(),
        &[0, 0],
    ]);
    let edts = atom(b"edts", &full_atom(b"elst", 1, &elst_body));
    let head = ftyp(b"isom");
    let mdat = [0x10u8, 0x11, 0x20, 0x21, 0x22, 0x30, 0x40, 0x41];
    let build = |offs: &[u64; 3]| {
        let co64 = full_atom(
            b"co64",
            0,
            &concat(&[
                &3u32.to_be_bytes(),
                &offs[0].to_be_bytes(),
                &offs[1].to_be_bytes(),
                &offs[2].to_be_bytes(),
            ]),
        );
        let stbl = concat(&[&stsd, &stts, &stsc, &stsz, &co64]);
        atom_parts(b"moov", &[&mvhd, &sound_trak(&mdhd, &stbl, Some(&edts))])
    };
    let base = (head.len() + build(&[0, 0, 0]).len() + 8) as u64;
    let offs = [base, base + 5, base + 6];
    let file = concat(&[&head, &build(&offs), &atom(b"mdat", &mdat)]);

    let mut reader = ok(Mp4AudioReader::new(&file), "opus co64");
    let info = *reader.info();
    assert_eq!(info.codec, Mp4Codec::Opus { dops: &dops });
    assert_eq!(info.channels, 2);
    assert_eq!(
        (info.movie_duration, info.media_duration),
        (5_000_000_000, 5_000_000_312)
    );
    assert_eq!(
        (info.trim.elst_media_time, info.trim.elst_segment_duration),
        (Some(312), Some(5_000_000_000))
    );

    let s0 = [0x10u8, 0x11];
    let s1 = [0x20u8, 0x21, 0x22];
    let s2 = [0x30u8];
    let s3 = [0x40u8, 0x41];
    let want = [
        Mp4Sample {
            data: &s0,
            duration: 960,
            pts: 0,
        },
        Mp4Sample {
            data: &s1,
            duration: 960,
            pts: 960,
        },
        Mp4Sample {
            data: &s2,
            duration: 480,
            pts: 1_920,
        },
        Mp4Sample {
            data: &s3,
            duration: 480,
            pts: 2_400,
        },
    ];
    assert_eq!(collect_all(&mut reader), want);
}

#[test]
fn parses_flac_dfla_and_stz2_4_8_16_bit() {
    let si = [0x80u8; 38];
    let stsd = stsd_box(0, &ae0(b"fLaC", 2, 24, 0, &full_atom(b"dfLa", 0, &si)));
    let head = ftyp(b"isom");
    let mvhd = hdr_v0(b"mvhd", 96_000, 12_288);
    let mdhd = hdr_v0(b"mdhd", 96_000, 12_288);
    let mdat = [1u8, 2, 3, 4, 5, 6];
    let cases: &[(u8, u32, &[u8], &[usize])] = &[
        (4, 3, &[0x12, 0x30], &[1, 2, 3]),
        (8, 3, &[2, 1, 3], &[2, 1, 3]),
        (16, 2, &[0, 2, 0, 4], &[2, 4]),
    ];
    for &(fs, count, packed, want) in cases {
        let stts = stts_box(&[(count, 4_096)]);
        let stsc = stsc_box(&[(1, count, 1)]);
        let stz2 = stz2_box(fs, count, packed);
        let build = |o: u32| {
            let stbl = concat(&[&stsd, &stts, &stsc, &stz2, &u32_table(b"stco", 1, &[o])]);
            atom_parts(b"moov", &[&mvhd, &sound_trak(&mdhd, &stbl, None)])
        };
        let off = (head.len() + build(0).len() + 8) as u32;
        let file = concat(&[&head, &build(off), &atom(b"mdat", &mdat)]);
        let mut r = ok(Mp4AudioReader::new(&file), "flac stz2");
        assert_eq!(r.info().codec, Mp4Codec::Flac { dfla: &si });
        assert_eq!(r.info().sample_rate, 96_000);
        let lens: Vec<usize> = collect_all(&mut r)
            .into_iter()
            .map(|s| s.data.len())
            .collect();
        assert_eq!(lens, want);
    }
}

#[test]
fn parses_alac_wave_v1_other_v2_largesize_eof_and_mdat_first() {
    let magic = [0xAAu8; 24];
    let mut alac_p = vec![0u8; 44];
    alac_p[8..10].copy_from_slice(&1u16.to_be_bytes());
    alac_p[16..18].copy_from_slice(&2u16.to_be_bytes());
    alac_p[18..20].copy_from_slice(&16u16.to_be_bytes());
    alac_p[24..28].copy_from_slice(&(44_100u32 << 16).to_be_bytes());
    alac_p.extend_from_slice(&atom(b"wave", &full_atom(b"alac", 0, &magic)));
    let head = ftyp(b"M4A ");
    let payload = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66];
    let mdat_large = concat(&[&1u32.to_be_bytes(), b"mdat", &22u64.to_be_bytes(), &payload]);
    let off = (head.len() + 16) as u32;
    let stbl = concat(&[
        &stsd_box(0, &atom(b"alac", &alac_p)),
        &stts_box(&[(2, 4_096)]),
        &stsc_box(&[(1, 2, 1)]),
        &stsz_box(3, 2, &[]),
        &u32_table(b"stco", 1, &[off]),
    ]);
    let trak = sound_trak(&hdr_v0(b"mdhd", 44_100, 8_192), &stbl, None);
    let moov = atom_parts(b"moov", &[&hdr_v0(b"mvhd", 44_100, 8_192), &trak]);
    let file = concat(&[&head, &mdat_large, &moov]);

    let mut r = ok(Mp4AudioReader::new(&file), "alac wave v1");
    assert_eq!(r.info().codec, Mp4Codec::Alac { magic: &magic });
    let s = collect_all(&mut r);
    let p0 = [0x11u8, 0x22, 0x33];
    let p1 = [0x44u8, 0x55, 0x66];
    assert_eq!(
        (s.len(), s[0].data, s[1].data),
        (2, p0.as_slice(), p1.as_slice())
    );

    let mut v2 = vec![0u8; 64];
    v2[8..10].copy_from_slice(&2u16.to_be_bytes());
    v2[28..32].copy_from_slice(&72u32.to_be_bytes());
    v2[32..40].copy_from_slice(&96_000.0f64.to_bits().to_be_bytes());
    v2[40..44].copy_from_slice(&6u32.to_be_bytes());
    v2[48..52].copy_from_slice(&24u32.to_be_bytes());
    let build_v2 = |o: u32| {
        let st = concat(&[
            &stsd_box(0, &atom(b"ac-3", &v2)),
            &stts_box(&[(1, 1_536)]),
            &stsc_box(&[(1, 1, 1)]),
            &stsz_box(2, 1, &[]),
            &u32_table(b"stco", 1, &[o]),
        ]);
        let t = sound_trak(&hdr_v0(b"mdhd", 96_000, 1_536), &st, None);
        atom_parts(b"moov", &[&hdr_v0(b"mvhd", 96_000, 1_536), &t])
    };
    let o2 = (head.len() + build_v2(0).len() + 8) as u32;
    let ac3 = [0x0Bu8, 0x77];
    let eof_mdat = concat(&[&0u32.to_be_bytes(), b"mdat", &ac3]);
    let f2 = concat(&[&head, &build_v2(o2), &eof_mdat]);
    let mut r2 = ok(Mp4AudioReader::new(&f2), "ac-3 v2 eof");
    let i2 = *r2.info();
    assert_eq!(i2.codec, Mp4Codec::Other(*b"ac-3"));
    assert_eq!(
        (i2.sample_rate, i2.channels, i2.sample_size),
        (96_000, 6, 24)
    );
    assert_eq!(
        ok(r2.next_sample(), "ac3").map(|x| x.data),
        Some(ac3.as_slice())
    );

    let mut iso = vec![0u8; 28];
    iso[8..10].copy_from_slice(&1u16.to_be_bytes());
    iso[16..18].copy_from_slice(&2u16.to_be_bytes());
    iso[24..28].copy_from_slice(&(48_000u32 << 16).to_be_bytes());
    iso.extend_from_slice(&full_atom(b"alac", 0, &magic));
    let iso_t = sound_trak(
        &hdr_v0(b"mdhd", 48_000, 0),
        &concat(&[&stsd_box(1, &atom(b"alac", &iso)), &stsz_box(0, 0, &[])]),
        None,
    );
    let iso_f = concat(&[
        &head,
        &atom_parts(b"moov", &[&hdr_v0(b"mvhd", 48_000, 0), &iso_t]),
    ]);
    assert_eq!(
        ok(probe_mp4(&iso_f), "iso v1").codec,
        Mp4Codec::Alac { magic: &magic }
    );
}

#[test]
fn parses_esds_optional_flags_itunsmpb_and_elst_edge_cases() {
    let empty_trim = Mp4Trim::default();
    assert!(empty_trim.is_empty() && !empty_trim.has_itunsmpb());

    let asc = [0x12u8, 0x10];
    let stsd = stsd_box(
        0,
        &ae0(
            b"mp4a",
            2,
            16,
            44_100,
            &esds_box(&asc, 0xE0, b"https://example.com"),
        ),
    );
    let stbl = concat(&[&stsd, &stsz_box(0, 0, &[])]);
    let mdhd = hdr_v0(b"mdhd", 24_000, 48_000);
    let mvhd = hdr_v0(b"mvhd", 24_000, 48_000);
    let edts = atom(b"edts", &elst_v0(&[(500, -1, 1), (12_000, 512, 1)]));
    let foreign = itun_udta(
        Some(b"com.other.vendor"),
        b" 00000000 00000001 00000002 00000003",
    );
    let valid = itun_udta(
        Some(b"com.apple.iTunes"),
        b" 00000000 00000840 000001C0 0000000000001000",
    );
    let trak = sound_trak(&mdhd, &stbl, Some(&edts));
    let file = concat(&[
        &ftyp(b"M4A "),
        &atom_parts(b"moov", &[&mvhd, &trak, &foreign, &valid]),
    ]);
    let info = ok(probe_mp4(&file), "esds + itunsmpb + elst");
    assert_eq!(info.codec, Mp4Codec::Aac { asc: &asc });
    assert!(info.trim.has_itunsmpb() && !info.trim.is_empty());
    let want_trim = Mp4Trim {
        encoder_delay: 0x840,
        encoder_padding: 0x1C0,
        total_samples: Some(0x1000),
        elst_media_time: Some(512),
        elst_segment_duration: Some(12_000),
    };
    assert_eq!(info.trim, want_trim);

    let zero = itun_udta(
        Some(b"com.apple.iTunes"),
        b" 00000000 00000000 00000000 00000000",
    );
    let ignored: &[&[(u32, i32, i16)]] = &[
        &[(500, -1, 1)],
        &[(1_000, 0, 1), (1_000, 1_000, 1)],
        &[(1_000, 0, 2)],
    ];
    for &entries in ignored {
        let e = atom(b"edts", &elst_v0(entries));
        let t = sound_trak(&mdhd, &stbl, Some(&e));
        let f = concat(&[&ftyp(b"M4A "), &atom_parts(b"moov", &[&mvhd, &t, &zero])]);
        assert!(ok(probe_mp4(&f), "ignored trim").trim.is_empty());
    }

    let no_cnt = itun_udta(None, b" 00000000 00000010 00000008 0000000000000000");
    let tp = sound_trak(&mdhd, &stbl, None);
    let f_nc = concat(&[&ftyp(b"M4A "), &atom_parts(b"moov", &[&mvhd, &tp, &no_cnt])]);
    let p_nc = ok(probe_mp4(&f_nc), "zero total_samples");
    assert_eq!(
        (
            p_nc.trim.encoder_delay,
            p_nc.trim.encoder_padding,
            p_nc.trim.total_samples
        ),
        (0x10, 0x08, None)
    );
}

#[test]
fn rejects_malformed_truncated_oversized_and_deeply_nested_inputs() {
    let empty: [u8; 0] = [];
    let short = [0u8, 0, 0, 8];
    let wrong = atom(b"free", &[0; 8]);
    let tiny = [0u8, 0, 0, 7, b'f', b't', b'y', b'p'];
    let short_ftyp = atom(b"ftyp", b"M4A ");
    let eof_ftyp = concat(&[&0u32.to_be_bytes(), b"ftyp", b"M4A \0\0\0\0"]);
    let lg_small = [
        0u8, 0, 0, 1, b'f', b't', b'y', b'p', 0, 0, 0, 0, 0, 0, 0, 12,
    ];
    let lg_trunc = [0u8, 0, 0, 1, b'f', b't', b'y', b'p', 0, 0, 0, 0];
    let lg_max = [
        0u8, 0, 0, 1, b'f', b't', b'y', b'p', 255, 255, 255, 255, 255, 255, 255, 255,
    ];
    let bad_uuid = concat(&[&ftyp(b"M4A "), &atom(b"uuid", &[0u8; 8])]);
    let inv = Mp4Error::InvalidBox;
    let eof = Mp4Error::UnexpectedEof;
    let miss = Mp4Error::MissingBox;
    let raw: &[(&[u8], Mp4Error)] = &[
        (&empty, eof),
        (&short, eof),
        (&wrong, Mp4Error::InvalidSignature),
        (&tiny, inv),
        (&short_ftyp, inv),
        (&eof_ftyp, miss),
        (&lg_small, inv),
        (&lg_trunc, eof),
        (&lg_max, eof),
        (&bad_uuid, inv),
    ];
    for &(buf, want) in raw {
        assert_eq!(probe_mp4(buf), Err(want));
    }

    for cut in [
        1usize, 7, 15, 27, 35, 143, 432, 710, 881, 889, 897, 950, 1_004,
    ] {
        assert!(Mp4AudioReader::new(&SILENCE_M4A[..cut]).is_err());
    }
    let mut r_eof = ok(Mp4AudioReader::new(&SILENCE_M4A[..890]), "head only");
    assert_eq!(r_eof.next_sample(), Err(eof));
    assert_eq!(ok(r_eof.next_sample(), "latched"), None);

    let mvhd = hdr_v0(b"mvhd", 48_000, 1_024);
    let mdhd = hdr_v0(b"mdhd", 48_000, 1_024);
    let sd0 = |cc: &[u8; 4], kids: &[u8]| stsd_box(0, &ae0(cc, 2, 16, 48_000, kids));
    let sd = sd0(b"mp4a", &esds_box(&[0x11, 0x90], 0, &[]));
    let ts = stts_box(&[(1, 1_024)]);
    let sc = stsc_box(&[(1, 1, 1)]);
    let sz = stsz_box(0, 1, &[4]);
    let co = u32_table(b"stco", 1, &[0]);
    let co2 = u32_table(b"stco", 2, &[0, 0]);
    let chk = |stbl: &[&[u8]], want: Mp4Error| {
        let t = sound_trak(&mdhd, &concat(stbl), None);
        let f = concat(&[&ftyp(b"M4A "), &atom_parts(b"moov", &[&mvhd, &t])]);
        match Mp4AudioReader::new(&f) {
            Err(got) => assert_eq!(got, want),
            Ok(_) => panic!("expected {want:?}"),
        }
    };
    let bad_esds = full_atom(b"esds", 0, &[0x03, 0x80, 0x80, 0x80, 0x80, 0x01]);
    let over_t = ((MAX_TABLE_ENTRIES as u32) + 1).to_be_bytes();
    let over_s = (MAX_SAMPLES as u32) + 1;
    let lim = Mp4Error::LimitExceeded;
    chk(&[&sd0(b"mp4a", &bad_esds)], inv);
    chk(&[&sd0(b"mp4a", &[])], miss);
    chk(&[&sd, &ts, &sc, &sz], miss);
    chk(&[&sd, &stts_box(&[]), &sc, &sz, &co], inv);
    chk(&[&sd, &ts, &stsc_box(&[(0, 1, 1)]), &sz, &co], inv);
    chk(&[&sd, &ts, &stsc_box(&[(1, 0, 1)]), &sz, &co], inv);
    chk(&[&sd, &ts, &stsc_box(&[(2, 1, 1)]), &sz, &co2], inv);
    chk(
        &[&sd, &ts, &stsc_box(&[(1, 1, 1), (1, 1, 1)]), &sz, &co2],
        inv,
    );
    chk(
        &[&sd, &ts, &stsc_box(&[(1, 1, 1), (3, 1, 1)]), &sz, &co2],
        inv,
    );
    chk(
        &[
            &sd,
            &stts_box(&[(3, 1)]),
            &sc,
            &stsz_box(0, 3, &[1; 3]),
            &co,
        ],
        inv,
    );
    chk(&[&sd, &ts, &sc, &stz2_box(7, 1, &[1]), &co], inv);
    chk(&[&sd0(b"Opus", &atom(b"dOps", &[0; 10]))], inv);
    chk(&[&sd0(b"fLaC", &full_atom(b"dfLa", 0, &[0; 10]))], inv);
    chk(&[&sd0(b"alac", &full_atom(b"alac", 0, &[0; 10]))], inv);
    chk(
        &[&sd, &full_atom(b"stts", 1, &[0; 4]), &sc, &sz, &co],
        Mp4Error::Unsupported,
    );
    chk(&[&sd, &full_atom(b"stts", 0, &over_t), &sc, &sz, &co], lim);
    chk(&[&sd, &ts, &sc, &sz, &full_atom(b"co64", 0, &over_t)], lim);
    chk(&[&sd, &ts, &sc, &stsz_box(4, over_s, &[]), &co], lim);

    let bad_elst = atom(b"edts", &full_atom(b"elst", 2, &[0; 4]));
    let bad_et = sound_trak(&mdhd, &concat(&[&sd, &sz]), Some(&bad_elst));
    let bad_ef = concat(&[&ftyp(b"M4A "), &atom_parts(b"moov", &[&mvhd, &bad_et])]);
    assert_eq!(probe_mp4(&bad_ef), Err(Mp4Error::Unsupported));

    let bad_mf = concat(&[
        &ftyp(b"M4A "),
        &atom(b"moov", &full_atom(b"mvhd", 2, &[0; 28])),
    ]);
    assert_eq!(probe_mp4(&bad_mf), Err(Mp4Error::Unsupported));

    assert_eq!(MAX_BOX_DEPTH, 16);
    let mut nested = Vec::new();
    for _ in 0..MAX_BOX_DEPTH {
        nested = atom(b"moov", &nested);
    }
    let at_lim = concat(&[&ftyp(b"M4A "), &nested]);
    let over_lim = concat(&[&ftyp(b"M4A "), &atom(b"moov", &nested)]);
    assert_eq!(probe_mp4(&at_lim), Err(miss));
    assert_eq!(probe_mp4(&over_lim), Err(Mp4Error::NestingTooDeep));

    let mut wave = Vec::new();
    for _ in 0..12 {
        wave = atom(b"wave", &wave);
    }
    chk(&[&sd0(b"mp4a", &wave)], Mp4Error::NestingTooDeep);
}

#[test]
fn error_variants_implement_display_and_core_error() {
    let all = [
        Mp4Error::UnexpectedEof,
        Mp4Error::InvalidSignature,
        Mp4Error::InvalidBox,
        Mp4Error::MissingBox,
        Mp4Error::NoAudioTrack,
        Mp4Error::Unsupported,
        Mp4Error::NestingTooDeep,
        Mp4Error::LimitExceeded,
        Mp4Error::OutOfMemory,
    ];
    for (i, err) in all.iter().enumerate() {
        assert_error_trait(err);
        let copy = *err;
        assert_eq!(copy, *err);
        assert!(!format!("{err}").is_empty() && !format!("{err:?}").is_empty());
        for (j, other) in all.iter().enumerate() {
            assert_eq!(i == j, err == other);
        }
    }
}
