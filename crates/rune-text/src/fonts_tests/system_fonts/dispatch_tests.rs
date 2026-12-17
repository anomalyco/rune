use std::sync::Arc;

use crate::fonts::fallback;
use crate::fonts::system_fonts::async_load::{FallbackJob, FallbackSlot};
use crate::TextSystem;

#[test]
fn failed_async_enqueue_rolls_back_pending_script_and_slot_bits() {
    let arab_idx = fallback::SCRIPT_FONTS
        .iter()
        .position(|f| f.script == b"Arab")
        .expect("Arab script entry");
    let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
    ts.set_async_fallback_waker(Some(Arc::new(|| {})));
    ts.font_state.fallbacks.async_load.fail_enqueue = true;

    let resolved = ts.font_state.resolve_three_tier(
        None,
        (),
        Option::<()>::None,
        |ts, ()| {
            ts.fallbacks.async_load.mark_script_pending(arab_idx);
            FallbackJob::Script {
                index: arab_idx,
                sample: 'گ',
                locale: Some("pa-Arab-PK".to_owned()),
                also_mono_scripts: ts.fallbacks.async_load.mark_pending(FallbackSlot::MonoScripts),
            }
        },
        |()| unreachable!("async path must not sync-load"),
        |_, ()| false,
    );
    assert!(!resolved);
    assert!(
        !ts.font_state.fallbacks.async_load.is_script_pending(arab_idx),
        "failed worker enqueue must roll back the pending script bit"
    );
    assert!(
        !ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::MonoScripts),
        "failed worker enqueue must roll back FallbackSlot::MonoScripts"
    );

    let math_resolved = ts.font_state.resolve_three_tier(
        Some(FallbackSlot::Math),
        (),
        Option::<()>::None,
        |_, ()| FallbackJob::Math,
        |()| unreachable!("async path must not sync-load"),
        |_, ()| false,
    );
    assert!(!math_resolved);
    assert!(
        !ts.font_state.fallbacks.async_load.is_pending(FallbackSlot::Math),
        "failed worker enqueue must roll back pending slot state"
    );
}
