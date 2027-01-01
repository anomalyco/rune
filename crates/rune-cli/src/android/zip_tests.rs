use crate::android::zip::{ZipArchive, crc32, normalize_zip_path};

#[test]
fn zip_archive_tolerates_dir_entries_and_rejects_traversal_and_symlinks() {
    // Build a raw ZIP containing directory entries (`./`, duplicate `META-INF/`) + a file.
    let valid = build_raw_zip(&[
        ("./", b"", 0),
        ("META-INF/", b"", 0),
        ("META-INF/", b"", 0),
        ("res/values/strings.xml", b"<resources/>", 0),
    ]);
    let parsed = ZipArchive::parse(&valid).unwrap();
    let files: Vec<&str> = parsed
        .entries()
        .iter()
        .filter(|e| !e.is_dir)
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(files, vec!["res/values/strings.xml"]);

    // Path traversal rejected.
    let traversal = build_raw_zip(&[("../evil.txt", b"bad", 0)]);
    let err = ZipArchive::parse(&traversal)
        .err()
        .expect("expected traversal error");
    assert!(err.message.contains(".."), "{}", err.message);

    // Nested Windows drive prefixes rejected on every segment (prevents Windows Zip-Slip
    // after stripping `res/`, `assets/`, `libs/`, or `META-INF/proguard/`).
    for bad in [
        "res/C:/evil/out.xml",
        "libs/D:/evil.jar",
        "assets/C:\\evil.bin",
        "META-INF/proguard/E:/rules.pro",
    ] {
        let err = normalize_zip_path(bad).unwrap_err();
        assert!(err.message.contains("drive prefix"), "{bad}: {}", err.message);
        let zip = build_raw_zip(&[(bad, b"bad", 0)]);
        let err = ZipArchive::parse(&zip)
            .err()
            .expect("expected drive prefix error");
        assert!(err.message.contains("drive prefix"), "{bad}: {}", err.message);
    }

    // Unix symlink entry rejected.
    let symlink_attrs = (0o120777u32) << 16;
    let symlink_zip = build_raw_zip(&[("res/link", b"/etc/passwd", symlink_attrs)]);
    let err = ZipArchive::parse(&symlink_zip)
        .err()
        .expect("expected symlink error");
    assert!(err.message.contains("symlink"), "{}", err.message);
}

fn build_raw_zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for (name, data, external_attrs) in entries {
        let lfh_offset = out.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        let name_bytes = name.as_bytes();
        let name_len = name_bytes.len() as u16;
        let version_made_by: u16 = (3 << 8) | 20; // Unix

        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0x0021u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&version_made_by.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0x0021u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&len.to_le_bytes());
        cd.extend_from_slice(&name_len.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&external_attrs.to_le_bytes());
        cd.extend_from_slice(&lfh_offset.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);

    let count = entries.len() as u16;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
