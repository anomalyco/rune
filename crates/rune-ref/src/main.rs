#![forbid(unsafe_code)]

use std::io::{BufWriter, Write};

use rune_ref::{Frame, Scene, generate};

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Outputs<'a> {
    save: Option<&'a str>,
    blame: Option<(u32, u32)>,
    inspect_pixel: Option<(u32, u32)>,
    diff: bool,
}

impl<'a> Outputs<'a> {
    fn parse(args: &'a [String]) -> Result<Self, Box<dyn std::error::Error>> {
        let blame = flag_value(args, "--blame").map(parse_blame).transpose()?;
        let inspect_pixel = flag_value(args, "--inspect-pixel")
            .map(parse_blame)
            .transpose()?;
        Ok(Self {
            save: flag_value(args, "--save"),
            blame,
            inspect_pixel,
            diff: has_flag(args, "--diff"),
        })
    }

    fn needs_provenance(&self, gpu_enabled: bool) -> bool {
        self.blame.is_some() || (gpu_enabled && self.diff)
    }

    fn validate_blame(&self, scene: &Scene) -> Result<(), Box<dyn std::error::Error>> {
        for pt in [self.blame, self.inspect_pixel].into_iter().flatten() {
            if pt.0 >= scene.width || pt.1 >= scene.height {
                return Err("pixel outside viewport".into());
            }
        }
        Ok(())
    }
}

fn takes_value(arg: &str) -> bool {
    matches!(
        arg,
        "--scene" | "--seed" | "--save" | "--blame" | "--inspect-pixel"
    )
}

/// Where `flag` stands in `args`, skipping each value-taking flag's value: the one walk both
/// `flag_value` and `has_flag` share.
fn flag_index(args: &[String], flag: &str) -> Option<usize> {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == flag {
            return Some(i);
        }
        i += if takes_value(arg) { 2 } else { 1 };
    }
    None
}

fn flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.get(flag_index(args, flag)? + 1).map(String::as_str)
}

fn has_flag(args: &[String], flag: &str) -> bool {
    flag_index(args, flag).is_some()
}

fn parse_blame(xy: &str) -> Result<(u32, u32), Box<dyn std::error::Error>> {
    let (x, y) = xy.split_once(',').ok_or("--blame expects x,y")?;
    Ok((x.parse()?, y.parse()?))
}

fn write_json_pretty_stdout<T: serde::Serialize>(
    value: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let stdout = std::io::stdout();
    let mut writer = BufWriter::new(stdout.lock());
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn write_json_pretty_file<T: serde::Serialize>(
    path: &str,
    value: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut writer = BufWriter::new(file);
    serde_json::to_writer_pretty(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outputs = Outputs::parse(&args)?;
    let scene: Scene = if let Some(path) = flag_value(&args, "--scene") {
        serde_json::from_slice(&std::fs::read(path)?)?
    } else {
        generate::seeded(
            flag_value(&args, "--seed").map(str::parse).transpose()?.unwrap_or(0),
            8,
        )
    };
    if let Some((x, y)) = outputs.inspect_pixel
        && outputs.save.is_none()
        && outputs.blame.is_none()
        && !outputs.diff
    {
        outputs.validate_blame(&scene)?;
        let report = scene.blame_pixel(x, y);
        write_json_pretty_stdout(&report)?;
        return Ok(());
    }
    scene.validate()?;
    outputs.validate_blame(&scene)?;
    let mut frame = Frame::new(
        scene.width,
        scene.height,
        outputs.needs_provenance(cfg!(feature = "gpu")),
    );
    frame.render(&scene);
    println!("blake3={}", frame.hash());
    if let Some(path) = outputs.save {
        write_json_pretty_file(path, &scene)?;
    }
    if let Some((x, y)) = outputs.blame {
        match frame.blame(&scene, x, y) {
            Some(p) => println!("node={} source={} kind={}", p.node, p.source, p.params[1]),
            None => println!("clear"),
        }
    }
    if let Some((x, y)) = outputs.inspect_pixel {
        let report = scene.blame_pixel(x, y);
        write_json_pretty_stdout(&report)?;
    }
    if outputs.diff {
        #[cfg(not(feature = "gpu"))]
        return Err("--diff requires --features gpu".into());
        #[cfg(feature = "gpu")]
        {
            let mut gpu = rune_ref::gpu::GpuRenderer::default();
            let tolerance = gpu.scene_tolerance(&scene);
            let actual = gpu.render(&scene);
            let report = rune_ref::compare(&scene, &frame, &actual, tolerance);
            write_json_pretty_stdout(&report)?;
            if report.outlier_pixels > 0 {
                return Err("GPU differs from reference".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn hash_only_and_save_outputs_skip_provenance() {
        for case in [
            &[][..],
            &["--seed", "7"],
            &["--scene", "in.json"],
            &["--scene", "in.json", "--save", "out.json"],
            &["--save", "--diff"],
            &["--scene", "--blame"],
        ] {
            let args = argv(case);
            let outputs = Outputs::parse(&args).unwrap();
            assert!(!outputs.needs_provenance(false), "case {case:?}");
            assert!(!outputs.needs_provenance(true), "case {case:?}");
        }
        let args = argv(&["--save", "--diff"]);
        let outputs = Outputs::parse(&args).unwrap();
        assert_eq!(outputs.save, Some("--diff"));
        assert!(!outputs.diff);
    }

    #[test]
    fn blame_and_gpu_diff_enable_provenance() {
        let blame_args = argv(&["--seed", "3", "--blame", "12,17"]);
        let blame = Outputs::parse(&blame_args).unwrap();
        assert_eq!(blame.blame, Some((12, 17)));
        assert!(blame.needs_provenance(false));
        assert!(blame.needs_provenance(true));

        let diff_args = argv(&["--scene", "in.json", "--diff"]);
        let diff = Outputs::parse(&diff_args).unwrap();
        assert!(diff.diff);
        assert!(!diff.needs_provenance(false));
        assert!(diff.needs_provenance(true));

        let both_args = argv(&["--blame", "0,0", "--diff"]);
        let both = Outputs::parse(&both_args).unwrap();
        assert!(both.needs_provenance(false));
        assert!(both.needs_provenance(true));

        let scoped_args = argv(&["--inspect-pixel", "4,5"]);
        let scoped = Outputs::parse(&scoped_args).unwrap();
        assert_eq!(scoped.inspect_pixel, Some((4, 5)));
        assert!(!scoped.needs_provenance(false));
        assert!(!scoped.needs_provenance(true));
    }

    #[test]
    fn blame_validation_rejects_malformed_and_out_of_bounds_pixels() {
        let bad = argv(&["--blame", "12"]);
        assert!(Outputs::parse(&bad).is_err());
        let non_num = argv(&["--blame", "x,3"]);
        assert!(Outputs::parse(&non_num).is_err());

        let scene = generate::seeded(0, 1);
        let oob_args = argv(&["--blame", "64,0"]);
        let oob = Outputs::parse(&oob_args).unwrap();
        assert!(oob.validate_blame(&scene).is_err());
        let ok_args = argv(&["--blame", "63,63"]);
        let ok = Outputs::parse(&ok_args).unwrap();
        assert!(ok.validate_blame(&scene).is_ok());
    }
}
