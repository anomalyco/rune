use rune_gpu::TextureFormat;

use super::pad::{
    ScaledPadBindKey, ScaledPadBufferPlan, ScaledPadHealth, ScaledPadKey, ScaledPadScratch,
    plan_scaled_pad_buffers, scaled_pad_health, scaled_pad_reusable, step_scaled_pad_trim,
    take_reusable_slot,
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
fn scaled_pad_health_fails_closed_on_missing_hooks_loss_and_error_gen() {
    assert_eq!(scaled_pad_health(4, false), Some(ScaledPadHealth { error_gen: 4 }));
    assert_eq!(scaled_pad_health(4, true), None);

    let healthy = Some(ScaledPadHealth { error_gen: 7 });
    assert!(scaled_pad_reusable(7, healthy));
    assert!(!scaled_pad_reusable(6, healthy));
    assert!(!scaled_pad_reusable(7, None));
    assert!(!scaled_pad_reusable(0, None));

    // Rejecting an unhealthy cached entry clears the slot immediately (drops invalid handles).
    let mut slot: Option<u64> = Some(7);
    assert_eq!(take_reusable_slot(&mut slot, |&g| scaled_pad_reusable(g, None)), None);
    assert_eq!(slot, None);

    slot = Some(7);
    assert_eq!(take_reusable_slot(&mut slot, |&g| scaled_pad_reusable(g, scaled_pad_health(8, false))), None);
    assert_eq!(slot, None);

    slot = Some(7);
    assert_eq!(take_reusable_slot(&mut slot, |&g| scaled_pad_reusable(g, healthy)), Some(7));
    assert_eq!(slot, None);
}

#[test]
fn scaled_pad_take_restore_and_trim_lifecycle() {
    let mut slot: Option<u32> = Some(10);
    let outer = take_reusable_slot(&mut slot, |_| true);
    assert_eq!(outer, Some(10));
    assert_eq!(take_reusable_slot(&mut slot, |_| true), None);
    slot = Some(20);
    slot = outer;
    assert_eq!(slot, Some(10));

    let mut used = true;
    assert!(!step_scaled_pad_trim(&mut used));
    assert!(!used);
    assert!(step_scaled_pad_trim(&mut used));
}
