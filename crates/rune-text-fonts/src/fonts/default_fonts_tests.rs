use crate::fonts::face_weights::FaceWeights;
use rune_font::{FontRef, GlyphId, GlyphScratch, OutlineSink, Tag};

const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
const NATIVE: [&[u8]; 3] = [
    include_bytes!("../../assets/Inter-Regular.ttf"),
    include_bytes!("../../assets/Inter-Medium.ttf"),
    include_bytes!("../../assets/Inter-SemiBold.ttf"),
];
const WEB: [&[u8]; 3] = [
    include_bytes!("../../assets/web/Inter-Regular.ttf"),
    include_bytes!("../../assets/web/Inter-Medium.ttf"),
    include_bytes!("../../assets/web/Inter-SemiBold.ttf"),
];

#[derive(Debug, PartialEq)]
struct RecordPen(Vec<(u8, Vec<u32>)>);

impl OutlineSink for RecordPen {
    fn move_to(&mut self, x: f32, y: f32) { self.0.push((0, vec![x.to_bits(), y.to_bits()])); }
    fn line_to(&mut self, x: f32, y: f32) { self.0.push((1, vec![x.to_bits(), y.to_bits()])); }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.0.push((2, vec![cx0.to_bits(), cy0.to_bits(), x.to_bits(), y.to_bits()]));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        self.0.push((3, vec![c0x.to_bits(), c0y.to_bits(), c1x.to_bits(), c1y.to_bits(), x.to_bits(), y.to_bits()]));
    }
    fn close(&mut self) { self.0.push((4, Vec::new())); }
}

/// The web copies drop only what Rune's own rasterizer never reads (TrueType hinting and glyph
/// names): every glyph's outline and advance, the character map and the metrics match.
#[test]
fn web_fonts_keep_every_outline_advance_and_mapping() {
    for (native, web) in NATIVE.iter().zip(WEB) {
        let (a, b) = (FontRef::from_index(native, 0).unwrap(), FontRef::from_index(web, 0).unwrap());
        assert!(web.len() < native.len() * 3 / 4, "web copy should be smaller: {} vs {}", web.len(), native.len());
        for t in [b"fpgm", b"prep", b"cvt "] {
            assert!(b.table_data(Tag::new(*t)).is_none(), "web copy still has hinting table {}", String::from_utf8_lossy(t));
        }
        let (ma, mb) = (a.scaled_metrics(None, &[]), b.scaled_metrics(None, &[]));
        assert_eq!(ma, mb);
        let count = ma.glyph_count;
        assert_eq!(count, mb.glyph_count);
        let (ca, cb) = (a.cmap().unwrap(), b.cmap().unwrap());
        for c in (0..=0x10FFFFu32).filter_map(char::from_u32) {
            assert_eq!(ca.map(c), cb.map(c), "cmap differs at {c:?}");
        }
        let mut scratch = GlyphScratch::default();
        let mut draw = |font: &FontRef<'_>, g: GlyphId| {
            let mut pen = RecordPen(Vec::new());
            font.outline_glyph(g, &[], &mut scratch, &mut pen).unwrap();
            pen
        };
        for g in 0..count {
            let gid = GlyphId::new(g);
            assert_eq!(a.advance_width(gid, None, &[]), b.advance_width(gid, None, &[]), "advance differs for glyph {g}");
            let pa = draw(&a, gid);
            let pb = draw(&b, gid);
            assert_eq!(pa, pb, "outline differs for glyph {g}");
        }
    }
}

#[test]
fn canonical_bundled_inter_registers_all_three_weights_without_scanning_name_aliases() {
    use crate::fonts::blob::FontBlob as Blob;
    use crate::fonts::collection::FontCollection as Collection;
    use crate::fonts::locale::FontWeight;
    let mut collection = Collection::new();
    let mut aliases = crate::fonts::aliases::FamilyAliases::default();
    let (registered, _) = crate::fonts::default_fonts::register_boot_fonts(&mut collection, &mut aliases, &[]);
    assert!(!registered.is_empty(), "bundled Inter must register at least one family id");
    assert_eq!(aliases.len(), 0, "canonical Inter registration must skip OpenType name-table alias scans");

    let inter_id = collection.family_id(crate::fonts::default_fonts::BUNDLED_INTER_FAMILY).expect("Inter family");
    let weights: Vec<f32> = collection
        .family(inter_id)
        .expect("Inter family data")
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    for expected in crate::fonts::default_fonts::BUNDLED_INTER_WEIGHTS {
        assert!(weights.contains(&expected), "expected bundled Inter weight {expected} in {weights:?}");
    }

    // O(1) FaceWeights override works identically via register_canonical_blob_with.
    let mut custom = Collection::new();
    let overrides = [FaceWeights { family: "Inter", weight: 500.0, range: (450.0, 550.0) }];
    let blob = Blob::from_static(NATIVE[1]);
    let ids = crate::fonts::face_weights::register_canonical_blob_with(
        &mut custom,
        blob,
        "Inter",
        500.0,
        &overrides,
    );
    assert_eq!(ids.len(), 1);
    let custom_weights: Vec<FontWeight> = custom
        .family(ids[0])
        .expect("custom Inter")
        .fonts()
        .iter()
        .map(|f| f.weight())
        .collect();
    assert_eq!(custom_weights, vec![FontWeight::new(550.0)]);
}

#[cfg(not(target_arch = "wasm32"))]
mod crate_local_assets {
    use std::ffi::OsString;
    use std::fs;
    use std::path::{Component, Path, PathBuf};

    const FONT_ASSET_FILES: [&str; 12] = [
        "Inter-Regular.ttf",
        "Inter-Medium.ttf",
        "Inter-SemiBold.ttf",
        "IBMPlexMono-Regular.ttf",
        "Inter-LICENSE.txt",
        "IBMPlexMono-LICENSE.txt",
        "web/Inter-Regular.ttf",
        "web/Inter-Medium.ttf",
        "web/Inter-SemiBold.ttf",
        "web/first/Inter-Regular.ttf",
        "web/first/Inter-Medium.ttf",
        "web/first/Inter-SemiBold.ttf",
    ];
    const LICENSE_FILES: [&str; 2] = ["Inter-LICENSE.txt", "IBMPlexMono-LICENSE.txt"];
    const OFL_HEADER: &str = "SIL OPEN FONT LICENSE Version 1.1";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "rune-text-default-fonts-{label}-{}",
                std::process::id()
            ));
            if dir.exists() {
                let _ = fs::remove_dir_all(&dir).ok();
            }
            fs::create_dir_all(&dir)
                .unwrap_or_else(|e| panic!("create temp dir {}: {e}", dir.display()));
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if self.0.exists() {
                let _ = fs::remove_dir_all(&self.0).ok();
            }
        }
    }

    fn verify_font_assets_parity(
        local_assets_dir: &Path,
        workspace_assets_dir: Option<&Path>,
    ) -> Result<(), String> {
        let ws_dir = workspace_assets_dir.filter(|dir| dir.is_dir());
        for rel in FONT_ASSET_FILES {
            let local_path = local_assets_dir.join(rel);
            let local_bytes = fs::read(&local_path)
                .map_err(|e| format!("missing crate-local font asset {rel} ({}): {e}", local_path.display()))?;
            if local_bytes.is_empty() {
                return Err(format!("crate-local font asset {rel} is empty"));
            }
            if LICENSE_FILES.contains(&rel) {
                let text = std::str::from_utf8(&local_bytes)
                    .map_err(|e| format!("license {rel} is not valid UTF-8: {e}"))?;
                if !text.contains(OFL_HEADER) {
                    return Err(format!("license {rel} missing `{OFL_HEADER}` header"));
                }
            }
            if let Some(ws) = ws_dir {
                let ws_path = ws.join(rel);
                let ws_bytes = fs::read(&ws_path)
                    .map_err(|e| format!("missing workspace font asset {rel} ({}): {e}", ws_path.display()))?;
                if local_bytes != ws_bytes {
                    return Err(format!(
                        "crates/rune-text-fonts/assets/{rel} differs from crates/rune/assets/{rel}"
                    ));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn crate_local_font_assets_match_embedded_bytes_and_workspace_parity() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let local_assets = manifest_dir.join("assets");
        let workspace_assets = manifest_dir.join("../rune/assets");
        verify_font_assets_parity(&local_assets, Some(&workspace_assets))
            .expect("crate-local font assets and workspace parity check must pass");

        let native_files = if cfg!(target_os = "macos") {
            ["Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf"]
        } else {
            ["web/Inter-Regular.ttf", "web/Inter-Medium.ttf", "web/Inter-SemiBold.ttf"]
        };
        assert_eq!(super::super::DEFAULT_FONTS.len(), native_files.len());
        for (embedded, rel) in super::super::DEFAULT_FONTS.iter().zip(native_files) {
            let on_disk = fs::read(local_assets.join(rel)).expect("read local native Inter font");
            assert_eq!(*embedded, on_disk.as_slice(), "DEFAULT_FONTS mismatch for {rel}");
        }

        let cut_files = [
            "web/first/Inter-Regular.ttf",
            "web/first/Inter-Medium.ttf",
            "web/first/Inter-SemiBold.ttf",
        ];
        for (embedded, rel) in super::super::EMBEDDED_INTER_BYTES.iter().zip(cut_files) {
            let on_disk = fs::read(local_assets.join(rel)).expect("read local web/first Inter font");
            assert_eq!(*embedded, on_disk.as_slice(), "EMBEDDED_INTER_BYTES mismatch for {rel}");
        }

        let plex_on_disk = fs::read(local_assets.join("IBMPlexMono-Regular.ttf"))
            .expect("read local IBMPlexMono-Regular.ttf");
        assert_eq!(super::PLEX, plex_on_disk.as_slice());
    }

    #[test]
    fn font_asset_parity_rejects_drift_and_missing_files() {
        let tmp = TempDir::new("parity-negative");
        let local = tmp.path().join("rune-text-fonts/assets");
        let ws = tmp.path().join("rune/assets");
        let populate = |root: &Path| {
            fs::create_dir_all(root.join("web/first")).expect("create web/first");
            for rel in FONT_ASSET_FILES {
                let bytes: &[u8] = if LICENSE_FILES.contains(&rel) {
                    b"SIL OPEN FONT LICENSE Version 1.1\n"
                } else {
                    b"OTTO-synthetic-font-bytes"
                };
                fs::write(root.join(rel), bytes).expect("write synthetic asset");
            }
        };
        populate(&local);
        populate(&ws);
        verify_font_assets_parity(&local, Some(&ws)).expect("identical fixture passes");
        verify_font_assets_parity(&local, Some(&tmp.path().join("absent-rune/assets")))
            .expect("standalone layout without workspace sibling passes");

        // Drift in local copy must fail with the offending relative path.
        fs::write(local.join("web/first/Inter-Regular.ttf"), b"DRIFTED").expect("write drift");
        let err = verify_font_assets_parity(&local, Some(&ws)).expect_err("drift must fail");
        assert!(err.contains("web/first/Inter-Regular.ttf"), "unexpected error: {err}");

        // Missing local asset must fail.
        populate(&local);
        fs::remove_file(local.join("IBMPlexMono-Regular.ttf")).expect("remove local asset");
        let err = verify_font_assets_parity(&local, Some(&ws)).expect_err("missing local must fail");
        assert!(err.contains("IBMPlexMono-Regular.ttf"), "unexpected error: {err}");

        // Missing workspace sibling asset must fail when ../rune/assets exists.
        populate(&local);
        fs::remove_file(ws.join("Inter-Medium.ttf")).expect("remove workspace asset");
        let err = verify_font_assets_parity(&local, Some(&ws)).expect_err("missing sibling must fail");
        assert!(err.contains("Inter-Medium.ttf"), "unexpected error: {err}");
    }

    fn collect_non_test_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let entries = fs::read_dir(dir).unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_non_test_rs_files(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name != "tests.rs" && !name.ends_with("_tests.rs") {
                    out.push(path);
                }
            }
        }
    }

    fn strip_comments(line: &str, block_depth: &mut usize) -> String {
        let bytes = line.as_bytes();
        let mut out = String::with_capacity(line.len());
        let mut in_str = false;
        let mut escape = false;
        let mut i = 0;
        while i < bytes.len() {
            if *block_depth > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    *block_depth += 1;
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    *block_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_str {
                let ch = line[i..].chars().next().unwrap();
                out.push(ch);
                if escape {
                    escape = false;
                } else if ch == '\\' {
                    escape = true;
                } else if ch == '"' {
                    in_str = false;
                }
                i += ch.len_utf8();
                continue;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                break;
            }
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                *block_depth += 1;
                i += 2;
                continue;
            }
            if bytes[i] == b'\'' {
                if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                    out.push_str(&line[i..i + 4]);
                    i += 4;
                    continue;
                }
                if i + 2 < bytes.len()
                    && bytes[i + 1] != b'\''
                    && bytes[i + 2] == b'\''
                    && line.is_char_boundary(i + 3)
                {
                    out.push_str(&line[i..i + 3]);
                    i += 3;
                    continue;
                }
            }
            let ch = line[i..].chars().next().unwrap();
            if ch == '"' {
                in_str = true;
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn brace_info(code: &str) -> (i32, bool, bool) {
        let b = code.as_bytes();
        let (mut delta, mut has_open, mut has_semi) = (0i32, false, false);
        let (mut in_str, mut escape, mut i) = (false, false, 0usize);
        while i < b.len() {
            if in_str {
                if escape {
                    escape = false;
                } else if b[i] == b'\\' {
                    escape = true;
                } else if b[i] == b'"' {
                    in_str = false;
                }
                i += 1;
                continue;
            }
            match b[i] {
                b'"' => in_str = true,
                b'\'' => {
                    if i + 3 < b.len() && b[i + 1] == b'\\' && b[i + 3] == b'\'' {
                        i += 4;
                        continue;
                    }
                    if i + 2 < b.len() && b[i + 2] == b'\'' {
                        i += 3;
                        continue;
                    }
                }
                b'{' => {
                    delta += 1;
                    has_open = true;
                }
                b'}' => delta -= 1,
                b';' => has_semi = true,
                _ => {}
            }
            i += 1;
        }
        (delta, has_open, has_semi)
    }

    fn split_leading_attr(trimmed: &str) -> Option<(&str, &str)> {
        if !trimmed.starts_with("#[") {
            return None;
        }
        let mut depth = 0usize;
        for (i, ch) in trimmed.char_indices().skip(1) {
            match ch {
                '[' => depth += 1,
                ']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((&trimmed[..=i], &trimmed[i + 1..]));
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn is_test_only_cfg(attr: &str) -> bool {
        let Some(inner) = attr
            .strip_prefix("#[cfg(")
            .and_then(|s| s.strip_suffix(")]"))
            .map(str::trim)
        else {
            return false;
        };
        if inner == "test" {
            return true;
        }
        let Some(all_inner) = inner.strip_prefix("all(").and_then(|s| s.strip_suffix(')')) else {
            return false;
        };
        let (mut depth, mut start) = (0usize, 0usize);
        for (i, ch) in all_inner.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => depth = depth.saturating_sub(1),
                ',' if depth == 0 => {
                    if all_inner[start..i].trim() == "test" {
                        return true;
                    }
                    start = i + 1;
                }
                _ => {}
            }
        }
        all_inner[start..].trim() == "test"
    }

    fn resolve_relative_within(root: &Path, base_dir: &Path, rel: &str) -> Option<PathBuf> {
        let rel_base = base_dir.strip_prefix(root).ok()?;
        let mut stack: Vec<OsString> = Vec::new();
        for comp in rel_base.components().chain(Path::new(rel).components()) {
            match comp {
                Component::CurDir => {}
                Component::Normal(seg) => stack.push(seg.to_os_string()),
                Component::ParentDir => {
                    stack.pop()?;
                }
                Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        Some(stack.into_iter().collect())
    }

    fn scan_non_test_includes_in_source(
        manifest_dir: &Path,
        file: &Path,
        src: &str,
    ) -> Result<usize, String> {
        const DIRECTIVES: [&str; 4] = ["include_bytes!(", "include_str!(", "include!(", "#[path"];
        enum SkipState {
            Normal,
            PendingItem,
            InBlock(i32),
        }

        let base_dir = file
            .parent()
            .ok_or_else(|| format!("source file has no parent: {}", file.display()))?;
        let mut block_depth = 0usize;
        let mut state = SkipState::Normal;
        let mut non_test_code = String::with_capacity(src.len());

        for raw in src.lines() {
            let code = strip_comments(raw, &mut block_depth);
            let trimmed = code.trim();
            if trimmed.is_empty() {
                non_test_code.push('\n');
                continue;
            }
            match state {
                SkipState::InBlock(depth) => {
                    let (delta, _, _) = brace_info(&code);
                    let next = depth + delta;
                    state = if next <= 0 { SkipState::Normal } else { SkipState::InBlock(next) };
                    non_test_code.push('\n');
                    continue;
                }
                SkipState::PendingItem => {
                    if trimmed.starts_with("#[") {
                        non_test_code.push('\n');
                        continue;
                    }
                    let (delta, has_open, has_semi) = brace_info(&code);
                    if has_open {
                        state = if delta <= 0 { SkipState::Normal } else { SkipState::InBlock(delta) };
                    } else if has_semi {
                        state = SkipState::Normal;
                    }
                    non_test_code.push('\n');
                    continue;
                }
                SkipState::Normal => {}
            }

            if let Some((attr, rem)) = split_leading_attr(trimmed) {
                if is_test_only_cfg(attr) {
                    let rem = rem.trim();
                    if rem.is_empty() {
                        state = SkipState::PendingItem;
                    } else {
                        let (delta, has_open, has_semi) = brace_info(rem);
                        if has_open {
                            state = if delta <= 0 { SkipState::Normal } else { SkipState::InBlock(delta) };
                        } else if has_semi {
                            state = SkipState::Normal;
                        } else {
                            state = SkipState::PendingItem;
                        }
                    }
                    non_test_code.push('\n');
                    continue;
                }
            }

            non_test_code.push_str(&code);
            non_test_code.push('\n');
        }

        let mut checked = 0usize;
        for directive in DIRECTIVES {
            let mut pos = 0usize;
            while pos < non_test_code.len() {
                let Some(rel_idx) = non_test_code[pos..].find(directive) else {
                    break;
                };
                let idx_byte = pos + rel_idx;
                pos = idx_byte + directive.len();
                if idx_byte > 0 {
                    let prev = non_test_code.as_bytes()[idx_byte - 1];
                    if prev == b'"' || prev.is_ascii_alphanumeric() || prev == b'_' {
                        continue;
                    }
                }
                let mut after = non_test_code[pos..].trim_start();
                if directive == "#[path" {
                    let Some(rest) = after.strip_prefix('=') else {
                        continue;
                    };
                    after = rest.trim_start();
                }
                let Some(rest) = after.strip_prefix('"') else {
                    continue;
                };
                let Some(end) = rest.find('"') else {
                    continue;
                };
                let rel_path = &rest[..end];
                let line_no = non_test_code[..idx_byte].bytes().filter(|&b| b == b'\n').count() + 1;
                let resolved = resolve_relative_within(manifest_dir, base_dir, rel_path)
                    .ok_or_else(|| {
                        format!(
                            "{}:{line_no} escapes crate root via `{directive}\"{rel_path}\"`",
                            file.display(),
                        )
                    })?;
                if !manifest_dir.join(&resolved).is_file() {
                    return Err(format!(
                        "{}:{line_no} references missing crate-local file `{}`",
                        file.display(),
                        resolved.display()
                    ));
                }
                checked += 1;
            }
        }
        Ok(checked)
    }

    #[test]
    fn non_test_source_includes_stay_within_crate_root() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        collect_non_test_rs_files(&manifest_dir.join("src"), &mut files);
        assert!(!files.is_empty(), "expected non-test .rs files under src/");

        let mut total_checked = 0usize;
        for file in files {
            let src = fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            total_checked += scan_non_test_includes_in_source(manifest_dir, &file, &src)
                .unwrap_or_else(|err| panic!("{err}"));
        }
        assert!(
            total_checked >= 4,
            "expected at least 4 crate-local web font include_bytes! checks, saw {total_checked}"
        );
    }

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        feature = "embedded-sans",
    ))]
    #[test]
    fn packed_native_inter_inflates_byte_for_byte_and_shrinks_binary_payload() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let local_assets = manifest_dir.join("assets");
        let mac_files = ["Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf"];
        let unhinted_files = ["web/Inter-Regular.ttf", "web/Inter-Medium.ttf", "web/Inter-SemiBold.ttf"];
        let (native_files, other_files) = if cfg!(target_os = "macos") {
            (mac_files, unhinted_files)
        } else {
            (unhinted_files, mac_files)
        };

        let mut raw_total = 0usize;
        let mut packed_total = 0usize;

        for (i, rel) in native_files.iter().enumerate() {
            let on_disk = fs::read(local_assets.join(rel)).expect("read local native Inter font");
            let packed_on_disk = fs::read(local_assets.join(format!("{rel}.deflate")))
                .expect("read local pre-packed Inter deflate stream");
            let packed = super::super::PACKED_NATIVE_INTER[i];
            let expected_len = super::super::UNPACKED_NATIVE_INTER_LENS[i];
            assert_eq!(
                expected_len,
                on_disk.len(),
                "UNPACKED_NATIVE_INTER_LENS[{i}] must match raw assets/{rel} byte length",
            );
            assert_eq!(
                packed,
                packed_on_disk.as_slice(),
                "PACKED_NATIVE_INTER[{i}] must match assets/{rel}.deflate byte-for-byte",
            );
            let mut direct = Vec::with_capacity(expected_len);
            let initial_cap = direct.capacity();
            let initial_ptr = direct.as_ptr();
            let consumed = rune_deflate::inflate_raw_stream(packed, 0, &mut direct, 1_048_576)
                .expect("pre-packed Inter deflate stream must inflate cleanly");
            assert_eq!(
                consumed,
                packed.len(),
                "pre-packed Inter deflate stream for {rel} must have no trailing bytes",
            );
            assert_eq!(
                direct.len(),
                expected_len,
                "directly inflated {rel}.deflate length must match UNPACKED_NATIVE_INTER_LENS[{i}]",
            );
            assert_eq!(
                direct.capacity(),
                initial_cap,
                "inflating {rel}.deflate must not grow past UNPACKED_NATIVE_INTER_LENS[{i}]",
            );
            assert_eq!(
                direct.as_ptr(),
                initial_ptr,
                "inflating {rel}.deflate must not reallocate its output buffer",
            );
            assert_eq!(
                direct,
                on_disk,
                "directly inflated {rel}.deflate must match raw {rel} byte-for-byte",
            );
            raw_total += on_disk.len();
            packed_total += packed.len();

            assert!(
                packed.len() < on_disk.len() * 2 / 3,
                "expected significant DEFLATE savings for {rel}: packed {} vs raw {}",
                packed.len(),
                on_disk.len(),
            );

            let inflated = super::super::native_inter_bytes(i);
            assert_eq!(
                inflated.len(),
                on_disk.len(),
                "inflated length mismatch for {rel}",
            );
            assert_eq!(
                inflated.as_ref(),
                on_disk.as_slice(),
                "inflated bytes must match raw {rel} byte-for-byte",
            );

            // Second lookup hits the cached OnceLock allocation and Blob ID.
            let inflated_again = super::super::native_inter_bytes(i);
            assert!(
                std::sync::Arc::ptr_eq(inflated, inflated_again),
                "native_inter_bytes({i}) must return the cached OnceLock Arc",
            );

            let blob_a = super::super::native_inter_blob(i);
            let blob_b = super::super::native_inter_blob(i);
            assert_eq!(blob_a.id(), blob_b.id(), "native_inter_blob({i}) must reuse Blob ID");
            assert_eq!(
                blob_a.as_ref(),
                on_disk.as_slice(),
                "native_inter_blob({i}) bytes must match raw {rel} byte-for-byte",
            );
        }

        assert!(
            packed_total < raw_total * 6 / 10,
            "expected total packed Inter bytes ({packed_total}) to save over 40% vs raw ({raw_total})",
        );

        for rel in other_files {
            let on_disk = fs::read(local_assets.join(rel)).expect("read sibling Inter font");
            let packed = fs::read(local_assets.join(format!("{rel}.deflate")))
                .expect("read sibling Inter deflate stream");
            let mut out = Vec::with_capacity(on_disk.len());
            let consumed = rune_deflate::inflate_raw_stream(&packed, 0, &mut out, 1_048_576)
                .expect("sibling Inter deflate stream must inflate cleanly");
            assert_eq!(consumed, packed.len(), "trailing bytes in {rel}.deflate");
            assert_eq!(out, on_disk, "sibling {rel}.deflate must match {rel} byte-for-byte");
        }

        for i in 0..3 {
            let font = rune_font::FontRef::from_index(super::super::native_inter_bytes(i), 0)
                .expect("valid bundled Inter face");
            if cfg!(target_os = "macos") {
                let post = font.table_data(rune_font::Tag::new(*b"post")).expect("post table");
                assert_eq!(&post[..4], &[0, 2, 0, 0], "macOS Inter must keep post v2 glyph names");
            } else {
                assert!(!font.has_hinting(), "non-macOS bundled Inter[{i}] must be unhinted");
                for tag in [b"fpgm", b"prep", b"cvt "] {
                    assert!(font.table_data(rune_font::Tag::new(*tag)).is_none(), "unexpected {tag:?}");
                }
            }
        }
    }

    #[test]
    fn crate_root_include_scanner_catches_escape_and_ignores_comments_and_cfg_test() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let fake_file = manifest_dir.join("src/fonts/default_fonts.rs");

        let clean = r#"
// include_bytes!("../../../rune/assets/Inter-Regular.ttf")
/* include_str!("../../../rune/assets/Inter-LICENSE.txt") */
#[cfg(test)]
mod inline_tests {
    const IGNORED: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
}
#[cfg(all(test, not(target_arch = "wasm32")))]
mod gated_tests {
    const ALSO_IGNORED: &[u8] = include_bytes!("../../../rune/assets/Inter-Medium.ttf");
}
const LOCAL: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
const LOCAL_MULTILINE: &[u8] = include_bytes!(
    "../../assets/Inter-Medium.ttf"
);
"#;
        let count = scan_non_test_includes_in_source(manifest_dir, &fake_file, clean)
            .expect("comments and #[cfg(test)] blocks must be ignored");
        assert_eq!(count, 2);

        let escape = r#"
const BAD: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
"#;
        let err = scan_non_test_includes_in_source(manifest_dir, &fake_file, escape)
            .expect_err("parent-escaping include_bytes! must be rejected");
        assert!(err.contains("escapes crate root"), "unexpected error: {err}");
        assert!(err.contains("../../../rune/assets/Inter-Regular.ttf"), "unexpected error: {err}");

        let multiline_escape = r#"
const BAD_MULTILINE: &[u8] = include_bytes!(
    "../../../rune/assets/Inter-Regular.ttf"
);
"#;
        let err = scan_non_test_includes_in_source(manifest_dir, &fake_file, multiline_escape)
            .expect_err("multiline parent-escaping include_bytes! must be rejected");
        assert!(err.contains("escapes crate root"), "unexpected error: {err}");
        assert!(err.contains("../../../rune/assets/Inter-Regular.ttf"), "unexpected error: {err}");

        let multiline_path_escape = r#"
#[path =
    "../../../rune/assets/Inter-Regular.ttf"
]
mod bad_path;
"#;
        let err = scan_non_test_includes_in_source(manifest_dir, &fake_file, multiline_path_escape)
            .expect_err("multiline parent-escaping #[path = ...] must be rejected");
        assert!(err.contains("escapes crate root"), "unexpected error: {err}");
        assert!(err.contains("../../../rune/assets/Inter-Regular.ttf"), "unexpected error: {err}");

        let missing = r#"
const MISSING: &[u8] = include_bytes!("../../assets/DoesNotExist.ttf");
"#;
        let err = scan_non_test_includes_in_source(manifest_dir, &fake_file, missing)
            .expect_err("missing crate-local file must be rejected");
        assert!(err.contains("missing crate-local file"), "unexpected error: {err}");
    }

    #[test]
    fn embedded_fonts_feature_split_gates_manifests_and_sources() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let fonts_cargo = fs::read_to_string(manifest_dir.join("Cargo.toml"))
            .expect("read rune-text-fonts Cargo.toml");
        assert!(
            fonts_cargo.contains(r#"embedded-fonts = ["embedded-sans", "embedded-mono"]"#),
            "rune-text-fonts embedded-fonts must enable embedded-sans and embedded-mono",
        );
        assert!(
            fonts_cargo.contains(r#"embedded-sans = ["dep:rune-deflate"]"#),
            "rune-text-fonts must declare embedded-sans = [\"dep:rune-deflate\"]",
        );
        assert!(
            fonts_cargo.contains(r#"embedded-inter = ["embedded-sans"]"#),
            "rune-text-fonts must declare embedded-inter alias for embedded-sans",
        );
        assert!(
            fonts_cargo.contains(r#"embedded-mono = []"#),
            "rune-text-fonts must declare embedded-mono = []",
        );
        assert!(
            fonts_cargo.lines().any(|l| l.starts_with("default = ") && l.contains(r#""embedded-fonts""#)),
            "rune-text-fonts default features must keep embedded-fonts for backwards compatibility",
        );

        let text_dir = manifest_dir.join("../rune-text");
        if text_dir.join("Cargo.toml").is_file() {
            let text_cargo = fs::read_to_string(text_dir.join("Cargo.toml"))
                .expect("read rune-text Cargo.toml");
            assert!(
                text_cargo.contains(r#"embedded-fonts = ["text-full", "embedded-sans", "embedded-mono"]"#),
                "rune-text embedded-fonts must enable text-full, embedded-sans, and embedded-mono",
            );
            assert!(
                text_cargo.contains(r#"embedded-sans = ["text-full", "rune-text-fonts/embedded-sans"]"#),
                "rune-text must declare embedded-sans = [\"text-full\", \"rune-text-fonts/embedded-sans\"]",
            );
            assert!(
                text_cargo.contains(r#"embedded-inter = ["embedded-sans"]"#),
                "rune-text must declare embedded-inter alias for embedded-sans",
            );
            assert!(
                text_cargo.contains(r#"embedded-mono = ["text-full", "rune-text-fonts/embedded-mono"]"#),
                "rune-text must declare embedded-mono = [\"text-full\", \"rune-text-fonts/embedded-mono\"]",
            );
            assert!(
                text_cargo.lines().any(|l| l.starts_with("default = ") && l.contains(r#""embedded-fonts""#)),
                "rune-text default features must keep embedded-fonts for backwards compatibility",
            );
        }

        let plex_on_disk = fs::read(manifest_dir.join("assets/IBMPlexMono-Regular.ttf"))
            .expect("read local IBMPlexMono-Regular.ttf");
        assert_eq!(super::super::EMBEDDED_MONO_BYTES, plex_on_disk.as_slice());

        let mut files = Vec::new();
        collect_non_test_rs_files(&manifest_dir.join("src"), &mut files);

        let rune_dir = manifest_dir.join("../rune");
        if rune_dir.join("Cargo.toml").is_file() {
            let rune_cargo = fs::read_to_string(rune_dir.join("Cargo.toml")).expect("read rune Cargo.toml");
            assert!(
                rune_cargo.contains(r#"embedded-fonts = ["text-full", "embedded-sans", "embedded-mono", "rune-text/embedded-fonts"]"#),
                "rune embedded-fonts must forward text-full, embedded-sans, embedded-mono, and rune-text/embedded-fonts",
            );
            assert!(
                rune_cargo.contains(r#"embedded-sans = ["text-full", "rune-text/embedded-sans"]"#),
                "rune embedded-sans must forward text-full and rune-text/embedded-sans",
            );
            assert!(
                rune_cargo.contains(r#"embedded-inter = ["embedded-sans"]"#),
                "rune must declare embedded-inter alias for embedded-sans",
            );
            assert!(
                rune_cargo.contains(r#"embedded-mono = ["text-full", "rune-text/embedded-mono"]"#),
                "rune embedded-mono must forward text-full and rune-text/embedded-mono",
            );
            assert!(
                rune_cargo.lines().any(|l| l.starts_with("default = ") && l.contains(r#""embedded-fonts""#)),
                "rune default features must keep embedded-fonts for backwards compatibility",
            );
            collect_non_test_rs_files(&rune_dir.join("src"), &mut files);
        }
        for file in files {
            let src = fs::read_to_string(&file)
                .unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
            for (idx, line) in src.lines().enumerate() {
                let trimmed = line.trim();
                if trimmed.starts_with("//") {
                    continue;
                }
                assert!(
                    !trimmed.contains(r#"feature = "embedded-fonts""#),
                    "{}:{} still gates on feature = \"embedded-fonts\" instead of embedded-sans/embedded-mono: {trimmed}",
                    file.display(),
                    idx + 1,
                );
            }
        }
    }
}

#[test]
fn web_boot_registration_honors_all_four_embedded_family_combinations() {
    use crate::fonts::collection::FontCollection as Collection;

    let run = |fonts: &[&'static [u8]], embed_inter: bool, embed_mono: bool| {
        let mut collection = Collection::new();
        let mut aliases = crate::fonts::aliases::FamilyAliases::default();
        let (registered, has_embedded_inter) = super::register_web_boot_fonts_with(
            &mut collection,
            &mut aliases,
            fonts,
            &[],
            embed_inter,
            embed_mono,
        );
        let inter_id = collection.family_id("Inter");
        let inter_count = inter_id
            .and_then(|id| collection.family(id))
            .map_or(0, |f| f.fonts().len());
        let mono_id = collection.family_id("IBM Plex Mono");
        let mono_count = mono_id
            .and_then(|id| collection.family(id))
            .map_or(0, |f| f.fonts().len());
        (registered, has_embedded_inter, inter_count, mono_count)
    };

    // Empty AppSpec::fonts — all 4 (embed_inter, embed_mono) combinations.
    for (embed_inter, embed_mono, exp_inter, exp_mono) in [
        (true, true, 3, 1),
        (true, false, 3, 0),
        (false, true, 0, 1),
        (false, false, 0, 0),
    ] {
        let (registered, has_inter, inter_count, mono_count) = run(&[], embed_inter, embed_mono);
        assert_eq!(has_inter, embed_inter, "empty fonts ({embed_inter}, {embed_mono})");
        assert_eq!(inter_count, exp_inter, "Inter count ({embed_inter}, {embed_mono})");
        assert_eq!(mono_count, exp_mono, "Mono count ({embed_inter}, {embed_mono})");
        assert_eq!(
            registered.is_empty(),
            !embed_inter && !embed_mono,
            "registered emptiness ({embed_inter}, {embed_mono})",
        );
    }

    // Non-empty AppSpec::fonts supplying IBM Plex Mono: bundled Inter fills in only when
    // embed_inter is true, and IBM Plex Mono is never duplicated.
    for (embed_inter, embed_mono, exp_inter) in [
        (true, true, 3),
        (true, false, 3),
        (false, true, 0),
        (false, false, 0),
    ] {
        let (registered, has_inter, inter_count, mono_count) = run(&[PLEX], embed_inter, embed_mono);
        assert_eq!(registered.len(), 1);
        assert_eq!(has_inter, embed_inter, "custom mono ({embed_inter}, {embed_mono})");
        assert_eq!(inter_count, exp_inter);
        assert_eq!(mono_count, 1);
    }

    // Non-empty AppSpec::fonts supplying Inter: bundled Inter is never registered, and bundled
    // IBM Plex Mono fills in only when embed_mono is true.
    for (embed_inter, embed_mono, exp_mono) in [
        (true, true, 1),
        (true, false, 0),
        (false, true, 1),
        (false, false, 0),
    ] {
        let (registered, has_inter, inter_count, mono_count) = run(&[NATIVE[0]], embed_inter, embed_mono);
        assert_eq!(registered.len(), 1);
        assert!(!has_inter, "app-supplied Inter must not latch bundled Inter");
        assert_eq!(inter_count, 1);
        assert_eq!(mono_count, exp_mono, "custom Inter ({embed_inter}, {embed_mono})");
    }
}
