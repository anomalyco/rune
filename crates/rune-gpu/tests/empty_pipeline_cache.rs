//! Verifies `Device::create_empty_pipeline_cache` is callable from a `#![forbid(unsafe_code)]`
//! downstream crate without touching `unsafe fn Device::create_pipeline_cache`.

#![forbid(unsafe_code)]

#[allow(dead_code)]
fn init_cache(device: &rune_gpu::Device) -> rune_gpu::PipelineCache {
    device.create_empty_pipeline_cache(Some("app-pipeline-cache"))
}

#[test]
fn empty_pipeline_cache_signature_is_safe() {
    let _ctor: fn(&rune_gpu::Device, rune_gpu::Label<'_>) -> rune_gpu::PipelineCache =
        rune_gpu::Device::create_empty_pipeline_cache;
}
