//! Regression tests for offline SPIR-V 1.3 codegen options (`#13143`).

use naga::back::spv;
use naga::proc::BoundsCheckPolicy;
use naga::valid::{Capabilities, ValidationFlags, Validator};

use super::{
    collect_bindings, collect_entry_points, inventory, spirv_fix, spv_options,
    validate_spirv_roundtrip,
};

const OP_CAPABILITY: u16 = 17;
const OP_DECORATE: u16 = 71;
const OP_IMAGE_FETCH: u16 = 95;
const OP_IMAGE_QUERY_SIZE_LOD: u16 = 103;
const OP_IMAGE_QUERY_LEVELS: u16 = 106;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;

const CAP_IMAGE_QUERY: u32 = 50;
const DEC_BUILTIN: u32 = 11;
const BUILTIN_POINT_SIZE: u32 = 1;

fn count_opcode(words: &[u32], target: u16) -> usize {
    let mut pos = 5;
    let mut count = 0;
    while pos < words.len() {
        let head = words[pos];
        let wc = (head >> 16) as usize;
        assert!(
            wc > 0 && pos + wc <= words.len(),
            "malformed SPIR-V at word {pos}"
        );
        if (head & 0xFFFF) as u16 == target {
            count += 1;
        }
        pos += wc;
    }
    count
}

fn has_point_size(words: &[u32]) -> bool {
    let mut pos = 5;
    while pos < words.len() {
        let head = words[pos];
        let wc = (head >> 16) as usize;
        if (head & 0xFFFF) as u16 == OP_DECORATE
            && wc >= 4
            && words[pos + 2] == DEC_BUILTIN
            && words[pos + 3] == BUILTIN_POINT_SIZE
        {
            return true;
        }
        pos += wc;
    }
    false
}

fn has_capability(words: &[u32], cap: u32) -> bool {
    let mut pos = 5;
    while pos < words.len() {
        let head = words[pos];
        let wc = (head >> 16) as usize;
        if (head & 0xFFFF) as u16 == OP_CAPABILITY && wc >= 2 && words[pos + 1] == cap {
            return true;
        }
        pos += wc;
    }
    false
}

#[test]
fn spv_options_match_trusted_builtin_runtime_codegen() {
    let opts = spv_options();
    assert_eq!(opts.lang_version, (1, 3));
    assert!(
        opts.flags.is_empty(),
        "unexpected WriterFlags: {:?}",
        opts.flags
    );
    assert_eq!(
        opts.bounds_check_policies.index,
        BoundsCheckPolicy::Unchecked
    );
    assert_eq!(
        opts.bounds_check_policies.buffer,
        BoundsCheckPolicy::Unchecked
    );
    assert_eq!(
        opts.bounds_check_policies.image_load,
        BoundsCheckPolicy::Unchecked
    );
    assert_eq!(
        opts.bounds_check_policies.binding_array,
        BoundsCheckPolicy::Unchecked
    );
    assert!(!opts.force_loop_bounding);
    assert!(opts.emit_int_div_checks, "keep WGSL integer div/rem guards");
}

#[test]
fn pinned_classic_k8_emits_bare_image_fetch_without_loop_bounding() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let clip = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let src = inventory::pinned_wgsl(&format!("{clip}\n{shader}"), 8);

    let module = naga::front::wgsl::parse_str(&src).expect("parse pinned k8");
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .expect("validate pinned k8");

    let opts = spv_options();
    let mut words = spv::write_vec(&module, &info, &opts, None).expect("write pinned k8 SPIR-V");
    spirv_fix::sanitize_vulkan_array_strides(&mut words).expect("sanitize pinned k8");
    validate_spirv_roundtrip(
        "pinned_classic (k8 layer)",
        &collect_entry_points(&module),
        &collect_bindings(&module),
        &words,
        None,
    )
    .expect("round-trip pinned k8");

    assert!(
        count_opcode(&words, OP_IMAGE_FETCH) > 0,
        "expected OpImageFetch in pinned k8"
    );
    assert_eq!(
        count_opcode(&words, OP_IMAGE_QUERY_LEVELS),
        0,
        "textureLoad must not emit OpImageQueryLevels"
    );
    // Only the single explicit `textureDimensions(images, 0)` in `shader.wgsl` remains.
    assert_eq!(
        count_opcode(&words, OP_IMAGE_QUERY_SIZE_LOD),
        1,
        "textureLoad must not emit per-fetch OpImageQuerySizeLod"
    );
    assert!(
        !has_point_size(&words),
        "built-in vertex shaders must not emit unused PointSize"
    );

    // Verify `force_loop_bounding: false` drops the injected exit branch from every loop.
    let mut bounded_opts = spv_options();
    bounded_opts.force_loop_bounding = true;
    let bounded =
        spv::write_vec(&module, &info, &bounded_opts, None).expect("write bounded pinned k8");
    let loops = count_opcode(&words, OP_LOOP_MERGE);
    assert!(loops > 0);
    assert_eq!(
        count_opcode(&bounded, OP_SELECTION_MERGE) - count_opcode(&words, OP_SELECTION_MERGE),
        loops,
        "each loop should omit its injected force_loop_bounding guard branch"
    );
}

#[test]
fn glyph_compact_unfaded_drops_image_query_capability() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let src = inventory::read_lf(
        &root,
        "crates/rune-render-core/src/shaders/glyph_compact_unfaded.wgsl",
    );
    let module = naga::front::wgsl::parse_str(&src).expect("parse glyph_compact_unfaded");
    let info = Validator::new(ValidationFlags::all(), Capabilities::all())
        .validate(&module)
        .expect("validate glyph_compact_unfaded");
    let words = spv::write_vec(&module, &info, &spv_options(), None).expect("write SPIR-V");
    assert_eq!(count_opcode(&words, OP_IMAGE_FETCH), 1);
    assert_eq!(count_opcode(&words, OP_IMAGE_QUERY_LEVELS), 0);
    assert_eq!(count_opcode(&words, OP_IMAGE_QUERY_SIZE_LOD), 0);
    assert!(!has_capability(&words, CAP_IMAGE_QUERY));
}

#[test]
fn prune_pinned_kind_shrinks_every_pinned_uber_variant_and_keeps_unpinned_intact() {
    let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let clip = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/clip.wgsl");
    let shader = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/shader.wgsl");
    let outline = inventory::read_lf(&root, "crates/rune-render-core/src/shaders/outline.wgsl");
    let classic = format!("{clip}\n{shader}");
    let windfoil = inventory::windfoil_wgsl(&clip, &shader, &outline);

    let mut unpinned = naga::front::wgsl::parse_str(&classic).expect("parse classic");
    assert!(
        !super::prune::prune_pinned_kind(&mut unpinned),
        "unpinned uber (PINNED_KIND = -1.0) must remain untouched"
    );

    let emit = |src: &str, label: &str, prune: bool| -> Vec<u32> {
        let mut module = naga::front::wgsl::parse_str(src).expect(label);
        let expected_entries = collect_entry_points(&module);
        let expected_bindings = collect_bindings(&module);
        if prune {
            assert!(super::prune::prune_pinned_kind(&mut module), "{label} must prune");
        }
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .expect(label);
        let mut words = spv::write_vec(&module, &info, &spv_options(), None).expect(label);
        spirv_fix::sanitize_vulkan_array_strides(&mut words).expect(label);
        validate_spirv_roundtrip(label, &expected_entries, &expected_bindings, &words, None)
            .expect(label);
        words
    };

    let classic_len = emit(&classic, "classic", false).len();
    for kind in [0u32, 1, 2, 4, 7, 8] {
        let src = inventory::pinned_wgsl(&classic, kind);
        let label = format!("pinned_classic k{kind}");
        let pruned = emit(&src, &label, true);
        assert!(
            pruned.len() * 4 < classic_len * 3,
            "{label}: expected at least 25% shrink vs classic ({} vs {classic_len} words)",
            pruned.len()
        );
    }

    let windfoil_len = emit(&windfoil, "windfoil", false).len();
    for kind in [2u32, 6] {
        let src = inventory::pinned_wgsl(&windfoil, kind);
        let label = format!("pinned_windfoil k{kind}");
        let pruned = emit(&src, &label, true);
        assert!(
            pruned.len() * 4 < windfoil_len * 3,
            "{label}: expected at least 25% shrink vs windfoil ({} vs {windfoil_len} words)",
            pruned.len()
        );
    }
}
