//! Verifies that `NativeSurface`'s oriented push methods and `Orient` helpers are publicly
//! accessible from outside `rune_media_surface` on every platform.

#![forbid(unsafe_code)]

use rune_media_surface::native_surface::{NativeSurface, Orient, synthetic};

#[test]
fn public_push_bytes_oriented_api() {
    let surface = NativeSurface::new();
    surface.push_bytes_oriented(synthetic(16, 8, 1), 1, Orient::ROTATE_90_CW).unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.orient, Orient([0, 1, -1, 0]));
    assert_eq!(frame.orient.upright(frame.size), [8, 16]);
    assert!(surface.push_bytes_oriented(synthetic(16, 8, 2), 2, Orient([2, 0, 0, 1])).is_err());
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn public_push_oriented_macos_api() {
    use rune_media_surface::native_surface::macos::PixelBuffer;

    let surface = NativeSurface::new();
    let buffer = PixelBuffer::from_bytes(&synthetic(16, 8, 1)).unwrap();
    surface.push_oriented(buffer, 10, Orient::ROTATE_270_CW).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::ROTATE_270_CW);
}

#[cfg(target_os = "windows")]
#[test]
fn public_push_shared_oriented_windows_api() {
    use rune_media_surface::native_surface::windows::SharedTexture;

    let surface = NativeSurface::new();
    let tex = SharedTexture::named("rune-public-orient-test", 16, 8);
    surface.push_shared_oriented(tex, 10, Orient::ROTATE_270_CW).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::ROTATE_270_CW);
}

#[cfg(target_os = "linux")]
#[test]
fn public_push_dmabuf_oriented_linux_api() {
    use rune_media_surface::native_surface::linux::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane,
    };
    use std::os::fd::OwnedFd;
    use std::sync::Arc;

    let path = std::env::temp_dir().join(format!("rune-orient-ext-{}.bin", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    file.set_len(16 * 4 * 8).unwrap();
    std::fs::remove_file(&path).unwrap();
    let plane = DmabufPlane { fd: OwnedFd::from(file), offset: 0, stride: 64, modifier: DRM_FORMAT_MOD_LINEAR };
    let buffer = Arc::new(DmabufBuffer::new(plane, [16, 8], DRM_FORMAT_ARGB8888).unwrap());

    let surface = NativeSurface::new();
    surface.push_dmabuf_oriented(Dmabuf::new(buffer), 10, Orient::ROTATE_270_CW).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::ROTATE_270_CW);
}
