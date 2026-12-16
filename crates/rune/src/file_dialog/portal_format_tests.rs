use super::*;
#[cfg(unix)]
fn uris(list: &[&str]) -> Vec<String> { list.iter().map(|s| (*s).into()).collect() }
#[cfg(unix)]
#[test]
fn chosen_uris_become_percent_decoded_paths() {
    assert_eq!(outcome(0, &uris(&["file:///home/a/My%20Export%20%E5%BD%95.csv"])).unwrap(),
        Some(PathBuf::from("/home/a/My Export 录.csv")));
    assert_eq!(outcome(0, &uris(&["file://localhost/tmp/a%2fb", "file:///tmp/second"])).unwrap(),
        Some(PathBuf::from("/tmp/a/b")));
    assert_eq!(outcome(0, &uris(&["file://LOCALHOST/tmp/a"])).unwrap(), Some(PathBuf::from("/tmp/a")));
    assert_eq!(outcome(0, &[]).unwrap(), None);
    // A malformed or truncated escape stays literal.
    assert_eq!(uri_path("file:///tmp/100%").unwrap(), PathBuf::from("/tmp/100%"));
    assert_eq!(uri_path("file:///tmp/1%2").unwrap(), PathBuf::from("/tmp/1%2"));
    assert_eq!(uri_path("file:///tmp/%zz").unwrap(), PathBuf::from("/tmp/%zz"));
    // Non-UTF-8 names survive as bytes.
    assert_eq!(uri_path("file:///tmp/%FF").unwrap().as_os_str().as_bytes(), b"/tmp/\xff");
    assert!(uri_path("file://server/share/a").is_err());
    assert!(uri_path("https://example.com/a").is_err());
}
#[cfg(unix)]
#[test]
fn outcome_many_decodes_all_uris_and_rejects_non_local_ones() {
    assert_eq!(
        outcome_many(0, &uris(&["file:///home/a/My%20Export%20%E5%BD%95.csv", "file://localhost/tmp/a%2fb"])).unwrap(),
        Some(vec![PathBuf::from("/home/a/My Export 录.csv"), PathBuf::from("/tmp/a/b")])
    );
    assert_eq!(outcome_many(0, &[]).unwrap(), None);
    assert!(outcome_many(0, &uris(&["file:///tmp/ok", "https://example.com/bad"])).is_err());
    assert!(outcome_many(0, &uris(&["file://server/share/a"])).is_err());
    assert_eq!(outcome_many(1, &uris(&["file:///tmp/a"])).unwrap(), None);
    assert_eq!(outcome_many(2, &[]).unwrap(), None);
    assert!(outcome_many(3, &[]).is_err());
}
#[cfg(unix)]
#[test]
fn cancelled_or_ended_dialog_is_no_choice() {
    assert_eq!(outcome(1, &uris(&["file:///tmp/a"])).unwrap(), None);
    assert_eq!(outcome(2, &[]).unwrap(), None);
    assert!(outcome(3, &[]).is_err());
}
#[test]
fn extension_glob_folds_ascii_letters_and_preserves_other_syntax() {
    // Lowercase, uppercase, and mixed-case ASCII all normalize identically.
    assert_eq!(extension_glob("ncz"), "*.[nN][cC][zZ]");
    assert_eq!(extension_glob("NCZ"), "*.[nN][cC][zZ]");
    assert_eq!(extension_glob("NcZ"), "*.[nN][cC][zZ]");
    assert_eq!(extension_glob("GeoJSON"), "*.[gG][eE][oO][jJ][sS][oO][nN]");
    // Multi-dot compound extensions.
    assert_eq!(extension_glob("tar.gz"), "*.[tT][aA][rR].[gG][zZ]");
    assert_eq!(extension_glob("d.ts"), "*.[dD].[tT][sS]");
    // Digits and punctuation stay literal.
    assert_eq!(extension_glob("mp4"), "*.[mM][pP]4");
    assert_eq!(extension_glob("7z"), "*.7[zZ]");
    assert_eq!(extension_glob("001"), "*.001");
    assert_eq!(extension_glob("c++"), "*.[cC]++");
    assert_eq!(extension_glob("foo-bar_1"), "*.[fF][oO][oO]-[bB][aA][rR]_1");
    // Inline wildcards stay literal.
    assert_eq!(extension_glob("doc*"), "*.[dD][oO][cC]*");
    assert_eq!(extension_glob("jpe?g"), "*.[jJ][pP][eE]?[gG]");
    // Non-ASCII characters are preserved verbatim (no locale-dependent/multi-char folding).
    assert_eq!(extension_glob("café"), "*.[cC][aA][fF]é");
    assert_eq!(extension_glob("döß"), "*.[dD]öß");
    assert_eq!(extension_glob("İ"), "*.İ");
    assert_eq!(extension_glob("录"), "*.录");
    assert_eq!(extension_glob("тест"), "*.тест");
    // Existing bracket character classes and escapes are preserved without double-wrapping.
    assert_eq!(extension_glob("[nN][cC][zZ]"), "*.[nN][cC][zZ]");
    assert_eq!(extension_glob("r[0-9][0-9]"), "*.[rR][0-9][0-9]");
    assert_eq!(extension_glob("[a-z]"), "*.[a-z]");
    assert_eq!(extension_glob("[]a]x"), "*.[]a][xX]");
    assert_eq!(extension_glob("[!a]x"), "*.[!a][xX]");
    assert_eq!(extension_glob("[!]a]x"), "*.[!]a][xX]");
    assert_eq!(extension_glob("[^]a]x"), "*.[^]a][xX]");
    assert_eq!(extension_glob("foo[bar"), "*.[fF][oO][oO][bar");
    assert_eq!(extension_glob("foo]bar"), "*.[fF][oO][oO]][bB][aA][rR]");
    assert_eq!(extension_glob(r"a\nb"), r"*.[aA]\n[bB]");
    assert_eq!(extension_glob(r"a\[b"), r"*.[aA]\[[bB]");
    assert_eq!(extension_glob(r"[\]]a"), r"*.[\]][aA]");
    assert_eq!(extension_glob(r"a\"), r"*.[aA]\");
}
#[test]
fn filters_folders_and_parents_use_portal_formats() {
    let options = FileDialogOptions::default()
        .filter("Exports", &["csv", ".json", "*.txt"])
        .filter("Empty", &[])
        .filter("", &["wav"])
        .filter("", &["ncz", "image/*"])
        .filter("All files", &["*"])
        .filter("Any", &["*.*"]);
    assert_eq!(filters(&options), vec![
        ("Exports".to_string(), vec![
            (0, "*.[cC][sS][vV]".to_string()),
            (0, "*.[jJ][sS][oO][nN]".to_string()),
            (0, "*.[tT][xX][tT]".to_string()),
        ]),
        ("*.wav".to_string(), vec![(0, "*.[wW][aA][vV]".to_string())]),
        ("*.ncz, image/*".to_string(), vec![
            (0, "*.[nN][cC][zZ]".to_string()),
            (1, "image/*".to_string()),
        ]),
        ("All files".to_string(), vec![(0, "*".to_string())]),
        ("Any".to_string(), vec![(0, "*".to_string())]),
    ]);
    let case_options = FileDialogOptions::new()
        .filter("NCZ", &["ncz", ".NCZ", "*.NcZ"])
        .filter("Archives", &["tar.gz", "mp4"])
        .filter("Unicode", &["café"])
        .filter("", &["*"]);
    assert_eq!(filters(&case_options), vec![
        ("NCZ".to_string(), vec![
            (0, "*.[nN][cC][zZ]".to_string()),
            (0, "*.[nN][cC][zZ]".to_string()),
            (0, "*.[nN][cC][zZ]".to_string()),
        ]),
        ("Archives".to_string(), vec![
            (0, "*.[tT][aA][rR].[gG][zZ]".to_string()),
            (0, "*.[mM][pP]4".to_string()),
        ]),
        ("Unicode".to_string(), vec![(0, "*.[cC][aA][fF]é".to_string())]),
        ("*".to_string(), vec![(0, "*".to_string())]),
    ]);
    let mime_options = FileDialogOptions::new()
        .filter("Images", &["image/*", "png", "image/"])
        .filter("", &["IMAGE/PNG"])
        .filter("All MIME", &["*/*"])
        .filter("Invalid", &["/png", "text/plain; charset=utf-8"]);
    assert_eq!(filters(&mime_options), vec![
        ("Images".to_string(), vec![(1, "image/*".to_string()), (0, "*.[pP][nN][gG]".to_string())]),
        ("image/png".to_string(), vec![(1, "image/png".to_string())]),
        ("All MIME".to_string(), vec![(0, "*".to_string())]),
    ]);
    #[cfg(unix)]
    {
        assert_eq!(path_bytes(Path::new("/home/a/Downloads")).as_deref(), Some(&b"/home/a/Downloads\0"[..]));
        assert_eq!(path_bytes(Path::new("")), None);
        assert_eq!(path_bytes(Path::new("/tmp/a\0b")), None);
    }
    assert_eq!(parent_window(0, None), "");
    assert_eq!(parent_window(0x3a0000f, None), "x11:3a0000f");
    assert_eq!(parent_window(0, Some("7f2d3a1e-9b")), "wayland:7f2d3a1e-9b");
    assert_eq!(parent_window(0, Some("")), "");
    assert_eq!(parent_window(0x3a0000f, Some("7f2d3a1e-9b")), "x11:3a0000f", "a focused X11 window stays the parent");
}
#[test]
fn match_current_filter_maps_portal_reply_to_original_index() {
    let options = FileDialogOptions::new()
        .filter("Empty", &[])
        .filter("HRT", &["hrt"])
        .filter("Invalid", &["image/", "/png"])
        .filter("NCZ", &["ncz"])
        .filter("", &["dxf"])
        .filter("PNG MIME", &["image/png"])
        .filter("Duplicate", &["csv"])
        .filter("Duplicate", &["csv"]);

    let sent = filters_indexed(&options);
    assert_eq!(sent.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1, 3, 4, 5, 6, 7]);

    // Exact matches including ASCII case-insensitive globs from #4157.
    let ncz = ("NCZ".to_owned(), vec![(0u32, "*.[nN][cC][zZ]".to_owned())]);
    assert_eq!(match_current_filter(&sent, &ncz), Some(3));
    // Unnamed filter keeps its human-readable `*.dxf` label paired with case-folded glob.
    let dxf = ("*.dxf".to_owned(), vec![(0u32, "*.[dD][xX][fF]".to_owned())]);
    assert_eq!(match_current_filter(&sent, &dxf), Some(4));
    // MIME filter match.
    let png = ("PNG MIME".to_owned(), vec![(1u32, "image/png".to_owned())]);
    assert_eq!(match_current_filter(&sent, &png), Some(5));
    // Duplicate filters resolve deterministically to the first index.
    let dup = ("Duplicate".to_owned(), vec![(0u32, "*.[cC][sS][vV]".to_owned())]);
    assert_eq!(match_current_filter(&sent, &dup), Some(6));
    // Mismatched pattern with same label does not falsely match.
    let wrong_glob = ("NCZ".to_owned(), vec![(0u32, "*.ncz".to_owned())]);
    assert_eq!(match_current_filter(&sent, &wrong_glob), None);
    // Unknown label / empty sent list return None.
    let unknown = ("PDF".to_owned(), vec![(0u32, "*.[pP][dD][fF]".to_owned())]);
    assert_eq!(match_current_filter(&sent, &unknown), None);
    assert_eq!(match_current_filter(&[], &ncz), None);
}
#[cfg(unix)]
#[test]
fn outcome_save_pairs_decoded_path_with_matched_filter_index() {
    let options = FileDialogOptions::new()
        .filter("Empty", &[])
        .filter("HRT", &["hrt"])
        .filter("DXF", &["dxf"]);
    let sent = filters_indexed(&options);
    let dxf = ("DXF".to_owned(), vec![(0u32, "*.[dD][xX][fF]".to_owned())]);
    let unknown = ("Other".to_owned(), vec![(0u32, "*.[xX]".to_owned())]);

    assert_eq!(
        outcome_save(0, &uris(&["file:///tmp/my%20part.dxf"]), Some(&dxf), &sent).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/tmp/my part.dxf"), filter_index: Some(2) })
    );
    assert_eq!(
        outcome_save(0, &uris(&["file:///tmp/part"]), Some(&unknown), &sent).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/tmp/part"), filter_index: None })
    );
    assert_eq!(
        outcome_save(0, &uris(&["file:///tmp/part"]), None, &sent).unwrap(),
        Some(SaveFileChoice { path: PathBuf::from("/tmp/part"), filter_index: None })
    );
    assert_eq!(outcome_save(0, &[], Some(&dxf), &sent).unwrap(), None);
    assert_eq!(outcome_save(1, &uris(&["file:///tmp/part.dxf"]), Some(&dxf), &sent).unwrap(), None);
    assert_eq!(outcome_save(2, &[], Some(&dxf), &sent).unwrap(), None);
    assert!(outcome_save(3, &[], Some(&dxf), &sent).is_err());
    assert!(outcome_save(0, &uris(&["https://example.com/a.dxf"]), Some(&dxf), &sent).is_err());
}
#[test]
fn accept_label_forwards_non_blank_and_rejects_empty_whitespace_or_nul() {
    assert_eq!(accept_label(&FileDialogOptions::default()), None);
    assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("")), None);
    assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("   \t\n")), None);
    assert_eq!(accept_label(&FileDialogOptions::new().confirm_label("bad\0label")), None);
    assert_eq!(
        accept_label(&FileDialogOptions::new().confirm_label("Öffnen")),
        Some("Öffnen")
    );
    assert_eq!(
        accept_label(&FileDialogOptions::new().confirm_label("_Export")),
        Some("_Export")
    );
}

#[test]
fn choices_format_boolean_tuples_and_parse_reply_with_default_fallback() {
    let options = FileDialogOptions::new()
        .checkbox("", "Empty ID", true)
        .checkbox("blank_label", "   ", true)
        .checkbox("bad\0id", "Nul ID", true)
        .checkbox("readonly", "Open read-only", false)
        .checkbox("hidden", "Include hidden files", true)
        .checkbox("readonly", "Duplicate ignored", true);

    assert_eq!(
        choices(&options),
        vec![
            ("readonly".to_owned(), "Open read-only".to_owned(), Vec::new(), "false".to_owned()),
            ("hidden".to_owned(), "Include hidden files".to_owned(), Vec::new(), "true".to_owned()),
        ]
    );

    // Portal returns explicit boolean strings for both checkboxes.
    let reply = vec![
        ("readonly".to_owned(), "true".to_owned()),
        ("hidden".to_owned(), "false".to_owned()),
        ("extra".to_owned(), "true".to_owned()),
    ];
    assert_eq!(checked_from_choices(&options, &reply), vec!["readonly".to_owned()]);

    // Both unchecked returns empty vec (does not fall back to default when explicitly "false").
    let all_false = vec![
        ("readonly".to_owned(), "false".to_owned()),
        ("hidden".to_owned(), "false".to_owned()),
    ];
    assert!(checked_from_choices(&options, &all_false).is_empty());

    // Omitted choices (older portal) fall back to initial defaults.
    assert_eq!(checked_from_choices(&options, &[]), vec!["hidden".to_owned()]);
    assert!(checked_from_choices(&FileDialogOptions::default(), &reply).is_empty());
}
