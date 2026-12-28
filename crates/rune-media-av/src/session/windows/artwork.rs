//! `RandomAccessStreamReference` thumbnail creation and display-metadata diffing for Windows SMTC.

use super::super::{MAX_ARTWORK_BYTES, MediaArtwork, NowPlaying};
use super::vtbl::{
    IRandomAccessStream, IRandomAccessStreamReference, IRandomAccessStreamReferenceStatics,
    IUriRuntimeClassFactory,
};
use core::ffi::c_void;
use core::mem::transmute;
use core::ptr;
use rune_core::com::ole::IStream;
use rune_core::com::winrt::{ro_get_activation_factory, with_hstring_ref};
use rune_core::com::{ComInterface, ComPtr, ComResult, Guid, HResult, IInspectable};
use rune_gpu::win_com::load_system_dll;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;
use std::sync::{Arc, OnceLock};

const STREAM_REF_CLASS: &str = "Windows.Storage.Streams.RandomAccessStreamReference";
const URI_CLASS: &str = "Windows.Foundation.Uri";
/// `BSOS_OPTIONS::BSOS_DEFAULT` (`winrt/shcore.h`).
const BSOS_DEFAULT: i32 = 0;

type FnShCreateMemStream = unsafe extern "system" fn(*const u8, u32) -> *mut c_void;
type FnCreateRasOverStream =
    unsafe extern "system" fn(*mut c_void, i32, *const Guid, *mut *mut c_void) -> HResult;

struct StreamFns {
    sh_create_mem_stream: FnShCreateMemStream,
    create_ras_over_stream: FnCreateRasOverStream,
}

fn stream_fns() -> ComResult<&'static StreamFns> {
    static FNS: OnceLock<Option<StreamFns>> = OnceLock::new();
    FNS.get_or_init(|| {
        let shlwapi = load_system_dll("shlwapi.dll")?;
        let shcore = load_system_dll("shcore.dll")?;
        // SAFETY: Both handles are live System32 DLLs retained for the process lifetime, and the
        // resolved symbols match `SHCreateMemStream` (`shlwapi.h`) and
        // `CreateRandomAccessStreamOverStream` (`winrt/shcore.h`).
        unsafe {
            let mem = GetProcAddress(shlwapi, c"SHCreateMemStream".as_ptr().cast())?;
            let ras =
                GetProcAddress(shcore, c"CreateRandomAccessStreamOverStream".as_ptr().cast())?;
            Some(StreamFns {
                sh_create_mem_stream: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnShCreateMemStream,
                >(mem),
                create_ras_over_stream: transmute::<
                    unsafe extern "system" fn() -> isize,
                    FnCreateRasOverStream,
                >(ras),
            })
        }
    })
    .as_ref()
    .ok_or(HResult::E_NOTIMPL)
}

/// Snapshot of the `NowPlaying` fields rendered by `SystemMediaTransportControlsDisplayUpdater`.
///
/// Excludes `duration` and queue indices so timeline-only updates (such as `sync_player` filling
/// in a newly discovered duration) do not clear and redraw the SMTC panel or re-copy cover art.
pub(super) struct DisplaySnapshot {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    track_number: Option<u32>,
    artwork: Option<MediaArtwork>,
}

impl DisplaySnapshot {
    pub(super) fn from_now_playing(meta: &NowPlaying) -> Self {
        Self {
            title: meta.title.clone(),
            artist: meta.artist.clone(),
            album: meta.album.clone(),
            album_artist: meta.album_artist.clone(),
            track_number: meta.track_number,
            artwork: meta.artwork.clone(),
        }
    }

    pub(super) fn matches(&self, meta: &NowPlaying) -> bool {
        self.title == meta.title
            && self.artist == meta.artist
            && self.album == meta.album
            && self.album_artist == meta.album_artist
            && self.track_number == meta.track_number
            && self.same_artwork(meta.artwork.as_ref())
    }

    pub(super) fn same_artwork(&self, other: Option<&MediaArtwork>) -> bool {
        match (self.artwork.as_ref(), other) {
            (None, None) => true,
            (
                Some(MediaArtwork::Bytes { data: a, mime_type: ma }),
                Some(MediaArtwork::Bytes { data: b, mime_type: mb }),
            ) => ma == mb && (Arc::ptr_eq(a, b) || a == b),
            (
                Some(MediaArtwork::Url { url: a, mime_type: ma }),
                Some(MediaArtwork::Url { url: b, mime_type: mb }),
            ) => a == b && ma == mb,
            _ => false,
        }
    }
}

/// Builds a WinRT `IRandomAccessStreamReference` for `artwork`, or returns `None` when the input
/// is empty, exceeds [`MAX_ARTWORK_BYTES`], is an invalid URI, or cannot be wrapped by WinRT.
pub(super) fn create_thumbnail(
    artwork: &MediaArtwork,
) -> Option<ComPtr<IRandomAccessStreamReference>> {
    match artwork {
        MediaArtwork::Bytes { data, .. } => thumbnail_from_bytes(data).ok(),
        MediaArtwork::Url { url, .. } => thumbnail_from_uri(url).ok(),
    }
}

fn random_access_stream_from_bytes(bytes: &[u8]) -> ComResult<ComPtr<IRandomAccessStream>> {
    if bytes.is_empty() || bytes.len() > MAX_ARTWORK_BYTES {
        return Err(HResult::E_INVALIDARG);
    }
    let len = u32::try_from(bytes.len()).map_err(|_| HResult::E_INVALIDARG)?;
    let fns = stream_fns()?;
    // SAFETY: `bytes.as_ptr()` is valid for `len` readable bytes; `SHCreateMemStream` copies them
    // into an owned `IStream` (or returns null on allocation failure).
    let raw_istream = unsafe { (fns.sh_create_mem_stream)(bytes.as_ptr(), len) };
    // SAFETY: On non-null return, `SHCreateMemStream` transfers one owned `IStream` reference.
    let istream =
        unsafe { ComPtr::<IStream>::from_raw(raw_istream) }.ok_or(HResult::E_OUTOFMEMORY)?;
    let mut raw_ras = ptr::null_mut();
    // SAFETY: `istream` is a live `IStream*`, `IRandomAccessStream::IID` is valid, and `raw_ras`
    // receives an owned `IRandomAccessStream*` on success.
    unsafe {
        (fns.create_ras_over_stream)(
            istream.as_raw(),
            BSOS_DEFAULT,
            &IRandomAccessStream::IID,
            &mut raw_ras,
        )
    }
    .ok()?;
    // SAFETY: `CreateRandomAccessStreamOverStream` succeeded and transferred one owned reference.
    unsafe { ComPtr::<IRandomAccessStream>::from_raw(raw_ras) }.ok_or(HResult::E_NOINTERFACE)
}

fn thumbnail_from_bytes(bytes: &[u8]) -> ComResult<ComPtr<IRandomAccessStreamReference>> {
    let stream = random_access_stream_from_bytes(bytes)?;
    let statics =
        ro_get_activation_factory::<IRandomAccessStreamReferenceStatics>(STREAM_REF_CLASS)?;
    let mut raw_ref = ptr::null_mut();
    // SAFETY: `statics` and `stream` are live WinRT interfaces matching `CreateFromStream`.
    unsafe { (statics.vtbl().CreateFromStream)(statics.as_raw(), stream.as_raw(), &mut raw_ref) }
        .ok()?;
    // SAFETY: `CreateFromStream` succeeded and transferred one owned reference.
    unsafe { ComPtr::<IRandomAccessStreamReference>::from_raw(raw_ref) }
        .ok_or(HResult::E_NOINTERFACE)
}

fn thumbnail_from_uri(url: &str) -> ComResult<ComPtr<IRandomAccessStreamReference>> {
    if url.is_empty() {
        return Err(HResult::E_INVALIDARG);
    }
    let uri_factory = ro_get_activation_factory::<IUriRuntimeClassFactory>(URI_CLASS)?;
    let uri = with_hstring_ref(url, |hstr| {
        let mut raw_uri = ptr::null_mut();
        // SAFETY: `uri_factory` is a live `IUriRuntimeClassFactory*` and `hstr` is valid for the
        // duration of `CreateUri`.
        unsafe { (uri_factory.vtbl().CreateUri)(uri_factory.as_raw(), hstr, &mut raw_uri) }
            .ok()?;
        // SAFETY: `CreateUri` succeeded and transferred one owned `IUriRuntimeClass*`, whose
        // vtable starts with `IInspectableVtbl`.
        unsafe { ComPtr::<IInspectable>::from_raw(raw_uri) }.ok_or(HResult::E_NOINTERFACE)
    })?;
    let statics =
        ro_get_activation_factory::<IRandomAccessStreamReferenceStatics>(STREAM_REF_CLASS)?;
    let mut raw_ref = ptr::null_mut();
    // SAFETY: `statics` is live and `uri` is the `IUriRuntimeClass*` returned by `CreateUri`.
    unsafe { (statics.vtbl().CreateFromUri)(statics.as_raw(), uri.as_raw(), &mut raw_ref) }
        .ok()?;
    // SAFETY: `CreateFromUri` succeeded and transferred one owned reference.
    unsafe { ComPtr::<IRandomAccessStreamReference>::from_raw(raw_ref) }
        .ok_or(HResult::E_NOINTERFACE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_core::com::winrt::{RO_INIT_MULTITHREADED, ro_initialize};

    // Minimal 1x1 transparent PNG.
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    fn on_mta(f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            let _ro = ro_initialize(RO_INIT_MULTITHREADED).expect("RoInitialize MTA");
            f();
        })
        .join()
        .expect("MTA test thread panicked");
    }

    #[test]
    fn bytes_thumbnail_wraps_stream_and_enforces_bounds() {
        on_mta(|| {
            let stream = random_access_stream_from_bytes(TINY_PNG).expect("stream from PNG bytes");
            let mut size = 0u64;
            // SAFETY: `stream` is a live `IRandomAccessStream*` and `size` is writable.
            unsafe { (stream.vtbl().get_Size)(stream.as_raw(), &mut size) }
                .ok()
                .expect("get_Size");
            assert_eq!(size, TINY_PNG.len() as u64);

            let thumb = create_thumbnail(&MediaArtwork::bytes(TINY_PNG, "image/png"))
                .expect("thumbnail from PNG bytes");
            assert!(thumb.query_interface::<IRandomAccessStreamReference>().is_ok());

            assert!(create_thumbnail(&MediaArtwork::bytes(&[][..], "image/png")).is_none());
            let oversized: Arc<[u8]> = vec![0u8; MAX_ARTWORK_BYTES + 1].into();
            assert!(create_thumbnail(&MediaArtwork::bytes(oversized, "image/png")).is_none());
        });
    }

    #[test]
    fn uri_thumbnail_accepts_absolute_urls_and_rejects_invalid() {
        on_mta(|| {
            let https = create_thumbnail(&MediaArtwork::url("https://example.com/cover.png"))
                .expect("thumbnail from https URL");
            assert!(https.query_interface::<IRandomAccessStreamReference>().is_ok());

            let file = create_thumbnail(&MediaArtwork::url("file:///C:/cover.png"))
                .expect("thumbnail from file URL");
            assert!(file.query_interface::<IRandomAccessStreamReference>().is_ok());

            assert!(create_thumbnail(&MediaArtwork::url("")).is_none());
            assert!(create_thumbnail(&MediaArtwork::url("not a valid uri")).is_none());
        });
    }

    #[test]
    fn display_snapshot_ignores_duration_and_queue_changes() {
        let shared: Arc<[u8]> = TINY_PNG.into();
        let base = NowPlaying::new()
            .title("Track")
            .artist("Artist")
            .album("Album")
            .album_artist("Album Artist")
            .track_number(2)
            .artwork(MediaArtwork::bytes(Arc::clone(&shared), "image/png"));
        let snap = DisplaySnapshot::from_now_playing(&base);

        let with_duration = base.clone().duration(240.0).queue(1, 10);
        assert!(snap.matches(&with_duration));

        let renamed = base.clone().title("Track (Remaster)");
        assert!(!snap.matches(&renamed));
        assert!(snap.same_artwork(renamed.artwork.as_ref()));

        let equal_copy = MediaArtwork::bytes(TINY_PNG.to_vec(), "image/png");
        assert!(snap.same_artwork(Some(&equal_copy)));

        let different = MediaArtwork::bytes(&[1u8, 2, 3][..], "image/png");
        assert!(!snap.same_artwork(Some(&different)));
        assert!(!snap.same_artwork(None));
    }
}
