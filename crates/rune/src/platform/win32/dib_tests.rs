use super::{cpu_dib_capacity, exceeds_dib_limit, layered, validated_dib_spec};

#[test]
fn dib_dimension_validation_accepts_valid_sizes_and_rejects_above_max_layered_dim() {
    let max = layered::MAX_LAYERED_DIM;

    // Zero clamps up to 1x1, matching DibHeaderSpec::top_down_bgra.
    let (zero, zero_bytes) = validated_dib_spec(0, 0).expect("0x0 clamps to 1x1");
    assert_eq!(zero.dimensions(), (1, 1));
    assert_eq!(zero_bytes, 4);

    // Ordinary window and 4K display sizes match DibHeaderSpec exactly.
    for (w, h) in [(1, 1), (1280, 800), (3840, 2160), (max, 2160), (2160, max), (max, max)] {
        let (header, bytes) = validated_dib_spec(w, h).unwrap_or_else(|| panic!("{w}x{h} must fit"));
        assert_eq!(header.dimensions(), (w, h));
        assert_eq!(header.height, -(h as i32), "top-down DIB requires negative biHeight");
        assert_eq!(bytes, w as usize * h as usize * 4);
    }

    // Anything above MAX_LAYERED_DIM must return None instead of silently clamping the GDI
    // section header while recording unclamped width/height on Dib.
    for (w, h) in [
        (max + 1, 1),
        (1, max + 1),
        (max + 1, max + 1),
        (11520, 2160),
        (2160, 11520),
        (16384, 2160),
        (u32::MAX, 1),
        (1, u32::MAX),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(validated_dib_spec(w, h), None, "{w}x{h} must be rejected");
    }
}

#[test]
fn cpu_dib_capacity_clamps_surround_display_while_letting_oversized_windows_fall_back() {
    let max = layered::MAX_LAYERED_DIM;

    // Normal window on a triple-4K Surround monitor (11520x2160): display clamps to 8192x2160 so
    // CPU boot still succeeds without exceeding MAX_LAYERED_DIM.
    let cap = cpu_dib_capacity((1280, 800), (11520, 2160));
    assert_eq!(cap, (max, 2160));
    assert!(validated_dib_spec(cap.0, cap.1).is_some());
    assert!(!exceeds_dib_limit((1280, 800)));

    // Vertical triple-4K stack (3840x10800) likewise clamps display height to 8192.
    let vcap = cpu_dib_capacity((1280, 800), (3840, 10800));
    assert_eq!(vcap, (3840, max));
    assert!(validated_dib_spec(vcap.0, vcap.1).is_some());

    // Normal displays <= 8192 stay bit-identical to dev.
    assert_eq!(cpu_dib_capacity((1280, 800), (2560, 1440)), (2560, 1440));
    assert_eq!(cpu_dib_capacity((1920, 1080), (0, 0)), (1920, 1080));

    // A window itself wider/taller than 8192 keeps its true size so Dib::new returns None and the
    // window escalates to GPU rendering instead of corrupting a clamped GDI section.
    let huge = cpu_dib_capacity((10000, 600), (11520, 2160));
    assert_eq!(huge, (10000, 2160));
    assert_eq!(validated_dib_spec(huge.0, huge.1), None);
    assert!(exceeds_dib_limit((10000, 600)));
    assert!(exceeds_dib_limit((600, 10000)));
}

#[cfg(target_os = "windows")]
#[test]
fn gdi_dib_new_rejects_oversized_dimensions_and_agrees_on_valid_buffer() {
    let max = layered::MAX_LAYERED_DIM;
    assert!(super::Dib::new(max + 1, 32).is_none());
    assert!(super::Dib::new(32, max + 1).is_none());
    assert!(super::Dib::new(11520, 2160).is_none());

    let mut dib = super::Dib::new(64, 32).expect("64x32 DIB");
    assert_eq!(dib.size(), (64, 32));
    assert_eq!(dib.stride(), 256);
    assert_eq!(dib.bytes().len(), 64 * 32 * 4);
}
