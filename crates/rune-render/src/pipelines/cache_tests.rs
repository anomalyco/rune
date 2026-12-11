use super::{ShaderCachePurge, ShaderEffect, ShaderEvent};
use std::time::Duration;

#[test]
fn active_trim_waits_for_the_last_compilation_and_purges_once() {
    let mut purge = ShaderCachePurge::default();
    let base = rune_core::time::now();
    let at = |seconds| base + Duration::from_secs(seconds);
    use ShaderEffect::{DropLocal, Keep, Purge};
    use ShaderEvent::{ActiveTrim, Compiled, Release};
    assert_eq!(purge.step(ActiveTrim(base)), DropLocal);
    assert_eq!(purge.step(Compiled(base)), Keep);
    assert_eq!(purge.step(ActiveTrim(at(30))), Keep);
    assert_eq!(purge.step(Compiled(at(31))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(90))), Keep);
    assert_eq!(purge.step(ActiveTrim(at(91))), Purge);
    assert_eq!(purge, ShaderCachePurge::Clean);
    assert_eq!(purge.step(ActiveTrim(at(120))), DropLocal);

    assert_eq!(purge.step(Compiled(at(121))), Keep);
    assert_eq!(purge.step(Release), Purge);
    assert_eq!(purge.step(ActiveTrim(at(200))), DropLocal);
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
    cache.trim_shader_modules(at(60), |_| panic!("must not purge during a build"));
    compiled(at(61));
    drop(building);
    cache.trim_shader_modules(at(62), |effect| assert_eq!(effect, ShaderEffect::Keep));
    let mut cleared = false;
    cache.trim_shader_modules(at(121), |effect| {
        assert_eq!(effect, ShaderEffect::Purge);
        assert!(cache.shader_builds.try_read().is_err());
        cleared = true;
    });
    assert!(cleared && cache.shader_builds.try_read().is_ok());
}
