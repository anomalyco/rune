fn main() {
    let mut out = String::new();
    let mut writer = rune_json::JsonWriter::pretty(&mut out);
    writer.begin_array().unwrap();
    for seed in 0..16u64 {
        let scene = rune_ref::generate::seeded(seed, 8);
        let mut frame = rune_ref::Frame::new(scene.width, scene.height, false);
        frame.render(&scene);
        writer.begin_array().unwrap();
        writer.u64(seed).unwrap();
        writer.str(&frame.hash()).unwrap();
        writer.end_array().unwrap();
    }
    writer.end_array().unwrap();
    writer.finish().unwrap();
    println!("{out}");
}
