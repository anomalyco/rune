use std::sync::Arc;

use crate::{Cx, El, Env, ImageCache, ImageLimits, Runtime, el};

fn encode_wide_png(w: u32, h: u32, rgb: [u8; 3]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::NoFilter);
    let mut writer = enc.write_header().expect("png header");
    let mut stream = writer.stream_writer().expect("png stream");
    let row = rgb.repeat(w as usize);
    use std::io::Write;
    for _ in 0..h {
        stream.write_all(&row).expect("png row");
    }
    stream.finish().expect("png finish");
    drop(writer);
    out
}

#[test]
fn scaled_image_over_8192_source_side_renders_in_runtime_when_opted_in() {
    let dir = std::env::temp_dir().join(format!(
        "rune-scaled-image-{}",
        crate::time::system_now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("panorama.png");
    std::fs::write(&path, encode_wide_png(9000, 90, [30, 140, 220])).unwrap();

    let cache = ImageCache::new(Arc::new(|| {}));
    // Default ceiling still rejects sources over 8192 px a side.
    assert!(cache.file_scaled(&path, 450.0, 1.0).wait().is_err());

    // Opt-in source side decodes and downscales cleanly into a display-sized texture.
    let limits = ImageLimits::new().with_max_source_side(16_384);
    let img = cache.file_scaled_with_limits(&path, 450.0, 1.0, limits);
    assert_eq!(img.wait(), Ok([450, 5]));

    fn view(p: &crate::Pixels, _: &mut Cx<crate::Pixels>) -> El {
        el().size(450.0, 5.0).pixels(p)
    }
    let mut rt = Runtime::new(img.pixels().clone(), view, (450.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        rt.instances.iter().any(|i| i.params[1] == crate::render::KIND_IMAGE),
        "downscaled >8192 px source must emit a KIND_IMAGE instance"
    );

    std::fs::remove_dir_all(&dir).ok();
}