use rune_gpu::CompositeAlphaMode::{Auto, Inherit, Opaque, PostMultiplied, PreMultiplied};

use super::{EmbedError, LayerHostOptions, select_embed_alpha_mode};

#[test]
fn layer_host_options_defaults_to_opaque_and_toggles() {
    let default_opts = LayerHostOptions::default();
    assert!(!default_opts.is_transparent());
    assert_eq!(default_opts, LayerHostOptions::new());

    assert_eq!(default_opts.requested_frame_latency(), None);

    let transparent_opts = default_opts.transparent(true);
    assert!(transparent_opts.is_transparent());
    assert!(!transparent_opts.transparent(false).is_transparent());

    assert_eq!(default_opts.frame_latency(0).requested_frame_latency(), Some(1));
    assert_eq!(default_opts.frame_latency(1).requested_frame_latency(), Some(1));
    assert_eq!(default_opts.frame_latency(2).requested_frame_latency(), Some(2));
    assert_eq!(default_opts.frame_latency(3).requested_frame_latency(), Some(2));
    assert_eq!(default_opts.frame_latency(u32::MAX).requested_frame_latency(), Some(2));

    let combined = LayerHostOptions::new().transparent(true).frame_latency(1);
    assert!(combined.is_transparent());
    assert_eq!(combined.requested_frame_latency(), Some(1));
}

#[test]
fn select_embed_alpha_mode_opaque_default() {
    assert_eq!(select_embed_alpha_mode(false, &[Opaque, PostMultiplied]), Ok(Opaque));
    assert_eq!(select_embed_alpha_mode(false, &[Opaque, PreMultiplied, PostMultiplied]), Ok(Opaque));
    assert_eq!(select_embed_alpha_mode(false, &[PreMultiplied]), Ok(Auto));
    assert_eq!(select_embed_alpha_mode(false, &[]), Ok(Auto));
}

#[test]
fn select_embed_alpha_mode_transparent_prefers_premultiplied_then_postmultiplied() {
    assert_eq!(
        select_embed_alpha_mode(true, &[Opaque, PostMultiplied, PreMultiplied]),
        Ok(PreMultiplied),
    );
    assert_eq!(
        select_embed_alpha_mode(true, &[Opaque, PreMultiplied]),
        Ok(PreMultiplied),
    );
    assert_eq!(
        select_embed_alpha_mode(true, &[Opaque, PostMultiplied]),
        Ok(PostMultiplied),
    );
}

#[test]
fn select_embed_alpha_mode_transparent_rejects_opaque_only_surfaces() {
    assert_eq!(
        select_embed_alpha_mode(true, &[Opaque]),
        Err(EmbedError::TransparentUnsupported),
    );
    assert_eq!(
        select_embed_alpha_mode(true, &[Opaque, Inherit]),
        Err(EmbedError::TransparentUnsupported),
    );
    assert_eq!(
        select_embed_alpha_mode(true, &[]),
        Err(EmbedError::TransparentUnsupported),
    );
}

#[test]
fn embed_error_display_std_error_and_string_conversion() {
    let unsupported = EmbedError::TransparentUnsupported;
    let text = unsupported.to_string();
    assert!(text.contains("transparent"), "expected descriptive message, got: {text}");
    assert_eq!(String::from(unsupported.clone()), text);
    let err_ref: &dyn std::error::Error = &unsupported;
    assert_eq!(err_ref.to_string(), text);

    let surface_err = EmbedError::Surface("null CAMetalLayer pointer".to_owned());
    assert_eq!(surface_err.to_string(), "null CAMetalLayer pointer");
    assert_eq!(String::from(surface_err), "null CAMetalLayer pointer");
}
