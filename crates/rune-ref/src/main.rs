#![forbid(unsafe_code)]

use std::io::{BufWriter, Write};

use rune_json::JsonSink;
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

/// Adapts a `Write` stream (such as `BufWriter`) into a `rune_json::JsonSink` so large replay
/// exports stream in `O(1)` memory instead of buffering the full JSON payload.
///
/// Latches the first I/O error and drops subsequent writes until [`Self::finish`] returns it.
struct IoJsonSink<W> {
    writer: W,
    error: Option<std::io::Error>,
}

impl<W: Write> IoJsonSink<W> {
    fn new(writer: W) -> Self {
        Self {
            writer,
            error: None,
        }
    }

    fn finish(mut self) -> std::io::Result<()> {
        if let Some(err) = self.error {
            return Err(err);
        }
        self.writer.flush()
    }
}

impl<W: Write> JsonSink for IoJsonSink<W> {
    fn push_str(&mut self, s: &str) {
        if self.error.is_some() {
            return;
        }
        if let Err(err) = self.writer.write_all(s.as_bytes()) {
            self.error = Some(err);
        }
    }

    fn push_char(&mut self, ch: char) {
        let mut buf = [0u8; 4];
        self.push_str(ch.encode_utf8(&mut buf));
    }
}

fn write_json_pretty_stdout<T: rune_ref::json::ToJson>(
    value: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let stdout = std::io::stdout();
    let mut sink = IoJsonSink::new(BufWriter::new(stdout.lock()));
    rune_ref::json::to_sink_pretty(&mut sink, value)?;
    sink.push_char('\n');
    sink.finish()?;
    Ok(())
}

fn write_json_pretty_file<T: rune_ref::json::ToJson>(
    path: &str,
    value: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let file = std::fs::File::create(path)?;
    let mut sink = IoJsonSink::new(BufWriter::new(file));
    rune_ref::json::to_sink_pretty(&mut sink, value)?;
    sink.finish()?;
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let outputs = Outputs::parse(&args)?;
    let scene: Scene = if let Some(path) = flag_value(&args, "--scene") {
        rune_ref::json::from_slice(&std::fs::read(path)?)?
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

    #[test]
    fn io_json_sink_streams_and_latches_first_error() {
        struct FailAfter {
            remaining: usize,
            writes: usize,
            flushed: bool,
            out: Vec<u8>,
        }
        impl Write for FailAfter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.writes += 1;
                if self.remaining == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "pipe closed",
                    ));
                }
                let n = buf.len().min(self.remaining);
                self.out.extend_from_slice(&buf[..n]);
                self.remaining -= n;
                Ok(n)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.flushed = true;
                Ok(())
            }
        }

        let mut buf = Vec::new();
        let mut ok_sink = IoJsonSink::new(BufWriter::new(&mut buf));
        let atlas = rune_ref::Atlas {
            width: 1,
            height: 1,
            data: vec![42],
        };
        rune_ref::json::to_sink_pretty(&mut ok_sink, &atlas).unwrap();
        ok_sink.push_char('\n');
        ok_sink.finish().unwrap();
        assert_eq!(
            String::from_utf8(buf).unwrap(),
            format!("{}\n", rune_ref::json::to_string_pretty(&atlas).unwrap())
        );

        let mut failing = FailAfter {
            remaining: 2,
            writes: 0,
            flushed: false,
            out: Vec::new(),
        };
        let mut err_sink = IoJsonSink::new(&mut failing);
        err_sink.push_str("abcd");
        err_sink.push_str("efgh");
        err_sink.push_char('!');
        let err = err_sink.finish().unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(failing.out, b"ab");
        assert_eq!(failing.writes, 2);
        assert!(!failing.flushed);
    }
}
