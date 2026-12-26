//! Cross-platform `Info.plist` version-key unit tests (XML + binary `bplist00` + key validation)
//! and macOS staging / quick-receipt / persisted-stage adoption round-trip tests.

#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::plist_read::{
    DEFAULT_VERSION_KEY, read_plist_identity, read_plist_identity_with_key, read_plist_string,
    validate_plist_key,
};

fn tmp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let dir = std::env::temp_dir().join(format!(
        "rune-upd-plist-key-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Encodes a flat top-level string-to-string dictionary into Apple's binary `bplist00` format.
fn encode_bplist00_dict(entries: &[(&str, &str)]) -> Vec<u8> {
    let n = entries.len();
    assert!(n < 120, "test encoder uses 1-byte object refs");
    let num_objects = 1 + n * 2;
    let mut buf = Vec::new();
    buf.extend_from_slice(b"bplist00");

    let mut offsets = Vec::with_capacity(num_objects);
    offsets.push(buf.len());
    if n < 0x0f {
        buf.push(0xd0 | (n as u8));
    } else {
        buf.push(0xdf);
        buf.push(0x10);
        buf.push(n as u8);
    }
    for i in 0..n {
        buf.push((1 + i * 2) as u8);
    }
    for i in 0..n {
        buf.push((2 + i * 2) as u8);
    }

    let push_string = |out: &mut Vec<u8>, s: &str| {
        if s.is_ascii() {
            let len = s.len();
            assert!(len < 256);
            if len < 0x0f {
                out.push(0x50 | (len as u8));
            } else {
                out.push(0x5f);
                out.push(0x10);
                out.push(len as u8);
            }
            out.extend_from_slice(s.as_bytes());
        } else {
            let units: Vec<u16> = s.encode_utf16().collect();
            let chars = units.len();
            assert!(chars < 256);
            if chars < 0x0f {
                out.push(0x60 | (chars as u8));
            } else {
                out.push(0x6f);
                out.push(0x10);
                out.push(chars as u8);
            }
            for u in units {
                out.extend_from_slice(&u.to_be_bytes());
            }
        }
    };

    for &(k, v) in entries {
        offsets.push(buf.len());
        push_string(&mut buf, k);
        offsets.push(buf.len());
        push_string(&mut buf, v);
    }

    let offset_table_off = buf.len();
    for off in offsets {
        buf.extend_from_slice(&(u16::try_from(off).expect("offset fits u16")).to_be_bytes());
    }

    buf.extend_from_slice(&[0u8; 6]);
    buf.push(2); // off_size
    buf.push(1); // ref_size
    buf.extend_from_slice(&(num_objects as u64).to_be_bytes());
    buf.extend_from_slice(&0u64.to_be_bytes()); // top_object = 0
    buf.extend_from_slice(&(offset_table_off as u64).to_be_bytes());
    buf
}

#[test]
fn xml_plist_reads_default_cfbundle_version_and_custom_keys() {
    assert_eq!(DEFAULT_VERSION_KEY, "CFBundleShortVersionString");

    let root = tmp_dir("xml");
    let app = root.join("Dev.app");
    let contents = app.join("Contents");
    std::fs::create_dir_all(&contents).unwrap();
    let plist = contents.join("Info.plist");

    std::fs::write(
        &plist,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\"><dict>",
            "<key>CFBundleIdentifier</key><string>com.example.dev</string>",
            "<key>CFBundleShortVersionString</key><string>0.0.0</string>",
            "<key>CFBundleVersion</key><string>0.0.0-dev.42</string>",
            "<key>RuneUpdateVersion</key><string>2026.12.15+abc123</string>",
            "<key>NestedDict</key><dict>",
            "<key>CFBundleVersion</key><string>ignored-nested</string>",
            "</dict>",
            "</dict></plist>\n"
        ),
    )
    .unwrap();

    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("com.example.dev".to_owned(), "0.0.0".to_owned())
    );
    assert_eq!(
        read_plist_identity_with_key(&app, "CFBundleVersion").unwrap(),
        ("com.example.dev".to_owned(), "0.0.0-dev.42".to_owned())
    );
    assert_eq!(
        read_plist_identity_with_key(&app, "RuneUpdateVersion").unwrap(),
        ("com.example.dev".to_owned(), "2026.12.15+abc123".to_owned())
    );
    assert_eq!(
        read_plist_string(&plist, "CFBundleVersion").unwrap(),
        "0.0.0-dev.42"
    );

    let missing_err = read_plist_identity_with_key(&app, "MissingVersionKey").unwrap_err();
    assert!(
        missing_err.contains("MissingVersionKey"),
        "expected missing key in error, got: {missing_err}"
    );

    // Plist with only CFBundleVersion (omitting CFBundleShortVersionString):
    std::fs::write(
        &plist,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>",
            "<plist version=\"1.0\"><dict>",
            "<key>CFBundleIdentifier</key><string>com.example.dev</string>",
            "<key>CFBundleVersion</key><string>0.0.0-dev.42</string>",
            "</dict></plist>"
        ),
    )
    .unwrap();
    assert!(read_plist_identity(&app).is_err());
    assert_eq!(
        read_plist_identity_with_key(&app, "CFBundleVersion").unwrap(),
        ("com.example.dev".to_owned(), "0.0.0-dev.42".to_owned())
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn bplist00_reads_default_cfbundle_version_and_custom_keys() {
    let root = tmp_dir("bplist");
    let app = root.join("Nightly.app");
    let contents = app.join("Contents");
    std::fs::create_dir_all(&contents).unwrap();
    let plist = contents.join("Info.plist");

    let raw = encode_bplist00_dict(&[
        ("CFBundleIdentifier", "com.example.nightly"),
        ("CFBundleShortVersionString", "0.0.0"),
        ("CFBundleVersion", "0.0.0-dev.42"),
        ("CustomChannelVersion", "0.0.0-nightly.99"),
        ("UnicodeVersionKey", "0.0.0-\u{03b2}.7"),
    ]);
    assert!(raw.starts_with(b"bplist00"));
    std::fs::write(&plist, raw).unwrap();

    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("com.example.nightly".to_owned(), "0.0.0".to_owned())
    );
    assert_eq!(
        read_plist_identity_with_key(&app, "CFBundleVersion").unwrap(),
        ("com.example.nightly".to_owned(), "0.0.0-dev.42".to_owned())
    );
    assert_eq!(
        read_plist_identity_with_key(&app, "CustomChannelVersion").unwrap(),
        (
            "com.example.nightly".to_owned(),
            "0.0.0-nightly.99".to_owned()
        )
    );
    assert_eq!(
        read_plist_identity_with_key(&app, "UnicodeVersionKey").unwrap(),
        ("com.example.nightly".to_owned(), "0.0.0-\u{03b2}.7".to_owned())
    );

    let missing_err = read_plist_identity_with_key(&app, "NoSuchKey").unwrap_err();
    assert!(
        missing_err.contains("NoSuchKey"),
        "expected missing key in error, got: {missing_err}"
    );

    std::fs::remove_dir_all(&root).ok();
}

fn push_bplist_count(out: &mut Vec<u8>, high_nibble: u8, count: usize) {
    if count < 0x0f {
        out.push(high_nibble | (count as u8));
    } else if count <= u8::MAX as usize {
        out.push(high_nibble | 0x0f);
        out.push(0x10);
        out.push(count as u8);
    } else if count <= u16::MAX as usize {
        out.push(high_nibble | 0x0f);
        out.push(0x11);
        out.extend_from_slice(&(count as u16).to_be_bytes());
    } else {
        out.push(high_nibble | 0x0f);
        out.push(0x12);
        out.extend_from_slice(&(u32::try_from(count).expect("count fits u32")).to_be_bytes());
    }
}

fn push_bplist_ascii(out: &mut Vec<u8>, s: &str) {
    push_bplist_count(out, 0x50, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn push_bplist_utf16_units(out: &mut Vec<u8>, units: &[u16]) {
    push_bplist_count(out, 0x60, units.len());
    for &u in units {
        out.extend_from_slice(&u.to_be_bytes());
    }
}

/// Builds a `bplist00` whose root dict repeats a single large key object `repeat_pairs` times
/// (optionally via distinct aliased offset-table slots) before appending `trailing` entries.
fn encode_bplist00_shared_key_dos(
    shared_key_utf16: bool,
    shared_key_units: usize,
    repeat_pairs: usize,
    alias_offset_table: bool,
    trailing: &[(&str, &str)],
) -> Vec<u8> {
    let total_pairs = repeat_pairs + trailing.len();
    let mut buf = Vec::new();
    buf.extend_from_slice(b"bplist00");

    // Object 0: root dict. Object 1: shared key. Object 2: dummy value.
    // Trailing entries use 2 objects each. If `alias_offset_table`, add `repeat_pairs` extra
    // offset-table entries that all alias object 1's byte offset.
    let trailing_base = 3usize;
    let alias_base = trailing_base + trailing.len() * 2;
    let num_objects = alias_base + if alias_offset_table { repeat_pairs } else { 0 };
    let ref_size: usize = if num_objects <= u8::MAX as usize {
        1
    } else {
        2
    };

    let mut offsets = Vec::with_capacity(num_objects);
    offsets.push(buf.len());
    push_bplist_count(&mut buf, 0xd0, total_pairs);
    let push_ref = |out: &mut Vec<u8>, idx: usize| {
        if ref_size == 1 {
            out.push(idx as u8);
        } else {
            out.extend_from_slice(&(u16::try_from(idx).expect("ref fits u16")).to_be_bytes());
        }
    };

    // Keys
    for i in 0..repeat_pairs {
        let key_ref = if alias_offset_table {
            alias_base + i
        } else {
            1
        };
        push_ref(&mut buf, key_ref);
    }
    for i in 0..trailing.len() {
        push_ref(&mut buf, trailing_base + i * 2);
    }
    // Values
    for _ in 0..repeat_pairs {
        push_ref(&mut buf, 2);
    }
    for i in 0..trailing.len() {
        push_ref(&mut buf, trailing_base + i * 2 + 1);
    }

    // Object 1: shared large string key
    let shared_off = buf.len();
    offsets.push(shared_off);
    if shared_key_utf16 {
        let units = vec![u16::from(b'A'); shared_key_units];
        push_bplist_utf16_units(&mut buf, &units);
    } else {
        push_bplist_count(&mut buf, 0x50, shared_key_units);
        buf.resize(buf.len() + shared_key_units, b'A');
    }

    // Object 2: dummy value
    offsets.push(buf.len());
    push_bplist_ascii(&mut buf, "x");

    // Trailing entries
    for &(k, v) in trailing {
        offsets.push(buf.len());
        push_bplist_ascii(&mut buf, k);
        offsets.push(buf.len());
        push_bplist_ascii(&mut buf, v);
    }

    if alias_offset_table {
        offsets.resize(num_objects, shared_off);
    }

    let offset_table_off = buf.len();
    for off in offsets {
        buf.extend_from_slice(&(u32::try_from(off).expect("offset fits u32")).to_be_bytes());
    }

    buf.extend_from_slice(&[0u8; 6]);
    buf.push(4); // off_size
    buf.push(ref_size as u8);
    buf.extend_from_slice(&(num_objects as u64).to_be_bytes());
    buf.extend_from_slice(&0u64.to_be_bytes()); // top_object = 0
    buf.extend_from_slice(&(offset_table_off as u64).to_be_bytes());
    buf
}

#[allow(clippy::disallowed_methods)] // `runtime`-only tests do not depend on `rune-core`
fn monotonic_now() -> std::time::Instant {
    std::time::Instant::now()
}

#[test]
fn bplist00_dag_shared_keys_do_not_cause_quadratic_blowup() {
    use std::time::Duration;

    let root = tmp_dir("bplist-dag-dos");
    let app = root.join("Dag.app");
    let contents = app.join("Contents");
    std::fs::create_dir_all(&contents).unwrap();
    let plist = contents.join("Info.plist");

    // 1. UTF-16BE DAG-shared key (65,536 code units × 32,768 pairs ≈ 2.15B units if decoded per entry).
    let utf16_dos = encode_bplist00_shared_key_dos(
        true,
        65_536,
        32_768,
        false,
        &[
            ("CFBundleIdentifier", "com.example.dag"),
            ("CFBundleShortVersionString", "9.8.7"),
        ],
    );
    assert!(utf16_dos.len() < 2 * 1024 * 1024);
    std::fs::write(&plist, &utf16_dos).unwrap();

    let t0 = monotonic_now();
    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("com.example.dag".to_owned(), "9.8.7".to_owned())
    );
    assert!(read_plist_string(&plist, "MissingKey").is_err());
    let utf16_elapsed = t0.elapsed();
    assert!(
        utf16_elapsed < Duration::from_secs(1),
        "UTF-16BE DAG-shared bplist00 took too long: {utf16_elapsed:?}"
    );

    // 2. ASCII DAG-shared key (131,072 bytes × 32,768 pairs ≈ 4.3B bytes if copied per entry).
    let ascii_dos = encode_bplist00_shared_key_dos(
        false,
        131_072,
        32_768,
        false,
        &[
            ("CFBundleIdentifier", "com.example.ascii"),
            ("CFBundleShortVersionString", "2.3.4"),
        ],
    );
    assert!(ascii_dos.len() < 2 * 1024 * 1024);
    std::fs::write(&plist, &ascii_dos).unwrap();

    let t1 = monotonic_now();
    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("com.example.ascii".to_owned(), "2.3.4".to_owned())
    );
    let ascii_elapsed = t1.elapsed();
    assert!(
        ascii_elapsed < Duration::from_secs(1),
        "ASCII DAG-shared bplist00 took too long: {ascii_elapsed:?}"
    );

    // 3. Offset-table aliasing: distinct key_refs all pointing to the same byte offset.
    let aliased = encode_bplist00_shared_key_dos(
        true,
        26, // matches CFBundleShortVersionString.len()
        16_384,
        true,
        &[
            ("CFBundleIdentifier", "com.example.alias"),
            ("CFBundleShortVersionString", "4.5.6"),
        ],
    );
    assert!(aliased.len() < 2 * 1024 * 1024);
    std::fs::write(&plist, &aliased).unwrap();

    let t2 = monotonic_now();
    assert_eq!(
        read_plist_identity(&app).unwrap(),
        ("com.example.alias".to_owned(), "4.5.6".to_owned())
    );
    let alias_elapsed = t2.elapsed();
    assert!(
        alias_elapsed < Duration::from_secs(1),
        "aliased offset-table bplist00 took too long: {alias_elapsed:?}"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn bplist00_matches_utf16_keys_and_rejects_invalid_utf16_values() {
    let root = tmp_dir("bplist-utf16");
    let plist = root.join("Info.plist");

    // Encode all keys as UTF-16BE (0x60), including an ASCII key, a BMP non-ASCII key,
    // an astral-plane surrogate-pair key, and a key whose value contains an unpaired surrogate.
    let key_ascii = "CFBundleIdentifier";
    let key_bmp = "Key-\u{03b2}";
    let key_astral = "Key-\u{1f680}";
    let key_bad_val = "BadUtf16Value";

    let mut buf = Vec::new();
    buf.extend_from_slice(b"bplist00");
    let num_objects = 1 + 4 * 2;
    let mut offsets = Vec::with_capacity(num_objects);
    offsets.push(buf.len());
    buf.push(0xd0 | 4);
    for i in 0..4u8 {
        buf.push(1 + i * 2);
    }
    for i in 0..4u8 {
        buf.push(2 + i * 2);
    }

    let pairs: &[(&str, Vec<u16>)] = &[
        (key_ascii, "com.example.utf16".encode_utf16().collect()),
        (key_bmp, "1.0-\u{03b2}".encode_utf16().collect()),
        (key_astral, "2.0-\u{1f680}".encode_utf16().collect()),
        (
            key_bad_val,
            vec![0x0041, 0xD800], // unpaired high surrogate
        ),
    ];
    for (k, v_units) in pairs {
        offsets.push(buf.len());
        let k_units: Vec<u16> = k.encode_utf16().collect();
        push_bplist_utf16_units(&mut buf, &k_units);
        offsets.push(buf.len());
        push_bplist_utf16_units(&mut buf, v_units);
    }

    let offset_table_off = buf.len();
    for off in offsets {
        buf.extend_from_slice(&(u16::try_from(off).expect("offset fits u16")).to_be_bytes());
    }
    buf.extend_from_slice(&[0u8; 6]);
    buf.push(2); // off_size
    buf.push(1); // ref_size
    buf.extend_from_slice(&(num_objects as u64).to_be_bytes());
    buf.extend_from_slice(&0u64.to_be_bytes());
    buf.extend_from_slice(&(offset_table_off as u64).to_be_bytes());

    std::fs::write(&plist, &buf).unwrap();

    assert_eq!(
        read_plist_string(&plist, key_ascii).unwrap(),
        "com.example.utf16"
    );
    assert_eq!(read_plist_string(&plist, key_bmp).unwrap(), "1.0-\u{03b2}");
    assert_eq!(
        read_plist_string(&plist, key_astral).unwrap(),
        "2.0-\u{1f680}"
    );
    let err = read_plist_string(&plist, key_bad_val).unwrap_err();
    assert!(
        err.contains("utf16 string invalid"),
        "expected invalid UTF-16 value error, got: {err}"
    );

    // Oversized plist (> 2 MiB) is rejected without reading unbounded bytes.
    std::fs::write(&plist, vec![b' '; 2 * 1024 * 1024 + 16]).unwrap();
    let size_err = read_plist_string(&plist, key_ascii).unwrap_err();
    assert!(
        size_err.contains("2 MiB"),
        "expected 2 MiB safety limit error, got: {size_err}"
    );

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn validate_plist_key_rejects_malformed_and_injection_keys() {
    for valid in [
        "CFBundleShortVersionString",
        "CFBundleVersion",
        "Rune.Custom_Version-1",
        "My Custom Key",
    ] {
        assert_eq!(validate_plist_key(valid).unwrap(), valid);
    }

    let root = tmp_dir("invalid-keys");
    let app = root.join("App.app");
    let contents = app.join("Contents");
    std::fs::create_dir_all(&contents).unwrap();
    let plist = contents.join("Info.plist");
    std::fs::write(
        &plist,
        "<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>com.example.app</string></dict></plist>",
    )
    .unwrap();

    for invalid in [
        "",
        "   ",
        "\t\n",
        " CFBundleVersion",
        "CFBundleVersion ",
        "CFBundleVersion:nested",
        ":CFBundleVersion",
        "Nested:Path:Key",
        "CFBundle'Version",
        "CFBundle\"Version",
        "CFBundle\\Version",
        "CFBundle\0Version",
        "CFBundle\nDelete :CFBundleIdentifier",
        "CFBundle\rVersion",
        "CFBundle\x1fVersion",
        "CFBundle\x7fVersion",
    ] {
        assert!(
            validate_plist_key(invalid).is_err(),
            "expected key {invalid:?} to be rejected"
        );
        assert!(
            read_plist_identity_with_key(&app, invalid).is_err(),
            "expected read_plist_identity_with_key({invalid:?}) to fail"
        );
        assert!(
            read_plist_string(&plist, invalid).is_err(),
            "expected read_plist_string({invalid:?}) to fail"
        );
    }

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn xml_plist_handles_dtd_pi_attributes_comments_and_cdata() {
    let root = tmp_dir("xml-lexical");
    let plist = root.join("Info.plist");
    std::fs::write(
        &plist,
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<?custom pi > <key>CFBundleVersion</key><string>from-pi</string> ?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
            "\"http://example.com/a>b.dtd\" [\n",
            "  <!ENTITY quoted \"]> <!-- caf\u{00e9}\">\n",
            "  <!-- comment with ]> \" and \u{65e5}\u{672c}\u{8a9e} ",
            "<key>CFBundleVersion</key><string>from-dtd</string> -->\n",
            "  <?dtpi ]> ?>\n",
            "  <!ELEMENT plist ANY>\n",
            "]>\n",
            "<plist version=\"1.0\" note=\"1 > 0\"><dict label='a>b'>",
            "<key>CFBundle<!-- split -->Version</key>",
            "<string attr=\"x>y\">1<!-- ignore </string> -->.2.3</string>",
            "<key><![CDATA[CdataKey]]></key>",
            "<string><![CDATA[&lt;raw&gt; &amp; </string><b>x</b>]]></string>",
            "<key>Mixed</key>",
            "<string>a &amp; b <![CDATA[&amp;]]> c</string>",
            "<key>Empty</key><string/>",
            "<key>SkippedScalar</key>",
            "<string><![CDATA[</dict><key>Target</key><string>inside-cdata</string><dict>]]></string>",
            "<key>SkippedData</key>",
            "<data><!-- </data> -->AAAA<![CDATA[<key>Target</key><string>inside-data</string>]]></data>",
            "<key>SkippedPi</key><string>x<?leaf </string> > ?>y</string>",
            "<key>LeafPi</key><string>1.0<?leaf ignored?>.2</string>",
            "<key>SkippedInt</key><integer>42</integer>",
            "<key>Target</key><string>real-value</string >",
            "<key>Nested</key><dict>",
            "<key>Note</key>",
            "<string><![CDATA[</dict><key>AfterNested</key><string>inside-nested</string><dict>]]></string>",
            "</dict>",
            "<key>AfterNested</key><string>outer-value</string>",
            "</dict></plist>\n",
        ),
    )
    .unwrap();

    assert_eq!(read_plist_string(&plist, "CFBundleVersion").unwrap(), "1.2.3");
    assert_eq!(
        read_plist_string(&plist, "CdataKey").unwrap(),
        "&lt;raw&gt; &amp; </string><b>x</b>"
    );
    assert_eq!(read_plist_string(&plist, "Mixed").unwrap(), "a & b &amp; c");
    assert_eq!(read_plist_string(&plist, "Empty").unwrap(), "");
    assert_eq!(read_plist_string(&plist, "LeafPi").unwrap(), "1.0.2");
    assert_eq!(read_plist_string(&plist, "Target").unwrap(), "real-value");
    assert_eq!(
        read_plist_string(&plist, "AfterNested").unwrap(),
        "outer-value"
    );
    assert!(read_plist_string(&plist, "SkippedInt").is_err());

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn xml_plist_rejects_unterminated_constructs_and_nested_leaf_tags() {
    let root = tmp_dir("xml-malformed");
    let plist = root.join("Info.plist");

    for bad in [
        "<!-- unterminated <plist><dict><key>V</key><string>1</string></dict></plist>",
        "<![CDATA[ unterminated",
        "<?xml version=\"1.0\" <plist><dict><key>V</key><string>1</string></dict></plist>",
        "<!DOCTYPE plist [ <!ENTITY x \"ok\"><plist><dict><key>V</key><string>1</string></dict></plist>",
        "<!DOCTYPE plist PUBLIC \"unclosed><plist><dict><key>V</key><string>1</string></dict></plist>",
        "<!DOCTYPE plist [ <!-- unclosed ]><plist><dict><key>V</key><string>1</string></dict></plist>",
        "<!DOCTYPE plist ]><plist><dict><key>V</key><string>1</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string attr=\"unclosed>1</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1<b>2</b></string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V<x/></key><string>1</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>Other</key><string><key>V</key><string>shadow</string></string><key>V</key><string>real</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1</integer></string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1<!-- unterminated</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1<?unterminated</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1<![CDATA[unterminated</string></dict></plist>",
        "<plist version=\"1.0\"><dict><key>V</key><string>1</dict></plist>",
    ] {
        std::fs::write(&plist, bad).unwrap();
        assert!(
            read_plist_string(&plist, "V").is_err(),
            "expected malformed plist to be rejected: {bad:?}"
        );
    }

    std::fs::remove_dir_all(&root).ok();
}

#[cfg(all(target_os = "macos", feature = "in-app"))]
mod macos_roundtrip {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::Arc;

    use crate::config::UpdaterConfig;
    use crate::hooks::DefaultHooks;
    use crate::macos::bundle::{
        bundle_info, bundle_info_with_key, find_app_bundle, verify_bundle,
    };
    use crate::macos::receipt::{
        read_staged_receipt, verify_quick_stage, verify_quick_stage_with_key,
    };
    use crate::macos::{DEFAULT_VERSION_KEY, MacPlatform, MacUpdateConfig};
    use crate::platform::Platform as _;
    use crate::store::MemoryUpdateStore;
    use crate::trust::{MacTeamPolicy, SignatureMode, TrustPolicy};

    use super::tmp_dir;

    fn build_signed_app(
        app_dir: &Path,
        bundle_id: &str,
        exe_name: &str,
        short_ver: Option<&str>,
        build_ver: &str,
    ) -> PathBuf {
        let macos_dir = app_dir.join("Contents/MacOS");
        std::fs::create_dir_all(&macos_dir).unwrap();
        let short_entry = short_ver
            .map(|v| format!("<key>CFBundleShortVersionString</key><string>{v}</string>"))
            .unwrap_or_default();
        let plist = format!(
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
                "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
                "<plist version=\"1.0\"><dict>",
                "<key>CFBundleIdentifier</key><string>{bundle_id}</string>",
                "<key>CFBundleName</key><string>{exe_name}</string>",
                "<key>CFBundleExecutable</key><string>{exe_name}</string>",
                "{short_entry}",
                "<key>CFBundleVersion</key><string>{build_ver}</string>",
                "<key>CFBundlePackageType</key><string>APPL</string>",
                "</dict></plist>\n"
            ),
            bundle_id = bundle_id,
            exe_name = exe_name,
            short_entry = short_entry,
            build_ver = build_ver,
        );
        std::fs::write(app_dir.join("Contents/Info.plist"), plist).unwrap();
        let exe = macos_dir.join(exe_name);
        std::fs::copy("/usr/bin/true", &exe).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--deep", "--sign", "-"])
            .arg(app_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "codesign failed for {}", app_dir.display());
        exe
    }

    fn zip_bundle(app_dir: &Path, out_zip: &Path) {
        let status = Command::new("/usr/bin/ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(app_dir)
            .arg(out_zip)
            .status()
            .unwrap();
        assert!(status.success(), "ditto zip failed");
    }

    #[test]
    fn macos_custom_version_key_stage_quick_receipt_and_adoption_roundtrip() {
        assert_eq!(MacUpdateConfig::default().version_key, DEFAULT_VERSION_KEY);

        let root = tmp_dir("mac-roundtrip");
        let updates = root.join("updates");
        std::fs::create_dir_all(&updates).unwrap();

        let bundle_id = "com.example.dev";
        let exe_name = "Acme";
        let live_app = root.join("Acme.app");
        let live_exe = build_signed_app(
            &live_app,
            bundle_id,
            exe_name,
            Some("0.0.0"),
            "0.0.0-dev.1",
        );

        let v2_app = root.join("build-v2/Acme.app");
        build_signed_app(
            &v2_app,
            bundle_id,
            exe_name,
            Some("0.0.0"),
            "0.0.0-dev.42",
        );
        let zip_path = root.join("v2.zip");
        zip_bundle(&v2_app, &zip_path);

        // verify_bundle must succeed even when CFBundleShortVersionString is omitted.
        let no_short_app = root.join("NoShort.app");
        build_signed_app(&no_short_app, bundle_id, exe_name, None, "0.0.0-dev.99");
        verify_bundle(&no_short_app, bundle_id, &MacTeamPolicy::Disabled, false)
            .expect("verify_bundle should not require CFBundleShortVersionString");
        assert!(bundle_info(&no_short_app).is_err());
        assert_eq!(
            bundle_info_with_key(&no_short_app, "CFBundleVersion")
                .unwrap()
                .version,
            "0.0.0-dev.99"
        );

        let make_platform = |version_key: &str| {
            let mut cfg = UpdaterConfig::new("Acme", "0.0.0-dev.1")
                .with_updates_dir(&updates)
                .with_trust(TrustPolicy {
                    signature_mode: SignatureMode::Disabled,
                    mac_team: MacTeamPolicy::Disabled,
                    ..TrustPolicy::default()
                });
            cfg.bundle_id = bundle_id.to_owned();
            cfg.prewarm = false;
            let mut mac_cfg = MacUpdateConfig::default();
            mac_cfg.skip_gatekeeper = true;
            mac_cfg.version_key = version_key.to_owned();
            MacPlatform::from_bundle(
                &live_exe,
                cfg,
                mac_cfg,
                None,
                Arc::new(MemoryUpdateStore::default()),
                Arc::new(DefaultHooks),
            )
        };

        // Malformed version_key must fail cleanly in from_bundle.
        assert!(make_platform("CFBundleVersion:nested").is_none());

        let plat = make_platform("CFBundleVersion").expect("construct MacPlatform");
        assert_eq!(plat.version(), "0.0.0-dev.1");
        assert_eq!(plat.bundle().version, "0.0.0-dev.1");

        let sha = "a".repeat(64);
        // Expected version matching CFBundleShortVersionString ("0.0.0") must fail when
        // version_key is CFBundleVersion ("0.0.0-dev.42").
        assert!(plat.stage_local_zip("0.0.0", &sha, &zip_path).is_err());

        // Staging with expected CFBundleVersion succeeds and writes an O(1) receipt.
        plat.stage_local_zip("0.0.0-dev.42", &sha, &zip_path)
            .expect("stage_local_zip with CFBundleVersion");

        let receipt = read_staged_receipt(&updates).expect("staged-bundle.json receipt");
        assert_eq!(receipt.version, "0.0.0-dev.42");
        let ready_dir = receipt.ready_dir(&updates).expect("ready_dir");
        let staged_app = find_app_bundle(&ready_dir.join("unpacked")).expect("staged app");
        let exe_rel = Path::new("Contents/MacOS/Acme");

        // Default quick-stage check fails (reads CFBundleShortVersionString = "0.0.0"),
        // while verify_quick_stage_with_key succeeds zero-subprocess on CFBundleVersion.
        assert!(
            verify_quick_stage(
                &ready_dir,
                &staged_app,
                exe_rel,
                receipt.meta(),
                bundle_id,
                "0.0.0-dev.42",
            )
            .is_err()
        );
        verify_quick_stage_with_key(
            &ready_dir,
            &staged_app,
            exe_rel,
            receipt.meta(),
            bundle_id,
            "0.0.0-dev.42",
            "CFBundleVersion",
        )
        .expect("O(1) verify_quick_stage_with_key");

        // Fresh MacPlatform adopts the persisted stage and applies it via verify_quick.
        let plat2 = make_platform("CFBundleVersion").expect("construct second MacPlatform");
        assert!(
            plat2
                .adopt_persisted_stage("0.0.0-dev.42", &sha)
                .expect("adopt_persisted_stage")
        );
        assert!(plat2.has_staged());
        plat2.apply_sync().expect("apply_sync");

        assert_eq!(
            bundle_info_with_key(&live_app, "CFBundleVersion")
                .unwrap()
                .version,
            "0.0.0-dev.42"
        );
        assert_eq!(bundle_info(&live_app).unwrap().version, "0.0.0");

        std::fs::remove_dir_all(&root).ok();
    }
}
