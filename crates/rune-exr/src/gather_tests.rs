//! Unit tests verifying planar `gather` parity against naive per-pixel reads.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::decode::{ChannelPlan, ColorMapping, build_channel_mapping};
use crate::f16::{F16_ONE, F16_ZERO, f16_to_f32, f32_to_f16};
use crate::gather::{write_rgb_f32, write_rgba_f16, write_rgba_f32};
use crate::types::{Channel, PixelType};

fn lcg(state: &mut u64) -> u64 {
    *state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
    *state
}

fn ref_f32(line: &[u8], plan: ChannelPlan, x: usize) -> f32 {
    let off = plan.byte_offset + x * plan.pixel_type.byte_size();
    match plan.pixel_type {
        PixelType::Half => f16_to_f32(u16::from_le_bytes([line[off], line[off + 1]])),
        PixelType::Float => {
            f32::from_le_bytes([line[off], line[off + 1], line[off + 2], line[off + 3]])
        }
        PixelType::Uint => {
            u32::from_le_bytes([line[off], line[off + 1], line[off + 2], line[off + 3]]) as f32
        }
    }
}

fn ref_f16(line: &[u8], plan: ChannelPlan, x: usize) -> u16 {
    match plan.pixel_type {
        PixelType::Half => {
            let off = plan.byte_offset + x * 2;
            u16::from_le_bytes([line[off], line[off + 1]])
        }
        PixelType::Float | PixelType::Uint => f32_to_f16(ref_f32(line, plan, x)),
    }
}

fn make_channels(spec: &[(&str, PixelType)]) -> Vec<Channel> {
    spec.iter()
        .map(|&(name, pixel_type)| Channel {
            name: String::from(name),
            pixel_type,
            p_linear: false,
            x_sampling: 1,
            y_sampling: 1,
        })
        .collect()
}

#[test]
fn planar_gather_matches_scalar_across_layouts_and_odd_widths() {
    use PixelType::{Float, Half, Uint};
    let specs: &[&[(&str, PixelType)]] = &[
        &[("A", Half), ("B", Half), ("G", Half), ("R", Half)],
        &[("B", Half), ("G", Half), ("R", Half)],
        &[("A", Float), ("B", Float), ("G", Float), ("R", Float)],
        &[("B", Float), ("G", Float), ("R", Float)],
        &[("A", Uint), ("B", Float), ("G", Half), ("R", Uint)],
        &[("A", Half), ("R", Float), ("Z", Float)],
        &[("G", Half)],
        &[("Y", Half)],
        &[("A", Half), ("Y", Float)],
        &[("A", Float), ("Y", Uint)],
    ];

    let mut seed = 0xCAFE_1234_5678_9ABCu64;
    for spec in specs {
        let channels = make_channels(spec);
        for width in [1usize, 3, 7, 17, 33] {
            let (mapping, row_bytes, _) =
                build_channel_mapping(&channels, width).expect("mapping");
            let mut line = vec![0u8; row_bytes];
            for b in &mut line {
                *b = (lcg(&mut seed) >> 56) as u8;
            }
            for start_x in [0usize, 1, width / 2] {
                if start_x >= width {
                    continue;
                }
                let count = width - start_x;
                let mut got_rgba32 = vec![-1.0f32; count * 4];
                let mut got_rgb32 = vec![-1.0f32; count * 3];
                let mut got_rgba16 = vec![0xBEEFu16; count * 4];
                write_rgba_f32(&mut got_rgba32, &line, mapping, start_x);
                write_rgb_f32(&mut got_rgb32, &line, mapping, start_x);
                write_rgba_f16(&mut got_rgba16, &line, mapping, start_x);

                for k in 0..count {
                    let x = start_x + k;
                    let (e32, e16) = match mapping {
                        ColorMapping::Rgba { r, g, b, a } => (
                            [
                                r.map_or(0.0, |p| ref_f32(&line, p, x)),
                                g.map_or(0.0, |p| ref_f32(&line, p, x)),
                                b.map_or(0.0, |p| ref_f32(&line, p, x)),
                                a.map_or(1.0, |p| ref_f32(&line, p, x)),
                            ],
                            [
                                r.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                g.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                b.map_or(F16_ZERO, |p| ref_f16(&line, p, x)),
                                a.map_or(F16_ONE, |p| ref_f16(&line, p, x)),
                            ],
                        ),
                        ColorMapping::Luma { y, a } => {
                            let l32 = ref_f32(&line, y, x);
                            let l16 = ref_f16(&line, y, x);
                            (
                                [l32, l32, l32, a.map_or(1.0, |p| ref_f32(&line, p, x))],
                                [l16, l16, l16, a.map_or(F16_ONE, |p| ref_f16(&line, p, x))],
                            )
                        }
                    };
                    for lane in 0..4 {
                        assert_eq!(got_rgba32[k * 4 + lane].to_bits(), e32[lane].to_bits());
                        assert_eq!(got_rgba16[k * 4 + lane], e16[lane]);
                    }
                    for lane in 0..3 {
                        assert_eq!(got_rgb32[k * 3 + lane].to_bits(), e32[lane].to_bits());
                    }
                }
            }
        }
    }
}
