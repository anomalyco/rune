use crate::layers_core::LayersCore;

#[test]
fn uv_preserving_version_bump_keeps_structural_gen_while_replacement_clear_and_loss_bump_it() {
    let mut layers = LayersCore::default();
    layers.resize_image_versions(3);

    let gen0 = layers.image_structural_gen;
    let content0 = layers.image_content_gen;

    // Proven UV-preserving refreshes (newly appended page, append-only shelf height growth,
    // same-allocation PageTextureRing rotation) advance `image_versions[index]` for bind-group
    // refreshes without invalidating `UploadPrefix`.
    layers.bump_image_version_preserving_uvs(0);
    let v0_a = layers.page_bindings.image_version(0).unwrap();
    assert!(v0_a > 0);
    assert_eq!(layers.image_structural_gen, gen0);
    assert_eq!(layers.image_content_gen, content0);

    layers.bump_image_version_preserving_uvs(1);
    let v1_a = layers.page_bindings.image_version(1).unwrap();
    assert!(v1_a > v0_a);
    assert_eq!(layers.image_structural_gen, gen0);

    layers.bump_image_version_preserving_uvs(0);
    let v0_b = layers.page_bindings.image_version(0).unwrap();
    assert!(v0_b > v1_a);
    assert_eq!(layers.image_structural_gen, gen0);

    // Replacing an existing page slot (`bump_image_version`) bumps both `image_versions[index]`
    // and `image_structural_gen` so `UploadPrefix` fails closed on replaced allocations/dims.
    layers.bump_image_version(1);
    let v1_b = layers.page_bindings.image_version(1).unwrap();
    assert!(v1_b > v0_b);
    assert_eq!(layers.image_structural_gen, gen0 + 1);
    assert_eq!(layers.image_content_gen, content0);

    // Clearing / unbinding a page slot resets its version to 0 and bumps `image_structural_gen`
    // so `UploadPrefix` rejects stale image epochs (`RejectReason::ImageEpochChanged`).
    layers.clear_image_version(1);
    assert_eq!(layers.page_bindings.image_version(1), Some(0));
    assert_eq!(layers.image_structural_gen, gen0 + 2);
    assert_eq!(layers.image_content_gen, content0);

    // Explicit structural invalidations (`bump_image_structural_gen_only`, `on_upload_loss`)
    // continue to advance `image_structural_gen`.
    layers.bump_image_structural_gen_only();
    assert_eq!(layers.image_structural_gen, gen0 + 3);

    layers.on_upload_loss();
    assert_eq!(layers.image_structural_gen, gen0 + 4);
    assert!(layers.image_content_gen > content0);
}
