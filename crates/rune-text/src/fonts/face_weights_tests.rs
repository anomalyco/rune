use std::sync::Arc;

use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::collection::FontCollection as Collection;
use crate::fonts::locale::{FontStyle, FontWeight, FontWidth};
use skrifa::raw::TableProvider as _;
use skrifa::raw::tables::head::MacStyle;

use super::{
    FaceWeights, ProbedTarget, probe_faces, probe_single_face_override, register_blob_with,
};

const INTER_REG: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const INTER_MED: &[u8] = include_bytes!("../../../rune/assets/Inter-Medium.ttf");
const INTER_SEMI: &[u8] = include_bytes!("../../../rune/assets/Inter-SemiBold.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");
const GEIST: &[u8] = include_bytes!("../../../../www/public/fonts/geist.ttf");

/// Reference oracle matching the pre-skrifa `Collection::register_fonts` probing path.
fn probe_via_collection(
    blob: &Blob,
    faces: &[FaceWeights],
) -> Option<(Vec<ProbedTarget>, Option<FontWeight>)> {
    let mut probe = Collection::new();
    let probed = probe.register_fonts(blob.clone(), None);
    if probed.is_empty() {
        return None;
    }
    let override_weight = match probed.as_slice() {
        [(id, fonts)] => match fonts.as_slice() {
            [font] => probe
                .family_name(*id)
                .and_then(|name| super::range_in(faces, &name, font.weight().value()))
                .map(|range| FontWeight::new(range.1)),
            _ => None,
        },
        _ => None,
    };
    let mut targets = Vec::new();
    for (family_id, fonts) in probed {
        let Some(name) = probe.family_name(family_id).map(|s| s.to_string()) else {
            continue;
        };
        for font in fonts {
            let effective_weight = override_weight.unwrap_or_else(|| font.weight());
            targets.push((name.clone(), font.width(), font.style(), effective_weight));
        }
    }
    Some((targets, override_weight))
}

/// Packs one or more standalone SFNT fonts into a valid TrueType Collection (`ttcf` v1.0) by
/// relocating each face's table directory offsets relative to the collection start.
fn pack_ttc(fonts: &[&[u8]]) -> Vec<u8> {
    let count = fonts.len() as u32;
    let header_len = 12 + fonts.len() * 4;
    let mut out = Vec::with_capacity(header_len + fonts.iter().map(|f| f.len() + 4).sum::<usize>());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&count.to_be_bytes());
    let offsets_pos = out.len();
    out.resize(header_len, 0);

    for (idx, font) in fonts.iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let face_off = out.len() as u32;
        out[offsets_pos + idx * 4..offsets_pos + idx * 4 + 4]
            .copy_from_slice(&face_off.to_be_bytes());
        out.extend_from_slice(font);
        let num_tables = u16::from_be_bytes([font[4], font[5]]) as usize;
        for t in 0..num_tables {
            let off_pos = face_off as usize + 12 + t * 16 + 8;
            let orig = u32::from_be_bytes([
                out[off_pos],
                out[off_pos + 1],
                out[off_pos + 2],
                out[off_pos + 3],
            ]);
            out[off_pos..off_pos + 4].copy_from_slice(&(orig + face_off).to_be_bytes());
        }
    }
    out
}

/// Rebuilds an SFNT font with `drop_tag` removed and optional `head.macStyle` patched.
fn rewrite_sfnt(sfnt: &[u8], drop_tag: Option<&[u8; 4]>, patch_mac_style: Option<u16>) -> Vec<u8> {
    let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
    let mut kept: Vec<([u8; 4], u32, Vec<u8>)> = Vec::with_capacity(num_tables);
    for t in 0..num_tables {
        let rec = &sfnt[12 + t * 16..12 + (t + 1) * 16];
        let tag = [rec[0], rec[1], rec[2], rec[3]];
        if drop_tag == Some(&tag) {
            continue;
        }
        let checksum = u32::from_be_bytes([rec[4], rec[5], rec[6], rec[7]]);
        let offset = u32::from_be_bytes([rec[8], rec[9], rec[10], rec[11]]) as usize;
        let length = u32::from_be_bytes([rec[12], rec[13], rec[14], rec[15]]) as usize;
        let mut data = sfnt[offset..offset + length].to_vec();
        if &tag == b"head"
            && let Some(style) = patch_mac_style
        {
            data[44..46].copy_from_slice(&style.to_be_bytes());
        }
        kept.push((tag, checksum, data));
    }

    let n = kept.len() as u16;
    let mut entry_selector = 0u16;
    let mut max_pow2 = 1u16;
    while max_pow2.saturating_mul(2) <= n {
        max_pow2 *= 2;
        entry_selector += 1;
    }
    let search_range = max_pow2 * 16;
    let range_shift = n * 16 - search_range;

    let mut out = Vec::with_capacity(sfnt.len());
    out.extend_from_slice(&sfnt[0..4]);
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&search_range.to_be_bytes());
    out.extend_from_slice(&entry_selector.to_be_bytes());
    out.extend_from_slice(&range_shift.to_be_bytes());

    let dir_start = out.len();
    out.resize(dir_start + kept.len() * 16, 0);
    for (idx, (tag, checksum, data)) in kept.iter().enumerate() {
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
        let offset = out.len() as u32;
        let length = data.len() as u32;
        out.extend_from_slice(data);
        let rec_off = dir_start + idx * 16;
        out[rec_off..rec_off + 4].copy_from_slice(tag);
        out[rec_off + 4..rec_off + 8].copy_from_slice(&checksum.to_be_bytes());
        out[rec_off + 8..rec_off + 12].copy_from_slice(&offset.to_be_bytes());
        out[rec_off + 12..rec_off + 16].copy_from_slice(&length.to_be_bytes());
    }
    out
}

#[test]
fn probe_faces_matches_collection_on_static_and_variable_fonts() {
    let overrides = [
        FaceWeights { family: "Inter", weight: 500.0, range: (450.0, 599.0) },
        FaceWeights { family: "ibm plex mono", weight: 400.0, range: (100.0, 550.0) },
        FaceWeights { family: "Geist", weight: 400.0, range: (100.0, 520.0) },
    ];

    for (label, bytes) in [
        ("Inter-Regular", INTER_REG),
        ("Inter-Medium", INTER_MED),
        ("Inter-SemiBold", INTER_SEMI),
        ("IBM Plex Mono", PLEX),
        ("Geist variable", GEIST),
    ] {
        let blob = Blob::from_static(bytes);
        for faces in [&[][..], &overrides[..]] {
            let expected = probe_via_collection(&blob, faces);
            let actual = probe_faces(&blob, faces);
            assert_eq!(actual, expected, "probe_faces mismatch for {label} (faces={})", faces.len());
            let fast = probe_single_face_override(&blob, faces);
            assert_eq!(
                fast,
                expected.as_ref().map(|(_, w)| *w),
                "probe_single_face_override mismatch for {label}",
            );
        }
    }

    // Confirm overrides apply only to matched weights.
    let med_blob = Blob::from_static(INTER_MED);
    assert_eq!(probe_single_face_override(&med_blob, &overrides), Some(Some(FontWeight::new(599.0))));
    let semi_blob = Blob::from_static(INTER_SEMI);
    assert_eq!(probe_single_face_override(&semi_blob, &overrides), Some(None));
}

#[test]
fn probe_faces_handles_multi_face_ttc_without_applying_single_face_override() {
    let ttc = pack_ttc(&[INTER_REG, INTER_SEMI]);
    let blob = Blob::from_vec(ttc);
    let overrides = [
        FaceWeights { family: "Inter", weight: 400.0, range: (100.0, 599.0) },
        FaceWeights { family: "Inter", weight: 600.0, range: (600.0, 900.0) },
    ];

    let expected = probe_via_collection(&blob, &overrides).expect("TTC must probe cleanly");
    let actual = probe_faces(&blob, &overrides).expect("skrifa probe_faces must parse TTC");
    assert_eq!(actual.1, None, "multi-face TTC must never apply a single-face override");
    assert_eq!(actual.0.len(), 2, "TTC must report both faces");
    assert_eq!(actual, expected);
    assert_eq!(probe_single_face_override(&blob, &overrides), Some(None));

    // Additive registration keeps both TTC faces at their native weights.
    let mut collection = Collection::new();
    let mut aliases = crate::fonts::aliases::FamilyAliases::default();
    let ids = register_blob_with(&mut collection, &mut aliases, blob, &overrides);
    assert_eq!(ids.len(), 1);
    let weights: Vec<f32> = collection
        .family(ids[0])
        .expect("Inter TTC family")
        .fonts()
        .iter()
        .map(|f| f.weight().value())
        .collect();
    assert_eq!(weights, vec![400.0, 600.0]);
}

#[test]
fn probe_faces_falls_back_to_head_without_os2_and_rejects_unusable_blobs() {
    // 1. Missing OS/2 with normal head.macStyle -> weight 400, normal style.
    let no_os2 = rewrite_sfnt(INTER_REG, Some(b"OS/2"), Some(0));
    let no_os2_blob = Blob::from_vec(no_os2);
    assert_eq!(probe_faces(&no_os2_blob, &[]), probe_via_collection(&no_os2_blob, &[]));
    let (targets, _) = probe_faces(&no_os2_blob, &[]).expect("head-only font must probe");
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].1, FontWidth::default());
    assert_eq!(targets[0].2, FontStyle::Normal);
    assert_eq!(targets[0].3, FontWeight::default());

    // 2. Missing OS/2 with BOLD | ITALIC in head.macStyle -> weight 700, Italic style.
    let bold_italic_bits = (MacStyle::BOLD | MacStyle::ITALIC).bits();
    let head_bi = rewrite_sfnt(INTER_REG, Some(b"OS/2"), Some(bold_italic_bits));
    let parsed_head = skrifa::raw::FontRef::from_index(&head_bi, 0)
        .expect("patched font parses")
        .head()
        .expect("head present");
    assert_eq!(parsed_head.mac_style(), MacStyle::BOLD | MacStyle::ITALIC);
    let head_bi_blob = Blob::from_vec(head_bi);
    let overrides = [FaceWeights { family: "Inter", weight: 700.0, range: (600.0, 900.0) }];
    assert_eq!(probe_faces(&head_bi_blob, &overrides), probe_via_collection(&head_bi_blob, &overrides));
    let (bi_targets, bi_override) = probe_faces(&head_bi_blob, &overrides).expect("head bold+italic");
    assert_eq!(bi_override, Some(FontWeight::new(900.0)));
    assert_eq!(bi_targets[0].2, FontStyle::Italic);
    assert_eq!(bi_targets[0].3, FontWeight::new(900.0));

    // 3. Missing cmap -> rejected identically to fontique::Collection::register_fonts.
    let no_cmap = rewrite_sfnt(INTER_REG, Some(b"cmap"), None);
    let no_cmap_blob = Blob::from_vec(no_cmap);
    assert_eq!(probe_faces(&no_cmap_blob, &[]), None);
    assert_eq!(probe_single_face_override(&no_cmap_blob, &[]), None);
    assert_eq!(probe_via_collection(&no_cmap_blob, &[]), None);

    // 4. Empty and garbage bytes -> None.
    for bad in [&[][..], &b"not an sfnt font"[..]] {
        let blob = Blob::from_static(bad);
        assert_eq!(probe_faces(&blob, &[]), None);
        assert_eq!(probe_single_face_override(&blob, &[]), None);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn warm_fonts_caches_custom_font_slice_for_reuse() {
    static CUSTOM_WARM_SLICE: [&[u8]; 1] = [PLEX];
    super::warm_fonts(&CUSTOM_WARM_SLICE);
    let first = crate::system::shared_fonts::SharedDefaultFonts::for_custom(&CUSTOM_WARM_SLICE)
        .expect("custom font slice cached after warm_fonts");
    let second = crate::system::shared_fonts::SharedDefaultFonts::for_custom(&CUSTOM_WARM_SLICE)
        .expect("subsequent lookup hits same cached store");
    assert!(Arc::ptr_eq(&first, &second), "warm_fonts must populate the shared OnceLock store");
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
#[test]
fn warm_default_fonts_initializes_regular_only_without_eager_heavy_weights() {
    use crate::fonts::default_fonts::BundledInterMask;
    let fresh = crate::system::shared_fonts::SharedDefaultFonts::new();
    super::warm_default_fonts_store(&fresh);
    let mask = fresh.bundled_inter_mask();
    assert_eq!(
        mask,
        BundledInterMask::REGULAR_400,
        "warm_default_fonts must keep Medium500 and SemiBold600 uninflated on cold start",
    );
    assert!(!mask.contains(BundledInterMask::MEDIUM_500));
    assert!(!mask.contains(BundledInterMask::SEMIBOLD_600));
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(test, feature = "embedded-sans"),
))]
#[test]
fn lazy_bundled_inter_honors_weight_overrides_below_400_on_cold_query() {
    use crate::fonts::default_fonts::BundledInterMask;

    // Without overrides, <= 400 stays Regular400-only; with declared overrides (e.g. Medium 500
    // remapped down to 300), even weight <= 400 requests Medium500 + SemiBold600 before matching.
    assert_eq!(BundledInterMask::for_weight(300.0, false), BundledInterMask::NONE);
    assert_eq!(BundledInterMask::for_weight(400.0, false), BundledInterMask::NONE);
    assert_eq!(
        BundledInterMask::for_weight(300.0, true),
        BundledInterMask::MEDIUM_500.union(BundledInterMask::SEMIBOLD_600),
    );
    assert_eq!(
        BundledInterMask::for_weight(400.0, true),
        BundledInterMask::MEDIUM_500.union(BundledInterMask::SEMIBOLD_600),
    );

    // Exercise a cold TextSystem weight-300 lookup with Inter Medium (500) remapped down to 300
    // without mutating process-wide DECLARED (parallel-test safe).
    static OVERRIDE_MEDIUM_TO_300: [FaceWeights; 1] = [FaceWeights {
        family: "Inter",
        weight: 500.0,
        range: (300.0, 300.0),
    }];
    let shared = crate::system::shared_fonts::SharedDefaultFonts::with_fonts_and_weights(
        &[],
        &OVERRIDE_MEDIUM_TO_300,
    );
    assert_eq!(shared.bundled_inter_mask(), BundledInterMask::REGULAR_400);
    let mut ts = crate::TextSystem::new_with_shared_default(&shared, ("Inter", "ui-monospace"));
    ts.ensure_bundled_inter_for_weight_with(300.0, true, || &OVERRIDE_MEDIUM_TO_300);
    assert_eq!(
        shared.bundled_inter_mask(),
        BundledInterMask::ALL,
        "cold weight-300 query with active FaceWeights overrides must lazily load Medium/SemiBold",
    );
    let primary = ts
        .primary_font(rune_core::tok::Family::Sans, 300.0, false)
        .expect("cold weight-300 query must resolve remapped Inter Medium face");
    assert_eq!(
        primary.face.weight().value(),
        300.0,
        "resolved face must carry the overridden weight 300 from Inter Medium",
    );
}
