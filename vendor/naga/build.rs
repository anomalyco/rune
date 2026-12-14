use std::env;

fn feature(name: &str) -> bool {
    env::var(name).as_deref() == Ok("1")
}

fn emit(alias: &str, enabled: bool) {
    println!("cargo:rustc-check-cfg=cfg({alias})");
    if enabled {
        println!("cargo:rustc-cfg={alias}");
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_vendor = env::var("CARGO_CFG_TARGET_VENDOR").unwrap_or_default();

    let dot_out = feature("CARGO_FEATURE_DOT_OUT");
    let glsl_out = feature("CARGO_FEATURE_GLSL_OUT");
    let hlsl_out = feature("CARGO_FEATURE_HLSL_OUT")
        || (target_os == "windows" && feature("CARGO_FEATURE_HLSL_OUT_IF_TARGET_WINDOWS"));
    let msl_out = feature("CARGO_FEATURE_MSL_OUT")
        || (target_vendor == "apple" && feature("CARGO_FEATURE_MSL_OUT_IF_TARGET_APPLE"));
    let spv_out = feature("CARGO_FEATURE_SPV_OUT");
    let wgsl_out = feature("CARGO_FEATURE_WGSL_OUT");
    let std = env::var_os("CARGO_CFG_TEST").is_some()
        || feature("CARGO_FEATURE_STDERR")
        || feature("CARGO_FEATURE_FS");
    let no_std = !std;

    emit("dot_out", dot_out);
    emit("glsl_out", glsl_out);
    emit("hlsl_out", hlsl_out);
    emit("msl_out", msl_out);
    emit("spv_out", spv_out);
    emit("wgsl_out", wgsl_out);
    emit("std", std);
    emit("no_std", no_std);
}
