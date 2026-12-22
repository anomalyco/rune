use super::*;

fn visible_ids<D>(m: &TreeModel<FileNode<D>>) -> Vec<String> {
    (0..m.visible_len())
        .map(|i| m.visible_id(i).unwrap().to_owned())
        .collect()
}

fn visible_rows<D>(m: &TreeModel<FileNode<D>>) -> Vec<(String, u32, Option<bool>)> {
    (0..m.visible_len())
        .map(|i| {
            let (node, row) = m.row(i).unwrap();
            (node.path.clone(), row.depth, row.expanded)
        })
        .collect()
}

#[test]
fn empty_tree_and_key_defaults() {
    let m = FileTree::new().build(std::iter::empty::<(&str, ())>());
    assert!(m.is_empty());
    assert_eq!(m.len(), 0);
    assert_eq!(m.visible_len(), 0);
    assert_eq!(m.meta.key_str(), "files");

    let custom = FileTree::new()
        .key("custom-files")
        .build_entries(std::iter::empty::<(&str, Option<u32>)>());
    assert!(custom.is_empty());
    assert_eq!(custom.meta.key_str(), "custom-files");

    let slash_only = FileTree::new()
        .dir("")
        .dirs(["/", "///", "/////"])
        .build([("", 1u32), ("/", 2), ("////", 3)]);
    assert!(slash_only.is_empty());
    assert_eq!(slash_only.visible_len(), 0);
}

#[test]
fn deeply_nested_paths_100_levels() {
    let segments: Vec<String> = (0..100).map(|i| format!("d{i:03}")).collect();
    let dir_path = segments.join("/");
    let file_path = format!("{dir_path}/leaf.rs");

    let mut compacted = FileTree::new().build([(file_path.as_str(), 42u32)]);
    assert_eq!(compacted.len(), 2);
    assert_eq!(visible_ids(&compacted), [dir_path.clone()]);
    assert!(compacted.is_branch(&dir_path));
    assert_eq!(compacted.get(&dir_path).unwrap().name, dir_path);
    compacted.expand_all();
    assert_eq!(visible_ids(&compacted), [dir_path.clone(), file_path.clone()]);
    assert_eq!(compacted.depth(&dir_path), Some(0));
    assert_eq!(compacted.depth(&file_path), Some(1));
    assert_eq!(compacted.parent(&file_path), Some(dir_path.as_str()));
    assert_eq!(compacted.get(&file_path).unwrap().data, Some(42));

    let mut uncompacted = FileTree::new()
        .compact_folders(false)
        .build([(file_path.as_str(), 7u32)]);
    assert_eq!(uncompacted.len(), 101);
    uncompacted.expand_all();
    assert_eq!(uncompacted.visible_len(), 101);
    assert_eq!(uncompacted.depth("d000"), Some(0));
    assert_eq!(uncompacted.depth(&dir_path), Some(99));
    assert_eq!(uncompacted.depth(&file_path), Some(100));
    assert_eq!(uncompacted.get(&file_path).unwrap().name, "leaf.rs");
    assert_eq!(uncompacted.get(&file_path).unwrap().data, Some(7));
}

#[test]
fn duplicate_paths_preserve_first_file_and_deduplicate_dirs() {
    for dirs_first in [true, false] {
        let mut m = FileTree::new()
            .dirs_first(dirs_first)
            .dir("src")
            .dir("//src//")
            .build([
                ("dup.rs", 1u32),
                ("dup.rs", 2),
                ("//dup.rs//", 3),
                ("src/main.rs", 10),
                ("src//main.rs", 20),
                ("src/lib.rs", 30),
                ("src/lib.rs", 40),
                ("alpha.rs", 5),
            ]);
        m.expand_all();
        assert_eq!(m.len(), 5, "dirs_first={dirs_first}");
        assert_eq!(m.get("dup.rs").unwrap().data, Some(1));
        assert_eq!(m.get("src/main.rs").unwrap().data, Some(10));
        assert_eq!(m.get("src/lib.rs").unwrap().data, Some(30));
        assert_eq!(m.get("alpha.rs").unwrap().data, Some(5));
        let src_children: Vec<&str> = m.children(Some("src")).collect();
        assert_eq!(src_children, ["src/lib.rs", "src/main.rs"]);
    }
}

#[test]
fn shared_directory_prefixes_sort_and_compact_order() {
    let entries = [
        ("app/zeta.rs", 1u32),
        ("app/alpha.rs", 2),
        ("app-web/index.ts", 3),
        ("app_core/lib.rs", 4),
        ("app/sub/deep/one.rs", 5),
        ("app/sub/deep/two.rs", 6),
        ("app2/main.rs", 7),
        ("app10/main.rs", 8),
        ("a.rs", 9),
        ("z.rs", 10),
    ];

    let mut m = FileTree::new().build(entries);
    let top_dirs: Vec<&str> = m.children(None).take(5).collect();
    let mut expected_dirs = ["app", "app-web", "app_core", "app2", "app10"];
    expected_dirs.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(top_dirs, expected_dirs);
    let top_all: Vec<&str> = m.children(None).collect();
    assert_eq!(&top_all[5..], ["a.rs", "z.rs"]);
    let app_children: Vec<&str> = m.children(Some("app")).collect();
    assert_eq!(app_children, ["app/sub/deep", "app/alpha.rs", "app/zeta.rs"]);
    let deep_children: Vec<&str> = m.children(Some("app/sub/deep")).collect();
    assert_eq!(deep_children, ["app/sub/deep/one.rs", "app/sub/deep/two.rs"]);

    // Mixed mode interleaves folders and files by `natural_cmp` on final compacted names.
    let mixed = FileTree::new().dirs_first(false).build([
        ("b/c/leaf.rs", ()),
        ("a.rs", ()),
        ("b-other/leaf.rs", ()),
        ("c.rs", ()),
    ]);
    let actual_mixed: Vec<&str> = mixed.children(None).collect();
    let mut expected_mixed = ["b/c", "a.rs", "b-other", "c.rs"];
    expected_mixed.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(actual_mixed, expected_mixed);
    m.expand_all();
    assert_eq!(m.visible_len(), 16);
}

#[test]
fn case_insensitive_ascii_and_non_ascii_unicode_parity() {
    let ascii = ["file10.rs", "File2.rs", "file1.rs", "a.rs", "B.rs", "Alpha.rs", "alpha.rs"];
    let mut expected_ascii = ascii;
    expected_ascii.sort_by(|a, b| natural_cmp(a, b));
    let m_ascii = FileTree::new().build(ascii.iter().map(|&p| (p, ())));
    let actual_ascii: Vec<&str> = m_ascii.children(None).collect();
    assert_eq!(actual_ascii, expected_ascii);

    let unicode = [
        "zebra.txt",
        "école.txt",
        "café.txt",
        "Café.txt",
        "über.txt",
        "Über.txt",
        "file10.txt",
        "file2.txt",
        "αβγ.rs",
        "日本語.md",
    ];
    let mut expected_unicode = unicode;
    expected_unicode.sort_by(|a, b| natural_cmp(a, b));
    let m_unicode = FileTree::new().build(unicode.iter().map(|&p| (p, ())));
    let actual_unicode: Vec<&str> = m_unicode.children(None).collect();
    assert_eq!(actual_unicode, expected_unicode);

    for name in unicode {
        assert_eq!(natural_cmp(name, name), Ordering::Equal);
    }

    // Unicode nested folders and sibling files remain sorted identically to `natural_cmp`.
    let nested = FileTree::new().build([
        ("日本語/b.rs", ()),
        ("日本語/a.rs", ()),
        ("café/item10.rs", ()),
        ("café/item2.rs", ()),
    ]);
    let mut expected_roots = ["café", "日本語"];
    expected_roots.sort_by(|a, b| natural_cmp(a, b));
    let actual_roots: Vec<&str> = nested.children(None).collect();
    assert_eq!(actual_roots, expected_roots);
    assert_eq!(nested.children(Some("café")).collect::<Vec<_>>(), ["café/item2.rs", "café/item10.rs"]);
    assert_eq!(nested.children(Some("日本語")).collect::<Vec<_>>(), ["日本語/a.rs", "日本語/b.rs"]);
}

#[test]
fn expansion_and_collapse_flatten_parity() {
    let mut m = FileTree::new()
        .dir("empty")
        .build([
            ("src/main.rs", ()),
            ("src/ui/tree/mod.rs", ()),
            ("src/ui/tree/row.rs", ()),
            ("src/lib.rs", ()),
            ("README.md", ()),
        ]);

    let collapsed = [
        ("empty".to_owned(), 0, Some(false)),
        ("src".to_owned(), 0, Some(false)),
        ("README.md".to_owned(), 0, None),
    ];
    assert_eq!(visible_rows(&m), collapsed);

    m.set_expanded("src", true);
    assert_eq!(
        visible_rows(&m),
        [
            ("empty".to_owned(), 0, Some(false)),
            ("src".to_owned(), 0, Some(true)),
            ("src/ui/tree".to_owned(), 1, Some(false)),
            ("src/lib.rs".to_owned(), 1, None),
            ("src/main.rs".to_owned(), 1, None),
            ("README.md".to_owned(), 0, None),
        ]
    );

    m.expand_to("src/ui/tree/row.rs");
    assert_eq!(
        visible_rows(&m),
        [
            ("empty".to_owned(), 0, Some(false)),
            ("src".to_owned(), 0, Some(true)),
            ("src/ui/tree".to_owned(), 1, Some(true)),
            ("src/ui/tree/mod.rs".to_owned(), 2, None),
            ("src/ui/tree/row.rs".to_owned(), 2, None),
            ("src/lib.rs".to_owned(), 1, None),
            ("src/main.rs".to_owned(), 1, None),
            ("README.md".to_owned(), 0, None),
        ]
    );

    m.collapse_all();
    assert_eq!(visible_rows(&m), collapsed);

    m.expand_all();
    assert_eq!(visible_rows(&m).len(), 8);
    assert_eq!(visible_rows(&m)[0], ("empty".to_owned(), 0, Some(true)));
}

#[test]
fn leading_trailing_and_repeated_slashes_match_normalized_paths() {
    let mut m = FileTree::new()
        .dir("///empty///nested///")
        .build([
            ("//a//b/one.rs", 1u32),
            ("a//b/two.rs", 2),
            ("a/b/three.rs///", 3),
            ("///", 99),
            ("/a/b/four.rs/", 4),
            ("//root.rs//", 5),
            (".gitignore", 6),
            ("/.env/", 7),
        ]);
    m.expand_all();
    assert!(m.is_branch("empty/nested"));
    assert!(m.is_branch("a/b"));
    assert_eq!(m.get("a/b").unwrap().name, "a/b");
    assert_eq!(
        m.children(Some("a/b")).collect::<Vec<_>>(),
        ["a/b/four.rs", "a/b/one.rs", "a/b/three.rs", "a/b/two.rs"]
    );
    assert_eq!(m.get("root.rs").unwrap().data, Some(5));
    assert_eq!(m.get(".gitignore").unwrap().data, Some(6));
    assert_eq!(m.get(".env").unwrap().data, Some(7));
    assert!(m.get("").is_none());
    assert!(m.get("/").is_none());
    assert!(m.get("///").is_none());
}

#[test]
fn large_flat_directory_and_siphash_promotion_boundary() {
    let file_paths: Vec<String> = (0..1_000).rev().map(|i| format!("entry_{i:04}.rs")).collect();
    let flat_files = FileTree::new().build(file_paths.iter().enumerate().map(|(i, p)| (p.as_str(), i)));
    assert_eq!(flat_files.len(), 1_000);
    assert_eq!(flat_files.visible_len(), 1_000);
    let mut expected_files = file_paths;
    expected_files.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(visible_ids(&flat_files), expected_files);

    // 1,000 sibling subdirectories (crosses `SMALL_DIR_LIMIT = 8`), plus colliding files inserted
    // both before and after promotion, verifying folder-wins and zero lost/corrupted dir names.
    let mut entries: Vec<(String, Option<usize>)> = Vec::with_capacity(1_040);
    for i in 0..SMALL_DIR_LIMIT {
        entries.push((format!("dir_{i:04}"), Some(i)));
    }
    for i in (0..1_000).rev() {
        entries.push((format!("dir_{i:04}/child.rs"), Some(i + 10_000)));
    }
    for i in 0..20 {
        entries.push((format!("dir_{i:04}"), Some(i + 20_000)));
    }
    entries.push(("dir_0000/child.rs".to_owned(), Some(99_999)));
    entries.push(("keep.rs".to_owned(), Some(123)));

    let mut wide = FileTree::new().build_entries(entries.iter().map(|(p, d)| (p.as_str(), *d)));
    assert_eq!(wide.len(), 2_001);
    assert_eq!(wide.visible_len(), 1_001);
    for i in 0..1_000 {
        let dir_id = format!("dir_{i:04}");
        let node = wide.get(&dir_id).unwrap();
        assert!(node.dir, "expected directory at {dir_id}");
        assert_eq!(node.name, dir_id);
        assert_eq!(node.data, None);
    }
    assert_eq!(wide.get("dir_0000/child.rs").unwrap().data, Some(10_000));
    assert_eq!(wide.get("keep.rs").unwrap().data, Some(123));
    wide.expand_all();
    assert_eq!(wide.visible_len(), 2_001);
    assert_eq!(wide.visible_id(2_000), Some("keep.rs"));

    // Mixed `dirs_first(false)` across the promotion boundary with collisions and duplicates.
    let mut mixed_entries: Vec<(String, Option<usize>)> = Vec::new();
    for i in (0..16).rev() {
        mixed_entries.push((format!("item_{i:02}/leaf.rs"), Some(i)));
    }
    for i in [0usize, 7, 8, 15] {
        mixed_entries.push((format!("item_{i:02}"), Some(100 + i)));
    }
    mixed_entries.push(("item_08/leaf.rs".to_owned(), Some(999)));
    mixed_entries.push(("item_05.rs".to_owned(), Some(55)));
    mixed_entries.push(("item_05.rs".to_owned(), Some(56)));
    let mixed = FileTree::new()
        .dirs_first(false)
        .build_entries(mixed_entries.iter().map(|(p, d)| (p.as_str(), *d)));
    assert_eq!(mixed.len(), 33);
    assert_eq!(mixed.get("item_08/leaf.rs").unwrap().data, Some(8));
    assert_eq!(mixed.get("item_05.rs").unwrap().data, Some(55));
    let mut expected_top: Vec<String> = (0..16).map(|i| format!("item_{i:02}")).collect();
    expected_top.push("item_05.rs".to_owned());
    expected_top.sort_by(|a, b| natural_cmp(a, b));
    assert_eq!(visible_ids(&mixed), expected_top);
}

#[test]
fn huge_payload_directory_only_iterator_does_not_overallocate() {
    let mut m = FileTree::new().build_entries((0..524_288usize).map(|_| ("d", None::<[u8; 4096]>)));
    assert_eq!(m.len(), 1);
    assert_eq!(m.visible_len(), 1);
    assert!(m.is_branch("d"));
    assert!(!m.has_children("d"));
    let node = m.get("d").unwrap();
    assert!(node.dir);
    assert_eq!(node.name, "d");
    assert!(node.data.is_none());
    m.expand_all();
    assert_eq!(visible_ids(&m), ["d"]);
}

#[test]
fn promoted_directory_with_only_subdirs_restores_all_names() {
    let count = SMALL_DIR_LIMIT + 12;
    let paths: Vec<String> = (0..count).rev().map(|i| format!("parent/sub_{i:02}")).collect();
    let mut m = FileTree::new()
        .dirs(paths.iter().map(String::as_str))
        .build(std::iter::empty::<(&str, ())>());
    assert!(m.is_branch("parent"));
    assert_eq!(m.len(), 1 + count);
    let mut expected: Vec<String> = (0..count).map(|i| format!("parent/sub_{i:02}")).collect();
    expected.sort_by(|a, b| natural_cmp(a, b));
    m.expand_all();
    assert_eq!(m.children(Some("parent")).collect::<Vec<_>>(), expected);
    for i in 0..count {
        let name = format!("sub_{i:02}");
        let id = format!("parent/{name}");
        let node = m.get(&id).unwrap();
        assert!(node.dir);
        assert_eq!(node.name, name);
        assert!(!m.has_children(&id));
    }
}

#[test]
fn indexed_file_tree_build_preserves_nesting_empty_dirs_dups_order_and_is_branch() {
    let mut m = FileTree::new()
        .dir("empty_root")
        .dir("a/empty_child")
        .build_entries([
            ("z.rs", Some(1u32)),
            ("a/b/c/deep.rs", Some(2)),
            ("a/file10.rs", Some(10)),
            ("a/file2.rs", Some(20)),
            ("a/file2.rs", Some(99)),
            ("a/sub", None),
            ("a/b", Some(77)),
            ("", Some(0)),
            ("///", Some(0)),
        ]);
    assert!(m.data.capacity() >= m.len());
    assert_eq!(m.len(), 9);
    assert_eq!(m.children(None).collect::<Vec<_>>(), ["a", "empty_root", "z.rs"]);
    assert_eq!(
        m.children(Some("a")).collect::<Vec<_>>(),
        ["a/b/c", "a/empty_child", "a/sub", "a/file2.rs", "a/file10.rs"]
    );
    assert_eq!(m.children(Some("a/b/c")).collect::<Vec<_>>(), ["a/b/c/deep.rs"]);
    assert_eq!(m.parent("a"), None);
    assert_eq!(m.parent("a/b/c"), Some("a"));
    assert_eq!(m.parent("a/b/c/deep.rs"), Some("a/b/c"));
    assert_eq!(m.parent("a/empty_child"), Some("a"));
    assert_eq!(m.parent("a/file2.rs"), Some("a"));
    assert_eq!(m.parent("empty_root"), None);
    assert_eq!(m.parent("z.rs"), None);
    assert_eq!(m.get("a/file2.rs").unwrap().data, Some(20));

    m.expand_all();
    assert_eq!(
        visible_rows(&m),
        vec![
            ("a".into(), 0, Some(true)),
            ("a/b/c".into(), 1, Some(true)),
            ("a/b/c/deep.rs".into(), 2, None),
            ("a/empty_child".into(), 1, Some(true)),
            ("a/sub".into(), 1, Some(true)),
            ("a/file2.rs".into(), 1, None),
            ("a/file10.rs".into(), 1, None),
            ("empty_root".into(), 0, Some(true)),
            ("z.rs".into(), 0, None),
        ]
    );
    for i in 0..m.visible_len() {
        let (node, row) = m.row(i).unwrap();
        assert_eq!(row.is_branch(), node.dir);
        assert_eq!(row.is_branch(), m.is_branch(&node.path));
    }

    m.filter(|n| n.path == "a/b/c" || n.path == "z.rs");
    assert_eq!(visible_ids(&m), ["a", "a/b/c", "z.rs"]);
    assert_eq!(m.row(1).unwrap().1.expanded, None);
    assert!(m.row(1).unwrap().1.is_branch());
    assert!(!m.row(2).unwrap().1.is_branch());

    let mut mixed = FileTree::new()
        .compact_folders(false)
        .dirs_first(false)
        .build([("d1/d2/f.rs", 1u8), ("d1/a.rs", 2), ("b.rs", 3), ("d1/d2/f.rs", 4)]);
    mixed.expand_all();
    assert_eq!(visible_ids(&mixed), ["b.rs", "d1", "d1/a.rs", "d1/d2", "d1/d2/f.rs"]);
    assert_eq!(mixed.parent("d1/d2"), Some("d1"));
    assert_eq!(mixed.parent("d1/d2/f.rs"), Some("d1/d2"));
    assert_eq!(mixed.get("d1/d2/f.rs").unwrap().data, Some(1));
}

#[test]
fn deeply_compacted_path_and_huge_payload_duplicates_bound_preallocation() {
    let segments = 20_000usize;
    let mut deep = String::with_capacity(segments * 2);
    for i in 0..segments {
        if i > 0 {
            deep.push('/');
        }
        deep.push('d');
    }
    let dir_only = FileTree::new().build_entries([(deep.as_str(), None::<[u8; 4096]>)]);
    assert_eq!(dir_only.len(), 1);
    assert_eq!(dir_only.visible_len(), 1);
    assert_eq!(dir_only.get(&deep).map(|n| (n.dir, n.name.as_str())), Some((true, deep.as_str())));
    assert!(dir_only.data.capacity() <= 8, "unexpected capacity {}", dir_only.data.capacity());

    let deep_file = format!("{deep}/f.rs");
    let with_leaf = FileTree::new().build([(deep_file.as_str(), [7u8; 4096])]);
    assert_eq!(with_leaf.len(), 2);
    assert_eq!(with_leaf.parent(&deep_file), Some(deep.as_str()));
    assert!(with_leaf.data.capacity() <= 8, "unexpected capacity {}", with_leaf.data.capacity());

    // Duplicate files are deduplicated during emission, so byte-bounded `speculative_reserve` caps `nodes`.
    let dup_count = 2_048usize;
    let max_huge = speculative_cap(524_288, std::mem::size_of::<FileNode<[u8; 4096]>>());
    assert!(max_huge < dup_count);
    let dups = FileTree::new().build_entries((0..dup_count).map(|_| ("dup.rs", Some([0u8; 4096]))));
    assert_eq!(dups.len(), 1);
    assert!(dups.data.capacity() < dup_count, "capacity {} was not bounded below {dup_count}", dups.data.capacity());
    assert_eq!(speculative_cap(524_288, TREE_STATE_NODE_BYTES), MAX_PREALLOC_BYTES / TREE_STATE_NODE_BYTES);
    assert!(speculative_cap(50_000, std::mem::size_of::<FileNode<bool>>()) >= 50_000);
}
