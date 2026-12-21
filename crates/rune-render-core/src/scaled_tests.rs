use rune_gpu::TextureFormat;

use super::pad::{
    ScaledPadBindKey, ScaledPadBufferPlan, ScaledPadKey, ScaledPadScratch, plan_scaled_pad_buffers,
    step_scaled_pad_trim,
};

const _: () = {
    assert!(std::mem::size_of::<Option<Box<ScaledPadScratch>>>() == std::mem::size_of::<usize>());
};

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<ScaledPadScratch>();
};

#[test]
fn scaled_pad_keys_distinguish_dimensions_format_and_bindings() {
    let base = ScaledPadKey { padded_w: 1920, padded_h: 1080, format: TextureFormat::Bgra8Unorm };
    assert_eq!(base, ScaledPadKey { padded_w: 1920, padded_h: 1080, format: TextureFormat::Bgra8Unorm });
    assert_ne!(base, ScaledPadKey { padded_w: 1921, ..base });
    assert_ne!(base, ScaledPadKey { padded_h: 1081, ..base });
    assert_ne!(base, ScaledPadKey { format: TextureFormat::Rgba8Unorm, ..base });
    assert_ne!(base, ScaledPadKey { format: TextureFormat::Rgba16Float, ..base });

    let bg = ScaledPadBindKey { bind_gen: 2, layer_bindings: 5 };
    assert_eq!(bg, ScaledPadBindKey { bind_gen: 2, layer_bindings: 5 });
    assert_ne!(bg, ScaledPadBindKey { bind_gen: 3, ..bg });
    assert_ne!(bg, ScaledPadBindKey { layer_bindings: 6, ..bg });
}

#[test]
fn scaled_pad_buffer_plan_skips_clean_and_rotates_on_busy_or_resize() {
    let none = ScaledPadBufferPlan {
        recreate_buffers: false,
        write_globals: false,
        write_fallback: false,
        write_quad: false,
    };
    let all = ScaledPadBufferPlan {
        recreate_buffers: true,
        write_globals: true,
        write_fallback: true,
        write_quad: true,
    };

    assert_eq!(plan_scaled_pad_buffers(false, false, false, false, false), none);
    assert_eq!(plan_scaled_pad_buffers(false, true, false, false, false), none);
    assert_eq!(
        plan_scaled_pad_buffers(false, false, true, false, false),
        ScaledPadBufferPlan { write_globals: true, ..none },
    );
    assert_eq!(
        plan_scaled_pad_buffers(false, false, false, true, false),
        ScaledPadBufferPlan { write_fallback: true, ..none },
    );
    assert_eq!(
        plan_scaled_pad_buffers(false, false, false, false, true),
        ScaledPadBufferPlan { write_quad: true, ..none },
    );
    assert_eq!(plan_scaled_pad_buffers(true, false, false, false, false), all);
    assert_eq!(plan_scaled_pad_buffers(false, true, true, false, false), all);
    assert_eq!(plan_scaled_pad_buffers(false, true, false, true, false), all);
    assert_eq!(plan_scaled_pad_buffers(false, true, false, false, true), all);
}

#[test]
fn scaled_pad_take_restore_and_trim_lifecycle() {
    let mut slot: Option<u32> = Some(10);
    let outer = slot.take();
    assert_eq!(outer, Some(10));
    assert_eq!(slot.take(), None);
    slot = Some(20);
    slot = outer;
    assert_eq!(slot, Some(10));

    let mut used = true;
    assert!(!step_scaled_pad_trim(&mut used));
    assert!(!used);
    assert!(step_scaled_pad_trim(&mut used));
}
