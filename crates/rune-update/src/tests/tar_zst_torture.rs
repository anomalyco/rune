//! Adversarial wire-format, bomb, symlink-confinement, and packer round-trip torture suite
//! for `rune_update::tar_zst`.

#![forbid(unsafe_code)]

use std::fs;
use std::io::Write as _;
use std::path::Path;

use crate::tar_zst::{self, ErrorKind, Hooks, MAX_WINDOW_LOG, Policy};
use crate::tests::rng::TempDir;

struct TarBuilder {
    raw: Vec<u8>,
}

impl TarBuilder {
    fn new() -> Self {
        Self { raw: Vec::new() }
    }

    fn push_raw_header(
        &mut self,
        name: &[u8],
        linkname: &[u8],
        mode: u32,
        size: u64,
        typeflag: u8,
        prefix: &[u8],
    ) {
        let mut h = [0u8; 512];
        h[..name.len().min(100)].copy_from_slice(&name[..name.len().min(100)]);
        write_octal(&mut h[100..108], u64::from(mode));
        write_octal(&mut h[108..116], 0);
        write_octal(&mut h[116..124], 0);
        write_octal(&mut h[124..136], size);
        write_octal(&mut h[136..148], 0);
        h[148..156].fill(b' ');
        h[156] = typeflag;
        h[157..157 + linkname.len().min(100)].copy_from_slice(&linkname[..linkname.len().min(100)]);
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[345..345 + prefix.len().min(155)].copy_from_slice(&prefix[..prefix.len().min(155)]);
        let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
        let sum_str = format!("{sum:06o}\0 ");
        h[148..156].copy_from_slice(sum_str.as_bytes());
        self.raw.extend_from_slice(&h);
    }

    fn push_padded(&mut self, data: &[u8]) {
        self.raw.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        self.raw.resize(self.raw.len() + pad, 0);
    }

    fn file(mut self, name: &str, mode: u32, data: &[u8]) -> Self {
        self.push_raw_header(name.as_bytes(), b"", mode, data.len() as u64, b'0', b"");
        self.push_padded(data);
        self
    }

    fn dir(mut self, name: &str, mode: u32) -> Self {
        self.push_raw_header(name.as_bytes(), b"", mode, 0, b'5', b"");
        self
    }

    #[cfg(unix)]
    fn symlink(mut self, name: &str, target: &str) -> Self {
        self.push_raw_header(name.as_bytes(), target.as_bytes(), 0o777, 0, b'2', b"");
        self
    }

    fn special(mut self, name: &str, linkname: &str, typeflag: u8) -> Self {
        self.push_raw_header(
            name.as_bytes(),
            linkname.as_bytes(),
            0o644,
            0,
            typeflag,
            b"",
        );
        self
    }

    fn pax(mut self, records: &[(&str, &str)]) -> Self {
        let mut body = Vec::new();
        for &(k, v) in records {
            let tail = format!(" {k}={v}\n");
            let mut total = tail.len() + 1;
            loop {
                let next = total.to_string().len() + tail.len();
                if next == total {
                    break;
                }
                total = next;
            }
            body.extend_from_slice(format!("{total}{tail}").as_bytes());
        }
        self.push_raw_header(b"PaxHeader", b"", 0o644, body.len() as u64, b'x', b"");
        self.push_padded(&body);
        self
    }

    fn gnu_long(mut self, typeflag: u8, payload: &[u8]) -> Self {
        let mut with_nul = payload.to_vec();
        with_nul.push(0);
        self.push_raw_header(
            b"././@LongLink",
            b"",
            0o644,
            with_nul.len() as u64,
            typeflag,
            b"",
        );
        self.push_padded(&with_nul);
        self
    }

    fn finish_tar(mut self) -> Vec<u8> {
        self.raw.resize(self.raw.len() + 1024, 0);
        self.raw
    }

    fn finish_zst(self) -> Vec<u8> {
        compress_zst(&self.finish_tar(), 1, MAX_WINDOW_LOG)
    }
}

fn write_octal(field: &mut [u8], value: u64) {
    let width = field.len() - 1;
    let s = format!("{value:0width$o}");
    let bytes = s.as_bytes();
    let start = bytes.len().saturating_sub(width);
    field[..width].copy_from_slice(&bytes[start..]);
    field[width] = 0;
}

fn compress_zst(tar_bytes: &[u8], level: i32, window_log: u32) -> Vec<u8> {
    let mut enc = rune_zstd::Encoder::new(Vec::new(), level);
    enc.window_log(window_log).unwrap();
    enc.write_all(tar_bytes).unwrap();
    // Flush before finishing so non-empty streams emit a streaming header with an explicit
    // `Window_Descriptor` instead of eliding it into a single-segment header (matching libzstd
    // without a pledged source size, as required by the `window_log = 24` bomb test).
    enc.flush().unwrap();
    enc.finish().unwrap()
}

fn expect_format_err(bytes: &[u8], policy: Policy<'_>, label: &str) {
    let dir = TempDir::new("tz-reject");
    let err = tar_zst::unpack_with(bytes, dir.path(), policy, Hooks::default())
        .expect_err(&format!("expected rejection for {label}"));
    assert!(
        matches!(err.kind(), ErrorKind::Format(_)),
        "expected Format error for {label}, got {err:?}"
    );
}

#[test]
fn tar_zst_rejects_traversal_absolute_drive_reserved_and_control_paths() {
    let always_bad_paths = [
        "../evil.txt",
        "a/../../evil.txt",
        "a/../b.txt",
        "/etc/passwd",
        "///abs/file",
        "foo\\bar.txt",
        "bad\x01ctrl.txt",
    ];
    for p in always_bad_paths {
        let zst = TarBuilder::new().file(p, 0o644, b"x").finish_zst();
        expect_format_err(&zst, Policy::default(), p);
    }
    let portable_bad_paths = [
        "C:foo.txt",
        "C:/foo.txt",
        "d:nested/bar",
        "dir/CON",
        "PRN",
        "AUX.txt",
        "NUL.tar.gz",
        "COM1",
        "LPT9.bin",
        "con.txt",
        "trail.",
        "trail ",
        "has:colon",
        "a<b",
        "a|b",
    ];
    let portable_policy = Policy {
        portable_names: true,
        ..Policy::default()
    };
    for p in portable_bad_paths {
        let zst = TarBuilder::new().file(p, 0o644, b"x").finish_zst();
        expect_format_err(&zst, portable_policy, p);
        #[cfg(windows)]
        expect_format_err(&zst, Policy::default(), p);
    }

    // Embedded NUL inside PAX path override.
    let pax_nul = TarBuilder::new()
        .pax(&[("path", "good\0evil.txt")])
        .file("placeholder", 0o644, b"x")
        .finish_zst();
    expect_format_err(&pax_nul, Policy::default(), "pax embedded NUL");

    // PAX path traversal override.
    let pax_trav = TarBuilder::new()
        .pax(&[("path", "a/../../escape.txt")])
        .file("safe.txt", 0o644, b"x")
        .finish_zst();
    expect_format_err(&pax_trav, Policy::default(), "pax traversal");

    // GNU long path traversal override.
    let gnu_trav = TarBuilder::new()
        .gnu_long(b'L', b"a/../../gnu_escape.txt")
        .file("safe.txt", 0o644, b"x")
        .finish_zst();
    expect_format_err(&gnu_trav, Policy::default(), "gnu long traversal");
}

#[test]
fn tar_zst_rejects_special_types_duplicates_and_conflicts() {
    for &(label, tf) in &[
        ("hardlink", b'1'),
        ("char device", b'3'),
        ("block device", b'4'),
        ("fifo", b'6'),
        ("unknown", b'9'),
    ] {
        let zst = TarBuilder::new().special("node", "target", tf).finish_zst();
        expect_format_err(&zst, Policy::default(), label);
    }

    // Duplicate regular file.
    let dup_file = TarBuilder::new()
        .file("a.txt", 0o644, b"1")
        .file("a.txt", 0o644, b"2")
        .finish_zst();
    expect_format_err(&dup_file, Policy::default(), "duplicate file");

    // Directory then file at same path.
    let dir_then_file = TarBuilder::new()
        .dir("collide/", 0o755)
        .file("collide", 0o644, b"x")
        .finish_zst();
    #[cfg(not(windows))]
    expect_format_err(&dir_then_file, Policy::default(), "dir then file");
    #[cfg(windows)]
    {
        // On Windows, `create_new` over an existing directory returns `ERROR_ACCESS_DENIED`
        // (`PermissionDenied`) rather than `AlreadyExists`. Verify both the error targets
        // `collide` and the existing directory was preserved untouched.
        let conflict_dir = TempDir::new("tz-reject-dir-then-file");
        let err = tar_zst::unpack_with(
            dir_then_file.as_slice(),
            conflict_dir.path(),
            Policy::default(),
            Hooks::default(),
        )
        .expect_err("expected rejection for dir then file");
        assert!(
            matches!(err.kind(), ErrorKind::Format(_))
                || matches!(
                    err.kind(),
                    ErrorKind::Write { context, source }
                        if context.contains("collide")
                            && matches!(
                                source.kind(),
                                std::io::ErrorKind::PermissionDenied
                                    | std::io::ErrorKind::AlreadyExists
                            )
                ),
            "expected Format or collide-targeted conflict Write error on Windows, got {err:?}"
        );
        assert!(
            conflict_dir.path().join("collide").is_dir(),
            "conflicting directory must remain intact"
        );
    }

    // File then directory at same path.
    let file_then_dir = TarBuilder::new()
        .file("collide", 0o644, b"x")
        .dir("collide/", 0o755)
        .finish_zst();
    expect_format_err(&file_then_dir, Policy::default(), "file then dir");
}

#[cfg(unix)]
#[test]
fn tar_zst_rejects_symlink_escapes_chains_cycles_and_midstream_writes() {
    let allow_sym = Policy {
        symlinks: true,
        ..Policy::default()
    };

    // Disallowed when symlinks == false (explicit opt-out or Policy::strict_bundle).
    let dis = TarBuilder::new().symlink("ok", "target").finish_zst();
    expect_format_err(
        &dis,
        Policy {
            symlinks: false,
            ..Policy::default()
        },
        "disallowed symlink",
    );

    // Policy::default() allows safe intra-root Unix symlinks and POSIX bundle filenames.
    let ok_unix = TarBuilder::new()
        .file("lib/libfoo.so.1.2.3", 0o755, b"elf")
        .symlink("lib/libfoo.so.1", "libfoo.so.1.2.3")
        .file("data/aux.txt", 0o644, b"posix-ok")
        .finish_zst();
    let ok_out = TempDir::new("tz-default-unix");
    tar_zst::unpack_slice(&ok_unix, ok_out.path(), Policy::default()).unwrap();
    assert_eq!(
        fs::read_link(ok_out.join("lib/libfoo.so.1")).unwrap(),
        Path::new("libfoo.so.1.2.3")
    );
    assert_eq!(fs::read(ok_out.join("data/aux.txt")).unwrap(), b"posix-ok");

    // Direct escape & absolute target.
    let direct = TarBuilder::new().symlink("esc", "../outside").finish_zst();
    expect_format_err(&direct, allow_sym, "direct symlink escape");
    let abs = TarBuilder::new().symlink("abs", "/etc/passwd").finish_zst();
    expect_format_err(&abs, allow_sym, "absolute symlink target");

    // Multi-hop escape: a/l1 -> ../b/l2, b/l2 -> ../../outside (each individually in-root if not chained? Actually b/l2 -> ../.. escapes on single check; craft two-hop where each single link stays in-root!).
    // a/b/l1 -> ../l2 (depth 2 -> 1), a/l2 -> ../x (depth 1 -> 0), wait: make a/l1 -> c/l2 (depth 1 -> 2), c/l2 -> ../../x (depth 1 -> -1 rejected).
    // Genuine multi-hop where each link alone is valid:
    // l1 at root -> a/b (depth 0 -> 2); a/b/l2 -> ../.. (depth 2 -> 0); combined through directory symlink:
    // sub -> a/b (depth 0 -> 2); a/b -> ../.. (Wait: a/b depth 1 -> -1).
    // Classic 2-hop escape:
    // 1) a/d1/s1 -> ../../x  (depth 2 -> 0, valid alone!)
    // 2) dirlink -> a/d1     (depth 0 -> 2, valid alone!)
    // Wait: resolving `dirlink/s1` stays at depth 0; to escape root:
    // 1) a/b/hop -> ../..    (depth 2 -> 0, valid alone!)
    // 2) shallow -> a/b/hop/.. (wait: single check counts .. = 1, depth 0+3-1=2 valid alone! Resolving shallow: a/b/hop -> root, then `..` ESCAPES ROOT!)
    let multi_hop = TarBuilder::new()
        .symlink("a/b/hop", "../..")
        .symlink("shallow", "a/b/hop/..")
        .finish_zst();
    expect_format_err(&multi_hop, allow_sym, "multi-hop symlink escape");

    // Case-folded multi-hop escape (APFS protection even on Linux!).
    let case_hop = TarBuilder::new()
        .symlink("A/B/Hop", "../..")
        .symlink("shallow", "a/b/hop/..")
        .finish_zst();
    expect_format_err(&case_hop, allow_sym, "case-folded multi-hop symlink escape");

    // Symlink cycle: a -> b, b -> a.
    let cycle = TarBuilder::new()
        .symlink("a", "b")
        .symlink("b", "a")
        .finish_zst();
    expect_format_err(&cycle, allow_sym, "symlink cycle");

    // Mid-stream symlink write attack: symlink `dir -> real` followed by `dir/pwn.txt`.
    let midstream = TarBuilder::new()
        .dir("real/", 0o755)
        .symlink("dir", "real")
        .file("dir/pwn.txt", 0o644, b"pwned")
        .finish_zst();
    expect_format_err(&midstream, allow_sym, "mid-stream symlink write");

    // Case-variant mid-stream symlink write (`dir` then `DIR/pwn.txt`).
    let midstream_case = TarBuilder::new()
        .dir("real/", 0o755)
        .symlink("dir", "real")
        .file("DIR/pwn.txt", 0o644, b"pwned")
        .finish_zst();
    expect_format_err(
        &midstream_case,
        allow_sym,
        "case-variant mid-stream symlink write",
    );

    // Valid intra-root symlink succeeds!
    let valid = TarBuilder::new()
        .file("bin/app", 0o755, b"elf")
        .symlink("current", "bin/app")
        .finish_zst();
    let out = TempDir::new("tz-sym-ok");
    tar_zst::unpack_slice(&valid, out.path(), allow_sym).unwrap();
    assert_eq!(fs::read(out.join("current")).unwrap(), b"elf");
}

#[cfg(unix)]
#[test]
fn tar_zst_strips_setuid_setgid_sticky_and_world_write_bits() {
    use std::os::unix::fs::PermissionsExt as _;

    let zst = TarBuilder::new()
        .file("exec.bin", 0o4777, b"exe")
        .file("owner_exec.bin", 0o700, b"own")
        .file("data.txt", 0o6666, b"dat")
        .finish_zst();
    let out = TempDir::new("tz-mode");
    tar_zst::unpack_slice(&zst, out.path(), Policy::default()).unwrap();

    let mode_of = |name: &str| fs::metadata(out.join(name)).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode_of("exec.bin"), 0o755, "0o4777 must normalize to 0o755");
    assert_eq!(
        mode_of("owner_exec.bin"),
        0o755,
        "0o700 must normalize to 0o755"
    );
    assert_eq!(mode_of("data.txt"), 0o644, "0o6666 must normalize to 0o644");
}

#[test]
fn tar_zst_rejects_window_log_24_bomb_caps_truncation_and_trailing_garbage() {
    // 1. Zstd window_log = 24 (> MAX_WINDOW_LOG = 23) bomb.
    let tar = TarBuilder::new()
        .file("ok.txt", 0o644, b"hello")
        .finish_tar();
    let bomb_zst = compress_zst(&tar, 1, MAX_WINDOW_LOG + 1);
    expect_format_err(&bomb_zst, Policy::default(), "zstd window_log=24 bomb");

    // 2. Entry size cap, total size cap, and max_entries cap.
    let big = vec![0x41u8; 4096];
    let two_files = TarBuilder::new()
        .file("a.bin", 0o644, &big)
        .file("b.bin", 0o644, &big)
        .finish_zst();
    expect_format_err(
        &two_files,
        Policy {
            max_entry_bytes: 2048,
            ..Policy::default()
        },
        "max_entry_bytes",
    );
    expect_format_err(
        &two_files,
        Policy {
            max_total_bytes: 6000,
            ..Policy::default()
        },
        "max_total_bytes",
    );
    expect_format_err(
        &two_files,
        Policy {
            max_entries: 1,
            ..Policy::default()
        },
        "max_entries",
    );

    // 3. Truncation at every tar boundary: mid-header, mid-payload, mid-padding, missing EOF.
    let sample_tar = TarBuilder::new()
        .file("hello.txt", 0o644, b"world12345")
        .finish_tar();
    for &cut in &[0usize, 100, 512, 517, 1020, 1024] {
        let trunc_zst = compress_zst(&sample_tar[..cut], 1, MAX_WINDOW_LOG);
        expect_format_err(&trunc_zst, Policy::default(), &format!("tar cut at {cut}"));
    }
    // Truncated zstd frame itself.
    let full_zst = compress_zst(&sample_tar, 1, MAX_WINDOW_LOG);
    for cut in [1, 4, full_zst.len() / 2, full_zst.len() - 1] {
        expect_format_err(
            &full_zst[..cut],
            Policy::default(),
            &format!("zst cut at {cut}"),
        );
    }

    // 4. Dangling PAX extended header before EOF.
    let dangling = TarBuilder::new()
        .pax(&[("path", "orphan.txt")])
        .finish_zst();
    expect_format_err(&dangling, Policy::default(), "dangling PAX header");

    // 5. Non-zero trailing garbage after tar EOF blocks.
    let mut with_garbage = TarBuilder::new().file("ok.txt", 0o644, b"ok").finish_tar();
    with_garbage.extend_from_slice(b"GARBAGE");
    let garbage_zst = compress_zst(&with_garbage, 1, MAX_WINDOW_LOG);
    expect_format_err(&garbage_zst, Policy::default(), "trailing garbage");
}

#[test]
fn tar_zst_deep_nesting_zero_byte_and_pax_gnu_long_paths() {
    let deep = (0..16)
        .map(|i| format!("d{i:02}"))
        .collect::<Vec<_>>()
        .join("/");
    let long_name = format!("{deep}/{}", "x".repeat(180));
    let pax_zst = TarBuilder::new()
        .pax(&[("path", &long_name)])
        .file("placeholder", 0o644, b"long-pax-body")
        .file("empty.txt", 0o644, b"")
        .finish_zst();
    let out1 = TempDir::new("tz-pax-long");
    tar_zst::unpack_slice(&pax_zst, out1.path(), Policy::default()).unwrap();
    assert_eq!(fs::read(out1.join(&long_name)).unwrap(), b"long-pax-body");
    assert_eq!(fs::read(out1.join("empty.txt")).unwrap(), b"");

    let gnu_zst = TarBuilder::new()
        .gnu_long(b'L', long_name.as_bytes())
        .file("placeholder", 0o644, b"long-gnu-body")
        .finish_zst();
    let out2 = TempDir::new("tz-gnu-long");
    tar_zst::unpack_slice(&gnu_zst, out2.path(), Policy::default()).unwrap();
    assert_eq!(fs::read(out2.join(&long_name)).unwrap(), b"long-gnu-body");
}

#[cfg(feature = "packaging")]
#[test]
fn tar_zst_deterministic_pack_and_unpack_roundtrip() {
    let src = TempDir::new("tz-pack-src");
    fs::create_dir_all(src.join("nested/deep")).unwrap();
    fs::write(src.join("alpha.txt"), b"hello world").unwrap();
    fs::write(src.join("empty.dat"), b"").unwrap();
    let long_sub = format!("nested/deep/{}.txt", "k".repeat(120));
    fs::write(src.join(&long_sub), b"pax payload").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("alpha.txt", src.join("link_alpha")).unwrap();

    let opts = tar_zst::PackOptions {
        root_prefix: Some("MyApp.app"),
        zstd_level: 1,
        window_log: MAX_WINDOW_LOG,
        symlinks: cfg!(unix),
        portable_names: true,
    };

    let mut arch1 = Vec::new();
    let mut arch2 = Vec::new();
    let st1 = tar_zst::pack_dir_to_writer(src.path(), &mut arch1, &opts).unwrap();
    let st2 = tar_zst::pack_dir_to_writer(src.path(), &mut arch2, &opts).unwrap();
    assert_eq!(st1, st2);
    assert_eq!(arch1, arch2, "pack_dir must be byte-for-byte deterministic");
    assert!(tar_zst::is_zstd(&arch1));

    let dst = TempDir::new("tz-pack-dst");
    let policy = Policy {
        symlinks: cfg!(unix),
        required_root: Some("MyApp.app"),
        ..Policy::default()
    };
    tar_zst::unpack_slice(&arch1, dst.path(), policy).unwrap();
    assert_eq!(
        fs::read(dst.join("MyApp.app/alpha.txt")).unwrap(),
        b"hello world"
    );
    assert_eq!(fs::read(dst.join("MyApp.app/empty.dat")).unwrap(), b"");
    assert_eq!(
        fs::read(dst.join(&format!("MyApp.app/{long_sub}"))).unwrap(),
        b"pax payload"
    );
    assert!(Path::new(&dst.join("MyApp.app")).is_dir());
}

#[cfg(all(unix, feature = "packaging"))]
#[test]
fn tar_zst_pack_rejects_escaping_absolute_and_cyclic_symlinks() {
    let opts = tar_zst::PackOptions {
        root_prefix: Some("Bundle.app"),
        zstd_level: 1,
        window_log: MAX_WINDOW_LOG,
        symlinks: true,
        portable_names: false,
    };

    for (label, setup) in [
        (
            "escaping symlink",
            Box::new(|d: &Path| {
                std::os::unix::fs::symlink("../outside", d.join("esc")).unwrap();
            }) as Box<dyn Fn(&Path)>,
        ),
        (
            "absolute symlink",
            Box::new(|d: &Path| {
                std::os::unix::fs::symlink("/etc/passwd", d.join("abs")).unwrap();
            }),
        ),
        (
            "cyclic symlinks",
            Box::new(|d: &Path| {
                std::os::unix::fs::symlink("b", d.join("a")).unwrap();
                std::os::unix::fs::symlink("a", d.join("b")).unwrap();
            }),
        ),
    ] {
        let src = TempDir::new("tz-pack-bad-sym");
        setup(src.path());
        let mut buf = Vec::new();
        let err = tar_zst::pack_dir_to_writer(src.path(), &mut buf, &opts)
            .expect_err(&format!("pack_dir must reject {label}"));
        assert!(
            matches!(err.kind(), ErrorKind::Format(_)),
            "{label} expected Format error, got {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn tar_zst_rejects_unicode_nfc_nfd_symlink_escapes_and_collisions() {
    let allow_sym = Policy {
        symlinks: true,
        ..Policy::default()
    };

    // Exact 2-entry NFC/NFD multi-hop escape from #12082 (`caf\u{00e9}` vs `cafe\u{0301}`).
    let nfc_then_nfd = TarBuilder::new()
        .symlink("a/caf\u{00e9}", "..")
        .symlink("a/escape", "cafe\u{0301}/../outside_new_file")
        .finish_zst();
    expect_format_err(&nfc_then_nfd, Policy::default(), "NFC/NFD multi-hop escape");

    // Reverse order: NFD symlink first, NFC traversal second.
    let nfd_then_nfc = TarBuilder::new()
        .symlink("a/cafe\u{0301}", "..")
        .symlink("a/escape", "caf\u{00e9}/../outside_new_file")
        .finish_zst();
    expect_format_err(&nfd_then_nfc, allow_sym, "NFD/NFC multi-hop escape");

    // Combined case-folding + NFC/NFD multi-hop escape.
    let case_and_nfd = TarBuilder::new()
        .symlink("A/CAF\u{00c9}", "..")
        .symlink("a/escape", "cafe\u{0301}/../outside_new_file")
        .finish_zst();
    expect_format_err(
        &case_and_nfd,
        allow_sym,
        "case + NFC/NFD multi-hop escape",
    );

    // NFC/NFD multi-hop escape under `Policy::required_root` (escaping both required_root and dest).
    let root_policy = Policy {
        symlinks: true,
        required_root: Some("MyApp.app"),
        ..Policy::default()
    };
    let escape_req_root = TarBuilder::new()
        .symlink("MyApp.app/a/caf\u{00e9}", "..")
        .symlink("MyApp.app/a/escape", "cafe\u{0301}/../outside_of_root")
        .finish_zst();
    expect_format_err(
        &escape_req_root,
        root_policy,
        "NFC/NFD escape out of required_root",
    );
    let escape_dest_via_root = TarBuilder::new()
        .symlink("MyApp.app/a/caf\u{00e9}", "..")
        .symlink("MyApp.app/a/escape", "cafe\u{0301}/../../outside_dest")
        .finish_zst();
    expect_format_err(
        &escape_dest_via_root,
        root_policy,
        "NFC/NFD escape out of dest via required_root",
    );

    // Mid-stream write and duplicate symlink colliding across NFC/NFD.
    let midstream_nfd = TarBuilder::new()
        .dir("real/", 0o755)
        .symlink("caf\u{00e9}", "real")
        .file("cafe\u{0301}/pwn.txt", 0o644, b"pwned")
        .finish_zst();
    expect_format_err(
        &midstream_nfd,
        allow_sym,
        "NFC/NFD mid-stream symlink write",
    );

    let dup_nfd_sym = TarBuilder::new()
        .symlink("a/caf\u{00e9}", "target1")
        .symlink("a/cafe\u{0301}", "target2")
        .finish_zst();
    expect_format_err(&dup_nfd_sym, allow_sym, "NFC/NFD duplicate symlink");

    // Unicode CaseFolding status `C` multi-hop escapes and mid-stream writes (`U+017F` vs `s`,
    // `U+00B5` vs `μ`/`Μ`, and `U+0345` vs `ι`).
    for (link_name, hop_ref, label) in [
        ("a/\u{017F}ym", "sym/../outside_new_file", "U+017F long-s vs s"),
        ("a/\u{00B5}link", "\u{039C}link/../outside_new_file", "U+00B5 micro vs capital mu"),
        ("a/\u{00B5}link", "\u{03BC}link/../outside_new_file", "U+00B5 micro vs lowercase mu"),
        ("a/\u{1FBE}ota", "\u{03B9}ota/../outside_new_file", "U+1FBE prosgegrammeni vs iota"),
    ] {
        let esc = TarBuilder::new()
            .symlink(link_name, "..")
            .symlink("a/escape", hop_ref)
            .finish_zst();
        expect_format_err(&esc, allow_sym, label);
    }

    let midstream_long_s = TarBuilder::new()
        .dir("real/", 0o755)
        .symlink("\u{017F}ym", "real")
        .file("sym/pwn.txt", 0o644, b"pwned")
        .finish_zst();
    expect_format_err(
        &midstream_long_s,
        allow_sym,
        "U+017F mid-stream symlink write",
    );

    let midstream_micro = TarBuilder::new()
        .dir("real/", 0o755)
        .symlink("\u{00B5}dir", "real")
        .file("\u{039C}dir/pwn.txt", 0o644, b"pwned")
        .finish_zst();
    expect_format_err(
        &midstream_micro,
        allow_sym,
        "U+00B5 vs U+039C mid-stream symlink write",
    );

    // Legitimate intra-root dangling symlinks and NFC symlinks remain accepted.
    let valid_dangling = TarBuilder::new()
        .file("a/real.txt", 0o644, b"ok")
        .file("a/caf\u{00e9}", 0o644, b"coffee")
        .symlink("a/link_nfc", "caf\u{00e9}")
        .symlink("a/dangling_future", "../future_dir/future_file")
        .symlink("a/through_file", "real.txt/sub")
        .finish_zst();
    let out = TempDir::new("tz-dangling-ok");
    tar_zst::unpack_slice(&valid_dangling, out.path(), Policy::default()).unwrap();
    assert_eq!(fs::read(out.join("a/link_nfc")).unwrap(), b"coffee");
    assert_eq!(
        fs::read_link(out.join("a/dangling_future")).unwrap(),
        Path::new("../future_dir/future_file")
    );
}

#[cfg(unix)]
#[test]
fn tar_zst_validate_chains_rejects_dangling_on_disk_escapes_and_cycles() {
    use std::collections::HashSet;
    use crate::tar_zst::symlink::SymlinkTracker;

    // 1. Dangling multi-hop escape via an on-disk symlink not present in `tracker.links`
    //    (simulates an OS filesystem alias where `canonicalize()` returns `NotFound`).
    let dest = TempDir::new("tz-dangling-esc");
    fs::create_dir_all(dest.join("a")).unwrap();
    std::os::unix::fs::symlink("..", dest.join("a/untracked_hop")).unwrap();
    let mut tracker = SymlinkTracker::new();
    let mut made = HashSet::from([dest.path().to_path_buf(), dest.join("a")]);
    tracker
        .extract(
            dest.path(),
            "a/escape",
            "untracked_hop/../outside_nonexistent_file",
            Policy::default(),
            &mut made,
        )
        .unwrap();
    let err = tracker
        .validate_chains(dest.path(), None)
        .expect_err("dangling on-disk escape must be rejected");
    assert!(
        matches!(err.kind(), ErrorKind::Format(_)),
        "expected Format error for dangling on-disk escape, got {err:?}"
    );

    // 2. Dangling on-disk escape out of `required_root` into `dest`.
    let dest_root = TempDir::new("tz-dangling-root-esc");
    fs::create_dir_all(dest_root.join("MyApp.app/a")).unwrap();
    std::os::unix::fs::symlink("..", dest_root.join("MyApp.app/a/untracked_hop")).unwrap();
    let mut root_tracker = SymlinkTracker::new();
    let mut root_made = HashSet::from([
        dest_root.path().to_path_buf(),
        dest_root.join("MyApp.app"),
        dest_root.join("MyApp.app/a"),
    ]);
    let root_policy = Policy {
        symlinks: true,
        required_root: Some("MyApp.app"),
        ..Policy::default()
    };
    root_tracker
        .extract(
            dest_root.path(),
            "MyApp.app/a/escape",
            "untracked_hop/../outside_of_app",
            root_policy,
            &mut root_made,
        )
        .unwrap();
    let root_err = root_tracker
        .validate_chains(dest_root.path(), Some("MyApp.app"))
        .expect_err("dangling escape out of required_root must be rejected");
    assert!(
        matches!(root_err.kind(), ErrorKind::Format(_)),
        "expected Format error for required_root dangling escape, got {root_err:?}"
    );

    // 3. On-disk symlink cycle hidden behind untracked symlinks must hit hop limit.
    let dest_cyc = TempDir::new("tz-dangling-cycle");
    fs::create_dir_all(dest_cyc.join("a")).unwrap();
    std::os::unix::fs::symlink("c2", dest_cyc.join("a/c1")).unwrap();
    std::os::unix::fs::symlink("c1", dest_cyc.join("a/c2")).unwrap();
    let mut cyc_tracker = SymlinkTracker::new();
    let mut cyc_made = HashSet::from([dest_cyc.path().to_path_buf(), dest_cyc.join("a")]);
    cyc_tracker
        .extract(
            dest_cyc.path(),
            "a/entry",
            "c1",
            Policy::default(),
            &mut cyc_made,
        )
        .unwrap();
    let cyc_err = cyc_tracker
        .validate_chains(dest_cyc.path(), None)
        .expect_err("on-disk cycle must be rejected");
    assert!(
        matches!(cyc_err.kind(), ErrorKind::Format(_)),
        "expected Format error for on-disk cycle, got {cyc_err:?}"
    );
}

#[cfg(all(unix, feature = "packaging"))]
#[test]
fn tar_zst_pack_rejects_nfc_nfd_and_dangling_on_disk_escapes() {
    use crate::tar_zst::symlink::SymlinkTracker;

    // `pack_dir_to_writer` rejects NFC/NFD and status-`C` multi-hop escapes on Linux.
    for (link_name, hop_ref, label) in [
        ("a/caf\u{00e9}", "cafe\u{0301}/../outside_new_file", "NFC/NFD"),
        ("a/\u{017F}ym", "sym/../outside_new_file", "U+017F long-s vs s"),
    ] {
        let src = TempDir::new("tz-pack-nfd-esc");
        fs::create_dir_all(src.join("a")).unwrap();
        std::os::unix::fs::symlink("..", src.join(link_name)).unwrap();
        std::os::unix::fs::symlink(hop_ref, src.join("a/escape")).unwrap();
        let opts = tar_zst::PackOptions {
            root_prefix: None,
            zstd_level: 1,
            window_log: MAX_WINDOW_LOG,
            symlinks: true,
            portable_names: false,
        };
        let mut buf = Vec::new();
        let err = tar_zst::pack_dir_to_writer(src.path(), &mut buf, &opts)
            .expect_err(&format!("pack_dir must reject {label} multi-hop escape"));
        assert!(
            matches!(err.kind(), ErrorKind::Format(_)),
            "expected Format error from pack_dir ({label}), got {err:?}"
        );
    }

    // `validate_pack_chains` rejects a dangling on-disk escape even if `links` missed a hop.
    let src2 = TempDir::new("tz-pack-dangling-esc");
    fs::create_dir_all(src2.join("a")).unwrap();
    std::os::unix::fs::symlink("..", src2.join("a/untracked_hop")).unwrap();
    std::os::unix::fs::symlink(
        "untracked_hop/../outside_nonexistent_file",
        src2.join("a/escape"),
    )
    .unwrap();
    let mut tracker = SymlinkTracker::new();
    tracker
        .record_for_pack(
            Path::new("MyApp.app/a/escape"),
            "untracked_hop/../outside_nonexistent_file",
            Some("MyApp.app"),
        )
        .unwrap();
    let pack_err = tracker
        .validate_pack_chains(src2.path(), Some("MyApp.app"))
        .expect_err("validate_pack_chains must reject dangling on-disk escape");
    assert!(
        matches!(pack_err.kind(), ErrorKind::Format(_)),
        "expected Format error from validate_pack_chains, got {pack_err:?}"
    );
}

#[test]
fn tar_zst_rejects_overlong_and_overdeep_paths() {
    use crate::path_confinement::{MAX_REL_PATH_BYTES, MAX_REL_PATH_DEPTH};

    let over_depth = vec!["a"; MAX_REL_PATH_DEPTH + 1].join("/");
    let deep_zst = TarBuilder::new()
        .pax(&[("path", &over_depth)])
        .file("placeholder", 0o644, b"x")
        .finish_zst();
    expect_format_err(&deep_zst, Policy::default(), "over-deep tar path");

    let over_len = "a".repeat(MAX_REL_PATH_BYTES + 1);
    let long_zst = TarBuilder::new()
        .pax(&[("path", &over_len)])
        .file("placeholder", 0o644, b"x")
        .finish_zst();
    expect_format_err(&long_zst, Policy::default(), "over-long tar path");

    let rooted_over_depth = format!("App/{}", vec!["a"; MAX_REL_PATH_DEPTH].join("/"));
    let err = tar_zst::unpack::normalize_rel_path(
        &rooted_over_depth,
        false,
        Policy::strict_bundle("App"),
    )
    .expect_err("required_root counts toward max depth");
    assert!(matches!(err.kind(), ErrorKind::Format(_)), "got {err:?}");
}

#[cfg(all(feature = "packaging", feature = "fast-diff"))]
#[test]
fn tar_zst_fast_diff_libzstd_ratio_parity_window_clamp_and_determinism() {
    use std::io::Read as _;
    use crate::tests::rng::SplitMix64;

    let src = TempDir::new("tz-fast-diff-pack");
    let mut rng = SplitMix64::new(0xfa57_0a0c_0001);
    // Skewed payload with a 4 KiB high-entropy block repeated past a 176 KiB gap so libzstd -19
    // exercises Huffman literals, custom FSE tables, and >64 KiB back-references.
    let mut repeat = vec![0u8; 4 * 1024];
    rng.fill_bytes(&mut repeat);
    let mut blob = Vec::with_capacity(200 * 1024);
    blob.extend_from_slice(&repeat);
    for i in 0..176 * 1024usize {
        let r = rng.next_u64();
        blob.push(if (r & 3) != 0 {
            b"chromium-framework-symbol-table-0123\n"[(i + (i / 257)) % 37]
        } else {
            (r >> 8) as u8
        });
    }
    blob.extend_from_slice(&repeat);
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(src.join("bin/payload.bin"), &blob).unwrap();

    let opts = tar_zst::PackOptions {
        root_prefix: Some("App.app"),
        zstd_level: 19,
        window_log: MAX_WINDOW_LOG,
        symlinks: cfg!(unix),
        portable_names: true,
    };
    let mut packed_l19 = Vec::new();
    tar_zst::pack_dir_to_writer_with_threads(src.path(), &mut packed_l19, &opts, Some(2)).unwrap();
    assert_eq!(&packed_l19[..4], &rune_zstd::ZSTD_MAGIC_BYTES);
    assert_ne!(packed_l19[4] & 0x04, 0, "expected RFC 8878 content checksum flag");

    // Recompress the exact tar stream with rune-zstd vs libzstd -19 (window_log = 23).
    let mut raw_tar = Vec::new();
    rune_zstd::Decoder::new(&packed_l19[..]).read_to_end(&mut raw_tar).unwrap();
    let mut rune_enc = rune_zstd::Encoder::new(Vec::new(), 19);
    rune_enc.window_log(MAX_WINDOW_LOG).unwrap();
    rune_enc.include_checksum(true).unwrap();
    rune_enc.write_all(&raw_tar).unwrap();
    let rune_bytes = rune_enc.finish().unwrap();
    assert!(
        packed_l19.len() * 100 <= rune_bytes.len() * 80,
        "expected libzstd pack ({}) to be >=20% smaller than rune-zstd ({})",
        packed_l19.len(),
        rune_bytes.len(),
    );

    // Pure-Rust unpack must accept level 19, level 22 with window_log > 23 (clamped to 23),
    // and level 22 with window_log == 0 (defaulted <= 23), and reject corrupted checksums.
    let policy = Policy { required_root: Some("App.app"), ..Policy::default() };
    for (tag, extra_opts) in [
        ("l19", opts.clone()),
        ("l22-w27", tar_zst::PackOptions { zstd_level: 22, window_log: 27, ..opts.clone() }),
        ("l22-w0", tar_zst::PackOptions { zstd_level: 22, window_log: 0, ..opts.clone() }),
    ] {
        let mut buf = Vec::new();
        tar_zst::pack_dir_to_writer_with_threads(src.path(), &mut buf, &extra_opts, Some(2))
            .unwrap();
        let dst = TempDir::new(&format!("tz-fast-diff-out-{tag}"));
        tar_zst::unpack_slice(&buf, dst.path(), policy).unwrap();
        assert_eq!(fs::read(dst.join("App.app/bin/payload.bin")).unwrap(), blob, "{tag}");
        if tag == "l19" {
            let last = buf.len() - 1;
            buf[last] ^= 0x01;
            expect_format_err(&buf, policy, "corrupted libzstd checksum");
        }
    }

    // Multi-job input (>1 zstdmt job at window_log = 17, 128 KiB window -> 1 MiB jobs):
    // output must be byte-for-byte identical across all thread counts including over-cap values.
    let multi = TempDir::new("tz-fast-diff-multijob");
    let mut big = vec![0u8; 3 * 1024 * 1024];
    for (idx, chunk) in big.chunks_exact_mut(64 * 1024).enumerate() {
        chunk[..4096].copy_from_slice(&repeat);
        for (j, b) in chunk[4096..].iter_mut().enumerate() {
            *b = ((idx * 31 + j) ^ (j >> 5)) as u8;
        }
    }
    fs::write(multi.join("big.bin"), &big).unwrap();
    let mt_opts = tar_zst::PackOptions { zstd_level: 3, window_log: 17, ..opts };
    let mut baseline = Vec::new();
    tar_zst::pack_dir_to_writer_with_threads(multi.path(), &mut baseline, &mt_opts, Some(2))
        .unwrap();
    for threads in [Some(0), Some(1), Some(2), Some(4), Some(256), Some(u32::MAX), None] {
        let mut out = Vec::new();
        tar_zst::pack_dir_to_writer_with_threads(multi.path(), &mut out, &mt_opts, threads)
            .unwrap();
        assert_eq!(out, baseline, "pack bytes must not depend on zstd_threads={threads:?}");
    }
}
