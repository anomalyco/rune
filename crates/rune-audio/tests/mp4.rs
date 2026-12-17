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

fn ok<T, E: fmt::Debug>(r: Result<T, E>, ctx: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{ctx}: {e:?}"),
    }
}
fn assert_error_trait<E: Error>(_: &E) {}
fn cat(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}
fn atom(k: &[u8; 4], p: &[u8]) -> Vec<u8> {
    cat(&[&((8 + p.len()) as u32).to_be_bytes(), k, p])
}
fn ap(k: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    atom(k, &cat(parts))
}
fn fa(k: &[u8; 4], v: u8, body: &[u8]) -> Vec<u8> {
    ap(k, &[&[v, 0, 0, 0], body])
}
fn ftyp(b: &[u8; 4]) -> Vec<u8> {
    ap(b"ftyp", &[b, &[0; 4]])
}
fn hv0(k: &[u8; 4], ts: u32, dur: u32) -> Vec<u8> {
    let mut b = vec![0u8; 16];
    b[8..12].copy_from_slice(&ts.to_be_bytes());
    b[12..16].copy_from_slice(&dur.to_be_bytes());
    fa(k, 0, &b)
}
fn hv1(k: &[u8; 4], ts: u32, dur: u64) -> Vec<u8> {
    let mut b = vec![0u8; 28];
    b[16..20].copy_from_slice(&ts.to_be_bytes());
    b[20..28].copy_from_slice(&dur.to_be_bytes());
    fa(k, 1, &b)
}
fn hdlr(h: &[u8; 4]) -> Vec<u8> {
    let mut b = vec![0u8; 12];
    b[4..8].copy_from_slice(h);
    fa(b"hdlr", 0, &b)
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
fn sd_n(v: u8, entries: &[&[u8]]) -> Vec<u8> {
    let n = (entries.len() as u32).to_be_bytes();
    fa(b"stsd", v, &cat(&[&n, &cat(entries)]))
}
fn sd1(v: u8, entry: &[u8]) -> Vec<u8> {
    sd_n(v, &[entry])
}
fn u32t(k: &[u8; 4], cnt: u32, vals: &[u32]) -> Vec<u8> {
    let b: Vec<u8> = [cnt]
        .iter()
        .chain(vals)
        .flat_map(|x| x.to_be_bytes())
        .collect();
    fa(k, 0, &b)
}
fn stts(e: &[(u32, u32)]) -> Vec<u8> {
    let v: Vec<u32> = e.iter().flat_map(|&(c, d)| [c, d]).collect();
    u32t(b"stts", e.len() as u32, &v)
}
fn stsc(e: &[(u32, u32, u32)]) -> Vec<u8> {
    let v: Vec<u32> = e.iter().flat_map(|&(f, s, i)| [f, s, i]).collect();
    u32t(b"stsc", e.len() as u32, &v)
}
fn stsz(fixed: u32, cnt: u32, sizes: &[u32]) -> Vec<u8> {
    let b: Vec<u8> = [fixed, cnt]
        .iter()
        .chain(sizes)
        .flat_map(|x| x.to_be_bytes())
        .collect();
    fa(b"stsz", 0, &b)
}
fn stz2(fs: u8, cnt: u32, packed: &[u8]) -> Vec<u8> {
    let mut b = vec![0, 0, 0, fs];
    b.extend_from_slice(&cnt.to_be_bytes());
    b.extend_from_slice(packed);
    fa(b"stz2", 0, &b)
}
fn stco(offs: &[u32]) -> Vec<u8> {
    u32t(b"stco", offs.len() as u32, offs)
}
fn elst0(e: &[(u32, i32, i16)]) -> Vec<u8> {
    let mut b = (e.len() as u32).to_be_bytes().to_vec();
    for &(seg, mt, r) in e {
        b.extend_from_slice(&seg.to_be_bytes());
        b.extend_from_slice(&mt.to_be_bytes());
        b.extend_from_slice(&r.to_be_bytes());
        b.extend_from_slice(&[0, 0]);
    }
    fa(b"elst", 0, &b)
}
fn itun(mean: Option<&[u8]>, val: &[u8]) -> Vec<u8> {
    let m = mean.map_or_else(Vec::new, |d| fa(b"mean", 0, d));
    let n = fa(b"name", 0, b"iTunSMPB");
    let d = ap(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], val]);
    let ilst = atom(b"ilst", &ap(b"----", &[&m, &n, &d]));
    atom(b"udta", &fa(b"meta", 0, &ilst))
}
fn esds_full(oti: u8, st: u8, asc: Option<&[u8]>, flags: u8, url: &[u8]) -> Vec<u8> {
    let mut dcd = vec![0u8; 13];
    dcd[0] = oti;
    dcd[1] = st;
    if let Some(a) = asc {
        dcd.extend_from_slice(&[0x05, a.len() as u8]);
        dcd.extend_from_slice(a);
    }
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
    fa(b"esds", 0, &cat(&[&[0x03, es.len() as u8], &es]))
}
fn esds(asc: &[u8]) -> Vec<u8> {
    esds_full(0x40, 0x15, Some(asc), 0, &[])
}
fn valid_si() -> [u8; 38] {
    let mut si = [0u8; 38];
    si[0] = 0x80; // last=1, type=0 (STREAMINFO)
    si[3] = 34;
    si
}
fn trak(mdhd: &[u8], stbl_kids: &[&[u8]], edts: &[u8]) -> Vec<u8> {
    let minf = atom(b"minf", &ap(b"stbl", stbl_kids));
    let mdia = ap(b"mdia", &[mdhd, &hdlr(b"soun"), &minf]);
    ap(b"trak", &[edts, &mdia])
}
fn mk_mp4(mvhd: &[u8], mdhd: &[u8], stbl: &[&[u8]], edts: &[u8], extra: &[u8]) -> Vec<u8> {
    let t = trak(mdhd, stbl, edts);
    cat(&[&ftyp(b"M4A "), &ap(b"moov", &[mvhd, &t, extra])])
}
fn with_mdat(mvhd: &[u8], mdhd: &[u8], pre: &[&[u8]], data: &[u8]) -> Vec<u8> {
    let head = ftyp(b"isom");
    let build = |o: u32| {
        let co = stco(&[o]);
        let mut kids = pre.to_vec();
        kids.push(&co);
        ap(b"moov", &[mvhd, &trak(mdhd, &kids, &[])])
    };
    let off = (head.len() + build(0).len() + 8) as u32;
    cat(&[&head, &build(off), &atom(b"mdat", data)])
}
fn collect<'a>(r: &mut Mp4AudioReader<'a>) -> Vec<Mp4Sample<'a>> {
    let mut out = Vec::new();
    while let Some(s) = ok(r.next_sample(), "next_sample") {
        out.push(s);
    }
    out
}
fn err_reader(file: &[u8], want: Mp4Error) {
    match Mp4AudioReader::new(file) {
        Err(got) => assert_eq!(got, want),
        Ok(_) => panic!("expected {want:?}"),
    }
}

#[test]
fn parses_and_streams_silence_m4a_fixture() {
    assert_eq!(SILENCE_M4A.len(), 1_005);
    let asc = [0x13u8, 0x88, 0x56, 0xe5, 0x00];
    let info = ok(probe_mp4(SILENCE_M4A), "probe silence.m4a");
    let want = Mp4AudioInfo {
        major_brand: *b"M4A ",
        movie_timescale: 22_050,
        movie_duration: 22_050,
        media_timescale: 22_050,
        media_duration: 23_074,
        codec: Mp4Codec::Aac { asc: &asc },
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

    let mut r = ok(Mp4AudioReader::new(SILENCE_M4A), "reader silence.m4a");
    assert_eq!(r.info(), &info);
    assert_eq!((r.sample_count(), r.sample_index()), (23, 0));
    let samples = collect(&mut r);
    assert_eq!((samples.len(), r.sample_index()), (23, 23));
    assert_eq!(ok(r.next_sample(), "eof repeat"), None);

    let first = &SILENCE_M4A[898..917];
    let rest = [0x01u8, 0x18, 0x20, 0x07];
    let (mut bytes, mut ticks) = (0usize, 0u64);
    for (idx, s) in samples.iter().enumerate() {
        assert_eq!(s.duration, if idx < 22 { 1_024 } else { 546 });
        assert_eq!(s.pts, (idx as u64) * 1_024);
        assert_eq!(s.data, if idx == 0 { first } else { rest.as_slice() });
        bytes += s.data.len();
        ticks += u64::from(s.duration);
    }
    assert_eq!((bytes, ticks), (107, 23_074));

    r.reset();
    assert_eq!(r.sample_index(), 0);
    let via_iter: Vec<Mp4Sample<'_>> = (&mut r).map(|x| ok(x, "iter")).collect();
    assert_eq!(via_iter, samples);
    assert_eq!(r.next(), None);
}

#[test]
fn rejects_video_only_rgbw_and_selects_first_audio_track() {
    assert_eq!(probe_mp4(RGBW_MP4), Err(Mp4Error::NoAudioTrack));
    err_reader(RGBW_MP4, Mp4Error::NoAudioTrack);

    let vide = atom(b"trak", &atom(b"mdia", &hdlr(b"vide")));
    let asc1 = [0x12u8, 0x10];
    let asc2 = [0x11u8, 0x90];
    let emp = cat(&[&stts(&[]), &stsc(&[]), &stsz(0, 0, &[]), &stco(&[])]);
    let s1 = sd1(0, &ae0(b"mp4a", 2, 16, 44_100, &esds(&asc1)));
    let s2 = sd1(0, &ae0(b"mp4a", 1, 16, 48_000, &esds(&asc2)));
    let t1 = trak(&hv0(b"mdhd", 44_100, 0), &[&s1, &emp], &[]);
    let t2 = trak(&hv0(b"mdhd", 48_000, 0), &[&s2, &emp], &[]);
    let moov = ap(b"moov", &[&hv0(b"mvhd", 44_100, 0), &vide, &t1, &t2]);
    let file = cat(&[&ftyp(b"mp42"), &moov]);
    let info = ok(probe_mp4(&file), "first soun");
    assert_eq!(
        (info.sample_rate, info.channels, info.sample_count),
        (44_100, 2, 0)
    );
    assert_eq!(info.codec, Mp4Codec::Aac { asc: &asc1 });
    let mut r = ok(Mp4AudioReader::new(&file), "empty track");
    assert_eq!(ok(r.next_sample(), "empty eof"), None);
}

#[test]
fn parses_opus_dops_v1_headers_and_co64_multichunk() {
    let dops = [0u8, 2, 0x01, 0x38, 0, 0, 0xbb, 0x80, 0, 0, 0];
    let sd = sd1(0, &ae0(b"Opus", 0, 16, 48_000, &atom(b"dOps", &dops)));
    let ts = stts(&[(0, 999), (2, 960), (2, 480)]);
    let sc = stsc(&[(1, 2, 1), (2, 1, 1)]);
    let sz = stsz(0, 4, &[2, 3, 1, 2]);
    let mv = hv1(b"mvhd", 48_000, 5_000_000_000);
    let md = hv1(b"mdhd", 48_000, 5_000_000_312);
    let mut eb = 1u32.to_be_bytes().to_vec();
    eb.extend_from_slice(&5_000_000_000u64.to_be_bytes());
    eb.extend_from_slice(&312i64.to_be_bytes());
    eb.extend_from_slice(&[0, 1, 0, 0]);
    let edts = atom(b"edts", &fa(b"elst", 1, &eb));
    let head = ftyp(b"isom");
    let mdat = [0x10u8, 0x11, 0x20, 0x21, 0x22, 0x30, 0x40, 0x41];
    let build = |o: [u64; 3]| {
        let mut cb = 3u32.to_be_bytes().to_vec();
        for x in o {
            cb.extend_from_slice(&x.to_be_bytes());
        }
        let co = fa(b"co64", 0, &cb);
        ap(
            b"moov",
            &[&mv, &trak(&md, &[&sd, &ts, &sc, &sz, &co], &edts)],
        )
    };
    let base = (head.len() + build([0, 0, 0]).len() + 8) as u64;
    let file = cat(&[
        &head,
        &build([base, base + 5, base + 6]),
        &atom(b"mdat", &mdat),
    ]);

    let mut r = ok(Mp4AudioReader::new(&file), "opus co64");
    let i = *r.info();
    assert_eq!((i.codec, i.channels), (Mp4Codec::Opus { dops: &dops }, 2));
    assert_eq!(
        (i.movie_duration, i.media_duration),
        (5_000_000_000, 5_000_000_312)
    );
    assert_eq!(i.trim.elst_media_time, Some(312));
    assert_eq!(i.trim.elst_segment_duration, Some(5_000_000_000));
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
    assert_eq!(collect(&mut r), want);

    let mut dops51 = [0u8; 19];
    dops51[1] = 6;
    dops51[10] = 1;
    let sd51 = sd1(0, &ae0(b"Opus", 0, 16, 48_000, &atom(b"dOps", &dops51)));
    let f51 = mk_mp4(&mv, &md, &[&sd51, &stsz(0, 0, &[])], &[], &[]);
    let i51 = ok(probe_mp4(&f51), "opus 5.1");
    assert_eq!(
        (i51.codec, i51.channels),
        (Mp4Codec::Opus { dops: &dops51 }, 6)
    );
}

#[test]
fn parses_flac_dfla_and_stz2_4_8_16_bit() {
    let si = valid_si();
    let sd = sd1(0, &ae0(b"fLaC", 2, 24, 0, &fa(b"dfLa", 0, &si)));
    let mv = hv0(b"mvhd", 96_000, 12_288);
    let md = hv0(b"mdhd", 96_000, 12_288);
    let mdat = [1u8, 2, 3, 4, 5, 6];
    let cases: &[(u8, u32, &[u8], &[usize])] = &[
        (4, 3, &[0x12, 0x30], &[1, 2, 3]),
        (8, 3, &[2, 1, 3], &[2, 1, 3]),
        (16, 2, &[0, 2, 0, 4], &[2, 4]),
    ];
    for &(fs, cnt, packed, want) in cases {
        let ts = stts(&[(cnt, 4_096)]);
        let sc = stsc(&[(1, cnt, 1)]);
        let z = stz2(fs, cnt, packed);
        let file = with_mdat(&mv, &md, &[&sd, &ts, &sc, &z], &mdat);
        let mut r = ok(Mp4AudioReader::new(&file), "flac stz2");
        assert_eq!(r.info().codec, Mp4Codec::Flac { dfla: &si });
        assert_eq!(r.info().sample_rate, 96_000);
        let lens: Vec<usize> = collect(&mut r).into_iter().map(|s| s.data.len()).collect();
        assert_eq!(lens, want);
    }
}

#[test]
fn parses_alac_v1_other_v2_srat_desc_idx_and_esds_oti() {
    let magic = [0xAAu8; 24];
    let mut alac_p = vec![0u8; 44];
    alac_p[8..10].copy_from_slice(&1u16.to_be_bytes());
    alac_p[16..18].copy_from_slice(&2u16.to_be_bytes());
    alac_p[18..20].copy_from_slice(&16u16.to_be_bytes());
    alac_p[24..28].copy_from_slice(&(44_100u32 << 16).to_be_bytes());
    alac_p.extend_from_slice(&atom(b"wave", &fa(b"alac", 0, &magic)));
    let head = ftyp(b"M4A ");
    let payload = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66];
    let mdat_lg = cat(&[&1u32.to_be_bytes(), b"mdat", &22u64.to_be_bytes(), &payload]);
    let sd_a = sd1(0, &atom(b"alac", &alac_p));
    let co_a = stco(&[(head.len() + 16) as u32]);
    let (ts_a, sc_a, sz_a) = (stts(&[(2, 4_096)]), stsc(&[(1, 2, 1)]), stsz(3, 2, &[]));
    let md_a = hv0(b"mdhd", 44_100, 8_192);
    let moov_a = ap(
        b"moov",
        &[
            &hv0(b"mvhd", 44_100, 8_192),
            &trak(&md_a, &[&sd_a, &ts_a, &sc_a, &sz_a, &co_a], &[]),
        ],
    );
    let file = cat(&[&head, &mdat_lg, &moov_a]);
    let mut r = ok(Mp4AudioReader::new(&file), "alac wave v1");
    let s = collect(&mut r);
    let p0 = [0x11u8, 0x22, 0x33];
    let p1 = [0x44u8, 0x55, 0x66];
    assert_eq!(r.info().codec, Mp4Codec::Alac { magic: &magic });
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
    let mv = hv0(b"mvhd", 48_000, 1_536);
    let md = hv0(b"mdhd", 48_000, 1_536);
    let sd_v2 = sd1(0, &atom(b"ac-3", &v2));
    let ac3 = [0x0Bu8, 0x77];
    let (ts_v, sc_v, sz_v) = (stts(&[(1, 1_536)]), stsc(&[(1, 1, 1)]), stsz(2, 1, &[]));
    let mut f2 = with_mdat(&mv, &md, &[&sd_v2, &ts_v, &sc_v, &sz_v], &ac3);
    let mdat_pos = f2.len() - 10;
    f2[mdat_pos..mdat_pos + 4].copy_from_slice(&0u32.to_be_bytes()); // to-EOF `mdat`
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

    // ISO v1: `srat` overrides 0; absent `srat` with sr=0 stays 0 (does not substitute `mdhd`).
    let mut iso = vec![0u8; 28];
    iso[8..10].copy_from_slice(&1u16.to_be_bytes());
    iso[16..18].copy_from_slice(&2u16.to_be_bytes());
    iso.extend_from_slice(&fa(b"alac", 0, &magic));
    let sz0 = stsz(0, 0, &[]);
    let f_no = mk_mp4(&mv, &md, &[&sd1(1, &atom(b"alac", &iso)), &sz0], &[], &[]);
    assert_eq!(ok(probe_mp4(&f_no), "iso v1 no srat").sample_rate, 0);
    iso.extend_from_slice(&fa(b"srat", 0, &192_000u32.to_be_bytes()));
    let f_sr = mk_mp4(&mv, &md, &[&sd1(1, &atom(b"alac", &iso)), &sz0], &[], &[]);
    let i_sr = ok(probe_mp4(&f_sr), "iso v1 srat");
    assert_eq!(
        (i_sr.codec, i_sr.sample_rate),
        (Mp4Codec::Alac { magic: &magic }, 192_000)
    );

    // `sample_description_index = 2` picks entry 2; `esds` OTI checks (0x67 AAC, 0x6B Other).
    let asc = [0x12u8, 0x10];
    let dops = [0u8, 2, 0x01, 0x38, 0, 0, 0xbb, 0x80, 0, 0, 0];
    let e1 = ae0(b"mp4a", 2, 16, 48_000, &esds(&asc));
    let e2 = ae0(b"Opus", 2, 16, 48_000, &atom(b"dOps", &dops));
    let multi = sd_n(0, &[&e1, &e2]);
    let ts1 = stts(&[(1, 960)]);
    let sc2 = stsc(&[(1, 1, 2)]);
    let sz1 = stsz(0, 1, &[2]);
    let co1 = stco(&[0]);
    let fi2 = mk_mp4(&mv, &md, &[&multi, &ts1, &sc2, &sz1, &co1], &[], &[]);
    assert_eq!(
        ok(probe_mp4(&fi2), "desc 2").codec,
        Mp4Codec::Opus { dops: &dops }
    );
    assert_eq!(
        ok(Mp4AudioReader::new(&fi2), "desc 2 r").info().codec,
        Mp4Codec::Opus { dops: &dops }
    );

    let mp2 = esds_full(0x67, 0x15, Some(&asc), 0, &[]);
    let mp3 = esds_full(0x6B, 0x15, None, 0, &[]);
    let sd_mp2 = sd1(0, &ae0(b"mp4a", 2, 16, 48_000, &mp2));
    let sd_mp3 = sd1(0, &ae0(b"mp4a", 2, 16, 48_000, &mp3));
    let f_mp2 = mk_mp4(&mv, &md, &[&sd_mp2, &sz0], &[], &[]);
    let f_mp3 = mk_mp4(&mv, &md, &[&sd_mp3, &sz0], &[], &[]);
    assert_eq!(
        ok(probe_mp4(&f_mp2), "mpeg2 aac").codec,
        Mp4Codec::Aac { asc: &asc }
    );
    assert_eq!(
        ok(probe_mp4(&f_mp3), "mp3 in mp4").codec,
        Mp4Codec::Other(*b"mp4a")
    );
}

#[test]
fn parses_esds_optional_flags_itunsmpb_and_elst_edge_cases() {
    let empty_trim = Mp4Trim::default();
    assert!(empty_trim.is_empty() && !empty_trim.has_itunsmpb());
    let asc = [0x12u8, 0x10];
    let e_flags = esds_full(0x40, 0x15, Some(&asc), 0xE0, b"https://example.com");
    let sd = sd1(0, &ae0(b"mp4a", 2, 16, 44_100, &e_flags));
    let sz0 = stsz(0, 0, &[]);
    let mv = hv0(b"mvhd", 24_000, 48_000);
    let md = hv0(b"mdhd", 24_000, 48_000);
    let edts = atom(b"edts", &elst0(&[(500, -1, 1), (12_000, 512, 1)]));
    let foreign = itun(
        Some(b"com.other.vendor"),
        b" 00000000 00000001 00000002 00000003",
    );
    let valid = itun(
        Some(b"com.apple.iTunes"),
        b" 00000000 00000840 000001C0 0000000000001000",
    );
    let file = mk_mp4(&mv, &md, &[&sd, &sz0], &edts, &cat(&[&foreign, &valid]));
    let info = ok(probe_mp4(&file), "esds + itunsmpb + elst");
    assert_eq!(info.codec, Mp4Codec::Aac { asc: &asc });
    assert!(info.trim.has_itunsmpb() && !info.trim.is_empty());
    assert_eq!(info.trim.encoder_delay, 0x840);
    assert_eq!(info.trim.encoder_padding, 0x1C0);
    assert_eq!(info.trim.total_samples, Some(0x1000));
    assert_eq!(info.trim.elst_media_time, Some(512));
    assert_eq!(info.trim.elst_segment_duration, Some(12_000));

    let zero = itun(
        Some(b"com.apple.iTunes"),
        b" 00000000 00000000 00000000 00000000",
    );
    let ignored: &[&[(u32, i32, i16)]] = &[
        &[(500, -1, 1)],
        &[(1_000, 0, 1), (1_000, 1_000, 1)],
        &[(1_000, 0, 2)],
    ];
    for &entries in ignored {
        let e = atom(b"edts", &elst0(entries));
        let f = mk_mp4(&mv, &md, &[&sd, &sz0], &e, &zero);
        assert!(ok(probe_mp4(&f), "ignored trim").trim.is_empty());
    }
    let nc = itun(None, b" 00000000 00000010 00000008 0000000000000000");
    let f_nc = mk_mp4(&mv, &md, &[&sd, &sz0], &[], &nc);
    let t = ok(probe_mp4(&f_nc), "zero total").trim;
    assert_eq!(
        (t.encoder_delay, t.encoder_padding, t.total_samples),
        (0x10, 0x08, None)
    );
}

#[test]
fn rejects_malformed_truncated_oversized_and_deeply_nested_inputs() {
    let inv = Mp4Error::InvalidBox;
    let eof = Mp4Error::UnexpectedEof;
    let miss = Mp4Error::MissingBox;
    let unsup = Mp4Error::Unsupported;
    let lim = Mp4Error::LimitExceeded;
    let empty: [u8; 0] = [];
    let short = [0u8, 0, 0, 8];
    let wrong = atom(b"free", &[0; 8]);
    let tiny = [0u8, 0, 0, 7, b'f', b't', b'y', b'p'];
    let s_ftyp = atom(b"ftyp", b"M4A ");
    let e_ftyp = cat(&[&0u32.to_be_bytes(), b"ftyp", b"M4A \0\0\0\0"]);
    let lg_sm = [
        0u8, 0, 0, 1, b'f', b't', b'y', b'p', 0, 0, 0, 0, 0, 0, 0, 12,
    ];
    let lg_tr = [0u8, 0, 0, 1, b'f', b't', b'y', b'p', 0, 0, 0, 0];
    let lg_mx = [
        0u8, 0, 0, 1, b'f', b't', b'y', b'p', 255, 255, 255, 255, 255, 255, 255, 255,
    ];
    let bad_uuid = cat(&[&ftyp(b"M4A "), &atom(b"uuid", &[0u8; 8])]);
    let raw: &[(&[u8], Mp4Error)] = &[
        (&empty, eof),
        (&short, eof),
        (&wrong, Mp4Error::InvalidSignature),
        (&tiny, inv),
        (&s_ftyp, inv),
        (&e_ftyp, miss),
        (&lg_sm, inv),
        (&lg_tr, eof),
        (&lg_mx, eof),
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

    let mv = hv0(b"mvhd", 48_000, 1_024);
    let md = hv0(b"mdhd", 48_000, 1_024);
    let sd0 = |cc: &[u8; 4], kids: &[u8]| sd1(0, &ae0(cc, 2, 16, 48_000, kids));
    let sd = sd0(b"mp4a", &esds(&[0x11, 0x90]));
    let ts = stts(&[(1, 1_024)]);
    let sc = stsc(&[(1, 1, 1)]);
    let sz = stsz(0, 1, &[4]);
    let co = stco(&[0]);
    let co2 = stco(&[0, 0]);
    let ts0 = stts(&[]);
    let sc0 = stsc(&[]);
    let sz0 = stsz(0, 0, &[]);
    let co0 = stco(&[]);
    let chk = |stbl: &[&[u8]], want: Mp4Error| err_reader(&mk_mp4(&mv, &md, stbl, &[], &[]), want);
    let over_t = ((MAX_TABLE_ENTRIES as u32) + 1).to_be_bytes();
    let over_s = (MAX_SAMPLES as u32) + 1;
    let dops_ch3 = [0u8, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut dops_sh = [0u8; 18];
    dops_sh[1] = 6;
    dops_sh[10] = 1;
    let si_ok = valid_si();
    let mut si_ty = si_ok;
    si_ty[0] = 0x84;
    let mut si_ln = si_ok;
    si_ln[3] = 33;
    let mut iso0 = vec![0u8; 28];
    iso0[8..10].copy_from_slice(&1u16.to_be_bytes());
    iso0.extend_from_slice(&fa(b"srat", 0, &[0; 4]));
    let bad_st = esds_full(0x40, 0x11, Some(&[0x12, 0x10]), 0, &[]);
    let ts2 = stts(&[(2, 1)]);
    let sz2 = stsz(0, 2, &[1, 1]);

    chk(
        &[&sd0(
            b"mp4a",
            &fa(b"esds", 0, &[3, 0x80, 0x80, 0x80, 0x80, 1]),
        )],
        inv,
    );
    chk(&[&sd0(b"mp4a", &bad_st)], inv);
    chk(&[&sd0(b"mp4a", &[])], miss);
    chk(&[&sd, &ts, &sc, &sz], miss);
    chk(&[&sd, &ts0, &sc, &sz, &co], inv);
    chk(&[&sd, &ts2, &sc, &sz, &co], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 2, 1)]), &sz, &co], inv);
    chk(&[&sd, &ts2, &sc, &sz2, &co], inv);
    chk(&[&sd, &ts, &sc0, &sz0, &co0], inv);
    chk(&[&sd, &ts0, &sc, &sz0, &co0], inv);
    chk(&[&sd, &ts0, &sc0, &sz0, &co], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 1, 0)]), &sz, &co], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 1, 2)]), &sz, &co], inv);
    chk(
        &[&sd, &ts2, &stsc(&[(1, 1, 1), (2, 1, 2)]), &sz2, &co2],
        unsup,
    );
    chk(&[&sd, &ts, &stsc(&[(0, 1, 1)]), &sz, &co], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 0, 1)]), &sz, &co], inv);
    chk(&[&sd, &ts, &stsc(&[(2, 1, 1)]), &sz, &co2], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 1, 1), (1, 1, 1)]), &sz, &co2], inv);
    chk(&[&sd, &ts, &stsc(&[(1, 1, 1), (3, 1, 1)]), &sz, &co2], inv);
    chk(&[&sd, &ts, &sc, &stz2(7, 1, &[1]), &co], inv);
    chk(&[&sd1(1, &atom(b"ac-3", &iso0))], inv);
    chk(&[&sd0(b"Opus", &atom(b"dOps", &[0; 11]))], inv);
    chk(&[&sd0(b"Opus", &atom(b"dOps", &dops_ch3))], inv);
    let dops_f1_0 = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0];
    chk(&[&sd0(b"Opus", &atom(b"dOps", &dops_sh))], inv);
    chk(&[&sd0(b"Opus", &atom(b"dOps", &dops_f1_0))], inv);
    chk(
        &[&sd0(b"fLaC", &ap(b"dfLa", &[&[0, 0, 0, 1], &si_ok]))],
        inv,
    );
    chk(&[&sd0(b"fLaC", &fa(b"dfLa", 0, &si_ty))], inv);
    chk(&[&sd0(b"fLaC", &fa(b"dfLa", 0, &si_ln))], inv);
    chk(&[&sd0(b"alac", &fa(b"alac", 0, &[0; 10]))], inv);
    chk(&[&sd, &fa(b"stts", 1, &[0; 4]), &sc, &sz, &co], unsup);
    chk(&[&sd, &fa(b"stts", 0, &over_t), &sc, &sz, &co], lim);
    chk(&[&sd, &ts, &sc, &sz, &fa(b"co64", 0, &over_t)], lim);
    chk(&[&sd, &ts, &sc, &stsz(4, over_s, &[]), &co], lim);

    let bad_e = atom(b"edts", &fa(b"elst", 2, &[0; 4]));
    let bad_ef = mk_mp4(&mv, &md, &[&sd, &sz], &bad_e, &[]);
    let bad_mf = cat(&[&ftyp(b"M4A "), &atom(b"moov", &fa(b"mvhd", 2, &[0; 28]))]);
    assert_eq!(probe_mp4(&bad_ef), Err(unsup));
    assert_eq!(probe_mp4(&bad_mf), Err(unsup));

    assert_eq!(MAX_BOX_DEPTH, 16);
    let mut nested = Vec::new();
    for _ in 0..MAX_BOX_DEPTH {
        nested = atom(b"moov", &nested);
    }
    let at_lim = cat(&[&ftyp(b"M4A "), &nested]);
    let over_lim = cat(&[&ftyp(b"M4A "), &atom(b"moov", &nested)]);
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
