use super::{SHADER_CACHE_ACTIVE_RETENTION, ShaderCachePurge, ShaderEffect, ShaderEvent};
use std::time::Duration;

#[test]
fn active_trim_waits_for_the_last_compilation_and_purges_once() {
    assert_eq!(SHADER_CACHE_ACTIVE_RETENTION, Duration::from_secs(5));
    let mut purge = ShaderCachePurge::default();
    let base = rune_core::time::now();
    let at = |ms| base + Duration::from_millis(ms);
    use ShaderEffect::{DropLocal, Keep, Purge};
    use ShaderEvent::{ActiveTrim, Compiled, Release};
    assert_eq!(purge.step(ActiveTrim(base)), DropLocal);
    assert_eq!(purge.step(Compiled(base)), Keep);
    assert_eq!(purge.step(ActiveTrim(at(4_999))), Keep);
    assert_eq!(purge.step(Compiled(at(5_000))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(9_999))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(10_000))), Purge);
    assert_eq!(purge, ShaderCachePurge::Clean);
    assert_eq!(purge.step(ActiveTrim(at(15_000))), DropLocal);

    assert_eq!(purge.step(Compiled(at(16_000))), Keep);
    assert_eq!(purge.step(Release), Purge);
    assert_eq!(purge.step(ActiveTrim(at(25_000))), DropLocal);
}

#[cfg(target_os = "windows")]
#[test]
fn dx12_trim_skips_in_flight_builds_and_excludes_new_ones_until_clear() {
    use super::{DeviceId, DevicePipelineCache};
    let cache = DevicePipelineCache::new(Some(DeviceId::Hal(1)));
    let base = rune_core::time::now();
    let at = |secs| base + Duration::from_secs(secs);
    let compiled = |time| {
        cache.write(|s| s.shader_purge.step(ShaderEvent::Compiled(time)));
    };
    compiled(base);
    let building = cache.shader_builds.read().unwrap();
    cache.trim_shader_modules(at(5), |_| panic!("must not purge during a build"));
    compiled(at(6));
    drop(building);
    cache.trim_shader_modules(at(10), |effect| assert_eq!(effect, ShaderEffect::Keep));
    let mut cleared = false;
    cache.trim_shader_modules(at(11), |effect| {
        assert_eq!(effect, ShaderEffect::Purge);
        assert!(cache.shader_builds.try_read().is_err());
        cleared = true;
    });
    assert!(cleared && cache.shader_builds.try_read().is_ok());
}
