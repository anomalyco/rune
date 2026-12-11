//! [`compare`]: the strict per-channel gate between the CPU oracle's frame and a GPU readback.

use serde::Serialize;

use crate::{Frame, Scene};

#[derive(Debug, Serialize)]
pub struct Difference {
    pub max_channel: u8,
    pub outlier_pixels: usize,
    pub first: Option<PixelBlame>,
}
#[derive(Debug, Serialize)]
pub struct PixelBlame {
    pub x: u32,
    pub y: u32,
    pub expected: [u8; 4],
    pub actual: [u8; 4],
    pub node: Option<u32>,
    pub source: Option<String>,
}

/// Strict per-channel gate; no outlier allowance, no average that hides a bad edge.
pub fn compare(scene: &Scene, cpu: &Frame, gpu: &[u8], tolerance: u8) -> Difference {
    assert_eq!(cpu.rgba.len(), gpu.len());
    let mut diff = Difference {
        max_channel: 0,
        outlier_pixels: 0,
        first: None,
    };
    for (at, (a, b)) in cpu
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(gpu.as_chunks::<4>().0)
        .enumerate()
    {
        let d = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        diff.max_channel = diff.max_channel.max(d);
        if d <= tolerance {
            continue;
        }
        diff.outlier_pixels += 1;
        if diff.first.is_none() {
            let (x, y) = (at as u32 % cpu.width, at as u32 / cpu.width);
            let p = cpu.blame(scene, x, y);
            diff.first = Some(PixelBlame {
                x,
                y,
                expected: *a,
                actual: *b,
                node: p.map(|p| p.node),
                source: p.map(|p| p.source.clone()),
            });
        }
    }
    diff
}
