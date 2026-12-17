use std::sync::Arc;

use super::deflate::{DeflateError, crc32, inflate_raw_stream};
use super::dotlottie::{DotLottieArchive, DotLottieLimits};
use super::limits::{LottieAnimation, LottieError};

const ANIM_A_JSON: &str = r##"{
  "v": "5.12.2",
  "nm": "Anim A",
  "fr": 60,
  "ip": 0,
  "op": 60,
  "w": 100,
  "h": 100,
  "layers": [
    {
      "ind": 1,
      "ty": 4,
      "ip": 0,
      "op": 60,
      "ks": {
        "p": { "a": 1, "k": [{ "t": 0, "s": [10, 50] }, { "t": 60, "s": [90, 50] }] },
        "a": { "a": 0, "k": [0, 0] },
        "s": { "a": 0, "k": [100, 100] },
        "r": { "a": 0, "k": 0 },
        "o": { "a": 0, "k": 100 }
      },
      "shapes": [
        { "ty": "rc", "p": { "a": 0, "k": [0, 0] }, "s": { "a": 0, "k": [20, 20] }, "r": { "a": 0, "k": 0 } },
        { "ty": "fl", "c": { "a": 0, "k": [1, 0, 0, 1] }, "o": { "a": 0, "k": 100 } }
      ]
    }
  ]
}"##;

#[test]
fn security_empty_deflate_block_flood_and_total_image_bytes_rejected() {
    // Pack `count` empty fixed-Huffman blocks (10 bits each: bfinal=0, btype=01, EOB=0..0)
    // followed by one final empty fixed-Huffman block (bfinal=1, btype=01, EOB=0..0).
    let pack_empty_fixed_blocks = |count: usize| -> Vec<u8> {
        let mut out = Vec::new();
        let mut bitbuf: u64 = 0;
        let mut nbits: u32 = 0;
        let mut push_bits = |val: u64, n: u32| {
            bitbuf |= val << nbits;
            nbits += n;
            while nbits >= 8 {
                out.push((bitbuf & 0xff) as u8);
                bitbuf >>= 8;
                nbits -= 8;
            }
        };
        for _ in 0..count {
            push_bits(0b010, 10);
        }
        push_bits(0b011, 10);
        if nbits > 0 {
            out.push((bitbuf & 0xff) as u8);
        }
        out
    };

    // 1. Single valid empty fixed block inflates cleanly to 0 bytes.
    let valid_empty = pack_empty_fixed_blocks(0);
    let mut inflated = Vec::new();
    assert!(inflate_raw_stream(&valid_empty, 0, &mut inflated, 1024).is_ok());
    assert!(inflated.is_empty());

    // 2. Flood of empty fixed blocks is rejected immediately.
    let fixed_flood = pack_empty_fixed_blocks(256);
    inflated.clear();
    assert_eq!(
        inflate_raw_stream(&fixed_flood, 0, &mut inflated, 1024),
        Err(DeflateError::Malformed)
    );

    // 3. Flood of empty stored blocks is rejected immediately too.
    let mut stored_flood = Vec::with_capacity(257 * 5);
    for _ in 0..256 {
        stored_flood.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
    }
    stored_flood.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    inflated.clear();
    assert_eq!(
        inflate_raw_stream(&stored_flood, 0, &mut inflated, 1024),
        Err(DeflateError::Malformed)
    );

    // 3b. Non-consecutive empty stored blocks are capped at 64 cumulative (64 ok, 65 rejected).
    let pack_interleaved = |empties: usize| -> Vec<u8> {
        let mut s = Vec::with_capacity(empties * 11 + 6);
        for _ in 0..empties {
            s.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
            s.extend_from_slice(&[0x00, 0x01, 0x00, 0xfe, 0xff, b'x']);
        }
        s.extend_from_slice(&[0x01, 0x01, 0x00, 0xfe, 0xff, b'y']);
        s
    };
    inflated.clear();
    assert!(inflate_raw_stream(&pack_interleaved(64), 0, &mut inflated, 1024).is_ok());
    assert_eq!(inflated.len(), 65);
    inflated.clear();
    assert_eq!(
        inflate_raw_stream(&pack_interleaved(65), 0, &mut inflated, 1024),
        Err(DeflateError::Malformed)
    );

    // 4. Empty fixed-block flood inside a .lottie ZIP archive entry (declared size 0, CRC 0)
    //    must be rejected by DotLottieArchive::open.
    let manifest = r#"{"version":"2","animations":[{"id":"a"}]}"#;
    let empty_crc = crc32(&[]);
    let entries: Vec<(&str, u16, &[u8], u32, u32)> = vec![
        ("manifest.json", 0, manifest.as_bytes(), crc32(manifest.as_bytes()), manifest.len() as u32),
        ("a/a.json", 0, ANIM_A_JSON.as_bytes(), crc32(ANIM_A_JSON.as_bytes()), ANIM_A_JSON.len() as u32),
        ("i/bomb.bin", 8, &fixed_flood, empty_crc, 0),
    ];
    let mut zip = Vec::new();
    let mut offsets = Vec::with_capacity(entries.len());
    for &(name, method, comp, crc, uncomp) in &entries {
        offsets.push(zip.len() as u32);
        zip.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&uncomp.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
        zip.extend_from_slice(comp);
    }
    let cd_offset = zip.len() as u32;
    for (&(name, method, comp, crc, uncomp), &off) in entries.iter().zip(&offsets) {
        zip.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&uncomp.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&off.to_le_bytes());
        zip.extend_from_slice(name.as_bytes());
    }
    let cd_size = (zip.len() as u32) - cd_offset;
    zip.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_offset.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    assert!(matches!(
        DotLottieArchive::open(&zip),
        Err(LottieError::InvalidArchive(_))
    ));

    // 5. Cumulative resolved image bytes across an animation are capped by max_total_decompressed_bytes.
    let multi_img_json = r#"{
      "w": 64, "h": 64, "fr": 30, "ip": 0, "op": 10,
      "assets": [
        { "id": "a", "u": "i/", "p": "a.png", "e": 0 },
        { "id": "b", "u": "i/", "p": "b.png", "e": 0 },
        { "id": "c", "u": "i/", "p": "c.png", "e": 0 }
      ],
      "layers": []
    }"#;
    let total_capped = DotLottieLimits {
        max_image_bytes: 200,
        max_total_decompressed_bytes: 250,
        ..DotLottieLimits::default()
    };
    let blob: Arc<[u8]> = Arc::from(vec![0u8; 100]);
    let res = LottieAnimation::from_bytes_with_resolver(
        multi_img_json.as_bytes(),
        &total_capped,
        None,
        |_| Some(Arc::clone(&blob)),
    );
    assert!(matches!(res, Err(LottieError::ImageAssetLimitExceeded { max: 250 })));
}
