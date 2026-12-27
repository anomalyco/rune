use super::*;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures").join(name)).unwrap()
}

/// A WAV's rate, channels and samples, checking its sizes agree with the file.
fn read(path: &Path) -> (u32, u16, Vec<i16>) {
    let b = std::fs::read(path).unwrap();
    let u32_at = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    assert_eq!((&b[..4], &b[8..16], &b[36..40]), (&b"RIFF"[..], &b"WAVEfmt "[..], &b"data"[..]));
    assert_eq!((u32_at(4) as usize, u32_at(40) as usize), (b.len() - 8, b.len() - 44));
    let samples = b[44..].chunks(2).map(|s| i16::from_le_bytes([s[0], s[1]])).collect();
    (u32_at(24), u16::from_le_bytes([b[22], b[23]]), samples)
}

/// Each fixture is 0.5 s of a 440 Hz sine.
#[test]
fn decodes_ogg_vorbis_ogg_opus_and_webm_opus() {
    for (name, rate, channels) in [("sine-vorbis.ogg", 22_050, 2), ("sine-opus.ogg", 48_000, 1), ("sine-opus.webm", 48_000, 1)] {
        let bytes = fixture(name);
        assert!(sniff(&bytes), "{name}");
        let wav = Wav::decode(bytes).unwrap_or_else(|e| panic!("{name}: {e}"));
        let (got_rate, got_channels, samples) = read(wav.path());
        assert_eq!((got_rate, got_channels), (rate, channels), "{name}");
        let duration = samples.len() as f64 / channels as f64 / rate as f64;
        assert!((duration - 0.5).abs() < 0.03, "{name}: {duration}");
        if name == "sine-opus.ogg" {
            assert_eq!(samples.len(), 24_000, "Ogg's pre-skip and end trim, each applied once");
        }
        // A sine, not silence: 1/8 amplitude (lavfi's default), RMS ~0.09.
        let mid = &samples[samples.len() / 4..samples.len() * 3 / 4];
        let rms = (mid.iter().map(|&s| { let x = s as f64 / 32768.0; x * x }).sum::<f64>() / mid.len() as f64).sqrt();
        assert!((0.05..0.6).contains(&rms), "{name}: rms {rms}");
        let path = wav.path().to_owned();
        drop(wav);
        assert!(!path.exists(), "{name}: removed on drop");
    }
}

#[test]
fn a_clip_too_long_for_a_wav_fails_clearly() {
    assert!(header(48_000, 2, MAX_SAMPLES).is_ok());
    let e = header(48_000, 2, MAX_SAMPLES + 1).unwrap_err();
    assert!(e.contains("too long"), "{e}");
    assert!(header(48_000, 2, u64::MAX).is_err());
}

#[test]
fn rejects_what_isnt_ogg_or_webm() {
    assert!(!sniff(b"RIFF\0\0\0\0WAVE"));
    assert!(Wav::decode(b"OggS but not really".to_vec()).is_err());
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

fn build_opus_ebml(head: &[u8], blocks: &[u8]) -> Vec<u8> {
    let mut hdr = Vec::new();
    for (id, body) in [
        (&[0x42, 0x86][..], &[1u8][..]),
        (&[0x42, 0xF7], &[1]),
        (&[0x42, 0xF2], &[4]),
        (&[0x42, 0xF3], &[8]),
        (&[0x42, 0x82], b"matroska"),
    ] {
        hdr.extend_from_slice(&ebml_elem(id, body));
    }
    let info = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
    let mut audio = ebml_elem(&[0xB5], &48_000.0f64.to_be_bytes());
    audio.extend_from_slice(&ebml_elem(&[0x9F], &[1]));
    audio.extend_from_slice(&ebml_elem(&[0x62, 0x64], &[16]));
    let mut track = ebml_elem(&[0xD7], &[1]);
    track.extend_from_slice(&ebml_elem(&[0x83], &[2]));
    track.extend_from_slice(&ebml_elem(&[0x86], b"A_OPUS"));
    track.extend_from_slice(&ebml_elem(&[0x63, 0xA2], head));
    track.extend_from_slice(&ebml_elem(&[0xE1], &audio));
    let mut cluster = ebml_elem(&[0xE7], &[0]);
    cluster.extend_from_slice(blocks);
    let mut seg = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &info);
    seg.extend_from_slice(&ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &ebml_elem(&[0xAE], &track)));
    seg.extend_from_slice(&ebml_elem(&[0x1F, 0x43, 0xB6, 0x75], &cluster));
    let mut file = ebml_elem(&EBML_MAGIC, &hdr);
    file.extend_from_slice(&ebml_elem(&[0x18, 0x53, 0x80, 0x67], &seg));
    file
}

#[test]
fn ebml_multilace_discard_padding_spans_laces_without_leaking() {
    let ogg = fixture("sine-opus.ogg");
    let mut reader = OggPacketReader::new(&ogg);
    let mut pkts = Vec::new();
    while let Some(pkt) = reader.next_packet().unwrap() {
        pkts.push(pkt.data);
    }
    // Fixed-laced 2 x 960-frame Opus block (pre_skip = 312 -> 1,608 frames); DiscardPadding =
    // +25 ms (1,200 frames) trims all of lace 1 and 240 frames of lace 0, leaving 408 frames.
    let mut laced = vec![1u8];
    laced.extend_from_slice(&pkts[2]);
    laced.extend_from_slice(&pkts[2]);
    let mut blk = vec![0x81, 0x00, 0x00, 0x04];
    blk.extend_from_slice(&laced);
    let mut bg = ebml_elem(&[0xA1], &blk);
    bg.extend_from_slice(&ebml_elem(&[0x75, 0xA2], &25_000_000i32.to_be_bytes()));
    let wav = Wav::decode(build_opus_ebml(&pkts[0], &ebml_elem(&[0xA0], &bg))).unwrap();
    let (rate, channels, samples) = read(wav.path());
    assert_eq!((rate, channels, samples.len()), (48_000, 1, 408));

    // Negative DiscardPadding exceeding a 2-lace block must not leak into the following block.
    let mut buf = EbmlBlockBuffer::new(1, false, 0);
    let mut emitted = Vec::new();
    let mut sink = |chunk: &[i16]| {
        emitted.extend_from_slice(chunk);
        Ok(())
    };
    let lace = vec![0.5f32; 960];
    buf.begin_block(1, &mut sink).unwrap();
    buf.push_packet(&lace, 960, Some(-50_000_000), 48_000);
    buf.begin_block(1, &mut sink).unwrap();
    buf.push_packet(&lace, 960, None, 48_000);
    buf.begin_block(2, &mut sink).unwrap();
    buf.push_packet(&lace, 960, None, 48_000);
    buf.flush(&mut sink).unwrap();
    assert_eq!(emitted.len(), 960);
}

struct TestSandbox(PathBuf);

impl TestSandbox {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rune-foreign-test-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestSandbox {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

#[test]
fn wav_decode_uses_private_random_dir_and_cleans_up_on_drop_and_error() {
    let sandbox = TestSandbox::new("private-dir");
    let bytes = fixture("sine-opus.ogg");

    let wav1 = Wav::decode_in(sandbox.path(), bytes.clone(), None).unwrap();
    let wav2 = Wav::decode_in(sandbox.path(), bytes, None).unwrap();

    let dir1 = wav1.path().parent().unwrap().to_owned();
    let dir2 = wav2.path().parent().unwrap().to_owned();
    let path1 = wav1.path().to_owned();
    let path2 = wav2.path().to_owned();

    assert_ne!(dir1, sandbox.path().join("rune-audio"), "must not use shared rune-audio dir");
    assert_ne!(dir1, dir2, "each clip gets its own private temp dir");
    assert_ne!(path1.file_name(), path2.file_name(), "random wav filenames");

    let dir1_name = dir1.file_name().unwrap().to_str().unwrap();
    assert!(
        dir1_name.starts_with(&format!("{DIR_PREFIX}{}-", std::process::id())),
        "unexpected private dir name: {dir1_name}"
    );
    let file1_name = path1.file_name().unwrap().to_str().unwrap();
    assert!(file1_name.ends_with(".wav"), "{file1_name}");
    assert_ne!(file1_name, format!("{}-0.wav", std::process::id()));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let dir_meta = std::fs::symlink_metadata(&dir1).unwrap();
        assert!(!dir_meta.file_type().is_symlink() && dir_meta.is_dir());
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);

        let file_meta = std::fs::symlink_metadata(&path1).unwrap();
        assert!(!file_meta.file_type().is_symlink() && file_meta.is_file());
        assert_eq!(file_meta.permissions().mode() & 0o777, 0o600);
    }

    drop(wav1);
    drop(wav2);
    assert!(!path1.exists(), "wav1 removed on drop");
    assert!(!dir1.exists(), "private dir1 removed on drop");
    assert!(!path2.exists(), "wav2 removed on drop");
    assert!(!dir2.exists(), "private dir2 removed on drop");

    // A failed decode must not leave either the file or its private directory behind.
    assert!(Wav::decode_in(sandbox.path(), b"OggS but not really".to_vec(), None).is_err());
    assert_eq!(std::fs::read_dir(sandbox.path()).unwrap().count(), 0);
}

#[cfg(unix)]
#[test]
fn wav_decode_ignores_preexisting_symlinks_and_preserves_victim_files() {
    use std::os::unix::fs::symlink;
    use std::time::Duration;

    let sandbox = TestSandbox::new("symlink-safe");
    let victim = sandbox.path().join("victim");
    std::fs::create_dir(&victim).unwrap();
    let victim_wav = victim.join("0123456789abcdef.wav");
    let victim_txt = victim.join("notes.txt");
    let old_time = rune_core::time::system_now() - Duration::from_secs(48 * 60 * 60);
    for p in [&victim_wav, &victim_txt] {
        let mut f = std::fs::File::create(p).unwrap();
        f.write_all(b"keep-me").unwrap();
        f.set_modified(old_time).unwrap();
    }

    let shared_link = sandbox.path().join("rune-audio");
    let prefixed_link = sandbox.path().join("rune-audio-99999-deadbeef01234567");
    symlink(&victim, &shared_link).unwrap();
    symlink(&victim, &prefixed_link).unwrap();

    let wav = Wav::decode_in(sandbox.path(), fixture("sine-opus.ogg"), None).unwrap();
    assert_ne!(wav.path().parent().unwrap(), shared_link.as_path());
    assert_ne!(wav.path().parent().unwrap(), prefixed_link.as_path());
    assert!(std::fs::symlink_metadata(&shared_link).unwrap().file_type().is_symlink());
    assert!(std::fs::symlink_metadata(&prefixed_link).unwrap().file_type().is_symlink());
    assert_eq!(std::fs::read(&victim_wav).unwrap(), b"keep-me");
    assert_eq!(std::fs::read(&victim_txt).unwrap(), b"keep-me");
}

#[cfg(unix)]
#[test]
fn open_new_private_file_refuses_symlinks_and_existing_files_without_truncating() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let sandbox = TestSandbox::new("open-new");
    let victim = sandbox.path().join("victim.txt");
    std::fs::write(&victim, b"do-not-overwrite").unwrap();

    let live_link = sandbox.path().join("live.wav");
    symlink(&victim, &live_link).unwrap();
    let err = open_new_private_file(&live_link).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-overwrite");
    assert!(std::fs::symlink_metadata(&live_link).unwrap().file_type().is_symlink());

    let missing = sandbox.path().join("missing.txt");
    let dangling_link = sandbox.path().join("dangling.wav");
    symlink(&missing, &dangling_link).unwrap();
    let err = open_new_private_file(&dangling_link).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert!(!missing.exists(), "dangling symlink target must not be created");
    assert!(std::fs::symlink_metadata(&dangling_link).unwrap().file_type().is_symlink());

    let err = open_new_private_file(&victim).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&victim).unwrap(), b"do-not-overwrite");

    let fresh = sandbox.path().join("fresh.wav");
    let _file = open_new_private_file(&fresh).unwrap();
    let mode = std::fs::symlink_metadata(&fresh).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
}

#[cfg(unix)]
#[test]
fn sweep_dir_rejects_symlinks_non_private_modes_and_wrong_owner() {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _, symlink};
    use std::time::Duration;

    let sandbox = TestSandbox::new("sweep-dir");
    let old_time = rune_core::time::system_now() - Duration::from_secs(48 * 60 * 60);

    let make_aged_file = |path: &Path, mode: u32| {
        let mut f = open_new_private_file(path).unwrap();
        f.write_all(b"data").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        f.set_modified(old_time).unwrap();
    };

    let victim_dir = sandbox.path().join("victim-dir");
    std::fs::DirBuilder::new().mode(0o700).create(&victim_dir).unwrap();
    let owner = std::fs::symlink_metadata(&victim_dir).unwrap().uid();
    let victim_wav = victim_dir.join("0123456789abcdef.wav");
    make_aged_file(&victim_wav, 0o600);

    // 1. Symlink directory must never be followed.
    let dir_link = sandbox.path().join("link-dir");
    symlink(&victim_dir, &dir_link).unwrap();
    sweep_dir(&dir_link, owner, STALE_AGE);
    assert!(victim_wav.exists(), "symlink target file must not be deleted");

    // 2. Wrong expected owner must be rejected.
    sweep_dir(&victim_dir, owner.wrapping_add(1), STALE_AGE);
    assert!(victim_wav.exists(), "dir with mismatched owner must not be swept");

    // 3. Non-private (0o755) directory must be rejected.
    let wide_dir = sandbox.path().join("wide-dir");
    std::fs::DirBuilder::new().mode(0o755).create(&wide_dir).unwrap();
    std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wide_wav = wide_dir.join("0123456789abcdef.wav");
    make_aged_file(&wide_wav, 0o600);
    sweep_dir(&wide_dir, owner, STALE_AGE);
    assert!(wide_wav.exists(), "non-0700 directory must not be swept");

    // 4. Legitimate 0o700 owned directory: delete only aged 0o600 regular <16-hex>.wav files.
    let private_dir = sandbox.path().join("private-dir");
    std::fs::DirBuilder::new().mode(0o700).create(&private_dir).unwrap();
    let stale_wav = private_dir.join("0000000000000001.wav");
    let fresh_wav = private_dir.join("0000000000000002.wav");
    let world_wav = private_dir.join("0000000000000003.wav");
    let custom_wav = private_dir.join("custom.wav");
    let stale_txt = private_dir.join("note.txt");
    let link_wav = private_dir.join("0000000000000004.wav");
    make_aged_file(&stale_wav, 0o600);
    open_new_private_file(&fresh_wav).unwrap().write_all(b"new").unwrap();
    make_aged_file(&world_wav, 0o644);
    make_aged_file(&custom_wav, 0o600);
    make_aged_file(&stale_txt, 0o600);
    symlink(&victim_wav, &link_wav).unwrap();

    sweep_dir(&private_dir, owner, STALE_AGE);
    assert!(!stale_wav.exists(), "aged private <16-hex>.wav should be swept");
    assert!(fresh_wav.exists(), "fresh .wav must remain");
    assert!(world_wav.exists(), "non-0600 .wav must not be swept");
    assert!(custom_wav.exists(), "non-matching .wav filename must not be swept");
    assert!(stale_txt.exists(), "non-.wav file must not be swept");
    assert!(std::fs::symlink_metadata(&link_wav).unwrap().file_type().is_symlink());
    assert!(victim_wav.exists(), "symlinked .wav target must not be deleted");
}

#[cfg(unix)]
#[test]
fn sweep_stale_dirs_removes_only_aged_owned_private_prefixed_dirs() {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _, symlink};
    use std::time::Duration;

    let sandbox = TestSandbox::new("sweep-stale");

    let stale_dir = sandbox.path().join("rune-audio-1-0000000000000001");
    std::fs::DirBuilder::new().mode(0o700).create(&stale_dir).unwrap();
    let owner = std::fs::symlink_metadata(&stale_dir).unwrap().uid();
    open_new_private_file(&stale_dir.join("aaaaaaaaaaaaaaaa.wav"))
        .unwrap()
        .write_all(b"old")
        .unwrap();

    let wide_dir = sandbox.path().join("rune-audio-2-0000000000000002");
    std::fs::DirBuilder::new().mode(0o755).create(&wide_dir).unwrap();
    std::fs::set_permissions(&wide_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    let wide_wav = wide_dir.join("bbbbbbbbbbbbbbbb.wav");
    open_new_private_file(&wide_wav).unwrap().write_all(b"keep").unwrap();

    let victim_dir = sandbox.path().join("victim");
    std::fs::DirBuilder::new().mode(0o700).create(&victim_dir).unwrap();
    let victim_wav = victim_dir.join("cccccccccccccccc.wav");
    open_new_private_file(&victim_wav).unwrap().write_all(b"keep").unwrap();
    let link_dir = sandbox.path().join("rune-audio-3-0000000000000003");
    symlink(&victim_dir, &link_dir).unwrap();

    let active_dir = sandbox.path().join("rune-audio-4-0000000000000004");
    std::fs::DirBuilder::new().mode(0o700).create(&active_dir).unwrap();
    let active_wav = active_dir.join("dddddddddddddddd.wav");
    open_new_private_file(&active_wav).unwrap().write_all(b"active").unwrap();

    let unrelated_dir = sandbox.path().join("other-dir");
    std::fs::DirBuilder::new().mode(0o700).create(&unrelated_dir).unwrap();
    let unrelated_wav = unrelated_dir.join("eeeeeeeeeeeeeeee.wav");
    open_new_private_file(&unrelated_wav).unwrap().write_all(b"other").unwrap();

    let arbitrary_prefixed_dir = sandbox.path().join("rune-audio-1-stale");
    std::fs::DirBuilder::new().mode(0o700).create(&arbitrary_prefixed_dir).unwrap();
    let arbitrary_prefixed_wav = arbitrary_prefixed_dir.join("ffffffffffffffff.wav");
    open_new_private_file(&arbitrary_prefixed_wav).unwrap().write_all(b"keep").unwrap();

    std::thread::sleep(Duration::from_millis(15));
    sweep_stale_dirs(sandbox.path(), owner, &active_dir, Duration::from_millis(1));

    assert!(!stale_dir.exists(), "aged private generated rune-audio dir should be removed");
    assert!(wide_wav.exists(), "non-private dir must not be swept");
    assert!(std::fs::symlink_metadata(&link_dir).unwrap().file_type().is_symlink());
    assert!(victim_wav.exists(), "symlinked dir target must not be swept");
    assert!(active_wav.exists(), "skip dir must not be swept");
    assert!(unrelated_wav.exists(), "unrelated dir must not be swept");
    assert!(arbitrary_prefixed_wav.exists(), "arbitrary rune-audio-* dir must not be swept");
}

#[test]
fn wav_decode_default_uses_private_non_shared_dir_and_cleans_up() {
    let wav = Wav::decode(fixture("sine-opus.ogg")).unwrap();
    let path = wav.path().to_owned();
    let parent = path.parent().unwrap().to_owned();
    assert_ne!(parent.file_name().and_then(|n| n.to_str()), Some("rune-audio"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(std::fs::symlink_metadata(&parent).unwrap().permissions().mode() & 0o777, 0o700);
        assert_eq!(std::fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    drop(wav);
    assert!(!path.exists(), "wav removed on drop");
    assert!(!parent.exists(), "private parent dir removed on drop");
}

#[test]
fn generated_temp_name_matchers_reject_arbitrary_names() {
    assert!(is_generated_dir_name("rune-audio-42-0123456789abcdef"));
    assert!(is_generated_dir_name("rune-audio-0-aaaaaaaaaaaaaaaa"));
    for bad in [
        "rune-audio",
        "rune-audio-",
        "rune-audio-42",
        "rune-audio--0123456789abcdef",
        "rune-audio-+42-0123456789abcdef",
        "rune-audio-abc-0123456789abcdef",
        "rune-audio-99999999999999999999-0123456789abcdef",
        "rune-audio-42-0123456789abcde",
        "rune-audio-42-0123456789abcdef0",
        "rune-audio-42-0123456789ABCDEF",
        "rune-audio-42-0123456789abcdeg",
        "rune-audio-42-01234567-89abcdef",
        "rune-audio-user-notes",
    ] {
        assert!(!is_generated_dir_name(bad), "should reject dir name: {bad}");
    }

    assert!(is_generated_wav_name("0123456789abcdef.wav"));
    for bad in [
        "clip.wav",
        ".wav",
        "0123456789abcde.wav",
        "0123456789abcdef0.wav",
        "0123456789ABCDEF.wav",
        "0123456789abcdeg.wav",
        "0123456789abcdef.WAV",
        "0123456789abcdef.txt",
        "0123456789abcdef.wav.bak",
    ] {
        assert!(!is_generated_wav_name(bad), "should reject wav name: {bad}");
    }
}
