#![forbid(unsafe_code)]
//! Pixel-parity and canvas-allocation tests for animated GIF, WebP, and APNG frame iterators.

#[cfg(any(feature = "webp", feature = "png"))]
fn tile(w: usize, h: usize, pat: &[[u8; 4]]) -> Vec<u8> {
    (0..w * h).flat_map(|i| pat[i % pat.len()]).collect()
}

#[cfg(any(feature = "webp", feature = "png"))]
fn blend_rect(canvas: &mut [u8], cw: usize, (fx, fy, fw, fh): (usize, usize, usize, usize), px: &[u8], replace: bool) {
    for row in 0..fh {
        for col in 0..fw {
            let (s, d) = ((row * fw + col) * 4, ((fy + row) * cw + fx + col) * 4);
            let sp = [px[s], px[s + 1], px[s + 2], px[s + 3]];
            if replace {
                canvas[d..d + 4].copy_from_slice(&sp);
            } else {
                let mut dp = [canvas[d], canvas[d + 1], canvas[d + 2], canvas[d + 3]];
                super::frames::blend_over(&mut dp, sp);
                canvas[d..d + 4].copy_from_slice(&dp);
            }
        }
    }
}

#[cfg(feature = "webp")]
mod webp_tests {
    use std::sync::Arc;

    use super::super::frames::WebPFrames;
    use super::{blend_rect, tile};
    use crate::ImageLimits;

    type Frame<'a> = (usize, usize, usize, usize, &'a [u8], u8);

    fn encode_webp(cw: usize, ch: usize, frames: &[Frame<'_>]) -> Vec<u8> {
        let push_riff = |dst: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
            dst.extend_from_slice(tag);
            dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
            dst.extend_from_slice(payload);
            if payload.len() % 2 == 1 { dst.push(0); }
        };
        let push_u24 = |dst: &mut Vec<u8>, v: usize| dst.extend_from_slice(&(v as u32).to_le_bytes()[..3]);
        let mut body = b"WEBP".to_vec();
        let mut vp8x = vec![0x12, 0, 0, 0];
        push_u24(&mut vp8x, cw - 1);
        push_u24(&mut vp8x, ch - 1);
        push_riff(&mut body, b"VP8X", &vp8x);
        push_riff(&mut body, b"ANIM", &[255, 0, 255, 255, 0, 0]);
        for &(fx, fy, fw, fh, px, flags) in frames {
            assert!(fx % 2 == 0 && fy % 2 == 0 && px.len() == fw * fh * 4);
            let still = crate::test_fixtures::encode_webp_rgba(fw as u32, fh as u32, px, None);
            let mut anmf = Vec::with_capacity(16 + still.len() - 12);
            for v in [fx / 2, fy / 2, fw - 1, fh - 1] { push_u24(&mut anmf, v); }
            anmf.extend_from_slice(&[100, 0, 0, flags]);
            anmf.extend_from_slice(&still[12..]);
            push_riff(&mut body, b"ANMF", &anmf);
        }
        let mut riff = b"RIFF".to_vec();
        riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
        riff.extend_from_slice(&body);
        riff
    }

    fn ref_webp(cw: usize, ch: usize, frames: &[Frame<'_>]) -> Vec<Vec<u8>> {
        let mut canvas = vec![0u8; cw * ch * 4];
        frames.iter().map(|&(fx, fy, fw, fh, px, flags)| {
            blend_rect(&mut canvas, cw, (fx, fy, fw, fh), px, (flags & 0x02) != 0);
            let out = canvas.clone();
            if (flags & 0x01) != 0 {
                for row in 0..fh { canvas[((fy + row) * cw + fx) * 4..][..fw * 4].fill(0); }
            }
            out
        }).collect()
    }

    fn run_webp(frames: &[Frame<'_>], label: &str, mut check: impl FnMut(usize, &WebPFrames)) {
        let (mut it, ..) = WebPFrames::open(Arc::from(encode_webp(4, 4, frames)), ImageLimits::new(), false).unwrap().unwrap();
        for (i, want) in ref_webp(4, 4, frames).iter().enumerate() {
            assert_eq!(&it.next().unwrap().unwrap().rgba, want, "{label} frame {i}");
            check(i, &it);
        }
        assert!(it.next().is_none(), "{label} trailing frame");
    }

    #[test]
    fn webp_full_canvas_nocopy_parity_and_allocation() {
        let (dirty, semi, red, blue) = ([200, 100, 50, 0], [10, 200, 30, 128], [255, 0, 0, 255], [0, 0, 255, 255]);
        let mix_a = tile(4, 4, &[red, dirty, semi, blue]);
        let mix_b = tile(4, 4, &[dirty, blue, [80, 160, 240, 127], [0, 255, 0, 255]]);
        let p2_a = tile(2, 2, &[blue, semi, dirty, [255, 255, 0, 255]]);
        let p2_b = tile(2, 2, &[dirty, red, [40, 50, 60, 190], blue]);

        // Full-canvas Background sequence never allocates `canvas` and keeps Alpha/None RGB parity.
        let bg = [(0, 0, 4, 4, mix_a.as_slice(), 0x01), (0, 0, 4, 4, mix_b.as_slice(), 0x03), (0, 0, 4, 4, mix_a.as_slice(), 0x01)];
        run_webp(&bg, "webp bg", |i, it| assert_eq!(it.canvas.capacity(), 0, "bg frame {i} allocated canvas"));

        // Exhaustive (blend, dispose) flag matrix across clean and dirty full-canvas transitions.
        for f0 in 0u8..4 {
            for f1 in 0u8..4 {
                let seq = [(0, 0, 4, 4, mix_a.as_slice(), f0), (0, 0, 4, 4, mix_b.as_slice(), f1), (2, 2, 2, 2, p2_a.as_slice(), 0x00)];
                run_webp(&seq, &format!("webp f0={f0} f1={f1}"), |_, _| {});
            }
        }

        // BlendOp::None + DisposeOp::None reuses `canvas` in place; last frame frees it.
        let keep = [(0, 0, 4, 4, mix_a.as_slice(), 0x02), (0, 0, 4, 4, mix_b.as_slice(), 0x02), (0, 0, 4, 4, mix_a.as_slice(), 0x02)];
        let mut slot = None;
        run_webp(&keep, "webp keep", |i, it| match i {
            0 => { slot = Some((it.canvas.as_ptr().addr(), it.canvas.capacity())); assert!(it.canvas.capacity() >= 64); }
            1 => assert_eq!((it.canvas.as_ptr().addr(), it.canvas.capacity()), slot.unwrap(), "webp canvas realloc"),
            _ => assert_eq!(it.canvas.capacity(), 0, "webp last frame retained canvas"),
        });

        // PendingDispose skip, slow-path full Alpha+Bg drop, and partial frame after full Bg.
        let seq = [
            (0, 0, 4, 4, mix_a.as_slice(), 0x02), (2, 0, 2, 2, p2_a.as_slice(), 0x01),
            (0, 0, 4, 4, mix_b.as_slice(), 0x02), (0, 0, 4, 4, mix_a.as_slice(), 0x01),
            (2, 2, 2, 2, p2_b.as_slice(), 0x00), (0, 0, 2, 2, p2_a.as_slice(), 0x03),
            (0, 0, 4, 4, mix_b.as_slice(), 0x00),
        ];
        run_webp(&seq, "webp seq", |i, it| if matches!(i, 3 | 6) {
            assert_eq!(it.canvas.capacity(), 0, "webp seq frame {i} kept canvas");
        });
    }
}

#[cfg(feature = "png")]
mod png_tests {
    use super::super::frames::ApngFrames;
    use super::{blend_rect, tile};
    use crate::ImageLimits;

    type Frame<'a> = (usize, usize, usize, usize, &'a [u8], u8, u8);

    fn encode_apng(cw: usize, ch: usize, frames: &[Frame<'_>]) -> Vec<u8> {
        let push = crate::test_fixtures::push_png_chunk;
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = (cw as u32).to_be_bytes().to_vec();
        ihdr.extend_from_slice(&(ch as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        push(&mut out, b"IHDR", &ihdr);
        let mut actl = (frames.len() as u32).to_be_bytes().to_vec();
        actl.extend_from_slice(&[0; 4]);
        push(&mut out, b"acTL", &actl);
        let mut seq = 0u32;
        for (i, &(fx, fy, fw, fh, px, disp, blend)) in frames.iter().enumerate() {
            let mut fc = Vec::with_capacity(26);
            for v in [seq, fw as u32, fh as u32, fx as u32, fy as u32] { fc.extend_from_slice(&v.to_be_bytes()); }
            fc.extend_from_slice(&[0, 1, 0, 10, disp, blend]);
            push(&mut out, b"fcTL", &fc);
            seq += 1;
            let png = crate::test_fixtures::encode_png_rgba(fw as u32, fh as u32, px, None);
            let (mut pos, mut data) = (8usize, Vec::new());
            while pos + 12 <= png.len() {
                let n = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
                if &png[pos + 4..pos + 8] == b"IDAT" { data.extend_from_slice(&png[pos + 8..pos + 8 + n]); }
                pos += 12 + n;
            }
            if i == 0 {
                push(&mut out, b"IDAT", &data);
            } else {
                let mut fd = seq.to_be_bytes().to_vec();
                fd.extend_from_slice(&data);
                push(&mut out, b"fdAT", &fd);
                seq += 1;
            }
        }
        push(&mut out, b"IEND", &[]);
        out
    }

    fn ref_apng(cw: usize, ch: usize, frames: &[Frame<'_>]) -> Vec<Vec<u8>> {
        let mut canvas = vec![0u8; cw * ch * 4];
        frames.iter().enumerate().map(|(i, &(fx, fy, fw, fh, px, disp, blend))| {
            let eff_disp = if i == 0 && disp == 2 { 1 } else { disp };
            let saved = (eff_disp == 2).then(|| canvas.clone());
            blend_rect(&mut canvas, cw, (fx, fy, fw, fh), px, blend == 0);
            let out = canvas.clone();
            if eff_disp == 1 {
                for row in 0..fh { canvas[((fy + row) * cw + fx) * 4..][..fw * 4].fill(0); }
            } else if let Some(prev) = saved {
                canvas = prev;
            }
            out
        }).collect()
    }

    fn run_apng(frames: &[Frame<'_>], label: &str, mut check: impl FnMut(usize, &ApngFrames<Vec<u8>>)) {
        let (mut it, ..) = ApngFrames::open(encode_apng(4, 4, frames), ImageLimits::new(), false).unwrap().unwrap();
        for (i, want) in ref_apng(4, 4, frames).iter().enumerate() {
            assert_eq!(&it.next_frame().unwrap().unwrap().rgba, want, "{label} frame {i}");
            check(i, &it);
        }
        assert!(it.next_frame().is_none(), "{label} trailing frame");
    }

    #[test]
    fn apng_full_canvas_nocopy_previous_and_blend_parity() {
        let (dirty, semi, red, blue) = ([200, 100, 50, 0], [10, 200, 30, 128], [255, 0, 0, 255], [0, 0, 255, 255]);
        let mix_a = tile(4, 4, &[red, dirty, semi, blue]);
        let mix_b = tile(4, 4, &[dirty, [0, 255, 0, 255], [80, 160, 240, 127], blue]);
        let p2 = tile(2, 2, &[semi, dirty, [255, 255, 0, 255], red]);

        // Full-canvas Background / frame-0 Previous sequence never allocates `current` or `previous`.
        let bg = [
            (0, 0, 4, 4, mix_a.as_slice(), 2, 1), (0, 0, 4, 4, mix_b.as_slice(), 1, 0),
            (0, 0, 4, 4, mix_a.as_slice(), 1, 1), (0, 0, 4, 4, mix_b.as_slice(), 2, 0),
            (0, 0, 4, 4, mix_a.as_slice(), 1, 1),
        ];
        run_apng(&bg, "apng bg", |i, it| {
            assert!(it.current.is_none() && it.previous.capacity() == 0, "apng bg frame {i} allocated");
        });

        // Exhaustive (dispose, blend) matrix on dirty and clean canvases (both 2- and 3-frame).
        for f0 in 0u8..=2 {
            for disp in 0u8..=2 {
                for blend in 0u8..=1 {
                    let seq3 = [(0, 0, 4, 4, mix_a.as_slice(), f0, 0), (0, 0, 4, 4, mix_b.as_slice(), disp, blend), (1, 1, 2, 2, p2.as_slice(), 0, 1)];
                    for seq in [&seq3[..2], &seq3[..]] {
                        run_apng(seq, &format!("apng f0={f0} d={disp} b={blend} n={}", seq.len()), |_, _| {});
                    }
                }
            }
        }

        // Pending Background applied before full-frame Previous snapshot; Source+None reuses `current`.
        let seq = [
            (0, 0, 4, 4, mix_a.as_slice(), 0, 0), (0, 0, 4, 4, mix_b.as_slice(), 0, 0),
            (0, 0, 2, 2, p2.as_slice(), 1, 0), (0, 0, 4, 4, mix_a.as_slice(), 2, 0),
            (2, 2, 2, 2, p2.as_slice(), 2, 1), (0, 0, 4, 4, mix_b.as_slice(), 0, 0),
            (0, 0, 4, 4, mix_a.as_slice(), 1, 1), (1, 1, 2, 2, p2.as_slice(), 0, 1),
        ];
        let mut slot = None;
        run_apng(&seq, "apng mix", |i, it| match i {
            0 => { let c = it.current.as_ref().unwrap(); slot = Some((c.as_ptr().addr(), c.capacity())); }
            1 => { let c = it.current.as_ref().unwrap(); assert_eq!((c.as_ptr().addr(), c.capacity()), slot.unwrap(), "apng current realloc"); }
            5 => assert!(it.previous.is_empty(), "apng stale previous not cleared"),
            6 | 7 => assert!(it.current.is_none() && it.previous.capacity() == 0, "apng frame {i} kept canvas"),
            _ => {}
        });
    }
}

#[cfg(feature = "gif")]
mod gif_tests {
    use super::super::frames::GifFrames;
    use crate::ImageLimits;

    type Frame<'a> = (u16, u16, u16, u16, u8, Option<u8>, &'a [u8]);

    fn encode_gif(cw: u16, ch: u16, palette: &[[u8; 3]; 4], frames: &[Frame<'_>]) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&cw.to_le_bytes());
        out.extend_from_slice(&ch.to_le_bytes());
        out.extend_from_slice(&[0x81, 0, 0]);
        for rgb in palette { out.extend_from_slice(rgb); }
        for &(left, top, fw, fh, dispose, transp, indices) in frames {
            assert_eq!(indices.len(), usize::from(fw) * usize::from(fh));
            let packed = ((dispose & 0x07) << 2) | u8::from(transp.is_some());
            out.extend_from_slice(&[0x21, 0xf9, 0x04, packed, 10, 0, transp.unwrap_or(0), 0x00, 0x2c]);
            for v in [left, top, fw, fh] { out.extend_from_slice(&v.to_le_bytes()); }
            out.extend_from_slice(&[0x00, 2]);
            let (mut lzw, mut bits, mut nbits) = (Vec::new(), 0u32, 0u8);
            let mut emit = |code: u8| {
                bits |= u32::from(code) << nbits;
                nbits += 3;
                while nbits >= 8 { lzw.push((bits & 0xff) as u8); bits >>= 8; nbits -= 8; }
            };
            for &idx in indices { emit(4); emit(idx); }
            emit(5);
            if nbits > 0 { lzw.push((bits & 0xff) as u8); }
            for chunk in lzw.chunks(255) { out.push(chunk.len() as u8); out.extend_from_slice(chunk); }
            out.push(0x00);
        }
        out.push(0x3b);
        out
    }

    fn ref_gif(cw: usize, ch: usize, palette: &[[u8; 3]; 4], frames: &[Frame<'_>]) -> Vec<Vec<u8>> {
        let mut canvas = vec![0u8; cw * ch * 4];
        frames.iter().map(|&(left, top, fw, fh, dispose, transp, indices)| {
            let (l, t, fw, fh) = (usize::from(left), usize::from(top), usize::from(fw), usize::from(fh));
            let (mut frame, mut next) = (canvas.clone(), canvas.clone());
            for fy in 0..fh {
                for fx in 0..fw {
                    let (idx, p) = (indices[fy * fw + fx], ((t + fy) * cw + l + fx) * 4);
                    if transp != Some(idx) {
                        let [r, g, b] = palette[usize::from(idx)];
                        frame[p..p + 4].copy_from_slice(&[r, g, b, 255]);
                    }
                    match dispose {
                        0 | 1 => next[p..p + 4].copy_from_slice(&frame[p..p + 4]),
                        2 => next[p..p + 4].fill(0),
                        _ => {}
                    }
                }
            }
            canvas = next;
            frame
        }).collect()
    }

    fn run_gif(pal: &[[u8; 3]; 4], frames: &[Frame<'_>], label: &str, mut check: impl FnMut(usize, &GifFrames<Vec<u8>>)) {
        let (mut it, ..) = GifFrames::open(encode_gif(4, 4, pal, frames), ImageLimits::new(), false).unwrap();
        for (i, want) in ref_gif(4, 4, pal, frames).iter().enumerate() {
            assert_eq!(&it.next_frame().unwrap().unwrap().rgba, want, "{label} frame {i}");
            check(i, &it);
        }
        assert!(it.next_frame().is_none(), "{label} trailing frame");
    }

    #[test]
    fn gif_clean_canvas_nocopy_and_disposal_parity() {
        // Index 1 carries non-zero RGB so transparency must emit `[0, 0, 0, 0]`, not palette RGB.
        let pal = [[255, 0, 0], [200, 100, 50], [0, 0, 255], [255, 255, 0]];
        let a = [0, 1, 2, 3, 1, 0, 3, 2, 2, 3, 0, 1, 3, 2, 1, 0];
        let b = [1, 2, 1, 0, 2, 1, 3, 1, 1, 0, 2, 1, 3, 1, 0, 1];
        let sub = [0, 1, 3, 2];

        let bg = [(0, 0, 4, 4, 2, Some(1), a.as_slice()), (0, 0, 4, 4, 3, Some(1), b.as_slice()), (0, 0, 4, 4, 2, Some(1), a.as_slice())];
        run_gif(&pal, &bg, "gif bg", |i, it| assert!(it.canvas.is_none(), "gif bg frame {i} allocated canvas"));

        for d0 in 0u8..=3 {
            for d1 in 0u8..=3 {
                let seq = [(0, 0, 4, 4, d0, Some(1), a.as_slice()), (0, 0, 4, 4, d1, Some(1), b.as_slice()), (1, 1, 2, 2, 1, Some(0), sub.as_slice())];
                run_gif(&pal, &seq, &format!("gif d0={d0} d1={d1}"), |_, _| {});
            }
        }

        let seq = [
            (0, 0, 4, 4, 1, Some(1), a.as_slice()), (0, 0, 4, 4, 3, Some(1), b.as_slice()),
            (1, 1, 2, 2, 0, Some(0), sub.as_slice()), (0, 0, 4, 4, 2, Some(1), b.as_slice()),
            (0, 0, 4, 4, 2, Some(1), a.as_slice()), (2, 2, 2, 2, 2, Some(1), sub.as_slice()),
            (0, 0, 4, 4, 3, Some(1), b.as_slice()), (0, 0, 4, 4, 1, Some(1), a.as_slice()),
        ];
        run_gif(&pal, &seq, "gif seq", |i, it| if matches!(i, 3 | 4 | 6) {
            assert!(it.canvas.is_none(), "gif seq frame {i} kept canvas");
        });
    }
}
