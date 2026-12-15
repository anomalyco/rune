use super::*;
use crate::image::{ColorGamut, ColorInfo, Matrix, Transfer};
use crate::tooling::CaptureEncode;

fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let frac = bits & 0x007f_ffff;
    if exp == 255 {
        return sign | 0x7c00 | if frac != 0 { 0x0200 } else { 0 };
    }
    let half_exp = exp - 127 + 15;
    if half_exp >= 31 {
        return sign | 0x7c00;
    }
    if half_exp <= 0 {
        if half_exp < -10 {
            return sign;
        }
        let mant = frac | 0x0080_0000;
        let shift = (14 - half_exp) as u32;
        let rounded = (mant + (1 << (shift - 1))) >> shift;
        return sign | (rounded as u16);
    }
    let rounded_frac = frac + 0x0000_1000;
    if (rounded_frac & 0x0080_0000) != 0 {
        return sign | (((half_exp + 1) as u16) << 10);
    }
    sign | ((half_exp as u16) << 10) | ((rounded_frac >> 13) as u16)
}

fn arg_value<'a>(args: &'a [String], flag: &str) -> &'a str {
    let idx = args
        .iter()
        .position(|s| s == flag)
        .unwrap_or_else(|| panic!("missing flag {flag} in {args:?}"));
    &args[idx + 1]
}

#[test]
fn video_containers_follow_the_extension() {
    assert_eq!(Container::of(Path::new("a/b.MP4")), Ok(Container::Mp4));
    assert_eq!(Container::of(Path::new("b.mov")), Ok(Container::Mov));
    assert_eq!(Container::of(Path::new("b.webm")), Ok(Container::Webm));
    assert!(Container::of(Path::new("b.gif")).is_err());
    let args = ffmpeg_args(Path::new("out.mp4"), (1920, 1200), 60.0, false).unwrap();
    let joined = args.join(" ");
    assert!(joined.contains("-f rawvideo -pix_fmt rgba -s 1920x1200 -r 60 -i -"), "{joined}");
    assert!(joined.contains("libx264") && joined.contains("+faststart") && joined.ends_with("out.mp4"), "{joined}");
    for (path, output) in [("-out.mp4", "./-out.mp4"), ("-dir/out.mov", "./-dir/out.mov"), ("dir/-out.webm", "dir/-out.webm")] {
        assert_eq!(ffmpeg_args(Path::new(path), (2, 2), 60.0, false).unwrap().last().unwrap(), output);
    }
}

#[test]
fn default_8bit_sdr_ffmpeg_argv_stamps_bt709_frame_and_container_tags() {
    let bt709_vf = "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709";

    let mp4 = ffmpeg_args(Path::new("out.mp4"), (1920, 1080), 60.0, false).unwrap();
    assert_eq!(
        mp4,
        [
            "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "1920x1080", "-r", "60", "-i", "-",
            "-c:v", "libx264", "-preset", "medium", "-crf", "18",
            "-vf", bt709_vf,
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-movflags", "+faststart", "out.mp4",
        ]
    );

    let mp4_seek = ffmpeg_args(Path::new("out.mp4"), (1920, 1080), 60.0, true).unwrap();
    assert_eq!(
        mp4_seek,
        [
            "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "1920x1080", "-r", "60", "-i", "-",
            "-c:v", "libx264", "-preset", "slow", "-crf", "22",
            "-g", "1", "-keyint_min", "1", "-sc_threshold", "0", "-map_metadata", "-1",
            "-vf", bt709_vf,
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-movflags", "+faststart", "out.mp4",
        ]
    );

    let mov = ffmpeg_args(Path::new("out.mov"), (1920, 1080), 24.0, false).unwrap();
    assert_eq!(
        mov,
        [
            "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "1920x1080", "-r", "24", "-i", "-",
            "-c:v", "prores_ks", "-profile:v", "4444", "-pix_fmt", "yuva444p10le",
            "-vf", "scale=out_color_matrix=bt709:out_range=tv,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
            "-vendor", "apl0",
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "out.mov",
        ]
    );

    let webm = ffmpeg_args(Path::new("out.webm"), (640, 480), 30.0, true).unwrap();
    assert_eq!(
        webm,
        [
            "-hide_banner", "-loglevel", "error", "-nostdin", "-y",
            "-f", "rawvideo", "-pix_fmt", "rgba", "-s", "640x480", "-r", "30", "-i", "-",
            "-c:v", "libvpx-vp9", "-crf", "30", "-b:v", "0", "-row-mt", "1",
            "-deadline", "good", "-cpu-used", "4",
            "-vf", bt709_vf,
            "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
            "-g", "1", "out.webm",
        ]
    );
}

#[test]
fn high_depth_hevc_prores_vp9_and_hdr_metadata_argv() {
    // High-depth .mov defaults to rgba64le + ProRes 4444 XQ (-profile:v 5).
    let mov_hd = ffmpeg_args_with(
        Path::new("master.mov"),
        (3840, 2160),
        24.0,
        &VideoConfig { high_depth: true, ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&mov_hd, "-pix_fmt"), "rgba64le");
    assert_eq!(arg_value(&mov_hd, "-c:v"), "prores_ks");
    assert_eq!(arg_value(&mov_hd, "-profile:v"), "5");
    assert_eq!(arg_value(&mov_hd, "-vendor"), "apl0");

    // Explicit --prores 422hq and 4444 overrides.
    let mov_422 = ffmpeg_args_with(
        Path::new("edit.mov"),
        (1920, 1080),
        24.0,
        &VideoConfig { high_depth: true, prores: Some(ProResProfile::Hq422), ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&mov_422, "-profile:v"), "hq");
    assert!(mov_422.windows(2).any(|w| w == ["-pix_fmt", "yuv422p10le"]));

    let mov_4444 = ffmpeg_args_with(
        Path::new("edit.mov"),
        (1920, 1080),
        24.0,
        &VideoConfig { high_depth: true, prores: Some(ProResProfile::ProRes4444), ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&mov_4444, "-profile:v"), "4444");
    assert!(mov_4444.windows(2).any(|w| w == ["-pix_fmt", "yuva444p10le"]));

    // High-depth .mp4 with --codec hevc --crf 14 -> HEVC Main 10 (yuv420p10le, hvc1).
    let hevc_10 = ffmpeg_args_with(
        Path::new("master.mp4"),
        (3840, 2160),
        24.0,
        &VideoConfig {
            codec: Some(VideoCodec::Hevc),
            crf: Some(14),
            high_depth: true,
            ..VideoConfig::default()
        },
    )
    .unwrap();
    assert_eq!(arg_value(&hevc_10, "-pix_fmt"), "rgba64le");
    assert_eq!(arg_value(&hevc_10, "-c:v"), "libx265");
    assert_eq!(arg_value(&hevc_10, "-profile:v"), "main10");
    assert_eq!(arg_value(&hevc_10, "-crf"), "14");
    assert_eq!(arg_value(&hevc_10, "-tag:v"), "hvc1");
    assert_eq!(
        arg_value(&hevc_10, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p10le,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    );
    assert_eq!(arg_value(&hevc_10, "-movflags"), "+faststart");

    // 8-bit SDR --codec hevc uses rgba input and yuv420p output without main10 profile.
    let hevc_8 = ffmpeg_args_with(
        Path::new("sdr.mp4"),
        (1280, 720),
        30.0,
        &VideoConfig { codec: Some(VideoCodec::Hevc), bitrate: Some("12m".into()), ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&hevc_8, "-pix_fmt"), "rgba");
    assert_eq!(arg_value(&hevc_8, "-c:v"), "libx265");
    assert_eq!(arg_value(&hevc_8, "-b:v"), "12M");
    assert!(!hevc_8.iter().any(|s| s == "-crf"));
    assert!(!hevc_8.iter().any(|s| s == "-profile:v"));
    assert_eq!(
        arg_value(&hevc_8, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    );
    assert_eq!(arg_value(&hevc_8, "-tag:v"), "hvc1");

    // BT.2020 PQ HDR .mp4 defaults to HEVC Main 10 with ST 2084 / BT.2020 frame + output tags.
    let pq_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let hdr_pq = ffmpeg_args_with(
        Path::new("hdr10.mp4"),
        (3840, 2160),
        60.0,
        &VideoConfig { high_depth: true, color: pq_color, crf: Some(16), ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&hdr_pq, "-pix_fmt"), "rgba64le");
    assert_eq!(arg_value(&hdr_pq, "-c:v"), "libx265");
    assert_eq!(arg_value(&hdr_pq, "-profile:v"), "main10");
    assert_eq!(arg_value(&hdr_pq, "-tag:v"), "hvc1");
    assert_eq!(arg_value(&hdr_pq, "-color_primaries"), "bt2020");
    assert_eq!(arg_value(&hdr_pq, "-color_trc"), "smpte2084");
    assert_eq!(arg_value(&hdr_pq, "-colorspace"), "bt2020nc");
    assert_eq!(arg_value(&hdr_pq, "-color_range"), "tv");
    assert_eq!(
        arg_value(&hdr_pq, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc"
    );

    // BT.2020 HLG HDR .mp4 defaults to HEVC Main 10 with ARIB STD-B67 / BT.2020 frame + output tags.
    let hlg_color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };
    let hdr_hlg_mp4 = ffmpeg_args_with(
        Path::new("hlg.mp4"),
        (1920, 1080),
        60.0,
        &VideoConfig { high_depth: true, color: hlg_color, ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&hdr_hlg_mp4, "-c:v"), "libx265");
    assert_eq!(arg_value(&hdr_hlg_mp4, "-profile:v"), "main10");
    assert_eq!(arg_value(&hdr_hlg_mp4, "-color_primaries"), "bt2020");
    assert_eq!(arg_value(&hdr_hlg_mp4, "-color_trc"), "arib-std-b67");
    assert_eq!(arg_value(&hdr_hlg_mp4, "-colorspace"), "bt2020nc");
    assert_eq!(arg_value(&hdr_hlg_mp4, "-color_range"), "tv");
    assert_eq!(
        arg_value(&hdr_hlg_mp4, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc"
    );

    // BT.2020 HLG HDR .mov tags ARIB STD-B67 + BT.2020 NCL + TV range.
    let hdr_hlg = ffmpeg_args_with(
        Path::new("hlg.mov"),
        (1920, 1080),
        24.0,
        &VideoConfig { high_depth: true, color: hlg_color, ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&hdr_hlg, "-pix_fmt"), "rgba64le");
    assert_eq!(arg_value(&hdr_hlg, "-c:v"), "prores_ks");
    assert_eq!(arg_value(&hdr_hlg, "-profile:v"), "5");
    assert_eq!(arg_value(&hdr_hlg, "-color_primaries"), "bt2020");
    assert_eq!(arg_value(&hdr_hlg, "-color_trc"), "arib-std-b67");
    assert_eq!(arg_value(&hdr_hlg, "-colorspace"), "bt2020nc");
    assert_eq!(arg_value(&hdr_hlg, "-color_range"), "tv");
    assert_eq!(
        arg_value(&hdr_hlg, "-vf"),
        "scale=out_color_matrix=bt2020:out_range=tv,setparams=range=tv:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc"
    );

    // High-depth .webm uses VP9 Profile 2 + yuv420p10le (SDR and HDR PQ).
    let webm_10 = ffmpeg_args_with(
        Path::new("clip.webm"),
        (1280, 720),
        30.0,
        &VideoConfig { high_depth: true, crf: Some(24), ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&webm_10, "-pix_fmt"), "rgba64le");
    assert_eq!(arg_value(&webm_10, "-c:v"), "libvpx-vp9");
    assert_eq!(arg_value(&webm_10, "-profile:v"), "2");
    assert_eq!(arg_value(&webm_10, "-crf"), "24");
    assert_eq!(
        arg_value(&webm_10, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p10le,setparams=range=tv:color_primaries=bt709:color_trc=bt709:colorspace=bt709"
    );

    let webm_hdr_pq = ffmpeg_args_with(
        Path::new("hdr.webm"),
        (1280, 720),
        30.0,
        &VideoConfig { high_depth: true, color: pq_color, ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&webm_hdr_pq, "-c:v"), "libvpx-vp9");
    assert_eq!(arg_value(&webm_hdr_pq, "-profile:v"), "2");
    assert_eq!(arg_value(&webm_hdr_pq, "-color_primaries"), "bt2020");
    assert_eq!(arg_value(&webm_hdr_pq, "-color_trc"), "smpte2084");
    assert_eq!(arg_value(&webm_hdr_pq, "-colorspace"), "bt2020nc");
    assert_eq!(arg_value(&webm_hdr_pq, "-color_range"), "tv");
    assert_eq!(
        arg_value(&webm_hdr_pq, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt2020:out_range=tv,format=yuv420p10le,setparams=range=tv:color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc"
    );

    // Display P3 SDR stamps smpte432 primaries in both setparams and output flags.
    let p3_color = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::DisplayP3 };
    let p3_mp4 = ffmpeg_args_with(
        Path::new("p3.mp4"),
        (1280, 720),
        30.0,
        &VideoConfig { color: p3_color, ..VideoConfig::default() },
    )
    .unwrap();
    assert_eq!(arg_value(&p3_mp4, "-color_primaries"), "smpte432");
    assert_eq!(arg_value(&p3_mp4, "-color_trc"), "bt709");
    assert_eq!(arg_value(&p3_mp4, "-colorspace"), "bt709");
    assert_eq!(
        arg_value(&p3_mp4, "-vf"),
        "pad=ceil(iw/2)*2:ceil(ih/2)*2,scale=out_color_matrix=bt709:out_range=tv,format=yuv420p,setparams=range=tv:color_primaries=smpte432:color_trc=bt709:colorspace=bt709"
    );
}

#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[test]
fn video_option_parsers_and_validation_reject_invalid_and_injection_inputs() {
    assert_eq!(parse_video_codec("h264"), Ok(VideoCodec::H264));
    assert_eq!(parse_video_codec("HEVC"), Ok(VideoCodec::Hevc));
    assert_eq!(parse_video_codec("h265"), Ok(VideoCodec::Hevc));
    assert!(parse_video_codec("vp9").is_err());
    assert!(parse_video_codec("libx265 -f null").is_err());

    assert_eq!(parse_prores_profile("4444"), Ok(ProResProfile::ProRes4444));
    assert_eq!(parse_prores_profile("4444XQ"), Ok(ProResProfile::ProRes4444Xq));
    assert_eq!(parse_prores_profile("422hq"), Ok(ProResProfile::Hq422));
    assert!(parse_prores_profile("proxy").is_err());

    assert_eq!(parse_crf("0"), Ok(0));
    assert_eq!(parse_crf("14"), Ok(14));
    assert_eq!(parse_crf("63"), Ok(63));
    for bad in ["", "-1", "64", "18.5", "18;rm", "abc"] {
        assert!(parse_crf(bad).is_err(), "expected crf {bad:?} to fail");
    }

    assert_eq!(parse_bitrate("20M"), Ok("20M".into()));
    assert_eq!(parse_bitrate("20m"), Ok("20M".into()));
    assert_eq!(parse_bitrate("8000k"), Ok("8000k".into()));
    assert_eq!(parse_bitrate("8000K"), Ok("8000k".into()));
    assert_eq!(parse_bitrate("12.5M"), Ok("12.5M".into()));
    assert_eq!(parse_bitrate("1g"), Ok("1G".into()));
    assert_eq!(parse_bitrate("5000000"), Ok("5000000".into()));
    for bad in [
        "", "0", "0M", "-20M", "+20M", ".5M", "10.", "1..2M", "10MB", "10 M",
        "10M;id", "10M -vf scale=1:1", "-i", "NaN", "inf", "10M\n-y",
    ] {
        assert!(parse_bitrate(bad).is_err(), "expected bitrate {bad:?} to fail");
    }

    // Container / option incompatibilities.
    assert!(ffmpeg_args_with(Path::new("a.mp4"), (16, 16), 30.0, &VideoConfig { prores: Some(ProResProfile::ProRes4444), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.webm"), (16, 16), 30.0, &VideoConfig { codec: Some(VideoCodec::Hevc), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.mov"), (16, 16), 30.0, &VideoConfig { crf: Some(18), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.mov"), (16, 16), 30.0, &VideoConfig { bitrate: Some("20M".into()), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.mp4"), (16, 16), 30.0, &VideoConfig { crf: Some(52), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.mp4"), (16, 16), 30.0, &VideoConfig { crf: Some(18), bitrate: Some("10M".into()), ..Default::default() }).is_err());
    assert!(ffmpeg_args_with(Path::new("a.mp4"), (16, 16), 30.0, &VideoConfig { bitrate: Some("10M -i evil".into()), ..Default::default() }).is_err());
    // .mov with explicit --codec hevc accepts --crf.
    assert!(ffmpeg_args_with(Path::new("a.mov"), (16, 16), 30.0, &VideoConfig { codec: Some(VideoCodec::Hevc), crf: Some(14), ..Default::default() }).is_ok());
    // .webm accepts CRF up to 63.
    assert!(ffmpeg_args_with(Path::new("a.webm"), (16, 16), 30.0, &VideoConfig { crf: Some(63), ..Default::default() }).is_ok());
}

#[test]
fn expand_10_to_16_and_rgb10a2_unpack_are_bit_exact() {
    assert_eq!(expand_10_to_16(0), 0);
    assert_eq!(expand_10_to_16(1023), 65_535);
    let mut prev = None;
    for v in 0u16..=1023 {
        let wide = expand_10_to_16(v);
        assert_eq!(wide >> 6, v, "10-bit code {v} must round-trip losslessly under >> 6");
        if let Some(p) = prev {
            assert!(wide > p, "expand_10_to_16 must be strictly increasing at {v}");
        }
        prev = Some(wide);
    }
    assert_eq!([0, 1, 2, 3].map(expand_2_to_16), [0, 21_845, 43_690, 65_535]);
    for v in 0u8..=255 {
        assert_eq!(u16_to_u8(expand_8_to_16(v)), v);
    }

    let word: u32 = 1023 | (512 << 10) | (1 << 20) | (2 << 30);
    let unpacked = unpack_rgb10a2_to_rgba64le(&word.to_le_bytes());
    let channels: Vec<u16> = unpacked
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    assert_eq!(channels, [65_535, expand_10_to_16(512), expand_10_to_16(1), 43_690]);

    // When srgb_blend is true and straight alpha, decode_readback_to_rgba64le preserves bit-exact unpack.
    assert_eq!(
        decode_readback_to_rgba64le(&word.to_le_bytes(), rune_gpu::TextureFormat::Rgb10a2Unorm, false, true, CaptureEncode::Native),
        unpacked
    );
}

#[test]
fn rgba16float_gradient_preserves_full_10bit_depth_and_hdr_pq_hlg_encoding() {
    // 3840-px horizontal linear 0..1 gradient must yield > 900 distinct 10-bit codes (>> 256 from 8-bit).
    let width = 3840usize;
    let mut raw = Vec::with_capacity(width * 8);
    let f16_one = f32_to_f16_bits(1.0);
    for x in 0..width {
        let lin = x as f32 / (width - 1) as f32;
        let bits = f32_to_f16_bits(lin);
        for c in [bits, bits, bits, f16_one] {
            raw.extend_from_slice(&c.to_le_bytes());
        }
    }
    let out = decode_readback_to_rgba64le(
        &raw,
        rune_gpu::TextureFormat::Rgba16Float,
        true,
        false,
        CaptureEncode::Native,
    );
    assert_eq!(out.len(), width * 8);
    let mut codes10 = std::collections::HashSet::new();
    for px in out.as_chunks::<8>().0 {
        let r16 = u16::from_le_bytes([px[0], px[1]]);
        let a16 = u16::from_le_bytes([px[6], px[7]]);
        assert_eq!(a16, 65_535);
        codes10.insert(r16 >> 6);
    }
    assert!(codes10.len() > 900, "expected > 900 distinct 10-bit codes across 4K gradient, got {}", codes10.len());

    // HDR PQ preserves super-white (> 1.0) values above SDR diffuse white (203 nits).
    let mut hdr_raw = Vec::new();
    for v in [1.0f32, 4.0f32, 0.0f32] {
        let bits = f32_to_f16_bits(v);
        for c in [bits, bits, bits, f16_one] {
            hdr_raw.extend_from_slice(&c.to_le_bytes());
        }
    }
    let pq_encode = CaptureEncode::pq(1000.0);
    let pq_out = decode_readback_to_rgba64le(
        &hdr_raw,
        rune_gpu::TextureFormat::Rgba16Float,
        true,
        false,
        pq_encode,
    );
    let r_sdr_white = u16::from_le_bytes([pq_out[0], pq_out[1]]);
    let r_hdr_peak = u16::from_le_bytes([pq_out[8], pq_out[9]]);
    let r_black = u16::from_le_bytes([pq_out[16], pq_out[17]]);
    assert_eq!(r_black, 0);
    assert!(r_sdr_white > 30_000 && r_sdr_white < 45_000, "203 nits PQ should be ~58% (~38000), got {r_sdr_white}");
    assert!(r_hdr_peak > r_sdr_white + 5_000, "HDR 4.0 (~812 nits) must exceed SDR white in PQ: {r_hdr_peak} vs {r_sdr_white}");

    // HDR HLG maps linear 1.0 -> ~75% HLG (~49152) and linear 4.0 higher.
    let hlg_out = decode_readback_to_rgba64le(
        &hdr_raw,
        rune_gpu::TextureFormat::Rgba16Float,
        true,
        false,
        CaptureEncode::Hlg,
    );
    let hlg_sdr = u16::from_le_bytes([hlg_out[0], hlg_out[1]]);
    let hlg_bright = u16::from_le_bytes([hlg_out[8], hlg_out[9]]);
    assert!(hlg_sdr > 45_000 && hlg_sdr < 53_000, "203 nits HLG should be ~75% (~49152), got {hlg_sdr}");
    assert!(hlg_bright > hlg_sdr + 5_000, "HDR 4.0 must exceed SDR white in HLG: {hlg_bright} vs {hlg_sdr}");
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_png_chunks(bytes: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "missing PNG signature");
    let mut chunks = Vec::new();
    let mut pos = 8;
    while pos + 12 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let kind = [bytes[pos + 4], bytes[pos + 5], bytes[pos + 6], bytes[pos + 7]];
        let data_start = pos + 8;
        let data_end = data_start + len;
        assert!(data_end + 4 <= bytes.len(), "truncated PNG chunk {:?}", std::str::from_utf8(&kind));
        chunks.push((kind, bytes[data_start..data_end].to_vec()));
        pos = data_end + 4;
        if kind == *b"IEND" {
            break;
        }
    }
    chunks
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn write_png_rgba16le_writes_lossless_16bit_png_with_srgb_and_hdr_cicp_chunks() {
    let sdr = ColorInfo::default();
    let pq = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let hlg = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };
    assert_eq!(hdr_png_cicp(sdr), None);
    assert_eq!(hdr_png_cicp(pq), Some([9, 16, 0, 1]));
    assert_eq!(hdr_png_cicp(hlg), Some([9, 18, 0, 1]));

    let dir = std::env::temp_dir().join(format!("rune-png16-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let samples: [u16; 8] = [0, 12_345, 54_321, 65_535, 1_024, 32_768, 65_000, 32_767];
    let mut le = Vec::with_capacity(16);
    for s in samples {
        le.extend_from_slice(&s.to_le_bytes());
    }

    // SDR 16-bit PNG writes lossless samples + sRGB chunk and omits cICP.
    let sdr_path = dir.join("frame_sdr.png");
    write_png_rgba16le(&sdr_path, 2, 1, &le, sdr).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&sdr_path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    assert_eq!(reader.info().bit_depth, png::BitDepth::Sixteen);
    assert_eq!(reader.info().srgb, Some(png::SrgbRenderingIntent::Perceptual));
    assert_eq!(reader.info().coding_independent_code_points, None);
    let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let decoded: Vec<u16> = buf[..info.buffer_size()]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u16::from_be_bytes(*b))
        .collect();
    assert_eq!(decoded, samples);

    // HDR PQ and HLG 16-bit PNGs omit sRGB and emit PNG3 cICP before IDAT.
    for (name, color, expected_cicp) in [
        ("frame_pq.png", pq, [9u8, 16, 0, 1]),
        ("frame_hlg.png", hlg, [9u8, 18, 0, 1]),
    ] {
        let path = dir.join(name);
        write_png_rgba16le(&path, 2, 1, &le, color).unwrap();
        let raw = std::fs::read(&path).unwrap();
        let chunks = parse_png_chunks(&raw);
        let cicp_pos = chunks.iter().position(|(k, _)| k == b"cICP").expect("missing cICP chunk");
        let idat_pos = chunks.iter().position(|(k, _)| k == b"IDAT").expect("missing IDAT chunk");
        assert!(cicp_pos < idat_pos, "{name}: cICP must precede IDAT");
        assert_eq!(chunks[cicp_pos].1, expected_cicp);
        assert!(!chunks.iter().any(|(k, _)| k == b"sRGB"), "{name}: HDR PNG must not emit sRGB");

        let decoder = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&path).unwrap()));
        let reader = decoder.read_info().unwrap();
        assert_eq!(reader.info().srgb, None);
        assert_eq!(
            reader.info().coding_independent_code_points,
            Some(png::CodingIndependentCodePoints {
                color_primaries: expected_cicp[0],
                transfer_function: expected_cicp[1],
                matrix_coefficients: expected_cicp[2],
                is_video_full_range_image: expected_cicp[3] != 0,
            })
        );
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn ffmpeg_output_preserves_color_tags_for_sdr_and_hdr() {
    use std::process::{Command, Stdio};

    let Ok(encoders_out) = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-encoders"])
        .output()
    else {
        return;
    };
    if !encoders_out.status.success() {
        return;
    }
    if !Command::new("ffprobe")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
    {
        return;
    }
    let encoders = String::from_utf8_lossy(&encoders_out.stdout);
    let dir = std::env::temp_dir().join(format!("rune-ffmpeg-color-tags-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let encode_and_probe = |file: &str, config: &VideoConfig, bpp: usize| -> Vec<String> {
        let path = dir.join(file);
        let args = ffmpeg_args_with(&path, (64, 64), 30.0, config).unwrap();
        let mut child = Command::new("ffmpeg")
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ffmpeg should spawn");
        {
            let mut stdin = child.stdin.take().unwrap();
            let frame = vec![0u8; 64 * 64 * bpp];
            stdin.write_all(&frame).unwrap();
            stdin.write_all(&frame).unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "ffmpeg failed for {file}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=color_range,color_space,color_transfer,color_primaries",
                "-of",
                "default=noprint_wrappers=1",
            ])
            .arg(&path)
            .output()
            .expect("ffprobe should run");
        assert!(
            probe.status.success(),
            "ffprobe failed for {file}: {}",
            String::from_utf8_lossy(&probe.stderr)
        );
        String::from_utf8_lossy(&probe.stdout)
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect()
    };

    if encoders.contains("libx264") {
        let lines = encode_and_probe("sdr_h264.mp4", &VideoConfig::default(), 4);
        for want in ["color_range=tv", "color_space=bt709", "color_transfer=bt709", "color_primaries=bt709"] {
            assert!(lines.iter().any(|l| l == want), "expected {want} in {lines:?}");
        }
    }
    let has_hevc_10 = encoders.contains("libx265")
        && Command::new("ffmpeg")
            .args(["-hide_banner", "-h", "encoder=libx265"])
            .output()
            .is_ok_and(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("yuv420p10le"));
    if has_hevc_10 {
        let pq = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
        let pq_lines = encode_and_probe(
            "hdr_pq.mp4",
            &VideoConfig { high_depth: true, color: pq, ..VideoConfig::default() },
            8,
        );
        for want in ["color_range=tv", "color_space=bt2020nc", "color_transfer=smpte2084", "color_primaries=bt2020"] {
            assert!(pq_lines.iter().any(|l| l == want), "expected {want} in {pq_lines:?}");
        }

        let hlg = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };
        let hlg_lines = encode_and_probe(
            "hdr_hlg.mp4",
            &VideoConfig { high_depth: true, color: hlg, ..VideoConfig::default() },
            8,
        );
        for want in ["color_range=tv", "color_space=bt2020nc", "color_transfer=arib-std-b67", "color_primaries=bt2020"] {
            assert!(hlg_lines.iter().any(|l| l == want), "expected {want} in {hlg_lines:?}");
        }
    }
    if encoders.contains("prores_ks") {
        let lines = encode_and_probe("sdr_prores.mov", &VideoConfig::default(), 4);
        for want in ["color_space=bt709", "color_transfer=bt709", "color_primaries=bt709"] {
            assert!(lines.iter().any(|l| l == want), "expected {want} in {lines:?}");
        }
    }
    if encoders.contains("libvpx-vp9") {
        let lines = encode_and_probe("sdr_vp9.webm", &VideoConfig::default(), 4);
        for want in ["color_range=tv", "color_space=bt709", "color_transfer=bt709", "color_primaries=bt709"] {
            assert!(lines.iter().any(|l| l == want), "expected {want} in {lines:?}");
        }
    }

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn unpad_drops_row_padding() {
    let data = [1, 2, 3, 4, 9, 9, 9, 9, 5, 6, 7, 8, 9, 9, 9, 9];
    assert_eq!(unpad(&data, 1, 2, 8), [1, 2, 3, 4, 5, 6, 7, 8]);
}

#[cfg(unix)]
#[test]
fn encoder_errors_close_stdin_and_report_the_exit_status() {
    let start = |command| {
        let child = std::process::Command::new("sh").args(["-c", command])
            .stdin(std::process::Stdio::piped()).spawn().unwrap();
        let mut writer = Writer::new((64, 64));
        writer.encode(child, Path::new("test.mp4")).unwrap();
        writer
    };
    let mut early = start("exit 17");
    let error = (0..20).find_map(|_| early.frame(vec![0; 64 * 64 * 4]).err())
        .expect("an early exit must stop accepting frames");
    assert!(error.contains("17") && error.contains("stopped reading"), "{error}");

    // This child cannot exit until finish closes stdin, and fails only after consuming it.
    let mut late = start("cat >/dev/null; exit 23");
    late.frame(vec![0; 64 * 64 * 4]).unwrap();
    let error = late.finish().unwrap_err();
    assert!(error.contains("23") && error.contains("failed writing"), "{error}");

    let mut success = start("cat >/dev/null");
    success.frame(vec![0; 64 * 64 * 4]).unwrap();
    assert_eq!(success.finish().unwrap(), Some(PathBuf::from("test.mp4")));
}

#[test]
fn pipelined_readbacks_match_serial_pixels_in_order_across_wraps() {
    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    // An odd width exercises row-padding removal as well as ring reuse and final draining.
    let target = Offscreen::new(&gpu.device, 37, 23);
    let mut ring = Readback::new(&gpu.device, &target, DEPTH);
    let mut actual = Vec::new();
    let mut expected = Vec::new();
    for i in 0..11 {
        actual.extend(ring.make_room(&gpu.device));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: i as f64 / 12.0, g: 0.1, b: 0.3, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        ring.copy(&mut encoder, &target, i);
        gpu.queue.submit([encoder.finish()]);
        ring.submitted();
        // Let full rings exercise blocking make_room; others exercise nonblocking ready.
        if i % 4 == 0 { actual.extend(ring.ready(&gpu.device)); }
    }
    actual.extend(ring.finish(&gpu.device));
    // Independent serial reference, rendered after the pipelined run so it cannot pace it.
    for i in 0..11 {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: i as f64 / 12.0, g: 0.1, b: 0.3, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        target.copy(&mut encoder);
        gpu.queue.submit([encoder.finish()]);
        expected.push((i, target.read(&gpu.device)));
    }
    assert_eq!(actual, expected, "no drops, duplicates, reordering or stale slot contents");
}

#[test]
fn in_flight_paces_fifo_and_bounds_queue_depth() {
    let mut ring = InFlight::new(DEPTH);
    let mut waited = Vec::new();
    for i in 0..10usize {
        ring.push(i);
        assert!(ring.pending.len() <= DEPTH);
        ring.pace_with(|oldest| waited.push(oldest));
        assert!(ring.pending.len() < DEPTH);
    }
    assert_eq!(waited, [0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(ring.pending.iter().copied().collect::<Vec<_>>(), [8, 9]);

    // A full device drain clears tracked entries so subsequent frames start fresh.
    ring.clear();
    waited.clear();
    ring.push(10);
    ring.push(11);
    ring.pace_with(|oldest| waited.push(oldest));
    assert!(waited.is_empty());

    // Depth 0 clamps to 1 so every push retires immediately.
    let mut serial = InFlight::new(0);
    serial.push(42usize);
    serial.pace_with(|oldest| waited.push(oldest));
    assert_eq!(waited, [42]);
}

#[test]
fn in_flight_paces_gpu_submissions_before_exceeding_depth() {
    use std::sync::atomic::AtomicUsize;

    let Some(gpu) = crate::render::Gpu::test_headless() else { return };
    let target = Offscreen::new(&gpu.device, 32, 32);
    let mut ring = InFlight::new(DEPTH);
    let completed = Arc::new(AtomicUsize::new(0));
    for i in 0..12usize {
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view, depth_slice: None, resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color { r: i as f64 / 12.0, g: 0.2, b: 0.4, a: 1.0 }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
        }
        let submission = gpu.queue.submit([encoder.finish()]);
        let done = completed.clone();
        gpu.queue.on_submitted_work_done(move || { done.fetch_add(1, Ordering::Release); });
        ring.push(submission);
        ring.pace(&gpu.device);
        let min_done = (i + 1).saturating_sub(DEPTH - 1);
        assert!(
            completed.load(Ordering::Acquire) >= min_done,
            "frame {i}: at most {} submissions may remain unfinished after pace",
            DEPTH - 1
        );
    }
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(completed.load(Ordering::Acquire), 12);
}