//! Pipeline caches (`Features::PIPELINE_CACHE`): an `MTLBinaryArchive` holding the GPU code of
//! the pipelines made with the cache. A pipeline the archive holds is made from it without
//! compiling for the GPU; one it lacks is compiled into it first and made from there, so a miss
//! compiles once. Metal still compiles each shader's MSL to AIR when the pipeline is made (the
//! system's shader cache usually answers that); the archive saves the compile from AIR to the
//! GPU's code, per pipeline.
//!
//! `PipelineCache::get_data` serializes the archive behind a header naming the GPU and the
//! macOS build. Data for another GPU, OS build or format, or that Metal refuses, starts an empty
//! archive: stale data costs a compile, never an error. Metal reads and writes archives only
//! through files, so loading and `get_data` go through a temporary file each: make and save
//! caches off the frame.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_foundation::{NSArray, NSError, NSProcessInfo, NSString, NSURL};
use objc2_metal::{MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLDevice, MTLPipelineOption};
use parking_lot::Mutex;
use wgpu::custom::PipelineCacheInterface;

use super::{Obj, send_sync};

/// What a cache's data starts with, then the 32-byte key of the GPU and OS build it was made on.
const MAGIC: &[u8; 8] = b"RUNEMPC1";

#[derive(Debug, Default)]
struct CachedData {
    epoch: u64,
    bytes: Option<Vec<u8>>,
}

#[derive(Debug)]
pub(crate) struct PipelineCache {
    /// `None` if the device lacks `MTLBinaryArchive` / non-nil `architecture` support (so archive
    /// creation is skipped to avoid aborting in Metal) or if Metal refused even an empty archive:
    /// pipelines are then made without one.
    archive: Option<Obj<dyn MTLBinaryArchive>>,
    /// The file the archive was loaded from, removed with the cache.
    file: Option<PathBuf>,
    key: [u8; 32],
    /// Serializes `MTLBinaryArchive` mutation (`add`) against `serializeToURL_error` without
    /// holding `data` across disk I/O or blocking post-serialize file reads and unlinks.
    archive_lock: Mutex<()>,
    /// Cached serialized payload and monotonic archive mutation epoch.
    data: Mutex<CachedData>,
    /// Pipelines the archive lacked, for tests.
    #[cfg(test)]
    pub(super) misses: AtomicU64,
}
send_sync!(PipelineCache);

/// The GPU and macOS build a cache's GPU code is for.
fn key(device: &ProtocolObject<dyn MTLDevice>) -> [u8; 32] {
    let os = NSProcessInfo::processInfo().operatingSystemVersionString();
    *blake3::hash(format!("{}\n{os}", device.name()).as_bytes()).as_bytes()
}

/// A fresh temporary file path.
fn temp() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    std::env::temp_dir().join(format!("rune-pipeline-cache-{}-{}.metalar", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

fn url(path: &std::path::Path) -> Option<Retained<NSURL>> {
    Some(NSURL::fileURLWithPath(&NSString::from_str(path.to_str()?)))
}

/// Reads `path` directly behind `[MAGIC | key]` in a single pre-reserved buffer (including 1
/// spare byte for `read_to_end`'s final EOF probe), avoiding a second allocation or `.concat()`.
fn read_prefixed(path: &std::path::Path, key: &[u8; 32]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    let header = MAGIC.len() + key.len();
    let mut out = Vec::new();
    out.try_reserve_exact(header.checked_add(len)?.checked_add(1)?).ok()?;
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(key);
    file.read_to_end(&mut out).ok()?;
    Some(out)
}

/// An archive over `bytes`, through the file it then reads from; None if Metal refuses them.
fn load(device: &ProtocolObject<dyn MTLDevice>, bytes: &[u8]) -> Option<(Obj<dyn MTLBinaryArchive>, PathBuf)> {
    let path = temp();
    // No URL (a temporary folder that isn't UTF-8) would make Metal start an empty archive.
    let url = url(&path)?;
    std::fs::write(&path, bytes).ok()?;
    let desc = MTLBinaryArchiveDescriptor::new();
    desc.setUrl(Some(&url));
    match device.newBinaryArchiveWithDescriptor_error(&desc) {
        Ok(archive) => Some((archive, path)),
        Err(_) => {
            std::fs::remove_file(&path).ok();
            None
        }
    }
}

impl PipelineCache {
    /// The cache a pipeline's descriptor names, when it's this backend's.
    pub(super) fn of(cache: Option<&wgpu::PipelineCache>) -> Option<&PipelineCache> {
        cache.and_then(|cache| cache.as_custom::<PipelineCache>())
    }

    /// The cache, and whether `desc.data` was given and couldn't be used (`fallback: false` makes
    /// that a validation error, as wgpu does; the cache then starts empty either way).
    pub(super) fn new(device: &ProtocolObject<dyn MTLDevice>, desc: &wgpu::PipelineCacheDescriptor<'_>) -> (Self, bool) {
        let key = key(device);
        if !super::device::supports_binary_archive(device) {
            return (
                PipelineCache {
                    archive: None,
                    file: None,
                    key,
                    archive_lock: Mutex::new(()),
                    data: Mutex::new(CachedData::default()),
                    #[cfg(test)]
                    misses: AtomicU64::new(0),
                },
                desc.data.is_some(),
            );
        }
        let archive = desc.data.and_then(|data| data.strip_prefix(MAGIC.as_slice())?.strip_prefix(key.as_slice()));
        if let Some((archive, file)) = archive.and_then(|bytes| load(device, bytes)) {
            let bytes = desc.data.map(<[u8]>::to_vec);
            return (
                PipelineCache {
                    archive: Some(archive),
                    file: Some(file),
                    key,
                    archive_lock: Mutex::new(()),
                    data: Mutex::new(CachedData { epoch: 0, bytes }),
                    #[cfg(test)]
                    misses: AtomicU64::new(0),
                },
                false,
            );
        }
        let archive = device.newBinaryArchiveWithDescriptor_error(&MTLBinaryArchiveDescriptor::new()).ok();
        (
            PipelineCache {
                archive,
                file: None,
                key,
                archive_lock: Mutex::new(()),
                data: Mutex::new(CachedData::default()),
                #[cfg(test)]
                misses: AtomicU64::new(0),
            },
            desc.data.is_some(),
        )
    }

    /// Makes a pipeline through the archive: `archives` points the pipeline's descriptor at it,
    /// `make` makes the pipeline with Metal's options, and `add` puts its GPU code in the archive.
    /// A miss compiles as without a cache, on the calling thread, then adds what Metal compiled.
    pub(super) fn make<T>(&self, archives: impl FnOnce(&NSArray<ProtocolObject<dyn MTLBinaryArchive>>),
        add: impl FnOnce(&ProtocolObject<dyn MTLBinaryArchive>) -> bool,
        make: impl Fn(MTLPipelineOption) -> Result<T, Retained<NSError>>) -> Result<T, Retained<NSError>> {
        let Some(archive) = &self.archive else { return make(MTLPipelineOption::empty()) };
        // Each miss returns an autoreleased NSError: drain them here, as a worker thread
        // building pipelines may never drain a pool of its own.
        objc2::rc::autoreleasepool(|_| {
            archives(&NSArray::from_retained_slice(std::slice::from_ref(archive)));
            if let Ok(made) = make(MTLPipelineOption::FailOnBinaryArchiveMiss) { return Ok(made) }
            #[cfg(test)]
            self.misses.fetch_add(1, Ordering::Relaxed);
            let made = make(MTLPipelineOption::empty())?;
            let _archive_guard = self.archive_lock.lock();
            if add(archive) {
                let mut state = self.data.lock();
                state.epoch += 1;
                state.bytes = None;
            }
            Ok(made)
        })
    }
}

impl PipelineCacheInterface for PipelineCache {
    fn get_data(&self) -> Option<Vec<u8>> {
        enum Snap {
            Cached(Vec<u8>),
            Serialized(u64),
        }

        let archive = self.archive.as_ref()?;
        if let Some(cached) = self.data.lock().bytes.as_ref() {
            return Some(cached.clone());
        }
        let path = temp();
        let snap = objc2::rc::autoreleasepool(|_| -> Option<Snap> {
            let u = url(&path)?;
            let _archive_guard = self.archive_lock.lock();
            let state = self.data.lock();
            if let Some(cached) = state.bytes.as_ref() {
                return Some(Snap::Cached(cached.clone()));
            }
            let epoch = state.epoch;
            drop(state);
            archive.serializeToURL_error(&u).ok()?;
            Some(Snap::Serialized(epoch))
        });
        let snap_epoch = match snap {
            Some(Snap::Cached(bytes)) => return Some(bytes),
            Some(Snap::Serialized(epoch)) => epoch,
            None => {
                std::fs::remove_file(&path).ok();
                return None;
            }
        };
        let built = read_prefixed(&path, &self.key);
        std::fs::remove_file(&path).ok();
        let built = built?;
        let mut state = self.data.lock();
        if state.epoch == snap_epoch && state.bytes.is_none() {
            state.bytes = Some(built.clone());
        }
        Some(built)
    }
}

impl Drop for PipelineCache {
    fn drop(&mut self) {
        if let Some(file) = &self.file { std::fs::remove_file(file).ok(); }
    }
}
