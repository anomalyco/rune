use rune_avif_parse::{
    ALPHA_AUX_URN, AvifError, IDENTITY_MATRIX, ParseLimits, SequenceLimits, read_avif_sequence,
    read_avif_sequence_with_limits,
};

fn bmff_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full_box(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(4 + body.len());
    full.push(version);
    full.push((flags >> 16) as u8);
    full.push((flags >> 8) as u8);
    full.push(flags as u8);
    full.extend_from_slice(body);
    bmff_box(kind, &full)
}

fn make_mvhd(timescale: u32, duration: u32) -> Vec<u8> {
    let mut b = vec![0u8; 96];
    b[8..12].copy_from_slice(&timescale.to_be_bytes());
    b[12..16].copy_from_slice(&duration.to_be_bytes());
    full_box(b"mvhd", 0, 0, &b)
}

fn make_tkhd_v0(track_id: u32, duration: u32, matrix: [i32; 9], w: u16, h: u16) -> Vec<u8> {
    let mut b = Vec::with_capacity(80);
    b.extend_from_slice(&[0u8; 8]); // creation/mod
    b.extend_from_slice(&track_id.to_be_bytes());
    b.extend_from_slice(&[0u8; 4]); // reserved
    b.extend_from_slice(&duration.to_be_bytes());
    b.extend_from_slice(&[0u8; 16]); // reserved/layer/alt/vol/reserved
    for v in matrix {
        b.extend_from_slice(&v.to_be_bytes());
    }
    b.extend_from_slice(&(u32::from(w) << 16).to_be_bytes());
    b.extend_from_slice(&(u32::from(h) << 16).to_be_bytes());
    full_box(b"tkhd", 0, 3, &b)
}

fn make_elst(repeat: bool, seg_dur: u32) -> Vec<u8> {
    let mut b = Vec::with_capacity(16);
    b.extend_from_slice(&1u32.to_be_bytes());
    b.extend_from_slice(&seg_dur.to_be_bytes());
    b.extend_from_slice(&0i32.to_be_bytes());
    b.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    bmff_box(b"edts", &full_box(b"elst", 0, u32::from(repeat), &b))
}

fn make_av01_stsd(w: u16, h: u16, is_alpha: bool, nclx: Option<(u16, u16, u16, bool)>) -> Vec<u8> {
    let mut av01 = vec![0u8; 78];
    av01[24..26].copy_from_slice(&w.to_be_bytes());
    av01[26..28].copy_from_slice(&h.to_be_bytes());
    // Minimal av1C (marker=1, version=1, profile 0, 8-bit)
    av01.extend_from_slice(&bmff_box(b"av1C", &[0x81, 0x00, if is_alpha { 0x1c } else { 0x0c }, 0x00]));
    if let Some((cp, tc, mc, full)) = nclx {
        let mut colr = Vec::with_capacity(11);
        colr.extend_from_slice(b"nclx");
        colr.extend_from_slice(&cp.to_be_bytes());
        colr.extend_from_slice(&tc.to_be_bytes());
        colr.extend_from_slice(&mc.to_be_bytes());
        colr.push(if full { 0x80 } else { 0x00 });
        av01.extend_from_slice(&bmff_box(b"colr", &colr));
    }
    if is_alpha {
        let mut urn = ALPHA_AUX_URN.as_bytes().to_vec();
        urn.push(0);
        av01.extend_from_slice(&full_box(b"auxi", 0, 0, &urn));
    }
    let mut stsd = 1u32.to_be_bytes().to_vec();
    stsd.extend_from_slice(&bmff_box(b"av01", &av01));
    full_box(b"stsd", 0, 0, &stsd)
}

struct TrackSpec<'a> {
    id: u32,
    handler: &'a [u8; 4],
    tkhd_dur: u32,
    matrix: [i32; 9],
    elst: Option<(bool, u32)>,
    auxl: Option<u32>,
    prem: Option<u32>,
    timescale: u32,
    w: u16,
    h: u16,
    is_alpha: bool,
    nclx: Option<(u16, u16, u16, bool)>,
    sizes: &'a [u32],
    deltas: &'a [u32],
    offsets: &'a [u64],
    co64: bool,
    sync: Option<&'a [u32]>,
}

fn make_trak(s: &TrackSpec<'_>) -> Vec<u8> {
    let mut trak = make_tkhd_v0(s.id, s.tkhd_dur, s.matrix, s.w, s.h);
    if let Some((repeat, seg)) = s.elst {
        trak.extend_from_slice(&make_elst(repeat, seg));
    }
    if s.auxl.is_some() || s.prem.is_some() {
        let mut tref = Vec::new();
        if let Some(id) = s.auxl {
            tref.extend_from_slice(&bmff_box(b"auxl", &id.to_be_bytes()));
        }
        if let Some(id) = s.prem {
            tref.extend_from_slice(&bmff_box(b"prem", &id.to_be_bytes()));
        }
        trak.extend_from_slice(&bmff_box(b"tref", &tref));
    }
    let mut mdhd = vec![0u8; 20];
    mdhd[8..12].copy_from_slice(&s.timescale.to_be_bytes());
    let total: u32 = s.deltas.iter().copied().sum();
    mdhd[12..16].copy_from_slice(&total.to_be_bytes());

    let mut hdlr = vec![0u8; 21];
    hdlr[4..8].copy_from_slice(s.handler);

    let mut stts = (s.deltas.len() as u32).to_be_bytes().to_vec();
    for &d in s.deltas {
        stts.extend_from_slice(&1u32.to_be_bytes());
        stts.extend_from_slice(&d.to_be_bytes());
    }
    let mut stsc = 1u32.to_be_bytes().to_vec();
    stsc.extend_from_slice(&1u32.to_be_bytes()); // first_chunk
    stsc.extend_from_slice(&1u32.to_be_bytes()); // samples_per_chunk
    stsc.extend_from_slice(&1u32.to_be_bytes()); // sample_desc_idx

    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&(s.sizes.len() as u32).to_be_bytes());
    for &sz in s.sizes {
        stsz.extend_from_slice(&sz.to_be_bytes());
    }
    let mut stco_body = (s.offsets.len() as u32).to_be_bytes().to_vec();
    for &off in s.offsets {
        if s.co64 {
            stco_body.extend_from_slice(&off.to_be_bytes());
        } else {
            stco_body.extend_from_slice(&(off as u32).to_be_bytes());
        }
    }
    let stco = full_box(if s.co64 { b"co64" } else { b"stco" }, 0, 0, &stco_body);

    let mut stbl = make_av01_stsd(s.w, s.h, s.is_alpha, s.nclx);
    stbl.extend_from_slice(&full_box(b"stts", 0, 0, &stts));
    stbl.extend_from_slice(&full_box(b"stsc", 0, 0, &stsc));
    stbl.extend_from_slice(&full_box(b"stsz", 0, 0, &stsz));
    stbl.extend_from_slice(&stco);
    if let Some(sync) = s.sync {
        let mut stss = (sync.len() as u32).to_be_bytes().to_vec();
        for &n in sync {
            stss.extend_from_slice(&n.to_be_bytes());
        }
        stbl.extend_from_slice(&full_box(b"stss", 0, 0, &stss));
    }

    let minf = bmff_box(b"minf", &bmff_box(b"stbl", &stbl));
    let mut mdia = full_box(b"mdhd", 0, 0, &mdhd);
    mdia.extend_from_slice(&full_box(b"hdlr", 0, 0, &hdlr));
    mdia.extend_from_slice(&minf);
    trak.extend_from_slice(&bmff_box(b"mdia", &mdia));
    bmff_box(b"trak", &trak)
}

fn build_avis(
    color_samples: &[&[u8]],
    alpha_samples: Option<&[&[u8]]>,
    elst: Option<(bool, u32)>,
    tkhd_dur: u32,
    prem: bool,
    co64: bool,
) -> Vec<u8> {
    let ftyp = bmff_box(b"ftyp", b"avis\0\0\0\0avisavifmsf1");
    let c_sizes: Vec<u32> = color_samples.iter().map(|s| s.len() as u32).collect();
    let c_deltas: Vec<u32> = (0..color_samples.len()).map(|i| 100 + (i as u32) * 50).collect();
    let a_sizes: Vec<u32> = alpha_samples
        .map(|a| a.iter().map(|s| s.len() as u32).collect())
        .unwrap_or_default();
    let a_deltas: Vec<u32> = vec![100; a_sizes.len()];

    let build_moov = |base: u64| {
        let mut off = base;
        let mut c_offs = Vec::new();
        for &sz in &c_sizes {
            c_offs.push(off);
            off += u64::from(sz);
        }
        let mut a_offs = Vec::new();
        for &sz in &a_sizes {
            a_offs.push(off);
            off += u64::from(sz);
        }
        let mut moov = make_mvhd(1000, c_deltas.iter().sum());
        moov.extend_from_slice(&make_trak(&TrackSpec {
            id: 1,
            handler: b"pict",
            tkhd_dur,
            matrix: IDENTITY_MATRIX,
            elst,
            auxl: None,
            prem: (prem && alpha_samples.is_some()).then_some(2),
            timescale: 1000,
            w: 16,
            h: 8,
            is_alpha: false,
            nclx: Some((1, 13, 6, true)),
            sizes: &c_sizes,
            deltas: &c_deltas,
            offsets: &c_offs,
            co64,
            sync: Some(&[1]),
        }));
        if alpha_samples.is_some() {
            moov.extend_from_slice(&make_trak(&TrackSpec {
                id: 2,
                handler: b"auxv",
                tkhd_dur,
                matrix: IDENTITY_MATRIX,
                elst,
                auxl: Some(1),
                prem: None,
                timescale: 1000,
                w: 16,
                h: 8,
                is_alpha: true,
                nclx: None,
                sizes: &a_sizes,
                deltas: &a_deltas,
                offsets: &a_offs,
                co64,
                sync: Some(&[1]),
            }));
        }
        bmff_box(b"moov", &moov)
    };

    let probe = build_moov(0);
    let mdat_off = (ftyp.len() + probe.len() + 8) as u64;
    let moov = build_moov(mdat_off);
    assert_eq!(moov.len(), probe.len());
    let mut mdat_body = Vec::new();
    for s in color_samples {
        mdat_body.extend_from_slice(s);
    }
    if let Some(alpha) = alpha_samples {
        for s in alpha {
            mdat_body.extend_from_slice(s);
        }
    }
    [ftyp, moov, bmff_box(b"mdat", &mdat_body)].concat()
}

#[test]
fn parses_color_and_premultiplied_alpha_tracks_with_co64_and_sync_flags() {
    let bytes = build_avis(
        &[b"c000", b"c1111"],
        Some(&[b"a0", b"a11"]),
        Some((true, 250)),
        750,
        true,
        true,
    );
    let seq = read_avif_sequence(&bytes).expect("valid avis");
    assert!(seq.file_type.is_animated());
    assert!(!seq.has_meta);
    assert_eq!(seq.movie_timescale, 1000);
    assert_eq!(seq.plays, Some(3));
    assert!(seq.premultiplied_alpha);
    assert_eq!((seq.color_track.width, seq.color_track.height), (16, 8));
    assert_eq!(seq.color_track.samples.len(), 2);
    assert_eq!(seq.color_track.samples[0].slice(&bytes), Some(&b"c000"[..]));
    assert_eq!(seq.color_track.samples[1].slice(&bytes), Some(&b"c1111"[..]));
    assert_eq!(seq.color_track.samples[0].duration_ticks, 100);
    assert_eq!(seq.color_track.samples[1].duration_ticks, 150);
    assert!(seq.color_track.samples[0].is_sync);
    assert!(!seq.color_track.samples[1].is_sync);
    assert_eq!(seq.color_track.nclx().unwrap().transfer_characteristics, 13);

    let alpha = seq.alpha_track.expect("alpha track");
    assert_eq!(alpha.samples.len(), 2);
    assert_eq!(alpha.samples[0].slice(&bytes), Some(&b"a0"[..]));
    assert_eq!(alpha.samples[1].slice(&bytes), Some(&b"a11"[..]));
}

#[test]
fn computes_loop_counts_from_elst_and_tkhd_duration() {
    let no_elst = build_avis(&[b"a", b"b"], None, None, 250, false, false);
    assert_eq!(read_avif_sequence(&no_elst).unwrap().plays, None);

    let once = build_avis(&[b"a", b"b"], None, Some((false, 250)), 250, false, false);
    assert_eq!(read_avif_sequence(&once).unwrap().plays, Some(1));

    let twice = build_avis(&[b"a", b"b"], None, Some((true, 250)), 500, false, false);
    assert_eq!(read_avif_sequence(&twice).unwrap().plays, Some(2));

    let infinite = build_avis(&[b"a", b"b"], None, Some((true, 250)), u32::MAX, false, false);
    assert_eq!(read_avif_sequence(&infinite).unwrap().plays, None);
}

#[test]
fn rejects_missing_avis_brand_mismatched_alpha_and_out_of_mdat_samples() {
    let still = bmff_box(b"ftyp", b"avif\0\0\0\0avif");
    assert!(matches!(read_avif_sequence(&still), Err(AvifError::InvalidSignature(_))));

    let no_moov = bmff_box(b"ftyp", b"avis\0\0\0\0avis");
    assert_eq!(read_avif_sequence(&no_moov), Err(AvifError::MissingBox("moov")));

    let mismatch = build_avis(&[b"a", b"b"], Some(&[b"x"]), None, 250, false, false);
    assert!(matches!(read_avif_sequence(&mismatch), Err(AvifError::InvalidBox(_))));

    // Enforce max_samples and max_item_bytes (overlapping-sample amplification guard).
    let two = build_avis(&[b"abcd", b"efgh"], None, None, 250, false, false);
    let tight_samples = SequenceLimits::new().with_max_samples(1);
    assert!(matches!(
        read_avif_sequence_with_limits(&two, tight_samples),
        Err(AvifError::LimitExceeded(_))
    ));
    let tight_bytes = SequenceLimits::new()
        .with_parse_limits(ParseLimits::new().with_max_item_bytes(7));
    assert!(matches!(
        read_avif_sequence_with_limits(&two, tight_bytes),
        Err(AvifError::LimitExceeded(_))
    ));

    // Corrupt stco offset to point at byte 0 (inside ftyp, outside mdat).
    let mut bad = two.clone();
    let pos = bad.windows(4).position(|w| w == b"stco").unwrap();
    bad[pos + 12..pos + 16].copy_from_slice(&0u32.to_be_bytes());
    assert!(matches!(read_avif_sequence(&bad), Err(AvifError::InvalidLocation(_))));
}
