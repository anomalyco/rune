//! Build-time DEFLATE level-9 packing for Rune's three native bundled Inter faces.
//!
//! When `embedded-fonts` is enabled on non-browser targets, `assets/Inter-{Regular,Medium,SemiBold}.ttf`
//! (~1.19 MiB uncompressed) are compressed into `$OUT_DIR/Inter-*.ttf.deflate` (~0.57 MiB) so
//! binaries carry compressed bytes in read-only data and inflate each face lazily once on first
//! demand. Browser `wasm32-unknown-unknown` builds embed cut-Inter faces directly (the `.wasm`
//! artifact is already Brotli/gzip-compressed over HTTP), and builds with `embedded-fonts` off
//! skip packing completely.

use std::ffi::OsStr;
use std::path::Path;

const NATIVE_INTER_FONTS: [(&str, &str); 3] = [
    ("assets/Inter-Regular.ttf", "Inter-Regular.ttf.deflate"),
    ("assets/Inter-Medium.ttf", "Inter-Medium.ttf.deflate"),
    ("assets/Inter-SemiBold.ttf", "Inter-SemiBold.ttf.deflate"),
];

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rerun-if-env-changed=CARGO_FEATURE_EMBEDDED_FONTS");

    let is_browser_wasm = std::env::var_os("CARGO_CFG_TARGET_ARCH").as_deref()
        == Some(OsStr::new("wasm32"))
        && std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(OsStr::new("unknown"));
    if is_browser_wasm || std::env::var_os("CARGO_FEATURE_EMBEDDED_FONTS").is_none() {
        return;
    }

    let out_dir = std::env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo");
    let out_dir = Path::new(&out_dir);

    for (asset, out_name) in NATIVE_INTER_FONTS {
        println!("cargo::rerun-if-changed={asset}");
        let raw = std::fs::read(asset).unwrap_or_else(|e| panic!("failed to read {asset}: {e}"));
        let packed = miniz_oxide::deflate::compress_to_vec(&raw, 9);
        let dest = out_dir.join(out_name);
        if std::fs::read(&dest).ok().as_deref() != Some(packed.as_slice()) {
            std::fs::write(&dest, &packed)
                .unwrap_or_else(|e| panic!("failed to write {}: {e}", dest.display()));
        }
    }
}
