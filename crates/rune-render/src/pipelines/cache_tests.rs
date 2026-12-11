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
