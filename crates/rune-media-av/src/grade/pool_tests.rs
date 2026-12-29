use super::params::CustomPass;
use super::pool::{SlotPool, target_byte_size};
use super::config::GradeError;
use super::shader::{BuiltInPass, PipelineKey, compose_custom_wgsl, validate_custom_defines};

#[test]
fn ping_pong_pool_reuses_slots_across_frames_with_zero_churn() {
    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let one = target_byte_size(1920, 1080, fmt);
    assert_eq!(one, 1920 * 1080 * 8);

    let mut pool: SlotPool<u64> = SlotPool::new(one * 2);
    let mut next_id = 0u64;

    for _frame in 0..120 {
        let a = pool.acquire(1920, 1080, fmt, || {
            next_id += 1;
            next_id
        }).expect("slot a");
        let b = pool.acquire(1920, 1080, fmt, || {
            next_id += 1;
            next_id
        }).expect("slot b");
        assert_ne!(a, b, "ping-pong slots must be distinct");
        assert_eq!(pool.stats().in_use_bytes, one * 2);
        pool.release_all();
    }

    let stats = pool.stats();
    assert_eq!(stats.allocations, 2, "must allocate ping-pong pair once and never churn");
    assert_eq!(stats.acquisitions, 240);
    assert_eq!(stats.cache_hits, 238);
    assert_eq!(stats.evictions, 0);
    assert_eq!(stats.allocated_bytes, one * 2);
    assert_eq!(stats.in_use_bytes, 0);
}

#[test]
fn pool_enforces_byte_budget_and_resizes_without_invalidating_live_slots() {
    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let sz_a = target_byte_size(64, 64, fmt); // 32 KiB
    let sz_b = target_byte_size(128, 64, fmt); // 64 KiB

    // Budget fits two 128x64 textures (128 KiB), NOT two 64x64 + two 128x64.
    let mut pool: SlotPool<u32> = SlotPool::new(sz_b * 2);
    let mut id = 0u32;

    // Frame 1: lease two 64x64 targets.
    let s0 = pool.acquire(64, 64, fmt, || { id += 1; id }).expect("64 a");
    let s1 = pool.acquire(64, 64, fmt, || { id += 1; id }).expect("64 b");
    assert_eq!(pool.get(s0), Some(&1));
    assert_eq!(pool.get(s1), Some(&2));
    pool.release_all();

    // Frame 2: resize to 128x64; acquiring the second 128x64 must evict idle 64x64 slots
    // without invalidating `r0`'s slab index!
    let r0 = pool.acquire(128, 64, fmt, || { id += 1; id }).expect("128 a");
    let r0_val = *pool.get(r0).expect("r0 present");
    let r1 = pool.acquire(128, 64, fmt, || { id += 1; id }).expect("128 b");
    assert_ne!(r0, r1);
    assert_eq!(pool.get(r0), Some(&r0_val), "evicting idle slots must never shift live slot index");
    assert!(pool.stats().allocated_bytes <= sz_b * 2);
    assert!(pool.stats().evictions >= 2);

    // Asking for a 3rd active 128x64 exceeds budget and returns PoolBudgetExceeded.
    let err = pool.acquire(128, 64, fmt, || 999).unwrap_err();
    assert_eq!(
        err,
        GradeError::PoolBudgetExceeded { required: sz_b * 3, budget: sz_b * 2 }
    );
    pool.release_all();

    // Shrinking budget immediately evicts idle textures above the new cap.
    pool.set_budget_bytes(sz_a);
    assert!(pool.stats().allocated_bytes <= sz_a);
    assert_eq!(pool.stats().total_textures, 0);
}

#[test]
fn pool_prunes_stale_idle_textures_after_max_idle_frames() {
    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    let mut pool: SlotPool<()> = SlotPool::new(1024 * 1024);
    pool.set_max_idle_frames(3);

    let _ = pool.acquire(32, 32, fmt, || ()).expect("acquire");
    assert_eq!(pool.stats().total_textures, 1);

    for _ in 0..3 {
        pool.release_all();
    }
    assert_eq!(pool.stats().total_textures, 1, "still within idle grace window");

    pool.release_all();
    assert_eq!(pool.stats().total_textures, 0, "expired idle slot must be released");
    assert_eq!(pool.stats().allocated_bytes, 0);
}

#[test]
fn pipeline_key_ignores_uniforms_and_canonicalizes_defines() {
    let wgsl = "fn grade_custom(a: vec4<f32>, b: vec4<f32>, uv: vec2<f32>, p: array<vec4<f32>, 4>) -> vec4<f32> { return a; }";
    let p1 = CustomPass::new(wgsl)
        .with_define("MODE", "1u")
        .with_define("BOOST", "2.0")
        .with_params([[1.0, 2.0, 3.0, 4.0]; 4]);
    let p2 = CustomPass::new(wgsl)
        .with_define("BOOST", "2.0")
        .with_define("MODE", "1u")
        .with_params([[9.0, 8.0, 7.0, 6.0]; 4]);
    let p3 = CustomPass::new(wgsl)
        .with_define("MODE", "2u")
        .with_define("BOOST", "2.0");

    let fmt = rune_gpu::TextureFormat::Rgba16Float;
    assert_eq!(
        PipelineKey::for_custom(&p1, fmt),
        PipelineKey::for_custom(&p2, fmt),
        "uniform values and define order must not alter PipelineKey"
    );
    assert_ne!(
        PipelineKey::for_custom(&p1, fmt),
        PipelineKey::for_custom(&p3, fmt),
        "changing a compile-time define must produce a distinct PipelineKey"
    );
    assert_ne!(
        PipelineKey::for_custom(&p1, fmt),
        PipelineKey::for_custom(&p1, rune_gpu::TextureFormat::Rgba8Unorm),
        "changing target format must produce a distinct PipelineKey"
    );

    // Built-in passes share shader_hash within a WGSL module and differ by variant_hash.
    let k_tri = PipelineKey::for_builtin(BuiltInPass::LutTrilinear, fmt);
    let k_tet = PipelineKey::for_builtin(BuiltInPass::LutTetrahedral, fmt);
    assert_eq!(k_tri.shader_hash, k_tet.shader_hash);
    assert_ne!(k_tri.variant_hash, k_tet.variant_hash);

    // Custom WGSL composition validates defines strictly.
    assert!(compose_custom_wgsl(&p1).is_ok());
    assert!(validate_custom_defines(&[("1BAD".into(), "1.0".into())]).is_err());
    assert!(validate_custom_defines(&[("OK".into(), "1.0; hack()".into())]).is_err());
    assert!(validate_custom_defines(&[("OK".into(), "1.0\nfn evil() {}".into())]).is_err());

    // Temporal custom-pass prelude must avoid the WGSL reserved keyword `meta`.
    for depth in [1u8, 2u8] {
        let temporal = p1.clone().with_history_frames(depth);
        let wgsl = compose_custom_wgsl(&temporal).expect("compose temporal custom WGSL");
        assert!(wgsl.contains("temporal_meta: vec4<u32>,"), "depth {depth}");
        assert!(!wgsl.contains("    meta:"), "depth {depth} used reserved field name");
        assert!(!wgsl.contains("u_temporal.meta"), "depth {depth} referenced reserved field name");
    }
}